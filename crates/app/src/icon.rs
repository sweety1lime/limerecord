//! The icon, drawn here so that it can show what the program is doing.

use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, GetSystemMetrics, HICON, LR_DEFAULTCOLOR, SM_CXSMICON,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    /// Its reels are green while a replay is kept, grey otherwise.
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
            (at as f32 + (step as f32 + 0.5) / POINTS as f32) / size as f32 * 64.0
        };
        if let Some(colour) = cassette(place(x, i % POINTS), place(y, i / POINTS), size, look) {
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

/// The cassette from design/icon on a square of 64 by 64: small as in tray-*.svg, and with room
/// for the stripes and the slices of lime as in icon.svg. Its grey is seen on a light taskbar and
/// on a dark one.
fn cassette(x: f32, y: f32, size: usize, look: Look) -> Option<[u8; 3]> {
    const BODY: [u8; 3] = [115, 120, 131];
    const CORNER: f32 = 4.0;
    const LABEL: [u8; 3] = [251, 252, 252];
    /// The label and the tracks of a recording: game, voice chat, microphone, the rest.
    const STRIPES: [[u8; 3]; 5] = [
        LABEL,
        [111, 163, 238],
        [246, 201, 47],
        [242, 143, 43],
        [77, 179, 145],
    ];
    if look.recording {
        let distance = (x - 51.0).hypot(y - 50.0);
        if distance < 11.0 {
            return Some([229, 72, 59]);
        }
        if distance < 14.0 {
            return None;
        }
    }
    let is_large = size >= 30;
    // Left and right, top and bottom.
    let body = if is_large {
        [(1.0, 63.0), (9.0, 55.0)]
    } else {
        [(0.0, 64.0), (8.0, 56.0)]
    };
    let beyond =
        |at: f32, (low, high): (f32, f32)| (low + CORNER - at).max(at - high + CORNER).max(0.0);
    if beyond(x, body[0]).hypot(beyond(y, body[1])) > CORNER {
        return None;
    }
    if is_large && (6.0..58.0).contains(&x) && (13.0..25.0).contains(&y) {
        return Some(STRIPES[((y - 13.0) / 2.4) as usize % STRIPES.len()]);
    }
    if !is_large && (8.0..56.0).contains(&x) && (16.0..24.0).contains(&y) {
        return Some(LABEL);
    }

    let (reels, radius) = if is_large {
        ([19.0, 45.0], 11.0)
    } else {
        ([20.0, 44.0], 12.0)
    };
    let (peel, pith, flesh) = if look.active {
        ([70, 150, 10], [240, 250, 215], [165, 220, 40])
    } else {
        ([122, 127, 136], [236, 238, 240], [180, 186, 194])
    };
    let x = (x - reels[(x > 32.0) as usize]) / radius;
    let y = (y - 40.0) / radius;
    // The nearest of three lines through the centre.
    let line = (0..3)
        .map(|i| {
            let (sin, cos) = (i as f32 * std::f32::consts::PI / 3.0).sin_cos();
            (x * cos + y * sin).abs()
        })
        .fold(f32::MAX, f32::min);
    Some(match x.hypot(y) {
        r if r > 1.0 => BODY,
        r if !is_large && r > 0.62 => peel,
        _ if !is_large => flesh,
        r if r > 0.82 => peel,
        r if r > 0.68 || line < 0.065 => pith,
        _ => flesh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_icon_tells_the_states_apart() {
        let at = |x, y, active, recording| pixel(x, y, 16, Look { active, recording });
        // The corner beside the cassette, its label and the middle of a reel.
        assert_eq!(at(0, 0, true, false)[3], 0);
        assert_eq!(at(8, 4, true, false), [251, 252, 252, 255]);
        assert_eq!(at(5, 10, true, false), [165, 220, 40, 255]);
        assert_eq!(at(5, 10, false, false), [180, 186, 194, 255]);
        assert_eq!(at(12, 12, true, true), [229, 72, 59, 255]);
        assert_eq!(at(12, 12, true, false)[3], 255);
    }
}
