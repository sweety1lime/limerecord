//! FFmpeg's programs, which do everything here that touches video and sound.

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

use limerecord_common::paths;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

use crate::Result;

pub struct Encoder {
    /// Its name and what suits games.
    pub options: &'static [&'static str],
    /// Added for speed where quality matters less.
    pub fast: &'static [&'static str],
}

/// Encoders of H.264, which plays everywhere, from the fastest down to the one that always works.
const ENCODERS: [Encoder; 5] = [
    Encoder {
        options: &["h264_nvenc", "-preset", "p4", "-rc", "vbr"],
        fast: &["-preset", "p1"],
    },
    Encoder {
        options: &["h264_amf", "-quality", "balanced", "-rc", "vbr_peak"],
        fast: &["-quality", "speed"],
    },
    Encoder {
        options: &["h264_qsv", "-preset", "medium"],
        fast: &["-preset", "veryfast"],
    },
    Encoder {
        options: &["h264_mf", "-rate_control", "pc_vbr"],
        fast: &[],
    },
    Encoder {
        options: &["libopenh264"],
        fast: &[],
    },
];

/// A program from FFmpeg, quiet and behind everything else the computer does.
pub fn command(program: &str) -> Result<Command> {
    let mut path = paths::beside(program).map_err(|e| e.to_string())?;
    if cfg!(test) {
        // Tests lie in a folder of their own beside the programs.
        path = path.with_file_name("..").join(program);
    }
    let mut command = Command::new(path);
    command
        .creation_flags((CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS).0)
        .args(["-v", "error"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(command)
}

/// Lets a program run like any other, because someone is waiting for each second of it.
pub fn hurry(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW.0);
}

/// Starts a program that ends with this one, whichever way this one ends.
pub fn start(command: &mut Command) -> Result<Child> {
    /// Handles are plain numbers, valid in every thread.
    struct Job(HANDLE);
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}
    static JOB: OnceLock<Option<Job>> = OnceLock::new();

    let job = JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
        .ok()?;
        Some(Job(job))
    });
    let child = command.spawn().map_err(|e| {
        let program = Path::new(command.get_program());
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        format!("Не запускается {name}: {e}")
    })?;
    if let Some(Job(job)) = job {
        let _ = unsafe { AssignProcessToJobObject(*job, HANDLE(child.as_raw_handle())) };
    }
    Ok(child)
}

/// Runs a program to its end and returns what it prints.
pub fn output(command: &mut Command) -> Result<Vec<u8>> {
    output_and_messages(command).map(|(out, _)| out)
}

/// The same with what it says besides, which `-v` makes more than errors.
pub fn output_and_messages(command: &mut Command) -> Result<(Vec<u8>, String)> {
    let mut child = start(command.stderr(Stdio::piped()))?;
    let (mut out, mut errors) = (Vec::new(), String::new());
    let mut stderr = child.stderr.take().expect("it is piped");
    let mut stdout = child.stdout.take().expect("it is piped");
    // Read side by side, or a full pipe would stop the program.
    std::thread::scope(|scope| {
        scope.spawn(|| stderr.read_to_string(&mut errors));
        let _ = stdout.read_to_end(&mut out);
    });
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok((out, errors))
    } else {
        Err(last_line(&errors))
    }
}

