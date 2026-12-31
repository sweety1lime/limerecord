//! Making clips ready to send: cut, with one sound mixed as the user likes, in a size that the
//! place they go to accepts.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};
use tauri::State;
use tauri::ipc::Channel;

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

/// Which part of a clip to make, and what for.
#[derive(Debug, Clone, Deserialize)]
pub struct Order {
    path: String,
    /// Seconds.
    from: f64,
    to: f64,
    /// Loudness of each lane; 1 leaves it as it is.
    volumes: Vec<f64>,
    target: Target,
    /// Where the part for an upright video lies, from 0 at the left edge to 1 at the right one.
    across: f64,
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
/// Below this the picture falls apart, and a smaller one looks better.
const ENOUGH: f64 = 0.045;
const HEIGHTS: [u32; 4] = [1080, 720, 480, 360];
/// The size of upright videos, the same for all places that show them.
const UPRIGHT: (u32, u32) = (1080, 1920);
/// Less than this is no longer worth watching.
const LEAST: f64 = 300_000.0;

fn plan(info: &Info, order: &Order) -> Result<Plan> {
    let length = order.to - order.from;
    if length < 0.1 {
        return Err("Выбранный кусок слишком короткий.".into());
    }
    let pixels = |height: u32, shape: f64, fps: f64| height as f64 * height as f64 * shape * fps;
    if order.target == Target::Vertical {
        let (width, height) = UPRIGHT;
        let fps = info.fps.min(60.0);
        let shape = f64::from(width) / f64::from(height);
        return Ok(Plan {
            height,
            fps,
            video: Some((pixels(height, shape, fps) * CLEAN) as u64),
            sound: 192_000,
        });
    }
    let Some(limit) = order.target.limit() else {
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
        return Err(format!("длиннее {} минут", longest as u64 / 60));
    }
    let shape = info.width as f64 / info.height as f64;
    let pixels = |height, fps| pixels(height, shape, fps);
    let full = info.fps.min(60.0);
    let slow = info.fps.min(30.0);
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

#[tauri::command]
pub async fn export_plan(app: State<'_, App>, order: Order) -> Result<Plan> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&order.path)?);
    background(move || plan(&info(&previews, &clip)?, &order)).await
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
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&order.path)?);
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
        let info = info(&previews, &clip)?;
        let path = export(&info, &clip, &folder, &order, &job, &|done| {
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
    info: &Info,
    clip: &Path,
    folder: &Path,
    order: &Order,
    job: &Job,
    progress: &dyn Fn(f64),
) -> Result<PathBuf> {
    let mut order = order.clone();
    order.from = order.from.clamp(0.0, info.length);
    order.to = order.to.clamp(order.from, info.length);
    let mut plan = plan(info, &order)?;
    if plan.video.is_none() {
        // Untouched video can only begin with a keyframe, and the sound begins with it.
        order.from = keyframe(clip, order.from)?;
    }
    fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let name = clip.file_stem().unwrap_or_default().to_string_lossy();
    let name = format!("{name} ({})", order.target.suffix());
    let target = (1..)
        .map(|number| match number {
            1 => folder.join(format!("{name}.mp4")),
            _ => folder.join(format!("{name} {number}.mp4")),
        })
        .find(|path| !path.exists())
        .expect("one of the names is free");
    let part = target.with_extension("part");

    // The encoder hits its aim closely but not exactly; a second try corrects what is missing.
    for _ in 0..3 {
        let result = encode(info, clip, &part, &order, &plan, job, progress);
        let size = fs::metadata(&part).map_or(0, |data| data.len());
        if let Err(e) = result {
            let _ = fs::remove_file(&part);
            return Err(e);
        }
        let limit = order.target.limit().unwrap_or(u64::MAX);
        match &mut plan.video {
            Some(video) if size > limit => {
                *video = (*video as f64 * limit as f64 / size as f64 * 0.95) as u64;
            }
            _ => {
                fs::rename(&part, &target).map_err(|e| e.to_string())?;
                return Ok(target);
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

fn encode(
    info: &Info,
    clip: &Path,
    target: &Path,
    order: &Order,
    plan: &Plan,
    job: &Job,
    progress: &dyn Fn(f64),
) -> Result<()> {
    let length = order.to - order.from;
    let mut ffmpeg = ffmpeg::command("ffmpeg.exe")?;
    ffmpeg.args(["-y", "-nostats", "-progress", "pipe:1"]);
    if plan.video.is_some() {
        ffmpeg.args(ffmpeg::hardware().decoder);
    }
    // A keyframe's time is rounded, and a hair too early would mean the one before it.
    ffmpeg.args(["-ss", &format!("{:.6}", order.from + 0.000_002)]);
    ffmpeg.args(["-t", &format!("{length:.6}"), "-i"]).arg(clip);
    if let Some(filter) = mix(info, &order.volumes) {
        ffmpeg.args(["-filter_complex", &filter, "-map", "[sound]"]);
        ffmpeg.args(["-c:a", "aac", "-b:a", &plan.sound.to_string()]);
    }
    ffmpeg.args(["-map", "0:v:0", "-c:v"]);
    if let Some(video) = plan.video {
        ffmpeg.args(ffmpeg::hardware().encoder.options);
        ffmpeg.args(["-b:v", &video.to_string()]);
        ffmpeg.args(["-maxrate", &(video * 3 / 2).to_string()]);
        ffmpeg.args(["-bufsize", &(video * 2).to_string()]);
        let filter = if order.target == Target::Vertical {
            let [w, h, x, y] = part(info, order.across);
            let (width, height) = UPRIGHT;
            format!("crop={w}:{h}:{x}:{y},scale={width}:{height}:flags=lanczos,setsar=1")
        } else {
            format!("scale=-2:{}", plan.height)
        };
        ffmpeg.args(["-vf", &format!("{filter},format=nv12")]);
        ffmpeg.args(["-fpsmax", &format!("{:.3}", plan.fps), "-g", "120"]);
    } else {
        ffmpeg.arg("copy");
        if info.hevc {
            ffmpeg.args(["-tag:v", "hvc1"]);
        }
    }
    // Marks are the user's own, and chapters would add a track that not every chat expects.
    ffmpeg.args(["-map_chapters", "-1"]);
    // The index in front lets a clip play before it has loaded.
    ffmpeg.args(["-movflags", "+faststart", "-f", "mp4"]);
    let mut child = ffmpeg::start(ffmpeg.arg(target).stderr(Stdio::piped()))?;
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
        let order = Order {
            path: String::new(),
            from: 5.0,
            to: 5.0 + length,
            volumes: vec![1.0; 4],
            target,
            across: 0.5,
        };
        plan(&clip(), &order)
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
        assert_eq!(error, "длиннее 6 минут");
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
            let order = Order {
                path: String::new(),
                from: 0.0,
                to: 1.0,
                volumes: Vec::new(),
                target: Target::Vertical,
                across,
            };
            let job = Job {
                cancelled: Arc::default(),
                program: Arc::default(),
            };
            let made = export(&info, &clip, &folder, &order, &job, &|_| {}).unwrap();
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
    fn silent_lanes_are_left_out_of_the_mix() {
        let filter = mix(&clip(), &[1.0, 0.0, 1.5, 0.0]).unwrap();
        assert!(filter.starts_with("[0:a:1]volume=1.000[l0];[0:a:3]volume=1.500[l1];[l0][l1]amix"));
        assert_eq!(mix(&clip(), &[0.0; 4]), None);
        assert_eq!(mix(&clip(), &[]), None);
    }
}
