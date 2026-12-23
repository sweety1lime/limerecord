//! Speaker layouts and folding them down to stereo.

use std::f32::consts::FRAC_1_SQRT_2;

/// The channels of a stream: how many, and which speakers they feed (`SPEAKER_*` bits, one per
/// channel in ascending order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Layout {
    pub channels: u16,
    pub mask: u32,
}

const FRONT_LEFT: u32 = 0x1;
const FRONT_RIGHT: u32 = 0x2;
const LOW_FREQUENCY: u32 = 0x8;
const BACK_LEFT: u32 = 0x10;
const BACK_RIGHT: u32 = 0x20;
const SIDE_LEFT: u32 = 0x200;
const SIDE_RIGHT: u32 = 0x400;

impl Layout {
    pub const STEREO: Self = Self {
        channels: 2,
        mask: FRONT_LEFT | FRONT_RIGHT,
    };

    /// A layout as a device reports it. Devices may leave the mask out.
    pub fn new(channels: u16, mask: u32) -> Self {
        let mask = if mask.count_ones() == channels as u32 {
            mask
        } else {
            match channels {
                1 => 0x4,
                2 => 0x3,
                4 => 0x33,
                6 => 0x3F,
                8 => 0x63F,
                _ => 0,
            }
        };
        Self { channels, mask }
    }

    /// How much of each channel goes into the left and the right one. The front pair passes
    /// unchanged, so stereo sound keeps its level on a 7.1 device; Windows' own fold-down turns
    /// everything down by 11 dB and more to rule out clipping.
    fn weights(&self) -> Vec<[f32; 2]> {
        if self.channels == 1 {
            return vec![[1.0, 1.0]];
        }
        let mut speakers = (0..32)
            .map(|bit| 1u32 << bit)
            .filter(|s| self.mask & s != 0);
        (0..self.channels)
            .map(|channel| match speakers.next() {
                Some(FRONT_LEFT) => [1.0, 0.0],
                Some(FRONT_RIGHT) => [0.0, 1.0],
                Some(BACK_LEFT | SIDE_LEFT) => [FRAC_1_SQRT_2, 0.0],
                Some(BACK_RIGHT | SIDE_RIGHT) => [0.0, FRAC_1_SQRT_2],
                // Left out of stereo by convention: small speakers cannot play it.
                Some(LOW_FREQUENCY) => [0.0, 0.0],
                Some(_) => [FRAC_1_SQRT_2, FRAC_1_SQRT_2],
                None if channel == 0 => [1.0, 0.0],
                None if channel == 1 => [0.0, 1.0],
                None => [0.0, 0.0],
            })
            .collect()
    }

    /// Appends `samples`, interleaved in this layout, to `out` as interleaved stereo.
    pub fn fold(&self, samples: &[f32], out: &mut Vec<f32>) {
        if *self == Self::STEREO {
            out.extend_from_slice(samples);
            return;
        }
        let weights = self.weights();
        for frame in samples.chunks_exact(self.channels as usize) {
            let mut stereo = [0.0; 2];
            for (sample, weight) in frame.iter().zip(&weights) {
                stereo[0] += sample * weight[0];
                stereo[1] += sample * weight[1];
            }
            out.extend_from_slice(&stereo);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(layout: Layout, samples: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        layout.fold(samples, &mut out);
        out
    }

    #[test]
    fn stereo_on_a_surround_device_is_untouched() {
        let frame = [0.5, -0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(fold(Layout::new(8, 0x63F), &frame), [0.5, -0.25]);
    }

    #[test]
    fn surround_channels_go_to_their_side() {
        // FL FR FC LFE BL BR SL SR
        let left = [0.0, 0.0, 0.0, 1.0, 0.5, 0.0, 0.5, 0.0];
        let folded = fold(Layout::new(8, 0), &left);
        assert!((folded[0] - FRAC_1_SQRT_2).abs() < 1e-6);
        assert_eq!(folded[1], 0.0);
        let centre = fold(Layout::new(6, 0x3F), &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
        assert_eq!(centre, [FRAC_1_SQRT_2; 2]);
    }

    #[test]
    fn mono_fills_both_channels() {
        assert_eq!(
            fold(Layout::new(1, 0x4), &[0.5, 0.25]),
            [0.5, 0.5, 0.25, 0.25]
        );
    }
}
