//! The icon in the notification area with its menu, and the hotkeys. Windows delivers both to a
//! window, which stays invisible.

use std::cell::RefCell;
use std::fs;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use limerecord_common::paths::{self, Paths};
use limerecord_common::recorder::{
    self, Action, CLASS, RECORDER, State, WINDOW, WM_ACTION, WM_AGAIN, WM_STATE,
};
use limerecord_common::settings::{Hotkeys, Settings};
use limerecord_common::{autostart, hotkey};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_INFOTIP_FLAGS, NOTIFYICONDATAW, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HICON, HMENU, MENU_ITEM_FLAGS,
    MF_CHECKED, MF_DEFAULT, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::controller::{Command, Event, Status};
use crate::icon::{self, Look};

/// From the icon.
const WM_ICON: u32 = WM_APP + 1;
/// There are events from the controller.
const WM_EVENTS: u32 = WM_APP + 2;

const SAVE_REPLAY: usize = Action::SaveReplay as usize;
const RECORD: usize = Action::ToggleRecording as usize;
const REPLAY: usize = 3;
const FOLDER: usize = 4;
const OPEN: usize = 5;
const AUTOSTART: usize = 6;
const QUIT: usize = 7;
const SAVE_SHORT: usize = Action::SaveShort as usize;
const MARK: usize = Action::Mark as usize;

/// Lets other threads tell the tray that there is something to pick up.
#[derive(Clone, Copy)]
pub struct Waker(isize);

impl Waker {
    pub fn wake(self) {
        let window = HWND(self.0 as *mut _);
        let _ = unsafe { PostMessageW(Some(window), WM_EVENTS, WPARAM(0), LPARAM(0)) };
    }
}

struct Tray {
    window: HWND,
    icon: HICON,
    look: Look,
    status: Status,
    /// When the recording has begun.
    recording: Option<Instant>,
    settings: Settings,
    /// The hotkeys registered now.
    hotkeys: Option<Hotkeys>,
    paths: Paths,
    commands: Sender<Command>,
    events: Receiver<Event>,
    /// Explorer announces a new taskbar with this message, and icons have to be added again.
    taskbar_created: u32,
}

thread_local! {
    /// Window procedures take no context of their own. Nothing may hold on to this while a menu
    /// is open, because messages keep arriving meanwhile.
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

fn with<T>(action: impl FnOnce(&mut Tray) -> T) -> Option<T> {
    // Windows may call the window procedure from within a call to the taskbar. Such a message is
    // left to the default handling.
    TRAY.with(|tray| tray.try_borrow_mut().ok()?.as_mut().map(action))
}

/// Shows the icon.
pub fn create(paths: Paths, commands: Sender<Command>, events: Receiver<Event>) -> Result<Waker> {
    let window = unsafe {
        let instance = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        });
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    let look = Look::default();
    let tray = Tray {
        window,
        icon: icon::create(look)?,
        look,
        status: Status::default(),
        recording: None,
        settings: Settings::default(),
        hotkeys: None,
        paths,
        commands,
        events,
        taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
    };
    tray.show();
    TRAY.set(Some(tray));
    Ok(Waker(window.0 as isize))
}

/// Handles messages until the controller has stopped.
pub fn run() {
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
    }
}

