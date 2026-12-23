//! Compressing sound with FFmpeg's own AAC encoder, which every player and website understands.

use limerecord_ffmpeg_sys as ff;

use crate::audio::{CHANNELS, SAMPLE_RATE};
use crate::encode::{Codec, Packet};
use crate::error::check;
use crate::{Error, Result};

/// Enough for stereo to be indistinguishable from the original. Silence takes next to nothing.
const BIT_RATE: i64 = 320_000;

pub struct AudioEncoder {
    codec: Codec,
    /// Samples per channel in one AAC frame.
    frame_size: usize,
    /// Interleaved stereo short of a whole frame.
    pending: Vec<f32>,
    /// Samples per channel sent so far.
    sent: i64,
}

impl AudioEncoder {
    pub fn new(global_header: bool) -> Result<Self> {
        let codec = Codec::open("aac", |context| {
            context.sample_rate = SAMPLE_RATE as i32;
            context.sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
            context.bit_rate = BIT_RATE;
            context.time_base = ff::AVRational {
                num: 1,
                den: SAMPLE_RATE as i32,
            };
            unsafe { ff::av_channel_layout_default(&mut context.ch_layout, CHANNELS as i32) };
            if global_header {
                context.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            }
            Ok(())
        })?;
        Ok(Self {
            frame_size: codec.context().frame_size as usize,
            codec,
            pending: Vec::new(),
            sent: 0,
        })
    }

    /// Continues the track with interleaved stereo. Every packet that gets ready goes to `sink`.
    pub fn encode(
        &mut self,
        samples: &[f32],
        mut sink: impl FnMut(Packet) -> Result<()>,
    ) -> Result<()> {
        self.pending.extend_from_slice(samples);
        let pending = std::mem::take(&mut self.pending);
        let frames = pending.chunks_exact(self.frame_size * CHANNELS as usize);
        self.pending.extend_from_slice(frames.remainder());
        for frame in frames {
            self.send(frame)?;
            while let Some(packet) = self.codec.receive()? {
                sink(packet)?;
            }
        }
        Ok(())
    }

    /// Completes the track.
    pub fn finish(mut self, mut sink: impl FnMut(Packet) -> Result<()>) -> Result<()> {
        let rest = std::mem::take(&mut self.pending);
        if !rest.is_empty() {
            self.send(&rest)?;
        }
        self.codec.end()?;
        while let Some(packet) = self.codec.receive()? {
            sink(packet)?;
        }
        Ok(())
    }

    fn send(&mut self, samples: &[f32]) -> Result<()> {
        let count = samples.len() / CHANNELS as usize;
        let frame = Frame(unsafe { ff::av_frame_alloc() });
        if frame.0.is_null() {
            return Err(Error::Unsupported("cannot allocate a frame".into()));
        }
        unsafe {
            let raw = &mut *frame.0;
            raw.nb_samples = count as i32;
            raw.format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP.0;
            raw.sample_rate = SAMPLE_RATE as i32;
            raw.pts = self.sent;
            ff::av_channel_layout_default(&mut raw.ch_layout, CHANNELS as i32);
            check("av_frame_get_buffer", ff::av_frame_get_buffer(raw, 0))?;
            for channel in 0..CHANNELS as usize {
                // SAFETY: a planar float frame has one plane of `nb_samples` floats per channel.
                let plane = std::slice::from_raw_parts_mut(raw.data[channel] as *mut f32, count);
                let source = samples[channel..].iter().step_by(CHANNELS as usize);
                for (to, from) in plane.iter_mut().zip(source) {
                    *to = *from;
                }
            }
        }
        self.codec.send(frame.0)?;
        self.sent += count as i64;
        Ok(())
    }

    pub(crate) fn codec(&self) -> &Codec {
        &self.codec
    }
}

struct Frame(*mut ff::AVFrame);

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_cover_the_whole_track() {
        const LENGTH: usize = 48_000 + 123;
        let mut encoder = AudioEncoder::new(true).unwrap();
        let tone: Vec<f32> = (0..LENGTH)
            .flat_map(|i| [(i as f32 * 0.13).sin() * 0.5; 2])
            .collect();
        let mut packets = Vec::new();
        for part in tone.chunks(961 * 2) {
            encoder
                .encode(part, |mut packet| {
                    packets.push((packet.raw().pts, packet.raw().duration));
                    Ok(())
                })
                .unwrap();
        }
        encoder
            .finish(|mut packet| {
                packets.push((packet.raw().pts, packet.raw().duration));
                Ok(())
            })
            .unwrap();
        // AAC starts with a frame of its own, which players cut off.
        assert_eq!(packets[0].0, -1024);
        assert!(packets.windows(2).all(|p| p[0].0 + p[0].1 == p[1].0));
        let (last, duration) = packets[packets.len() - 1];
        assert!(last + duration >= LENGTH as i64);
    }
}
