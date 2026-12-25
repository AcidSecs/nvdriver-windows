//! Shows GSP-RM pages of the system memory as one memory object.
//!
//! `rpc_alloc_memory_v30_0A` of NVIDIA's open kernel modules 620.85.02. `nv_rs_core` writes the shorter form of 580 at the
//! revision this repository uses.

/// `NV01_MEMORY_LIST_SYSTEM`. GSP-RM does not take `NV01_MEMORY_SYSTEM` (3eh).
const CLASS: u32 = 0x81;
/// `NVOS02_FLAGS`: `PHYSICALITY_NONCONTIGUOUS`, `REGISTER_MEMDESC_TO_PHYS_RM_TRUE`, `MAPPING_NO_MAP`. Zero in the other fields is
/// system memory, uncached.
const FLAGS: u32 = 1 << 4 | 1 << 27 | 1 << 30;
const PAGE: u64 = 0x1000;
/// The numbers of the pages follow here.
const HEADER: usize = 0x40;

/// Bytes of the message. `None` for more pages (256 MiB) than it can count.
pub fn message_bytes(pages: usize) -> Option<usize> {
    u16::try_from(pages).ok().map(|_| HEADER + pages * 8)
}

/// Writes the message for an object `memory` below `client` and `device`. `address` gives the address of each page. `out` is
/// zeroed and has [`message_bytes`] bytes for that many pages.
pub fn write(
    out: &mut [u8],
    (client, device, memory): (u32, u32, u32),
    address: impl Fn(usize) -> u64,
) {
    let (header, list) = out.split_at_mut(HEADER);
    let pages = list.len() / 8;
    let mut word = |at: usize, value: u32| header[at..at + 4].copy_from_slice(&value.to_le_bytes());
    word(0x00, client);
    word(0x04, device);
    word(0x08, memory);
    word(0x0c, CLASS);
    word(0x10, FLAGS);
    let length = pages as u64 * PAGE;
    word(0x20, length as u32);
    word(0x24, (length >> 32) as u32);
    word(0x28, pages as u32);
    word(0x2c, PAGE as u32);
    // No NUMA node.
    word(0x30, u32::MAX);
    // `pte_desc`: the kind of the list is 0, and its length is in the upper half.
    word(0x38, (pages as u32) << 16);
    for (page, slot) in list.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        *slot = (address(page) >> 12).to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_pages() {
        let mut out = [0u8; HEADER + 16];
        assert_eq!(message_bytes(2), Some(out.len()));
        write(&mut out, (0xc1, 0xde, 0x51), |page| {
            0x1_2345_6000 + page as u64 * 0x10_0000
        });
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!([0, 4, 8, 12].map(word), [0xc1, 0xde, 0x51, 0x81]);
        assert_eq!(word(0x10), 0x4800_0010);
        assert_eq!(
            [0x14, 0x18, 0x20, 0x24, 0x28, 0x2c, 0x30, 0x34].map(word),
            [0, 0, 0x2000, 0, 2, 0x1000, u32::MAX, 0]
        );
        assert_eq!([0x38, 0x3c].map(word), [2 << 16, 0]);
        assert_eq!(
            [0x40, 0x44, 0x48, 0x4c].map(word),
            [0x12_3456, 0, 0x12_3556, 0]
        );
    }

    #[test]
    fn the_list_is_not_too_long() {
        assert_eq!(message_bytes(0xffff), Some(HEADER + 0xffff * 8));
        assert_eq!(message_bytes(0x1_0000), None);
    }
}
