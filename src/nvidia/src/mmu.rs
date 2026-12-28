//! Pure `#![no_std]`, `#![forbid(unsafe_code)]` NVIDIA GMMU Ver1/Ver2/Ver3 (Maxwell..Blackwell..Rubin)
//! page-table entry codecs, 5-level Blackwell VA indexing, VASpace allocator, and TLB invalidation.
//!
//! Ported from `nvdriver/src/nvidia/src/mmu.rs`.

use crate::gpu::chip_arch::ArchFamily;
use crate::gpu::MmioAccess;

/// BAR0 PRI MMU TLB invalidation registers (`NV_PFB_PRI_MMU_INVALIDATE_PDB` / `_INVALIDATE`).
pub const NV_PFB_PRI_MMU_INVALIDATE_PDB: u32 = 0x0010_0cb8;
pub const NV_PFB_PRI_MMU_INVALIDATE: u32 = 0x0010_0cbc;
pub const MMU_INVALIDATE_TRIGGER: u32 = 1 << 31;
pub const MMU_INVALIDATE_ALL_VA: u32 = 1 << 0;
pub const MMU_INVALIDATE_ALL_PDB: u32 = 1 << 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Architecture {
    Maxwell,
    Pascal,
    Volta,
    VoltaIntegrated,
    Turing,
    Ampere,
    Hopper,
    Blackwell,
    BlackwellIntegrated,
}

impl Architecture {
    pub const fn from_arch_family(family: ArchFamily) -> Self {
        match family {
            ArchFamily::Maxwell1 | ArchFamily::Maxwell2 => Self::Maxwell,
            ArchFamily::Pascal => Self::Pascal,
            ArchFamily::Volta => Self::Volta,
            ArchFamily::Turing => Self::Turing,
            ArchFamily::Ampere | ArchFamily::Ada => Self::Ampere,
            ArchFamily::Hopper => Self::Hopper,
            ArchFamily::Blackwell1 | ArchFamily::Blackwell2 | ArchFamily::Rubin => Self::Blackwell,
        }
    }

