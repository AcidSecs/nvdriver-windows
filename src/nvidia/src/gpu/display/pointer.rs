//! The pictures of the pointer: what Windows gives, as the A8R8G8B8 that a head of NVDisplay lays over its own picture.

/// The sides that a head can show, from number 1 on. The pictures are squares. Number 0 has 32 lines, but as far apart as
/// those of number 1.
const SIDES: [u32; 3] = [64, 128, 256];
/// The longest side.
pub const MOST: u32 = SIDES[2];

/// `DXGK_POINTERFLAGS`
pub const MONOCHROME: u32 = 1;
pub const COLOUR: u32 = 2;
pub const MASKED: u32 = 4;

/// The number of the smallest square of the head with room for the picture, and its side.
pub fn square(width: u32, height: u32) -> Option<(u32, u32)> {
    let longest = width.max(height);
    let number = SIDES
        .iter()
        .position(|&side| longest != 0 && longest <= side)?;
    Some((number as u32 + 1, SIDES[number]))
}

/// A picture as `DxgkDdiSetPointerShape` gets it.
pub struct Picture<'a> {
    pub kind: u32,
    pub width: u32,
    pub height: u32,
    /// Bytes from one line to the next.
    pub pitch: u32,
    /// For one bit per pixel: the AND mask, then the XOR mask.
    pub bytes: &'a [u8],
}

impl Picture<'_> {
    /// How many bytes belong to a picture.
    pub fn size(kind: u32, height: u32, pitch: u32) -> usize {
        let masks = if kind & MONOCHROME != 0 { 2 } else { 1 };
        height as usize * pitch as usize * masks
    }

    /// Whether the lines have room for their pixels.
    pub fn is_whole(&self) -> bool {
        let line = if self.kind & MONOCHROME != 0 {
            self.width.div_ceil(8)
        } else {
            self.width * 4
        };
        self.pitch >= line && self.bytes.len() >= Self::size(self.kind, self.height, self.pitch)
    }

    /// The pixel for the head. `None`: it inverts what is below it, which the head cannot do for single pixels.
    pub fn pixel(&self, x: u32, y: u32) -> Option<u32> {
        const OPAQUE: u32 = 0xff00_0000;
        const WHITE: u32 = 0x00ff_ffff;
        let line = y as usize * self.pitch as usize;
        if self.kind & MONOCHROME != 0 {
            let bit = |mask: usize| {
                let at = mask * self.height as usize * self.pitch as usize + line + x as usize / 8;
                self.bytes[at] >> (7 - x % 8) & 1 != 0
            };
            return match (bit(0), bit(1)) {
                (false, false) => Some(OPAQUE),
                (false, true) => Some(OPAQUE | WHITE),
                (true, false) => Some(0),
                (true, true) => None,
            };
        }
        let at = line + x as usize * 4;
        let b = &self.bytes[at..at + 4];
        let pixel = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if self.kind & MASKED == 0 {
            return Some(pixel);
        }
        // Without the highest byte the colour replaces what is below, with it both are combined with XOR.
        match (pixel >> 24, pixel & WHITE) {
            (0, colour) => Some(OPAQUE | colour),
            (_, 0) => Some(0),
            _ => None,
        }
    }

    /// Fills the square of the head, a word for each pixel. False when it cannot show the picture.
    pub fn draw(&self, side: u32, out: &mut [u32]) -> bool {
        if !self.is_whole() || self.width.max(self.height) > side {
            return false;
        }
        let lines = out.chunks_mut(side as usize).zip(0..side);
        for (line, y) in lines {
            for (to, x) in line.iter_mut().zip(0..) {
                *to = 0;
                if x < self.width && y < self.height {
                    let Some(pixel) = self.pixel(x, y) else {
                        return false;
                    };
                    *to = pixel;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_square_is_taken() {
        assert_eq!(square(32, 32), Some((1, 64)));
        assert_eq!(square(65, 8), Some((2, 128)));
        assert_eq!(square(1, 256), Some((3, 256)));
        assert_eq!(square(257, 1), None);
        assert_eq!(square(0, 0), None);
    }

    #[test]
    fn colours_stay_and_the_rest_is_clear() {
        let bytes = [1, 2, 3, 0x80, 4, 5, 6, 0xff, 9, 9, 9, 9];
        let p = Picture {
            kind: COLOUR,
            width: 2,
            height: 1,
            pitch: 12,
            bytes: &bytes,
        };
        let mut out = [7; 32 * 32];
        assert!(p.draw(32, &mut out));
        assert_eq!(out[..3], [0x8003_0201, 0xff06_0504, 0]);
        assert!(out[2..].iter().all(|&word| word == 0));
    }

    #[test]
    fn masks_become_colours_but_do_not_invert() {
        // AND 0011, XOR 0100: black, white, clear, clear.
        let bytes = [0b0011_0000, 0, 0b0100_0000, 0];
        let inverts = [0b0011_0000, 0, 0b0001_0000, 0];
        let p = |bytes| Picture {
            kind: MONOCHROME,
            width: 4,
            height: 1,
            pitch: 2,
            bytes,
        };
        let mut out = [7; 32 * 32];
        assert!(p(&bytes).draw(32, &mut out));
        assert_eq!(out[..4], [0xff00_0000, 0xffff_ffff, 0, 0]);
        assert!(!p(&inverts).draw(32, &mut out));
    }

    #[test]
    fn a_masked_colour_replaces_or_is_refused() {
        let p = |bytes| Picture {
            kind: MASKED,
            width: 2,
            height: 1,
            pitch: 8,
            bytes,
        };
        let mut out = [7; 32 * 32];
        assert!(p(&[1, 2, 3, 0, 0, 0, 0, 0xff]).draw(32, &mut out));
        assert_eq!(out[..2], [0xff03_0201, 0]);
        assert!(!p(&[1, 2, 3, 0xff, 0, 0, 0, 0]).draw(32, &mut out));
    }

    #[test]
    fn a_picture_with_missing_bytes_is_refused() {
        let p = Picture {
            kind: COLOUR,
            width: 2,
            height: 2,
            pitch: 8,
            bytes: &[0; 15],
        };
        assert!(!p.draw(32, &mut [0; 32 * 32]));
    }
}
