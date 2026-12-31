//! The icon, drawn here so that it can show what the program is doing.

use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, GetSystemMetrics, HICON, LR_DEFAULTCOLOR, SM_CXSMICON,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    /// The stripes are lime while a replay is kept, grey otherwise.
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
/// and a mask, which stays empty because the whole square is filled.
fn image(size: usize, look: Look) -> Vec<u8> {
    let mut data = Vec::new();
    for value in [40u32, size as u32, size as u32 * 2, 1 | 32 << 16] {
        data.extend(value.to_le_bytes());
    }
    data.extend([0; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            let [red, green, blue] = pixel(x, y, size, look);
            data.extend([blue, green, red, 255]);
        }
    }
    data.resize(data.len() + size.div_ceil(32) * 4 * size, 0);
    data
}

/// Red, green and blue, smoothed over 64 points.
fn pixel(x: usize, y: usize, size: usize, look: Look) -> [u8; 3] {
    const POINTS: usize = 8;
    let mut sum = [0; 3];
    for i in 0..POINTS * POINTS {
        let place = |at: usize, step: usize| {
            (at as f32 + (step as f32 + 0.5) / POINTS as f32) / size as f32 * 64.0
        };
        let colour = tape(place(x, i % POINTS), place(y, i / POINTS), size, look);
        for (sum, part) in sum.iter_mut().zip(colour) {
            *sum += usize::from(part);
        }
    }
    sum.map(|sum| (sum / (POINTS * POINTS)) as u8)
}

const BLACK: [u8; 3] = [0; 3];
const WHITE: [u8; 3] = [255; 3];
/// Stripes with a replay and without one, from dark to light.
const SHADES: [([u8; 3], [u8; 3]); 7] = [
    ([47, 107, 18], [86, 86, 86]),
    ([62, 138, 12], [107, 107, 107]),
    ([70, 150, 10], [116, 116, 116]),
    ([125, 187, 30], [154, 154, 154]),
    ([165, 220, 40], [196, 196, 196]),
    ([199, 230, 74], [214, 214, 214]),
    ([240, 250, 215], [242, 242, 242]),
];

/// Rows of stripes: from where to where they go down, and for each where it begins, where it ends
/// and its shade.
type Row = ((u8, u8), &'static [(u8, u8, usize)]);

/// A piece of the tape in its white frame, on a black square of 64 by 64 that is seen on a light
/// taskbar and on a dark one. From design/icon: icon.svg, and tray-*.svg where there is less room.
fn tape(x: f32, y: f32, size: usize, look: Look) -> [u8; 3] {
    /// The stripes in the frame and those beside it.
    const LARGE: [Row; 2] = [
        (
            (14, 50),
            &[
                (24, 29, 3),
                (29, 33, 4),
                (33, 35, 6),
                (35, 41, 5),
                (41, 44, 4),
                (44, 47, 2),
            ],
        ),
        (
            (20, 46),
            &[
                (4, 9, 2),
                (9, 12, 0),
                (12, 18, 1),
                (18, 20, 3),
                (51, 54, 0),
                (54, 57, 3),
                (57, 60, 1),
            ],
        ),
    ];
    const SMALL: [Row; 2] = [
        (
            (16, 52),
            &[(24, 32, 4), (32, 36, 6), (36, 44, 5), (44, 48, 3)],
        ),
        ((20, 48), &[(4, 12, 1), (12, 20, 0), (52, 60, 2)]),
    ];
    if look.recording {
        let distance = (x - 48.0).hypot(y - 48.0);
        if distance < 12.0 {
            return [229, 72, 59];
        }
        if distance < 16.2 {
            return BLACK;
        }
    }
    let is_large = size >= 30;
    let is_in = |at: f32, from: u8, to: u8| (f32::from(from)..f32::from(to)).contains(&at);
    for ((top, bottom), stripes) in if is_large { LARGE } else { SMALL } {
        let stripe = stripes.iter().find(|(from, to, _)| is_in(x, *from, *to));
        if let Some(&(_, _, shade)) = stripe
            && is_in(y, top, bottom)
        {
            let (lime, grey) = SHADES[shade];
            return if look.active { lime } else { grey };
        }
    }
    let is_frame = if is_large {
        is_in(x, 20, 51) && is_in(y, 10, 54)
    } else {
        is_in(x, 20, 52) && is_in(y, 8, 56)
    };
    if is_frame { WHITE } else { BLACK }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_icon_tells_the_states_apart() {
        let at = |x, y, active, recording| pixel(x, y, 16, Look { active, recording });
        // The corner, the frame, a stripe in it and one beside it.
        assert_eq!(at(0, 0, true, false), [0, 0, 0]);
        assert_eq!(at(5, 2, true, false), [255, 255, 255]);
        assert_eq!(at(6, 8, true, false), [165, 220, 40]);
        assert_eq!(at(6, 8, false, false), [196, 196, 196]);
        assert_eq!(at(1, 8, true, false), [62, 138, 12]);
        // The dot, and without it the frame.
        assert_eq!(at(12, 12, true, true), [229, 72, 59]);
        assert_eq!(at(12, 12, true, false), [255, 255, 255]);
    }
}
