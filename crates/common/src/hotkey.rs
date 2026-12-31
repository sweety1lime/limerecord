//! Hotkeys as people write them: `Ctrl+Shift+F10`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_DELETE, VK_END, VK_F1, VK_HOME,
    VK_INSERT, VK_NEXT, VK_PAUSE, VK_PRIOR, VK_SCROLL, VK_SNAPSHOT,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hotkey {
    pub modifiers: HOT_KEY_MODIFIERS,
    /// Virtual key code.
    pub key: u32,
    text: String,
}

const NAMED: [(&str, u16); 9] = [
    ("Insert", VK_INSERT.0),
    ("Delete", VK_DELETE.0),
    ("Home", VK_HOME.0),
    ("End", VK_END.0),
    ("PageUp", VK_PRIOR.0),
    ("PageDown", VK_NEXT.0),
    ("PrintScreen", VK_SNAPSHOT.0),
    ("ScrollLock", VK_SCROLL.0),
    ("Pause", VK_PAUSE.0),
];

impl Hotkey {
    /// Whether both stand for the same keys, however they are written.
    pub fn is_same(&self, other: &Self) -> bool {
        (self.modifiers, self.key) == (other.modifiers, other.key)
    }
}

impl FromStr for Hotkey {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        let mut key = None;
        for part in text.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" => modifiers |= MOD_CONTROL,
                "shift" => modifiers |= MOD_SHIFT,
                "alt" => modifiers |= MOD_ALT,
                "win" => modifiers |= MOD_WIN,
                _ => {
                    let code = key_code(part)
                        .ok_or_else(|| format!("клавиша «{part}» в «{text}» не распознана"))?;
                    if key.replace(code).is_some() {
                        return Err(format!("в «{text}» больше одной обычной клавиши"));
                    }
                }
            }
        }
        let key = key.ok_or_else(|| format!("в «{text}» нет обычной клавиши"))?;
        // A bare letter would no longer reach any other program.
        let harmless = !(0x30..=0x5A).contains(&key);
        if !harmless && (modifiers & (MOD_CONTROL | MOD_ALT | MOD_WIN)).0 == 0 {
            return Err(format!("к «{text}» нужно добавить Ctrl, Alt или Win"));
        }
        Ok(Self {
            modifiers,
            key,
            text: text.trim().into(),
        })
    }
}

fn key_code(name: &str) -> Option<u32> {
    if let [byte] = name.as_bytes()
        && byte.is_ascii_alphanumeric()
    {
        return Some(byte.to_ascii_uppercase() as u32);
    }
    if let Some(number) = name.strip_prefix(['F', 'f'])
        && let Ok(number @ 1..=24) = number.parse::<u32>()
    {
        return Some(VK_F1.0 as u32 + number - 1);
    }
    NAMED
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, code)| *code as u32)
}

impl TryFrom<String> for Hotkey {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl From<Hotkey> for String {
    fn from(hotkey: Hotkey) -> Self {
        hotkey.text
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combinations_are_understood() {
        let hotkey: Hotkey = "ctrl + Shift+f10".parse().unwrap();
        assert_eq!(hotkey.modifiers, MOD_CONTROL | MOD_SHIFT);
        assert_eq!(hotkey.key, 0x79);
        assert_eq!("Alt+s".parse::<Hotkey>().unwrap().key, 'S' as u32);
        assert_eq!("PageUp".parse::<Hotkey>().unwrap().key, 0x21);
    }

    #[test]
    fn nonsense_is_refused() {
        for text in [
            "", "Ctrl", "Ctrl+", "Ctrl+A+B", "Ctrl+F25", "Ctrl+Foo", "A", "Shift+A",
        ] {
            assert!(text.parse::<Hotkey>().is_err(), "{text}");
        }
    }
}
