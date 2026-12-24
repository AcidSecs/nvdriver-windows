//! The memory and the bus of the card as nvidia-smi and nvoglv64.dll read them. They do not ask for `NV2080_CTRL_FB_INFO` and
//! `NV2080_CTRL_BUS_INFO`, but take both lists out of the private data of the adapter: pairs of index and value at +11abh and
//! +13d3h. They are what GSP-RM answers at the start.

pub const FB_COUNT: usize = 69;
pub const BUS_COUNT: usize = 52;
const FB_AT: usize = 0x11ab;
const BUS_AT: usize = 0x13d3;
/// Parameter sizes of `NV2080_CTRL_CMD_FB_GET_INFO_V2` and `NV2080_CTRL_CMD_BUS_GET_INFO_V2`.
pub const FB_QUESTION: usize = 0x404;
pub const BUS_QUESTION: usize = 0x1a4;

/// Asks for the entries 0 to `COUNT - 1`; `p` has the size of the question.
pub fn question<const COUNT: usize>(p: &mut [u8]) {
    p[..4].copy_from_slice(&(COUNT as u32).to_le_bytes());
    for (i, entry) in p[4..]
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .take(COUNT)
        .enumerate()
    {
        entry[..4].copy_from_slice(&(i as u32).to_le_bytes());
    }
}

/// The values of a reply in the order of the question.
pub fn answer(p: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let entries = p.get(4..).unwrap_or_default().as_chunks::<8>().0;
    let value = |entry: &[u8; 8]| u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
    entries.iter().map(value)
}

/// The number of the memory that can be used in `NV2080_CTRL_FB_INFO`, and the KiB that cannot.
const USABLE: usize = 0x20;
const UNUSABLE_KIB: u32 = 0x6d00;

/// How much of a memory of `kib` KiB can be used, in KiB. CUDA and NVAPI call this the memory of the card.
pub fn usable(kib: u32) -> u32 {
    kib.saturating_sub(UNUSABLE_KIB)
}

/// Finishes an answer of GSP-RM to `NV2080_CTRL_CMD_FB_GET_INFO_V2` for a program. GSP-RM names only the part that it leaves to
/// Windows as usable, and `NvAPI_GPU_GetPhysicalFrameBufferSize` showed that.
pub fn finish_memory(params: &mut [u8], kib: u32) {
    let Some((count, entries)) = params.split_first_chunk_mut::<4>() else {
        return;
    };
    let count = u32::from_le_bytes(*count) as usize;
    for entry in entries.as_chunks_mut::<8>().0.iter_mut().take(count) {
        if entry[..4] == (USABLE as u32).to_le_bytes() && kib != 0 {
            entry[4..].copy_from_slice(&usable(kib).to_le_bytes());
        }
    }
}

/// Entry `index` of the list about the memory as the stock driver has it on three boards with the same answers of GSP-RM: the memory
/// Windows hands out is all free, and the window to the processor too. All but 27.25 MiB of the memory can be used (20h). The last
/// three are the mailboxes of one card for another: their size, their alignment, and how far into the window they may be.
fn fb_entry(said: &[u32; FB_COUNT], index: usize) -> u32 {
    match index {
        0x0a | 0x12 | 0x16 => said[0x09],
        0x13 => 0,
        0x15 => 0x400,
        0x1d | 0x1f => said[0x05],
        USABLE => usable(said[0x07]),
        0x30 => 0x8_0000,
        0x31 => 0x1_0000,
        0x32 => 0x80_0000,
        _ => said[index],
    }
}

/// The same for the list about the bus. The size of an address space in MiB (0dh, and 32h above it) must not be 0: nvoglv64.dll makes
/// its pools for it. GB20x have 57 bits. The errors on the link so far (11h, 15h, 24h to 27h) are none.
fn bus_entry(said: &[u32; BUS_COUNT], index: usize) -> u32 {
    match (index, said[index]) {
        (0x00, 0) => 3,
        (0x0b | 0x0c, 0) => 5,
        (0x32, 0) if said[0x0d] == 0 => 1 << (57 - 20 - 32),
        (0x11 | 0x15 | 0x24..=0x27, _) => 0,
        (_, value) => value,
    }
}

