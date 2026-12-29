//! What the card does for one pixel of a GDI command. The compute shader (`tools/gdi_shader`) is made from this file, and the
//! tests of the module run it on the processor. So it uses nothing but `core`.
//!
//! The formulas are those that Microsoft documents for `DXGK_GDIARG_BITBLT` and the structures next to it.

/// A surface as the shader sees it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Surface {
    pub address: u64,
    /// Bytes of a row; of the blocks next to each other if the surface is in blocks.
    pub pitch: u32,
    /// Exponent of the height of a block in GOBs, [`LINEAR`], and the exponent of the bytes of a pixel from bit 16 on.
    pub layout: u32,
}

pub const LINEAR: u32 = 1 << 8;

/// The arguments of the shader: a rectangle of the target.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Job {
    pub to: Surface,
    /// The source, or the alpha values of a text.
    pub from: Surface,
    /// The gamma tables of a text.
    pub gamma: Surface,
    /// Pixels of the source for a pixel of the target, halved, with 48 bits after the point.
    pub step: [u64; 2],
    /// First pixel of the target.
    pub at: [u32; 2],
    pub size: [u32; 2],
    /// Where that pixel is in the rectangle that the source is stretched to.
    pub inside: [u32; 2],
    /// First pixel of the source.
    pub origin: [i32; 2],
    /// `OP_xxx`, [`READS_FROM`] and [`READS_TO`].
    pub op: u32,
    /// What the operation needs: see there.
    pub words: [u32; 4],
    pub reserved: u32,
}

/// The bits of the result for the four pairs of a bit of the source and one of the target: 0 and 0, 0 and 1, 1 and 0, 1 and 1.
pub const OP_RASTER: u32 = 0;
/// Word 0: the alpha value for the whole source, word 1: 1 if the source has alpha values (and is multiplied with them).
pub const OP_BLEND: u32 = 1;
/// Word 0: the colour that is not copied, word 1: the bits that count.
pub const OP_KEY: u32 = 2;
/// Word 0: the colour, word 1: the same without gamma correction, word 2: the row of the tables.
pub const OP_TEXT: u32 = 3;
/// Word 0: the colour.
pub const OP_TEXT_PLAIN: u32 = 4;
pub const READS_FROM: u32 = 1 << 8;
pub const READS_TO: u32 = 1 << 9;

/// Memory of the card.
pub trait Memory {
    fn load(&self, address: u64, bytes: u32) -> u32;
    fn store(&self, address: u64, bytes: u32, value: u32);
}

impl Surface {
    #[inline(always)]
    fn bytes(&self) -> u32 {
        1 << (self.layout >> 16)
    }

    /// The address of a pixel. A block is as high as it says and one GOB wide: 64 bytes, 8 rows. In that are pieces of 16 bytes.
    #[inline(always)]
    pub fn place(&self, x: u32, y: u32) -> u64 {
        let x = x << (self.layout >> 16);
        if self.layout & LINEAR != 0 {
            return self.address + y as u64 * self.pitch as u64 + x as u64;
        }
        let high = self.layout & 0xff;
        let block = (y >> (3 + high)) * (self.pitch >> 6) + (x >> 6);
        let gob = (y >> 3) & ((1 << high) - 1);
        let piece = (x & 0x20) << 3 | (y & 4) << 5 | (x & 0x10) << 2 | (y & 3) << 4 | (x & 0xf);
        self.address + ((block as u64) << (9 + high)) + (gob << 9 | piece) as u64
    }
}

/// `n / 255`, rounded, for `n` up to 255 * 255.
#[inline(always)]
fn by_255(n: u32) -> u32 {
    let n = n + 0x80;
    (n + (n >> 8)) >> 8
}

#[inline(always)]
fn channel(colour: u32, i: u32) -> u32 {
    colour >> (8 * i) & 0xff
}

/// `a` where `alpha` is 0, `b` where it is 255.
#[inline(always)]
fn mix(a: u32, b: u32, alpha: u32) -> u32 {
    by_255(a * (255 - alpha) + b * alpha)
}

/// One pixel of the rectangle.
#[inline(always)]
pub fn draw(job: &Job, memory: &impl Memory, x: u32, y: u32) {
    let place = job.to.place(job.at[0] + x, job.at[1] + y);
    let to = if job.op & READS_TO != 0 {
        memory.load(place, job.to.bytes())
    } else {
        0
    };
    let from = if job.op & READS_FROM != 0 {
        // The middle of the pixel says which one of the source it is.
        let along = |i: usize, n: u32| {
            let middle = 2 * (job.inside[i] + n) as u64 + 1;
            (job.origin[i] + ((middle * job.step[i]) >> 48) as i32) as u32
        };
        memory.load(job.from.place(along(0, x), along(1, y)), job.from.bytes())
    } else {
        0
    };
    let [a, b, c, d] = job.words;
    let result = match job.op & 0xff {
        OP_RASTER => !from & !to & a | !from & to & b | from & !to & c | from & to & d,
        OP_BLEND => {
            let mut result = 0;
            let mut i = 0;
            let alpha = by_255(channel(from, 3) * a);
            while i < 4 {
                let (f, t) = (channel(from, i), channel(to, i));
                let sum = if b != 0 {
                    by_255(f * a) + by_255(t * (255 - alpha))
                } else {
                    mix(t, f, a)
                };
                result |= (if sum > 255 { 255 } else { sum }) << (8 * i);
                i += 1;
            }
            result
        }
        OP_KEY => {
            if from & b == a {
                return;
            }
            from
        }
        op => {
            if from & 0xff_ffff == 0 {
                return;
            }
            // The alpha values of the target stay.
            let mut result = to & 0xff00_0000;
            let mut i = 0;
            while i < 3 {
                let (t, colour) = (channel(to, i), channel(a, i));
                let n = if op == OP_TEXT_PLAIN {
                    // Alpha values for lighter (red) and for darker text (green).
                    mix(t, colour, channel(from, if colour >= t { 2 } else { 1 }))
                } else {
                    let table = |at: u32| memory.load(job.gamma.place(at, c), 1);
                    match channel(from, i) {
                        0 => t,
                        255 => channel(b, i),
                        alpha => table(256 + mix(table(t), colour, alpha)),
                    }
                };
                result |= n << (8 * i);
                i += 1;
            }
            result
        }
    };
    memory.store(place, job.to.bytes(), result);
}
