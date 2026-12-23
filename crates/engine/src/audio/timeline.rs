//! Placing captured packets at the time they were captured.

use super::SAMPLE_RATE;

/// How far a packet may stray from the end of what is written before the timeline corrects it.
/// Timestamps jitter slightly, and every correction is an audible click.
const TOLERANCE: i64 = SAMPLE_RATE as i64 / 100;

/// The frames of one track, counted from the moment recording started.
///
/// Packets go where their timestamps say rather than back to back. The first packet arrives some
/// time after the start, a capture thread that falls behind loses audio, and the sound card's clock
/// drifts from the system's; written back to back, the track would slide out of step with the
/// video in each case. Gaps are filled with silence and overlaps dropped.
pub struct Timeline {
    start: i64,
    written: u64,
}

/// What to do with a packet so that it lands at its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Frames of silence to write before the packet.
    pub silence: u64,
    /// Frames to drop from the start of the packet because they overlap what is already written.
    pub skip: u32,
}

impl Timeline {
    /// `start` is in 100 ns units of the performance counter, like packet timestamps.
    pub fn new(start: i64) -> Self {
        Self { start, written: 0 }
    }

    /// Places a packet of `frames` frames whose first frame was captured at `position`. A packet
    /// without a timestamp follows the previous one.
    pub fn place(&mut self, position: Option<i64>, frames: u32) -> Placement {
        let mut placement = Placement {
            silence: 0,
            skip: 0,
        };
        if let Some(position) = position {
            let drift = self.frame_at(position) - self.written as i64;
            if drift > TOLERANCE {
                placement.silence = drift as u64;
            } else if drift < -TOLERANCE {
                placement.skip = (-drift).min(frames as i64) as u32;
            }
        }
        self.written += placement.silence + (frames - placement.skip) as u64;
        placement
    }

    /// Frames of silence that take the track up to `end`.
    pub fn pad_to(&mut self, end: i64) -> u64 {
        let missing = (self.frame_at(end) - self.written as i64).max(0) as u64;
        self.written += missing;
        missing
    }

    /// Frames written so far, silence included.
    pub fn frames(&self) -> u64 {
        self.written
    }

    fn frame_at(&self, time: i64) -> i64 {
        (time - self.start) * SAMPLE_RATE as i64 / 10_000_000
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 100 ns units per frame are not a whole number, so tests use 10 ms packets of 480 frames.
    const PACKET: u32 = 480;
    const PACKET_TIME: i64 = 100_000;
    const START: i64 = 5_000_000_000;

    #[test]
    fn back_to_back_packets_need_no_correction() {
        let mut timeline = Timeline::new(START);
        for i in 0..100 {
            let placement = timeline.place(Some(START + i * PACKET_TIME), PACKET);
            assert_eq!(
                placement,
                Placement {
                    silence: 0,
                    skip: 0
                }
            );
        }
        assert_eq!(timeline.frames(), 100 * PACKET as u64);
    }

    #[test]
    fn a_pause_becomes_silence() {
        let mut timeline = Timeline::new(START);
        timeline.place(Some(START), PACKET);
        // Nothing arrived for a second after the first packet.
        let placement = timeline.place(Some(START + PACKET_TIME + 10_000_000), PACKET);
        assert_eq!(
            placement,
            Placement {
                silence: 48_000,
                skip: 0
            }
        );
        assert_eq!(timeline.frames(), 48_000 + 2 * PACKET as u64);
    }

    #[test]
    fn sound_that_starts_late_starts_late() {
        let mut timeline = Timeline::new(START);
        let placement = timeline.place(Some(START + 5_000_000), PACKET);
        assert_eq!(placement.silence, 24_000);
    }

    #[test]
    fn jitter_is_left_alone() {
        let mut timeline = Timeline::new(START);
        timeline.place(Some(START), PACKET);
        // 2 ms late, then 2 ms early.
        assert_eq!(
            timeline
                .place(Some(START + PACKET_TIME + 20_000), PACKET)
                .silence,
            0
        );
        assert_eq!(
            timeline
                .place(Some(START + 2 * PACKET_TIME - 20_000), PACKET)
                .skip,
            0
        );
    }

    #[test]
    fn overlap_is_dropped() {
        let mut timeline = Timeline::new(START);
        timeline.place(Some(START), 10 * PACKET);
        // Starts 50 ms before the end of what is written.
        let placement = timeline.place(Some(START + 5 * PACKET_TIME), 10 * PACKET);
        assert_eq!(
            placement,
            Placement {
                silence: 0,
                skip: 5 * PACKET
            }
        );
        assert_eq!(timeline.frames(), 15 * PACKET as u64);
    }

    #[test]
    fn a_packet_older_than_the_track_is_dropped_whole() {
        let mut timeline = Timeline::new(START);
        timeline.place(Some(START), 100 * PACKET);
        let placement = timeline.place(Some(START), PACKET);
        assert_eq!(placement.skip, PACKET);
        assert_eq!(timeline.frames(), 100 * PACKET as u64);
    }

    #[test]
    fn untimed_packets_follow_on() {
        let mut timeline = Timeline::new(START);
        timeline.place(Some(START + 10_000_000), PACKET);
        assert_eq!(
            timeline.place(None, PACKET),
            Placement {
                silence: 0,
                skip: 0
            }
        );
        assert_eq!(timeline.frames(), 48_000 + 2 * PACKET as u64);
    }

    #[test]
    fn padding_reaches_the_end_and_never_goes_back() {
        let mut timeline = Timeline::new(START);
        timeline.place(Some(START), PACKET);
        assert_eq!(timeline.pad_to(START + 10_000_000), 48_000 - PACKET as u64);
        assert_eq!(timeline.pad_to(START + 5_000_000), 0);
        assert_eq!(timeline.frames(), 48_000);
    }
}
