//! How the window talks to the recorder: through messages to the invisible window that the
//! recorder keeps for its icon.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowTextW, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetWindowTextW, WM_APP,
};
use windows::core::{HSTRING, PCWSTR, w};

/// File names of the two programs, which lie in one folder.
pub const RECORDER: &str = "limerecord.exe";
pub const WINDOW: &str = "limerecord-window.exe";

/// Class of the recorder's window.
pub const CLASS: PCWSTR = w!("LimeRecord");
/// The title of that window tells the game after this. With the name of the game alone it could be
/// taken for the window of the game.
const GAME: &str = "LimeRecord: ";
/// The program was started a second time.
pub const WM_AGAIN: u32 = WM_APP + 3;
/// Carries an [`Action`].
pub const WM_ACTION: u32 = WM_APP + 4;
/// Asks for the [`State`].
pub const WM_STATE: u32 = WM_APP + 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Action {
    SaveReplay = 1,
    ToggleRecording = 2,
    SaveShort = 8,
    Mark = 9,
}

impl Action {
    pub fn from_number(number: usize) -> Option<Self> {
        [
            Action::SaveReplay,
            Action::ToggleRecording,
            Action::SaveShort,
            Action::Mark,
        ]
        .into_iter()
        .find(|action| *action as usize == number)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct State {
    /// Whether the program runs at all.
    pub running: bool,
    /// Whether a replay should be kept.
    pub wanted: bool,
    /// Whether it is.
    pub ready: bool,
    pub recording: bool,
    /// For how long.
    pub seconds: u32,
}

/// Where the seconds begin in the number that a state travels as.
const SECONDS: usize = 8;

impl State {
    pub fn to_number(self) -> usize {
        let flags = [self.running, self.wanted, self.ready, self.recording];
        let flags = flags.into_iter().enumerate();
        flags.map(|(bit, on)| (on as usize) << bit).sum::<usize>()
            | (self.seconds as usize) << SECONDS
    }

    fn from_number(number: usize) -> Self {
        let bit = |bit: usize| number >> bit & 1 != 0;
        Self {
            running: bit(0),
            wanted: bit(1),
            ready: bit(2),
            recording: bit(3),
            seconds: (number >> SECONDS) as u32,
        }
    }
}

fn find() -> Option<HWND> {
    unsafe { FindWindowW(CLASS, PCWSTR::null()) }.ok()
}

/// Asks the recorder. One that is not there or does not answer is not running.
pub fn state() -> State {
    let mut answer = 0usize;
    if let Some(window) = find() {
        let (none, long) = (WPARAM(0), LPARAM(0));
        let answer = Some(&raw mut answer);
        unsafe { SendMessageTimeoutW(window, WM_STATE, none, long, SMTO_ABORTIFHUNG, 500, answer) };
    }
    State::from_number(answer)
}

/// Lets others know which game the recorder has recognised. `window` is its own.
pub fn tell_game(window: HWND, game: Option<&str>) {
    let title = game.map(|game| format!("{GAME}{game}"));
    let _ = unsafe { SetWindowTextW(window, &HSTRING::from(title.unwrap_or_default())) };
}

/// The game the recorder has recognised.
pub fn game() -> Option<String> {
    let mut title = [0u16; 256];
    let length = unsafe { GetWindowTextW(find()?, &mut title) };
    let title = String::from_utf16_lossy(&title[..length as usize]);
    title.strip_prefix(GAME).map(String::from)
}

fn post(message: u32, value: usize) -> bool {
    find().is_some_and(|window| {
        unsafe { PostMessageW(Some(window), message, WPARAM(value), LPARAM(0)) }.is_ok()
    })
}

/// Whether there is a recorder to carry it out.
pub fn send(action: Action) -> bool {
    post(WM_ACTION, action as usize)
}

/// Makes the recorder that already runs show itself.
pub fn announce() -> bool {
    post(WM_AGAIN, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_survive_the_way() {
        let hours = (30 * 60 * 60) << SECONDS;
        for number in (0..16).chain(hours..hours + 16) {
            assert_eq!(State::from_number(number).to_number(), number);
        }
    }
}
