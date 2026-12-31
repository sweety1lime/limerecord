//! Making clips ready to send: cut, with one sound mixed as the user likes, in a size that the
//! place they go to accepts. Pieces of several clips become one video.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use tauri::State;
use tauri::ipc::Channel;

use limerecord_common::paths::time_name;
use limerecord_common::room::{EXPORTS, PURPOSES};

use crate::clips::info;
use crate::ffmpeg::{self, Info};
use crate::{App, Result, background, is_hidden, shell};

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// Without a subscription: files up to 20 MB since August 2026.
    Discord,
    /// Up to 2 GB.
    Telegram,
    /// For YouTube, which compresses by itself: the video as it was recorded.
    Full,
    /// For TikTok and YouTube Shorts: upright, with only a part of the picture.
    Vertical,
}

impl Target {
    fn limit(self) -> Option<u64> {
        match self {
            Target::Discord => Some(20_000_000),
            Target::Telegram => Some(2_000_000_000),
            Target::Full | Target::Vertical => None,
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Target::Discord => PURPOSES[0],
            Target::Telegram => PURPOSES[1],
            Target::Full => PURPOSES[2],
            Target::Vertical => PURPOSES[3],
        }
    }
}

/// What to make a video of, and what for.
#[derive(Debug, Clone, Deserialize)]
pub struct Order {
    /// In the order in which they are to be seen.
    pieces: Vec<Piece>,
    target: Target,
}

/// A part of a clip.
#[derive(Debug, Clone, Deserialize)]
pub struct Piece {
    path: String,
    /// Seconds.
    from: f64,
    to: f64,
    /// Loudness of each lane; 1 leaves it as it is.
    volumes: Vec<f64>,
    /// Where the part for an upright video lies, from 0 at the left edge to 1 at the right one.
    across: f64,
}

/// A piece with all that is known of its clip.
struct Source {
    info: Info,
    clip: PathBuf,
    piece: Piece,
}

impl Source {
    fn length(&self) -> f64 {
        self.piece.to - self.piece.from
    }
}

/// How an order will be carried out, for the page to tell in advance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    height: u32,
    fps: f64,
    /// Bits a second. `None` leaves the video as it is.
    video: Option<u64>,
    sound: u64,
}

const CANCELLED: &str = "Отменено.";

/// Bits that a pixel needs to look clean in motion.
const CLEAN: f64 = 0.11;
/// The same for a video that is going to be compressed once more.
const SPARE: f64 = 0.2;
/// Below this the picture falls apart, and a smaller one looks better.
const ENOUGH: f64 = 0.045;
const HEIGHTS: [u32; 4] = [1080, 720, 480, 360];
/// The size of upright videos, the same for all places that show them.
const UPRIGHT: (u32, u32) = (1080, 1920);
/// Less than this is no longer worth watching.
const LEAST: f64 = 300_000.0;

