//! The settings file.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use limerecord_engine::audio::tracks::AudioConfig;
use serde::Deserialize;
use toml_edit::DocumentMut;

use crate::hotkey::Hotkey;

/// The file as it is first written, with explanations. It holds the default settings.
const TEMPLATE: &str = include_str!("settings.toml");

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub replay: Replay,
    pub video: Video,
    pub audio: Audio,
    pub files: Files,
    pub hotkeys: Hotkeys,
    pub games: Games,
    pub sounds: Sounds,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Replay {
    pub enabled: bool,
    pub minutes: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Video {
    pub fps: u32,
    pub monitor: usize,
    pub encoder: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    pub microphone: bool,
    pub voice: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Files {
    pub folder: String,
    pub format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Mp4,
    Mkv,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    pub save_replay: Hotkey,
    pub record: Hotkey,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Games {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sounds {
    pub enabled: bool,
}

impl Default for Replay {
    fn default() -> Self {
        Self {
            enabled: true,
            minutes: 5.0,
        }
    }
}

impl Default for Video {
    fn default() -> Self {
        Self {
            fps: 60,
            monitor: 0,
            encoder: String::new(),
        }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            microphone: true,
            voice: AudioConfig::default().voice,
        }
    }
}

impl Default for Files {
    fn default() -> Self {
        Self {
            folder: String::new(),
            format: Format::Mp4,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        let parse = |text: &str| text.parse().expect("a valid hotkey");
        Self {
            save_replay: parse("Ctrl+Shift+F10"),
            record: parse("Ctrl+Shift+F9"),
        }
    }
}

impl Default for Sounds {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Replay {
    pub fn length(&self) -> Duration {
        Duration::from_secs_f64(self.minutes * 60.0)
    }
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Mp4 => "mp4",
            Format::Mkv => "mkv",
        }
    }
}

impl Settings {
    fn parse(text: &str) -> Result<Self, String> {
        let settings: Self =
            toml_edit::de::from_str(text).map_err(|e| e.to_string().trim().to_string())?;
        if !(0.25..=20.0).contains(&settings.replay.minutes) {
            return Err("replay.minutes: нужно число от 0.25 до 20".into());
        }
        if !(10..=240).contains(&settings.video.fps) {
            return Err("video.fps: нужно число от 10 до 240".into());
        }
        let folder = &settings.files.folder;
        if !folder.is_empty() && !Path::new(folder).is_absolute() {
            return Err("files.folder: нужен полный путь, например 'D:\\Клипы'".into());
        }
        if settings.hotkeys.save_replay == settings.hotkeys.record {
            return Err("hotkeys: у отката и записи одинаковые клавиши".into());
        }
        Ok(settings)
    }

    /// Reads the file, or creates it if there is none.
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            // Notepad may put a byte order mark in front.
            Ok(text) => Self::parse(text.trim_start_matches('\u{feff}')),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Notepad before Windows 10 1809 needs the carriage returns.
                fs::write(path, TEMPLATE.replace("\r\n", "\n").replace('\n', "\r\n"))
                    .map_err(|e| e.to_string())?;
                Ok(Self::default())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Changes `replay.enabled` in the file and leaves the rest, comments included, as it is.
pub fn write_replay_enabled(path: &Path, enabled: bool) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    fs::write(path, with_replay_enabled(&text, enabled)?).map_err(|e| e.to_string())
}

fn with_replay_enabled(text: &str, enabled: bool) -> Result<String, String> {
    let mut document: DocumentMut = text
        .trim_start_matches('\u{feff}')
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    let replay = document["replay"].or_insert(toml_edit::table());
    match replay
        .get_mut("enabled")
        .and_then(|item| item.as_value_mut())
    {
        Some(value) => {
            let decor = value.decor().clone();
            *value = enabled.into();
            *value.decor_mut() = decor;
        }
        None => replay["enabled"] = toml_edit::value(enabled),
    }
    Ok(document.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_file_holds_the_defaults() {
        assert_eq!(Settings::parse(TEMPLATE), Ok(Settings::default()));
        assert_eq!(Settings::parse(""), Ok(Settings::default()));
    }

    #[test]
    fn mistakes_are_named() {
        let error = |text| Settings::parse(text).unwrap_err();
        assert!(error("[replay]\nminutes = 60").contains("replay.minutes"));
        assert!(error("[replay]\nminuts = 5").contains("minuts"));
        assert!(error("[video]\nfps = 0").contains("video.fps"));
        assert!(error("[hotkeys]\nrecord = \"Ctrl+Shift+F10\"").contains("hotkeys"));
        assert!(error("[hotkeys]\nrecord = \"Ctrl+Банан\"").contains("Банан"));
        assert!(error("[files]\nfolder = 'Клипы'").contains("files.folder"));
        assert!(error("[files]\nformat = \"avi\"").contains("avi"));
    }

    #[test]
    fn turning_the_replay_off_keeps_the_rest_of_the_file() {
        let off = with_replay_enabled(TEMPLATE, false).unwrap();
        assert!(!Settings::parse(&off).unwrap().replay.enabled);
        assert_eq!(off.replace("enabled = false", "enabled = true"), TEMPLATE);
        let added = with_replay_enabled("[video]\nfps = 30\n", false).unwrap();
        let settings = Settings::parse(&added).unwrap();
        assert!(!settings.replay.enabled);
        assert_eq!(settings.video.fps, 30);
    }
}
