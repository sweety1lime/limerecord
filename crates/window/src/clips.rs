//! The list of clips with their pictures, lengths and sound waves.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, io};

use limerecord_common::room::{self, EXPORTS, Kept};
use serde::Serialize;
use tauri::State;
use tauri::ipc::Response;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::ffmpeg::{self, Info};
use crate::{App, Result, background, shell};

/// Columns of a sound wave.
const COLUMNS: usize = 4000;
/// Samples a second to draw a sound wave from.
const WAVE_RATE: usize = 8000;
/// Pictures of clips not looked at for this long are removed.
const KEEP: Duration = Duration::from_secs(60 * 24 * 60 * 60);
/// A clip that has not changed for this long is certainly finished.
const FRESH: Duration = Duration::from_secs(10 * 60);

#[derive(Serialize)]
pub struct Clip {
    path: PathBuf,
    name: String,
    /// The folder it lies in.
    game: String,
    /// Milliseconds since 1970, as JavaScript counts.
    time: u64,
    size: u64,
    /// Whether it stays when there is no room for old clips.
    kept: bool,
}

/// All clips, the newest first.
#[tauri::command]
pub async fn clips(app: State<'_, App>) -> Result<Vec<Clip>> {
    let (folder, marks) = (app.clips(), app.paths.kept.clone());
    background(
        move || match list(&folder, &Kept::load(&marks).unwrap_or_default()) {
            Ok(clips) => Ok(clips),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("Папка {} не читается: {e}", folder.display())),
        },
    )
    .await
}

fn list(folder: &Path, kept: &Kept) -> io::Result<Vec<Clip>> {
    let mut clips = Vec::new();
    for entry in fs::read_dir(folder)?.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let game = entry.file_name().to_string_lossy().into_owned();
            // A folder that cannot be read does not hide the others.
            if game != EXPORTS
                && let Ok(entries) = fs::read_dir(entry.path())
            {
                clips.extend(
                    entries
                        .flatten()
                        .filter_map(|entry| clip(&entry, &game, kept)),
                );
            }
        } else {
            clips.extend(clip(&entry, "", kept));
        }
    }
    clips.sort_by_key(|clip| std::cmp::Reverse(clip.time));
    Ok(clips)
}

fn clip(entry: &fs::DirEntry, game: &str, kept: &Kept) -> Option<Clip> {
    let path = entry.path();
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let data = entry.metadata().ok()?;
    if !data.is_file() || !["mp4", "mkv"].contains(&extension.as_str()) {
        return None;
    }
    let modified = data.modified().ok()?;
    if is_growing(&path, modified) {
        return None;
    }
    let time = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(Clip {
        name: path.file_stem()?.to_string_lossy().into_owned(),
        game: game.into(),
        time: time.as_millis() as u64,
        size: data.len(),
        kept: kept.has(&path, &data),
        path,
    })
}

/// Whether the recorder is still writing the file: then it cannot be opened without letting
/// others write. Old files are not opened, there may be thousands.
fn is_growing(path: &Path, modified: SystemTime) -> bool {
    let is_old = SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > FRESH);
    !is_old
        && fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(path)
            .is_err()
}

/// Reads `kind` of a clip from the cache, or makes and keeps it. A clip that has changed is a
/// different one.
fn cached(
    folder: &Path,
    clip: &Path,
    kind: &str,
    make: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let data = fs::metadata(clip).map_err(|e| e.to_string())?;
    let mut hasher = DefaultHasher::new();
    (clip, data.len(), data.modified().ok()).hash(&mut hasher);
    let file = folder.join(format!("{:016x}.{kind}", hasher.finish()));
    if let Ok(made) = fs::read(&file) {
        return Ok(made);
    }
    let made = make()?;
    // Without the cache it only takes longer next time. Half a file would be taken for a whole one.
    let _ = fs::create_dir_all(folder);
    if fs::write(&file, &made).is_err() {
        let _ = fs::remove_file(&file);
    }
    Ok(made)
}

