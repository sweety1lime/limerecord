//! The part of the monitor that a video shows: all of it, or what a window has inside its frame.
//!
//! The picture is cut out of the desktop image. Capturing the window itself would show it even
//! behind others, but Windows 10 draws a yellow border around a window that is captured.

use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindowVisible};

/// Windows smaller than this are launchers and questions, and encoders refuse tiny pictures.
const SMALLEST: [i32; 2] = [480, 360];

/// The window to record instead of the monitor. It can change while a session runs. The video
/// keeps its size, so a picture of another size lies between black bars.
#[derive(Debug, Clone, Default)]
pub struct Followed(Arc<AtomicIsize>);

impl Followed {
    pub fn set(&self, window: Option<HWND>) {
        let handle = window.map_or(0, |window| window.0 as isize);
        self.0.store(handle, Ordering::Relaxed);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }

    /// What to show of the monitor that covers `screen` of the desktop. The calling thread has to
    /// be in [`PhysicalPixels`].
    pub(crate) fn area(&self, screen: RECT) -> Area {
        let window = HWND(self.0.load(Ordering::Relaxed) as *mut _);
        let inside = if window.is_invalid() {
            None
        } else {
            client_area(window)
        };
        inside
            .and_then(|inside| cut_out(inside, screen))
            .unwrap_or(Area {
                origin: [0, 0],
                size: [width(screen), height(screen)].map(|side| side as u32),
            })
    }
}

/// A rectangle on the monitor, in pixels from its corner. It may reach beyond the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub origin: [i32; 2],
    pub size: [u32; 2],
}

fn width(area: RECT) -> i32 {
    area.right - area.left
}

fn height(area: RECT) -> i32 {
    area.bottom - area.top
}

/// What a window has inside its frame, on the desktop.
fn client_area(window: HWND) -> Option<RECT> {
    let mut area = RECT::default();
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        GetClientRect(window, &mut area).ok()?;
        let mut corner = [POINT::default()];
        MapWindowPoints(Some(window), None, &mut corner);
        let [POINT { x, y }] = corner;
        Some(RECT {
            left: x,
            top: y,
            right: x + area.right,
            bottom: y + area.bottom,
        })
    }
}

/// `None` when the whole monitor is to be shown: the window fills it, is too small or lies on
/// another one.
fn cut_out(inside: RECT, screen: RECT) -> Option<Area> {
    let fills = inside.left <= screen.left
        && inside.top <= screen.top
        && inside.right >= screen.right
        && inside.bottom >= screen.bottom;
    let (x, y) = (
        inside.left + width(inside) / 2,
        inside.top + height(inside) / 2,
    );
    let here = (screen.left..screen.right).contains(&x) && (screen.top..screen.bottom).contains(&y);
    if fills || !here || width(inside) < SMALLEST[0] || height(inside) < SMALLEST[1] {
        return None;
    }
    Some(Area {
        origin: [inside.left - screen.left, inside.top - screen.top],
        // Windows come in any size, monitors do not. Some encoders are known to skew a picture
        // whose width is not a multiple of four.
        size: [width(inside) as u32 & !3, height(inside) as u32 & !1],
    })
}

/// While this exists, the thread that made it sees the desktop in physical pixels, the ones that
/// are captured. A thread that is not DPI aware sees it scaled down by the display scale:
/// 1280x720 for 1920x1080 at 150%.
pub(crate) struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    pub fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    #[test]
    fn a_window_is_cut_out_and_anything_else_is_the_monitor() {
        // The second monitor, to the left of the main one.
        let screen = rect(-1920, 0, 1920, 1080);
        let area = |origin, size| Some(Area { origin, size });
        assert_eq!(
            cut_out(rect(-1800, 100, 1280, 720), screen),
            area([120, 100], [1280, 720])
        );
        // Beyond the edge it keeps its size.
        assert_eq!(
            cut_out(rect(-2000, 500, 1283, 721), screen),
            area([-80, 500], [1280, 720])
        );
        // Maximised, with the title and the taskbar around it.
        assert_eq!(
            cut_out(rect(-1920, 23, 1920, 1017), screen),
            area([0, 23], [1920, 1016])
        );
        for whole in [
            screen,
            rect(-1928, -8, 1936, 1096),
            rect(100, 100, 1280, 720),
            rect(-1800, 100, 300, 200),
        ] {
            assert_eq!(cut_out(whole, screen), None, "{whole:?}");
        }
    }

    #[test]
    fn without_a_window_the_whole_monitor_is_shown() {
        let screen = rect(1920, 0, 2560, 1440);
        let whole = Area {
            origin: [0, 0],
            size: [2560, 1440],
        };
        let followed = Followed::default();
        assert_eq!(followed.area(screen), whole);
        // One that has been closed.
        followed.set(Some(HWND(0x7FFF_FFF0 as *mut _)));
        assert_eq!(followed.area(screen), whole);
    }
}
