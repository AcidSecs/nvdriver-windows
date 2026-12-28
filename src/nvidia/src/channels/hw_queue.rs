//! Hardware queues (hardware-accelerated GPU scheduling): what the user mode driver tells the kernel about them, and what it gets
//! back. The layouts were seen with 621.47 on TU106 and, by Eric Hartford, on GB202 (nvdriver-windows #487).
//!
//! A queue is a channel whose ring belongs to the program. The program writes the entries, releases the progress fence and raises
//! the interrupt for it. The kernel moves the put index and rings the doorbell.
//!
//! Windows makes queues too, for contexts of its own. Their rings belong to the kernel, and so does the end of each job
//! ([`end_of_job`]).

use super::GpEntry;
use crate::mmu::RAY_TRACING_PAGE;

/// `NVDA`, at the start of every record.
const SIGNATURE: u32 = 0x4e56_4441;

const fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

const fn long(data: &[u8], at: usize) -> u64 {
    word(data, at) as u64 | (word(data, at + 4) as u64) << 32
}

/// The ring of a new queue, from the private data of `DxgkDdiCreateHwQueue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueRequest {
    /// 0: the driver has to make one of [`Self::KERNEL_ENTRIES`].
    pub ring: u64,
    pub entries: u32,
    /// The program numbers the subcontexts of a context. Queues with the same number share one. Number 0 has the graphics.
    pub subcontext: u8,
}

impl QueueRequest {
    pub const BYTES: usize = 0xb4;
    /// The ring belongs to the program, as always in Direct3D and Vulkan.
    const OWN_RING: u32 = 0x800;
    /// CUDA: no ring comes along, and its jobs bring their entries (`14191a48d`).
    const KERNEL_RING: u32 = 0x100;
    pub const KERNEL_ENTRIES: u32 = 0x1000;
    const SUBCONTEXTS: u32 = 0x41;

    pub fn read(data: &[u8]) -> Option<Self> {
        if data.len() != Self::BYTES
            || word(data, 0) != SIGNATURE
            || word(data, 8) != Self::BYTES as u32
        {
            return None;
        }
        let flags = word(data, 0x10);
        if flags & 0xff >= Self::SUBCONTEXTS {
            return None;
        }
        if flags & Self::OWN_RING == 0 {
            return (flags & Self::KERNEL_RING != 0).then_some(Self {
                ring: 0,
                entries: Self::KERNEL_ENTRIES,
                subcontext: flags as u8,
            });
        }
        let (ring, bytes) = (long(data, 0x18), word(data, 0x20));
        let entries = bytes / 8;
        (ring != 0
            && ring.trailing_zeros() >= 12
            && bytes.trailing_zeros() >= 12
            && entries.is_power_of_two())
        .then_some(Self {
            ring,
            entries,
            subcontext: flags as u8,
        })
    }
}

/// The kernel's part of the same record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueAnswer {
    pub queue: u32,
    pub group: u32,
    /// The program names the channel by it in every [`Submission`].
    pub channel: u32,
    pub entries: u32,
    /// Jobs that may be in flight on its node, not 0. The program hears how many entries each may take.
    pub in_flight: u32,
}

impl QueueAnswer {
    pub fn write(&self, data: &mut [u8]) {
        if data.len() != QueueRequest::BYTES {
            return;
        }
        let words = [
            (0x40, self.queue),
            (0x44, 0),
            (0x48, self.group),
            (0x4c, self.channel),
            (0x50, self.entries / self.in_flight),
            (0x54, u32::MAX),
            (0x58, u32::MAX),
            // The page for ray tracing, as at `+0xD90` of the private data of a context. A context with queues has no such place.
            // On 621.47 it is at 4 GiB, where this driver has nothing.
            (0x5c, RAY_TRACING_PAGE as u32),
            (0x60, (RAY_TRACING_PAGE >> 32) as u32),
        ];
        for (at, value) in words {
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

/// New work in one ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kick {
    pub put: u32,
    /// The queue of a linked job. 621.47 does not look at that of the job itself.
    pub channel: u32,
    /// Entries of the program. It may leave some for the kernel before them.
    pub count: u32,
}

impl Kick {
    /// The first entry of the program, in a ring of `entries`. `None`: 621.47 refuses the numbers (`140e38ff4`).
    pub const fn first(&self, entries: u32) -> Option<u32> {
        if !entries.is_power_of_two()
            || self.put >= entries
            || self.count == 0
            || self.count >= entries
        {
            return None;
        }
        Some(self.put.wrapping_sub(self.count) & (entries - 1))
    }
}

/// A job whose entries the program has put into its rings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Submission {
    own: Kick,
    linked: [Kick; Self::LINKED],
    others: usize,
}

impl Submission {
    /// The most linked queues that fit into the record.
    pub const LINKED: usize = 7;
    const HEADER: usize = 0x180;
    const OWN_RING: u32 = 0x10;
    const HAS_LINKED: u32 = 0x40;

    fn read(data: &[u8]) -> Option<Self> {
        let flags = word(data, 0x178);
        let others = if flags & Self::HAS_LINKED != 0 {
            word(data, 0x94) as usize
        } else {
            0
        };
        if others > Self::LINKED {
            return None;
        }
        let mut linked = [Kick::default(); Self::LINKED];
        // CUDA has the number of entries in the header (`140e63761`), and that of the job is the default for the others.
        let own = Self::kick(data, 0x78, word(data, 0x14))?;
        for (i, kick) in linked.iter_mut().enumerate().take(others) {
            *kick = Self::kick(data, 0x98 + i * 0x1c, own.count)?;
        }
        Some(Self {
            own,
            linked,
            others,
        })
    }

