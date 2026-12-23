//! Stretching or squeezing sound by a fraction of a percent, to follow a drifting clock.

use std::f64::consts::PI;
use std::sync::OnceLock;

/// Input frames that take part in one output frame. Half of them lie ahead of it, so this many
/// halves stay inside until more input arrives.
const TAPS: usize = 32;
const HALF: usize = TAPS / 2;
/// Filter positions between two input frames; in between, coefficients are interpolated.
const PHASES: usize = 512;

/// A windowed-sinc interpolator for interleaved stereo. At a step of exactly one it returns its
/// input bit for bit.
pub struct Resampler {
    /// Input frames still needed, interleaved.
    input: Vec<f32>,
    /// Where in `input` the next output frame lies, in frames.
    at: f64,
}

impl Default for Resampler {
    fn default() -> Self {
        Self {
            input: vec![0.0; (HALF - 1) * 2],
            at: (HALF - 1) as f64,
        }
    }
}

impl Resampler {
    /// Appends to `out` what `samples` allow, moving `step` input frames per output frame.
    pub fn process(&mut self, samples: &[f32], step: f64, out: &mut Vec<f32>) {
        self.input.extend_from_slice(samples);
        let frames = self.input.len() / 2;
        let table = filter();
        loop {
            let centre = self.at as usize;
            if centre + HALF >= frames {
                break;
            }
            let part = self.at - centre as f64;
            if part == 0.0 {
                out.extend_from_slice(&self.input[centre * 2..centre * 2 + 2]);
            } else {
                let phase = part * PHASES as f64;
                let index = phase as usize;
                let between = (phase - index as f64) as f32;
                let (low, high) = (&table[index], &table[index + 1]);
                let first = (centre + 1 - HALF) * 2;
                let (mut left, mut right) = (0.0, 0.0);
                for (i, frame) in self.input[first..first + TAPS * 2]
                    .chunks_exact(2)
                    .enumerate()
                {
                    let weight = low[i] + (high[i] - low[i]) * between;
                    left += frame[0] * weight;
                    right += frame[1] * weight;
                }
                out.extend_from_slice(&[left, right]);
            }
            self.at += step;
        }
        let done = self.at as usize + 1 - HALF;
        self.input.drain(..done * 2);
        self.at -= done as f64;
    }

    /// Input frames taken in but not played yet.
    pub fn pending(&self) -> f64 {
        (self.input.len() / 2) as f64 - self.at
    }
}

/// Kaiser-windowed sinc coefficients for each phase, with one phase more for interpolation.
fn filter() -> &'static [[f32; TAPS]] {
    static TABLE: OnceLock<Vec<[f32; TAPS]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        const BETA: f64 = 9.0;
        (0..=PHASES)
            .map(|phase| {
                let part = phase as f64 / PHASES as f64;
                let weights: [f64; TAPS] = std::array::from_fn(|i| {
                    let x = i as f64 - (HALF - 1) as f64 - part;
                    let sinc = if x == 0.0 {
                        1.0
                    } else {
                        (PI * x).sin() / (PI * x)
                    };
                    let edge = (1.0 - (x / HALF as f64).powi(2)).max(0.0);
                    sinc * bessel_i0(BETA * edge.sqrt()) / bessel_i0(BETA)
                });
                let sum: f64 = weights.iter().sum();
                weights.map(|weight| (weight / sum) as f32)
            })
            .collect()
    })
}

/// The modified Bessel function of the first kind, order zero, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, hz: f64) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| [(2.0 * PI * hz * i as f64 / 48_000.0).sin() as f32; 2])
            .collect()
    }

    #[test]
    fn a_step_of_one_changes_nothing() {
        let input = sine(4800, 997.0);
        let (mut resampler, mut out) = (Resampler::default(), Vec::new());
        for packet in input.chunks(962) {
            resampler.process(packet, 1.0, &mut out);
        }
        assert_eq!(out[..], input[..out.len()]);
        assert_eq!(resampler.pending(), HALF as f64);
        assert_eq!(out.len() / 2 + HALF, 4800);
    }

    #[test]
    fn stretching_keeps_the_sine_clean() {
        for hz in [997.0, 10_000.0] {
            let step = 0.9985;
            let (mut resampler, mut out) = (Resampler::default(), Vec::new());
            for packet in sine(9600, hz).chunks(960) {
                resampler.process(packet, step, &mut out);
            }
            let worst = out
                .chunks_exact(2)
                .enumerate()
                .skip(100)
                .map(|(i, frame)| {
                    let want = (2.0 * PI * hz * step * i as f64 / 48_000.0).sin();
                    (frame[0] as f64 - want).abs()
                })
                .fold(0.0, f64::max);
            assert!(worst < 3e-4, "{hz} Hz: off by {worst}");
        }
    }
}
