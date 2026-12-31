//! What the author needs to see when something does not work, in one file to send.

use std::fmt::Write;
use std::path::Path;
use std::{env, fs};

use limerecord_common::paths::{self, Paths};
use limerecord_common::recorder;
use limerecord_common::room::{self, Kept};
use limerecord_common::settings::Settings;
use serde::Serialize;
use tauri::State;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::core::HSTRING;

use crate::{App, Result, background, ffmpeg, is_hidden, settings, shell, update};

/// As much of a mistake in the pages as the log takes.
const LONGEST: usize = 500;

#[derive(Serialize)]
pub struct Made {
    /// Whether it is on the clipboard.
    copied: bool,
}

/// Writes the report and puts it onto the clipboard.
#[tauri::command]
pub async fn report_make(app: State<'_, App>) -> Result<Made> {
    let paths = app.paths.clone();
    background(move || {
        // Notepad of older Windows needs both the mark in front and the carriage returns.
        let text = format!("\u{feff}{}", report(&paths))
            .replace("\r\n", "\n")
            .replace('\n', "\r\n");
        fs::write(&paths.report, text).map_err(|e| format!("Отчёт не сохранился: {e}"))?;
        let copied = !is_hidden() && shell::copy(&paths.report).is_ok();
        Ok(Made { copied })
    })
    .await
}

#[tauri::command]
pub async fn report_reveal(app: State<'_, App>) -> Result<()> {
    let path = app.paths.report.clone();
    background(move || shell::reveal(&path)).await
}

/// A mistake in the pages is of no use to the user, but it belongs into the report.
#[tauri::command]
pub fn page_failed(app: State<App>, what: String) {
    let what: String = what.chars().take(LONGEST).collect();
    app.paths
        .log(&format!("window: {}", what.replace('\n', " | ")));
}

fn report(paths: &Paths) -> String {
    let mut text = format!(
        "Отчёт LimeRecord {}, {}\n\n",
        update::version(),
        paths::time_name()
    );
    let mut line = |name: &str, what: String| {
        let _ = writeln!(text, "{name}: {what}");
    };
    line("Windows", windows_version());
    for (card, monitors) in settings::cards().unwrap_or_default() {
        let monitors = match monitors.join(", ") {
            none if none.is_empty() => "без мониторов".into(),
            some => some,
        };
        line("Видеокарта", format!("{card}, {monitors}"));
    }
    let hardware = ffmpeg::hardware();
    let decoder = hardware.decoder.last().unwrap_or(&"процессором");
    let encoder = hardware.encoder.options[0];
    line("Клипы делает", format!("{encoder}, читает {decoder}"));
    line("Программа записи", format!("{:?}", recorder::state()));

    let settings = Settings::load(&paths.settings);
    let folder = paths::clips(settings.as_ref().unwrap_or(&Settings::default()));
    line("Папка с клипами", folder.display().to_string());
    line("На её диске свободно", free(&folder));
    let kept = Kept::load(&paths.kept);
    let taken = kept.and_then(|kept| room::measure(&folder, &kept, 0));
    line(
        "Откаты и записи занимают",
        match taken {
            Ok(room) => gigabytes(room.taken),
            Err(e) => format!("не узнать: {e}"),
        },
    );
    if let Err(e) = settings {
        line("Ошибка в настройках", e);
    }
    for file in [&paths.settings, &paths.log] {
        let name = file.file_name().unwrap_or_default().display();
        let content = fs::read(file).map_or_else(
            |e| format!("не читается: {e}"),
            |bytes| String::from_utf8_lossy(&bytes).into_owned(),
        );
        let _ = write!(text, "\n===== {name}\n\n{}\n", content.trim());
    }
    match env::var("USERPROFILE") {
        Ok(home) => without_home(&text, &home),
        Err(_) => text,
    }
}

/// The name of the account is often that of its owner, and nobody needs it to find a mistake.
fn without_home(text: &str, home: &str) -> String {
    if home.is_empty() {
        return text.into();
    }
    // The log and the settings have some paths with every backslash doubled.
    [
        home.replace('\\', r"\\"),
        home.replace('\\', "/"),
        home.into(),
    ]
    .iter()
    .fold(text.into(), |text: String, home| {
        text.replace(home, "%USERPROFILE%")
    })
}

fn windows_version() -> String {
    let mut windows = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let _ = unsafe { RtlGetVersion(&mut windows) };
    let OSVERSIONINFOW {
        dwMajorVersion: major,
        dwMinorVersion: minor,
        dwBuildNumber: build,
        ..
    } = windows;
    format!("{major}.{minor}.{build}")
}

fn free(folder: &Path) -> String {
    // The folder for clips is made with the first of them.
    let there = folder.ancestors().find(|folder| folder.is_dir());
    let mut free = 0;
    let told = there.is_some_and(|folder| {
        let folder = HSTRING::from(folder);
        unsafe { GetDiskFreeSpaceExW(&folder, Some(&raw mut free), None, None) }.is_ok()
    });
    if told {
        gigabytes(free)
    } else {
        "не узнать".into()
    }
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} ГБ", bytes as f64 / 1e9)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_of_the_account_stays_out() {
        let text = r#"saved C:\Users\Иван\Videos\a.mp4, "C:\\Users\\Иван\\b", C:/Users/Иван/c"#;
        assert_eq!(
            without_home(text, r"C:\Users\Иван"),
            r#"saved %USERPROFILE%\Videos\a.mp4, "%USERPROFILE%\\b", %USERPROFILE%/c"#
        );
        assert_eq!(without_home(text, ""), text);
    }

    #[test]
    fn a_report_can_always_be_made() {
        let folder = env::temp_dir().join(format!("limerecord-report-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let paths = Paths::new(Some(folder.clone())).unwrap();
        fs::write(&paths.settings, "[video]\nfps = много\n").unwrap();
        paths.log("graphics card: Test");
        let text = report(&paths);
        fs::remove_dir_all(&folder).unwrap();
        for part in [
            "Windows: 10.0.",
            "Строка 2: fps = много",
            "graphics card: Test",
        ] {
            assert!(text.contains(part), "{part} is missing in {text}");
        }
    }
}