    /// `None`: the queue goes on in another ring. 621.47 can do that (`140e71d40`), no program that was tried asks for it.
    fn kick(data: &[u8], at: usize, count: u32) -> Option<Kick> {
        const OTHER_RING: usize = 0xc;
        if word(data, at + OTHER_RING) != 0 {
            return None;
        }
        let own = word(data, at + 0x18);
        Some(Kick {
            put: word(data, at),
            channel: word(data, at + 0x14),
            count: if own != 0 { own } else { count },
        })
    }

    /// That of the queue itself comes first.
    pub fn kicks(&self) -> impl Iterator<Item = &Kick> {
        core::iter::once(&self.own).chain(&self.linked[..self.others])
    }
}

/// The private data of `DxgkDdiSubmitCommandToHwQueue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job<'a> {
    /// The rings are ready to go.
    Started(Submission),
    /// The kernel puts these entries of eight bytes into the ring of the queue and reports the end (`140e638bd`). The first job of a
    /// Vulkan queue has none.
    Listed(&'a [u8]),
}

impl<'a> Job<'a> {
    pub fn read(data: &'a [u8]) -> Option<Self> {
        const HEADER: usize = Submission::HEADER;
        if data.len() < HEADER || word(data, 0) != SIGNATURE || word(data, 0xc) != HEADER as u32 {
            return None;
        }
        let flags = word(data, 0x178);
        if flags & Submission::OWN_RING != 0 {
            return Submission::read(data).map(Self::Started);
        }
        if flags & Submission::HAS_LINKED != 0 {
            return None;
        }
        let bytes = (word(data, 0x14) as usize).checked_mul(8)?;
        data[HEADER..].get(..bytes).map(Self::Listed)
    }
}

/// The entries in the list of [`Job::Listed`], without the empty ones.
pub fn listed(list: &[u8]) -> impl Iterator<Item = GpEntry> + Clone + '_ {
    let (entries, _) = list.as_chunks::<8>();
    let entries = entries.iter();
    entries
        .map(|entry| GpEntry(u64::from_le_bytes(*entry)))
        .filter(|&entry| entry.0 != 0 && entry != GpEntry::NOP)
}

/// 621.47 refuses such data (`141918650`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadData;

/// Where a program wants a copy of Windows (`DxgkDdiPresentToHwQueue`) in its ring: from the data of its library, `None` when that
/// says nothing about it.
pub fn place_of_copy(data: &[u8]) -> Result<Option<u32>, BadData> {
    const SHORT: usize = 0x1c;
    const LONG: usize = 0xc7;
    match data.len() {
        0 => return Ok(None),
        SHORT | LONG => {}
        _ => return Err(BadData),
    }
    if word(data, 0) != SIGNATURE
        || word(data, 4) >> 16 != 1
        || word(data, 8) as usize != data.len()
        || word(data, 0xc) == 0
    {
        return Err(BadData);
    }
    // Only the long form has a place, in its last eight bytes (`141917d3e`).
    Ok((data.len() == LONG && word(data, 0xbf) != 0).then(|| word(data, 0xc3)))
}

/// So many entries a program leaves free for the kernel behind each of its jobs. 621.47 refuses more (`140e3946e`).
pub const FREE_ENTRIES: u32 = 12;

/// Where the kernel puts the next entry into a ring of `entries`. It goes on at `own`, behind its last one, unless the program
/// is ahead of it with `program` (`140e393a5`). `None`: that place is not in the ring.
pub const fn next_entry(own: u32, program: Option<u32>, entries: u32) -> Option<u32> {
    match program {
        None => Some(own),
        Some(put) if put >= entries => None,
        Some(put) => {
            let ahead = (put + entries - own) % entries;
            Some(if ahead < entries / 2 { put } else { own })
        }
    }
}

/// Most words of [`end_of_job`].
pub const END_WORDS: usize = 10;
/// 621.47 asks for more than 10 free words before it writes the end of a job (`14191af6a`).
pub const LEAST_ROOM: u32 = 44;

/// The end of a job that the kernel wrote: the 3D engine releases the progress fence at `fence` with `value` and raises its
/// interrupt. How many words that takes.
///
/// `140e44c50` for a card that releases 32 bits: SET_REPORT_SEMAPHORE_A to C, _D = release of one word, _D = trap. Checked
/// against its instructions by Eric Hartford (`scheduler/monitored_fence.rs`). User mode of 621.47 uses only this narrow form
/// on TU106. Two empty words follow an end at the edge of a page (`14191af94`), `at` is where the first word goes.
pub fn end_of_job(fence: u64, value: u64, at: usize, out: &mut [u32; END_WORDS]) -> usize {
    *out = [
        0x2002_06c0,
        (fence >> 32) as u32,
        fence as u32,
        0x2002_06c2,
        value as u32,
        0x1000_f010,
        0x2001_06c3,
        0xf003,
        0,
        0,
    ];
    if (at + 8 * 4).trailing_zeros() >= 12 {
        10
    } else {
        8
    }
}

#[cfg(test)]
#[path = "hw_queue_tests.rs"]
mod tests;
