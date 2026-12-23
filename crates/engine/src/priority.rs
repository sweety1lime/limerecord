//! Thread priority through the multimedia scheduler, which keeps a busy game from starving capture.

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AVRT_PRIORITY_HIGH, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    AvSetMmThreadPriority,
};
use windows::core::w;

/// Raises the calling thread until dropped. Everything still works without the raise, as on
/// systems where the scheduler service is turned off, so failing to get it is not an error.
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