    pub const fn capability(self) -> Capability {
        match self {
            Self::Maxwell => Capability {
                va_bits: 40,
                page_sizes: &[K4, K64, K128],
                format: 1,
                levels: 2,
            },
            Self::Pascal | Self::Volta | Self::VoltaIntegrated | Self::Turing => Capability {
                va_bits: 49,
                page_sizes: &[K4, K64, M2],
                format: 2,
                levels: 4,
            },
            Self::Ampere => Capability {
                va_bits: 49,
                page_sizes: &[K4, K64, M2, M512],
                format: 2,
                levels: 4,
            },
            Self::Hopper => Capability {
                va_bits: 57,
                page_sizes: &[K4, K64, M2, M512],
                format: 3,
                levels: 5,
            },
            Self::Blackwell => Capability {
                va_bits: 57,
                page_sizes: &[K4, K64, M2, M512, G256],
                format: 3,
                levels: 5,
            },
            Self::BlackwellIntegrated => Capability {
                va_bits: 57,
                page_sizes: &[K4, K64, M2],
                format: 3,
                levels: 5,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability {
    pub va_bits: u8,
    pub page_sizes: &'static [u64],
    pub format: u8,
    pub levels: u8,
}

pub const K4: u64 = 4096;
pub const K64: u64 = 65536;
pub const K128: u64 = 131072;
pub const M2: u64 = 2 * 1024 * 1024;
pub const M512: u64 = 512 * 1024 * 1024;
pub const G256: u64 = 256 * 1024 * 1024 * 1024;
/// The driver's own mappings (rings, semaphores, contexts of the engines) are at the same addresses in every address space: at
/// the top of the 40 bits that a GPFIFO entry can name. They take a whole entry of the root, 256 GiB.
pub const DRIVER_WINDOW: core::ops::Range<u64> = 3 * G256..4 * G256;
/// 64 KiB of the window that programs learn about and may use, a page of its own in every address space. nvoglv64.dll,
/// nvwgf2umx.dll and nvcuda64.dll hand the address to nvrtum64.dll, which gives it to its programs on the GPU. With 0 there is no
/// ray tracing: `optixDeviceContextCreate` fails, and a Vulkan program crashes.
///
/// Its first 4 KiB are no memory but [`V2_LAUNCH_PAGE`]: shaders of nvrtum64.dll start other shaders there.
pub const RAY_TRACING_PAGE: u64 = 0x0000_00ff_fe00_0000;
pub const RAY_TRACING_PAGE_BYTES: usize = 0x1_0000;

/// `DXGKARGCB_RESERVEGPUVIRTUALADDRESSRANGE`: Windows gives these addresses to nobody.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Reservation {
    pub process: u64,
    pub size: u64,
    pub alignment: u32,
    pub start: u64,
    pub base: u64,
    pub flags: u32,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<Reservation>() == 0x30);
    assert!(offset_of!(Reservation, start) == 0x18);
    assert!(offset_of!(Reservation, flags) == 0x28);
};

impl Reservation {
    /// The driver's own window in the address space of a process.
    pub const fn driver_window(process: u64) -> Self {
        Self {
            process,
            size: DRIVER_WINDOW.end - DRIVER_WINDOW.start,
            alignment: 1 << 29,
            start: 0,
            base: DRIVER_WINDOW.start,
            flags: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aperture {
    Video,
    SystemCoherent,
    SystemNonCoherent,
    Peer(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    ReadOnly,
    ReadWrite,
    ReadWriteAtomic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pte {
    pub address: u64,
    pub aperture: Aperture,
    pub protection: Protection,
    pub cached: bool,
    pub access_counters_disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Alignment,
    AddressWidth,
    UnsupportedPage,
    UnsupportedFlags,
    InvalidAperture,
    InvalidEntry,
    NotMapped,
    Overflow,
    BufferTooSmall,
    Conflict,
    InvalidRange,
}

const fn mask(bits: u8) -> u64 {
    (1u64 << bits) - 1
}

const fn address_bits(arch: Architecture, ap: Aperture) -> u8 {
    match (arch, ap) {
        (Architecture::Maxwell, Aperture::SystemCoherent) => 40,
        (Architecture::Maxwell, _) => 37,
        (Architecture::Pascal, Aperture::Video | Aperture::Peer(_)) => 37,
        (
            Architecture::Volta | Architecture::Turing | Architecture::Ampere,
            Aperture::Video | Aperture::Peer(_),
        ) => 47,
        (Architecture::VoltaIntegrated, _) => 40,
        (
            Architecture::Hopper | Architecture::Blackwell | Architecture::BlackwellIntegrated,
            Aperture::Video,
        ) => 40,
        (Architecture::Hopper | Architecture::Blackwell | Architecture::BlackwellIntegrated, _) => {
            52
        }
        _ => 58,
    }
}

pub fn encode_pte(arch: Architecture, p: Pte, page: u64) -> Result<u64, Error> {
    if !arch.capability().page_sizes.contains(&page) {
        return Err(Error::UnsupportedPage);
    }
    if p.address & (page - 1) != 0 {
        return Err(Error::Alignment);
    }
    if p.address > mask(address_bits(arch, p.aperture)) {
        return Err(Error::AddressWidth);
    }
    if matches!(p.aperture, Aperture::Peer(n) if n > 7)
        || (arch == Architecture::VoltaIntegrated
            && !matches!(
                p.aperture,
                Aperture::SystemCoherent | Aperture::SystemNonCoherent
            ))
    {
        return Err(Error::InvalidAperture);
    }
    if arch.capability().format != 3
        && (p.access_counters_disabled
            || (p.aperture == Aperture::SystemNonCoherent && arch != Architecture::VoltaIntegrated))
    {
        return Err(Error::UnsupportedFlags);
    }
    let ap = match p.aperture {
        Aperture::Video => 0,
        Aperture::Peer(_) => 1,
        Aperture::SystemCoherent => 2,
        Aperture::SystemNonCoherent => 3,
    };
    let a = p.address >> 12;
    let peer = match p.aperture {
        Aperture::Peer(n) => u64::from(n),
        _ => 0,
    };
    let ro = p.protection == Protection::ReadOnly;
    let bits = match arch.capability().format {
        1 => {
            1 | ((ro as u64) << 2)
                | ((a & mask(if ap == 2 { 28 } else { 25 })) << 4)
                | (peer << 29)
                | ((!p.cached as u64) << 32)
                | (ap << 33)
                | ((ro as u64) << 63)
        }
        2 => {
            let address = if ap >= 2 {
                a << 8
            } else {
                ((a & mask(25)) << 8) | ((a >> 25) << 36) | (peer << 33)
            };
            let kind = if matches!(arch, Architecture::Turing | Architecture::Ampere) {
                6u64 << 56
            } else {
                0
            };
            1 | (ap << 1)
                | ((!p.cached as u64) << 3)
                | ((ro as u64) << 6)
                | (((p.protection != Protection::ReadWriteAtomic) as u64) << 7)
                | address
                | kind
        }
        _ => {
            let pcf = match p.protection {
                Protection::ReadOnly => 12,
                Protection::ReadWrite => 8,
                Protection::ReadWriteAtomic => 0,
            } | (!p.cached as u64)
                | ((p.access_counters_disabled as u64) << 4);
            1 | (ap << 1) | (pcf << 3) | (6 << 8) | p.address | (peer << 61)
        }
    };
    Ok(bits)
}

pub fn decode_pte(arch: Architecture, bits: u64, page: u64) -> Result<Pte, Error> {
    if bits & 1 == 0 {
        return Err(Error::NotMapped);
    }
    let f = arch.capability().format;
    let ap = if f == 1 {
        (bits >> 33) & 3
    } else {
        (bits >> 1) & 3
    };
    let peer = if f == 1 {
        (bits >> 29) & 7
    } else if f == 2 {
        (bits >> 33) & 7
    } else {
        (bits >> 61) & 7
    };
    let aperture = match ap {
        0 => Aperture::Video,
        1 => Aperture::Peer(peer as u8),
        2 => Aperture::SystemCoherent,
        _ => Aperture::SystemNonCoherent,
    };
    let address = if f == 1 {
        ((bits >> 4) & mask(if ap == 2 { 28 } else { 25 })) << 12
    } else if f == 2 {
        if ap >= 2 {
            ((bits >> 8) & mask(46)) << 12
        } else {
            (((bits >> 8) & mask(25)) | (((bits >> 36) & mask(18)) << 25)) << 12
        }
    } else {
        bits & if ap == 0 {
            0xff_ffff_f000
        } else {
            0x000f_ffff_ffff_f000
        }
    };
    let (protection, cached, access_counters_disabled) = if f == 1 {
        (
            if bits & 4 != 0 {
                Protection::ReadOnly
            } else {
                Protection::ReadWriteAtomic
            },
            bits & (1 << 32) == 0,
            false,
        )
    } else if f == 2 {
        (
            if bits & 64 != 0 {
                Protection::ReadOnly
            } else if bits & 128 != 0 {
                Protection::ReadWrite
            } else {
                Protection::ReadWriteAtomic
            },
            bits & 8 == 0,
            false,
        )
    } else {
        let pcf = (bits >> 3) & 31;
        let prot = match pcf & 14 {
            12 => Protection::ReadOnly,
            8 => Protection::ReadWrite,
            0 => Protection::ReadWriteAtomic,
            _ => return Err(Error::InvalidEntry),
        };
        (prot, pcf & 1 == 0, pcf & 16 != 0)
    };
    let p = Pte {
        address,
        aperture,
        protection,
        cached,
        access_counters_disabled,
    };
    if encode_pte(arch, p, page)? != bits {
        return Err(Error::InvalidEntry);
    }
    Ok(p)
}

/// Encodes a GMMU Ver3 (Hopper/Blackwell) 4 KiB leaf PTE with explicit 4-bit `kind`
/// (`0x0 = NV_MMU_PTE_KIND_PITCH`, `0x6 = NV_MMU_PTE_KIND_GENERIC_MEMORY`).
pub fn encode_pte_v3_with_kind(p: Pte, kind: u8) -> Result<u64, Error> {
    let base = encode_pte(Architecture::Blackwell, p, K4)?;
    Ok((base & !(0xfu64 << 8)) | ((u64::from(kind) & 0xf) << 8))
}

/// Invalid GMMU Ver3 PDE sentinel (`IS_PTE=0, APERTURE=0, PCF=2 INVALID_ATS_NOT_ALLOWED`).
pub const V3_PDE_INVALID: u64 = 0x10;

/// Encodes a GMMU Ver3 single Page Directory Entry (`PDE4`/`PDE3`/`PDE2`/`PDE1`, 8 B)
/// pointing to 4 KiB-aligned `child_pa`.
///
/// Verified against `open-gpu-kernel-modules` `621.73.03` `gh100/dev_mmu.h`:
/// - bit `0`: `IS_PTE = 0`
/// - bits `2:1`: `APERTURE` (`1=VID, 2=SYS_COH, 3=SYS_NCOH`)
/// - bits `5:3`: `PCF` (`2=CACHED_NO_ATS, 3=UNCACHED_NO_ATS`)
/// - bits `51:12`: `ADDRESS` (4 KiB-aligned PA)
pub fn encode_pde_v3(child_pa: u64, aperture: Aperture, volatile: bool) -> Result<u64, Error> {
    if child_pa & 0xfff != 0 {
        return Err(Error::Alignment);
    }
    let ap = match aperture {
        Aperture::Video => 1u64,
        Aperture::SystemCoherent => 2u64,
        Aperture::SystemNonCoherent => 3u64,
        Aperture::Peer(_) => return Err(Error::InvalidAperture),
    };
    let pcf = if volatile { 3u64 } else { 2u64 }; // ATS_NOT_ALLOWED
    Ok((ap << 1) | (pcf << 3) | (child_pa & 0x000f_ffff_ffff_f000))
}

/// Encodes a GMMU Ver3 16-byte dual `PDE0` (`[lo = BIG 64K, hi = SMALL 4K]`).
/// Passing `None` for either half emits `V3_PDE_INVALID` (`0x10`).
pub fn encode_dual_pde0_v3(
    big: Option<(u64, Aperture, bool)>,
    small: Option<(u64, Aperture, bool)>,
) -> Result<[u64; 2], Error> {
    let lo = match big {
        Some((pa, ap, vol)) => {
            if pa & 0xff != 0 {
                return Err(Error::Alignment);
            }
            let ap_bits = match ap {
                Aperture::Video => 1u64,
                Aperture::SystemCoherent => 2u64,
                Aperture::SystemNonCoherent => 3u64,
                Aperture::Peer(_) => return Err(Error::InvalidAperture),
            };
            let pcf = if vol { 3u64 } else { 2u64 };
            (ap_bits << 1) | (pcf << 3) | (pa & 0x000f_ffff_ffff_ff00)
        }
        None => V3_PDE_INVALID,
    };
    let hi = match small {
        Some((pa, ap, vol)) => encode_pde_v3(pa, ap, vol)?,
        None => V3_PDE_INVALID,
    };
    Ok([lo, hi])
}

/// Invalid GMMU Ver2 (Pascal..Ada) PDE: `APERTURE = INVALID` (bits 2:1 = 0).
pub const V2_PDE_INVALID: u64 = 0;

/// Encodes a GMMU Ver2 single Page Directory Entry (`PDE3`/`PDE2`/`PDE1`, 8 B) pointing to 4 KiB-aligned
/// `child_pa`, as `single_pde_pascal` (580.178.04 `uvm_pascal_mmu.c`, `gp100/dev_mmu.h` `NV_MMU_VER2_PDE_*`):
/// - bit `0`: `IS_PTE = 0`
/// - bits `2:1`: `APERTURE` (`1=VID, 2=SYS_COH, 3=SYS_NCOH`)
/// - bit `3`: `VOL`
/// - bits `32:8` (video, `ADDRESS_VID`) or `53:8` (system, `ADDRESS_SYS`): `child_pa >> 12`
pub fn encode_pde_v2(child_pa: u64, aperture: Aperture, volatile: bool) -> Result<u64, Error> {
    if child_pa & 0xfff != 0 {
        return Err(Error::Alignment);
    }
    let (ap, addr) = match aperture {
        Aperture::Video => {
            if child_pa >> 12 > 0x01ff_ffff {
                return Err(Error::AddressWidth);
            }
            (1u64, (child_pa >> 12) << 8)
        }
        Aperture::SystemCoherent | Aperture::SystemNonCoherent => {
            if child_pa >> 12 > 0x3fff_ffff_ffff {
                return Err(Error::AddressWidth);
            }
            let ap = if aperture == Aperture::SystemCoherent {
                2u64
            } else {
                3u64
            };
            (ap, (child_pa >> 12) << 8)
        }
        Aperture::Peer(_) => return Err(Error::InvalidAperture),
    };
    Ok(addr | (ap << 1) | ((volatile as u64) << 3))
}

/// Encodes a GMMU Ver2 16-byte dual `PDE0` (`[lo = BIG 64K, hi = SMALL 4K]`, `gp100/dev_mmu.h`
/// `NV_MMU_VER2_DUAL_PDE_*`). The upper 64 bits use the single-PDE layout. The big half has the aperture in
/// bits `2:1`, `VOL` in bit `3` and the table address, in units of 256 B, from bit `4`. An absent half is
/// invalid; with both present the GMMU uses the 4 KiB table where the 64 KiB PTE is zero.
pub fn encode_dual_pde0_v2(
    big: Option<(u64, Aperture, bool)>,
    small: Option<(u64, Aperture, bool)>,
) -> Result<[u64; 2], Error> {
    let lo = match big {
        Some((pa, ap, vol)) => {
            if pa & 0xff != 0 {
                return Err(Error::Alignment);
            }
            // ADDRESS_BIG_VID is bits 32:4, ADDRESS_BIG_SYS bits 53:4.
            let (ap_bits, units) = match ap {
                Aperture::Video => (1u64, 1u64 << 29),
                Aperture::SystemCoherent => (2, 1 << 50),
                Aperture::SystemNonCoherent => (3, 1 << 50),
                Aperture::Peer(_) => return Err(Error::InvalidAperture),
            };
            if pa >> 8 >= units {
                return Err(Error::AddressWidth);
            }
            ((pa >> 8) << 4) | (ap_bits << 1) | (u64::from(vol) << 3)
        }
        None => V2_PDE_INVALID,
    };
    let hi = match small {
        Some((pa, ap, vol)) => encode_pde_v2(pa, ap, vol)?,
        None => V2_PDE_INVALID,
    };
    Ok([lo, hi])
}

/// Ver2 entry without memory behind it that is no fault (`VALID` 0, `VOL` 1, "sparse"): reads give zero, writes are
/// dropped. The same value in a page, in a directory entry and in the 64 KiB half of a dual `PDE0`.
pub const V2_SPARSE: u64 = 1 << 3;

/// Ver2 entry for a `DXGK_PTE` that maps no memory. `Valid` (bit 0) with `Zero` (bit 1) asks for a range that reads as
/// zero; without `Valid` the entry is invalid, whatever `Zero` says. As `nvlddmkm.sys` 621.47 does it `[D]`: `Valid` is
/// tested first (0x1419a7ea7), an invalid page is 0, a zero page is what the encoder 0x1419aca70 makes of no arguments,
/// which is `VOL` (0x1419a8775).
pub const fn wddm_unmapped_v2(flags: u64) -> u64 {
    if flags & 3 == 3 {
        V2_SPARSE
    } else {
        V2_PDE_INVALID
    }
}

/// Ver2 page of 4 KiB with kind 0fh (`SMSKED_MESSAGE`): what a shader writes there goes to the scheduler of compute work, and
/// not to memory. An atomic addition of 64 bits with the address of a launch descriptor / 256 in the low half and 1 in the high
/// one starts it. The card does not look at the address in the entry. 621.47 fills its page for ray tracing with this kind
/// (0x141933060, control 801802h).
pub const V2_LAUNCH_PAGE: u64 = 1 | (0xf << 56);

/// Entries in one WDDM leaf page table: 512 x 4 KiB pages or 32 x 64 KiB pages, both covering the
/// 2 MiB of one `PDE0`.
pub const fn wddm_leaf_entries(use_64k_pages: bool) -> usize {
    if use_64k_pages {
        32
    } else {
        512
    }
}

/// Alignment and size granule of a new allocation: 64 KiB for one that may live in VRAM and is at
/// least that big (VidMm maps it with 64 KiB pages only when both are multiples of 64 KiB), else 4 KiB.
pub const fn wddm_allocation_alignment(size: u64, may_use_vram: bool) -> u64 {
    if may_use_vram && size >= 0x1_0000 {
        0x1_0000
    } else {
        0x1000
    }
}

/// Encodes a GMMU Ver2 (Turing to Ada) 4 KiB leaf PTE with explicit 8-bit `kind` in bits 63:56
/// (`0x00 = PITCH`, `0x06 = GENERIC_MEMORY`).
pub fn encode_pte_v2_with_kind(p: Pte, kind: u8) -> Result<u64, Error> {
    encode_page_v2(p, K4, kind, TagLines::One)
}

/// Which line of the tag memory (bits 55:36 of a Ver2 page) a compressible page of video memory names. The two ways of
/// `kgmmuFieldSetKindCompTags` in NVIDIA's open kernel modules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TagLines {
    /// "Raw mode" (GA10x, AD10x): the card finds the line by itself, and each page names line 1.
    #[default]
    One,
    /// "One to one" (TU10x): 64 KiB of video memory have a line of their own, 1 + bits 35:16 of the physical address
    /// (`memmgrDetermineComptag_TU102`, `NV_MMU_PTE_COMPTAGLINE_BITS_FROM_SPA`). A page of 2 MiB names its first line.
    ByAddress,
}

impl TagLines {
    const fn of(self, address: u64) -> u64 {
        match self {
            Self::One => 1,
            Self::ByAddress => 1 + ((address >> 16) & 0xf_ffff),
        }
    }
}

/// Encodes a GMMU Ver2 page of 4 KiB, 64 KiB or 2 MiB with its kind. Ver2 has no access-counter bit, so it is ignored.
///
/// A page of video memory whose kind is compressible (8 to 14) names a line of the tag memory, see [`TagLines`].
pub fn encode_page_v2(p: Pte, page: u64, kind: u8, lines: TagLines) -> Result<u64, Error> {
    let p = Pte {
        access_counters_disabled: false,
        ..p
    };
    let base = encode_pte(Architecture::Ampere, p, page)?;
    let line = if matches!(kind, 8..=14) && p.aperture == Aperture::Video {
        lines.of(p.address)
    } else {
        0
    };
    // The last line of 64 GiB would not fit.
    if line >> 20 != 0 {
        return Err(Error::AddressWidth);
    }
    Ok((base & !(0xffu64 << 56)) | (line << 36) | (u64::from(kind) << 56))
}

/// Computes the 5-level Blackwell/Hopper (`Ver3`, 57-bit VA) page-table indices
/// `(pd4, pd3, pd2, pd1, pd0, pte_4k)` for `gpu_va`.
pub const fn v3_va_indices(gpu_va: u64) -> [u16; 6] {
    [
        ((gpu_va >> 56) & 0x1) as u16,   // PD4 (57-bit top bit)
        ((gpu_va >> 47) & 0x1ff) as u16, // PD3
        ((gpu_va >> 38) & 0x1ff) as u16, // PD2
        ((gpu_va >> 29) & 0x1ff) as u16, // PD1
        ((gpu_va >> 21) & 0xff) as u16,  // PD0 (2 MiB cover)
        ((gpu_va >> 12) & 0x1ff) as u16, // PTE (4 KiB leaf)
    ]
}

/// Issues a BAR0 GPU MMU TLB invalidation for a specific PDB (`pdb_pa == 0` invalidates all PDBs).
pub fn invalidate_tlb(mmio: &mut impl MmioAccess, pdb_pa: u64, aperture: Aperture) {
    if pdb_pa != 0 {
        let ap_bit = match aperture {
            Aperture::Video => 0u32,
            _ => 1u32 << 1,
        };
        let pdb_word = (((pdb_pa >> 12) as u32) << 4) | ap_bit;
        mmio.write32(NV_PFB_PRI_MMU_INVALIDATE_PDB, pdb_word);
        mmio.write32(
            NV_PFB_PRI_MMU_INVALIDATE,
            MMU_INVALIDATE_TRIGGER | MMU_INVALIDATE_ALL_VA,
        );
    } else {
        mmio.write32(
            NV_PFB_PRI_MMU_INVALIDATE,
            MMU_INVALIDATE_TRIGGER | MMU_INVALIDATE_ALL_VA | MMU_INVALIDATE_ALL_PDB,
        );
    }
}

/// Per-process `#![no_std]` GPU Virtual Address Space tracker (`VaSpace`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaSpace {
    pub in_use: bool,
    pub process_handle: u32,
    pub arch: Architecture,
    pub root_pdb_pa: u64,
    pub root_aperture: Aperture,
    pub next_va: u64,
    pub mapped_pages: u64,
    pub tlb_generation: u32,
}

impl VaSpace {
    pub const fn empty() -> Self {
        Self {
            in_use: false,
            process_handle: 0,
            arch: Architecture::Blackwell,
            root_pdb_pa: 0,
            root_aperture: Aperture::SystemCoherent,
            next_va: 0x0000_0001_0000_0000,
            mapped_pages: 0,
            tlb_generation: 0,
        }
    }

    pub const fn root_page_table_size(&self) -> u32 {
        match self.arch.capability().format {
            1 => 0x1000,
            2 => 0x1000,
            _ => 0x2000, // Ver3 57-bit root PDB (8 KiB)
        }
    }

    pub fn set_root_page_table(&mut self, pdb_pa: u64, aperture: Aperture) -> Result<(), Error> {
        if pdb_pa & 0xfff != 0 {
            return Err(Error::Alignment);
        }
        self.root_pdb_pa = pdb_pa;
        self.root_aperture = aperture;
        self.tlb_generation = self.tlb_generation.wrapping_add(1);
        Ok(())
    }

    /// Allocates a page-aligned GPU VA range and writes encoded PTEs into `pte_out` if provided.
    pub fn map_range(
        &mut self,
        phys_base: u64,
        num_pages: usize,
        page_size: u64,
        aperture: Aperture,
        pte_out: Option<&mut [u64]>,
    ) -> Result<u64, Error> {
        if num_pages == 0 || !page_size.is_power_of_two() {
            return Err(Error::InvalidRange);
        }
        let align = page_size.max(K4);
        let va = (self.next_va + align - 1) & !(align - 1);
        let span = (num_pages as u64)
            .checked_mul(page_size)
            .ok_or(Error::Overflow)?;
        if let Some(out) = pte_out {
            if out.len() < num_pages {
                return Err(Error::BufferTooSmall);
            }
            for (i, slot) in out.iter_mut().take(num_pages).enumerate() {
                let pa = phys_base
                    .checked_add((i as u64) * page_size)
                    .ok_or(Error::Overflow)?;
                *slot = encode_pte(
                    self.arch,
                    Pte {
                        address: pa,
                        aperture,
                        protection: Protection::ReadWriteAtomic,
                        cached: true,
                        access_counters_disabled: false,
                    },
                    page_size,
                )?;
            }
        }
        self.next_va = va.checked_add(span).ok_or(Error::Overflow)?;
        self.mapped_pages = self.mapped_pages.saturating_add(num_pages as u64);
        self.tlb_generation = self.tlb_generation.wrapping_add(1);
        Ok(va)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_entry_is_sparse_and_an_invalid_one_faults() {
        assert_eq!(wddm_unmapped_v2(0b11), 0x8);
        // The other bits (segment, page size, read only) do not count.
        assert_eq!(wddm_unmapped_v2(0x2_0000 | 0x20 | 0x8 | 0b11), 0x8);
        assert_eq!(wddm_unmapped_v2(0b00), 0);
        assert_eq!(wddm_unmapped_v2(0b10), 0);
        // A mapping that cannot be encoded must not turn into one that drops writes.
        assert_eq!(wddm_unmapped_v2(0b01), 0);
        assert_eq!(V2_SPARSE & 0b111, 0, "neither valid nor an aperture");
    }

    #[test]
    fn ver2_dual_pde0_big_half() {
        // Big table in VRAM: aperture 1, address >> 8 from bit 4; the small half is unchanged.
        let small = Some((0x1234_5000, Aperture::Video, false));
        let [lo, hi] =
            encode_dual_pde0_v2(Some((0x0abc_d000, Aperture::Video, false)), small).unwrap();
        assert_eq!(lo, (0x0abc_d000 >> 4) | (1 << 1));
        assert_eq!(
            hi,
            encode_pde_v2(0x1234_5000, Aperture::Video, false).unwrap()
        );
        // Coherent system memory, volatile.
        let sys = Some((0x4_b000_1000, Aperture::SystemCoherent, true));
        assert_eq!(
            encode_dual_pde0_v2(sys, None),
            Ok([(0x4_b000_1000 >> 4) | (2 << 1) | (1 << 3), V2_PDE_INVALID])
        );
        assert_eq!(encode_dual_pde0_v2(None, None), Ok([V2_PDE_INVALID; 2]));
        let odd = Some((0x80, Aperture::Video, false));
        assert_eq!(encode_dual_pde0_v2(odd, None), Err(Error::Alignment));
        let far = Some((1u64 << 37, Aperture::Video, false));
        assert_eq!(encode_dual_pde0_v2(far, None), Err(Error::AddressWidth));
    }

    #[test]
    fn wddm_64k_page_rules() {
        // Both leaf tables span the 2 MiB of one PDE0.
        assert_eq!(
            wddm_leaf_entries(true) << 16,
            wddm_leaf_entries(false) << 12
        );
        assert_eq!(wddm_allocation_alignment(0xffff, true), 0x1000);
        assert_eq!(wddm_allocation_alignment(0x1_0000, true), 0x1_0000);
        assert_eq!(wddm_allocation_alignment(0x1_0000, false), 0x1000);
    }

    #[test]
    fn v2_encoders_match_linux_pascal_layout() {
        // make_single_pde(0x1234_5000, sys) = (0x12345 << 8) | SYS_COH (2 << 1) | VOL (1 << 3)
        assert_eq!(
            encode_pde_v2(0x1234_5000, Aperture::SystemCoherent, true),
            Ok((0x12345 << 8) | (2 << 1) | (1 << 3))
        );
        assert_eq!(
            encode_pde_v2(0x2_f6a0_0000, Aperture::Video, false),
            Ok((0x2f6a00 << 8) | (1 << 1))
        );
        assert_eq!(
            encode_pde_v2(0x1234_5800, Aperture::Video, false),
            Err(Error::Alignment)
        );
        assert_eq!(
            encode_dual_pde0_v2(None, Some((0x4_b000_0000, Aperture::SystemCoherent, false))),
            Ok([V2_PDE_INVALID, (0x4b0000 << 8) | (2 << 1)])
        );
        // make_pte_4k_kind(pa, sys, ReadWriteAtomic, cached, 0x06): VALID | SYS_COH | addr | kind 0x06
        let p = Pte {
            address: 0x4_b39d_d000,
            aperture: Aperture::SystemCoherent,
            protection: Protection::ReadWriteAtomic,
            cached: true,
            access_counters_disabled: true,
        };
        assert_eq!(
            encode_pte_v2_with_kind(p, 6),
            Ok(1 | (2 << 1) | (0x4b39dd << 8) | (6u64 << 56))
        );
        // The page where shaders start other shaders: valid, writes and atomics allowed, no address.
        let launch = Pte {
            address: 0,
            aperture: Aperture::Video,
            protection: Protection::ReadWriteAtomic,
            cached: true,
            access_counters_disabled: false,
        };
        assert_eq!(encode_pte_v2_with_kind(launch, 0xf), Ok(V2_LAUNCH_PAGE));
        // VRAM, read-only, uncached: VOL (3), READ_ONLY (6), ATOMIC_DISABLE (7), kind PITCH 0
        let v = Pte {
            address: 0x2_0000_0000,
            aperture: Aperture::Video,
            protection: Protection::ReadOnly,
            cached: false,
            access_counters_disabled: false,
        };
        assert_eq!(
            encode_pte_v2_with_kind(v, 0),
            Ok(1 | (1 << 3) | (1 << 6) | (1 << 7) | (0x200000 << 8))
        );
        // A compressed depth buffer (S8Z24) in a page of 2 MiB: line 1 of the tag memory. Not for system memory.
        let z = Pte {
            protection: Protection::ReadWriteAtomic,
            cached: true,
            ..v
        };
        assert_eq!(
            encode_page_v2(z, M2, 0xc, TagLines::One),
            Ok(1 | (0x200000 << 8) | (1 << 36) | (0xc << 56))
        );
        // Turing: the line comes from the address, 8 GiB / 64 KiB + 1.
        assert_eq!(
            encode_page_v2(z, M2, 0xc, TagLines::ByAddress),
            Ok(1 | (0x200000 << 8) | (0x2_0001 << 36) | (0xc << 56))
        );
        let next = Pte {
            address: z.address + K64,
            ..z
        };
        assert_eq!(
            encode_page_v2(next, K64, 8, TagLines::ByAddress),
            Ok(1 | (0x200010 << 8) | (0x2_0002 << 36) | (8 << 56))
        );
        assert_eq!(
            encode_page_v2(z, K64, 3, TagLines::ByAddress),
            Ok(1 | (0x200000 << 8) | (3 << 56))
        );
        let host = Pte {
            aperture: Aperture::SystemCoherent,
            ..z
        };
        assert_eq!(
            encode_page_v2(host, K64, 8, TagLines::ByAddress),
            Ok(1 | (2 << 1) | (0x200000 << 8) | (8 << 56))
        );
    }

    #[test]
    fn gmmu_v1_v2_v3_pte_roundtrip_and_v3_vaspace_map() {
        for (arch, page) in [
            (Architecture::Maxwell, K4),
            (Architecture::Pascal, K64),
            (Architecture::Volta, M2),
            (Architecture::Blackwell, K4),
            (Architecture::Blackwell, M2),
        ] {
            let pte = Pte {
                address: 0x2000_0000,
                aperture: Aperture::Video,
                protection: Protection::ReadWriteAtomic,
                cached: true,
                access_counters_disabled: false,
            };
            let bits = encode_pte(arch, pte, page).unwrap();
            assert_eq!(decode_pte(arch, bits, page).unwrap(), pte);
        }

        let mut vas = VaSpace::empty();
        vas.in_use = true;
        vas.set_root_page_table(0x0010_0000, Aperture::SystemCoherent)
            .unwrap();
        assert_eq!(vas.root_page_table_size(), 0x2000);
        let mut ptes = [0u64; 4];
        let va = vas
            .map_range(0x0040_0000, 4, K4, Aperture::Video, Some(&mut ptes))
            .unwrap();
        assert_eq!(va, 0x0000_0001_0000_0000);
        assert_eq!(vas.mapped_pages, 4);
        for (i, &w) in ptes.iter().enumerate() {
            let decoded = decode_pte(Architecture::Blackwell, w, K4).unwrap();
            assert_eq!(decoded.address, 0x0040_0000 + (i as u64) * K4);
        }
        let idx = v3_va_indices(va);
        assert_eq!(idx[3], 8); // (1u64 << 32) >> 29 == 8
        let _ = encode_pde_v3(0x0020_0000, Aperture::Video, false).unwrap();
    }
}
