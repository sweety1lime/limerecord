//! LimeRecord's window: the clips, trimming and sharing them, and the settings. Recording is the
//! work of `limerecord.exe`, which runs without this program.

#![windows_subsystem = "windows"]

mod clips;
mod export;
mod ffmpeg;
mod keep;
mod net;
mod preview;
mod report;
mod settings;
mod shell;
mod update;

use std::path::PathBuf;
use std::sync::Mutex;

use limerecord_common::is_hidden;
use limerecord_common::paths::{self, Paths};
use limerecord_common::recorder::{self, Action, RECORDER, State};
use limerecord_common::settings::Settings;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, async_runtime};

/// What goes wrong, in words for the user.
type Result<T> = std::result::Result<T, String>;

pub struct App {
    paths: Paths,
    preview: preview::Current,
    export: Mutex<Option<export::Job>>,
}

impl App {
    /// The folder with the clips. A broken settings file leaves the usual one.
    fn clips(&self) -> PathBuf {
        paths::clips(&Settings::load(&self.paths.settings).unwrap_or_default())
    }

    /// A clip the page has named, if it lies where clips do.
    fn clip(&self, path: &str) -> Result<PathBuf> {
        let real = |path: PathBuf| path.canonicalize().map_err(|e| e.to_string());
        let clip = PathBuf::from(path);
        if !real(clip.clone())?.starts_with(real(self.clips())?) {
            return Err("этот файл лежит не в папке с клипами".into());
        }
        Ok(clip)
    }
}

/// Runs `work` where waiting does not hold up the window.
async fn background<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn recorder_state() -> (State, Option<String>) {
    (recorder::state(), recorder::game())
}

#[tauri::command]
fn recorder_do(action: usize) -> Result<()> {
    let action = Action::from_number(action).ok_or("неизвестная команда")?;
    if recorder::send(action) {
        Ok(())
    } else {
        Err("Программа записи не запущена.".into())
    }
}

#[tauri::command]
fn recorder_start(app: tauri::State<App>) -> Result<()> {
    app.paths
        .start(RECORDER)
        .map_err(|e| format!("Не запускается {RECORDER}: {e}"))
}

fn show(app: &AppHandle) {
    if is_hidden() {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn main() {
    let paths = match Paths::from_arguments() {
        Ok(paths) => paths,
        Err(e) => return shell::message(&e),
    };
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)))
        .manage(App {
            paths,
            preview: Default::default(),
            export: Default::default(),
        })
        .invoke_handler(tauri::generate_handler![
            recorder_state,
            recorder_do,
            recorder_start,
            clips::clips,
            clips::clip_info,
            clips::clip_picture,
            clips::clip_waves,
            clips::clip_colours,
            clips::clip_delete,
            clips::clip_reveal,
            clips::clip_mark,
            clips::clips_open,
            keep::clip_keep,
            preview::preview_open,
            preview::preview_video,
            preview::preview_sound,
            preview::preview_close,
            export::export_plan,
            export::export_run,
            export::export_cancel,
            export::export_copy,
            export::export_reveal,
            settings::settings_read,
            settings::settings_save,
            settings::settings_folder,
            settings::settings_programs,
            settings::settings_file,
            settings::settings_room,
            report::report_make,
            report::report_reveal,
            report::page_failed,
            update::update_check,
            update::update_run,
            update::update_cancel,
            update::update_page,
        ])
        .setup(|app| {
            update::clean(&app.state::<App>());
            let previews = app.state::<App>().paths.previews.clone();
            async_runtime::spawn_blocking(move || {
                // Trying out the hardware takes a second, better now than with the first clip.
                ffmpeg::hardware();
                clips::clean(&previews);
            });
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title("LimeRecord")
                .inner_size(1180.0, 760.0)
                .min_inner_size(720.0, 520.0)
                // For the title bar, and for what the page leaves to Windows.
                .theme(Some(tauri::Theme::Dark))
                // As black as the page, or the window would flash before it has loaded.
                .background_color(tauri::window::Color(0, 0, 0, 255))
                .visible(!is_hidden())
                .focused(!is_hidden())
                .skip_taskbar(is_hidden())
                .build()?;
            if is_hidden() {
                shell::show_out_of_sight(window.hwnd()?.0 as isize);
            }
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        shell::message(&e.to_string());
    }
}
