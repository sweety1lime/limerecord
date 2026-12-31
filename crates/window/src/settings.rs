//! The settings page.

use std::path::{Path, PathBuf};
use std::{fs, io};

use limerecord_common::autostart;
use limerecord_common::game::{self, Program};
use limerecord_common::paths;
use limerecord_common::recorder::RECORDER;
use limerecord_common::room::{self, Kept, Room};
use limerecord_common::settings::Settings;
use serde::Serialize;
use tauri::{State, WebviewWindow};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIFactory1,
};

use crate::{App, Result, background, shell, update};

#[derive(Serialize)]
pub struct Page {
    settings: Settings,
    /// What is wrong with the file; `settings` are then the usual ones.
    error: Option<String>,
    autostart: bool,
    version: String,
    /// Where the clips go when no folder is set.
    usual_folder: String,
    /// In the order the recorder counts them.
    monitors: Vec<String>,
    encoders: Vec<(&'static str, &'static str)>,
}

#[tauri::command]
pub async fn settings_read(app: State<'_, App>) -> Result<Page> {
    let (settings, error) = match Settings::load(&app.paths.settings) {
        Ok(settings) => (settings, None),
        Err(e) => (Settings::default(), Some(e)),
    };
    background(move || {
        let (monitors, encoders) = displays().unwrap_or_default();
        Ok(Page {
            settings,
            error,
            autostart: autostart::is_enabled(),
            version: update::version(),
            usual_folder: paths::clips(&Settings::default()).display().to_string(),
            monitors,
            encoders,
        })
    })
    .await
}

/// What it would mean for the clips to save these settings, for the page to tell in advance.
#[tauri::command]
pub async fn settings_room(app: State<'_, App>, settings: serde_json::Value) -> Result<Room> {
    let settings: Settings = serde_json::from_value(settings).map_err(|e| e.to_string())?;
    let marks = app.paths.kept.clone();
    background(move || {
        let kept = Kept::load(&marks).map_err(|e| e.to_string())?;
        match room::measure(&paths::clips(&settings), &kept, settings.files.limit_gb) {
            // The folder for clips is made with the first of them.
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Room::default()),
            room => room.map_err(|e| e.to_string()),
        }
    })
    .await
}

/// The graphics cards, each with the sizes of its monitors.
pub fn cards() -> windows::core::Result<Vec<(String, Vec<String>)>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let cards = (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok());
    let card = |adapter: IDXGIAdapter1| {
        let name = unsafe { adapter.GetDesc1()? }.Description;
        let monitors = (0..)
            .map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok())
            .filter_map(|output| unsafe { output.GetDesc() }.ok())
            .map(|monitor| size(&monitor))
            .collect();
        let name = String::from_utf16_lossy(&name);
        Ok((name.trim_end_matches('\0').into(), monitors))
    };
    cards.map(card).collect()
}

fn size(monitor: &DXGI_OUTPUT_DESC) -> String {
    let area = monitor.DesktopCoordinates;
    format!("{}×{}", area.right - area.left, area.bottom - area.top)
}

type Displays = (Vec<String>, Vec<(&'static str, &'static str)>);

/// The monitors and the encoders of the cards they are connected to.
fn displays() -> windows::core::Result<Displays> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let (mut monitors, mut encoders) = (Vec::new(), Vec::new());
    for adapter in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
        for output in (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok()) {
            let monitor = unsafe { output.GetDesc()? };
            if !monitor.AttachedToDesktop.as_bool() {
                continue;
            }
            monitors.push(size(&monitor));
            let vendor: &[_] = match unsafe { adapter.GetDesc1()? }.VendorId {
                0x10DE => &[
                    ("hevc_nvenc", "HEVC"),
                    ("av1_nvenc", "AV1"),
                    ("h264_nvenc", "H.264"),
                ],
                0x1002 => &[("hevc_amf", "HEVC"), ("h264_amf", "H.264")],
                _ => &[("hevc_mf", "HEVC"), ("h264_mf", "H.264")],
            };
            for encoder in vendor {
                if !encoders.contains(encoder) {
                    encoders.push(*encoder);
                }
            }
        }
    }
    Ok((monitors, encoders))
}

/// The recorder notices the change of the file by itself.
#[tauri::command]
pub async fn settings_save(
    app: State<'_, App>,
    settings: serde_json::Value,
    autostart: bool,
) -> Result<()> {
    let settings: Settings = serde_json::from_value(settings).map_err(|e| e.to_string())?;
    let folder = paths::clips(&settings);
    if folder != app.clips() {
        try_folder(&folder)?;
    }
    settings.save(&app.paths.settings)?;
    if autostart != autostart::is_enabled() {
        let program = paths::beside(RECORDER).map_err(|e| e.to_string())?;
        autostart::set(autostart.then_some(&*program))?;
    }
    Ok(())
}

/// Whether clips can be saved there. Better to hear it now than when a replay gets lost.
fn try_folder(folder: &Path) -> Result<()> {
    let probe = folder.join("LimeRecord.tmp");
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(&probe, ""))
        .and_then(|()| fs::remove_file(&probe))
        .map_err(|e| format!("В папку {} не сохранить: {e}", folder.display()))
}

#[tauri::command]
pub async fn settings_folder(
    app: State<'_, App>,
    window: WebviewWindow,
) -> Result<Option<PathBuf>> {
    let owner = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
    let now = app.clips();
    background(move || shell::pick_folder(owner, &now)).await
}

/// What runs now, to choose from what counts as a game.
#[tauri::command]
pub async fn settings_programs() -> Result<Vec<Program>> {
    background(|| Ok(game::programs())).await
}

/// Opens the file for whoever prefers it.
#[tauri::command]
pub async fn settings_file(app: State<'_, App>) -> Result<()> {
    shell::edit(&app.paths.settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_cannot_take_clips_is_refused() {
        let folder = std::env::temp_dir().join(format!("limerecord-{}", std::process::id()));
        let new = folder.join("new");
        assert_eq!(try_folder(&new), Ok(()));
        assert_eq!(fs::read_dir(&new).unwrap().count(), 0);
        let file = folder.join("file");
        fs::write(&file, "").unwrap();
        assert!(try_folder(&file).is_err());
        fs::remove_dir_all(&folder).unwrap();
    }
}
