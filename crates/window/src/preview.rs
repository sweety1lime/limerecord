//! Playing clips in the window. Its engine shows no HEVC unless the user has bought an extension,
//! and it plays only one sound track. So FFmpeg turns the clip into small H.264 as it is watched
//! and hands out the sounds separately, for the page to mix. The page asks for one piece after
//! another; when it has enough, FFmpeg waits.

use std::io::Read;
use std::process::{Child, ChildStdout};
use std::sync::{Arc, Mutex, MutexGuard};

use tauri::State;
use tauri::ipc::Response;

use crate::clips::{fill, info, side_by_side};
use crate::ffmpeg;
use crate::{App, Result, background};

/// Samples a second, which the page counts on.
const RATE: usize = 48_000;

#[derive(Default)]
pub struct Current(Mutex<(u32, Option<Arc<Preview>>)>);

struct Preview {
    /// Kept apart from the pipes: stopping must not wait for whoever reads.
    programs: Mutex<Vec<Child>>,
    video: Mutex<Option<ChildStdout>>,
    sound: Mutex<Option<ChildStdout>>,
    lanes: usize,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Preview {
    fn stop(&self) {
        for mut program in lock(&self.programs).drain(..) {
            let _ = program.kill();
            let _ = program.wait();
        }
    }
}

impl Current {
    fn replace(&self, preview: Option<Arc<Preview>>) -> u32 {
        let mut current = lock(&self.0);
        if let Some(old) = std::mem::replace(&mut current.1, preview) {
            old.stop();
        }
        current.0 += 1;
        current.0
    }

    /// `None` if another one has taken its place.
    fn get(&self, id: u32) -> Option<Arc<Preview>> {
        let current = lock(&self.0);
        current.1.clone().filter(|_| current.0 == id)
    }
}

/// Starts playing at second `from` and returns the number of this preview. The one before ends.
#[tauri::command]
pub async fn preview_open(app: State<'_, App>, path: String, from: f64) -> Result<u32> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&path)?);
    let preview = background(move || {
        let info = info(&previews, &clip)?;
        let hardware = ffmpeg::hardware();
        let from = from.clamp(0.0, info.length).to_string();

        let mut video = ffmpeg::command("ffmpeg.exe")?;
        ffmpeg::hurry(&mut video);
        video.args(hardware.decoder).args(["-ss", &from, "-i"]);
        video.arg(&clip).args(["-an", "-fpsmax", "60"]);
        video.args(["-vf", "scale=-2:'min(720,ih)',format=nv12", "-c:v"]);
        video.args(hardware.encoder.options);
        video.args(hardware.encoder.fast);
        video.args(["-b:v", "6M", "-maxrate", "9M", "-bufsize", "9M"]);
        video.args(["-g", "60", "-bf", "0", "-flush_packets", "1"]);
        // The page can only play a stream without the track that chapters would add.
        video.args(["-map_chapters", "-1"]);
        video.args(["-movflags", "empty_moov+default_base_moof+frag_keyframe"]);
        video.args(["-frag_duration", "200000", "-f", "mp4", "-"]);
        let mut programs = vec![ffmpeg::start(&mut video)?];

        if !info.lanes.is_empty() {
            let format = format!("aresample={RATE},aformat=channel_layouts=stereo");
            let mut sound = ffmpeg::command("ffmpeg.exe")?;
            ffmpeg::hurry(&mut sound);
            sound.args(["-ss", &from, "-vn", "-i"]).arg(&clip);
            sound.args(["-filter_complex", &side_by_side(&info, &format)]);
            sound.args(["-map", "[out]", "-f", "s16le", "-"]);
            programs.push(ffmpeg::start(&mut sound)?);
        }
        let mut pipes = programs.iter_mut().map(|program| program.stdout.take());
        let (video, sound) = (pipes.next().flatten(), pipes.next().flatten());
        drop(pipes);
        Ok(Preview {
            programs: Mutex::new(programs),
            video: Mutex::new(video),
            sound: Mutex::new(sound),
            lanes: info.lanes.len(),
        })
    })
    .await?;
    Ok(app.preview.replace(Some(Arc::new(preview))))
}

/// The next piece of the video, or nothing at its end.
#[tauri::command]
pub async fn preview_video(app: State<'_, App>, id: u32) -> Result<Response> {
    let Some(preview) = app.preview.get(id) else {
        return Ok(Response::new(Vec::new()));
    };
    background(move || {
        let mut block = vec![0; 64 * 1024];
        let read = match &mut *lock(&preview.video) {
            Some(pipe) => pipe.read(&mut block).map_err(|e| e.to_string())?,
            None => 0,
        };
        block.truncate(read);
        Ok(Response::new(block))
    })
    .await
}

/// The next quarter of a second of all lanes, two channels each, as 16-bit samples.
#[tauri::command]
pub async fn preview_sound(app: State<'_, App>, id: u32) -> Result<Response> {
    let Some(preview) = app.preview.get(id) else {
        return Ok(Response::new(Vec::new()));
    };
    background(move || {
        let mut block = vec![0; RATE / 4 * preview.lanes * 4];
        let read = match &mut *lock(&preview.sound) {
            Some(pipe) => fill(pipe, &mut block).map_err(|e| e.to_string())?,
            None => 0,
        };
        block.truncate(read);
        Ok(Response::new(block))
    })
    .await
}

#[tauri::command]
pub async fn preview_close(app: State<'_, App>) -> Result<()> {
    app.preview.replace(None);
    Ok(())
}
