//! Placing captured sound at the time it was captured.

use super::resample::Resampler;
use super::{CHANNELS, SAMPLE_RATE};

/// How far a packet may stray from its place before it is moved there at once, in frames: 30 ms.
/// Moving is an audible click, so it is kept for real gaps; less than that is caught up smoothly.
const JUMP: i64 = SAMPLE_RATE as i64 * 30 / 1000;
/// The smooth correction starts at a drift of 2 ms and ends below 0.2 ms.
const START_CORRECTING: f64 = SAMPLE_RATE as f64 * 0.002;
const STOP_CORRECTING: f64 = SAMPLE_RATE as f64 * 0.0002;
/// The strongest correction, 0.2%: three hundredths of a semitone, which nobody hears.
const MAX_CORRECTION: f64 = 0.002;

/// One source of sound on the time axis of the recording, which counts frames from its start.
///
/// Packets go where their timestamps say rather than back to back. The first packet arrives some
/// time after the start, a capture thread that falls behind loses audio, and the sound card's clock
/// drifts from the system's; written back to back, the track would slide out of step with the
/// video in each case.
pub struct Timeline {
    origin: i64,
    /// Where the next output frame goes; `None` before the first packet.
    next: Option<i64>,
    resampler: Resampler,
    /// How far packets have lately been ahead of their place, in frames. Timestamps jitter, so
    /// this is an average over about a second.
    drift: f64,
    correcting: bool,
    /// Whether the latest packet was digital silence, where a jump cannot be heard.
    quiet: bool,
    /// Times a gap or an overlap in the middle of sound was corrected with a jump.
    pub jumps: u64,
}

impl Timeline {
    /// `origin` is in 100 ns units of the performance counter, like packet timestamps.
    pub fn new(origin: i64) -> Self {
        Self {
            origin,
            next: None,
            resampler: Resampler::default(),
            drift: 0.0,
            correcting: false,
            quiet: false,
            jumps: 0,
        }
    }

    /// Takes a packet of interleaved stereo whose first frame was captured at `time`, puts what
    /// is ready to be written into `out` and returns where it goes. That is negative for sound
    /// from before the recording. Consecutive calls never overlap. A packet without a timestamp
    /// follows the previous one.
    pub fn place(&mut self, time: Option<i64>, mut samples: &[f32], out: &mut Vec<f32>) -> i64 {
        out.clear();
        if let Some(time) = time {
            let target = self.frame_at(time);
            match self.next {
                None => self.next = Some(target),
                Some(next) => {
                    let error = target as f64 - (next as f64 + self.resampler.pending());
                    // Windows interrupts the capture of a program with 30 ms of silence whenever
                    // the program opens or closes a stream, and timestamps move on at the end.
                    let limit = if self.quiet {
                        START_CORRECTING
                    } else {
                        JUMP as f64
                    };
                    if error.abs() > limit {
                        self.jumps += !self.quiet as u64;
                        self.resampler = Resampler::default();
                        (self.drift, self.correcting) = (0.0, false);
                        // Sound that belongs before the end of what is written is dropped.
                        let overlap = (next - target).max(0) as usize;
                        samples = &samples[(overlap * CHANNELS as usize).min(samples.len())..];
                        self.next = Some(target.max(next));
                    } else {
                        let weight =
                            (samples.len() / CHANNELS as usize) as f64 / SAMPLE_RATE as f64;
                        self.drift += (error - self.drift) * weight.min(1.0);
                    }
                }
            }
        }
        self.quiet = samples.iter().all(|&sample| sample == 0.0);
        let next = self.next.unwrap_or(0);

        self.correcting = self.drift.abs()
            > if self.correcting {
                STOP_CORRECTING
            } else {
                START_CORRECTING
            };
        // Close the distance within some five seconds.
        let correction = if self.correcting {
            (self.drift / (5.0 * SAMPLE_RATE as f64)).clamp(-MAX_CORRECTION, MAX_CORRECTION)
        } else {
            0.0
        };
        self.resampler.process(samples, 1.0 - correction, out);
        self.next = Some(next + (out.len() / CHANNELS as usize) as i64);
        next
    }

    /// The frame of the recording that belongs to `time`.
    pub fn frame_at(&self, time: i64) -> i64 {
        frames_between(self.origin, time)
    }
}