fn put(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Writes both lists into the private data. `fb` and `bus` are the answers of GSP-RM by the index; the size of the memory (07h) is 0
/// when there is none.
pub fn write(fb: &[u32; FB_COUNT], bus: &[u32; BUS_COUNT], out: &mut [u8]) {
    if out.len() < BUS_AT + 8 * BUS_COUNT || fb[7] == 0 {
        return;
    }
    for index in 0..FB_COUNT {
        put(out, FB_AT + 8 * index, index as u32);
        put(out, FB_AT + 8 * index + 4, fb_entry(fb, index));
    }
    for index in 0..BUS_COUNT {
        put(out, BUS_AT + 8 * index, index as u32);
        put(out, BUS_AT + 8 * index + 4, bus_entry(bus, index));
    }
    // Outside of the lists the width of the memory bus and the KiB of the L2 cache once more.
    put(out, 0x0024, fb[0x0b]);
    put(out, 0x00fc, fb[0x1b] >> 10);
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    #[test]
    fn question_and_answer() {
        let mut p = vec![0u8; BUS_QUESTION];
        question::<BUS_COUNT>(&mut p);
        assert_eq!(p[..4], [52, 0, 0, 0]);
        assert_eq!(p[4 + 51 * 8..][..4], [51, 0, 0, 0]);
        p[4 + 51 * 8 + 4] = 9;
        assert_eq!(answer(&p).skip(50).take(2).collect::<Vec<_>>(), [0, 9]);
        assert_eq!(answer(&[]).count(), 0);
    }

    #[test]
    fn a_program_learns_how_much_memory_can_be_used() {
        let mut p = vec![0u8; FB_QUESTION];
        for (at, value) in [
            (0, 2u32),
            (4, 0x20),
            (8, 0x017c_c5c0),
            (12, 0x08),
            (16, 0x017e_4c00),
        ] {
            put(&mut p, at, value);
        }
        // Not among the two that were asked for.
        put(&mut p, 20, 0x20);
        finish_memory(&mut p, 0x017e_4c00);
        assert_eq!(
            answer(&p).take(3).collect::<Vec<_>>(),
            [0x017d_df00, 0x017e_4c00, 0]
        );
        // Without the size of the memory the answer of GSP-RM stays.
        put(&mut p, 8, 0x017c_c5c0);
        finish_memory(&mut p, 0);
        assert_eq!(answer(&p).next(), Some(0x017c_c5c0));
        finish_memory(&mut [], 1);
    }

    #[test]
    fn what_the_stock_driver_makes_of_the_answers() {
        let (mut fb, mut bus) = ([0; FB_COUNT], [0; BUS_COUNT]);
        for (index, value) in [
            (0x05, 0x0200_0000),
            (0x07, 0x017e_4c00),
            (0x09, 0x017a_0440),
            (0x0a, 0x017e_4c00),
            (0x0b, 192),
            (0x12, 0x4800),
            (0x13, 0x0179_0000),
            (0x15, 0x1_4400),
            (0x16, 0x4828),
            (0x1b, 48 << 20),
            (0x1d, 0x01ff_fe00),
            (0x1f, 0x01ff_fe00),
        ] {
            fb[index] = value;
        }
        for (index, value) in [
            (0x11, 9),
            (0x15, 0x20_0400),
            (0x24, 0x24),
            (0x2d, 0x40_4000),
        ] {
            bus[index] = value;
        }
        let mut out = vec![0u8; 0x1600];
        write(&[0; FB_COUNT], &bus, &mut out);
        assert!(out.iter().all(|&b| b == 0));
        write(&fb, &bus, &mut out);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        let memory = |i: usize| word(FB_AT + 8 * i + 4);
        let link = |i: usize| word(BUS_AT + 8 * i + 4);
        assert_eq!([word(FB_AT + 8 * 5), word(BUS_AT + 8 * 0x2d)], [5, 0x2d]);
        assert_eq!([5, 0x1d, 0x1f].map(memory), [0x0200_0000; 3]);
        assert_eq!([0x0a, 0x12, 0x16].map(memory), [0x017a_0440; 3]);
        assert_eq!([0x0b, 0x13, 0x15].map(memory), [192, 0, 0x400]);
        assert_eq!(
            [0x20, 0x30, 0x31, 0x32].map(memory),
            [0x017d_df00, 0x8_0000, 0x1_0000, 0x80_0000]
        );
        assert_eq!([0, 0x0b, 0x0d, 0x32].map(link), [3, 5, 0, 32]);
        assert_eq!([0x11, 0x15, 0x24, 0x2d].map(link), [0, 0, 0, 0x40_4000]);
        assert_eq!([word(0x24), word(0xfc)], [192, 0xc000]);
        // A size that GSP-RM names stays.
        bus[0x0d] = 0x2000_0000;
        write(&fb, &bus, &mut out);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!(
            [0x0d, 0x32].map(|i| word(BUS_AT + 8 * i + 4)),
            [0x2000_0000, 0]
        );
        write(&fb, &bus, &mut []);
    }
}
