//! New versions: finding out about them, fetching the installer and starting it.
//!
//! Beside the installer each release has `update.txt`, signed by scripts/sign-update.ps1. Without
//! the right signature nothing that comes from the network is believed.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use limerecord_common::paths;
use limerecord_common::settings::Settings;
use serde::Deserialize;
use tauri::State;
use tauri::ipc::Channel;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE,
    BCRYPT_ECDSA_PUBLIC_P256_MAGIC, BCRYPT_FLAGS, BCRYPT_KEY_HANDLE, BCRYPT_SHA256_ALG_HANDLE,
    BCryptDestroyKey, BCryptHash, BCryptImportKeyPair, BCryptVerifySignature,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::w;

use crate::{App, Result, background, is_hidden, net, shell};

/// The public part of the key that updates are signed with: two coordinates on P-256.
const KEY: &str = include_str!("../update-key.txt");
const RELEASES: &str = "https://github.com/sweety1lime/limerecord/releases";
/// How long an answer counts.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// More than any installer will have, in bytes.
const LARGEST: u64 = 1 << 30;

/// One update at a time.
static RUNNING: Mutex<()> = Mutex::new(());
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Tests of the window take the place of an older version or of another source.
fn or_for_tests(name: &str, usual: &str) -> String {
    match std::env::var(name) {
        Ok(value) if cfg!(debug_assertions) => value,
        _ => usual.trim().to_owned(),
    }
}

pub fn version() -> String {
    or_for_tests("LIMERECORD_VERSION", env!("CARGO_PKG_VERSION"))
}

#[derive(Debug, Deserialize)]
struct Update {
    version: String,
    /// Of the installer.
    size: u64,
    sha256: String,
}

impl Update {
    /// Reads `update.txt`, if whoever has the key has written it.
    fn read(text: &str, key: &str) -> Option<Self> {
        let (signature, words) = text.trim_end().split_once('\n')?;
        verify(key, words.as_bytes(), signature)?;
        let update: Self = serde_json::from_str(words).ok()?;
        numbers(&update.version)?;
        (update.size <= LARGEST).then_some(update)
    }

    fn is_newer_than(&self, version: &str) -> bool {
        numbers(&self.version) > numbers(version)
    }
}

/// Only digits and dots, so that it can be a part of file names and addresses.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|part| {
        let is_number = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        is_number.then(|| part.parse().ok()).flatten()
    });
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    let hex = hex.as_bytes().as_chunks::<2>();
    if !hex.1.is_empty() {
        return None;
    }
    let digit = |digit: u8| char::from(digit).to_digit(16);
    let byte = |[high, low]: &[u8; 2]| Some((digit(*high)? * 16 + digit(*low)?) as u8);
    hex.0.iter().map(byte).collect()
}

fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    let algorithm: BCRYPT_ALG_HANDLE = BCRYPT_SHA256_ALG_HANDLE;
    unsafe { BCryptHash(algorithm, None, data, &mut hash) }
        .is_ok()
        .then_some(hash)
}

/// `None` unless `signature` was made for `words` with the private part of `key`.
fn verify(key: &str, words: &[u8], signature: &str) -> Option<()> {
    let point = bytes(key).filter(|point| point.len() == 64)?;
    let signature = bytes(signature.trim())?;
    let hash = sha256(words)?;
    // BCRYPT_ECCKEY_BLOB: what kind of key it is, the length of a coordinate, the two of them.
    let mut blob = BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes().to_vec();
    blob.extend(32u32.to_le_bytes());
    blob.extend(point);
    unsafe {
        let mut key = BCRYPT_KEY_HANDLE::default();
        let kind = BCRYPT_ECCPUBLIC_BLOB;
        BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, kind, &mut key, &blob, 0)
            .ok()
            .ok()?;
        let result = BCryptVerifySignature(key, None, &hash, &signature, BCRYPT_FLAGS(0));
        let _ = BCryptDestroyKey(key);
        result.is_ok().then_some(())
    }
}

