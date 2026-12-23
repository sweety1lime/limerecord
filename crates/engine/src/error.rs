use std::ffi::{CStr, c_char};

use limerecord_ffmpeg_sys as ff;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Windows(#[from] windows::core::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{call}: {message}")]
    Ffmpeg { call: &'static str, message: String },
    #[error("shader compilation failed: {0}")]
    Shader(String),
    #[error("performance counters: error 0x{0:08X}")]
    Pdh(u32),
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
            message: message.to_string_lossy().into_owned(),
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
