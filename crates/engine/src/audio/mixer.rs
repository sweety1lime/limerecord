//! Adding sources up into tracks, and keeping the sums within range.

use super::SAMPLE_RATE;

/// How far ahead the limiter looks, in frames: it needs 5 ms to turn down without a click.
pub const LOOKAHEAD: usize = SAMPLE_RATE as usize / 200;
/// Turning back up takes a fifth of a second.
const RELEASE: f32 = 5.0 / SAMPLE_RATE as f32;

/// Tracks of interleaved stereo under construction. Sources add to any place that has not been
/// taken yet; where nobody adds anything there is silence.
pub struct Mixer {
    /// The frame every buffer begins with.
    base: i64,
    tracks: Vec<Vec<f32>>,
    limiters: Vec<Limiter>,
}

impl Mixer {
    pub fn new(tracks: usize) -> Self {
        Self {
            base: 0,
            tracks: vec![Vec::new(); tracks],
            limiters: (0..tracks).map(|_| Limiter { gain: 1.0 }).collect(),
        }
    }

    /// Adds `samples` to a track from frame `at` on. Whatever comes too late is lost.
    pub fn add(&mut self, track: usize, at: i64, samples: &[f32]) {
        let skip = ((self.base - at).max(0) as usize * 2).min(samples.len());
        let samples = &samples[skip..];
        if samples.is_empty() {
            return;
        }
        let from = (at - self.base).max(0) as usize * 2;
        let track = &mut self.tracks[track];
        if track.len() < from + samples.len() {
            track.resize(from + samples.len(), 0.0);
        }
        for (sum, sample) in track[from..].iter_mut().zip(samples) {
            *sum += sample;
        }
    }

    /// Completes all tracks up to frame `end` and hands them to `sink` one by one.
    pub fn take<E>(
        &mut self,
        end: i64,
        mut sink: impl FnMut(usize, &[f32]) -> Result<(), E>,
    ) -> Result<(), E> {
        if end <= self.base {
            return Ok(());
        }
        let ready = (end - self.base) as usize * 2;
        for (index, track) in self.tracks.iter_mut().enumerate() {
            if track.len() < ready {
                track.resize(ready, 0.0);
            }
            let ahead = (ready + LOOKAHEAD * 2).min(track.len());
            self.limiters[index].process(&mut track[..ahead], ready / 2);
            sink(index, &track[..ready])?;
            track.drain(..ready);
        }
        self.base = end;
        Ok(())
    }
}

/// Turns down passages that would exceed full scale and leaves everything else alone. A sum of a
/// game, a voice chat and a microphone goes over easily.
struct Limiter {
    gain: f32,
}

impl Limiter {
    /// Limits the first `frames` frames of `samples`; the rest is only looked at.
    fn process(&mut self, samples: &mut [f32], frames: usize) {
        if self.gain == 1.0 && samples.iter().all(|s| s.abs() <= 1.0) {
            return;
        }
        // Backwards: the gain each frame needs, reached in a straight line before a peak.
        let mut gains = vec![1.0f32; samples.len() / 2];
        let mut after = 1.0f32;
        for (gain, frame) in gains.iter_mut().zip(samples.chunks_exact(2)).rev() {
            let peak = frame[0].abs().max(frame[1].abs());
            *gain = (1.0 / peak.max(1.0)).min(after + 1.0 / LOOKAHEAD as f32);
            after = *gain;
        }
        // Forwards: come back up slowly.
        for (gain, frame) in gains.iter().zip(samples.chunks_exact_mut(2)).take(frames) {
            self.gain = gain.min(self.gain + RELEASE);
            frame[0] *= self.gain;
            frame[1] *= self.gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    fn take(mixer: &mut Mixer, end: i64) -> Vec<Vec<f32>> {
        let mut tracks = Vec::new();
        mixer
            .take(end, |_, samples| -> Result<(), Infallible> {
                tracks.push(samples.to_vec());
                Ok(())
            })
            .unwrap();
        tracks
    }

    #[test]
    fn sources_add_up_where_they_overlap() {
        let mut mixer = Mixer::new(2);
        mixer.add(0, -1, &[9.0, 9.0, 0.25, 0.5]);
        mixer.add(0, 0, &[0.25, 0.25, 0.5, 0.5]);
        mixer.add(1, 2, &[0.1, 0.2]);
        let tracks = take(&mut mixer, 3);
        assert_eq!(tracks[0], [0.5, 0.75, 0.5, 0.5, 0.0, 0.0]);
        assert_eq!(tracks[1], [0.0, 0.0, 0.0, 0.0, 0.1, 0.2]);
        // Frame 2 is gone, frame 3 is still open.
        mixer.add(0, 2, &[0.5, 0.5, 0.75, 0.75]);
        assert_eq!(take(&mut mixer, 4)[0], [0.75, 0.75]);
    }

    #[test]
    fn peaks_are_limited_without_jumps_across_blocks() {
        const BLOCK: usize = 480;
        let mut mixer = Mixer::new(1);
        // Steady 0.9 with a burst of 1.8 in the middle.
        let level = |i: usize| if (5000..5400).contains(&i) { 1.8 } else { 0.9 };
        let input: Vec<f32> = (0..48_000).flat_map(|i| [level(i); 2]).collect();
        mixer.add(0, 0, &input);
        let mut out = Vec::new();
        for end in (BLOCK..=47_520).step_by(BLOCK) {
            out.extend(take(&mut mixer, end as i64).remove(0));
        }
        let gains: Vec<f32> = out
            .chunks_exact(2)
            .enumerate()
            .map(|(i, frame)| frame[0] / level(i))
            .collect();
        assert!(out.iter().all(|s| s.abs() <= 1.0 + 1e-6));
        assert!(gains[..4700].iter().all(|&g| g == 1.0));
        assert!(gains[40_000..].iter().all(|&g| g > 0.999));
        assert!(gains.windows(2).all(|g| (g[1] - g[0]).abs() < 0.005));
    }
}
