//! Telling games from other programs, from their windows alone. Nothing here opens the game's
//! memory or lists its modules, which anti-cheat software could take amiss.

use std::path::{Path, PathBuf};

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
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
    EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetForegroundWindow,
    GetWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, WINDOWPLACEMENT, WS_CAPTION,
    WS_EX_TOOLWINDOW, WindowFromPoint,
};
use windows::core::{BOOL, HSTRING, Owned, PWSTR};

use crate::recorder::{RECORDER, WINDOW};
use crate::settings::Games;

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
    "Lightshot.exe",
    "ShareX.exe",
    "Greenshot.exe",
    "Snipaste.exe",
    "flameshot.exe",
    "GameBar.exe",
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
    "EADesktop.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "POWERPNT.EXE",
    "Code.exe",
    "devenv.exe",
    "mstsc.exe",
    "Taskmgr.exe",
];

/// What the names of programs contain that come with a game and are none. They lie in its folder,
/// next to its files, so only the name tells.
const NOT_GAME_NAMES: &[&str] = &[
    "launcher",
    "patcher",
    "updater",
    "installer",
    "setup",
    "crashhandler",
    "crashreport",
];

/// Programs that games run in. Their own name would tell nobody which folder to look in.
const HOSTS: &[(&str, &str)] = &[
    // The one game that people play in Java.
    ("java.exe", "Minecraft"),
    ("javaw.exe", "Minecraft"),
    // Android games.
    ("crosvm.exe", "Google Play Игры"),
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
    "soundpad",
    "lossless scaling",
    "obs studio",
    "steamvr",
];

/// Files that lie next to a game, wherever it is installed: Steam's library, the Unity engine and
/// the player of the videos in between.
const GAME_FILES: &[&str] = &[
    "steam_api64.dll",
    "steam_api.dll",
    "UnityPlayer.dll",
    "bink2w64.dll",
    "binkw64.dll",
    "binkw32.dll",
];
/// How the Unreal engine ends the names of finished games.
const UNREAL: &str = "-shipping.exe";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub pid: u32,
    /// Executable name, by which the engine knows it.
    pub exe: String,
    /// For people and folders.
    pub title: String,
}

struct Known {
    game: Game,
    /// Whether it counts as a game because the settings say so.
    named: bool,
    window: HWND,
}

/// Remembers the games that run, while other windows are in front of them too.
#[derive(Default)]
pub struct Detector {
    /// The one that was in front last comes last.
    running: Vec<Known>,
    in_front: bool,
}

impl Detector {
    /// Looks at the window in front.
    pub fn update(&mut self, rules: &Games) {
        self.running.retain(|known| {
            is_running(known.game.pid) && still_counts(&known.game.exe, known.named, rules)
        });
        self.in_front = false;
        let Some((window, pid, path)) = foreground() else {
            return;
        };
        let known = self.running.iter().position(|known| known.game.pid == pid);
        let mut front = match known {
            Some(index) => self.running.remove(index),
            None if is_game(&path, fills_monitor(window), rules) => {
                let exe = file_name(&path);
                Known {
                    named: contains(&rules.include, &exe),
                    game: Game {
                        pid,
                        exe,
                        title: title(&path),
                    },
                    window,
                }
            }
            None => return,
        };
        // Games open small windows of their own, for a question or a crash report.
        if window_area(window) >= window_area(front.window) {
            front.window = window;
        }
        self.running.push(front);
        self.in_front = true;
    }

    /// The game that was in front last.
    pub fn current(&self) -> Option<&Game> {
        self.running.last().map(|known| &known.game)
    }

    /// All that run, the current one last.
    pub fn running(&self) -> impl Iterator<Item = &Game> {
        self.running.iter().map(|known| &known.game)
    }

    /// The window of the current game, unless another one lies over it. What is there then is the
    /// other program.
    pub fn window(&self) -> Option<HWND> {
        let known = self.running.last()?;
        (self.in_front || is_uncovered(known.window)).then_some(known.window)
    }

    /// Whether the window in front was that of a game at the last update.
    pub fn is_in_front(&self) -> bool {
        self.in_front
    }
}

/// How large a window is, in pixels. One that is gone or not to be seen has no size.
fn window_area(window: HWND) -> i64 {
    let mut area = RECT::default();
    unsafe {
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || GetWindowRect(window, &mut area).is_err()
        {
            return 0;
        }
    }
    (area.right - area.left) as i64 * (area.bottom - area.top) as i64
}

/// A running program, to choose from what counts as a game.
#[derive(Debug, Clone, Serialize)]
pub struct Program {
    pub exe: String,
    pub title: String,
    /// Whether it counts as a game without anybody saying so.
    pub game: bool,
}