impl Tray {
    fn data(&self) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_ICON,
            hIcon: self.icon,
            ..Default::default()
        };
        copy(&format!("LimeRecord: {}", self.summary()), &mut data.szTip);
        data
    }

    fn show(&self) {
        // Right after signing in the taskbar may not be there yet; it announces itself later.
        let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &self.data()) };
    }

    fn summary(&self) -> String {
        let status = &self.status;
        let mut text = match (status.wanted, status.ready) {
            (true, true) => format!("откат {} мин", status.minutes),
            (true, false) => "откат запускается".into(),
            (false, _) => "откат выключен".to_string(),
        };
        if status.recording {
            text += ", идёт запись";
        }
        if let Some(game) = &status.game {
            text += &format!(", {game}");
        }
        text
    }

    fn handle_events(&mut self) -> bool {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Status(status) => {
                    recorder::tell_game(self.window, status.game.as_deref());
                    self.recording = status
                        .recording
                        .then(|| self.recording.unwrap_or_else(Instant::now));
                    self.status = status;
                    self.refresh();
                }
                Event::Notice { title, text } => self.notice(NIIF_WARNING, &title, &text),
                Event::Hint { title, text } => self.notice(NIIF_INFO | NIIF_NOSOUND, &title, &text),
                Event::Welcome => {
                    let keys = &self.settings.hotkeys;
                    let text = format!(
                        "{} сохраняет откат, {} короткий откат на {} с, {} начинает и \
                         останавливает запись. Остальное в меню значка рядом с часами.",
                        keys.save_replay,
                        keys.save_short,
                        self.settings.replay.short_seconds,
                        keys.record
                    );
                    self.notice(NIIF_INFO, "LimeRecord работает", &text);
                }
                Event::Settings(settings) => {
                    self.settings = *settings;
                    self.register_hotkeys();
                }
                Event::Stopped => return false,
            }
        }
        true
    }

    fn refresh(&mut self) {
        let look = Look {
            active: self.status.ready,
            recording: self.status.recording,
        };
        let mut old = None;
        if look != self.look
            && let Ok(icon) = icon::create(look)
        {
            old = Some(std::mem::replace(&mut self.icon, icon));
            self.look = look;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &self.data());
            if let Some(old) = old {
                let _ = DestroyIcon(old);
            }
        }
    }

    fn notice(&self, kind: NOTIFY_ICON_INFOTIP_FLAGS, title: &str, text: &str) {
        let mut data = self.data();
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = kind;
        copy(title, &mut data.szInfoTitle);
        copy(text, &mut data.szInfo);
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    fn register_hotkeys(&mut self) {
        let wanted = self.settings.hotkeys.clone();
        if self.hotkeys.as_ref() == Some(&wanted) {
            return;
        }
        let mut taken = Vec::new();
        let all = [
            (SAVE_REPLAY, &wanted.save_replay),
            (SAVE_SHORT, &wanted.save_short),
            (RECORD, &wanted.record),
            (MARK, &wanted.mark),
        ];
        // All of them first: a key may have moved from one to another.
        if self.hotkeys.is_some() {
            for (id, _) in all {
                let _ = unsafe { UnregisterHotKey(Some(self.window), id as i32) };
            }
        }
        for (id, hotkey) in all {
            let hotkey::Hotkey { modifiers, key, .. } = hotkey;
            let (window, id) = (Some(self.window), id as i32);
            unsafe {
                if RegisterHotKey(window, id, *modifiers | MOD_NOREPEAT, *key).is_err() {
                    taken.push(hotkey.to_string());
                }
            }
        }
        self.hotkeys = Some(wanted);
        if !taken.is_empty() {
            let text = format!(
                "Их уже использует другая программа: {}. Другие можно указать в настройках.",
                taken.join(", ")
            );
            self.paths.log(&text);
            self.notice(NIIF_WARNING, "Горячие клавиши не работают", &text);
        }
    }

    fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    fn menu(&self) -> Result<HMENU> {
        let status = &self.status;
        let keys = &self.settings.hotkeys;
        let mut summary = self.summary();
        if let Some(first) = summary.get(..2) {
            summary = first.to_uppercase() + &summary[2..];
        }
        let checked = |on: bool| if on { MF_CHECKED } else { MF_STRING };
        let enabled = |on: bool| if on { MF_STRING } else { MF_GRAYED };
        let record = if status.recording {
            "Остановить запись"
        } else {
            "Начать запись"
        };
        let line = (MF_SEPARATOR, 0, String::new());
        let items: [(MENU_ITEM_FLAGS, usize, String); 13] = [
            (MF_GRAYED, 0, summary),
            line.clone(),
            (MF_DEFAULT, OPEN, "Открыть LimeRecord".into()),
            (
                enabled(status.ready),
                SAVE_REPLAY,
                format!("Сохранить откат\t{}", keys.save_replay),
            ),
            (
                enabled(status.ready),
                SAVE_SHORT,
                format!(
                    "Сохранить короткий откат, {} с\t{}",
                    self.settings.replay.short_seconds, keys.save_short
                ),
            ),
            (MF_STRING, RECORD, format!("{record}\t{}", keys.record)),
            (
                enabled(status.ready || status.recording),
                MARK,
                format!("Поставить метку\t{}", keys.mark),
            ),
            (
                checked(status.wanted),
                REPLAY,
                "Держать откат наготове".into(),
            ),
            line.clone(),
            (MF_STRING, FOLDER, "Папка с клипами".into()),
            (
                checked(autostart::is_enabled()),
                AUTOSTART,
                "Запускать вместе с Windows".into(),
            ),
            line,
            (MF_STRING, QUIT, "Выход".into()),
        ];
        unsafe {
            let menu = CreatePopupMenu()?;
            for (flags, id, text) in items {
                // An ampersand would underline the next letter.
                AppendMenuW(menu, flags, id, &HSTRING::from(text.replace('&', "&&")))?;
            }
            Ok(menu)
        }
    }

    fn choose(&mut self, item: usize) {
        match item {
            SAVE_REPLAY => self.command(Command::SaveReplay),
            SAVE_SHORT => self.command(Command::SaveShort),
            RECORD => self.command(Command::ToggleRecording),
            MARK => self.command(Command::Mark),
            REPLAY => self.command(Command::ToggleReplay),
            QUIT => self.command(Command::Quit),
            AUTOSTART => {
                if let Err(e) = switch_autostart() {
                    self.notice(NIIF_WARNING, "Автозапуск не изменён", &e);
                }
            }
            _ => {}
        }
    }
}

