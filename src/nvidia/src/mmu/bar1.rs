//! BAR1 address space of a GB202 in a GSP client, as far as the CPU host
//! aperture needs it. 621.47 `nvlddmkm.sys`, preferred base 140000000h.
//!
//! The host RM owns this address space. 14065de30 creates it over
//! `[0, BAR1 size)`, 14065bfd0 writes its instance block and 140a384e0
//! binds it with two register writes; no RPC to GSP-RM is involved. The
//! WDDM layer then fills page-table entries through control `0080_1802`
//! (1404117b0), one run per call.

use super::{encode_dual_pde0_v3, encode_pde_v3, encode_pte_v3_with_kind, Aperture, Error, Pte};
use super::{Protection, K4};

/// 140a385bd..140a3863d: `NV_VIRTUAL_FUNCTION_PRIV` `+0F60h` takes the low
/// instance-block word and `+0F64h` the high address bits. The register
/// base is the one the miniport already uses for the L2 invalidate
/// (`00B8_0F10h`).
pub const BAR1_BLOCK_LOW: u32 = 0x00b8_0f60;
pub const BAR1_BLOCK_HIGH: u32 = 0x00b8_0f64;
/// 140a38692..140a38709 polls the low register until both bits clear.
pub const BAR1_BLOCK_BUSY: u32 = 3;
/// Mode bit of the low word, set whenever the kbus byte `+0BC1Bh` is zero.
const BLOCK_MODE_VIRTUAL: u32 = 0x200;

/// Instance-block words 14085efd0 and 140a4c6e0 write for this chip.
pub const INSTANCE_PDB_LO: usize = 0x200;
pub const INSTANCE_PDB_HI: usize = 0x204;
pub const INSTANCE_MAGIC: usize = 0x20c;
pub const INSTANCE_MAGIC_VALUE: u32 = 0xcafe_ca11;
pub const INSTANCE_BYTES: usize = 0x1000;

/// One PD1 entry: 512 MiB of BAR1, 256 dual PD0 entries, 8192 64 KiB pages.
pub const CHUNK_SHIFT: u32 = 29;
pub const CHUNK_BYTES: u64 = 1 << CHUNK_SHIFT;
pub const PD0_BYTES: usize = 256 * 16;
/// Thirty-two 64 KiB entries for each of the 256 PD0 slots of a chunk.
pub const BIG_TABLE_BYTES: usize = 256 * 32 * 8;
pub const BIG_PAGE: u64 = 0x1_0000;
/// One PD1 page spans 256 GiB.
pub const MAX_BYTES: u64 = 512 * CHUNK_BYTES;

fn target(aperture: Aperture) -> Result<u32, Error> {
    // 1403345b0 result 1 (video memory) -> 0, 4 -> 800h, 3 -> C00h.
    match aperture {
        Aperture::Video => Ok(0),
        Aperture::SystemCoherent => Ok(0x800),
        Aperture::SystemNonCoherent => Ok(0xc00),
        Aperture::Peer(_) => Err(Error::InvalidAperture),
    }
}

/// Values for `BAR1_BLOCK_LOW` and `BAR1_BLOCK_HIGH`.
pub fn bind_words(instance_pa: u64, aperture: Aperture) -> Result<(u32, u32), Error> {
    if instance_pa & 0xfff != 0 {
        return Err(Error::Alignment);
    }
    Ok((
        (instance_pa as u32 & 0xffff_f000) | target(aperture)? | BLOCK_MODE_VIRTUAL,
        (instance_pa >> 32) as u32,
    ))
}

/// The page-directory word at `+200h`, 14085efd0: address, bit 11 for the
/// 64 KiB big page, volatile bit 2 and the two target bits. Bit 10 is the
/// version-2 format flag, which the format this chip uses leaves clear.
pub fn instance_pdb_lo(pdb_pa: u64, aperture: Aperture, volatile: bool) -> Result<u32, Error> {
    if pdb_pa & 0xfff != 0 {
        return Err(Error::Alignment);
    }
    let target = match aperture {
        Aperture::Video => 0u32,
        Aperture::SystemCoherent => 2,
        Aperture::SystemNonCoherent => 3,
        Aperture::Peer(_) => return Err(Error::InvalidAperture),
    };
    Ok((pdb_pa as u32 & 0xffff_f000) | 0x800 | (u32::from(volatile) << 2) | target)
}

