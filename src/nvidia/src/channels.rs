//! Pure `#![no_std]`, `#![forbid(unsafe_code)]` GPFIFO descriptor and pushbuffer method codecs.
//!
//! Ported from `nvdriver/src/nvidia/src/channels.rs` (Maxwell -> Hopper/Blackwell).

mod answer;
pub mod hw_queue;
mod in_memory;
pub mod next_ring;
mod ring;

pub use answer::ChannelAnswer;
pub use in_memory::{JobInMemory, MemoryList};
pub use ring::RingUse;

use crate::gpu::chip_arch::ArchFamily;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFormat {
    MaxwellKernel,
    Turing,
    Hopper { segment_base: u64 },
}

impl HostFormat {
    pub const fn for_family(family: ArchFamily, segment_base: u64) -> Self {
        match family {
            ArchFamily::Maxwell1
            | ArchFamily::Maxwell2
            | ArchFamily::Pascal
            | ArchFamily::Volta => Self::MaxwellKernel,
            ArchFamily::Turing | ArchFamily::Ampere | ArchFamily::Ada => Self::Turing,
            ArchFamily::Hopper
            | ArchFamily::Blackwell1
            | ArchFamily::Blackwell2
            | ArchFamily::Rubin => Self::Hopper { segment_base },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodeError {
    Unaligned,
    Empty,
    LengthOverflow,
    AddressOverflow,
    SegmentMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct GpEntry(pub u64);

impl GpEntry {
    pub const NOP: Self = Self(0);

    /// `SET_PB_SEGMENT_EXTENDED_BASE` (`clc86f.h`): no pushbuffer, only the upper address bits of the entries after
    /// it. The CUDA and video libraries send it on every board, but only Hopper and later know it. Older host engines
    /// stop the channel (Xid 32), so stock leaves it out for them.
    pub const fn sets_segment_base(self) -> bool {
        let control = (self.0 >> 32) as u32;
        control & 0x7fff_fc00 == 0 && control & 0xff == 4
    }

    pub fn encode(
        format: HostFormat,
        address: u64,
        bytes: u32,
        wait: bool,
    ) -> Result<Self, EncodeError> {
        if address & 3 != 0 || bytes & 3 != 0 {
            return Err(EncodeError::Unaligned);
        }
        if bytes == 0 {
            return Err(EncodeError::Empty);
        }
        if bytes >> 2 > 0x1f_ffff {
            return Err(EncodeError::LengthOverflow);
        }
        let end = address
            .checked_add(u64::from(bytes) - 1)
            .ok_or(EncodeError::AddressOverflow)?;
        let low_mask = (1u64 << 40) - 1;
        match format {
            HostFormat::Hopper { segment_base } => {
                if segment_base & low_mask != 0
                    || address & !low_mask != segment_base
                    || end & !low_mask != segment_base
                {
                    return Err(EncodeError::SegmentMismatch);
                }
            }
            _ if end > low_mask => return Err(EncodeError::AddressOverflow),
            _ => {}
        }
        let low = (address as u32) & !3;
        let high = ((address >> 32) as u32 & 0xff)
            | ((bytes >> 2) << 10)
            | if matches!(format, HostFormat::MaxwellKernel) {
                1 << 8
            } else {
                0
            }
            | if wait { 1 << 31 } else { 0 };
        Ok(Self(u64::from(low) | (u64::from(high) << 32)))
    }

    pub const fn to_le_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }

    /// Length of its pushbuffer in words of 32 bits. 0: it is no work.
    pub const fn words(self) -> u32 {
        (self.0 >> 42) as u32 & 0x1f_ffff
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodMode {
    Increment,
    NonIncrement,
    IncrementOnce,
}

/// Encodes a counted pushbuffer method header. Method offsets are byte offsets.
pub fn method_header(
    mode: MethodMode,
    method: u32,
    subchannel: u8,
    count: u16,
) -> Result<u32, EncodeError> {
    if method & 3 != 0 {
        return Err(EncodeError::Unaligned);
    }
    if method >> 2 > 0xfff || subchannel > 7 {
        return Err(EncodeError::AddressOverflow);
    }
    if count == 0 {
        return Err(EncodeError::Empty);
    }
    if count > 0x1fff {
        return Err(EncodeError::LengthOverflow);
    }
    let opcode = match mode {
        MethodMode::Increment => 1,
        MethodMode::NonIncrement => 3,
        MethodMode::IncrementOnce => 5,
    };
    Ok((opcode << 29) | (u32::from(count) << 16) | (u32::from(subchannel) << 13) | (method >> 2))
}

/// The channel of a context and the seven others of its group.
pub const JOB_LISTS: usize = 8;

/// How many channels a context wants next to its own, from the private data of `DxgkDdiCreateContext`.
///
/// From 30h on there are two words for each of them, the number of its entries and its flags, and one without entries ends the
/// list. nvcuda64.dll 621.47 wants seven in the context that runs its streams. Vulkan, OpenGL and Direct3D want none, and neither
/// do the copy contexts of CUDA. Each channel costs GSP-RM a millisecond and more when a program starts, and again when it ends.
pub fn other_channels(data: &[u8]) -> u8 {
    (1..JOB_LISTS as u8)
        .take_while(|&n| {
            let at = 0x28 + 8 * usize::from(n);
            data.get(at..at + 4).is_some_and(|count| count != [0; 4])
        })
        .count() as u8
}

/// What a context wants of its channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelWish {
    /// Channels next to its own, see [`other_channels`].
    pub others: u8,
    /// Its compute shaders may be stopped at any instruction and go on later, so that other programs get their turn meanwhile.
    pub interruptible: bool,
    /// The number the library gave the context, 0 when it gave none.
    pub id: u32,
    /// The number of the context whose channel group this one goes into, 0 for a group of its own.
    ///
    /// The card runs the jobs of two channels next to each other only when they are in one group. Groups take turns.
    pub joins: u32,
    /// Its jobs come through hardware queues: its group gets a channel for each of them, see [`hw_queue`]. The object of GSP-RM
    /// that the group becomes, 0 for a context without such queues. Programs hear it before the group exists.
    pub queue_group: u32,
    /// It draws the GDI commands of Windows: one more than its number for [`crate::gdi::descriptors`], else 0.
    pub gdi: u32,
}

impl ChannelWish {
    /// From the private data of `DxgkDdiCreateContext`. Bit 21 of 14h in a context of kind 5 asks 621.47 for compute instruction
    /// level preemption (`141910530`). nvcuda64.dll sets it for its streams.
    ///
    /// 20h is the number of the context (`141910530`). Bits 5 to 7 of 14h are its part in a group: 2 to 4 for one that joins the
    /// group of the context whose number is at d54h (`1419901f0`). Vulkan does that with its compute queue.
    pub fn read(data: &[u8]) -> Self {
        let word = |at: usize| match data.get(at..at + 4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            None => 0,
        };
        Self {
            others: other_channels(data),
            interruptible: word(0x10) == 5 && word(0x14) & 1 << 21 != 0,
            id: word(0x20),
            joins: match word(0x14) >> 5 & 7 {
                2..=4 => word(0xd54),
                _ => 0,
            },
            queue_group: 0,
            gdi: 0,
        }
    }
}

/// The entries of a job that brings them in its private data (CUDA), by channel.
///
/// nvcuda64.dll 621.47, entries from 354h on: `[18h]` of them are for the channel of the context. `[178h]` is the number of other
/// channels (7), and from 17ch on each of them has two numbers: how many entries, and where they start, in bytes from the first
/// entry of the job. The lists run at the same time, and one of them may wait for another one: OptiX builds in a list of its own
/// while the channel of the context waits for the end of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobLists {
    /// Entries per channel, that of the context first. They stand one list behind the other.
    pub counts: [u8; JOB_LISTS],
    /// The data names entries that are not in it, or that have no room.
    pub lost: bool,
}

impl JobLists {
    /// Where the entries start in data that names lists.
    pub const NAMED: usize = 0x354;

    /// Puts the entries of a job into `out`. `old_host` leaves out what only Hopper and later know
    /// ([`GpEntry::sets_segment_base`]).
    pub fn read(data: &[u8], first: usize, old_host: bool, out: &mut [u64]) -> Self {
        let word = |at: usize| match data.get(at..at + 4) {
            Some(b) => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize,
            None => 0,
        };
        let there = data.len().saturating_sub(first) / 8;
        let named = first == Self::NAMED;
        let others = if named {
            word(0x178).min(JOB_LISTS - 1)
        } else {
            0
        };
        let mut lists = Self::default();
        let mut n = 0usize;
        for list in 0..=others {
            let (count, start) = match list {
                0 if named => (word(0x18), 0),
                0 => (there, 0),
                _ => (word(0x174 + 8 * list), word(0x178 + 8 * list) / 8),
            };
            for i in 0..count {
                let at = start + i;
                if at >= there {
                    lists.lost = true;
                    break;
                }
                let at = first + 8 * at;
                let entry = GpEntry(word(at) as u64 | (word(at + 4) as u64) << 32);
                if entry == GpEntry::NOP || (old_host && entry.sets_segment_base()) {
                    continue;
                }
                if n >= out.len().min(255) {
                    lists.lost = true;
                    break;
                }
                out[n] = entry.0;
                n += 1;
                lists.counts[list] += 1;
            }
        }
        lists
    }

    /// Number of entries in all lists.
    pub fn total(&self) -> usize {
        self.counts.iter().map(|&n| usize::from(n)).sum()
    }

    /// The list of entry `index`.
    pub fn list_of(counts: &[u8; JOB_LISTS], index: usize) -> usize {
        let mut end = 0;
        for (list, &n) in counts.iter().enumerate() {
            end += usize::from(n);
            if index < end {
                return list;
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// Private data of a job as nvcuda64.dll 621.47 wrote it on an RTX 4060: words that are not 0, and the entries.
    fn job(words: &[(usize, u32)], entries: &[u64]) -> ([u8; 0x400], usize) {
        let mut data = [0u8; 0x400];
        for &(at, value) in words {
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut end = JobLists::NAMED;
        for entry in entries {
            data[end..end + 8].copy_from_slice(&entry.to_le_bytes());
            end += 8;
        }
        (data, end)
    }

    fn read(job: &([u8; 0x400], usize), old_host: bool, out: &mut [u64]) -> JobLists {
        JobLists::read(&job.0[..job.1], JobLists::NAMED, old_host, out)
    }

    /// OptiX builds a structure: the channel of the context copies the triangle and waits for value 3 of a semaphore. The build
    /// is in a stream. Its list waits, builds (value 2) and then writes the 3.
    const BUILD: [u64; 4] = [
        0x8803_007c_2834,
        0x1803_00a0_035c,
        0x32_f803_03c0_0100,
        0x3803_00a0_0374,
    ];
    const BUILD_WORDS: [(usize, u32); 14] = [
        (0x00, 0x4e56_4441),
        (0x04, 0x1_0004),
        (0x0c, 0x354),
        (0x18, 1),
        (0x178, 7),
        (0x17c, 3),
        (0x180, 8),
        (0x188, 0x20),
        (0x190, 0x20),
        (0x198, 0x20),
        (0x1a0, 0x20),
        (0x1a8, 0x20),
        (0x1b0, 0x20),
        (0x1b8, 0),
    ];

    /// Private data of a context: words that are not 0, as 621.47 wrote them on the PRO 4000.
    fn context(words: &[(usize, u32)]) -> u8 {
        let mut data = [0u8; 0xdf5];
        for &(at, value) in words {
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let wish = ChannelWish::read(&data);
        assert_eq!(wish.others, other_channels(&data));
        // Only the context with the streams of CUDA wants that.
        assert_eq!(wish.interruptible, wish.others == 7);
        wish.others
    }

    #[test]
    fn a_context_names_the_group_it_joins() {
        let read = |part: u32| {
            let mut data = [0u8; 0xdf5];
            for (at, value) in [(0x14, part << 5 | 0x100), (0x20, 7), (0xd54, 5)] {
                data[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
            }
            let wish = ChannelWish::read(&data);
            (wish.id, wish.joins)
        };
        for part in 0..8 {
            let joins = if (2..=4).contains(&part) { 5 } else { 0 };
            assert_eq!(read(part), (7, joins));
        }
        // Data that ends before the number.
        let mut short = [0u8; 0x354];
        short[0x14] = 2 << 5;
        assert_eq!(ChannelWish::read(&short).joins, 0);
    }

    #[test]
    fn only_the_streams_of_cuda_want_other_channels() {
        let head = [(0x00, 0x4e56_4441), (0x04, 0x1_0004), (0x08, 0xdf5)];
        let mut streams = Vec::from(head);
        streams.extend([
            (0x0c, 0x4e56_2a2a),
            (0x10, 5),
            (0x14, 0x420_400c),
            (0x1c, 0x400),
        ]);
        streams.push((0x20, 0xc001));
        for n in 0..7 {
            streams.extend([(0x30 + 8 * n, 0x400), (0x34 + 8 * n, 0x100_ff00)]);
        }
        assert_eq!(context(&streams), 7);
        let mut two = head.to_vec();
        two.extend([(0x30, 0x400), (0x38, 0x400), (0x48, 0x400)]);
        assert_eq!(context(&two), 2);
        // The other contexts of CUDA, those of Vulkan, and those of Direct3D (128h is a word of its own).
        assert_eq!(
            context(&[(0x0c, 0x4e56_2a2a), (0x10, 5), (0x1c, 0x400), (0x128, 0x0c)]),
            0
        );
        assert_eq!(
            context(&[
                (0x0c, 0x4e56_474c),
                (0x10, 3),
                (0x24, 0x3000),
                (0x128, 0x100)
            ]),
            0
        );
        assert_eq!(
            context(&[(0x0c, 0x4e56_4458), (0x10, 4), (0x28, 0x80), (0x2c, 0x100)]),
            0
        );
        assert_eq!(other_channels(&[]), 0);
    }

    #[test]
    fn a_stream_has_a_list_of_its_own() {
        let mut out = [0u64; 64];
        let lists = read(&job(&BUILD_WORDS, &BUILD), true, &mut out);
        assert_eq!(lists.counts, [1, 3, 0, 0, 0, 0, 0, 0]);
        assert!(!lists.lost && lists.total() == 4 && out[..4] == BUILD);
        let of = |i| JobLists::list_of(&lists.counts, i);
        assert_eq!([of(0), of(1), of(2), of(3), of(4)], [0, 1, 1, 1, 0]);
    }

    #[test]
    fn an_ordinary_job_has_one_list() {
        let words = [(0x0c, 0x354), (0x18, 1), (0x178, 7), (0x180, 8)];
        let mut out = [0u64; 64];
        let lists = read(&job(&words, &BUILD[..1]), true, &mut out);
        assert_eq!(
            (lists.counts, lists.lost),
            ([1, 0, 0, 0, 0, 0, 0, 0], false)
        );
        // A copy engine has no other channels and no table. The entry for the segment is not for this card.
        let entries = [0x4_0000_0000, 0x4003_0260_0dcc];
        let words = [(0x0c, 0x354), (0x18, 2)];
        let data = job(&words, &entries);
        let lists = read(&data, true, &mut out);
        assert!(lists.counts[0] == 1 && lists.total() == 1 && out[0] == entries[1]);
        let lists = read(&data, false, &mut out);
        assert!(lists.total() == 2 && out[..2] == entries);
        // Data without lists: all entries are for the channel of the context.
        let lists = JobLists::read(&data.0[0x324..data.1], 0x30, true, &mut out);
        assert!(lists.counts[0] == 1 && !lists.lost && out[0] == entries[1]);
    }

    #[test]
    fn a_list_that_is_not_there_is_reported() {
        let mut out = [0u64; 64];
        let cut = job(&BUILD_WORDS, &BUILD[..3]);
        let lists = read(&cut, true, &mut out);
        assert!(lists.lost && lists.counts[..2] == [1, 2]);
        let far = job(
            &[(0x18, u32::MAX), (0x178, 9), (0x17c, 1), (0x180, u32::MAX)],
            &BUILD,
        );
        let lists = read(&far, true, &mut out);
        assert!(lists.lost && lists.total() == 4);
        // More entries than room.
        let lists = read(&job(&BUILD_WORDS, &BUILD), true, &mut out[..2]);
        assert!(lists.lost && lists.total() == 2);
        assert_eq!(
            JobLists::read(&[], JobLists::NAMED, true, &mut out).total(),
            0
        );
    }

    #[test]
    fn gpfifo_entry_and_method_header_match_nvdriver() {
        let a = GpEntry::encode(HostFormat::MaxwellKernel, 0x1234567800, 4096, true).unwrap();
        let b = GpEntry::encode(HostFormat::Turing, 0x1234567800, 4096, true).unwrap();
        assert_eq!(a.0 ^ b.0, 1u64 << 40);
        assert_eq!(b.0, 0x8010001234567800);
        assert_eq!(
            method_header(MethodMode::Increment, 0x100, 2, 3),
            Ok(0x20034040)
        );
    }

    #[test]
    fn segment_base_entries_are_told_from_pushbuffers() {
        // What nvcuda64.dll 621.47 puts in front of its pushbuffer on an RTX 4060, and the pushbuffer.
        assert!(GpEntry(0x4_0000_0000).sets_segment_base());
        assert!(!GpEntry(0x5201_0001_0000).sets_segment_base());
        assert!(!GpEntry::NOP.sets_segment_base());
        // A pushbuffer at bits 39:32 = 4.
        let far = GpEntry::encode(HostFormat::Turing, 4 << 32, 4, false).unwrap();
        assert!(!far.sets_segment_base());
    }
}
