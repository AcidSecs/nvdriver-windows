//! What a WDDM allocation is, from the private data that NVIDIA's user-mode libraries (Direct3D, Vulkan, OpenGL, CUDA) send
//! with it, and the answer they read back: size, page class, memory, access of the processor, page kinds.
//!
//! Taken from the allocation model of the GB202 code line (`wddm_state/allocation*`, `surface/layout.rs`; addresses are
//! those of 621.01/621.47), with the page kinds of Turing, Ampere and Ada. Checked against the stock driver on an
//! RTX 4060 and an RTX 3050: see `tests/allocation_records.rs`.

pub mod access;
pub mod describe;
pub mod kinds;
pub mod layout;
pub mod pages;
pub mod pool;
pub mod segments;
pub mod standard;
pub mod surface;

use crate::present::Shape;
use access::Access;
use describe::Description;
use kinds::{Memory, PteKinds};
use nv_win_abi::NtStatus;
use pages::{Class, Pages};

pub const PRIVATE_BYTES: usize = 0x24a;
pub type Private = [u8; PRIVATE_BYTES];

fn read(p: &Private, off: usize) -> u32 {
    u32::from_le_bytes(p[off..off + 4].try_into().unwrap())
}

fn read64(p: &Private, off: usize) -> u64 {
    u64::from_le_bytes(p[off..off + 8].try_into().unwrap())
}

fn put(p: &mut Private, off: usize, value: u32) {
    p[off..off + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(p: &mut Private, off: usize, value: u64) {
    p[off..off + 8].copy_from_slice(&value.to_le_bytes());
}

/// The request itself (621.01 1418d6130, 1418ca0ac..11f, 1418ca528..595).
#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub access: Access,
    /// Bytes of the surface, before pages.
    pub extent: u64,
    pub rows: u32,
    pub flags: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub priority: u32,
}

impl Input {
    pub fn decode(p: &Private) -> Result<Self, NtStatus> {
        const BAD: NtStatus = NtStatus::INVALID_PARAMETER;
        let selectors = segments::Selectors::decode(p).ok_or(BAD)?;
        let flags = read64(p, 0x10);
        // The size is in one of two fields.
        let wide = flags & (1 << 50) != 0;
        let (short, long) = (read(p, 0x112), read64(p, 0x116));
        let standard = read(p, 0x1e6);
        let tiled = read(p, 0x11e) & 0x2_0000 != 0;
        if (flags & (1 << 46) != 0 && flags & 6 == 0)
            || (long != 0 && (!wide || short != 0))
            || (wide && long > u64::from(u32::MAX) && standard != 5)
            || (standard == 5 && flags & (1 << 56) == 0)
            || (flags & (1 << 51) != 0 && !tiled)
            || (flags & (1 << 39) != 0 && flags & (1 << 24) == 0)
        {
            return Err(BAD);
        }
        let asked = if wide { long } else { u64::from(short) };
        let pitch = if tiled {
            (64u32 << (read(p, 0x126) & 15)).wrapping_mul(read(p, 0x132) & 0xffff)
        } else {
            read(p, 0x10e)
        };
        let rows = read(p, 0x6a);
        if flags & 0x180 == 0x180 && flags & (1 << 30) == 0 && !tiled && pitch == 0 {
            return Err(BAD);
        }
        let extent = if tiled {
            asked
        } else {
            asked.max(u64::from(pitch.wrapping_mul(rows)))
        };
        if extent == 0 || extent > 1 << 46 {
            return Err(BAD);
        }
        Ok(Self {
            access: Access::resolve(flags, read(p, 0x20), selectors)?,
            extent,
            rows,
            flags,
            width: read(p, 0x30),
            height: read(p, 0x34),
            pitch,
            priority: match read(p, 0x8a) {
                0 => 0x7810_0000,
                n => n,
            },
        })
    }
}

/// The sixteen words at +20 (621.01 1418ca34d..3fa).
#[derive(Clone, Copy)]
pub struct Surface {
    words: [u32; 16],
}

impl Surface {
    fn capture(p: &Private) -> Self {
        let mut words = [0; 16];
        for (i, n) in words.iter_mut().enumerate() {
            *n = read(p, 0x20 + i * 4);
        }
        words[2] = ((words[2] << 20) as i32 >> 20) as u32;
        words[6] = (words[6] & 0xffff).max(1);
        words[7] = (words[7] & 0xff).max(1);
        words[8] = words[8].max(1) & 0xfff;
        for i in [10, 11, 14, 15] {
            words[i] &= 0xf;
        }
        Self { words }
    }
}

/// Everything of the private data that the answer depends on.
pub struct Metadata {
    pub surface: Surface,
    pub attributes2: u64,
    planes: [u8; 2],
    record: [u8; 0x54],
    layout: [u32; 7],
    packing: [u32; 2],
    selectors: [u8; 2],
}

impl Metadata {
    fn record_word(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.record[off..off + 4].try_into().unwrap())
    }

    fn set_record_word(&mut self, off: usize, n: u32) {
        self.record[off..off + 4].copy_from_slice(&n.to_le_bytes());
    }

    fn restrict_compression(&self, input: &Input, cap0: bool) -> bool {
        cap0 && self.attributes2 & (1 << 9) == 0
            && (input.flags & 0x4_0002 != 0 || self.surface.words[0] & 4 != 0)
    }

    /// 1418ca060, 1418d0932.
    pub fn capture(p: &Private) -> Self {
        let surface = Surface::capture(p);
        let mut attributes2 = read64(p, 0x18);
        if surface.words[0] & (1 << 21 | 1 << 18) == 1 << 21 {
            attributes2 |= 1 << 8;
        }
        let mut record = [0; 0x54];
        record.copy_from_slice(&p[0xba..0x10e]);
        if record[0x3c..0x44] == [0; 8] {
            record[0x3c..0x44].fill(0xff);
        }
        let mut layout = [0; 7];
        for i in 0..3 {
            layout[i] = read(p, 0x126 + i * 4) & 0xf;
            layout[i + 3] = read(p, 0x132 + i * 4) & 0xffff;
        }
        layout[6] = read(p, 0x146);
        Self {
            surface,
            attributes2,
            planes: [0; 2],
            record,
            layout,
            packing: [read(p, 0x11e), read(p, 0x122)],
            selectors: [p[0x6e], p[0x82]],
        }
    }

    /// 1418d5a30: what the library reads back.
    fn publish(&self, input: &Input, pages: &Pages, p: &mut Private) {
        p[0xba..0x10e].copy_from_slice(&self.record);
        put(p, 0x10e, input.pitch);
        if input.flags & (1 << 50) != 0 {
            put64(p, 0x116, input.extent);
        } else {
            put(p, 0x112, input.extent as u32);
        }
        let s = input.access.selectors;
        put(p, 0x72, u32::from(s.read));
        put(p, 0x76, u32::from(s.write));
        put(p, 0x7a, u32::from(s.preferred));
        put(p, 0xca, input.pitch);
        put64(p, 0xce, pages.size);
        put64(p, 0xd6, pages.size - 1);
        put(p, 0x8a, input.priority);
        for (i, &value) in self.surface.words.iter().enumerate() {
            put(p, 0x20 + i * 4, value);
        }
        put64(p, 0x10, input.flags);
        put64(p, 0x18, self.attributes2);
        put(p, 0x6e, u32::from(self.selectors[0]));
        put(p, 0x82, u32::from(self.selectors[1]));
        let (flags, last) = (read(p, 0xde), read(p, 0x10a));
        put(p, 0x11e, (self.packing[0] & !0x3c00) | (flags & 0x3c00));
        put(p, 0x122, (self.packing[1] & !0xf) | (last & 0xf));
        for (i, &word) in self.layout[..6].iter().enumerate() {
            put(p, 0x126 + i * 4, word);
        }
        put64(p, 0x146, u64::from(self.layout[6]));
        put(p, 0x1ae, u32::from(self.planes[0]));
        put(p, 0x1b2, u32::from(self.planes[1]));
        let (mut low, high) = match pages.class {
            Class::Small => (0x80_0000, 0),
            Class::Big => (0x100_0000, 0),
            Class::Large => (0x180_0000, 0x10_0000),
        };
        if !input.access.local() {
            low |= 0x200_0000;
        }
        put(p, 0xde, flags | low);
        put(p, 0x10a, last | high);
    }
}

