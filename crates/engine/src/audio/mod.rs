//! Audio capture. Every source ends up as 48 kHz stereo 32-bit float: WASAPI converts the rate on
//! request, extra channels are folded down here, and with one format for every source the tracks
//! line up sample for sample.

mod input;
mod layout;
mod mixer;
mod programs;
mod resample;
mod timeline;
pub mod tracks;
pub mod wav;
pub mod worker;

use std::mem::size_of;

use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub use input::{AudioInput, AudioThread, LoopbackMode, Packet, device_layout};
pub use layout::Layout;
pub use timeline::{Timeline, frames_between};

pub const SAMPLE_RATE: u32 = 48_000;
/// Channels of every track.
pub const CHANNELS: u16 = 2;

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// 48 kHz 32-bit float with these channels.
pub fn wave_format(layout: Layout) -> WAVEFORMATEXTENSIBLE {
    let block_align = layout.channels * size_of::<f32>() as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: layout.channels,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * block_align as u32,
            nBlockAlign: block_align,
            wBitsPerSample: 32,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: layout.mask,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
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
