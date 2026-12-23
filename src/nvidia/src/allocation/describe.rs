//! What Windows hears about a surface that a library has made (`DxgkDdiDescribeAllocation`). It needs that for a surface that
//! goes to another card or into a window. From the GB202 code line (`wddm_state/allocation.rs`).

use super::{Input, Surface};

/// 621.01 140dfbd10. This conversion is not the inverse of
/// standard_format. Several private selectors share one D3D format.
pub fn legacy_format(selector: u32, alternate: u32) -> u32 {
    match selector {
        0 if alternate != 0 => alternate,
        0 | 0x24 => 28,
        1 => 81,
        3 => 25,
        4 => 24,
        5 => 26,
        6 => 23,
        7 | 0x87 | 0x88 => 21,
        9 | 0xa | 0x89 | 0x8a => 22,
        0xb => 34,
        0xf => 41,
        0x10 => u32::from_le_bytes(*b"DXT1"),
        0x11 => u32::from_le_bytes(*b"DXT2"),
        0x12 => u32::from_le_bytes(*b"DXT4"),
        0x16 => 80,
        0x17 | 0x18 | 0x3b => 75,
        0x19 => 77,
        0x20 | 0x58 | 0x59 => 32,
        0x21 => u32::from_le_bytes(*b"YUY2"),
        0x22 => u32::from_le_bytes(*b"UYVY"),
        0x23 => u32::from_le_bytes(*b"AYUV"),
        0x25 if alternate == 0x28 => 0x28,
        0x25 => 51,
        0x27 => 64,
        0x28 => u32::from_le_bytes(*b"3x16"),
        0x29 => 113,
        0x2a => 36,
        0x2b => 114,
        0x2c => 112,
        0x2d => 116,
        0x2f => u32::from_le_bytes(*b"RGBG"),
        0x32 => 115,
        0x35 => 35,
        0x36 | 0x56 => 31,
        0x37 => 111,
        0x38 => 82,
        0x3f => u32::from_le_bytes(*b"ATI2"),
        0x40 => u32::from_le_bytes(*b"ATI1"),
        0x41 => 100,
        0x43 => u32::from_le_bytes(*b"3x11"),
        0x8b => 119,
        _ => 0,
    }
}

/// The seven dwords published at +08..23 by 1418cd590.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Description {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub multisample: [u32; 2],
    pub refresh: [u32; 2],
}

impl Description {
    pub(super) fn new(surface: &Surface, input: &Input) -> Self {
        let w = &surface.words;
        // 1418cd590 reports the rows instead of the height for these two flags.
        let by_rows = input.flags & (1 << 26 | 1 << 52) != 0;
        let refresh_fix = w[0] == 5 && w[2] == 0x2a;
        let convert = refresh_fix
            || (w[0] == 0x804 && matches!(w[2], 0x2a | 0x36))
            || (w[0] == 0x8015 && w[2] == 0x36);
        Self {
            width: w[4],
            height: if by_rows { input.rows } else { w[5] },
            format: legacy_format(if convert { 7 } else { w[2] }, w[3]),
            multisample: [w[14], w[15]],
            refresh: [w[12], w[13].wrapping_sub(u32::from(refresh_fix))],
        }
    }
}