/// The programs that have a window now, apart from this one and from Windows itself.
pub fn programs() -> Vec<Program> {
    unsafe extern "system" fn collect(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: this is the list below, which outlives the call to EnumWindows.
        unsafe { (*(found.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }
    let mut windows = Vec::<HWND>::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut windows as isize)) };

    let system = std::env::var_os("SystemRoot").map(PathBuf::from);
    let mut found = Vec::<Program>::new();
    for window in windows.into_iter().filter(|window| is_listed(*window)) {
        let Some((_, path)) = program(window) else {
            continue;
        };
        let exe = file_name(&path);
        if [RECORDER, WINDOW].contains(&exe.as_str())
            || system
                .as_ref()
                .is_some_and(|system| path.starts_with(system))
        {
            continue;
        }
        let fullscreen = if unsafe { IsIconic(window) }.as_bool() {
            would_fill_monitor(window)
        } else {
            fills_monitor(window)
        };
        let game = is_game(&path, fullscreen, &Games::default());
        match found.iter_mut().find(|p| p.exe.eq_ignore_ascii_case(&exe)) {
            Some(program) => program.game |= game,
            None => found.push(Program {
                title: title(&path),
                exe,
                game,
            }),
        }
    }
    found
}

/// Whether the taskbar would show this window.
fn is_listed(window: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let size = size_of_val(&cloaked) as u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size);
        IsWindowVisible(window).as_bool()
            && cloaked == 0
            && GetWindowTextLengthW(window) > 0
            && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
            && GetWindow(window, GW_OWNER).is_err()
    }
}

/// Whether the middle of a window is to be seen.
fn is_uncovered(window: HWND) -> bool {
    let mut area = RECT::default();
    unsafe {
        if IsIconic(window).as_bool() || GetWindowRect(window, &mut area).is_err() {
            return false;
        }
        let middle = POINT {
            x: area.left + (area.right - area.left) / 2,
            y: area.top + (area.bottom - area.top) / 2,
        };
        GetAncestor(WindowFromPoint(middle), GA_ROOT) == window
    }
}

fn contains(names: &[String], exe: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(exe))
}

/// Whether a game that has been recognised remains one when the rules change.
fn still_counts(exe: &str, named: bool, rules: &Games) -> bool {
    !contains(&rules.exclude, exe) && (!named || contains(&rules.include, exe))
}

fn is_game(path: &Path, fullscreen: bool, rules: &Games) -> bool {
    let exe = file_name(path);
    if contains(&rules.exclude, &exe) {
        return false;
    }
    if contains(&rules.include, &exe) {
        return true;
    }
    let lower = exe.to_ascii_lowercase();
    if NOT_GAMES.iter().any(|name| name.eq_ignore_ascii_case(&exe))
        || NOT_GAME_NAMES.iter().any(|part| lower.contains(part))
    {
        return false;
    }
    fullscreen
        || store_folder(path).is_some()
        || lower.ends_with(UNREAL)
        || GAME_FILES
            .iter()
            .any(|name| path.with_file_name(name).is_file())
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
    let exe = file_name(path);
    if let Some((_, title)) = HOSTS
        .iter()
        .find(|(host, _)| host.eq_ignore_ascii_case(&exe))
    {
        return (*title).into();
    }
    store_folder(path)
        .or_else(|| product_name(path))
        .unwrap_or_else(|| {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            readable(&name)
        })
}

/// Makes a name out of that of a file: `BlackDesert64` is Black Desert.
fn readable(file: &str) -> String {
    const ENDS: [&str; 6] = [
        "-win64-shipping",
        "-win32-shipping",
        "win64",
        "x64",
        "64",
        "32",
    ];
    let lower = file.to_ascii_lowercase();
    let end = ENDS.iter().find(|end| lower.ends_with(**end));
    let name = file[..file.len() - end.map_or(0, |end| end.len())].trim_end_matches(['-', '_']);
    // In `Battle1964` these digits belong to the name.
    if name.is_empty() || name.ends_with(|last: char| last.is_ascii_digit()) {
        return file.into();
    }
    let mut words = String::new();
    // Letters since the last space. The single one of `iRacing` is no word.
    let mut run = 0;
    let mut before = ' ';
    for letter in name.chars() {
        if letter.is_uppercase() && before.is_lowercase() && run > 2 {
            words.push(' ');
            run = 0;
        }
        words.push(letter);
        run += 1;
        before = letter;
    }
    words
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The window in front with its process.
fn foreground() -> Option<(HWND, u32, PathBuf)> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() || unsafe { IsIconic(window) }.as_bool() {
        return None;
    }
    let (pid, path) = program(window)?;
    Some((window, pid, path))
}

/// The process a window belongs to, unless it is this one.
fn program(window: HWND) -> Option<(u32, PathBuf)> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    Some((pid, image_path(pid)?))
}

