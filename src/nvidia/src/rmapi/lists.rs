//! RM controls whose entries are in the memory of the program: `nvapi64.dll` 621.47 asks them for the version of the BIOS, for
//! the clocks of a card and for its load. Pure logic; the kernel driver copies the entries. The answers are those of 621.47 on
//! an RTX 4060, an RTX 3050 6GB and an RTX PRO 4000 Blackwell.

use super::load::{Load, PERIOD_US};
use nv_win_abi::NvStatus;

/// `NV2080_CTRL_CMD_BIOS_GET_INFO`: pairs of index and value.
const BIOS_INFO: u32 = 0x2080_0802;
/// Which clocks of the chip are behind the clocks that NVAPI knows (graphics, memory, video).
const PUBLIC_CLOCKS: u32 = 0x2080_900a;
/// The graphics and memory clocks that are on the box, by kind: [`BASE`] or [`BOOST`].
const RATED_CLOCKS: u32 = 0x2080_a016;
const BOOST: u32 = 0x400;
const BASE: u32 = 0x800;
/// How busy the card is in percent, by the clock behind it.
pub const LOADS: u32 = 0x2080_a040;

/// Longest list, in bytes.
pub const MOST: usize = 256;

/// The list of a control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct List {
    pub address: u64,
    pub bytes: usize,
}

/// What the kernel driver knows about the card.
#[derive(Clone, Copy, Debug)]
pub struct Card {
    pub device: u16,
    /// Five bytes, the most significant first.
    pub bios: Option<[u8; 5]>,
    /// Only for [`LOADS`].
    pub load: Option<Load>,
}

