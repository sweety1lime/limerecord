//! Keeping only a piece of a clip: the rest of it goes into the recycle bin.

use std::fs::{self, File};
use std::path::Path;
use std::thread;
use std::time::Duration;

use limerecord_common::room::Kept;
use tauri::State;

use crate::clips::{discard, info};
use crate::export::keyframe;
use crate::ffmpeg::{self, Info};
use crate::{App, Result, background};

/// How much longer or shorter than asked the piece may be, in seconds. Sound and pictures end at
/// different moments.
const SLACK: f64 = 1.0;

/// Puts the piece in the place of the clip. Pictures and all sound tracks stay as they are.
#[tauri::command]
pub async fn clip_keep(app: State<'_, App>, path: String, from: f64, to: f64) -> Result<()> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&path)?);
    let marks = app.paths.kept.clone();
    background(move || {
        keep(&info(&previews, &clip)?, &clip, from, to, discard)?;
        // Whoever has cut out a moment wants to have it for long. Without the mark it is there too.
        let _ = Kept::set(&marks, &clip, true);
        Ok(())
    })
    .await
}

fn keep(
    info: &Info,
    clip: &Path,
    from: f64,
    to: f64,
    discard: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let to = to.min(info.length);
    // Untouched video can only begin with a keyframe.
    let from = keyframe(clip, from.max(0.0))?;
    if to - from < 0.1 {
        return Err("Выбранный кусок слишком короткий.".into());
    }
    let extension = clip.extension().unwrap_or_default().to_string_lossy();
    let part = clip.with_extension(format!("{extension}.part"));
    let made = cut(info, clip, &part, from, to)
        .and_then(|()| check(info, &part, to - from))
        .and_then(|()| same_time(clip, &part))
        // Until here nothing has happened to the clip.
        .and_then(|()| discard(clip));
    if made.is_err() {
        let _ = fs::remove_file(&part);
        return made;
    }
    rename(&part, clip).map_err(|e| {
        let part = part.display();
        format!("Прежний клип в корзине, а кусок остался под именем {part}: {e}")
    })
}

fn cut(info: &Info, clip: &Path, part: &Path, from: f64, to: f64) -> Result<()> {
    let is_mp4 = clip
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"));
    let mut ffmpeg = ffmpeg::command("ffmpeg.exe")?;
    // A keyframe's time is rounded, and a hair too early would mean the one before it.
    ffmpeg.args(["-y", "-ss", &format!("{:.6}", from + 0.000_002)]);
    ffmpeg
        .args(["-t", &format!("{:.6}", to - from), "-i"])
        .arg(clip);
    ffmpeg.args(["-map", "0:v:0", "-map", "0:a?", "-c", "copy"]);
    if is_mp4 {
        if info.hevc {
            ffmpeg.args(["-tag:v", "hvc1"]);
        }
        ffmpeg.args(["-movflags", "+faststart", "-f", "mp4"]);
    } else {
        ffmpeg.args(["-f", "matroska"]);
    }
    ffmpeg::output(ffmpeg.arg(part)).map(|_| ())
}

/// Whether the piece is whole. The clip is only given up for one that is.
fn check(info: &Info, part: &Path, length: f64) -> Result<()> {
    let made = ffmpeg::probe(part)?;
    let is_whole = made.lanes == info.lanes
        && (made.width, made.height) == (info.width, info.height)
        && (made.length - length).abs() <= SLACK;
    if is_whole {
        Ok(())
    } else {
        Err("Кусок получился не целым, поэтому клип остался как был.".into())
    }
}

/// The piece is from the same evening as the clip.
fn same_time(clip: &Path, part: &Path) -> Result<()> {
    let time = fs::metadata(clip).and_then(|data| data.modified());
    time.and_then(|time| File::options().write(true).open(part)?.set_modified(time))
        .map_err(|e| e.to_string())
}

/// A virus scanner may be looking at a file that has just been made.
fn rename(part: &Path, clip: &Path) -> std::io::Result<()> {
    for _ in 0..10 {
        if fs::rename(part, clip).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(200));
    }
    fs::rename(part, clip)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Eight seconds with a keyframe each second, two named sounds and marks at 2 and 5 seconds.
    fn clip(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("limerecord-keep-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let clip = folder.join(name);
        let marks = folder.join("marks.txt");
        let chapter =
            |[start, end]: [u32; 2]| format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={start}\nEND={end}\n");
        let chapters = [[0, 2], [2, 5], [5, 8]].map(chapter).concat();
        fs::write(&marks, format!(";FFMETADATA1\n{chapters}")).unwrap();
        let mut ffmpeg = ffmpeg::command("ffmpeg.exe").unwrap();
        ffmpeg.args(["-y", "-f", "lavfi", "-i", "testsrc=s=320x180:r=30:d=8"]);
        ffmpeg.args(["-f", "lavfi", "-i", "sine=r=48000:d=8"]);
        ffmpeg.arg("-i").arg(marks).args(["-map_chapters", "2"]);
        ffmpeg.args(["-map", "0:v", "-map", "1:a", "-map", "1:a"]);
        for (track, name) in ["Game", "Microphone"].into_iter().enumerate() {
            for key in ["title", "handler_name"] {
                ffmpeg.args([format!("-metadata:s:a:{track}"), format!("{key}={name}")]);
            }
        }
        ffmpeg.args(["-c:v", "libopenh264", "-g", "30", "-c:a", "aac"]);
        ffmpeg::output(ffmpeg.arg(&clip)).unwrap();
        clip
    }

    #[test]
    fn a_piece_takes_the_place_of_its_clip() {
        for name in ["a.mp4", "a.mkv"] {
            let clip = clip(name);
            let (before, time) = (
                ffmpeg::probe(&clip).unwrap(),
                fs::metadata(&clip).unwrap().modified().unwrap(),
            );
            keep(&before, &clip, 3.4, 6.0, |old| {
                fs::remove_file(old).map_err(|e| e.to_string())
            })
            .unwrap();
            let after = ffmpeg::probe(&clip).unwrap();
            // It begins with the keyframe before.
            assert!((after.length - 3.0).abs() < 0.2, "{name}: {}", after.length);
            assert_eq!(after.lanes, before.lanes, "{name}");
            assert_eq!(before.marks, [2.0, 5.0], "{name}");
            // Cutting may move it by a few microseconds.
            assert_eq!(after.marks.len(), 1, "{name}");
            assert!((after.marks[0] - 2.0).abs() < 0.001, "{name}");
            let kept = fs::metadata(&clip).unwrap().modified().unwrap();
            assert_eq!(kept, time, "{name}");
            fs::remove_file(&clip).unwrap();
        }
    }

    #[test]
    fn a_clip_that_cannot_be_given_up_stays() {
        let clip = clip("b.mp4");
        let before = fs::read(&clip).unwrap();
        let info = ffmpeg::probe(&clip).unwrap();
        let result = keep(&info, &clip, 1.0, 3.0, |_| Err("открыт".into()));
        assert_eq!(result, Err("открыт".into()));
        assert_eq!(fs::read(&clip).unwrap(), before);
        assert!(!clip.with_extension("mp4.part").exists());
        fs::remove_file(&clip).unwrap();
    }
}
