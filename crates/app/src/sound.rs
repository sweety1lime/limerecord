//! Short signals, made here rather than loaded from files.

use std::f32::consts::TAU;
use std::sync::OnceLock;

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

#[derive(Debug, Clone, Copy)]
pub enum Signal {
    Saved,
    RecordingStarted,
    RecordingStopped,
    Failed,
    Marked,
}

const RATE: u32 = 48_000;
/// -18 dBFS: heard over a game without startling anyone.
const VOLUME: f32 = 0.125;

/// Plays a signal in the background. The recorder leaves its own sound out of recordings.
pub fn play(signal: Signal) {
    static SOUNDS: OnceLock<[Vec<u8>; 5]> = OnceLock::new();
    let sounds = SOUNDS.get_or_init(|| {
        [
            wave(&[(880.0, 0.0), (1318.5, 0.09)]),
            wave(&[(659.3, 0.0)]),
            wave(&[(659.3, 0.0), (440.0, 0.09)]),
            wave(&[(220.0, 0.0), (220.0, 0.2)]),
            wave(&[(1318.5, 0.0)]),
        ]
    });
    let sound = &sounds[signal as usize];
    // With SND_MEMORY the "name" is the address of the sound, which must outlive the playing.
    let name = PCWSTR(sound.as_ptr() as *const u16);
    let _ = unsafe { PlaySoundW(name, None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT) };
}

/// A WAV file of tones, each given by its frequency and beginning in seconds.
fn wave(tones: &[(f32, f32)]) -> Vec<u8> {
    let end = tones
        .iter()
        .fold(0.0, |end: f32, (_, start)| end.max(*start))
        + 0.35;
    let samples: Vec<i16> = (0..(end * RATE as f32) as usize)
        .map(|i| {
            let time = i as f32 / RATE as f32;
            let sum: f32 = tones
                .iter()
                .map(|(frequency, start)| (frequency, time - start))
                .filter(|(_, time)| *time >= 0.0)
                .map(|(frequency, time)| {
                    let envelope = (time / 0.005).min(1.0) * (-time * 14.0).exp();
                    (TAU * frequency * time).sin() * envelope
                })
                .sum();
            (sum * VOLUME * i16::MAX as f32) as i16
        })
        .collect();
    let size = samples.len() as u32 * 2;
    let mut file = Vec::new();
    file.extend(b"RIFF");
    file.extend((36 + size).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16u32.to_le_bytes());
    file.extend([1u16, 1].map(u16::to_le_bytes).concat());
    file.extend([RATE, RATE * 2].map(u32::to_le_bytes).concat());
    file.extend([2u16, 16].map(u16::to_le_bytes).concat());
    file.extend(b"data");
    file.extend(size.to_le_bytes());
    file.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    file
}
