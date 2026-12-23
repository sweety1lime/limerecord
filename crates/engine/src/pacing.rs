//! Frame deadlines for a constant frame rate. Editors handle variable frame rate badly, so frames
//! are taken on a fixed grid and the timestamps come from the grid, not from the capture.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::{Owned, PCWSTR};

use crate::Result;

pub struct FrameClock {
    /// Sleep() and plain timers round up to the 15.6 ms system tick, which is a whole frame at
    /// 60 fps; the high-resolution timer wakes within a fraction of a millisecond.
    timer: Owned<HANDLE>,
    start: Instant,
    fps: u32,
}

// SAFETY: a timer handle can be used from any thread of the process.
unsafe impl Send for FrameClock {}

impl FrameClock {
    /// Frame 0 is due at `start`.
    pub fn new(fps: u32, start: Instant) -> Result<Self> {
        let timer = unsafe {
            Owned::new(CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )?)
        };
        Ok(Self { timer, start, fps })
    }

    /// When frame `index` is due.
    pub fn deadline(&self, index: u64) -> Instant {
        self.start + Duration::from_nanos(index * 1_000_000_000 / self.fps as u64)
    }

    /// The frame whose turn it is at `time`: the last one already due.
    pub fn current(&self, time: Instant) -> u64 {
        let elapsed = time.saturating_duration_since(self.start).as_nanos();
        (elapsed * self.fps as u128 / 1_000_000_000) as u64
    }

    /// Sleeps until `deadline`; returns at once if it has passed.
    pub fn wait_until(&self, deadline: Instant) -> Result<()> {
        let now = Instant::now();
        if deadline <= now {
            return Ok(());
        }
        // Negative means relative, in 100 ns units.
        let due = -(((deadline - now).as_nanos() / 100) as i64);
        unsafe {
            SetWaitableTimer(*self.timer, &due, 0, None, None, false)?;
            WaitForSingleObject(*self.timer, INFINITE);
        }
        Ok(())
    }
}
