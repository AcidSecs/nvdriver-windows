//! Page kinds of an allocation, and the kind of each mapping of it.
//!
//! 621.47 1418db5f0 builds the descriptor, 1418df110 asks RM for the layout three times (operation 12h, control 20801342h
//! at 14015da40) and stores the answers at B+7c, B+7d and B+7e. 1400a64d0 returns B+7d for a mapping that may be
//! compressed and B+7e otherwise. 1400a6710 is the "compression requested and placed" predicate read by 1419b22a0.
//!
//! Turing, Ampere and Ada have kinds of their own for depth buffers. Without them the depth unit stops the channel: "3D-Z
//! KIND Violation". Only 32-bit floats without stencil are generic memory. Blackwell has none of these kinds any more.

use super::{
    layout::{Descriptor, Options},
    pool::PoolPages,
    surface::{Compression, Kinds, Mmu, Payload, Policy, Work, BYTES},
    Input, Metadata,
};
use crate::mmu::TagLines;
use nv_win_abi::{NtStatus, NvStatus};

/// What the memory system can do: the RM-side inputs of control 20801342h.
#[derive(Clone, Copy, Debug)]
pub struct Memory {
    pub lines: TagLines,
    pub layout: Policy,
    pub kinds: Kinds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PteKinds {
    /// B+7c, B+7d, B+7e.
    pub kinds: [u8; 3],
    /// B+1c0 & 3000h once the placement is active (1400a6710).
    pub compressed: bool,
    /// Usage bit 25: memory for images of any kind. The library names the kind with each mapping.
    pub pool: bool,
}

/// `NV_MMU_PTE_KIND_*` of tu102/dev_mmu.h by surface (generic, S8, Z16, S8Z24, Z24S8, ZF32_X24S8) and by compression (none,
/// with post-L2 compression, without it): the table at RVA ec5b48 of 621.47. Depth has no kind with post-L2 compression, so
/// it gets the one without.
const TABLE: [[u8; 3]; 6] = [
    [0x6, 0x8, 0x9],
    [0x2, 0xa, 0xa],
    [0x1, 0xb, 0xb],
    [0x3, 0xc, 0xc],
    [0x5, 0xe, 0xe],
    [0x4, 0xd, 0xd],
];

impl PteKinds {
    /// The state of an allocation whose layout was never queried.
    pub const PLAIN: Self = Self {
        kinds: [6; 3],
        compressed: false,
        pool: false,
    };

    /// The kind of a mapping. `protection` is the `DriverProtection` that the library gave with it (621.47 1419b1fb0): bit
    /// 0 says that it names a kind, either as it is (bits 8 to 15) or, with a 1 in bits 28 to 31, as a surface (bits 8 to
    /// 11) and a compression (bits 2 and 3).
    ///
    /// The memory of Vulkan's images ([`Self::pool`]) can be compressed like any other. 1419b22a0 wants a value in adapter +c18ch
    /// for it. That is 5 on a card of its own (1418c1dee), and the libraries read the same 5 at +cca0h of the capabilities.
    pub fn of_mapping(&self, protection: u64, local: bool) -> u8 {
        let packed = local && self.compressed;
        let tag = (protection as u32) >> 28;
        if protection & 1 == 0 || tag > 1 {
            return self.kinds[if packed { 1 } else { 2 }];
        }
        if tag == 0 {
            return (protection >> 8) as u8;
        }
        let surface = ((protection >> 8) & 15) as usize;
        let mode = match ((protection >> 2) & 3) as usize {
            _ if !packed => 0,
            0 => 2,
            3 => 0,
            mode => mode,
        };
        TABLE[if surface < TABLE.len() { surface } else { 0 }][mode]
    }

    /// The kind of `count` pages of 64 KiB from `first` on, in the address space of a program. More than one page: they are one
    /// page of 2 MiB. `pages` are those of the allocation.
    pub fn of_pages(
        &self,
        pages: &PoolPages,
        first: usize,
        count: usize,
        protection: u64,
        local: bool,
    ) -> u8 {
        let kind = self.of_mapping(protection, local);
        if local && self.compressed && self.pool && !pages.map(first, count, protection) {
            // The kind for the same surface without compression: the table at RVA ec5b78.
            return TABLE
                .iter()
                .find(|row| row[1..].contains(&kind))
                .map_or(kind, |row| row[0]);
        }
        kind
    }

    /// The kind in the address space in which Windows moves memory (1419b21b0). Post-L2 compression stays off there: a program may
    /// have a plain view of the zeros that Windows writes.
    pub fn for_windows(&self, local: bool) -> u8 {
        if local && self.compressed {
            9
        } else {
            6
        }
    }

