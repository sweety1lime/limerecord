//! The icon, drawn here so that it can show what the program is doing.

use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, GetSystemMetrics, HICON, LR_DEFAULTCOLOR, SM_CXSMICON,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    /// Green while a replay is kept, grey otherwise.
    pub active: bool,
    /// With a red dot.
    pub recording: bool,
}

/// An icon of the size the notification area uses.
pub fn create(look: Look) -> windows::core::Result<HICON> {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as usize;
    let image = image(size, look);
    unsafe { CreateIconFromResourceEx(&image, true, 0x0003_0000, 0, 0, LR_DEFAULTCOLOR) }
}

/// The icon as Windows keeps it in resources: a bitmap header, the picture from the bottom up
/// and a mask, which stays empty because the picture has its own transparency.
fn image(size: usize, look: Look) -> Vec<u8> {
    let mut data = Vec::new();
    for value in [40u32, size as u32, size as u32 * 2, 1 | 32 << 16] {
        data.extend(value.to_le_bytes());
    }
    data.extend([0; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            let [red, green, blue, alpha] = pixel(x, y, size, look);
            data.extend([blue, green, red, alpha]);
        }
    }
    data.resize(data.len() + size.div_ceil(32) * 4 * size, 0);
    data
}

/// Red, green, blue and opacity, smoothed over 64 points.
fn pixel(x: usize, y: usize, size: usize, look: Look) -> [u8; 4] {
    const POINTS: usize = 8;
    let mut sum = [0.0f32; 4];
    for i in 0..POINTS * POINTS {
        let place = |at: usize, step: usize| {
            (at as f32 + (step as f32 + 0.5) / POINTS as f32) / size as f32 * 2.0 - 1.0
        };
        if let Some(colour) = slice(place(x, i % POINTS), place(y, i / POINTS), look) {
            for (sum, part) in sum.iter_mut().zip(colour) {
                *sum += part as f32;
            }
            sum[3] += 1.0;
        }
    }
    let count = sum[3].max(1.0);
    let opacity = sum[3] / (POINTS * POINTS) as f32;
    [
        (sum[0] / count) as u8,
        (sum[1] / count) as u8,
        (sum[2] / count) as u8,
        (opacity * 255.0) as u8,
    ]
}

/// A slice of lime on the square from -1 to 1.
fn slice(x: f32, y: f32, look: Look) -> Option<[u8; 3]> {
    if look.recording {
        let distance = (x - 0.5).hypot(y - 0.5);
        if distance < 0.42 {
            return Some([232, 40, 40]);
        }
        if distance < 0.56 {
            return None;
        }
    }
    let radius = x.hypot(y);
    let (peel, pith, flesh) = if look.active {
        ([70, 150, 10], [240, 250, 215], [165, 220, 40])
    } else {
        ([105, 105, 105], [225, 225, 225], [160, 160, 160])
    };
    // The nearest of three lines through the centre.
    let line = (0..3)
        .map(|i| {
            let (sin, cos) = (i as f32 * std::f32::consts::PI / 3.0).sin_cos();
            (x * cos + y * sin).abs()
        })
        .fold(f32::MAX, f32::min);
    match radius {
        r if r > 0.97 => None,
        r if r > 0.78 => Some(peel),
        r if r > 0.64 || line < 0.06 => Some(pith),
        _ => Some(flesh),
    }
}