/// Base and boost clock of the graphics engine and the memory clock, in kHz.
const fn rated(device: u16) -> Option<[u32; 3]> {
    Some(match device {
        0x2882 => [1_830_000, 2_475_000, 8_501_000],
        0x2489 => [1_410_000, 1_755_000, 7_001_000],
        0x2584 => [1_042_000, 1_477_000, 7_001_000],
        0x2c34 => [1_230_000, 2_055_000, 14_001_000],
        _ => return None,
    })
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn put(b: &mut [u8], at: usize, value: u32) {
    if let Some(b) = b.get_mut(at..at + 4) {
        b.copy_from_slice(&value.to_le_bytes());
    }
}

/// The list that belongs to control `cmd` with these parameters. `None`: this module has no answer for this card.
pub fn find(cmd: u32, params: &[u8], card: &Card) -> Option<List> {
    let (size, count_at, address_at, entry) = match cmd {
        BIOS_INFO if card.bios.is_some() => (0x10, 0x00, 0x08, 8),
        PUBLIC_CLOCKS => (0x10, 0x04, 0x08, 16),
        LOADS if card.load.is_some() => (0x28, 0x00, 0x08, 16),
        RATED_CLOCKS if rated(card.device).is_some() && matches!(word(params, 0), BASE | BOOST) => {
            (0x20, 0x10, 0x18, 16)
        }
        _ => return None,
    };
    let bytes = (word(params, count_at) as usize).checked_mul(entry)?;
    (params.len() == size && (1..=MOST).contains(&bytes)).then(|| List {
        address: u64::from(word(params, address_at + 4)) << 32
            | u64::from(word(params, address_at)),
        bytes,
    })
}

/// Fills in the entries of a list from [`find`], and what comes back in the parameters.
pub fn answer(cmd: u32, params: &mut [u8], entries: &mut [u8], card: &Card) -> NvStatus {
    match cmd {
        BIOS_INFO => {
            let Some([a, b, c, d, oem]) = card.bios else {
                return NvStatus::NOT_SUPPORTED;
            };
            for entry in entries.as_chunks_mut::<8>().0 {
                let value = match word(entry, 0) {
                    0 => u32::from_be_bytes([a, b, c, d]),
                    1 => u32::from(oem),
                    _ => return NvStatus::INVALID_ARGUMENT,
                };
                put(entry, 4, value);
            }
        }
        PUBLIC_CLOCKS => {
            for entry in entries.as_chunks_mut::<16>().0 {
                let clock = match word(entry, 0) {
                    1 => 1,
                    4 => 0x10,
                    8 => 0x10_0000,
                    _ => return NvStatus::INVALID_ARGUMENT,
                };
                put(entry, 4, clock);
                put(entry, 8, 1);
                put(entry, 12, 100);
            }
        }
        RATED_CLOCKS => {
            let Some([base, boost, memory]) = rated(card.device) else {
                return NvStatus::NOT_SUPPORTED;
            };
            let boosted = word(params, 0) == BOOST;
            for entry in entries.as_chunks_mut::<16>().0 {
                let khz = match word(entry, 0) {
                    1 if boosted => boost,
                    1 => base,
                    0x10 => memory,
                    _ => return NvStatus::INVALID_ARGUMENT,
                };
                put(entry, 4, 0);
                put(entry, 8, khz);
                put(entry, 12, 0);
            }
            put(params, 0x04, 1 + u32::from(boosted));
            put(params, 0x08, word(params, 0x08) | 4);
            put(params, 0x0c, 1);
        }
        LOADS => {
            let Some(load) = card.load else {
                return NvStatus::NOT_SUPPORTED;
            };
            for entry in entries.as_chunks_mut::<16>().0 {
                let percent = match word(entry, 0) {
                    0x1000 => load.graphics,
                    0x10 => load.memory,
                    0x10_0000 => load.video,
                    // The bus. The samples do not have it.
                    0x20 => 0,
                    _ => return NvStatus::INVALID_ARGUMENT,
                };
                put(entry, 4, percent);
            }
            put(params, 0x20, PERIOD_US);
            put(params, 0x24, 0);
        }
        _ => return NvStatus::NOT_SUPPORTED,
    }
    NvStatus::OK
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const RTX_4060: Card = Card {
        device: 0x2882,
        bios: Some([0x95, 0x07, 0x36, 0x00, 0xd9]),
        load: None,
    };

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// The parameters and the entries as 621.47 leaves them.
    fn ask(cmd: u32, params: &[u32], entries: &[u32], card: &Card) -> Option<(Vec<u8>, Vec<u8>)> {
        let (mut p, mut e) = (bytes(params), bytes(entries));
        let list = find(cmd, &p, card)?;
        assert_eq!((list.address, list.bytes), (0x4b_0c7e_c298, e.len()));
        (answer(cmd, &mut p, &mut e, card) == NvStatus::OK).then_some((p, e))
    }

    #[test]
    fn the_version_of_the_bios() {
        let params = [1, 0, 0x0c7e_c298, 0x4b];
        let get = |index| ask(BIOS_INFO, &params, &[index, 0], &RTX_4060).unwrap().1;
        assert_eq!(get(1), bytes(&[1, 0xd9]));
        assert_eq!(get(0), bytes(&[0, 0x9507_3600]));
        assert!(ask(BIOS_INFO, &params, &[7, 0], &RTX_4060).is_none());
        let unknown = Card {
            bios: None,
            ..RTX_4060
        };
        assert_eq!(find(BIOS_INFO, &bytes(&params), &unknown), None);
    }

    #[test]
    fn the_clocks_that_nvapi_knows() {
        let params = [0, 3, 0x0c7e_c298, 0x4b];
        let entries = [1, 0, 0, 0, 4, 0, 0, 0, 8, 0, 0, 0];
        let (p, e) = ask(PUBLIC_CLOCKS, &params, &entries, &RTX_4060).unwrap();
        assert_eq!(p, bytes(&params));
        let clocks = [1, 1, 1, 100, 4, 0x10, 1, 100, 8, 0x10_0000, 1, 100];
        assert_eq!(e, bytes(&clocks));
    }

    #[test]
    fn the_clocks_on_the_box() {
        let entries = [1, 0, 0, 0, 0x10, 0, 0, 0];
        for (kind, number, khz) in [(BASE, 1, 0x1b_ec70), (BOOST, 2, 0x25_c3f8)] {
            let params = [kind, 0, 0x1000_0000, 0, 2, 0, 0x0c7e_c298, 0x4b];
            let (p, e) = ask(RATED_CLOCKS, &params, &entries, &RTX_4060).unwrap();
            let out = [kind, number, 0x1000_0004, 1, 2, 0, 0x0c7e_c298, 0x4b];
            assert_eq!(p, bytes(&out));
            assert_eq!(e, bytes(&[1, 0, khz, 0, 0x10, 0, 0x81_b708, 0]));
            // Nobody has read them from other boards yet.
            let other = Card {
                device: 0x2684,
                ..RTX_4060
            };
            assert_eq!(find(RATED_CLOCKS, &bytes(&params), &other), None);
        }
        let other_kind = [0x200, 0, 0x1000_0000, 0, 2, 0, 0x0c7e_c298, 0x4b];
        assert_eq!(find(RATED_CLOCKS, &bytes(&other_kind), &RTX_4060), None);
    }

    #[test]
    fn the_load() {
        let mut params = [4, 0, 0x0c7e_c298, 0x4b, 0, 0, 0, 0, 0, 7];
        let entries = [
            0x1000, 0, 0, 0, 0x10, 0, 0, 0, 0x10_0000, 0, 0, 0, 0x20, 0, 0, 0,
        ];
        assert_eq!(ask(LOADS, &params, &entries, &RTX_4060), None);
        let busy = Card {
            load: Some(Load {
                graphics: 81,
                memory: 46,
                video: 3,
            }),
            ..RTX_4060
        };
        let (p, e) = ask(LOADS, &params, &entries, &busy).unwrap();
        params[8..].copy_from_slice(&[200_000, 0]);
        assert_eq!(p, bytes(&params));
        let used = [
            0x1000, 81, 0, 0, 0x10, 46, 0, 0, 0x10_0000, 3, 0, 0, 0x20, 0, 0, 0,
        ];
        assert_eq!(e, bytes(&used));
    }

    #[test]
    fn no_list_is_longer_than_the_buffer() {
        let of = |count: u32| find(PUBLIC_CLOCKS, &bytes(&[0, count, 0x1000, 0]), &RTX_4060);
        assert_eq!(of(16).map(|l| l.bytes), Some(MOST));
        for count in [0, 17, u32::MAX] {
            assert_eq!(of(count), None);
        }
        assert_eq!(find(PUBLIC_CLOCKS, &[0; 0x0f], &RTX_4060), None);
    }
}
