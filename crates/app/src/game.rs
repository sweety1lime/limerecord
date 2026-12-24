//! Telling which game is being played, from the window in front alone. Nothing here opens the
//! game's memory or lists its modules, which anti-cheat software could take amiss.

use std::path::{Path, PathBuf};

use limerecord_common::settings::Games;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, WS_CAPTION,
};
use windows::core::{HSTRING, Owned, PWSTR};

/// Programs that fill the screen without being games.
const NOT_GAMES: &[&str] = &[
    "explorer.exe",
    "ApplicationFrameHost.exe",
    "ShellExperienceHost.exe",
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "SearchApp.exe",
    "SearchUI.exe",
    "LockApp.exe",
    "LogonUI.exe",
    "ScreenClippingHost.exe",
    "SnippingTool.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "opera.exe",
    "browser.exe",
    "brave.exe",
    "vivaldi.exe",
    "vlc.exe",
    "mpc-hc64.exe",
    "mpc-be64.exe",
    "mpv.exe",
    "PotPlayerMini64.exe",
    "KMPlayer64.exe",
    "Microsoft.Media.Player.exe",
    "Video.UI.exe",
    "Telegram.exe",
    "Discord.exe",
    "obs64.exe",
    "NVIDIA Overlay.exe",
    "NVIDIA App.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "EpicGamesLauncher.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "POWERPNT.EXE",
    "Code.exe",
    "devenv.exe",
    "mstsc.exe",
    "Taskmgr.exe",
];

/// Folders of game stores. What runs from them is a game even in a window; the folder below is
/// named after the game.
const STORES: &[&str] = &[
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\gog galaxy\\games\\",
    "\\gog games\\",
    "\\ubisoft game launcher\\games\\",
    "\\ea games\\",
    "\\xboxgames\\",
    "\\riot games\\",
];

/// Folders in the stores' places that hold no games.
const NOT_GAME_FOLDERS: &[&str] = &[
    "launcher",
    "directxredist",
    "riot client",
    "wallpaper_engine",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pid: u32,
    /// Executable name, by which the engine knows it.
    pub exe: String,
    /// For people and folders.
    pub title: String,
}

/// Remembers the game while other windows are in front of it, until it exits.
#[derive(Default)]
pub struct Detector {
    current: Option<Game>,
}

impl Detector {
    pub fn update(&mut self, rules: &Games) -> Option<&Game> {
        if let Some((pid, path, fullscreen)) = foreground()
            && self.current.as_ref().is_none_or(|game| game.pid != pid)
            && is_game(&path, fullscreen, rules)
        {
            self.current = Some(Game {
                pid,
                exe: file_name(&path),
                title: title(&path),
            });
        }
        let gone = |game: &mut Game| !is_running(game.pid) || contains(&rules.exclude, &game.exe);
        self.current.take_if(gone);
        self.current.as_ref()
    }
}

fn contains(names: &[String], exe: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(exe))
}

fn is_game(path: &Path, fullscreen: bool, rules: &Games) -> bool {
    let exe = file_name(path);
    if contains(&rules.exclude, &exe) {
        return false;
    }
    if contains(&rules.include, &exe) {
        return true;
    }
    if NOT_GAMES.iter().any(|name| name.eq_ignore_ascii_case(&exe)) {
        return false;
    }
    fullscreen || store_folder(path).is_some()
}

/// The folder of the game within the store it comes from.
fn store_folder(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    // Unlike to_lowercase() this keeps every byte in its place.
    let lower = path.to_ascii_lowercase();
    STORES.iter().find_map(|store| {
        let from = lower.find(store)? + store.len();
        let (folder, _) = path[from..].split_once('\\')?;
        let excluded = NOT_GAME_FOLDERS
            .iter()
            .any(|name| name.eq_ignore_ascii_case(folder));
        (!excluded).then(|| folder.to_string())
    })
}

fn title(path: &Path) -> String {
    store_folder(path)
        .or_else(|| product_name(path))
        .unwrap_or_else(|| {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The process of the window in front and whether that window fills its monitor without a frame.
fn foreground() -> Option<(u32, PathBuf, bool)> {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() || IsIconic(window).as_bool() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        Some((pid, image_path(pid)?, fills_monitor(window)))
    }
}

fn fills_monitor(window: HWND) -> bool {
    let mut area = RECT::default();
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let style = GetWindowLongW(window, GWL_STYLE) as u32;
        let handle = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        if style & WS_CAPTION.0 == WS_CAPTION.0
            || GetWindowRect(window, &mut area).is_err()
            || !GetMonitorInfoW(handle, &mut monitor).as_bool()
        {
            return false;
        }
    }
    let screen = monitor.rcMonitor;
    area.left <= screen.left
        && area.top <= screen.top
        && area.right >= screen.right
        && area.bottom >= screen.bottom
}

fn image_path(pid: u32) -> Option<PathBuf> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
        .ok()?;
    }
    Some(String::from_utf16_lossy(&buffer[..length as usize]).into())
}