/// Where a 64 KiB page of the address space lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// PD1 index.
    pub chunk: usize,
    /// Entry within the chunk's big-page table.
    pub entry: usize,
}

pub const fn slot(va: u64) -> Option<Slot> {
    if va >= MAX_BYTES || va & (BIG_PAGE - 1) != 0 {
        return None;
    }
    Some(Slot {
        chunk: (va >> CHUNK_SHIFT) as usize,
        entry: ((va & (CHUNK_BYTES - 1)) >> 16) as usize,
    })
}

/// Dual PD0 entry `index` of a chunk whose big-page table starts at
/// `big_table_pa`. The 4 KiB half stays invalid.
pub fn pd0_entry(big_table_pa: u64, index: usize, aperture: Aperture) -> Result<[u64; 2], Error> {
    if index >= 256 {
        return Err(Error::Alignment);
    }
    encode_dual_pde0_v3(
        Some((big_table_pa + index as u64 * 256, aperture, true)),
        None,
    )
}

pub fn directory_entry(child_pa: u64, aperture: Aperture) -> Result<u64, Error> {
    encode_pde_v3(child_pa, aperture, true)
}

/// Entry for one 64 KiB page of video memory at framebuffer offset `fb`.
/// 14066a3f0 with flags `10003h`: valid, video memory, read-write, not
/// privileged, default cache attribute.
pub fn video_entry(fb: u64, kind: u8) -> Result<u64, Error> {
    if fb & (BIG_PAGE - 1) != 0 {
        return Err(Error::Alignment);
    }
    let _ = K4;
    encode_pte_v3_with_kind(
        Pte {
            address: fb,
            aperture: Aperture::Video,
            protection: Protection::ReadWrite,
            cached: true,
            access_counters_disabled: false,
        },
        kind,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_words_carry_address_target_and_mode() {
        assert_eq!(
            bind_words(0x1_2345_6000, Aperture::SystemCoherent),
            Ok((0x2345_6a00, 1))
        );
        assert_eq!(bind_words(0x7000, Aperture::Video), Ok((0x7200, 0)));
        assert_eq!(
            bind_words(0x7000, Aperture::SystemNonCoherent),
            Ok((0x7e00, 0))
        );
        assert_eq!(bind_words(0x7004, Aperture::Video), Err(Error::Alignment));
    }

    #[test]
    fn instance_word_sets_big_page_volatile_and_target() {
        assert_eq!(
            instance_pdb_lo(0xabcd_e000, Aperture::SystemCoherent, true),
            Ok(0xabcd_e806)
        );
        assert_eq!(instance_pdb_lo(0x3000, Aperture::Video, false), Ok(0x3800));
    }

    #[test]
    fn slots_cover_one_pd1_entry_per_chunk() {
        assert_eq!(slot(0), Some(Slot { chunk: 0, entry: 0 }));
        assert_eq!(
            slot(CHUNK_BYTES - BIG_PAGE),
            Some(Slot {
                chunk: 0,
                entry: 8191
            })
        );
        assert_eq!(
            slot(3 * CHUNK_BYTES + 5 * BIG_PAGE),
            Some(Slot { chunk: 3, entry: 5 })
        );
        assert_eq!(slot(0x1000), None);
        assert_eq!(slot(MAX_BYTES), None);
        assert_eq!(BIG_TABLE_BYTES, 8192 * 8);
    }

    #[test]
    fn pd0_points_each_two_megabytes_at_its_own_table_slice() {
        let e = pd0_entry(0x10_0000, 3, Aperture::SystemCoherent).unwrap();
        assert_eq!(e[0] & 0x000f_ffff_ffff_ff00, 0x10_0300);
        assert_eq!(e[1], crate::mmu::V3_PDE_INVALID);
        assert!(pd0_entry(0x10_0000, 256, Aperture::SystemCoherent).is_err());
    }

    #[test]
    fn video_entry_is_a_valid_video_memory_leaf() {
        let e = video_entry(0x7_8c00_0000, 6).unwrap();
        let plain = encode_pte_v3_with_kind(
            Pte {
                address: 0x7_8c00_0000,
                aperture: Aperture::Video,
                protection: Protection::ReadWrite,
                cached: true,
                access_counters_disabled: false,
            },
            6,
        )
        .unwrap();
        assert_eq!(e, plain);
        assert_eq!(e & 1, 1);
        assert!(video_entry(0x1000, 6).is_err());
    }
}