/// Removes what has been kept too long. It is made again when needed.
pub fn clean(folder: &Path) {
    let old = |entry: &fs::DirEntry| {
        let time = entry.metadata().and_then(|data| data.modified());
        time.is_ok_and(|t| {
            SystemTime::now()
                .duration_since(t)
                .is_ok_and(|age| age > KEEP)
        })
    };
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if old(&entry) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn info(previews: &Path, clip: &Path) -> Result<Info> {
    let json = cached(previews, clip, "json", || {
        let info = ffmpeg::probe(clip)?;
        serde_json::to_vec(&info).map_err(|e| e.to_string())
    })?;
    serde_json::from_slice(&json).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn clip_info(app: State<'_, App>, path: String) -> Result<Info> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&path)?);
    background(move || info(&previews, &clip)).await
}

/// A picture from second `at`, or from the middle, as JPEG. Only the latter is kept.
#[tauri::command]
pub async fn clip_picture(app: State<'_, App>, path: String, at: Option<f64>) -> Result<Response> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&path)?);
    background(move || {
        let middle = info(&previews, &clip)?.length / 2.0;
        let make = || {
            let mut ffmpeg = ffmpeg::command("ffmpeg.exe")?;
            let second = at.unwrap_or(middle).to_string();
            ffmpeg.args(["-ss", &second, "-i"]).arg(&clip);
            ffmpeg.args(["-frames:v", "1", "-vf", "scale=720:-2", "-q:v", "4"]);
            ffmpeg::output(ffmpeg.args(["-c:v", "mjpeg", "-f", "image2pipe", "-"]))
        };
        match at {
            Some(_) => make(),
            None => cached(&previews, &clip, "jpg", make),
        }
        .map(Response::new)
    })
    .await
}

/// How loud each lane is over time: `COLUMNS` bytes for the first lane, then for the next.
#[tauri::command]
pub async fn clip_waves(app: State<'_, App>, path: String) -> Result<Response> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&path)?);
    background(move || {
        let info = info(&previews, &clip)?;
        cached(&previews, &clip, "waves", || waves(&clip, &info)).map(Response::new)
    })
    .await
}

fn waves(clip: &Path, info: &Info) -> Result<Vec<u8>> {
    let lanes = info.lanes.len();
    if lanes == 0 {
        return Ok(Vec::new());
    }
    let mono = format!("aresample={WAVE_RATE},aformat=channel_layouts=mono");
    let filter = side_by_side(info, &mono);
    let mut ffmpeg = ffmpeg::command("ffmpeg.exe")?;
    ffmpeg.arg("-vn").arg("-i").arg(clip);
    ffmpeg.args(["-filter_complex", &filter, "-map", "[out]"]);
    let mut child = ffmpeg::start(ffmpeg.args(["-f", "s16le", "-"]))?;
    let mut sound = child.stdout.take().expect("it is piped");

    let total = (info.length * WAVE_RATE as f64).max(1.0);
    let mut peaks = vec![0u16; lanes * COLUMNS];
    let mut block = vec![0; WAVE_RATE * lanes * 2];
    let mut at = 0usize;
    loop {
        let read = fill(&mut sound, &mut block).map_err(|e| e.to_string())?;
        for moment in block[..read].chunks_exact(lanes * 2) {
            let column = ((at as f64 / total * COLUMNS as f64) as usize).min(COLUMNS - 1);
            for (lane, sample) in moment.chunks_exact(2).enumerate() {
                let level = i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs();
                let peak = &mut peaks[lane * COLUMNS + column];
                *peak = level.max(*peak);
            }
            at += 1;
        }
        if read < block.len() {
            break;
        }
    }
    if !child.wait().is_ok_and(|status| status.success()) {
        return Err("Звук клипа не читается.".into());
    }
    // The square root lets quiet speech show next to gunfire.
    let height = |peak: u16| ((peak as f32 / 32768.0).sqrt() * 255.0) as u8;
    Ok(peaks.into_iter().map(height).collect())
}

/// The picture that colours are taken from. Its shape does not matter.
const SMALL: (usize, usize) = (16, 9);

/// The colours of a clip, one for each keyframe: the second it begins at as a 32-bit float, then
/// red, green, blue and an empty byte.
#[tauri::command]
pub async fn clip_colours(app: State<'_, App>, path: String) -> Result<Response> {
    let (previews, clip) = (app.paths.previews.clone(), app.clip(&path)?);
    background(move || cached(&previews, &clip, "colours", || colours(&clip)).map(Response::new))
        .await
}

fn colours(clip: &Path) -> Result<Vec<u8>> {
    let (width, height) = SMALL;
    let mut ffmpeg = ffmpeg::command("ffmpeg.exe")?;
    // Only keyframes are read from the disk at all: that alone makes it three times as fast.
    ffmpeg.args(["-v", "info", "-nostats", "-discard:v", "nokey"]);
    ffmpeg.args(["-skip_frame", "nokey", "-i"]).arg(clip);
    let filter = format!("scale={width}:{height}:flags=area,showinfo=checksum=0");
    ffmpeg.args(["-map", "0:v:0", "-vf", &filter]);
    ffmpeg.args(["-fps_mode", "passthrough", "-pix_fmt", "rgb24"]);
    let (pictures, messages) = ffmpeg::output_and_messages(ffmpeg.args(["-f", "rawvideo", "-"]))?;
    let pictures = pictures.chunks_exact(width * height * 3);
    let stripes = times(&messages).zip(pictures).flat_map(|(time, picture)| {
        let [red, green, blue] = colour(picture);
        let [a, b, c, d] = time.to_le_bytes();
        [a, b, c, d, red, green, blue, 0]
    });
    Ok(stripes.collect())
}

/// The seconds that the filter `showinfo` tells for each picture.
fn times(messages: &str) -> impl Iterator<Item = f32> {
    messages.lines().filter_map(|line| {
        let (_, time) = line.split_once(" pts_time:")?;
        time.split_whitespace().next()?.parse().ok()
    })
}

/// One colour for a picture. The plain average of a game is nearly always a greyish brown, so
/// that lively points count for more.
fn colour(picture: &[u8]) -> [u8; 3] {
    let (mut sum, mut total) = ([0.0; 3], 0.0);
    for point in picture.as_chunks::<3>().0 {
        let (low, high) = (point.iter().min(), point.iter().max());
        let lively = f32::from(high.unwrap_or(&0) - low.unwrap_or(&0)) / 255.0;
        let weight = 0.02 + lively * lively;
        for (sum, part) in sum.iter_mut().zip(point) {
            *sum += f32::from(*part) * weight;
        }
        total += weight;
    }
    sum.map(|sum| (sum / f32::max(total, f32::MIN_POSITIVE)).round() as u8)
}

/// A filter that puts the lanes next to each other as channels of one sound, `[out]`, each one
/// first going through `each`.
pub fn side_by_side(info: &Info, each: &str) -> String {
    let mut filter = String::new();
    for (index, lane) in info.lanes.iter().enumerate() {
        filter += &format!("[0:a:{}]{each}[l{index}];", lane.track);
    }
    for index in 0..info.lanes.len() {
        filter += &format!("[l{index}]");
    }
    match info.lanes.len() {
        1 => filter + "anull[out]",
        count => filter + &format!("amerge=inputs={count}[out]"),
    }
}

/// Reads until `block` is full or the source has ended.
pub fn fill(source: &mut impl Read, block: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < block.len() {
        match source.read(&mut block[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    Ok(filled)
}

#[tauri::command]
pub async fn clip_delete(app: State<'_, App>, path: String) -> Result<()> {
    let clip = app.clip(&path)?;
    background(move || discard(&clip)).await
}

/// Puts a clip into the recycle bin.
pub fn discard(clip: &Path) -> Result<()> {
    if room::discard(clip) {
        Ok(())
    } else {
        Err("Файл не удалился. Возможно, он открыт в другой программе.".into())
    }
}

/// Lets a clip stay when old ones go to make room, or takes that back.
#[tauri::command]
pub async fn clip_mark(app: State<'_, App>, path: String, keep: bool) -> Result<()> {
    let (marks, clip) = (app.paths.kept.clone(), app.clip(&path)?);
    background(move || Kept::set(&marks, &clip, keep).map_err(|e| e.to_string())).await
}

#[tauri::command]
pub async fn clip_reveal(app: State<'_, App>, path: String) -> Result<()> {
    let clip = app.clip(&path)?;
    background(move || shell::reveal(&clip)).await
}

#[tauri::command]
pub async fn clips_open(app: State<'_, App>) -> Result<()> {
    let folder = app.clips();
    background(move || {
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        shell::open(&folder)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lively_point_outweighs_many_dull_ones() {
        let mut picture = [[90, 80, 70]; 9];
        assert_eq!(colour(picture.as_flattened()), [90, 80, 70]);
        picture[4] = [255, 40, 0];
        let [red, green, blue] = colour(picture.as_flattened());
        assert!(red > 220 && green < 60 && blue < 30, "{red} {green} {blue}");
        assert_eq!(colour(&[]), [0, 0, 0]);
    }

    #[test]
    fn times_are_read_from_what_ffmpeg_says() {
        let messages = "Input #0, mov, from 'a pts_time.mp4':\n\
            [Parsed_showinfo_1 @ 0] n:   0 pts:      0 pts_time:0       duration: 256\n\
            [Parsed_showinfo_1 @ 0] n:   1 pts:  30208 pts_time:1.966667 duration: 256\n";
        assert!(times(messages).eq([0.0, 1.966_667]));
    }

    #[test]
    fn clips_are_found_in_the_folders_of_games() {
        let folder = std::env::temp_dir().join(format!("limerecord-clips-{}", std::process::id()));
        for (game, file) in [
            ("Hades", "a.mp4"),
            ("Hades", "notes.txt"),
            ("GTA", "b.MKV"),
            (EXPORTS, "c.mp4"),
            ("", "d.mp4"),
        ] {
            fs::create_dir_all(folder.join(game)).unwrap();
            fs::write(folder.join(game).join(file), "x").unwrap();
        }
        // Still being recorded.
        let growing = fs::File::create(folder.join("e.mp4")).unwrap();
        let mut found: Vec<_> = list(&folder, &Kept::default())
            .unwrap()
            .into_iter()
            .map(|clip| (clip.game, clip.name))
            .collect();
        found.sort();
        drop(growing);
        fs::remove_dir_all(&folder).unwrap();
        let wanted = [("", "d"), ("GTA", "b"), ("Hades", "a")];
        assert_eq!(found, wanted.map(|(g, n)| (g.to_string(), n.to_string())));
    }
}