/// The decision about one allocation.
#[derive(Clone, Copy, Debug)]
pub struct Decision {
    pub input: Input,
    pub pages: Pages,
    pub kinds: PteKinds,
    pub description: Description,
    pub shape: Shape,
}

/// Decides about the allocation that `p` asks for and writes the answer into it. A second call with an answered `p` gives the
/// same: the buffer that Windows hands back to the library is that of `DxgkDdiOpenAllocation`, not that of the creation.
pub fn answer(p: &mut Private, memory: &Memory) -> Result<Decision, NtStatus> {
    let mut input = Input::decode(p)?;
    let mut m = Metadata::capture(p);
    let (kinds, desc) = m.pte_kinds(&mut input, memory)?;
    let pages = pages::Input {
        tiled: m.packing[0] & (1 << 17) != 0,
        compressed: kinds.compressed,
        local: input.access.local(),
        usage: m.surface.words[0],
        flags: input.flags,
        flags2: m.attributes2,
    }
    .select(&desc);
    m.record[0x14..0x1c].copy_from_slice(&pages.size.to_le_bytes());
    m.record[0x1c..0x24].copy_from_slice(&(pages.size - 1).to_le_bytes());
    m.publish(&input, &pages, p);
    let words = &m.surface.words;
    Ok(Decision {
        input,
        pages,
        kinds,
        description: Description::new(&m.surface, &input),
        shape: Shape {
            format: words[2],
            width: words[4],
            height: words[5],
            samples: words[14],
            tiled: m.packing[0] & (1 << 17) != 0,
            pitch: input.pitch,
            block: [m.layout[1], m.layout[2]],
        },
    })
}