/// The monitor of a window without a frame. Those with one do not fill the screen.
fn monitor_of_frameless(window: HWND) -> Option<MONITORINFO> {
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let style = GetWindowLongW(window, GWL_STYLE) as u32;
        let handle = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        (style & WS_CAPTION.0 != WS_CAPTION.0 && GetMonitorInfoW(handle, &mut monitor).as_bool())
            .then_some(monitor)
    }
}

fn fills_monitor(window: HWND) -> bool {
    let mut area = RECT::default();
    let Some(monitor) = monitor_of_frameless(window) else {
        return false;
    };
    let screen = monitor.rcMonitor;
    unsafe { GetWindowRect(window, &mut area) }.is_ok()
        && area.left <= screen.left
        && area.top <= screen.top
        && area.right >= screen.right
        && area.bottom >= screen.bottom
}

/// The same for a minimised window. Its size says little, because a game with a mode of its own
/// leaves the monitor in another one, but it goes back into the corner of the screen.
fn would_fill_monitor(window: HWND) -> bool {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let Some(monitor) = monitor_of_frameless(window) else {
        return false;
    };
    if unsafe { GetWindowPlacement(window, &mut placement) }.is_err() {
        return false;
    }
    // This rectangle is counted from the corner of the area that the taskbar leaves free.
    let area = placement.rcNormalPosition;
    let (work, screen) = (monitor.rcWork, monitor.rcMonitor);
    area.left + work.left - screen.left <= screen.left
        && area.top + work.top - screen.top <= screen.top
        && area.right - area.left >= 640
        && area.bottom - area.top >= 480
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
    fn the_programs_are_listed_once_and_without_windows_itself() {
        let programs = programs();
        for (index, program) in programs.iter().enumerate() {
            let same = |other: &Program| other.exe.eq_ignore_ascii_case(&program.exe);
            assert!(!programs[..index].iter().any(same), "{program:?} twice");
            assert!(!program.title.is_empty(), "{program:?}");
            let exe = program.exe.to_ascii_lowercase();
            assert!(!["explorer.exe", RECORDER, WINDOW].contains(&&*exe));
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
    fn a_game_is_known_by_what_lies_next_to_it() {
        let none = rules(&[], &[]);
        let folder = std::env::temp_dir().join(format!("limerecord-game-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let game = folder.join("game.exe");
        assert!(!is_game(&game, false, &none));
        std::fs::write(folder.join("steam_api64.dll"), "").unwrap();
        assert!(is_game(&game, false, &none));
        assert!(!is_game(&game, false, &rules(&[], &["game.exe"])));
        assert!(!is_game(&folder.join("EADesktop.exe"), false, &none));
        std::fs::remove_dir_all(&folder).unwrap();

        let unreal = Path::new(r"D:\Games\Satisfactory\FactoryGame-Win64-Shipping.exe");
        assert!(is_game(unreal, false, &none));
        assert_eq!(title(Path::new(r"C:\jre\bin\javaw.exe")), "Minecraft");
        let android = r"C:\Program Files\Google\Play Games\current\emulator\crosvm.exe";
        assert_eq!(title(Path::new(android)), "Google Play Игры");
    }

    #[test]
    fn changed_rules_reach_the_game_that_runs() {
        let (none, named) = (rules(&[], &[]), rules(&["Game.exe"], &[]));
        assert!(still_counts("game.exe", true, &named));
        assert!(!still_counts("game.exe", true, &none));
        assert!(still_counts("game.exe", false, &none));
        assert!(!still_counts("game.exe", false, &rules(&[], &["game.exe"])));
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
            r"D:\Games\BlackDesert\BlackDesertPatcher32.pae",
            r"D:\steamapps\common\Some Game\GameLauncher.exe",
            r"D:\steamapps\common\Some Game\UnityCrashHandler64.exe",
        ] {
            assert!(!is_game(Path::new(path), true, &none), "{path}");
        }
        let named = rules(&["GameLauncher.exe"], &[]);
        assert!(is_game(Path::new(r"D:\x\GameLauncher.exe"), false, &named));
        for path in [
            r"C:\Program Files (x86)\Epic Games\Launcher\Portal\X.exe",
            r"D:\steamapps\common\wallpaper_engine\bin\ui32.exe",
        ] {
            assert!(!is_game(Path::new(path), false, &none), "{path}");
        }
    }

    #[test]
    fn file_names_become_readable() {
        for (file, name) in [
            ("BlackDesert64", "Black Desert"),
            ("FactoryGame-Win64-Shipping", "Factory Game"),
            ("game_x64", "game"),
            ("Battle1964", "Battle1964"),
            ("Hades2", "Hades2"),
            ("iRacing", "iRacing"),
            ("Игра64", "Игра"),
            ("64", "64"),
        ] {
            assert_eq!(readable(file), name);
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
