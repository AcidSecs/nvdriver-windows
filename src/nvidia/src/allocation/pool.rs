//! Which pages of a memory pool are compressed.

use core::sync::atomic::{AtomicU64, Ordering};

const WORDS: usize = 8;

/// The state of each 64 KiB page of a memory pool ([`PteKinds::pool`](super::kinds::PteKinds)), as 621.47 keeps it in two bitmaps
/// (1419b23b0).
///
/// Vulkan has images of any sort in the same pool, compressed ones and others, and says which with the mapping: a protection with
/// bit 4 decides about its pages, and bits 2 and 3 are 0 for an image that is not compressed (10000011h, and 10000015h for one that
/// is). A mapping without bit 4 is one more view of the pages. It decides only about those that no mapping has decided about yet.
/// A page that is compressed stays so.
///
/// All views of a page need the same answer. A plain view of compressed memory reads the compressed bytes, and a compressed view of
/// plain memory believes tags that nobody has kept up to date.
#[derive(Debug, Default)]
pub struct PoolPages {
    known: [AtomicU64; WORDS],
    packed: [AtomicU64; WORDS],
}

impl PoolPages {
    /// 32 MiB, the biggest pool that the driver gives to the library. Pages behind that are not compressed.
    pub const COUNT: usize = 64 * WORDS;

    /// The page behind entry `entry` of an update, and how many pages of 64 KiB the entry has. `offset` is where the update starts in
    /// the allocation. Windows leaves any number there in updates that are for no allocation.
    pub fn of_entry(offset: u64, entry: usize, bytes: u64) -> (usize, usize) {
        let at = offset.wrapping_add((entry as u64).wrapping_mul(bytes));
        ((at >> 16) as usize, (bytes >> 16).max(1) as usize)
    }

    /// A program maps `count` pages from `first` on. Returns whether the first one may have a compressible kind, and the others of
    /// a 2 MiB page with it.
    pub fn map(&self, first: usize, count: usize, protection: u64) -> bool {
        let tag = (protection as u32) >> 28;
        let packed = match tag {
            _ if protection & 1 == 0 => None,
            0 => Some((protection >> 8) as u8 >= 8),
            1 => Some(protection & 0xc != 0),
            _ => None,
        };
        if let Some(packed) = packed {
            let decides = tag == 1 && protection & 0x10 != 0;
            for page in first..first.saturating_add(count).min(Self::COUNT) {
                self.set(page, packed, decides);
            }
        }
        self.may_be_packed(first)
    }

    fn set(&self, page: usize, packed: bool, decides: bool) {
        let (word, bit) = (page / 64, 1 << (page % 64));
        let known = self.known[word].load(Ordering::Acquire) & bit != 0;
        if packed && (decides || !known) {
            self.packed[word].fetch_or(bit, Ordering::AcqRel);
        }
        self.known[word].fetch_or(bit, Ordering::AcqRel);
    }

    /// The first mapping of a page may name nothing (a protection of 0). Then its kind is that of the allocation.
    fn may_be_packed(&self, page: usize) -> bool {
        let (word, bit) = (page / 64, 1u64 << (page % 64));
        self.known.get(word).is_some_and(|known| {
            known.load(Ordering::Acquire) & bit == 0
                || self.packed[word].load(Ordering::Acquire) & bit != 0
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: u64 = 0x1000_0011;
    const PACKED: u64 = 0x1000_0015;
    /// The second view of a depth buffer, on an RTX 4060.
    const VIEW: u64 = 0x1000_0009;

    #[test]
    fn a_pool_has_images_of_both_sorts() {
        let pool = PoolPages::default();
        // The library maps the whole pool first, and then each image once more.
        assert!(!pool.map(0, 512, PLAIN));
        assert!(pool.map(16, 32, PACKED));
        assert!((0..512).all(|page| pool.map(page, 1, VIEW) == (16..48).contains(&page)));
        // Compressed memory stays compressed.
        assert!(pool.map(16, 1, PLAIN));
        assert!(!pool.map(48, 1, PLAIN));
    }

    #[test]
    fn the_first_mapping_always_decides() {
        let pool = PoolPages::default();
        assert!(pool.map(3, 1, 0) && pool.map(3, 1, 0x2000_0301));
        assert!(pool.map(3, 1, VIEW) && pool.map(4, 1, 0x0801));
        assert!(!pool.map(5, 1, 0x0601) && !pool.map(5, 1, VIEW));
        assert!(!pool.map(6, 1, 0x1000_0001) && !pool.map(6, 1, VIEW));
    }

    #[test]
    fn an_update_for_no_allocation_starts_anywhere() {
        assert_eq!(PoolPages::of_entry(0x20_0000, 3, 0x1_0000), (35, 1));
        assert_eq!(PoolPages::of_entry(0x20_0000, 1, 0x20_0000), (64, 32));
        assert_eq!(PoolPages::of_entry(0x1_0000, 17, 0x1000), (2, 1));
        let pool = PoolPages::default();
        for offset in [u64::MAX, u64::MAX - 0xffff, 1 << 63] {
            for bytes in [0x1000, 0x1_0000, 0x20_0000] {
                for entry in [0, 1, 511, usize::MAX] {
                    let (first, count) = PoolPages::of_entry(offset, entry, bytes);
                    pool.map(first, count, PACKED);
                }
            }
        }
    }

    #[test]
    fn a_page_of_two_mebibytes_has_one_answer() {
        let pool = PoolPages::default();
        assert!(pool.map(32, 32, PACKED));
        assert!((32..64).all(|page| pool.map(page, 1, VIEW)));
        // Nothing is known about pages that are not in the bitmaps.
        assert!(!pool.map(PoolPages::COUNT, 32, PACKED) && !pool.map(usize::MAX, 2, PACKED));
        assert!(pool.map(PoolPages::COUNT - 1, 32, PACKED));
    }
}
