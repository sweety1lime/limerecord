//! Priorities that keep a busy game from starving the capture.

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AVRT_PRIORITY_HIGH, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    AvSetMmThreadPriority, GetCurrentProcess, GetCurrentThread, GetPriorityClass,
    HIGH_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, SetPriorityClass, SetThreadPriority,
    THREAD_PRIORITY_LOWEST,
};
use windows::core::w;

/// Raises the whole process until dropped. The graphics driver does part of the work in threads of
/// its own, which the multimedia scheduler does not know. When a game leaves them no time they hold
/// up the capture: on a processor that was fully taken every tenth frame came late, and none with
/// this.
pub(crate) struct RaisedProcess(PROCESS_CREATION_FLAGS);

impl RaisedProcess {
    pub(crate) fn enter() -> Self {
        unsafe {
            let process = GetCurrentProcess();
            let before = PROCESS_CREATION_FLAGS(GetPriorityClass(process));
            let _ = SetPriorityClass(process, HIGH_PRIORITY_CLASS);
            Self(before)
        }
    }
}

impl Drop for RaisedProcess {
    fn drop(&mut self) {
        let _ = unsafe { SetPriorityClass(GetCurrentProcess(), self.0) };
    }
}

/// Lets the calling thread give way to the rest of a raised process, for work that takes seconds.
pub(crate) fn step_back() {
    unsafe {
        if GetPriorityClass(GetCurrentProcess()) == HIGH_PRIORITY_CLASS.0 {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
    }
}

/// Raises the calling thread further, through the multimedia scheduler, until dropped. Everything
/// still works without the raise, as on systems where the scheduler service is turned off, so
/// failing to get it is not an error.
pub(crate) struct RealtimeThread(Option<HANDLE>);

impl RealtimeThread {
    pub(crate) fn enter() -> Self {
        let mut task = 0;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Capture"), &mut task) }.ok();
        if let Some(handle) = handle {
            let _ = unsafe { AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH) };
        }
        Self(handle)
    }
}

impl Drop for RealtimeThread {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}
