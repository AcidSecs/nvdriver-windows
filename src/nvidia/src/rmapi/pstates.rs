//! The clocks of every P-state, as `NvAPI_GPU_GetPstates20` and `NvAPI_GPU_GetPstatesInfoEx` of `nvapi64.dll` 621.47 ask for them:
//! tuning tools show them. GSP-RM knows the ranges, and the three controls of NVAPI want them in another form. Pure logic; the kernel driver asks GSP-RM and
//! copies the lists. The answers are those of 621.47 on an RTX 4060, an RTX 3050 6GB and an RTX PRO 4000 Blackwell.

use super::lists::List;
use nv_win_abi::NvStatus;

/// Which P-states and which clocks the card has.
pub const INFO: u32 = 0x2080_a060;
const INFO_BYTES: usize = 0x1c;
/// The clocks of up to 16 P-states. Each of them has its list in the memory of the program.
pub const CLOCKS: u32 = 0x2080_a06a;
const CLOCKS_BYTES: usize = 0x1a0;
/// The clocks of one P-state: its bit, flags and how many clocks, then from +10h on the addresses of two lists.
pub const STATE_CLOCKS: u32 = 0x2080_a067;
const STATE_CLOCKS_BYTES: usize = 0x30;
/// An entry of these lists: the clock, its kind and two numbers.
const PAIR: usize = 0x10;

/// The question for GSP-RM, `NV2080_CTRL_CMD_PERF_PSTATES_GET_INFO`. The answer has an entry of 228h bytes for each P-state from
/// +0ch on: its version, its bit (1 is P0), its kind, and from +14h on a record of 1ch bytes for each clock. That is its kind,
/// the lowest kHz and the highest kHz, both without and with what the maker of the board added.
pub const RANGES: u32 = 0x2080_a0a7;
pub const RANGES_BYTES: usize = 0x450c;
const FIRST: usize = 0x0c;
const STATE: usize = 0x228;
const RECORDS: usize = 0x14;
const RECORD: usize = 0x1c;
/// A clock that never changes.
const FIXED: u32 = 3;
/// The kinds of P-states: the highest one, and those that are only for a card with little to do.
const HIGHEST: u32 = 0x400;
const LOW: u32 = 0x80;

/// The states in the parameters of [`CLOCKS`]: bit, flags, address of the clocks, address of the voltages.
const ASKED: usize = 0x10;
const ASKED_STATE: usize = 0x18;
/// An entry of a list: the clock, flags, kind, lowest and highest kHz, and by how much a tuning tool may move it.
const ENTRY: usize = 0x2c;
const MOST_CLOCKS: usize = 10;
/// Longest list, in bytes.
pub const MOST: usize = MOST_CLOCKS * ENTRY;

const GRAPHICS: u32 = 0x1;
const MEMORY: u32 = 0x10;

/// What the generations have in a different way.
struct Family {
    /// The record of each clock.
    records: &'static [(u32, usize)],
    /// Word 3 of the answer to [`INFO`].
    word: u32,
    /// Flags of a low state.
    low: u32,
}

const GA10X: Family = Family {
    records: &[
        (GRAPHICS, 0),
        (0x2, 1),
        (0x4, 3),
        (0x8, 4),
        (MEMORY, 2),
        (0x20, 9),
        (0x40, 7),
        (0x8_0000, 6),
        (0x10_0000, 5),
        (0x20_0000, 8),
    ],
    word: 0xa,
    low: 0xc,
};
const GB20X: Family = Family {
    records: &[
        (GRAPHICS, 0),
        (0x2, 1),
        (0x4, 3),
        (0x8, 8),
        (MEMORY, 2),
        (0x40, 7),
        (0x8_0000, 5),
        (0x10_0000, 4),
        (0x20_0000, 6),
    ],
    word: 0x8,
    low: 0x4,
};

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn put(b: &mut [u8], at: usize, value: u32) {
    if let Some(b) = b.get_mut(at..at + 4) {
        b.copy_from_slice(&value.to_le_bytes());
    }
}

/// The entries that GSP-RM filled in, with the family that their version names.
fn states(ranges: &[u8]) -> impl Iterator<Item = (&'static Family, &[u8])> {
    let entries = ranges.get(FIRST..).unwrap_or_default();
    entries.as_chunks::<STATE>().0.iter().filter_map(|state| {
        let family = match word(state, 0) {
            4 => &GA10X,
            8 => &GB20X,
            _ => return None,
        };
        (word(state, 4) != 0).then_some((family, &state[..]))
    })
}

