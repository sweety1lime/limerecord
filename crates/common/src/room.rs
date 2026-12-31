//! Room for the clips. Old ones go into the recycle bin when they take more than the user gives
//! them, but only files these programs have made, and none that the user cares about.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, io};

use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
    SHFileOperationW,
};
use windows::core::PCWSTR;

use crate::paths::{self, Paths};
use crate::settings::{Settings, replace};

/// Folder for what has been made ready to send. It is not listed among the clips.
pub const EXPORTS: &str = "Для отправки";
/// What the names of the files in there end with, in brackets.
pub const PURPOSES: [&str; 4] = ["Discord", "Telegram", "полное качество", "вертикальное"];

/// Nothing younger goes: last night's clips may not even have been looked at.
const YOUNG: Duration = Duration::from_secs(24 * 60 * 60);
const GIGABYTE: u64 = 1_000_000_000;

/// The clips that the user wants to keep, whatever room they take.
#[derive(Debug, Default, PartialEq)]
pub struct Kept(Vec<Mark>);

/// A clip is known by its path, and when it has been moved or renamed by its size and its time.
#[derive(Debug, Clone, PartialEq)]
struct Mark {
    size: u64,
    /// Of the last change, in units of 100 ns since 1970.
    time: u128,
    path: PathBuf,
}

impl Mark {
    fn new(path: &Path, data: &fs::Metadata) -> io::Result<Self> {
        let time = data.modified()?.duration_since(UNIX_EPOCH);
        Ok(Self {
            size: data.len(),
            time: time.unwrap_or_default().as_nanos() / 100,
            path: path.into(),
        })
    }

    fn is(&self, other: &Self) -> bool {
        let lower = |path: &Path| path.to_string_lossy().to_lowercase();
        (self.size, self.time) == (other.size, other.time)
            || lower(&self.path) == lower(&other.path)
    }

    fn read(line: &str) -> Option<Self> {
        let mut parts = line.splitn(3, '\t');
        Some(Self {
            size: parts.next()?.parse().ok()?,
            time: parts.next()?.parse().ok()?,
            path: parts.next()?.into(),
        })
    }
}

impl Kept {
    /// A file that cannot be understood is an error. Taken for an empty one it would cost clips.
    pub fn load(file: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let marks: Option<Vec<_>> = text.lines().map(Mark::read).collect();
        let broken = || io::Error::other(format!("{} is broken", file.display()));
        marks.map(Self).ok_or_else(broken)
    }

    pub fn has(&self, clip: &Path, data: &fs::Metadata) -> bool {
        Mark::new(clip, data).is_ok_and(|clip| self.0.iter().any(|mark| mark.is(&clip)))
    }

    /// Marks a clip or takes the mark away, in the file too.
    pub fn set(file: &Path, clip: &Path, keep: bool) -> io::Result<()> {
        let mut kept = Self::load(file)?;
        let clip = Mark::new(clip, &fs::metadata(clip)?)?;
        kept.0.retain(|mark| !mark.is(&clip));
        if keep {
            kept.0.push(clip);
        }
        let line = |mark: &Mark| format!("{}\t{}\t{}\n", mark.size, mark.time, mark.path.display());
        replace(file, &kept.0.iter().map(line).collect::<String>())
    }
}

/// Whether the recorder has named the file: `Откат 2026-12-24 15-30-12`, perhaps with ` (2)`. A
/// clip with another name matters to someone.
fn is_from_recorder(name: &str) -> bool {
    let Some(rest) = ["Откат ", "Запись "]
        .iter()
        .find_map(|kind| name.strip_prefix(kind))
    else {
        return false;
    };
    let (time, number) = rest.split_once(" (").unwrap_or((rest, "2)"));
    let shape: String = time
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    shape == "0000-00-00 00-00-00" && number.strip_suffix(')').is_some_and(is_number)
}

