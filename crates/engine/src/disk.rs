//! Room on the disk. Whatever grows without a known end stops while some is left: the game and
//! Windows need it too, and a file that ends in time ends properly.

use std::path::Path;

use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::HSTRING;

use crate::{Error, Result};

/// What a recording leaves free: 1 GB, under three minutes at 50 Mbit/s.
pub(crate) const RESERVE: u64 = 1 << 30;

/// Fails if the disk of `folder` has less than `needed` bytes left.
pub(crate) fn check(folder: &Path, needed: u64) -> Result<()> {
    match free(folder) {
        Some(free) if free < needed => Err(Error::NoRoom {
            folder: folder.into(),
            free,
            needed,
        }),
        // Some network folders do not tell. Whether there is room turns out when writing.
        _ => Ok(()),
    }
}

/// Bytes that can still be written into this folder.
pub(crate) fn free(folder: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = tests::pretended(folder) {
        return Some(free);
    }
    let mut free = 0;
    let told =
        unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&raw mut free), None, None) };
    told.is_ok().then_some(free)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;

    static PRETENDED: Mutex<Option<HashMap<PathBuf, u64>>> = Mutex::new(None);

    /// Makes this module believe that a folder has only so much left.
    pub fn pretend(folder: &Path, free: u64) {
        let mut pretended = PRETENDED.lock().unwrap();
        let pretended = pretended.get_or_insert_default();
        pretended.insert(folder.into(), free);
    }

    pub fn pretended(folder: &Path) -> Option<u64> {
        PRETENDED.lock().unwrap().as_ref()?.get(folder).copied()
    }

    #[test]
    fn windows_tells_how_much_is_left() {
        let folder = std::env::temp_dir();
        assert!(free(&folder).is_some_and(|free| free > 0));
        assert!(check(&folder, 1).is_ok());
        let error = check(&folder, u64::MAX).unwrap_err();
        assert!(
            matches!(
                &error,
                Error::NoRoom {
                    needed: u64::MAX,
                    ..
                }
            ),
            "{error}"
        );
        // Nothing is known about a folder that does not exist, and nothing speaks against it.
        assert!(check(&folder.join("limerecord-is-not-here"), u64::MAX).is_ok());
    }
}