/// Opening a program handles other messages meanwhile, so the tray is not borrowed here.
fn choose(item: usize) {
    match item {
        FOLDER => {
            if let Some(folder) = with(|tray| paths::clips(&tray.settings)) {
                let _ = fs::create_dir_all(&folder);
                let folder = HSTRING::from(folder.as_path());
                let none = PCWSTR::null();
                unsafe { ShellExecuteW(None, none, &folder, none, none, SW_SHOWNORMAL) };
            }
        }
        OPEN => {
            with(|tray| {
                if let Err(e) = tray.paths.start(WINDOW) {
                    tray.notice(NIIF_WARNING, "Окно не открылось", &format!("{WINDOW}: {e}"));
                }
            });
        }
        _ => {
            with(|tray| tray.choose(item));
        }
    }
}

fn switch_autostart() -> std::result::Result<(), String> {
    let program = paths::beside(RECORDER).map_err(|e| e.to_string())?;
    autostart::set((!autostart::is_enabled()).then_some(&*program))
}

/// Copies as much of `text` as fits, with the NUL at the end.
fn copy<const N: usize>(text: &str, field: &mut [u16; N]) {
    field.fill(0);
    let mut at = 0;
    for letter in text.chars() {
        let units = letter.len_utf16();
        if at + units >= N {
            break;
        }
        letter.encode_utf16(&mut field[at..]);
        at += units;
    }
}

fn open_menu(window: HWND) {
    let Some(Ok(menu)) = with(|tray| tray.menu()) else {
        return;
    };
    let mut at = POINT::default();
    let item = unsafe {
        let _ = GetCursorPos(&mut at);
        // Without this the menu stays open when the user clicks somewhere else, and without the
        // empty message it closes at once the next time.
        let _ = SetForegroundWindow(window);
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        let item = TrackPopupMenu(menu, flags, at.x, at.y, None, window, None);
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        item.0 as usize
    };
    choose(item);
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_EVENTS => {
            if with(Tray::handle_events) == Some(false) {
                let _ = unsafe { DestroyWindow(window) };
            }
        }
        WM_HOTKEY => {
            choose(wparam.0);
        }
        WM_ICON if lparam.0 as u32 == WM_LBUTTONUP => choose(OPEN),
        WM_ICON if [WM_RBUTTONUP, WM_CONTEXTMENU].contains(&(lparam.0 as u32)) => {
            open_menu(window);
        }
        WM_ACTION if Action::from_number(wparam.0).is_some() => choose(wparam.0),
        WM_STATE => {
            let (status, begun) =
                with(|tray| (tray.status.clone(), tray.recording)).unwrap_or_default();
            let state = State {
                running: true,
                wanted: status.wanted,
                ready: status.ready,
                recording: status.recording,
                seconds: begun.map_or(0, |time| time.elapsed().as_secs() as u32),
            };
            return LRESULT(state.to_number() as isize);
        }
        WM_AGAIN => {
            with(|tray| {
                let text = "Значок в области уведомлений, рядом с часами.";
                tray.notice(NIIF_INFO, "LimeRecord уже работает", text);
            });
        }
        // The installer asks for this, and so does Windows when it ends programs.
        WM_CLOSE => {
            choose(QUIT);
        }
        // Windows is shutting down and may end the program as soon as this returns. It waits five
        // seconds at most.
        WM_ENDSESSION if wparam.0 != 0 => {
            with(|tray| {
                tray.command(Command::Quit);
                let end = Instant::now() + Duration::from_millis(4500);
                let left = || end.saturating_duration_since(Instant::now());
                while let Ok(event) = tray.events.recv_timeout(left()) {
                    if matches!(event, Event::Stopped) {
                        break;
                    }
                }
            });
            let _ = unsafe { DestroyWindow(window) };
        }
        WM_DESTROY => {
            with(|tray| {
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &tray.data()) };
            });
            unsafe { PostQuitMessage(0) };
        }
        _ => {
            if with(|tray| {
                let again = message == tray.taskbar_created;
                if again {
                    tray.show();
                }
                again
            }) != Some(true)
            {
                return unsafe { DefWindowProcW(window, message, wparam, lparam) };
            }
        }
    }
    LRESULT(0)
}
