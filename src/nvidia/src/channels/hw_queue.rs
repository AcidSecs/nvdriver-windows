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
    /// 0: the driver has to make one.
    pub ring: u64,
    pub entries: u32,
    /// The program numbers the subcontexts of a context. Queues with the same number share one. Number 0 has the graphics.
    pub subcontext: u8,
}

impl QueueRequest {
    pub const BYTES: usize = 0xb4;
    /// The ring belongs to the program, as always in Direct3D and Vulkan.
    const OWN_RING: u32 = 0x800;
    /// CUDA and Direct3D 9: no ring comes along, and their jobs bring their entries (`14191a48d`).
    const KERNEL_RING: u32 = 0x100;
    /// Entries in a ring of the driver, when the program does not need more.
    pub const KERNEL_ENTRIES: u32 = 0x1000;
    /// What the kernel adds to each job in such a ring, at most: 0x80 entries, and twice as many as the host reads ahead, which is
    /// 0x170 on TU106 (see [`ListCopy::needs`]).
    const KERNEL_ROOM: u32 = 0x80 + 2 * 0x170;
    const SUBCONTEXTS: u32 = 0x41;

    /// Entries in a ring of the driver for `in_flight` jobs, when the longest job of the program has `job` entries.
    ///
    /// `nvd3dumx.dll` gives up its device when a job may have less than it asked for. 621.47 limits the wish, adds room for the
    /// kernel and takes the next power of two for all jobs (`14191a4b6`, `14198e72e`). This driver does so only when its usual
    /// ring is too small.
    pub const fn kernel_entries(job: u32, in_flight: u32) -> u32 {
        if job <= Self::KERNEL_ENTRIES / in_flight {
            return Self::KERNEL_ENTRIES;
        }
        let job = if job < 0x180 {
            0x180
        } else if job > 0x2f80 {
            0x2f80
        } else {
            job
        };
        ((job + Self::KERNEL_ROOM) * in_flight).next_power_of_two()
    }

    /// `in_flight`: how many jobs a queue of this node takes.
    pub fn read(data: &[u8], in_flight: u32) -> Option<Self> {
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
                entries: Self::kernel_entries(word(data, 0x14), in_flight),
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
    /// The queue goes on in another ring behind this work, whose last commands tell GSP-RM so.
    pub next: Option<RingChange>,
}

/// The ring that a queue goes on in, see [`super::next_ring`] (`140e39216`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingChange {
    pub token: u32,
    pub ring: u64,
    /// The program has put so many entries into it already.
    pub put: u32,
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
pub struct Submission<'a> {
    header: &'a [u8],
    others: usize,
}

impl<'a> Submission<'a> {
    /// The most linked queues that fit into the record.
    pub const LINKED: usize = 7;
    const HEADER: usize = 0x180;
    const OWN_RING: u32 = 0x10;
    const HAS_LINKED: u32 = 0x40;

    fn read(header: &'a [u8]) -> Option<Self> {
        let others = if word(header, 0x178) & Self::HAS_LINKED != 0 {
            word(header, 0x94) as usize
        } else {
            0
        };
        (others <= Self::LINKED).then_some(Self { header, others })
    }

    fn kick(data: &[u8], at: usize, count: u32) -> Kick {
        let (own, token) = (word(data, at + 0x18), word(data, at + 0xc));
        Kick {
            put: word(data, at),
            channel: word(data, at + 0x14),
            count: if own != 0 { own } else { count },
            next: (token != 0).then(|| RingChange {
                token,
                ring: long(data, at + 4),
                put: word(data, at + 0x10),
            }),
        }
    }

    /// That of the queue itself comes first. They stay in the record: eight of them are too much for the stack of the kernel.
    pub fn kicks(&self) -> impl Iterator<Item = Kick> + 'a {
        let Self { header, others } = *self;
        // CUDA has the number of entries in the header (`140e63761`), and that of the job is the default for the others.
        let own = Self::kick(header, 0x78, word(header, 0x14));
        let linked = move |i| Self::kick(header, 0x98 + i * 0x1c, own.count);
        core::iter::once(own).chain((0..others).map(linked))
    }
}

