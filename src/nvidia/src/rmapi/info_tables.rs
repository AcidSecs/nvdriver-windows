//! The memory and the bus of the card as nvidia-smi and nvoglv64.dll read them. They do not ask for `NV2080_CTRL_FB_INFO` and
//! `NV2080_CTRL_BUS_INFO`, but take both lists out of the private data of the adapter: pairs of index and value at +11abh and
//! +13d3h. For a board without values from the stock driver (`stock_tables`) the lists are what GSP-RM answers at the start.

use super::bus_info::{self, Link};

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

/// The values of a reply; `false` when it is too short.
pub fn answer(p: &[u8], list: &mut [u32]) -> bool {
    let entries = p.get(4..).map_or(&[][..], |e| e.as_chunks::<8>().0);
    for (value, entry) in list.iter_mut().zip(entries) {
        *value = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
    }
    entries.len() >= list.len()
}

/// All zeros is the start: nothing is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tables {
    pub fb: [u32; FB_COUNT],
    pub bus: [u32; BUS_COUNT],
}

impl Tables {
    pub const EMPTY: Self = Self {
        fb: [0; FB_COUNT],
        bus: [0; BUS_COUNT],
    };

    pub fn known(&self) -> bool {
        // The size of the memory.
        self.fb[7] != 0
    }

    /// As the stock driver has it on two boards with the same answers of GSP-RM: the memory Windows hands out is all free,
    /// and the window to the processor too.
    fn fb_entry(&self, index: usize) -> u32 {
        match index {
            0x0a | 0x12 | 0x16 => self.fb[0x09],
            0x13 => 0,
            0x15 => 0x400,
            0x1d | 0x1f => self.fb[0x05],
            _ => self.fb[index],
        }
    }

    /// Memory of the PC for the card (0dh) must not be 0: nvoglv64.dll makes its pools for it. The errors on the link so far
    /// (11h, 15h, 24h to 27h) are none.
    fn bus_entry(&self, index: usize) -> u32 {
        match (index, self.bus[index]) {
            (0x00, 0) => 3,
            (0x0b, 0) => 5,
            (0x0d, 0) => 0x0001_0000,
            (0x11 | 0x15 | 0x24..=0x27, _) => 0,
            (_, value) => value,
        }
    }

    fn put(out: &mut [u8], at: usize, index: usize, value: u32) {
        out[at + 8 * index..][..4].copy_from_slice(&(index as u32).to_le_bytes());
        out[at + 8 * index + 4..][..4].copy_from_slice(&value.to_le_bytes());
    }

    pub fn write(&self, out: &mut [u8]) {
        if out.len() < BUS_AT + 8 * BUS_COUNT || !self.known() {
            return;
        }
        for index in 0..FB_COUNT {
            Self::put(out, FB_AT, index, self.fb_entry(index));
        }
        for index in 0..BUS_COUNT {
            Self::put(out, BUS_AT, index, self.bus_entry(index));
        }
    }
}

/// The bus number and the link of this moment in the list of the private data.
pub fn write_link(out: &mut [u8], gpu_id: u32, link: Option<Link>) {
    if let Some(list) = out.get_mut(BUS_AT..BUS_AT + 8 * BUS_COUNT) {
        bus_info::finish_entries(list, gpu_id, link);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    #[test]
    fn question_and_answer() {
        let mut p = vec![0u8; BUS_QUESTION];
        question::<BUS_COUNT>(&mut p);
        assert_eq!(p[..4], [52, 0, 0, 0]);
        assert_eq!(p[4 + 51 * 8..][..4], [51, 0, 0, 0]);
        p[4 + 51 * 8 + 4] = 9;
        let mut bus = [1; BUS_COUNT];
        assert!(answer(&p, &mut bus));
        assert_eq!(bus[50..], [0, 9]);
        assert!(!answer(&p, &mut [0; FB_COUNT]));
        assert!(!answer(&[], &mut bus));
    }

    /// What GSP-RM 620.85.02 said on an RTX 4060, next to the list of the stock driver on the same card.
    #[test]
    fn as_the_stock_driver_on_an_rtx_4060() {
        let mut t = Tables::EMPTY;
        assert!(!t.known());
        for (index, value) in [
            (0x05, 0x80_0000),
            (0x07, 0x7f_f000),
            (0x09, 0x7d_1700),
            (0x0a, 0x7f_f000),
            (0x0b, 0x80),
            (0x12, 0x4800),
            (0x13, 0x7c_db00),
            (0x15, 0x1_4400),
            (0x16, 0x4828),
            (0x1d, 0x7f_fe00),
            (0x1f, 0x7f_fe00),
        ] {
            t.fb[index] = value;
        }
        for (index, value) in [
            (0x0f, 1),
            (0x11, 9),
            (0x15, 0x20_0400),
            (0x24, 0x24),
            (0x2d, 0x30_3000),
        ] {
            t.bus[index] = value;
        }
        let mut out = vec![0u8; 0x1600];
        t.write(&mut out);
        let link = Link {
            capabilities: 0x45_7884,
            status: 0x1084_0140,
            port: None,
        };
        write_link(&mut out, 0x0b00, Some(link));
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        let fb = |i: usize| word(FB_AT + 8 * i + 4);
        let bus = |i: usize| word(BUS_AT + 8 * i + 4);
        assert_eq!([word(FB_AT + 8 * 5), word(BUS_AT + 8 * 0x2d)], [5, 0x2d]);
        // The window of the processor in KiB, and 128 bits of memory bus.
        assert_eq!(
            [fb(5), fb(0x0b), fb(0x1d), fb(0x13), fb(0x15)],
            [0x80_0000, 0x80, 0x80_0000, 0, 0x400]
        );
        assert_eq!([fb(0x0a), fb(0x12), fb(0x16)], [0x7d_1700; 3]);
        assert_eq!(
            [bus(0), bus(3), bus(7), bus(0x0d), bus(0x0f)],
            [3, 0x45_7884, 0x1084_0140, 0x1_0000, 0x0b]
        );
        assert_eq!(
            [bus(0x11), bus(0x15), bus(0x24), bus(0x2d)],
            [0, 0, 0, 0x33_3000]
        );
        // Too short a reply stays as it is.
        write_link(&mut out[..0x1400], 0, None);
        t.write(&mut []);
    }
}
