//! 32-bit float WAV files, for listening to captured tracks and checking them with tools.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

use super::{CHANNELS, SAMPLE_RATE};

const FRAME_BYTES: u64 = CHANNELS as u64 * 4;
const HEADER_BYTES: u64 = 58;

pub struct WavWriter {
    file: BufWriter<File>,
    frames: u64,
}

impl WavWriter {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut file = BufWriter::new(File::create(path)?);
        // Sizes are known only at the end; finish() writes the header again.
        file.write_all(&header(0)?)?;
        Ok(Self { file, frames: 0 })
    }

    /// Appends interleaved stereo samples.
    pub fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        for sample in samples {
            self.file.write_all(&sample.to_le_bytes())?;
        }
        self.frames += (samples.len() / CHANNELS as usize) as u64;
        Ok(())
    }

    pub fn write_silence(&mut self, frames: u64) -> io::Result<()> {
        const ZEROS: [u8; 4096] = [0; 4096];
        let mut left = frames * FRAME_BYTES;
        while left > 0 {
            let chunk = left.min(ZEROS.len() as u64) as usize;
            self.file.write_all(&ZEROS[..chunk])?;
            left -= chunk as u64;
        }
        self.frames += frames;
        Ok(())
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn finish(mut self) -> io::Result<()> {
        let header = header(self.frames)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&header)?;
        self.file.flush()
    }
}

/// A RIFF header with the `fmt `, `fact` and `data` chunks that formats other than integer PCM need.
fn header(frames: u64) -> io::Result<Vec<u8>> {
    let too_long = || io::Error::new(io::ErrorKind::InvalidData, "a WAV file cannot exceed 4 GiB");
    let data = u32::try_from(frames * FRAME_BYTES).map_err(|_| too_long())?;
    let riff = u32::try_from(HEADER_BYTES - 8 + data as u64).map_err(|_| too_long())?;
    let frames = frames as u32;

    let mut header = Vec::with_capacity(HEADER_BYTES as usize);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&riff.to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&18u32.to_le_bytes());
    header.extend_from_slice(&3u16.to_le_bytes()); // WAVE_FORMAT_IEEE_FLOAT
    header.extend_from_slice(&CHANNELS.to_le_bytes());
    header.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    header.extend_from_slice(&(SAMPLE_RATE * FRAME_BYTES as u32).to_le_bytes());
    header.extend_from_slice(&(FRAME_BYTES as u16).to_le_bytes());
    header.extend_from_slice(&32u16.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes()); // no extra format bytes
    header.extend_from_slice(b"fact");
    header.extend_from_slice(&4u32.to_le_bytes());
    header.extend_from_slice(&frames.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data.to_le_bytes());
    debug_assert_eq!(header.len() as u64, HEADER_BYTES);
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn writes_samples_and_silence_with_matching_sizes() {
        let path = std::env::temp_dir().join(format!("limerecord-wav-{}.wav", std::process::id()));
        let mut wav = WavWriter::create(&path).unwrap();
        wav.write(&[0.5, -0.5, 0.25, -0.25]).unwrap();
        wav.write_silence(3).unwrap();
        wav.write(&[1.0, -1.0]).unwrap();
        assert_eq!(wav.frames(), 6);
        wav.finish().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32_at(&bytes, 4) as usize, bytes.len() - 8);
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(u32_at(&bytes, 24), 48_000);
        assert_eq!(&bytes[38..42], b"fact");
        assert_eq!(u32_at(&bytes, 46), 6);
        assert_eq!(&bytes[50..54], b"data");
        assert_eq!(u32_at(&bytes, 54), 6 * 8);

        let samples: Vec<f32> = bytes[58..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        assert_eq!(
            samples,
            [
                0.5, -0.5, 0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, -1.0
            ]
        );
    }
}
