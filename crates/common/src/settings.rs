//! The settings file.

use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use toml_edit::ser::to_document;
use toml_edit::{DocumentMut, TomlError};

use crate::hotkey::Hotkey;

/// The file as it is first written, with explanations. It holds the default settings.
const TEMPLATE: &str = include_str!("settings.toml");

/// The template with the line ends of Windows.
fn first_file() -> String {
    TEMPLATE.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Replay {
    pub enabled: bool,
    pub minutes: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Video {
    pub fps: u32,
    pub monitor: usize,
    pub encoder: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Audio {
    pub microphone: bool,
    pub voice: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Files {
    pub folder: String,
    pub format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Mp4,
    Mkv,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    pub save_replay: Hotkey,
    pub record: Hotkey,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Games {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
            voice: [
                "Discord.exe",
                "DiscordPTB.exe",
                "DiscordCanary.exe",
                "Vesktop.exe",
                "TeamSpeak.exe",
                "ts3client_win64.exe",
                "mumble.exe",
                "Zoom.exe",
            ]
            .map(String::from)
            .into(),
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
        // Notepad may put a byte order mark in front.
        let text = text.trim_start_matches('\u{feff}');
        let settings: Self = toml_edit::de::from_str(text)
            .map_err(|e| mistake(text, e.span().unwrap_or_default(), e.message()))?;
        settings.check()?;
        Ok(settings)
    }

    fn check(&self) -> Result<(), String> {
        if !(0.25..=20.0).contains(&self.replay.minutes) {
            return Err("replay.minutes: нужно число от 0.25 до 20".into());
        }
        if !(10..=240).contains(&self.video.fps) {
            return Err("video.fps: нужно число от 10 до 240".into());
        }
        let folder = &self.files.folder;
        if !folder.is_empty() && !Path::new(folder).is_absolute() {
            return Err("files.folder: нужен полный путь, например 'D:\\Клипы'".into());
        }
        if self.hotkeys.save_replay == self.hotkeys.record {
            return Err("hotkeys: у отката и записи одинаковые клавиши".into());
        }
        Ok(())
    }

    /// Reads the file, or creates it if there is none.
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Notepad before Windows 10 1809 needs the carriage returns.
                replace(path, &first_file()).map_err(|e| e.to_string())?;
                Ok(Self::default())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

impl Settings {
    /// Writes what differs from the file and leaves the rest, comments included, as it is.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.check()?;
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => first_file(),
            Err(e) => return Err(e.to_string()),
        };
        replace(path, &self.merge(&text)?).map_err(|e| e.to_string())
    }

    fn merge(&self, text: &str) -> Result<String, String> {
        let text = text.trim_start_matches('\u{feff}');
        let old = Self::parse(text)?;
        let mut document: DocumentMut = text.parse().map_err(|e: TomlError| e.to_string())?;
        let tables = |settings: &Self| to_document(settings).map_err(|e| e.to_string());
        let (old, new) = (tables(&old)?, tables(self)?);
        for (table, items) in new.iter() {
            for (key, item) in items.as_table_like().into_iter().flat_map(|t| t.iter()) {
                if old[table][key].to_string() == item.to_string() {
                    continue;
                }
                let place = document[table].or_insert(toml_edit::table());
                let value = item.as_value().expect("settings are plain values");
                match place.get_mut(key).and_then(|item| item.as_value_mut()) {
                    Some(old) => {
                        let decor = old.decor().clone();
                        *old = value.clone();
                        *old.decor_mut() = decor;
                    }
                    None => place[key] = item.clone(),
                }
            }
        }
        let merged = document.to_string().replace("\r\n", "\n");
        // The parser gives up the line ends of Windows; Notepad and the user expect them back.
        Ok(if text.contains("\r\n") {
            merged.replace('\n', "\r\n")
        } else {
            merged
        })
    }
}

/// Where the mistake is. The parser says what is wrong in English, so the user gets the line
/// itself; only what a hotkey lacks is said in Russian.
fn mistake(text: &str, place: Range<usize>, message: &str) -> String {
    let before = text.get(..place.start).unwrap_or_default();
    let number = before.matches('\n').count();
    let line = text.lines().nth(number).unwrap_or_default().trim();
    let mistake = format!("Строка {}: {line}", number + 1);
    if message.starts_with(|first: char| first.is_ascii()) {
        mistake
    } else {
        format!("{mistake} ({message})")
    }
}

/// Puts a new file in the place of the old one. Written over it, a full disk or a power cut would
/// leave nothing of either.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    let new = path.with_extension("new");
    let written = File::create(&new)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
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

        let text = "[replay]\r\nminutes = 5\r\n\r\n[video]\r\nfps = много\r\n";
        assert_eq!(error(text), "Строка 5: fps = много");
        assert_eq!(error("[replay]\nminuts = 5"), "Строка 2: minuts = 5");
        assert_eq!(error("[replay\nminutes = 5"), "Строка 1: [replay");
        assert_eq!(error("[video]\n'ы' = 1"), "Строка 2: 'ы' = 1");
    }

    #[test]
    fn a_file_is_replaced_as_a_whole() {
        let folder = std::env::temp_dir().join(format!("limerecord-save-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("settings.toml");
        let mut settings = Settings::load(&path).unwrap();
        assert_eq!(settings, Settings::default());
        settings.replay.minutes = 7.0;
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), Ok(settings.clone()));
        // Where the new one cannot be written the old one stays.
        fs::create_dir(folder.join("settings.new")).unwrap();
        settings.replay.minutes = 8.0;
        assert!(settings.save(&path).is_err());
        assert_eq!(Settings::load(&path).unwrap().replay.minutes, 7.0);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn saving_changes_only_what_differs() {
        let mut settings = Settings::default();
        assert_eq!(settings.merge(TEMPLATE).unwrap(), TEMPLATE);
        let windows = TEMPLATE.replace('\n', "\r\n");
        assert_eq!(settings.merge(&windows).unwrap(), windows);
        settings.replay.enabled = false;
        let off = settings.merge(TEMPLATE).unwrap();
        assert_eq!(off.replace("enabled = false", "enabled = true"), TEMPLATE);

        settings.replay.minutes = 12.5;
        settings.files.folder = r"D:\Клипы".into();
        settings.games.include = vec!["game.exe".into()];
        settings.hotkeys.record = "Alt+F7".parse().unwrap();
        settings.audio.voice.clear();
        let all = settings.merge(TEMPLATE).unwrap();
        assert_eq!(Settings::parse(&all), Ok(settings.clone()));
        let comments = |text: &str| text.lines().filter(|l| l.starts_with('#')).count();
        assert_eq!(comments(&all), comments(TEMPLATE));

        let short = settings.merge("[video]\nfps = 30 # slow\n").unwrap();
        assert!(short.contains("fps = 60 # slow"), "{short}");
        assert_eq!(Settings::parse(&short), Ok(settings.clone()));

        settings.replay.minutes = 100.0;
        assert!(settings.save(Path::new("never written")).is_err());
    }
}