fn plan(sources: &[Source], target: Target) -> Result<Plan> {
    if sources.iter().any(|source| source.length() < 0.1) {
        return Err("Выбранный кусок слишком короткий.".into());
    }
    let info = largest(sources).ok_or("Выбери хотя бы один кусок.")?;
    let length: f64 = sources.iter().map(Source::length).sum();
    let fastest = sources.iter().map(|s| s.info.fps).fold(0.0, f64::max);
    let pixels = |height: u32, shape: f64, fps: f64| height as f64 * height as f64 * shape * fps;
    if target == Target::Vertical {
        let (width, height) = UPRIGHT;
        let fps = fastest.min(60.0);
        let shape = f64::from(width) / f64::from(height);
        return Ok(Plan {
            height,
            fps,
            video: Some((pixels(height, shape, fps) * CLEAN) as u64),
            sound: 192_000,
        });
    }
    let shape = info.width as f64 / info.height as f64;
    let Some(limit) = target.limit() else {
        // Videos that differ cannot be put together as they are.
        if sources.len() > 1 {
            let (height, fps) = (info.height & !1, fastest.min(60.0));
            return Ok(Plan {
                height,
                fps,
                video: Some((pixels(height, shape, fps) * SPARE) as u64),
                sound: 320_000,
            });
        }
        return Ok(Plan {
            height: info.height,
            fps: info.fps,
            video: None,
            sound: 320_000,
        });
    };
    // Something is left for the container and for an encoder that misses its aim.
    let room = limit as f64 * 8.0 * 0.95 / length;
    let sound = if room > 1_500_000.0 { 160_000 } else { 96_000 };
    let room = room - sound as f64;
    if room < LEAST {
        let longest = limit as f64 * 8.0 * 0.95 / (LEAST + sound as f64);
        // Short enough for the button of the place it does not fit.
        return Err(format!("до {} минут", longest as u64 / 60));
    }
    let pixels = |height, fps| pixels(height, shape, fps);
    let full = fastest.min(60.0);
    let slow = fastest.min(30.0);
    let tallest = info.height.min(HEIGHTS[0]);
    let heights = std::iter::once(tallest).chain(HEIGHTS.into_iter().filter(|h| *h < tallest));
    // Smooth motion matters more in games than sharpness, down to a point.
    let sizes = heights.clone().map(|height| (height, full));
    let (height, fps) = sizes
        .filter(|(height, _)| *height >= HEIGHTS[2].min(tallest))
        .chain(heights.map(|height| (height, slow)))
        .find(|(height, fps)| pixels(*height, *fps) * ENOUGH <= room)
        .unwrap_or((HEIGHTS[3].min(tallest), slow));
    Ok(Plan {
        height,
        fps,
        video: Some(room.min(pixels(height, fps) * CLEAN) as u64),
        sound,
    })
}

/// The clip with the largest picture. The others are fitted into it.
fn largest(sources: &[Source]) -> Option<&Info> {
    let infos = sources.iter().map(|source| &source.info);
    // The first of several that are the same.
    infos.rev().max_by_key(|info| info.width * info.height)
}

/// The part of the picture that an upright video shows: width, height, left and top. All of them
/// even, as the colours of a video need it.
fn part(info: &Info, across: f64) -> [u32; 4] {
    let (width, height) = UPRIGHT;
    let even = |size: f64| (size / 2.0).round() as u32 * 2;
    let [w, h] = [info.width & !1, info.height & !1];
    let wide = even(f64::from(h * width) / f64::from(height)).min(w);
    let high = even(f64::from(wide * height) / f64::from(width)).min(h);
    // Rounding the width must not cost lines.
    let high = if wide < w { h } else { high };
    let left = even(f64::from(w - wide) * across.clamp(0.0, 1.0)).min(w - wide);
    [wide, high, left, (h - high) / 4 * 2]
}

/// Mixes the lanes as loud as asked. `None` if nothing is to be heard.
fn mix(info: &Info, volumes: &[f64]) -> Option<String> {
    let heard: Vec<_> = info
        .lanes
        .iter()
        .zip(volumes)
        .filter(|(_, volume)| **volume > 0.0)
        .collect();
    let mut filter = String::new();
    for (index, (lane, volume)) in heard.iter().enumerate() {
        filter += &format!("[0:a:{}]volume={volume:.3}[l{index}];", lane.track);
    }
    for index in 0..heard.len() {
        filter += &format!("[l{index}]");
    }
    // Together they can be louder than a file can hold.
    (!heard.is_empty()).then(|| {
        filter
            + &format!(
                "amix=inputs={}:normalize=0,alimiter=limit=0.98:level=0:latency=1[sound]",
                heard.len()
            )
    })
}

#[derive(Clone)]
pub struct Job {
    cancelled: Arc<AtomicBool>,
    program: Arc<Mutex<Option<Child>>>,
}

/// Finds the clips of an order and reads what is needed of them.
fn sources(app: &App, order: Order) -> Result<impl FnOnce() -> Result<Vec<Source>> + use<>> {
    let previews = app.paths.previews.clone();
    let clips: Result<Vec<_>> = (order.pieces.into_iter())
        .map(|piece| Ok((app.clip(&piece.path)?, piece)))
        .collect();
    let clips = clips?;
    Ok(move || {
        let read = clips.into_iter().map(|(clip, mut piece)| {
            let info = info(&previews, &clip)?;
            piece.from = piece.from.clamp(0.0, info.length);
            piece.to = piece.to.clamp(piece.from, info.length);
            Ok(Source { info, clip, piece })
        });
        read.collect()
    })
}

