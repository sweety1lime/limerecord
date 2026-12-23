//! Audio capture. Every source is captured as 48 kHz stereo 32-bit float: WASAPI converts to it on
//! request, and with one format for every source the tracks line up sample for sample.

mod loopback;
mod timeline;
pub mod wav;

use std::mem::size_of;

use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub use loopback::{AudioThread, LoopbackMode, Packet, ProcessLoopback};
pub use timeline::{Placement, Timeline};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

/// The sample format of every track.
pub fn wave_format() -> WAVEFORMATEX {
    let block_align = CHANNELS * size_of::<f32>() as u16;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * block_align as u32,
        nBlockAlign: block_align,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// The current time on the clock WASAPI stamps packets with: the performance counter, in 100 ns
/// units. The counter is shared by all processes.
pub fn now() -> i64 {
    let (mut counter, mut frequency) = (0, 0);
    // Both calls cannot fail on Windows XP and later.
    unsafe {
        QueryPerformanceCounter(&mut counter).expect("QueryPerformanceCounter failed");
        QueryPerformanceFrequency(&mut frequency).expect("QueryPerformanceFrequency failed");
    }
    // In i128 because the counter times 10^7 overflows i64 after a few weeks of uptime.
    (counter as i128 * 10_000_000 / frequency as i128) as i64
}