/// The private data of `DxgkDdiSubmitCommandToHwQueue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job<'a> {
    /// The rings are ready to go.
    Started(Submission<'a>),
    /// The kernel puts these entries of eight bytes into the ring of the queue and reports the end (`140e638bd`). The first job of a
    /// Vulkan queue has none.
    Listed(&'a [u8]),
    /// Direct3D 9: the same, but the entries are in memory of the program that only the card can read (`140e63619`).
    InMemory { list: u64, count: u32 },
}

impl<'a> Job<'a> {
    pub fn read(data: &'a [u8]) -> Option<Self> {
        const HEADER: usize = Submission::HEADER;
        if data.len() < HEADER || word(data, 0) != SIGNATURE || word(data, 0xc) != HEADER as u32 {
            return None;
        }
        let flags = word(data, 0x178);
        if flags & Submission::OWN_RING != 0 {
            return Submission::read(&data[..HEADER]).map(Self::Started);
        }
        let (list, count) = (long(data, 0x1c), word(data, 0x14));
        if list != 0 {
            let good = list & 7 == 0 && list < 1 << 40 && count != 0;
            return good.then_some(Self::InMemory { list, count });
        }
        if flags & Submission::HAS_LINKED != 0 {
            return None;
        }
        let bytes = (count as usize).checked_mul(8)?;
        data[HEADER..].get(..bytes).map(Self::Listed)
    }
}

/// The card copies the list of [`Job::InMemory`] into the ring, and the host waits for that (`140e73250`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListCopy {
    pub list: u64,
    pub count: u32,
    /// The ring, its entries, and where the list goes.
    pub ring: u64,
    pub entries: u32,
    pub at: u32,
    /// A word for the host to wait on. It had another value than `value` before.
    pub semaphore: u64,
    pub value: u32,
}

impl ListCopy {
    /// Most words of [`Self::write`].
    pub const WORDS: usize = 45;
    /// The entry behind the copy: the host reads no commands of a later entry before it is done with the earlier ones.
    pub const WAIT: GpEntry = GpEntry(1 << 63);

    /// How many entries a job with a list of `count` takes: the copy, [`Self::WAIT`], as many empty ones as the host reads
    /// `ahead`, which would be what was there before the copy, the list, and the end of the job.
    pub const fn needs(count: u32, ahead: u32) -> Option<u32> {
        match count.checked_add(ahead) {
            Some(n) => n.checked_add(3),
            None => None,
        }
    }

    /// The commands, for the copy class in subchannel 4. How many words they take.
    pub fn write(&self, out: &mut [u32; Self::WORDS]) -> usize {
        let mut n = 0;
        let mut put = |words: &[u32]| {
            for &word in words {
                out[n] = word;
                n += 1;
            }
        };
        let bytes = self.count.wrapping_mul(8);
        // PITCH_IN, PITCH_OUT, LINE_COUNT, SET_REMAP_CONST_A and B, SET_REMAP_COMPONENTS (two words of four bytes, so that an
        // entry arrives in one piece), SET_RENDER_ENABLE_C.
        put(&[0x2002_8104, bytes, bytes, 0x2001_8107, 1]);
        put(&[0x2002_81c0, 0, 0, 0x2001_81c2, 0x0113_5410]);
        put(&[0x2001_8097, 1]);
        let first = self.count.min(self.entries - self.at);
        for (from, to, count) in [(0, self.at, first), (first, 0, self.count - first)] {
            if count == 0 {
                continue;
            }
            let from = self.list + u64::from(from) * 8;
            let to = self.ring + u64::from(to) * 8;
            // LINE_LENGTH_IN, OFFSET_IN, OFFSET_OUT, LAUNCH_DMA.
            put(&[0x2001_8106, count]);
            put(&[0x2004_8100, (from >> 32) as u32, from as u32]);
            put(&[(to >> 32) as u32, to as u32]);
            put(&[0x2001_80c0, 0x586]);
        }
        let (high, low) = ((self.semaphore >> 32) as u32, self.semaphore as u32);
        // SET_SEMAPHORE_A, B and PAYLOAD, LAUNCH_DMA that only releases it.
        put(&[0x2003_8090, high, low, self.value, 0x2001_80c0, 0xc]);
        // SEM_ADDR_LO to SEM_EXECUTE of the host: acquire.
        put(&[0x2005_0017, low, high, self.value, 0, 0]);
        n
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
