//! What the recorder in the notification area and its window share.

pub mod autostart;
pub mod game;
pub mod hotkey;
pub mod paths;
pub mod recorder;
pub mod room;
pub mod settings;

/// For tests: nothing appears on the screen, and the clipboard and the recycle bin stay as they
/// are.
pub fn is_hidden() -> bool {
    cfg!(debug_assertions) && std::env::var_os("LIMERECORD_HIDDEN").is_some()
}