/// The records of the graphics, the memory and the video clock in the highest state (`rank` 0) or the ones below it: their words are
/// the kind, the lowest, the highest and the usual kHz, each time without and with what the maker of the board added.
pub(super) fn main_clocks(ranges: &[u8], rank: usize) -> Option<[&[u8]; 3]> {
    const VIDEO: u32 = 0x10_0000;
    let higher = |bit: u32| states(ranges).filter(|(_, s)| word(s, 4) < bit).count();
    let (family, state) = states(ranges).find(|(_, s)| higher(word(s, 4)) == rank)?;
    Some([GRAPHICS, MEMORY, VIDEO].map(|clock| {
        let record = family.records.iter().find(|r| r.0 == clock);
        let at = record.map_or(STATE, |r| RECORDS + r.1 * RECORD);
        state.get(at..).unwrap_or_default()
    }))
}

/// What the maker of the board added to the graphics clock, in kHz.
fn added(state: &[u8]) -> u32 {
    word(state, RECORDS + 0x10).wrapping_sub(word(state, RECORDS + 0x0c))
}

/// Whether the control is one of the three.
pub fn known(cmd: u32, bytes: usize) -> bool {
    matches!(
        (cmd, bytes),
        (INFO, INFO_BYTES) | (CLOCKS, CLOCKS_BYTES) | (STATE_CLOCKS, STATE_CLOCKS_BYTES)
    )
}

/// The answer to [`INFO`].
pub fn info(params: &mut [u8], ranges: &[u8]) -> NvStatus {
    let Some((family, _)) = states(ranges).next() else {
        return NvStatus::NOT_SUPPORTED;
    };
    let states = states(ranges).fold(0, |bits, (_, state)| bits | word(state, 4));
    let clocks = family.records.iter().fold(0, |bits, clock| bits | clock.0);
    let words = [0x26, states, 0xe00, family.word, clocks, 0, 0x11];
    for (i, value) in words.into_iter().enumerate() {
        put(params, i * 4, value);
    }
    NvStatus::OK
}

/// How many P-states and clocks [`CLOCKS`] is asked for. Nobody asks for voltages: the card has none for tools.
pub fn asked(params: &[u8]) -> Option<(usize, usize)> {
    let (count, clocks) = (word(params, 4) as usize, word(params, 8) as usize);
    let fits = (1..=(0x190 - ASKED) / ASKED_STATE).contains(&count)
        && (1..=MOST_CLOCKS).contains(&clocks)
        && word(params, 0x0c) == 0;
    fits.then_some((count, clocks))
}

/// The list of the `n`th state that is asked for. Its clocks are filled in by [`clocks`].
pub fn list(params: &[u8], n: usize) -> Option<List> {
    let (count, clocks) = asked(params)?;
    let at = ASKED + n * ASKED_STATE + 8;
    (n < count).then(|| List {
        address: u64::from(word(params, at + 4)) << 32 | u64::from(word(params, at)),
        bytes: clocks * ENTRY,
    })
}

/// Fills in the list of the `n`th state and its flags.
pub fn clocks(params: &mut [u8], n: usize, entries: &mut [u8], ranges: &[u8]) -> NvStatus {
    let at = ASKED + n * ASKED_STATE;
    let bit = word(params, at);
    let Some((family, state)) = states(ranges).find(|(_, state)| word(state, 4) == bit) else {
        return NvStatus::INVALID_ARGUMENT;
    };
    let kind = word(state, 8);
    let of_state = added(state);
    for entry in entries.as_chunks_mut::<ENTRY>().0 {
        let clock = word(entry, 0);
        let Some(&(_, record)) = family.records.iter().find(|r| r.0 == clock) else {
            return NvStatus::INVALID_ARGUMENT;
        };
        let record = RECORDS + record * RECORD;
        let khz = |i: usize| {
            let (plain, with) = (word(state, record + i), word(state, record + i + 4));
            // These clocks follow the graphics clock, but GSP-RM shows them as they are without the addition.
            let follows = matches!(clock, 0x4 | 0x10_0000) && plain == with;
            with.wrapping_add(if follows { of_state } else { 0 })
        };
        let moves = matches!(clock, GRAPHICS | MEMORY);
        put(entry, 4, u32::from(moves && kind == HIGHEST));
        if word(state, record) == FIXED {
            put(entry, 0x08, 0);
            put(entry, 0x0c, khz(4));
        } else {
            put(entry, 0x08, 2);
            put(entry, 0x0c, khz(4));
            put(entry, 0x10, khz(0x0c));
        }
        if moves {
            let up: u32 = if clock == MEMORY {
                3_000_000
            } else {
                1_000_000
            };
            put(entry, 0x24, (-1_000_000i32).cast_unsigned());
            put(entry, 0x28, up);
        }
    }
    let highest = states(ranges).find(|(_, state)| word(state, 8) == HIGHEST);
    let of_highest = highest.map_or(0, |(_, state)| added(state));
    let flags = match kind {
        HIGHEST => 1,
        LOW => family.low | u32::from(of_highest != of_state) << 1,
        _ => 0,
    };
    put(params, at + 4, flags);
    put(params, 0, 1);
    NvStatus::OK
}