fn is_running(pid: u32) -> bool {
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(process) => {
                let ended = WaitForSingleObject(process, 0).0 == 0;
                let _ = CloseHandle(process);
                !ended
            }
            // A protected game refuses even this; its number is gone once it has exited.
            Err(_) => image_path(pid).is_some(),
        }
    }
}

/// The product name from the version information of the file.
fn product_name(path: &Path) -> Option<String> {
    let path = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).ok()?;
        let query = |name: &HSTRING| {
            let (mut value, mut length) = (std::ptr::null_mut(), 0);
            VerQueryValueW(data.as_ptr().cast(), name, &mut value, &mut length)
                .as_bool()
                .then_some((value, length as usize))
                .filter(|(value, length)| !value.is_null() && *length > 0)
        };
        let (language, _) = query(&HSTRING::from("\\VarFileInfo\\Translation"))?;
        // SAFETY: this value is an array of pairs of 16-bit numbers with at least one element.
        let [language, codepage] = *(language as *const [u16; 2]);
        let name = format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\ProductName");
        let (text, length) = query(&HSTRING::from(name))?;
        // SAFETY: string values are UTF-16 of the length returned, within `data`.
        let text = std::slice::from_raw_parts(text as *const u16, length);
        let text = String::from_utf16_lossy(text);
        let text = text.trim_matches(['\0', ' ']);
        (!text.is_empty()).then(|| text.to_string())
    }
}

/// Makes a folder name out of a title.
pub fn folder_name(title: &str) -> String {
    let clean: String = title
        .chars()
        .filter(|c| !c.is_control() && !"™®©".contains(*c))
        .map(|c| if "<>:\"/\\|?*".contains(c) { ' ' } else { c })
        .collect();
    let mut name = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    name = name.chars().take(80).collect();
    let name = name.trim_end_matches(['.', ' ']);
    // Windows reserves these names for devices.
    let reserved = ["con", "prn", "aux", "nul"].contains(&name.to_ascii_lowercase().as_str());
    if name.is_empty() || reserved {
        format!("Игра {name}").trim_end().into()
    } else {
        name.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(include: &[&str], exclude: &[&str]) -> Games {
        let own = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        Games {
            include: own(include),
            exclude: own(exclude),
        }
    }

    #[test]
    fn full_screen_and_store_folders_make_a_game() {
        let none = rules(&[], &[]);
        let gta = Path::new(r"D:\Games\GTAV\GTA5.exe");
        assert!(is_game(gta, true, &none));
        assert!(!is_game(gta, false, &none));
        assert!(is_game(gta, false, &rules(&["gta5.EXE"], &[])));
        assert!(!is_game(gta, true, &rules(&[], &["GTA5.exe"])));
        let steam = Path::new(r"D:\SteamLibrary\steamapps\common\Hades II\Ship\Hades2.exe");
        assert!(is_game(steam, false, &none));
        assert_eq!(title(steam), "Hades II");
    }

    #[test]
    fn browsers_players_and_launchers_are_no_games() {
        let none = rules(&[], &[]);
        for path in [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Windows\explorer.exe",
            r"C:\Program Files\VideoLAN\VLC\vlc.exe",
        ] {
            assert!(!is_game(Path::new(path), true, &none), "{path}");
        }
        for path in [
            r"C:\Program Files (x86)\Epic Games\Launcher\Portal\X.exe",
            r"D:\steamapps\common\wallpaper_engine\bin\ui32.exe",
        ] {
            assert!(!is_game(Path::new(path), false, &none), "{path}");
        }
    }

    #[test]
    fn folder_names_are_valid() {
        assert_eq!(folder_name("Grand Theft Auto V"), "Grand Theft Auto V");
        assert_eq!(folder_name("Half-Life: Alyx™ "), "Half-Life Alyx");
        assert_eq!(folder_name("What?..."), "What");
        assert_eq!(folder_name("con"), "Игра con");
        assert_eq!(folder_name("???"), "Игра");
    }

    #[test]
    fn windows_names_its_own_programs() {
        assert!(product_name(Path::new(r"C:\Windows\explorer.exe")).is_some());
        assert!(product_name(Path::new(r"C:\no such file.exe")).is_none());
    }
}