#[tauri::command]
pub async fn export_plan(app: State<'_, App>, order: Order) -> Result<Plan> {
    let target = order.target;
    let sources = sources(&app, order)?;
    background(move || plan(&sources()?, target)).await
}

#[derive(Serialize)]
pub struct Exported {
    path: PathBuf,
    size: u64,
    /// Whether it is on the clipboard.
    copied: bool,
}

/// Reports its progress from 0 to 1. The finished file goes onto the clipboard.
#[tauri::command]
pub async fn export_run(
    app: State<'_, App>,
    order: Order,
    progress: Channel<f64>,
) -> Result<Exported> {
    let target = order.target;
    let sources = sources(&app, order)?;
    let folder = app.clips().join(EXPORTS);
    let job = Job {
        cancelled: Arc::default(),
        program: Arc::default(),
    };
    {
        let mut current = app.export.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_some() {
            return Err("Предыдущий клип ещё готовится.".into());
        }
        *current = Some(job.clone());
    }
    let result = background(move || {
        let path = export(sources()?, &folder, target, &job, &|done| {
            let _ = progress.send(done);
        })?;
        let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
        let copied = !is_hidden() && shell::copy(&path).is_ok();
        Ok(Exported { path, size, copied })
    })
    .await;
    *app.export.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Err(e) = &result
        && e != CANCELLED
    {
        app.paths.log(&format!("export failed: {e}"));
    }
    result
}