/// The last thing FFmpeg says is usually the reason.
pub fn last_line(errors: &str) -> String {
    if errors.contains("No space left on device") {
        return "На диске кончилось место. Освободи его и попробуй снова.".into();
    }
    match errors.lines().rfind(|line| !line.trim().is_empty()) {
        Some(line) => format!("FFmpeg: {}", line.trim()),
        None => "FFmpeg остановился без объяснений".into(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Info {
    /// Seconds.
    pub length: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub hevc: bool,
    /// Sounds that can be mixed.
    pub lanes: Vec<Lane>,
    /// Moments marked while recording, in seconds. What was read before there were any has none.
    #[serde(default)]
    pub marks: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Lane {
    /// Number among the sound tracks of the file.
    pub track: usize,
    pub name: String,
}

pub fn probe(path: &Path) -> Result<Info> {
    let json = output(
        command("ffprobe.exe")?
            .args(["-show_entries", "format=duration"])
            .args(["-show_streams", "-show_chapters", "-of", "json"])
            .arg(path),
    )
    .map_err(|_| "Похоже, файл повреждён.")?;
    read_probe(&json).ok_or_else(|| "В файле нет видео.".into())
}

fn read_probe(json: &[u8]) -> Option<Info> {
    let json: serde_json::Value = serde_json::from_slice(json).ok()?;
    let streams = json["streams"].as_array()?;
    let of = |kind: &'static str| streams.iter().filter(move |s| s["codec_type"] == kind);
    let video = of("video").next()?;
    let (frames, seconds) = video["avg_frame_rate"].as_str()?.split_once('/')?;
    let names = of("audio").map(|stream| {
        let tags = &stream["tags"];
        ["title", "name", "handler_name"]
            .into_iter()
            .find_map(|key| tags[key].as_str())
            .unwrap_or_default()
            .to_string()
    });
    let chapters = json["chapters"].as_array().into_iter().flatten();
    // One always begins with the clip. Of a clip that has been cut it may be what is left of a mark
    // from before.
    let marks = chapters
        .filter_map(|chapter| chapter["start_time"].as_str()?.parse().ok())
        .filter(|start| *start > 0.0);
    Some(Info {
        length: json["format"]["duration"].as_str()?.parse().ok()?,
        width: video["width"].as_u64()? as u32,
        height: video["height"].as_u64()? as u32,
        fps: frames.parse::<f64>().ok()? / seconds.parse::<f64>().ok()?.max(1.0),
        hevc: video["codec_name"] == "hevc",
        lanes: lanes(names.collect()),
        marks: marks.collect(),
    })
}

/// The first track of a recording is all the others together, so it is left out.
fn lanes(names: Vec<String>) -> Vec<Lane> {
    let mixed = names.len() > 1 && names[0] == "Mix";
    names
        .into_iter()
        .enumerate()
        .skip(mixed as usize)
        .map(|(track, name)| Lane {
            track,
            name: match name.as_str() {
                "Game" => "Игра".into(),
                "Voice chat" => "Голосовой чат".into(),
                "Microphone" => "Микрофон".into(),
                "Other" => "Остальное".into(),
                "" | "SoundHandler" | "Mix" => "Звук".into(),
                _ => name,
            },
        })
        .collect()
}

/// What this computer can do in hardware. Found out by trying, once.
pub struct Hardware {
    pub encoder: &'static Encoder,
    /// Options in front of the input.
    pub decoder: &'static [&'static str],
}

pub fn hardware() -> &'static Hardware {
    static HARDWARE: OnceLock<Hardware> = OnceLock::new();
    HARDWARE.get_or_init(|| {
        let works = |before: &[&str], encoder: &[&str]| {
            let picture = "color=size=640x360:rate=30:duration=0.2,format=nv12";
            command("ffmpeg.exe")
                .and_then(|mut ffmpeg| {
                    let ffmpeg = ffmpeg.args(before).args(["-f", "lavfi", "-i", picture]);
                    output(ffmpeg.args(encoder).args(["-f", "null", "-"]))
                })
                .is_ok()
        };
        let encoder = ENCODERS.iter().find(|encoder| {
            let options: Vec<&str> = ["-b:v", "1M", "-c:v"]
                .into_iter()
                .chain(encoder.options.iter().copied())
                .collect();
            works(&[], &options)
        });
        Hardware {
            encoder: encoder.unwrap_or(&ENCODERS[ENCODERS.len() - 1]),
            decoder: if works(&["-init_hw_device", "d3d11va"], &[]) {
                &["-hwaccel", "d3d11va"]
            } else {
                &[]
            },
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_offers_its_tracks_without_the_mix() {
        let names = ["Mix", "Game", "Voice chat", "Microphone", "Other"];
        let lanes = lanes(names.map(String::from).into());
        let tracks: Vec<_> = lanes.iter().map(|l| (l.track, l.name.as_str())).collect();
        assert_eq!(
            tracks,
            [
                (1, "Игра"),
                (2, "Голосовой чат"),
                (3, "Микрофон"),
                (4, "Остальное")
            ]
        );
    }

    #[test]
    fn other_files_offer_what_they_have() {
        assert_eq!(lanes(vec![]), []);
        let one = lanes(vec!["SoundHandler".into()]);
        assert_eq!((one[0].track, one[0].name.as_str()), (0, "Звук"));
        assert_eq!(lanes(vec!["Commentary".into(), "".into()]).len(), 2);
    }

    #[test]
    fn probing_needs_a_picture() {
        let json = br#"{"streams":[
            {"codec_type":"video","codec_name":"hevc","width":1920,"height":1080,"avg_frame_rate":"60/1"},
            {"codec_type":"audio","tags":{"handler_name":"Mix"}},
            {"codec_type":"audio","tags":{"handler_name":"Game","name":"Game"}}],
            "chapters":[{"start_time":"0.000000"},{"start_time":"12.500000"}],
            "format":{"duration":"31.68"}}"#;
        let info = read_probe(json).unwrap();
        assert_eq!((info.width, info.height, info.fps), (1920, 1080, 60.0));
        assert!(info.hevc);
        assert_eq!(info.lanes.len(), 1);
        assert_eq!(info.marks, [12.5]);
        assert!(read_probe(br#"{"streams":[],"format":{"duration":"1"}}"#).is_none());
    }
}