/// Whether the window has made the file for sending: `... (Discord)`, perhaps with ` 2`.
fn is_export(name: &str) -> bool {
    let name = match name.rsplit_once(' ') {
        Some((name, number)) if is_number(number) => name,
        _ => name,
    };
    PURPOSES
        .iter()
        .any(|purpose| name.ends_with(&format!(" ({purpose})")))
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

struct Old {
    path: PathBuf,
    size: u64,
    time: SystemTime,
}

/// What may go, the oldest first.
fn ordinary(folder: &Path, kept: &Kept) -> io::Result<Vec<Old>> {
    let mut found = Vec::new();
    let mut look = |folder: &Path, is_ordinary: fn(&str) -> bool| -> io::Result<Vec<PathBuf>> {
        let mut folders = Vec::new();
        for entry in fs::read_dir(folder)?.flatten() {
            let (path, Ok(data)) = (entry.path(), entry.metadata()) else {
                continue;
            };
            if data.is_dir() {
                folders.push(path);
                continue;
            }
            let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            let is_video = extension == "mp4" || extension == "mkv";
            if data.is_file() && is_video && is_ordinary(&name) && !kept.has(&path, &data) {
                found.push(Old {
                    size: data.len(),
                    time: data.modified()?,
                    path,
                });
            }
        }
        Ok(folders)
    };
    for game in look(folder, is_from_recorder)? {
        let is_exports = game.file_name().is_some_and(|name| name == EXPORTS);
        // A folder that cannot be read does not matter to the others.
        let _ = look(
            &game,
            if is_exports {
                is_export
            } else {
                is_from_recorder
            },
        );
    }
    found.sort_by_key(|old| old.time);
    Ok(found)
}

/// What the clips that may go take, and what of it is over the limit.
#[derive(Debug, Default, PartialEq, serde::Serialize)]
pub struct Room {
    /// Bytes, without what the user keeps.
    pub taken: u64,
    /// Bytes that go now, and which files.
    pub over: u64,
    pub files: Vec<PathBuf>,
}

/// Looks what of `folder` is over the limit. Nothing is ever over a limit of 0.
pub fn measure(folder: &Path, kept: &Kept, limit_gb: u32) -> io::Result<Room> {
    let all = ordinary(folder, kept)?;
    let taken = all.iter().map(|old| old.size).sum();
    let mut room = Room {
        taken,
        ..Room::default()
    };
    if limit_gb == 0 {
        return Ok(room);
    }
    let limit = u64::from(limit_gb) * GIGABYTE;
    let now = SystemTime::now();
    for Old { path, size, time } in all {
        // A clip from the future has a wrong clock behind it, so nobody knows its age.
        let is_young = now.duration_since(time).is_ok_and(|age| age < YOUNG) || time > now;
        if taken - room.over <= limit || is_young {
            break;
        }
        room.over += size;
        room.files.push(path);
    }
    Ok(room)
}

/// Puts what is over the limit into the recycle bin.
pub fn tidy(paths: &Paths, settings: &Settings) {
    let limit = settings.files.limit_gb;
    if limit == 0 {
        return;
    }
    let folder = paths::clips(settings);
    let files = Kept::load(&paths.kept).and_then(|kept| measure(&folder, &kept, limit));
    let files = match files {
        Ok(room) => room.files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => return paths.log(&format!("no room made: {e}")),
    };
    for file in files {
        // The user may have marked it a moment ago.
        let is_kept = Kept::load(&paths.kept)
            .and_then(|kept| Ok(kept.has(&file, &fs::metadata(&file)?)))
            .unwrap_or(true);
        if is_kept {
            continue;
        }
        // One that is open somewhere stays until the next time.
        let done = if discard(&file) { "" } else { "not " };
        paths.log(&format!("{done}discarded for room: {}", file.display()));
    }
}

/// A list of one path as the shell takes it, ended by two NULs.
pub fn list(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0, 0]).collect()
}