/// Frames from `origin` to `time`, both in 100 ns units.
pub fn frames_between(origin: i64, time: i64) -> i64 {
    (time - origin) * SAMPLE_RATE as i64 / 10_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 100 ns units per frame are not a whole number, so tests use 10 ms packets of 480 frames.
    const PACKET: usize = 480;
    const PACKET_TIME: i64 = 100_000;
    const ORIGIN: i64 = 5_000_000_000;

    /// Feeds packets of a rising ramp (frame `n` has the value `n`) at the given times and
    /// returns the pieces that come out.
    fn feed(timeline: &mut Timeline, times: &[Option<i64>]) -> Vec<(i64, Vec<f32>)> {
        let mut value = 0.0;
        times
            .iter()
            .map(|&time| {
                let samples: Vec<f32> = (0..PACKET)
                    .flat_map(|_| {
                        value += 1.0;
                        [value - 1.0; 2]
                    })
                    .collect();
                let mut out = Vec::new();
                let at = timeline.place(time, &samples, &mut out);
                (at, out)
            })
            .collect()
    }

    fn assert_no_overlap(pieces: &[(i64, Vec<f32>)]) {
        for pair in pieces.windows(2) {
            assert!(pair[1].0 >= pair[0].0 + pair[0].1.len() as i64 / 2);
        }
    }

    #[test]
    fn steady_packets_pass_unchanged() {
        let mut timeline = Timeline::new(ORIGIN);
        let times: Vec<_> = (0..100).map(|i| Some(ORIGIN + i * PACKET_TIME)).collect();
        for (at, out) in feed(&mut timeline, &times) {
            for (i, frame) in out.chunks_exact(2).enumerate() {
                assert_eq!(frame[0], (at + i as i64) as f32);
            }
        }
        assert_eq!(timeline.jumps, 0);
    }

    #[test]
    fn sound_starts_when_it_was_captured() {
        let late = feed(&mut Timeline::new(ORIGIN), &[Some(ORIGIN + 5_000_000)]);
        assert_eq!(late[0].0, 24_000);
        let early = feed(&mut Timeline::new(ORIGIN), &[Some(ORIGIN - PACKET_TIME)]);
        assert_eq!(early[0].0, -(PACKET as i64));
    }

    #[test]
    fn a_pause_stays_a_pause() {
        let mut timeline = Timeline::new(ORIGIN);
        let resumed = ORIGIN + PACKET_TIME + 10_000_000;
        let pieces = feed(&mut timeline, &[Some(ORIGIN), Some(resumed)]);
        assert_eq!(pieces[1].0, 48_000 + PACKET as i64);
        assert_eq!(pieces[1].1[0], PACKET as f32);
        assert_eq!(timeline.jumps, 1);
    }

    #[test]
    fn gaps_after_silence_are_closed_at_once() {
        let mut timeline = Timeline::new(ORIGIN);
        let mut out = Vec::new();
        let sound = [0.5; PACKET * 2];
        timeline.place(Some(ORIGIN), &sound, &mut out);
        timeline.place(Some(ORIGIN + PACKET_TIME), &[0.0; PACKET * 2], &mut out);
        let resumed = ORIGIN + 2 * PACKET_TIME + 150_000;
        let at = timeline.place(Some(resumed), &sound, &mut out);
        assert_eq!(at, timeline.frame_at(resumed));
        assert_eq!(out[0], 0.5);
        assert_eq!(timeline.jumps, 0);
    }

    #[test]
    fn overlap_is_dropped() {
        let mut timeline = Timeline::new(ORIGIN);
        let mut times: Vec<_> = (0..10).map(|i| Some(ORIGIN + i * PACKET_TIME)).collect();
        // The sixth packet's time again: far behind what is already written.
        times.push(Some(ORIGIN + 5 * PACKET_TIME));
        let pieces = feed(&mut timeline, &times);
        assert_no_overlap(&pieces);
        assert!(pieces[10].1.is_empty());
    }

    #[test]
    fn untimed_packets_follow_on() {
        let mut timeline = Timeline::new(ORIGIN);
        let pieces = feed(&mut timeline, &[Some(ORIGIN + 10_000_000), None]);
        assert_eq!(pieces[1].0, pieces[0].0 + pieces[0].1.len() as i64 / 2);
    }

    #[test]
    fn jitter_is_left_alone() {
        let mut timeline = Timeline::new(ORIGIN);
        let times: Vec<_> = (0..400)
            .map(|i| Some(ORIGIN + i * PACKET_TIME + [20_000, -20_000][i as usize % 2]))
            .collect();
        feed(&mut timeline, &times);
        assert_eq!(timeline.jumps, 0);
        assert!(!timeline.correcting);
    }

    #[test]
    fn a_drifting_clock_is_followed_without_jumps() {
        // A sound card that runs 0.05% off: 1.8 s after an hour, 30 ms after a minute.
        for speed in [1.0005, 0.9995] {
            let mut timeline = Timeline::new(ORIGIN);
            let packets = 6_000;
            let times: Vec<_> = (0..packets)
                .map(|i| Some(ORIGIN + (i as f64 * PACKET_TIME as f64 * speed) as i64))
                .collect();
            let pieces = feed(&mut timeline, &times);
            assert_no_overlap(&pieces);
            assert_eq!(timeline.jumps, 0);
            let (at, _) = pieces.last().unwrap();
            let want = timeline.frame_at(times[packets - 1].unwrap());
            let off = (at - want).abs() as f64 / 48.0;
            assert!(off < 5.0, "{off:.1} ms off after a minute");
        }
    }
}