/// The two lists of [`STATE_CLOCKS`]: what the clocks usually are (0), and how far they go (1).
pub fn state_list(params: &[u8], which: usize) -> Option<List> {
    let at = 0x10 + which * 8;
    let clocks = word(params, 8) as usize;
    ((1..=MOST_CLOCKS).contains(&clocks) && which < 2).then(|| List {
        address: u64::from(word(params, at + 4)) << 32 | u64::from(word(params, at)),
        bytes: clocks * PAIR,
    })
}

/// Fills in one of the two lists, and the flags of the state.
pub fn state_clocks(
    params: &mut [u8],
    which: usize,
    entries: &mut [u8],
    ranges: &[u8],
) -> NvStatus {
    let bit = word(params, 0);
    let Some((family, state)) = states(ranges).find(|(_, state)| word(state, 4) == bit) else {
        return NvStatus::INVALID_ARGUMENT;
    };
    for entry in entries.as_chunks_mut::<PAIR>().0 {
        let clock = word(entry, 0);
        let Some(&(_, record)) = family.records.iter().find(|r| r.0 == clock) else {
            return NvStatus::INVALID_ARGUMENT;
        };
        // Each number without and with what the maker of the board added.
        let khz = |i: usize| word(state, RECORDS + record * RECORD + i);
        let values = if which == 0 {
            let follows = matches!(clock, 0x4 | 0x10_0000) && khz(0x14) == khz(0x18);
            let more = if follows { added(state) } else { 0 };
            [0, khz(0x18).wrapping_add(more), 0]
        } else {
            let kind = if khz(0) == FIXED { 0 } else { 2 };
            [kind, khz(8), khz(0x10)]
        };
        for (i, value) in values.into_iter().enumerate() {
            put(entry, 4 + i * 4, value);
        }
    }
    put(params, 4, u32::from(word(state, 8) == HIGHEST) << 2);
    NvStatus::OK
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    /// Lowest and highest kHz of a clock, without and with the addition.
    type Range = [u32; 4];

    const fn same(low: u32, high: u32) -> Range {
        [low, low, high, high]
    }

    /// The answer of GSP-RM: version, kind of the clocks, and for each state its place, its bit, its kind and its clocks.
    fn ranges(version: u32, clock: u32, states: &[(usize, u32, u32, &[Range])]) -> Vec<u8> {
        let mut out = vec![0u8; RANGES_BYTES];
        for &(place, bit, kind, clocks) in states {
            let at = FIRST + place * STATE;
            for (i, value) in [version, bit, kind].into_iter().enumerate() {
                put(&mut out, at + i * 4, value);
            }
            for (i, khz) in clocks.iter().enumerate() {
                let record = at + RECORDS + i * RECORD;
                let fixed = version == 4 && i == 6;
                put(&mut out, record, if fixed { FIXED } else { clock });
                for (k, value) in khz.iter().enumerate() {
                    put(&mut out, record + 4 + k * 4, *value);
                }
            }
        }
        out
    }

    fn rtx_4060() -> Vec<u8> {
        let p8 = [
            same(210_000, 405_000),
            same(1_290_000, 1_290_000),
            same(405_000, 405_000),
            same(1_230_000, 1_230_000),
            same(450_000, 450_000),
            same(1_185_000, 1_185_000),
            same(540_000, 540_000),
            same(675_000, 1_350_000),
            same(1, 1),
            same(1_290_000, 1_350_000),
        ];
        let p0 = [
            same(210_000, 3_105_000),
            same(1_290_000, 2_760_000),
            same(8_501_000, 8_501_000),
            same(1_230_000, 2_565_000),
            same(450_000, 810_000),
            same(1_185_000, 2_415_000),
            same(540_000, 540_000),
            same(675_000, 1_350_000),
            same(4, 4),
            same(1_290_000, 1_350_000),
        ];
        ranges(4, 0xb, &[(0, 0x100, LOW, &p8), (6, 1, HIGHEST, &p0)])
    }

    /// 15 MHz are added to the graphics clock of P0.
    fn rtx_3050() -> Vec<u8> {
        let p5 = [
            same(210_000, 2_100_000),
            same(600_000, 2_100_000),
            same(810_000, 810_000),
            same(525_000, 1_860_000),
            same(450_000, 540_000),
            same(555_000, 1_950_000),
        ];
        let p0 = [
            [210_000, 225_000, 2_100_000, 2_115_000],
            [600_000, 615_000, 2_100_000, 2_115_000],
            same(7_001_000, 7_001_000),
            same(525_000, 1_860_000),
            same(450_000, 810_000),
            same(555_000, 1_950_000),
        ];
        ranges(4, 0xb, &[(1, 0x20, LOW, &p5), (6, 1, HIGHEST, &p0)])
    }

    fn pro_4000() -> Vec<u8> {
        let p1 = [
            same(180_000, 3_090_000),
            same(885_000, 3_090_000),
            same(13_365_000, 13_365_000),
            same(660_000, 3_090_000),
            same(600_000, 3_090_000),
            same(540_000, 3_090_000),
            same(5, 5),
            same(675_000, 1_620_000),
            same(540_000, 1_080_000),
        ];
        ranges(8, 0x10, &[(5, 2, 0x480, &p1)])
    }

    /// The list for one state and its flags.
    fn ask(ranges: &[u8], bit: u32, clocks_asked: &[u32]) -> (Vec<[u32; 11]>, u32) {
        let mut params = [0u8; CLOCKS_BYTES];
        put(&mut params, 4, 1);
        put(&mut params, 8, clocks_asked.len() as u32);
        put(&mut params, ASKED, bit);
        put(&mut params, ASKED + 8, 0x4c65_fc10);
        put(&mut params, ASKED + 12, 0x218);
        let list = list(&params, 0).unwrap();
        assert_eq!(list.address, 0x218_4c65_fc10);
        let mut entries = vec![0u8; list.bytes];
        for (i, clock) in clocks_asked.iter().enumerate() {
            put(&mut entries, i * ENTRY, *clock);
        }
        let status = clocks(&mut params, 0, &mut entries, ranges);
        assert_eq!((status, word(&params, 0)), (NvStatus::OK, 1));
        let words = |e: &[u8; ENTRY]| core::array::from_fn(|i| word(e, i * 4));
        (
            entries.as_chunks().0.iter().map(words).collect(),
            word(&params, ASKED + 4),
        )
    }

    const DOWN: u32 = 0xfff0_bdc0;

    #[test]
    fn the_states_and_the_clocks() {
        let get = |ranges: &[u8]| {
            let mut params = [0u8; INFO_BYTES];
            assert_eq!(info(&mut params, ranges), NvStatus::OK);
            core::array::from_fn::<u32, 7, _>(|i| word(&params, i * 4))
        };
        assert_eq!(
            get(&rtx_4060()),
            [0x26, 0x101, 0xe00, 0xa, 0x38_007f, 0, 0x11]
        );
        assert_eq!(get(&pro_4000()), [0x26, 2, 0xe00, 8, 0x38_005f, 0, 0x11]);
        let mut params = [0u8; INFO_BYTES];
        assert_eq!(info(&mut params, &[]), NvStatus::NOT_SUPPORTED);
        assert!(known(INFO, INFO_BYTES) && known(CLOCKS, CLOCKS_BYTES));
        assert!(!known(CLOCKS, INFO_BYTES) && !known(RANGES, RANGES_BYTES));
    }

    #[test]
    fn the_clocks_of_an_rtx_4060() {
        let all = [1, 2, 4, 8, 0x10, 0x20, 0x40, 0x8_0000, 0x10_0000, 0x20_0000];
        let (list, flags) = ask(&rtx_4060(), 1, &all);
        assert_eq!(flags, 1);
        let expected = [
            [1, 1, 2, 210_000, 3_105_000, 0, 0, 0, 0, DOWN, 1_000_000],
            [2, 0, 2, 1_290_000, 2_760_000, 0, 0, 0, 0, 0, 0],
            [4, 0, 2, 1_230_000, 2_565_000, 0, 0, 0, 0, 0, 0],
            [8, 0, 2, 450_000, 810_000, 0, 0, 0, 0, 0, 0],
            [
                0x10, 1, 2, 8_501_000, 8_501_000, 0, 0, 0, 0, DOWN, 3_000_000,
            ],
            [0x20, 0, 2, 1_290_000, 1_350_000, 0, 0, 0, 0, 0, 0],
            [0x40, 0, 2, 675_000, 1_350_000, 0, 0, 0, 0, 0, 0],
            [0x8_0000, 0, 0, 540_000, 0, 0, 0, 0, 0, 0, 0],
            [0x10_0000, 0, 2, 1_185_000, 2_415_000, 0, 0, 0, 0, 0, 0],
            [0x20_0000, 0, 2, 4, 4, 0, 0, 0, 0, 0, 0],
        ];
        assert_eq!(list, expected);
        // Only the highest state is for tuning tools.
        let (list, flags) = ask(&rtx_4060(), 0x100, &[1, 0x10]);
        assert_eq!((flags, list[0][1], list[1][1]), (0xc, 0, 0));
        assert_eq!(list[1][9..], [DOWN, 3_000_000]);
    }

    #[test]
    fn the_maker_of_the_board_added_something() {
        let clocks = [1, 2, 4, 8, 0x10_0000];
        let khz = |bit| {
            let (list, flags) = ask(&rtx_3050(), bit, &clocks);
            let khz: Vec<_> = list.iter().map(|e| (e[3], e[4])).collect();
            (khz, flags)
        };
        let p0 = vec![
            (225_000, 2_115_000),
            (615_000, 2_115_000),
            (540_000, 1_875_000),
            (450_000, 810_000),
            (570_000, 1_965_000),
        ];
        assert_eq!(khz(1), (p0, 1));
        let p5 = vec![
            (210_000, 2_100_000),
            (600_000, 2_100_000),
            (525_000, 1_860_000),
            (450_000, 540_000),
            (555_000, 1_950_000),
        ];
        assert_eq!(khz(0x20), (p5, 0xe));
    }

    #[test]
    fn the_clocks_of_an_rtx_pro_4000() {
        let all = [1, 2, 4, 8, 0x10, 0x40, 0x8_0000, 0x10_0000, 0x20_0000];
        let (list, flags) = ask(&pro_4000(), 2, &all);
        assert_eq!(flags, 0);
        let khz: Vec<_> = list.iter().map(|e| (e[2], e[3], e[4])).collect();
        let expected = [
            (2, 180_000, 3_090_000),
            (2, 885_000, 3_090_000),
            (2, 660_000, 3_090_000),
            (2, 540_000, 1_080_000),
            (2, 13_365_000, 13_365_000),
            (2, 675_000, 1_620_000),
            (2, 540_000, 3_090_000),
            (2, 600_000, 3_090_000),
            (2, 5, 5),
        ];
        assert_eq!(khz, expected);
    }

    #[test]
    fn only_what_fits_is_answered() {
        let mut params = [0u8; CLOCKS_BYTES];
        assert_eq!(asked(&params), None);
        put(&mut params, 4, 16);
        put(&mut params, 8, 10);
        assert_eq!(asked(&params), Some((16, 10)));
        assert_eq!(list(&params, 15).map(|l| l.bytes), Some(MOST));
        assert_eq!(list(&params, 16), None);
        // A state that the card does not have, and a clock that it does not have.
        put(&mut params, ASKED, 4);
        let mut entries = [0u8; ENTRY];
        let ranges = rtx_4060();
        assert_eq!(
            clocks(&mut params, 0, &mut entries, &ranges),
            NvStatus::INVALID_ARGUMENT
        );
        put(&mut params, ASKED, 1);
        put(&mut entries, 0, 0x80);
        assert_eq!(
            clocks(&mut params, 0, &mut entries, &ranges),
            NvStatus::INVALID_ARGUMENT
        );
        for (at, value) in [(4, 17), (8, 11), (0x0c, 1)] {
            let mut other = params;
            put(&mut other, at, value);
            assert_eq!(asked(&other), None);
        }
    }

    /// P0 of the RTX 3050, whose graphics clock has 15 MHz more than NVIDIA gave it, with the lists of 621.47.
    #[test]
    fn the_clocks_of_one_state() {
        // The clock, its kind for GSP-RM, and the lowest, the highest and the usual kHz, all without the addition.
        const CLOCKS: [(u32, u32, [u32; 3]); 10] = [
            (0x1, 0xb, [210_000, 2_100_000, 420_000]),
            (0x2, 0xb, [600_000, 2_100_000, 975_000]),
            (0x10, 0xb, [7_001_000, 7_001_000, 7_001_000]),
            (0x4, 0xb, [525_000, 1_860_000, 855_000]),
            (0x8, 0xb, [450_000, 810_000, 450_000]),
            (0x10_0000, 0xb, [555_000, 1_950_000, 900_000]),
            (0x8_0000, FIXED, [540_000, 540_000, 540_000]),
            (0x40, 0xb, [675_000, 1_350_000, 1_067_000]),
            (0x20_0000, 0xb, [4, 4, 4]),
            (0x20, 0xb, [585_000, 1_350_000, 960_000]),
        ];
        let more = |clock: u32| if clock < 4 { 15_000 } else { 0 };
        let mut ranges = vec![0u8; RANGES_BYTES];
        for (i, value) in [4, 1, HIGHEST].into_iter().enumerate() {
            put(&mut ranges, FIRST + i * 4, value);
        }
        for (i, (clock, kind, khz)) in CLOCKS.into_iter().enumerate() {
            let at = FIRST + RECORDS + i * RECORD;
            put(&mut ranges, at, kind);
            for (k, khz) in khz.into_iter().enumerate() {
                put(&mut ranges, at + 4 + k * 8, khz);
                put(&mut ranges, at + 8 + k * 8, khz + more(clock));
            }
        }
        let mut params = [0u8; STATE_CLOCKS_BYTES];
        let words = [1, 0, 10, 0, 0x4c65_fc10, 0x218, 0x4c65_fe10, 0x219];
        for (i, value) in words.into_iter().enumerate() {
            put(&mut params, i * 4, value);
        }
        let lists = [0, 1].map(|which| state_list(&params, which).unwrap());
        assert_eq!(lists.map(|list| list.bytes), [160, 160]);
        assert_eq!(
            lists.map(|list| list.address),
            [0x218_4c65_fc10, 0x219_4c65_fe10]
        );
        assert_eq!(state_list(&params, 2), None);
        for which in [0, 1] {
            let mut entries = vec![0u8; 160];
            for (i, (clock, ..)) in CLOCKS.into_iter().enumerate() {
                put(&mut entries, i * PAIR, clock);
            }
            let status = state_clocks(&mut params, which, &mut entries, &ranges);
            assert_eq!((status, word(&params, 4)), (NvStatus::OK, 4));
            for (i, (clock, kind, [low, high, usual])) in CLOCKS.into_iter().enumerate() {
                let entry: [u32; 4] = core::array::from_fn(|k| word(&entries, i * PAIR + k * 4));
                // The usual clocks 4 and 100000h go with the graphics clock, their ranges do not.
                let goes = matches!(clock, 0x4 | 0x10_0000);
                let expected = if which == 0 {
                    [clock, 0, usual + if goes { 15_000 } else { more(clock) }, 0]
                } else {
                    let kind = if kind == FIXED { 0 } else { 2 };
                    [clock, kind, low + more(clock), high + more(clock)]
                };
                assert_eq!(entry, expected);
            }
        }
        put(&mut params, 0, 2);
        let mut entries = [0u8; PAIR];
        for bit in [2, 1] {
            // Neither a state that the card does not have, nor a clock without a number.
            put(&mut params, 0, bit);
            let status = state_clocks(&mut params, 0, &mut entries, &ranges);
            assert_eq!(status, NvStatus::INVALID_ARGUMENT);
        }
        put(&mut params, 8, 11);
        assert_eq!(state_list(&params, 0), None);
    }
}
