//! Where the programs keep their files.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, io};

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use crate::settings::Settings;

/// The log starts afresh when it has grown past this.
const LOG_LIMIT: u64 = 1 << 20;

#[derive(Debug, Clone)]
pub struct Paths {
    pub settings: PathBuf,
    /// Which clips stay although there is no room for them.
    pub kept: PathBuf,
    pub log: PathBuf,
    /// Long replays until they are saved or outdated.
    pub buffer: PathBuf,
    /// Pictures and lengths of the clips in the list.
    pub previews: PathBuf,
    /// What GitHub said about new versions, and their installer.
    pub updates: PathBuf,
    /// What the user sends when something does not work.
    pub report: PathBuf,
    /// Given with `--data`.
    folder: Option<PathBuf>,
}

impl Paths {
    /// Everything in `folder`, or in the user's folders for application data.
    pub fn new(folder: Option<PathBuf>) -> io::Result<Self> {
        let user = |name: &str| {
            env::var_os(name)
                .map(|path| PathBuf::from(path).join("LimeRecord"))
                .ok_or_else(|| io::Error::other(format!("{name} is not set")))
        };
        // The other program may be started from another folder.
        let folder = folder.map(std::path::absolute).transpose()?;
        let (roaming, local) = match &folder {
            Some(folder) => (folder.clone(), folder.clone()),
            None => (user("APPDATA")?, user("LOCALAPPDATA")?),
        };
        fs::create_dir_all(&roaming)?;
        fs::create_dir_all(&local)?;
        let paths = Self {
            settings: roaming.join("settings.toml"),
            kept: roaming.join("kept.txt"),
            log: local.join("log.txt"),
            buffer: local.join("buffer"),
            previews: local.join("previews"),
            updates: local.join("updates"),
            report: local.join("LimeRecord отчёт.txt"),
            folder,
        };
        if fs::metadata(&paths.log).is_ok_and(|m| m.len() > LOG_LIMIT) {
            let _ = fs::remove_file(&paths.log);
        }
        Ok(paths)
    }

    /// Takes `--data FOLDER` from the command line.
    pub fn from_arguments() -> Result<Self, String> {
        let mut args = env::args_os().skip(1);
        let folder = match args.next() {
            Some(arg) if arg == "--data" => {
                Some(args.next().ok_or("после --data нужна папка")?.into())
            }
            Some(arg) => return Err(format!("неизвестный параметр {}", arg.display())),
            None => None,
        };
        Self::new(folder).map_err(|e| e.to_string())
    }

    /// Starts the other program, which lies in the same folder, with the same files.
    pub fn start(&self, program: &str) -> io::Result<()> {
        let mut command = Command::new(beside(program)?);
        if let Some(folder) = &self.folder {
            command.arg("--data").arg(folder);
        }
        command.spawn().map(|_| ())
    }

    pub fn log(&self, line: &str) {
        let file = OpenOptions::new().create(true).append(true).open(&self.log);
        if let Ok(mut file) = file {
            // In one piece, because several threads write here.
            let line = format!("{} {line}\n", time_name());
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// A program in the folder of this one.
pub fn beside(program: &str) -> io::Result<PathBuf> {
    Ok(env::current_exe()?.with_file_name(program))
}

/// Where the folders of the games are.
pub fn clips(settings: &Settings) -> PathBuf {
    match settings.files.folder.as_str() {
        "" => videos().unwrap_or_default().join("LimeRecord"),
        folder => folder.into(),
    }
}

/// The user's folder for videos.
fn videos() -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let text = String::from_utf16_lossy(path.as_wide());
        CoTaskMemFree(Some(path.as_ptr() as *const _));
        Some(text.into())
    }
}

/// The local time in a form that suits file names.
pub fn time_name() -> String {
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

/// A path that is still free, such as `Откат 2026-12-24 15-30-12.mp4`.
pub fn new_file(folder: &Path, name: &str, extension: &str) -> PathBuf {
    (1..)
        .map(|number| match number {
            1 => folder.join(format!("{name}.{extension}")),
            _ => folder.join(format!("{name} ({number}).{extension}")),
        })
        .find(|path| !path.exists())
        .expect("one of the names is free")
}