#[tauri::command]
pub async fn export_cancel(app: State<'_, App>) -> Result<()> {
    let job = app.export.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(job) = job {
        job.cancelled.store(true, Ordering::Relaxed);
        if let Some(program) = &mut *job.program.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = program.kill();
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn export_copy(app: State<'_, App>, path: String) -> Result<()> {
    shell::copy(&app.clip(&path)?)
}

#[tauri::command]
pub async fn export_reveal(app: State<'_, App>, path: String) -> Result<()> {
    let path = app.clip(&path)?;
    background(move || shell::reveal(&path)).await
}

fn export(
    mut sources: Vec<Source>,
    folder: &Path,
    target: Target,
    job: &Job,
    progress: &dyn Fn(f64),
) -> Result<PathBuf> {
    let mut plan = plan(&sources, target)?;
    let name = match sources.as_mut_slice() {
        [Source { clip, piece, .. }] => {
            if plan.video.is_none() {
                // Untouched video can only begin with a keyframe, and the sound begins with it.
                piece.from = keyframe(clip, piece.from)?;
            }
            let name = clip.file_stem().unwrap_or_default();
            name.to_string_lossy().into_owned()
        }
        _ => format!("Нарезка {}", time_name()),
    };
    fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let name = format!("{name} ({})", target.suffix());
    let path = (1..)
        .map(|number| match number {
            1 => folder.join(format!("{name}.mp4")),
            _ => folder.join(format!("{name} {number}.mp4")),
        })
        .find(|path| !path.exists())
        .expect("one of the names is free");
    let part = path.with_extension("part");

    // The encoder hits its aim closely but not exactly; a second try corrects what is missing.
    for _ in 0..3 {
        let result = match sources.as_slice() {
            [source] => encode(source, &part, target, &plan, job, progress),
            _ => join(&sources, &part, target, &plan, job, progress),
        };
        let size = fs::metadata(&part).map_or(0, |data| data.len());
        if let Err(e) = result {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
        let limit = target.limit().unwrap_or(u64::MAX);
        match &mut plan.video {
            Some(video) if size > limit => {
                *video = (*video as f64 * limit as f64 / size as f64 * 0.95) as u64;
            }
            _ => {
                fs::rename(&part, &path).map_err(|e| e.to_string())?;
                return Ok(path);
            }
        }
    }
    let _ = fs::remove_file(&part);
    Err("Не получилось уложиться в размер. Выбери кусок короче.".into())
}

/// The last keyframe at or before a second.
pub fn keyframe(clip: &Path, second: f64) -> Result<f64> {
    let interval = format!("{second}%+#1");
    let mut ffprobe = ffmpeg::command("ffprobe.exe")?;
    ffprobe.args(["-select_streams", "v:0", "-read_intervals", &interval]);
    ffprobe.args(["-show_entries", "packet=pts_time", "-of", "csv=p=0"]);
    let out = ffmpeg::output(ffprobe.arg(clip))?;
    let out = String::from_utf8_lossy(&out);
    let time = out.trim().trim_end_matches(',').parse();
    time.map_err(|_| "В клипе не нашёлся ключевой кадр.".into())
}

/// Makes a video of one piece.
fn encode(
    source: &Source,
    path: &Path,
    target: Target,
    plan: &Plan,
    job: &Job,
    progress: &dyn Fn(f64),
) -> Result<()> {
    let Source { info, piece, .. } = source;
    let mut ffmpeg = ffmpeg()?;
    read(&mut ffmpeg, source, plan);
    if let Some(filter) = mix(info, &piece.volumes) {
        ffmpeg.args(["-filter_complex", &filter, "-map", "[sound]"]);
        ffmpeg.args(["-c:a", "aac", "-b:a", &plan.sound.to_string()]);
    }
    ffmpeg.args(["-map", "0:v:0"]);
    if let Some(video) = plan.video {
        let filter = if target == Target::Vertical {
            upright(source)
        } else {
            format!("scale=-2:{}", plan.height)
        };
        ffmpeg.args(["-vf", &format!("{filter},format=nv12")]);
        ffmpeg.args(["-fpsmax", &format!("{:.3}", plan.fps)]);
        compress(&mut ffmpeg, video);
    } else {
        ffmpeg.args(["-c:v", "copy"]);
        if info.hevc {
            ffmpeg.args(["-tag:v", "hvc1"]);
        }
    }
    finish(&mut ffmpeg);
    run(ffmpeg.arg(path), source.length(), job, progress)
}

/// Makes one video of several pieces. Each becomes a file of its own first, all of one kind, and
/// then they are put behind each other. In one go FFmpeg would open all clips at the same time, and
/// a graphics card has no room for twenty of them.
fn join(
    sources: &[Source],
    path: &Path,
    target: Target,
    plan: &Plan,
    job: &Job,
    progress: &dyn Fn(f64),
) -> Result<()> {
    /// Putting them together takes about this share of the time.
    const LAST: f64 = 0.05;
    let video = plan.video.ok_or("Куски не склеить без пересжатия.")?;
    let frame = largest(sources).ok_or("Выбери хотя бы один кусок.")?;
    let wide = f64::from(plan.height * frame.width) / f64::from(frame.height);
    let (width, height) = ((wide / 2.0).round() as u32 * 2, plan.height & !1);

    let mut parts = Parts(Vec::new());
    let mut list = String::from("ffconcat version 1.0\n");
    let whole: f64 = sources.iter().map(Source::length).sum();
    let mut before = 0.0;
    for (index, source) in sources.iter().enumerate() {
        // Whole pictures, so that no gap is left between this piece and the next one.
        let pictures = (source.length() * plan.fps).round().max(1.0);
        let length = pictures / plan.fps;
        let picture = if target == Target::Vertical {
            upright(source)
        } else {
            format!(
                "scale={width}:{height}:force_original_aspect_ratio=decrease:flags=lanczos,\
                 pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1"
            )
        };
        let sound = mix(&source.info, &source.piece.volumes)
            .unwrap_or_else(|| "anullsrc=r=48000:cl=stereo[sound]".into());
        // Cut off in the middle of a wave the sound would click. A clip may end a little earlier
        // than it says, then its last picture stays.
        let filter = format!(
            "[0:v:0]fps={fps:.3}:start_time=0,{picture},tpad=stop=-1:stop_mode=clone,\
             format=nv12[picture];{sound};[sound]aresample=48000,\
             aformat=sample_fmts=s16:channel_layouts=stereo,apad,atrim=end={length:.6},\
             afade=t=in:d=0.01,afade=t=out:st={end:.6}:d=0.01[whole]",
            fps = plan.fps,
            end = length - 0.01,
        );
        let mut ffmpeg = ffmpeg()?;
        read(&mut ffmpeg, source, plan);
        ffmpeg.args(["-filter_complex", &filter]);
        ffmpeg.args(["-map", "[picture]", "-map", "[whole]"]);
        ffmpeg.args(["-frames:v", &pictures.to_string()]);
        compress(&mut ffmpeg, video);
        // Compressed sound would leave a gap at each seam.
        ffmpeg.args(["-c:a", "pcm_s16le", "-map_chapters", "-1", "-f", "mov"]);
        let part = path.with_extension(format!("{}.part", index + 1));
        parts.0.push(part.clone());
        run(ffmpeg.arg(&part), length, job, &|done| {
            progress((before + done * source.length()) / whole * (1.0 - LAST));
        })?;
        before += source.length();
        // The name is one of ours and has nothing in it that would have to be escaped.
        let name = part.file_name().unwrap_or_default().to_string_lossy();
        list += &format!("file '{name}'\nduration {length:.6}\n");
    }

    let order = path.with_extension("list.part");
    parts.0.push(order.clone());
    fs::write(&order, list).map_err(|e| e.to_string())?;
    let mut ffmpeg = ffmpeg()?;
    ffmpeg.args(["-f", "concat", "-safe", "0", "-i"]).arg(order);
    ffmpeg.args(["-map", "0:v", "-map", "0:a", "-c:v", "copy"]);
    ffmpeg.args(["-c:a", "aac", "-b:a", &plan.sound.to_string()]);
    finish(&mut ffmpeg);
    run(ffmpeg.arg(path), whole, job, &|done| {
        progress(1.0 - LAST * (1.0 - done));
    })
}

/// Files that are only needed for a while.
struct Parts(Vec<PathBuf>);

impl Drop for Parts {
    fn drop(&mut self) {
        for part in &self.0 {
            let _ = fs::remove_file(part);
        }
    }
}

/// Takes a piece of a clip as the input.
fn read(ffmpeg: &mut Command, source: &Source, plan: &Plan) {
    if plan.video.is_some() {
        ffmpeg.args(ffmpeg::hardware().decoder);
    }
    // A keyframe's time is rounded, and a hair too early would mean the one before it.
    ffmpeg.args(["-ss", &format!("{:.6}", source.piece.from + 0.000_002)]);
    ffmpeg.args(["-t", &format!("{:.6}", source.length()), "-i"]);
    ffmpeg.arg(&source.clip);
}

/// Shows only the chosen part of the picture, upright.
fn upright(source: &Source) -> String {
    let [w, h, x, y] = part(&source.info, source.piece.across);
    let (width, height) = UPRIGHT;
    format!("crop={w}:{h}:{x}:{y},scale={width}:{height}:flags=lanczos,setsar=1")
}

fn compress(ffmpeg: &mut Command, video: u64) {
    ffmpeg.arg("-c:v").args(ffmpeg::hardware().encoder.options);
    ffmpeg.args(["-b:v", &video.to_string()]);
    ffmpeg.args(["-maxrate", &(video * 3 / 2).to_string()]);
    ffmpeg.args(["-bufsize", &(video * 2).to_string()]);
    ffmpeg.args(["-g", "120"]);
}

fn finish(ffmpeg: &mut Command) {
    // Marks are the user's own, and chapters would add a track that not every chat expects.
    ffmpeg.args(["-map_chapters", "-1"]);
    // The index in front lets a clip play before it has loaded.
    ffmpeg.args(["-movflags", "+faststart", "-f", "mp4"]);
}

/// A run that tells how far it is and may write over what an earlier try has left.
fn ffmpeg() -> Result<Command> {
    let mut ffmpeg = ffmpeg::command("ffmpeg.exe")?;
    ffmpeg.args(["-y", "-nostats", "-progress", "pipe:1"]);
    Ok(ffmpeg)
}

/// Runs FFmpeg until it is done or the job is cancelled. `length` is that of what it makes.
fn run(ffmpeg: &mut Command, length: f64, job: &Job, progress: &dyn Fn(f64)) -> Result<()> {
    let mut child = ffmpeg::start(ffmpeg.stderr(Stdio::piped()))?;
    let lines = BufReader::new(child.stdout.take().expect("it is piped"));
    let mut stderr = child.stderr.take().expect("it is piped");
    let errors = thread::spawn(move || {
        let mut errors = String::new();
        let _ = stderr.read_to_string(&mut errors);
        errors
    });
    let program = || job.program.lock().unwrap_or_else(|e| e.into_inner());
    *program() = Some(child);
    if job.cancelled.load(Ordering::Relaxed)
        && let Some(child) = &mut *program()
    {
        let _ = child.kill();
    }
    for line in lines.lines().map_while(|line| line.ok()) {
        if let Some(Ok(micros)) = line.strip_prefix("out_time_us=").map(str::parse::<f64>) {
            progress((micros / 1e6 / length).clamp(0.0, 1.0));
        }
    }
    let status = program()
        .take()
        .expect("only this function takes it")
        .wait();
    let errors = errors.join().unwrap_or_default();
    if job.cancelled.load(Ordering::Relaxed) {
        Err(CANCELLED.into())
    } else if status.is_ok_and(|status| status.success()) {
        Ok(())
    } else {
        Err(ffmpeg::last_line(&errors))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffmpeg::Lane;

    fn clip() -> Info {
        let lane = |track| Lane {
            track,
            name: String::new(),
        };
        Info {
            length: 1200.0,
            width: 1920,
            height: 1080,
            fps: 60.0,
            hevc: true,
            lanes: (1..=4).map(lane).collect(),
            marks: Vec::new(),
        }
    }

    fn planned(length: f64, target: Target) -> Result<Plan> {
        plan(&[source(clip(), length)], target)
    }

    fn source(info: Info, length: f64) -> Source {
        Source {
            info,
            clip: PathBuf::new(),
            piece: Piece {
                path: String::new(),
                from: 5.0,
                to: 5.0 + length,
                volumes: vec![1.0; 4],
                across: 0.5,
            },
        }
    }

    fn job() -> Job {
        Job {
            cancelled: Arc::default(),
            program: Arc::default(),
        }
    }

    #[test]
    fn short_clips_keep_their_size_and_long_ones_shrink() {
        let size = |length| {
            let plan = planned(length, Target::Discord).unwrap();
            let bits = plan.video.unwrap() + plan.sound;
            assert!(bits as f64 * length / 8.0 <= 20_000_000.0);
            (plan.height, plan.fps)
        };
        assert_eq!(size(10.0), (1080, 60.0));
        assert_eq!(size(40.0), (720, 60.0));
        assert_eq!(size(90.0), (480, 60.0));
        assert_eq!(size(200.0), (480, 30.0));
        assert_eq!(size(300.0), (360, 30.0));
        let error = planned(600.0, Target::Discord).unwrap_err();
        assert_eq!(error, "до 6 минут");
    }

    #[test]
    fn telegram_takes_whole_replays() {
        let plan = planned(1200.0, Target::Telegram).unwrap();
        assert_eq!((plan.height, plan.fps), (1080, 60.0));
        assert!((plan.video.unwrap() + plan.sound) as f64 * 1200.0 / 8.0 < 2e9);
    }

    #[test]
    fn full_quality_leaves_the_video_alone() {
        assert_eq!(planned(30.0, Target::Full).unwrap().video, None);
        assert!(planned(0.0, Target::Full).is_err());
    }

    #[test]
    fn an_upright_video_shows_a_part_of_the_picture() {
        let part = |width, height, across| {
            let info = Info {
                width,
                height,
                ..clip()
            };
            super::part(&info, across)
        };
        assert_eq!(part(1920, 1080, 0.0), [608, 1080, 0, 0]);
        assert_eq!(part(1920, 1080, 0.5), [608, 1080, 656, 0]);
        assert_eq!(part(1920, 1080, 1.0), [608, 1080, 1312, 0]);
        assert_eq!(part(1920, 1080, 7.0), [608, 1080, 1312, 0]);
        assert_eq!(part(1366, 768, 1.0), [432, 768, 934, 0]);
        // A window that is narrower than the video.
        assert_eq!(part(540, 1200, 0.3), [540, 960, 0, 120]);

        let plan = planned(30.0, Target::Vertical).unwrap();
        assert_eq!((plan.height, plan.fps), (1920, 60.0));
        assert_eq!(plan.video, Some(13_685_760));
    }

    #[test]
    fn an_upright_video_is_made_from_the_chosen_side() {
        let folder = std::env::temp_dir().join(format!("limerecord-tall-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("a.mp4");
        // Red on the left, blue on the right.
        let halves = "color=red:s=320x360:r=30:d=1[a];color=blue:s=320x360:r=30:d=1[b];\
                      [a][b]hstack";
        let mut ffmpeg = ffmpeg::command("ffmpeg.exe").unwrap();
        ffmpeg.args(["-y", "-f", "lavfi", "-i", halves, "-c:v", "libopenh264"]);
        ffmpeg::output(ffmpeg.arg(&clip)).unwrap();
        let info = ffmpeg::probe(&clip).unwrap();
        for (across, side) in [(0.0, 0), (1.0, 2)] {
            let source = Source {
                info: info.clone(),
                clip: clip.clone(),
                piece: Piece {
                    path: String::new(),
                    from: 0.0,
                    to: 1.0,
                    volumes: Vec::new(),
                    across,
                },
            };
            let made = export(vec![source], &folder, Target::Vertical, &job(), &|_| {}).unwrap();
            let size = ffmpeg::probe(&made).unwrap();
            assert_eq!((size.width, size.height), UPRIGHT);
            let mut ffmpeg = ffmpeg::command("ffmpeg.exe").unwrap();
            ffmpeg.arg("-i").arg(&made).args(["-frames:v", "1"]);
            ffmpeg.args(["-vf", "scale=1:1:flags=area", "-pix_fmt", "rgb24"]);
            let colour = ffmpeg::output(ffmpeg.args(["-f", "rawvideo", "-"])).unwrap();
            assert!(colour[side] > 200 && colour[2 - side] < 50, "{colour:?}");
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn pieces_share_the_room_and_the_largest_picture() {
        let small = Info {
            width: 1280,
            height: 720,
            fps: 30.0,
            ..clip()
        };
        let both = |length| [source(small.clone(), length), source(clip(), length)];
        let discord = plan(&both(20.0), Target::Discord).unwrap();
        assert_eq!(discord, planned(40.0, Target::Discord).unwrap());
        assert!(plan(&both(300.0), Target::Discord).is_err());
        // Different videos cannot be copied, so for YouTube they get more than they need.
        let full = plan(&both(20.0), Target::Full).unwrap();
        assert_eq!((full.height, full.fps), (1080, 60.0));
        assert!(full.video > planned(5.0, Target::Telegram).unwrap().video);
        assert!(plan(&[], Target::Full).is_err());
        let [good, mut short] = both(20.0);
        short.piece.to = short.piece.from;
        assert!(plan(&[good, short], Target::Telegram).is_err());
    }

    #[test]
    fn pieces_of_different_clips_become_one_video() {
        let folder = std::env::temp_dir().join(format!("limerecord-join-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let make = |name: &str, size: &str, rate: u32, colour: &str, sound: &str| {
            let clip = folder.join(name);
            let picture = format!("color={colour}:s={size}:r={rate}:d=4");
            let mut ffmpeg = ffmpeg::command("ffmpeg.exe").unwrap();
            ffmpeg.args(["-y", "-f", "lavfi", "-i", &picture]);
            ffmpeg.args(["-f", "lavfi", "-i", sound, "-t", "4"]);
            ffmpeg.args(["-c:v", "libopenh264", "-c:a", "aac"]);
            ffmpeg::output(ffmpeg.arg(&clip)).unwrap();
            clip
        };
        let red = make("a'b.mp4", "640x360", 60, "red", "sine=r=48000");
        let blue = make("ы.mkv", "320x240", 30, "blue", "sine=r=44100");
        let piece = |clip: &Path, from: f64, to: f64, volume: f64| Source {
            info: ffmpeg::probe(clip).unwrap(),
            clip: clip.into(),
            piece: Piece {
                path: String::new(),
                from,
                to,
                volumes: vec![volume],
                across: 0.5,
            },
        };
        // The second one is silent, and the third one asks for more than there is.
        let pieces = || {
            vec![
                piece(&red, 1.0, 2.51, 1.0),
                piece(&blue, 0.5, 1.5, 0.0),
                piece(&red, 3.5, 4.3, 1.0),
            ]
        };
        let told = std::cell::RefCell::new(Vec::new());
        let made = export(pieces(), &folder, Target::Full, &job(), &|done| {
            told.borrow_mut().push(done);
        })
        .unwrap();
        let told = told.into_inner();
        assert!(told.is_sorted() && *told.last().unwrap() > 0.99, "{told:?}");

        let info = ffmpeg::probe(&made).unwrap();
        assert_eq!((info.width, info.height, info.fps), (640, 360, 60.0));
        assert!((info.length - 3.31).abs() < 0.03, "{}", info.length);
        let mut ffprobe = ffmpeg::command("ffprobe.exe").unwrap();
        ffprobe.args(["-select_streams", "v", "-show_entries", "packet=pts_time"]);
        let times = ffmpeg::output(ffprobe.args(["-of", "csv=p=0"]).arg(&made)).unwrap();
        let mut times: Vec<f64> = String::from_utf8(times)
            .unwrap()
            .lines()
            .map(|line| line.trim_end_matches(',').parse().unwrap())
            .collect();
        times.sort_by(f64::total_cmp);
        assert_eq!(times.len(), 91 + 60 + 48);
        assert!(
            times
                .windows(2)
                .all(|t| (t[1] - t[0] - 1.0 / 60.0).abs() < 0.001)
        );

        // What is seen in the middle of a piece, and how loud it is there.
        let look = |second: &str| {
            let mut ffmpeg = ffmpeg::command("ffmpeg.exe").unwrap();
            ffmpeg.args(["-ss", second, "-i"]).arg(&made);
            ffmpeg.args(["-frames:v", "1", "-vf", "scale=1:1:flags=area"]);
            ffmpeg.args(["-pix_fmt", "rgb24", "-f", "rawvideo", "-"]);
            let colour = ffmpeg::output(&mut ffmpeg).unwrap();
            let mut ffmpeg = ffmpeg::command("ffmpeg.exe").unwrap();
            ffmpeg.args(["-ss", second, "-t", "0.2", "-i"]).arg(&made);
            let sound = ffmpeg::output(ffmpeg.args(["-vn", "-f", "s16le", "-"])).unwrap();
            let sound = sound.chunks_exact(2);
            let loudest = sound.map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs());
            (colour[0] > colour[2], loudest.max().unwrap() > 1000)
        };
        assert_eq!(look("0.5"), (true, true));
        assert_eq!(look("1.9"), (false, false));
        assert_eq!(look("2.7"), (true, true));

        let names = |folder: &Path| {
            let entries = fs::read_dir(folder).unwrap().flatten();
            entries
                .map(|entry| entry.file_name().into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&folder).len(), 3, "{:?}", names(&folder));
        let cancelled = job();
        cancelled.cancelled.store(true, Ordering::Relaxed);
        let result = export(pieces(), &folder, Target::Discord, &cancelled, &|_| {});
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(names(&folder).len(), 3, "{:?}", names(&folder));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn silent_lanes_are_left_out_of_the_mix() {
        let filter = mix(&clip(), &[1.0, 0.0, 1.5, 0.0]).unwrap();
        assert!(filter.starts_with("[0:a:1]volume=1.000[l0];[0:a:3]volume=1.500[l1];[l0][l1]amix"));
        assert_eq!(mix(&clip(), &[0.0; 4]), None);
        assert_eq!(mix(&clip(), &[]), None);
    }
}
