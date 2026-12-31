//! What the window needs from Windows itself.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::{ptr, slice};

use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Shell::{
    DROPFILES, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, ILCreateFromPathW,
    ILFree, IShellItem, SHCreateItemFromParsingName, SHFILEOPSTRUCTW, SHFileOperationW,
    SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_OK, MessageBoxW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetWindowPos,
};
use windows::core::{Error, HSTRING, PCWSTR, w};

use crate::Result;

const CF_HDROP: u32 = 15;

fn text(error: Error) -> String {
    error.message()
}

pub fn message(problem: &str) {
    let title = w!("LimeRecord не запустился");
    unsafe { MessageBoxW(None, &HSTRING::from(problem), title, MB_OK | MB_ICONERROR) };
}

/// Shows a window beside all monitors, without giving it the keyboard. A place like that cannot be
/// asked for when the window is made: it would appear in the middle of the screen.
pub fn show_out_of_sight(window: isize) {
    let flags = SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER;
    let _ = unsafe { SetWindowPos(HWND(window as *mut _), None, -20_000, 0, 0, 0, flags) };
}

/// A list of one path as the shell takes it, ended by two NULs.
fn list(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0, 0]).collect()
}

/// Moves a file to the recycle bin.
pub fn recycle(path: &Path) -> Result<()> {
    let from = list(path);
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 || operation.fAnyOperationsAborted.as_bool() {
        return Err("Файл не удалился. Возможно, он открыт в другой программе.".into());
    }
    Ok(())
}

/// Puts a file on the clipboard, as copying it in Explorer does.
pub fn copy(path: &Path) -> Result<()> {
    let files = list(path);
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    unsafe {
        let size = size_of::<DROPFILES>() + files.len() * 2;
        let memory = GlobalAlloc(GMEM_MOVEABLE, size).map_err(text)?;
        let data = GlobalLock(memory) as *mut u8;
        if data.is_null() {
            return Err(text(Error::from_thread()));
        }
        // SAFETY: `data` has room for the header and the list; DROPFILES needs no alignment.
        ptr::write_unaligned(data.cast(), header);
        let place = data.add(size_of::<DROPFILES>());
        ptr::copy_nonoverlapping(files.as_ptr().cast::<u8>(), place, files.len() * 2);
        let _ = GlobalUnlock(memory);

        OpenClipboard(None).map_err(|_| "Буфер обмена занят другой программой.")?;
        // From here on the memory belongs to the clipboard.
        let result = EmptyClipboard()
            .and_then(|()| SetClipboardData(CF_HDROP, Some(HANDLE(memory.0))).map(|_| ()));
        let _ = CloseClipboard();
        result.map_err(text)
    }
}

/// Opens a folder or a file with the program Windows has for it.
pub fn open(path: &Path) -> Result<()> {
    run(&HSTRING::from(path), PCWSTR::null())
}

/// Opens a page in the browser.
pub fn browse(address: &str) -> Result<()> {
    run(&address.into(), PCWSTR::null())
}

/// Windows has no program for .toml files by default.
pub fn edit(path: &Path) -> Result<()> {
    let argument = HSTRING::from(format!("\"{}\"", path.display()));
    run(&"notepad.exe".into(), PCWSTR(argument.as_ptr()))
}

fn run(what: &HSTRING, argument: PCWSTR) -> Result<()> {
    let none = PCWSTR::null();
    let result = unsafe { ShellExecuteW(None, none, what, argument, none, SW_SHOWNORMAL) };
    // Documented: anything up to 32 is an error code.
    if result.0 as usize > 32 {
        Ok(())
    } else {
        Err(format!("Не открывается {}", what.to_string_lossy()))
    }
}

/// Shows a file in its folder.
pub fn reveal(path: &Path) -> Result<()> {
    // Threads of the runtime may have been set up for COM already; either way it is ready.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let path = path.canonicalize().map_err(|e| e.to_string())?;
    // The shell does not know the \\?\ in front of canonical paths.
    let path = path.to_string_lossy().replacen(r"\\?\", "", 1);
    unsafe {
        let item = ILCreateFromPathW(&HSTRING::from(path));
        if item.is_null() {
            return Err("Файл не найден.".into());
        }
        let result = SHOpenFolderAndSelectItems(item, None, 0);
        ILFree(Some(item));
        result.map_err(text)
    }
}

/// Lets the user choose the folder for clips, beginning at `now`. `None` if they change their mind.
pub fn pick_folder(owner: isize, now: &Path) -> Result<Option<PathBuf>> {
    // A second click may come before the dialog blocks the window.
    static OPEN: Mutex<()> = Mutex::new(());
    let Ok(_open) = OPEN.try_lock() else {
        return Ok(None);
    };
    let owner = HWND(owner as *mut _);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(text)?;
        let pick = || {
            dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            dialog.SetTitle(w!("Папка для откатов и записей"))?;
            // The folder for clips is made with the first of them.
            if let Some(there) = now.ancestors().find(|folder| folder.is_dir()) {
                let there = HSTRING::from(there);
                let item: IShellItem = SHCreateItemFromParsingName(&there, None)?;
                dialog.SetFolder(&item)?;
            }
            dialog.Show(Some(owner))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = String::from_utf16_lossy(slice::from_raw_parts(name.0, name.len()));
            CoTaskMemFree(Some(name.0.cast()));
            windows::core::Result::Ok(PathBuf::from(path))
        };
        match pick() {
            Ok(path) => Ok(Some(path)),
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
            Err(e) => Err(text(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, SetProcessWindowStation,
        SetThreadDesktop,
    };
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    use super::*;

    #[test]
    fn a_copied_file_can_be_pasted() {
        const ALL: u32 = 0x1000_0000;
        // The station outlives the test, so what an earlier run has copied is still there.
        let name = format!(
            r"C:\Клипы\Hades II\Откат {} (Discord).mp4",
            std::process::id()
        );
        let path = Path::new(&name);
        unsafe {
            // A window station has its own clipboard: the one in use must not change.
            let station = CreateWindowStationW(PCWSTR::null(), 0, ALL, None).unwrap();
            SetProcessWindowStation(station).unwrap();
            let flags = DESKTOP_CONTROL_FLAGS(0);
            let desktop =
                CreateDesktopW(w!("test"), PCWSTR::null(), None, flags, ALL, None).unwrap();
            SetThreadDesktop(desktop).unwrap();

            copy(path).unwrap();
            OpenClipboard(None).unwrap();
            let files = HDROP(GetClipboardData(CF_HDROP).unwrap().0);
            let mut pasted = [0; 260];
            assert_eq!(DragQueryFileW(files, u32::MAX, None), 1);
            let length = DragQueryFileW(files, 0, Some(&mut pasted)) as usize;
            CloseClipboard().unwrap();
            assert_eq!(
                String::from_utf16_lossy(&pasted[..length]),
                path.to_string_lossy()
            );
        }
    }
}
