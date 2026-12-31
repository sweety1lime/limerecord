//! Capture, encoding and muxing for LimeRecord.
//!
//! A frame stays on the GPU from capture to encoder: Desktop Duplication hands over a BGRA
//! texture, a shader converts it to NV12 inside a texture the encoder owns, and the hardware
//! encoder reads it from there. Only compressed packets reach system memory.

pub mod aac;
pub mod audio;
pub mod convert;
pub mod d3d;
mod disk;
pub mod duplication;
pub mod encode;
mod error;
pub mod mux;
pub mod output;
pub mod pacing;
pub mod pointer;
mod priority;
pub mod recorder;
pub mod replay;
pub mod usage;
pub mod window;

pub use error::{Error, Result};
