//! Page class, size and alignment of an allocation. 621.47 1418d20e0 (`PageInput::select` of the GB202 code line).

use super::layout::Descriptor;

pub const K4: u64 = 0x1000;
pub const K64: u64 = 0x1_0000;
pub const M2: u64 = 0x20_0000;

/// As the driver writes it into the private data: 1000h for 4 KiB, 1 for 64 KiB, 3 for 2 MiB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Class {
    #[default]
    Small,
    Big,
    Large,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pages {
    pub class: Class,
    pub size: u64,
    pub alignment: u64,
}

pub struct Input {
    /// The private data says how its blocks lie in memory (block-linear).
    pub tiled: bool,
    pub compressed: bool,
    pub local: bool,
    pub usage: u32,
    pub flags: u64,
    pub flags2: u64,
}

impl Input {
    pub fn select(&self, desc: &Descriptor) -> Pages {
        let special = self.usage & (1 << 18 | 1 << 21) != 0;
        let wide = self.tiled
            || self.usage & (1 << 25) != 0
            || self.compressed
            || desc.size >= 4 * K64;
        let mut class = if !special && self.local && wide {
            Class::Big
        } else {
            Class::Small
        };
        if class == Class::Big
            && (desc.size >= M2 || desc.size.is_multiple_of(M2))
            && self.flags & (1 << 41) == 0
            || self.flags2 & (1 << 15) != 0
        {
            class = Class::Large;
        }
        let (step, alignment) = match class {
            Class::Small => (K4, K4),
            Class::Big => (K64, K64),
            Class::Large if self.flags2 & (1 << 15) != 0 => (M2, M2),
            Class::Large => (K64, M2),
        };
        Pages {
            class,
            size: desc.size.next_multiple_of(step),
            alignment,
        }
    }
}