/// Whether the installer has put this copy here. Any other it would not renew.
fn is_installed() -> bool {
    let mut folder = [0u16; 1024];
    let mut size = size_of_val(&folder) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LimeRecord"),
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(folder.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let real = |path: PathBuf| path.canonicalize().ok();
    let text = String::from_utf16_lossy(&folder);
    let folder = real(text.trim_end_matches('\0').into());
    let own = paths::beside("").ok().and_then(real);
    result == ERROR_SUCCESS && folder.is_some() && folder == own
}

/// The update there is according to the last answer.
fn known(app: &App) -> Option<Update> {
    let text = fs::read_to_string(app.paths.updates.join("update.txt")).ok()?;
    let update = Update::read(&text, &or_for_tests("LIMERECORD_UPDATE_KEY", KEY))?;
    update.is_newer_than(&version()).then_some(update)
}

/// The version that can be installed. GitHub is asked once a day, or when the user wants to know.
#[tauri::command]
pub async fn update_check(app: State<'_, App>, now: bool) -> Result<Option<String>> {
    let is_wanted = Settings::load(&app.paths.settings).is_ok_and(|s| s.updates.check);
    if !is_installed() && !is_hidden() {
        return if now {
            Err("Эта копия запущена без установки. Новую версию поставь установщиком.".into())
        } else {
            Ok(None)
        };
    }
    if !now && !is_wanted {
        return Ok(None);
    }
    let path = app.paths.updates.join("update.txt");
    let age = fs::metadata(&path)
        .and_then(|file| file.modified())
        .ok()
        .and_then(|time| SystemTime::now().duration_since(time).ok());
    if now || age.is_none_or(|age| age > DAY) {
        let releases = or_for_tests("LIMERECORD_RELEASES", RELEASES);
        let answer = background(move || {
            let url = format!("{releases}/latest/download/update.txt");
            let text = net::get(&url, 4096, |_| true)?;
            fs::create_dir_all(path.parent().unwrap_or(&path))
                .and_then(|()| fs::write(&path, text))
                .map_err(|e| e.to_string())
        })
        .await;
        // Nobody has asked, so nobody needs to hear that there is no network.
        if let Err(e) = answer {
            app.paths.log(&format!("no answer about updates: {e}"));
            if now {
                return Err(e);
            }
        }
    }
    Ok(known(&app).map(|update| update.version))
}

/// Fetches the installer and starts it. It closes this program and opens the new version.
#[tauri::command]
pub async fn update_run(app: State<'_, App>, progress: Channel<f64>) -> Result<()> {
    if app.export.lock().is_ok_and(|export| export.is_some()) {
        return Err("Клип ещё готовится. Дождись его и нажми ещё раз.".into());
    }
    let update = known(&app).ok_or("Новой версии больше нет.")?;
    let folder = app.paths.updates.clone();
    CANCELLED.store(false, Ordering::Relaxed);
    let result = background(move || {
        let _one = RUNNING.try_lock().map_err(|_| "Обновление уже идёт.")?;
        run(&update, &folder, &progress)
    })
    .await;
    if let Err(e) = &result {
        app.paths.log(&format!("update failed: {e}"));
    }
    result
}

fn run(update: &Update, folder: &std::path::Path, progress: &Channel<f64>) -> Result<()> {
    let releases = or_for_tests("LIMERECORD_RELEASES", RELEASES);
    let version = &update.version;
    let name = format!("LimeRecord-{version}-setup.exe");
    let url = format!("{releases}/download/v{version}/{name}");
    let mut told = -1.0;
    let setup = net::get(&url, update.size, |got| {
        let share = (got as f64 / update.size as f64 * 100.0).floor() / 100.0;
        if share != told {
            told = share;
            let _ = progress.send(share);
        }
        !CANCELLED.load(Ordering::Relaxed)
    })?;
    let is_right = setup.len() as u64 == update.size
        && sha256(&setup).is_some_and(|hash| bytes(&update.sha256).is_some_and(|b| b == hash));
    if !is_right {
        return Err("Скачалось не то, что подписано. Попробуй ещё раз позже.".into());
    }
    let path = folder.join(name);
    fs::write(&path, setup).map_err(|e| format!("Установщик не сохранился: {e}"))?;
    if is_hidden() {
        return Ok(());
    }
    // It ends this program, so what comes after is only reached when something is wrong.
    let status = Command::new(&path)
        .args(["/S", "/WINDOW"])
        .spawn()
        .and_then(|mut setup| setup.wait())
        .map_err(|e| format!("Установщик не запускается: {e}"))?;
    if status.success() {
        return Ok(());
    }
    Err("Установщик не справился: программа не закрылась или файлы заняты.".into())
}

#[tauri::command]
pub fn update_cancel() {
    CANCELLED.store(true, Ordering::Relaxed);
}

/// Opens the page that says what is new.
#[tauri::command]
pub fn update_page() -> Result<()> {
    shell::browse(&format!("{RELEASES}/latest"))
}

/// Removes the installer of this version, which has done its work.
pub fn clean(app: &App) {
    for file in fs::read_dir(&app.paths.updates)
        .into_iter()
        .flatten()
        .flatten()
    {
        if file.path().extension().is_some_and(|e| e == "exe") {
            let _ = fs::remove_file(file.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made by scripts/sign-update.ps1 with a key that was thrown away.
    const TEST_KEY: &str = concat!(
        "d4c345709c6619a5dbdf4708288b8e2f6d6be0c39a5a5c06caea7dba177d8ad7",
        "25df9453373a91a569426b0b9e9339dc5d8d7af6f12de3205f714988041af829"
    );
    const TEXT: &str = concat!(
        "c3b2ee9ea0bf43e4460eaf6dd06d7c897371b75a08ab42cab36847abe73b4d18",
        "4bc29ff30222be528e1a61fbfdf37966ce6a60f8639d1e9e4ac754e1f51a253a\n",
        r#"{"version":"9.8.7","size":17,"#,
        r#""sha256":"03417df728876f01355fb18e06304308fcedf558bdd124a20db34c92450ec5bb"}"#,
        "\n"
    );

    #[test]
    fn only_what_is_signed_is_believed() {
        let update = Update::read(TEXT, TEST_KEY).unwrap();
        assert_eq!((update.version.as_str(), update.size), ("9.8.7", 17));
        let hash = sha256(b"a small installer").unwrap();
        assert_eq!(bytes(&update.sha256).unwrap(), hash);

        // Another key, another version, another signature, nothing at all.
        assert!(Update::read(TEXT, KEY.trim()).is_none());
        assert!(Update::read(&TEXT.replace("9.8.7", "9.8.8"), TEST_KEY).is_none());
        assert!(Update::read(&TEXT.replacen("c3", "c4", 1), TEST_KEY).is_none());
        assert!(Update::read(TEXT.split_once('\n').unwrap().1, TEST_KEY).is_none());
        assert!(Update::read("<html>Not found</html>", TEST_KEY).is_none());
        assert!(Update::read("", TEST_KEY).is_none());
    }

    #[test]
    fn the_built_in_key_can_be_used() {
        assert_eq!(bytes(KEY.trim()).unwrap().len(), 64);
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        let update = |version: &str| Update {
            version: version.into(),
            size: 1,
            sha256: String::new(),
        };
        assert!(update("0.10.0").is_newer_than("0.9.12"));
        assert!(update("1.0.0").is_newer_than("0.99.99"));
        assert!(!update("0.4.0").is_newer_than("0.4.0"));
        assert!(!update("0.3.9").is_newer_than("0.4.0"));
        for wrong in ["1.2", "1.2.3.4", "1.2.x", "1.2.3/..", "+1.2.3", ""] {
            assert_eq!(numbers(wrong), None, "{wrong}");
        }
        assert!(numbers(env!("CARGO_PKG_VERSION")).is_some());
    }
}
