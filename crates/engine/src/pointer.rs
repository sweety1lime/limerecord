//! The mouse pointer. Windows draws it on top of the desktop image, so Desktop Duplication reports
//! it separately: a position, and a bitmap whenever the shape changes.

use std::sync::Arc;

use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

#[derive(Debug, Clone, Default)]
pub struct Pointer {
    pub visible: bool,
    /// Top left corner of the shape in the desktop image; negative when it hangs over the edge.
    pub position: [i32; 2],
    /// Replaced as a whole on every change, so comparing the `Arc`s tells shapes apart.
    pub shape: Option<Arc<PointerShape>>,
}

/// A pointer bitmap in one form for all the kinds Windows has: every pixel first blends a colour
/// over the desktop, then flips bits of the result (the text cursor inverts what is under it).
#[derive(Debug, PartialEq, Eq)]
pub struct PointerShape {
    pub width: u32,
    pub height: u32,
    /// RGBA with straight alpha.
    pub blend: Vec<[u8; 4]>,
    /// RGB bits to flip; the fourth byte is unused.
    pub invert: Vec<[u8; 4]>,
}

impl PointerShape {
    /// Translates what `GetFramePointerShape` returned; `None` if the data does not add up.
    pub fn decode(info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, data: &[u8]) -> Option<Self> {
        const CLEAR: [u8; 4] = [0; 4];
        let kind = DXGI_OUTDUPL_POINTER_SHAPE_TYPE(info.Type as i32);
        let monochrome = kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME;
        let (width, pitch) = (info.Width as usize, info.Pitch as usize);
        // A monochrome bitmap holds two masks of the pointer's size, one below the other.
        let height = info.Height as usize / if monochrome { 2 } else { 1 };
        let row_bytes = if monochrome {
            width.div_ceil(8)
        } else {
            width * 4
        };
        if width == 0
            || height == 0
            || pitch < row_bytes
            || data.len() < pitch * info.Height as usize
        {
            return None;
        }

        let mut shape = Self {
            width: width as u32,
            height: height as u32,
            blend: Vec::with_capacity(width * height),
            invert: Vec::with_capacity(width * height),
        };
        for y in 0..height {
            for x in 0..width {
                let (blend, invert) = if monochrome {
                    let bit = |row: usize| data[row * pitch + x / 8] >> (7 - x % 8) & 1 == 1;
                    match (bit(y), bit(y + height)) {
                        (false, false) => ([0, 0, 0, 255], CLEAR),
                        (false, true) => ([255; 4], CLEAR),
                        (true, false) => (CLEAR, CLEAR),
                        (true, true) => (CLEAR, [255, 255, 255, 0]),
                    }
                } else {
                    let at = y * pitch + x * 4;
                    let (b, g, r, a) = (data[at], data[at + 1], data[at + 2], data[at + 3]);
                    match kind {
                        DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR => ([r, g, b, a], CLEAR),
                        // Here alpha is a mask: 0 replaces the pixel, 255 flips its bits.
                        DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR if a == 0 => {
                            ([r, g, b, 255], CLEAR)
                        }
                        DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR => (CLEAR, [r, g, b, 0]),
                        _ => return None,
                    }
                };
                shape.blend.push(blend);
                shape.invert.push(invert);
            }
        }
        Some(shape)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(
        kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE,
        width: u32,
        height: u32,
        pitch: u32,
    ) -> DXGI_OUTDUPL_POINTER_SHAPE_INFO {
        DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: kind.0 as u32,
            Width: width,
            Height: height,
            Pitch: pitch,
            ..Default::default()
        }
    }

    #[test]
    fn monochrome_masks_give_black_white_clear_and_inverted() {
        // Four pixels: AND mask 0011, XOR mask 0101; rows are padded to two bytes.
        let shape = PointerShape::decode(
            &info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, 4, 2, 2),
            &[0b0011_0000, 0, 0b0101_0000, 0],
        )
        .unwrap();
        assert_eq!((shape.width, shape.height), (4, 1));
        assert_eq!(shape.blend, [[0, 0, 0, 255], [255; 4], [0; 4], [0; 4]]);
        assert_eq!(shape.invert, [[0; 4], [0; 4], [0; 4], [255, 255, 255, 0]]);
    }

    #[test]
    fn colour_keeps_alpha_and_skips_row_padding() {
        let shape = PointerShape::decode(
            &info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, 1, 2, 8),
            &[1, 2, 3, 128, 9, 9, 9, 9, 4, 5, 6, 255, 9, 9, 9, 9],
        )
        .unwrap();
        assert_eq!(shape.blend, [[3, 2, 1, 128], [6, 5, 4, 255]]);
        assert_eq!(shape.invert, [[0; 4]; 2]);
    }

    #[test]
    fn masked_colour_replaces_or_inverts() {
        let shape = PointerShape::decode(
            &info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, 2, 1, 8),
            &[1, 2, 3, 0, 4, 5, 6, 255],
        )
        .unwrap();
        assert_eq!(shape.blend, [[3, 2, 1, 255], [0; 4]]);
        assert_eq!(shape.invert, [[0; 4], [6, 5, 4, 0]]);
    }

    #[test]
    fn truncated_data_is_refused() {
        let info = info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, 2, 2, 8);
        assert_eq!(PointerShape::decode(&info, &[0; 15]), None);
    }
}