    /// Kinds that the compression hardware looks after. Such a page names a line of the tag memory ([`TagLines`]).
    pub const fn is_compressible(kind: u8) -> bool {
        kind >= 8 && kind <= 14
    }
}

fn put(p: &mut Payload, offset: usize, value: u32) {
    p[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn word(p: &Payload, offset: usize) -> u32 {
    u32::from_le_bytes(p[offset..offset + 4].try_into().unwrap())
}
impl Memory {
    /// A card with page tables of format 2 (Turing to Ada). `config` is the answer to
    /// `NV2080_CTRL_CMD_INTERNAL_MEMSYS_GET_STATIC_CONFIG` (20800a1ch): byte 0 is "one to one" (Turing), byte 2 "raw mode".
    /// Without the answer or with neither of them, where RM would have to hand out lines of the tag memory, nothing is
    /// compressed (`kmemsysAllocComprResources_KERNEL`).
    pub fn new(config: Option<&[u8; 0x28]>) -> Self {
        let mut memory = Self {
            lines: TagLines::One,
            layout: Policy {
                mmu: Some(Mmu {
                    big_page: 0x1_0000,
                    large: [true, false, false],
                }),
                force_small: false,
                prefer_2m: false,
                compression_quantum: 0x1_0000,
                compression_floor: false,
                round_small_compressed: false,
            },
            kinds: Kinds {
                disable_compression: true,
                ..Kinds::default()
            },
        };
        if let Some(config) = config.filter(|c| c[0] != 0 || c[2] != 0) {
            if config[2] == 0 {
                memory.lines = TagLines::ByAddress;
            }
            Compression(*config).apply(&mut memory.layout, &mut memory.kinds);
            memory.layout.compression_quantum = memory.layout.compression_quantum.max(0x1000);
        }
        memory
    }

    /// The kind that goes into the page table for `kind`.
    ///
    /// This is not what the stock driver does: Turing gets no post-L2 compression here (kind 9 where 621.47 writes 8). With
    /// it, some starts of a ray-tracing benchmark on an RTX 2060 SUPER were slow or ended in an MMU fault of a shader, and
    /// it was enough to have it in the 64 KiB pages of Vulkan's pools. The cause is not known. The tag lines and the
    /// choice of the kinds are those of 621.47. Its L2 flush behind each fill did not help when it was tried here. Colour and
    /// depth are compressed as before.
    pub const fn kind_of_page(&self, kind: u8) -> u8 {
        match (self.lines, kind) {
            (TagLines::ByAddress, 8) => 9,
            _ => kind,
        }
    }

    /// 14015da40 -> 20801342h. The kind word is consumed even when the
    /// control fails, as 1418df4ef and 1418df593 do.
    fn query(&self, p: &mut Payload) -> NvStatus {
        self.layout.query(0, 0, p, Some::<Work>, |w| {
            self.layout.finish_query(w, self.kinds)
        })
    }

    fn alternate(&self, primary: &Payload, attributes: u32) -> u8 {
        let mut other = *primary;
        put(&mut other, 4, attributes);
        let _ = self.query(&mut other);
        word(&other, 0x2c) as u8
    }
}

impl Metadata {
    /// Run the descriptor normalisation and the three layout queries for one allocation. The size and the pitch that RM
    /// answers go into `input` and into the descriptor.
    pub fn pte_kinds(
        &mut self,
        input: &mut Input,
        memory: &Memory,
    ) -> Result<(PteKinds, Descriptor), NtStatus> {
        const OPTIONS: Options = Options {
            cap0: true,
            cap88: false,
            extended_mask: false,
            preserve_cache: true,
            align_pitch: false,
            granularity: 0,
        };
        let mut desc = Descriptor::default();
        self.normalize_layout(input, OPTIONS, &mut desc)?;
        if desc.surface_type >= 0x12 {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        let tiled = self.packing[0] & (1 << 17) != 0;
        let mut compressed = self.record_word(0x24) & 0x3000 != 0;
        let mut q: Payload = [0; BYTES];
        put(&mut q, 0, desc.surface_type);
        put(&mut q, 4, desc.primary);
        put(&mut q, 8, desc.flags);
        let size = if tiled { input.extent } else { desc.size };
        q[0x10..0x18].copy_from_slice(&size.to_le_bytes());
        put(&mut q, 0x18, desc.rows);
        put(&mut q, 0x1c, desc.width);
        put(&mut q, 0x20, input.pitch);
        put(&mut q, 0x28, 4096);
        put(&mut q, 0x34, desc.secondary);
        if memory.query(&mut q) != NvStatus::OK {
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        input.extent = u64::from_le_bytes(q[0x10..0x18].try_into().unwrap());
        input.pitch = word(&q, 0x20);
        desc.size = input.extent + if tiled { 0 } else { u64::from(word(&q, 0x24)) };
        let first = word(&q, 0x2c) as u8;
        let kinds = if tiled || compressed {
            let post = word(&q, 4);
            if post & 0x3000 == 0 {
                // The library has to know that there is no compression.
                compressed = false;
                self.set_record_word(0x24, self.record_word(0x24) & !0x3000);
                self.packing[0] &= !0x3000;
            }
            let local = post & 0xf9ff_ffff;
            [
                first,
                if post != local {
                    memory.alternate(&q, local)
                } else {
                    first
                },
                memory.alternate(&q, (post & 0xfa7f_c3ff) | 0x0200_0000),
            ]
        } else {
            if !matches!(first, 0 | 6) {
                return Err(NtStatus::INVALID_PARAMETER);
            }
            [first; 3]
        };
        // 1418d81ff: without placement metadata (capability 37h) the request is published as normalised.
        if compressed && self.record_word(0x50) & 3 == 0 {
            self.set_record_word(0x50, self.record_word(0x50) | 2);
        }
        self.set_record_word(0x10, input.pitch);
        self.planes = [kinds[0], kinds[2]];
        let pool = self.surface.words[0] & (1 << 25) != 0;
        Ok((
            PteKinds {
                kinds,
                compressed,
                pool,
            },
            desc,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_turing_goes_without_post_l2_compression() {
        let mut config = [0u8; 0x28];
        config[0x16] = 1;
        config[0] = 1;
        let turing = Memory::new(Some(&config));
        config[2] = 1;
        let ampere = Memory::new(Some(&config));
        for kind in 0..=14 {
            assert_eq!(turing.kind_of_page(kind), if kind == 8 { 9 } else { kind });
            assert_eq!(ampere.kind_of_page(kind), kind);
        }
    }
}
