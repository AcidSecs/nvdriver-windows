//! Jobs whose entries stand in memory of the GPU.

use super::{GpEntry, JOB_LISTS};

/// `count` entries from `address` on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryList {
    pub address: u64,
    pub count: u32,
}

/// The lists of a job that does not bring its entries in its private data (Direct3D, Vulkan, OpenGL).
///
/// 621.47: `[18h]` entries from `[20h]` on are for the channel of the context. `[274h]` says how many lists the table behind it
/// has, that of the context included: list `n` has its number of entries at `27ch + 8n` and its start at `280h + 8n`, in bytes
/// from `[20h]`. A graphics queue of Vulkan has the work of its compute child in list 1. A compute queue of Direct3D 12 leaves the
/// first list empty: the first such queue of a device has its work in list 2, the next one in list 3 and so on.
///
/// Up to 32 entries from `170h` on, `[270h]` is the number of the last one, come behind the list of the context when the job is
/// one of a copy or compute queue. They release the fences of the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobInMemory {
    /// One for each channel of the group, that of the context first.
    pub lists: [MemoryList; JOB_LISTS],
    /// Lists and entries that the data names, but that have no place here.
    pub left: u32,
}

impl JobInMemory {
    pub const NONE: Self = Self {
        lists: [MemoryList {
            address: 0,
            count: 0,
        }; JOB_LISTS],
        left: 0,
    };

    /// Reads the data of a job into `self`, that is [`Self::NONE`]. `table`: the data has one. `queue`: the job comes from a copy or
    /// compute queue. Puts the entries behind the lists into `ends` and returns their number.
    #[inline(never)]
    pub fn read(&mut self, data: &[u8], table: bool, queue: bool, ends: &mut [u64]) -> usize {
        let word = |at: usize| {
            data.get(at..at + 4)
                .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let long = |at: usize| u64::from(word(at)) | u64::from(word(at + 4)) << 32;
        let base = long(0x20);
        if base == 0 {
            return 0;
        }
        self.lists[0] = MemoryList {
            address: base,
            count: word(0x18),
        };
        let lists = if table { word(0x274).min(64) } else { 0 };
        for n in 1..lists as usize {
            let list = MemoryList {
                address: base.wrapping_add(u64::from(word(0x280 + 8 * n))),
                count: word(0x27c + 8 * n),
            };
            if list.count == 0 {
                continue;
            }
            if n < JOB_LISTS {
                self.lists[n] = list;
            } else if self.lists[0].count == 0 {
                // The queue of a list without a channel uses that of the context.
                self.lists[0] = list;
            } else {
                self.left += 1;
            }
        }
        let more = if table { word(0x270).min(31) } else { 0 };
        let mut n = 0;
        for i in 0..=more as usize {
            let entry = long(0x170 + 8 * i);
            if GpEntry(entry).words() == 0 {
                continue;
            }
            if queue && n < ends.len() {
                ends[n] = entry;
                n += 1;
            } else if queue || word(0x28) & 2 != 0 {
                self.left += 1;
            }
        }
        n
    }

    /// Entries in the lists, by channel.
    pub fn counts(&self) -> [u32; JOB_LISTS] {
        self.lists.map(|list| list.count)
    }

    pub fn is_empty(&self) -> bool {
        self.counts() == [0; JOB_LISTS]
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Entries that release a fence, 32 bytes each.
    const END: u64 = 0x2003_00a0_0100;

    fn read(words: &[(usize, u64)], queue: bool) -> (JobInMemory, Vec<u64>) {
        let mut data = [0u8; 0x354];
        for &(at, value) in words {
            data[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        let mut ends = [0; 4];
        let mut job = JobInMemory::NONE;
        let n = job.read(&data, true, queue, &mut ends);
        (job, Vec::from(&ends[..n]))
    }

    /// A pair of the table: a count and a start.
    const fn pair(count: u32, start: u32) -> u64 {
        count as u64 | (start as u64) << 32
    }

    fn lists(of: &[(usize, u64, u32)]) -> [MemoryList; JOB_LISTS] {
        let mut lists = JobInMemory::NONE.lists;
        for &(n, address, count) in of {
            lists[n] = MemoryList { address, count };
        }
        lists
    }

    /// The job at which Direct3D 11 hung on an RTX 4060: 259 entries, with room for 256.
    #[test]
    fn a_list_can_be_long() {
        let (job, ends) = read(&[(0x18, 0x103), (0x20, 0x043c_1000)], false);
        assert_eq!(job.lists, lists(&[(0, 0x043c_1000, 0x103)]));
        assert_eq!((ends, job.left), (Vec::new(), 0));
    }

    #[test]
    fn a_compute_queue_has_a_list_of_its_own() {
        let queue = |n: usize| {
            let words = [
                (0x20, 0x0684_0000),
                (0x170, END),
                (0x270, pair(0, n as u32 + 1)),
                (0x27c + 8 * n, pair(300, 0x800)),
            ];
            read(&words, true)
        };
        // The second queue of a device, and one that is behind the last channel of a group.
        let (job, ends) = queue(3);
        assert_eq!(
            job.lists,
            lists(&[(0, 0x0684_0000, 0), (3, 0x0684_0800, 300)])
        );
        assert_eq!((ends.as_slice(), job.left), (&[END][..], 0));
        assert_eq!(queue(9).0.lists, lists(&[(0, 0x0684_0800, 300)]));
    }

    #[test]
    fn a_graphics_queue_has_a_compute_child() {
        let words = [
            (0x18, 2),
            (0x20, 0x0684_0000),
            (0x170, END),
            (0x178, END + 32),
            (0x270, pair(1, 2)),
            (0x284, pair(12, 0x40)),
        ];
        let both = lists(&[(0, 0x0684_0000, 2), (1, 0x0684_0040, 12)]);
        let (job, ends) = read(&words, true);
        assert_eq!((job.lists, job.left), (both, 0));
        assert_eq!(ends, [END, END + 32]);
        // Only the work of the child.
        let (job, _) = read(&words[1..], true);
        assert_eq!(job.counts(), [0, 12, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn what_has_no_place_is_counted() {
        let words = [
            (0x18, 2),
            (0x20, 0x0684_0000),
            (0x28, 2),
            (0x170, END),
            (0x178, END),
            (0x180, END),
            (0x188, END),
            (0x190, END),
            (0x270, pair(5, 11)),
            (0x2bc, pair(7, 0)),
            (0x2cc, pair(1, 0)),
        ];
        let (job, ends) = read(&words, true);
        assert_eq!((job.left, ends.len()), (1 + 2, 4));
        let (job, ends) = read(&words, false);
        assert_eq!((job.left, ends.len()), (5 + 2, 0));
    }

    #[test]
    fn data_without_an_address_or_a_table() {
        assert_eq!(read(&[(0x18, 2), (0x284, 5)], true).0, JobInMemory::NONE);
        let mut data = [0u8; 0x354];
        (data[0x18], data[0x22], data[0x274], data[0x284]) = (9, 1, 2, 5);
        for data in [&data[..], &data[..0x28]] {
            let mut job = JobInMemory::NONE;
            let n = job.read(data, false, true, &mut [0; 4]);
            assert_eq!((job.lists, n), (lists(&[(0, 0x1_0000, 9)]), 0));
        }
        assert!(JobInMemory::NONE.is_empty());
    }
}