/// Moves a file to the recycle bin and tells whether it worked. Tests do not fill the bin of
/// whoever runs them.
pub fn discard(path: &Path) -> bool {
    if crate::is_hidden() {
        return fs::remove_file(path).is_ok();
    }
    let from = list(path);
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut operation) };
    code == 0 && !operation.fAnyOperationsAborted.as_bool()
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder =
                std::env::temp_dir().join(format!("limerecord-{name}-{}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        /// A file that takes gigabytes only by name. `days` ago it was changed for the last time.
        fn file(&self, path: &str, gigabytes: u64, days: u64) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = File::create(&path).unwrap();
            sparse(&file);
            file.set_len(gigabytes * GIGABYTE).unwrap();
            let age = Duration::from_secs(days * 24 * 60 * 60 + 60);
            file.set_modified(SystemTime::now() - age).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sparse(file: &File) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::IO::DeviceIoControl;
        use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
        let mut read = 0;
        unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_SET_SPARSE,
                None,
                0,
                None,
                0,
                Some(&mut read),
                None,
            )
            .unwrap();
        }
    }

    #[test]
    fn only_names_that_the_programs_give_are_ordinary() {
        for name in [
            "Откат 2026-12-24 15-30-12",
            "Запись 2026-12-24 15-30-12 (2)",
        ] {
            assert!(is_from_recorder(name), "{name}");
        }
        for name in [
            "Клатч",
            "Откат 2026-12-24 15-30-12 клатч",
            "Откат 2026-12-24 15-30-12 (клатч)",
            "Откат 2026-12-24",
            "Мой Откат 2026-12-24 15-30-12",
            "Откат 2026-12-24 15-30-12 (2) копия",
        ] {
            assert!(!is_from_recorder(name), "{name}");
        }
        assert!(is_export("Клатч (Discord)"));
        assert!(is_export("Нарезка 2026-12-31 23-35-34 (Telegram)"));
        assert!(is_export("Откат 2026-12-24 15-30-12 (полное качество) 3"));
        assert!(!is_export("Клатч"));
        assert!(!is_export("Клатч 2"));
    }

    #[test]
    fn the_oldest_go_first_and_only_as_many_as_needed() {
        let folder = Folder::new("room");
        let oldest = folder.file("GTA/Откат 2026-12-01 10-00-00.mp4", 4, 30);
        let export = folder.file("Для отправки/Клатч (Discord).mp4", 1, 20);
        folder.file("Hades/Запись 2026-12-20 10-00-00.mkv", 4, 10);
        folder.file("Откат 2026-12-30 10-00-00.mp4", 4, 2);
        // Not made by these programs, or named by the user.
        folder.file("GTA/Клатч.mp4", 50, 40);
        folder.file("Для отправки/отпуск.mp4", 50, 40);
        folder.file("GTA/Откат 2026-12-01 10-00-00.txt", 50, 40);
        folder.file("GTA/глубже/Откат 2026-12-01 10-00-00.mp4", 50, 40);

        let measure = |limit| measure(&folder.0, &Kept::default(), limit).unwrap();
        assert_eq!(measure(0).taken, 13 * GIGABYTE);
        assert_eq!(measure(0).files, Vec::<PathBuf>::new());
        assert_eq!(measure(13).files, Vec::<PathBuf>::new());
        assert_eq!(measure(12).files, std::slice::from_ref(&oldest));
        assert_eq!(measure(8).files, [oldest, export]);
        assert_eq!(measure(8).over, 5 * GIGABYTE);
    }

    #[test]
    fn the_clips_of_the_last_day_stay() {
        let folder = Folder::new("young");
        folder.file("GTA/Откат 2026-12-31 10-00-00.mp4", 40, 0);
        let old = folder.file("GTA/Откат 2026-12-29 10-00-00.mp4", 1, 2);
        let room = measure(&folder.0, &Kept::default(), 20).unwrap();
        assert_eq!(room.files, [old]);
        assert_eq!(room.over, GIGABYTE);
    }

    #[test]
    fn a_kept_clip_stays_under_any_name() {
        let folder = Folder::new("kept");
        let marks = folder.0.join("kept.txt");
        let clip = folder.file("GTA/Откат 2026-12-01 10-00-00.mp4", 2, 30);
        let has = |clip: &Path| {
            let kept = Kept::load(&marks).unwrap();
            kept.has(clip, &fs::metadata(clip).unwrap())
        };
        assert!(!has(&clip));
        Kept::set(&marks, &clip, true).unwrap();
        Kept::set(&marks, &clip, true).unwrap();
        assert_eq!(Kept::load(&marks).unwrap().0.len(), 1);
        assert!(has(&clip));
        assert_eq!(
            measure(&folder.0, &Kept::load(&marks).unwrap(), 1).unwrap(),
            Room::default()
        );

        // Moved by hand it is still the same.
        let moved = folder.0.join("Откат 2026-12-01 10-00-00 (2).mp4");
        fs::rename(&clip, &moved).unwrap();
        assert!(has(&moved));
        // So is one that has become a piece of itself.
        fs::write(&clip, "shorter").unwrap();
        assert!(has(&clip));

        Kept::set(&marks, &moved, false).unwrap();
        assert!(!has(&moved));
        // Marks that cannot be read must not mean that there are none.
        fs::write(&marks, "1\t2").unwrap();
        assert!(Kept::load(&marks).is_err());
    }
}
