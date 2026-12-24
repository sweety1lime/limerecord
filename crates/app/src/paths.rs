//! Where the program keeps its files.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::{env, io};

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

/// The log starts afresh when it has grown past this.
const LOG_LIMIT: u64 = 1 << 20;

#[derive(Debug, Clone)]
pub struct Paths {
    pub settings: PathBuf,
    pub log: PathBuf,
    /// Long replays until they are saved or outdated.
    pub buffer: PathBuf,
}

impl Paths {
    /// Everything in `folder`, or in the user's folders for application data.
    pub fn new(folder: Option<PathBuf>) -> io::Result<Self> {
        let user = |name: &str| {
            env::var_os(name)
                .map(|path| PathBuf::from(path).join("LimeRecord"))
                .ok_or_else(|| io::Error::other(format!("{name} is not set")))
        };
        let (roaming, local) = match folder {
            // Another program may start this one from another folder.
            Some(folder) => {
                let folder = std::path::absolute(folder)?;
                (folder.clone(), folder)
            }
            None => (user("APPDATA")?, user("LOCALAPPDATA")?),
        };
        fs::create_dir_all(&roaming)?;
        fs::create_dir_all(&local)?;
        let paths = Self {
            settings: roaming.join("settings.toml"),
            log: local.join("log.txt"),
            buffer: local.join("buffer"),
        };
        if fs::metadata(&paths.log).is_ok_and(|m| m.len() > LOG_LIMIT) {
            let _ = fs::remove_file(&paths.log);
        }
        Ok(paths)
    }

    pub fn log(&self, line: &str) {
        let file = OpenOptions::new().create(true).append(true).open(&self.log);
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{} {line}", time_name());
        }
    }
}

/// The user's folder for videos.
pub fn videos() -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let text = String::from_utf16_lossy(path.as_wide());
        CoTaskMemFree(Some(path.as_ptr() as *const _));
        Some(text.into())
    }
}

/// The local time in a form that suits file names.
fn time_name() -> String {
    let SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        wHour: hour,
        wMinute: minute,
        wSecond: second,
        ..
    } = unsafe { GetLocalTime() };
    format!("{year:04}-{month:02}-{day:02} {hour:02}-{minute:02}-{second:02}")
}

/// A name that is still free, such as `Откат 2026-12-24 15-30-12.mp4`.
pub fn new_file(folder: &Path, kind: &str, extension: &str) -> PathBuf {
    let time = time_name();
    (1..)
        .map(|number| match number {
            1 => folder.join(format!("{kind} {time}.{extension}")),
            _ => folder.join(format!("{kind} {time} ({number}).{extension}")),
        })
        .find(|path| !path.exists())
        .expect("one of the names is free")
}
