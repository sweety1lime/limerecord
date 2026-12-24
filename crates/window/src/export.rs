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

use crate::clips::{EXPORTS, info};
use crate::ffmpeg::{self, Info};
use crate::{App, Result, background, is_hidden, shell};

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// Without a subscription: files up to 20 MB since August 2026.
    Discord,
    /// Up to 2 GB.
    Telegram,
    /// For YouTube and the like, which compress by themselves: the video as it was recorded.
    Full,
}

impl Target {
    fn limit(self) -> Option<u64> {
        match self {
            Target::Discord => Some(20_000_000),
            Target::Telegram => Some(2_000_000_000),
            Target::Full => None,
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Target::Discord => "Discord",
            Target::Telegram => "Telegram",
            Target::Full => "полное качество",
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

/// Bits that a pixel needs to look clean in motion.
const CLEAN: f64 = 0.11;
/// Below this the picture falls apart, and a smaller one looks better.
const ENOUGH: f64 = 0.045;
const HEIGHTS: [u32; 4] = [1080, 720, 480, 360];
/// Less than this is no longer worth watching.
const LEAST: f64 = 300_000.0;

fn plan(info: &Info, order: &Order) -> Result<Plan> {
    let length = order.to - order.from;
    if length < 0.1 {
        return Err("Выбранный кусок слишком короткий.".into());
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
        let (minutes, seconds) = (longest as u64 / 60, longest as u64 % 60);
        return Err(format!(
            "В {} МБ помещается не больше {minutes} мин {seconds} с. Выбери кусок короче.",
            limit / 1_000_000
        ));
    }
    let shape = info.width as f64 / info.height as f64;
    let pixels = |height: u32, fps: f64| height as f64 * height as f64 * shape * fps;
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
fn keyframe(clip: &Path, second: f64) -> Result<f64> {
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
        ffmpeg.args(["-vf", &format!("scale=-2:{},format=nv12", plan.height)]);
        ffmpeg.args(["-fpsmax", &format!("{:.3}", plan.fps), "-g", "120"]);
    } else {
        ffmpeg.arg("copy");
        if info.hevc {
            ffmpeg.args(["-tag:v", "hvc1"]);
        }
    }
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
        Err("Отменено.".into())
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
        }
    }

    fn planned(length: f64, target: Target) -> Result<Plan> {
        let order = Order {
            path: String::new(),
            from: 5.0,
            to: 5.0 + length,
            volumes: vec![1.0; 4],
            target,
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
        assert!(
            error.contains("20 МБ помещается не больше 6 мин"),
            "{error}"
        );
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
    fn silent_lanes_are_left_out_of_the_mix() {
        let filter = mix(&clip(), &[1.0, 0.0, 1.5, 0.0]).unwrap();
        assert!(filter.starts_with("[0:a:1]volume=1.000[l0];[0:a:3]volume=1.500[l1];[l0][l1]amix"));
        assert_eq!(mix(&clip(), &[0.0; 4]), None);
        assert_eq!(mix(&clip(), &[]), None);
    }
}
