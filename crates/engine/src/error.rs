use std::ffi::{CStr, c_char};
use std::io;
use std::path::PathBuf;

use limerecord_ffmpeg_sys as ff;
use windows::Win32::Foundation::{ERROR_DISK_FULL, ERROR_FILE_NOT_FOUND};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Windows(#[from] windows::core::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{call}: {message}")]
    Ffmpeg {
        call: &'static str,
        code: i32,
        message: String,
    },
    #[error("shader compilation failed: {0}")]
    Shader(String),
    #[error("performance counters: error 0x{0:08X}")]
    Pdh(u32),
    /// Counted from 1 in the order of Windows; 0 is the main one.
    #[error("there is no monitor {0}")]
    NoMonitor(usize),
    /// Windows does not hand over the picture of the monitor.
    #[error("the screen is out of reach: {0}")]
    Screen(windows::core::Error),
    /// No encoder of the graphics card works, or not the one that was `asked` for. The cause is
    /// that of the encoder which suits the card best.
    #[error("no video encoder works: {cause}")]
    Encoder { asked: bool, cause: Box<Error> },
    #[error("{} has {free} bytes left, {needed} are needed", folder.display())]
    NoRoom {
        folder: PathBuf,
        free: u64,
        needed: u64,
    },
    /// Not a single picture has arrived so far.
    #[error("there is no picture to save yet")]
    NothingYet,
    #[error("the recorder has stopped")]
    Stopped,
    #[error("{0}")]
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn ffmpeg(call: &'static str, code: i32) -> Self {
        let mut buffer = [0 as c_char; 256];
        // SAFETY: av_strerror always NUL-terminates within the given size.
        let message = unsafe {
            ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len());
            CStr::from_ptr(buffer.as_ptr())
        };
        Error::Ffmpeg {
            call,
            code,
            message: message.to_string_lossy().into_owned(),
        }
    }

    /// What is wrong with a file or its disk, whoever has noticed it. `None` for everything else.
    pub fn file_trouble(&self) -> Option<io::ErrorKind> {
        const NOT_FOUND: i32 = ff::AVERROR(ff::ENOENT);
        const DENIED: i32 = ff::AVERROR(ff::EACCES);
        const FULL: i32 = ff::AVERROR(ff::ENOSPC);

        match self {
            Error::NoRoom { .. } => Some(io::ErrorKind::StorageFull),
            // Windows' protection against ransomware pretends that a file does not exist which is
            // about to be created. When its folder is missing the error is another one.
            Error::Io(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
                Some(io::ErrorKind::PermissionDenied)
            }
            Error::Io(e) => Some(e.kind()),
            Error::Windows(e) if e.code() == ERROR_DISK_FULL.to_hresult() => {
                Some(io::ErrorKind::StorageFull)
            }
            Error::Ffmpeg { code, .. } => match *code {
                FULL => Some(io::ErrorKind::StorageFull),
                DENIED => Some(io::ErrorKind::PermissionDenied),
                NOT_FOUND => Some(io::ErrorKind::NotFound),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Turns a negative FFmpeg return code into an error.
pub(crate) fn check(call: &'static str, code: i32) -> Result<i32> {
    if code < 0 {
        Err(Error::ffmpeg(call, code))
    } else {
        Ok(code)
    }
}
