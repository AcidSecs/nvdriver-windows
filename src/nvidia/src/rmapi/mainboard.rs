//! The PC around the card, as the config space of its PCI devices shows it: the chipset and the port above the card. Both are in
//! the private data of an adapter. `nvwgf2umx.dll` keeps the UPLOAD heaps of Direct3D 12 in system memory when the chipset is one
//! of Intel (621.47 0x180a6c384), and nvidia-smi takes from there which generation of PCI Express the slot can do.

use super::bus_info::Link;
use nv_win_abi::wddm::UMDRIVERPRIVATE_SIZE_621;

/// What stock has when it knows no chipset, for example in a virtual machine.
const NONE: u32 = u32::MAX;
const INTEL: u32 = 0x8086;
/// Bridges of Intel that stock marks with bit 0 of the flags: trouble with a BAR as big as the video memory.
const MARKED: [u16; 16] = [
    0x4381, 0x4385, 0x7a04, 0x7a82, 0x7a84, 0x7d06, 0x7d1a, 0x7d1b, 0x7d1c, 0x7d2a, 0x7d2d, 0x7d2e,
    0x7d2f, 0x7d30, 0x7d35, 0x7d67,
];
const HOST_BRIDGE: u32 = 0x0600;
const ISA_BRIDGE: u32 = 0x0601;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mainboard {
    /// Vendor in the low half, device in the high one.
    chipset: u32,
    marked: bool,
    port: Option<Link>,
}

impl Mainboard {
    pub const UNKNOWN: Self = Self {
        chipset: NONE,
        marked: false,
        port: None,
    };

    /// `bus`: where the card is. `word` reads the config space (bus, device, function, offset), and gives `None` where nothing is.
    /// Not for a virtual machine, which shows the bridges that its host made up.
    pub fn read(bus: u8, word: impl Fn(u8, u8, u8, u32) -> Option<u32>) -> Self {
        let functions = |bus: u8, device: u8| {
            // Bit 23: the device has more than one function.
            let more = word(bus, device, 0, 0x0c).is_some_and(|v| v & 0x80_0000 != 0);
            0..if more { 8 } else { 1 }
        };
        let mut board = Self::UNKNOWN;
        for device in 0..32 {
            for function in functions(0, device) {
                let (Some(id), Some(class)) =
                    (word(0, device, function, 0), word(0, device, function, 8))
                else {
                    continue;
                };
                // The bridge to ISA names the chipset of a desktop PC, the first host bridge any other.
                let isa = class >> 16 == ISA_BRIDGE;
                if isa || class >> 16 == HOST_BRIDGE && board.chipset == NONE {
                    board.chipset = id;
                    board.marked |= id & 0xffff == INTEL && MARKED.contains(&((id >> 16) as u16));
                }
            }
        }
        // The bridge whose second bus is the one of the card. Its own bus always has a lower number.
        board.port = (0..bus).find_map(|above| {
            (0..32).find_map(|device| {
                functions(above, device).find_map(|function| {
                    let at = |offset| word(above, device, function, offset);
                    let bridge = at(0x0c)? >> 16 & 0x7f == 1;
                    (bridge && at(0x18)? >> 8 & 0xff == u32::from(bus))
                        .then(|| Link::read(at))
                        .flatten()
                })
            })
        });
        board
    }

    /// The link of the card with what the port above it says.
    pub fn complete(&self, link: Option<Link>) -> Option<Link> {
        link.map(|link| link.below(self.port))
    }

    /// The chipset and its flags in the private data. Stock always sets bit 1 of them.
    pub fn write(&self, out: &mut [u8]) {
        if out.len() == UMDRIVERPRIVATE_SIZE_621 {
            out[0xe4..0xe8].copy_from_slice(&self.chipset.to_le_bytes());
            out[0xe8..0xec].copy_from_slice(&(2 | u32::from(self.marked)).to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    /// A PC with an Intel Z790, cards on the buses 1 and 2, and one behind a switch on bus 5.
    fn z790(bus: u8, device: u8, function: u8, offset: u32) -> Option<u32> {
        // Identity, class, header type, buses, status of the link.
        let (id, class, header, buses, status) = match (bus, device, function) {
            (0, 0, 0) => (0xa700_8086, 0x0600, 0, 0, 0),
            (0, 1, 0) => (0xa70d_8086, 0x0604, 0x81, 0x01_0100, 0xf084),
            (0, 1, 1) => (0xa72d_8086, 0x0604, 0x81, 0x02_0200, 0xf043),
            (0, 0x1c, 0) => (0x7a38_8086, 0x0604, 1, 0x05_0300, 0x7011),
            (0, 0x1f, 0) => (0x7a04_8086, 0x0601, 0x80, 0, 0),
            (3, 0, 0) => (0x1234_1b21, 0x0604, 1, 0x04_0403, 0x7012),
            (4, 7, 0) => (0x1234_1b21, 0x0604, 1, 0x05_0504, 0x7022),
            _ => return None,
        };
        Some(match offset {
            0 => id,
            8 => class << 16 | 0x11,
            0x0c => header << 16,
            0x18 => buses,
            0x34 => 0x40,
            0x40 => 0x0142_0010,
            0x4c => 0x0272_6085,
            0x50 => status << 16 | 0x40,
            _ => 0,
        })
    }

    #[test]
    fn the_chipset_and_the_port_above() {
        let board = Mainboard::read(2, z790);
        assert_eq!((board.chipset, board.marked), (0x7a04_8086, true));
        let port = |bus| Mainboard::read(bus, z790).port.map(|p| p.status >> 16);
        assert_eq!(
            [1, 2, 5].map(port),
            [Some(0xf084), Some(0xf043), Some(0x7022)]
        );
        assert_eq!(port(9), None);
        let mut out = std::vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        board.write(&mut out);
        // As on the PC with these three cards and the stock driver.
        assert_eq!(out[0xe4..0xec], [0x86, 0x80, 0x04, 0x7a, 3, 0, 0, 0]);
        Mainboard::UNKNOWN.write(&mut out);
        assert_eq!(out[0xe4..0xec], [0xff, 0xff, 0xff, 0xff, 2, 0, 0, 0]);
        let mut short = [0u8; 0x40d];
        board.write(&mut short);
        assert_eq!(short, [0; 0x40d]);
    }

    #[test]
    fn other_boards() {
        // AMD: a host bridge and a bridge to ISA. Without the second one the first counts.
        let amd = |isa: bool| {
            Mainboard::read(1, move |bus, device, function, offset| {
                let (id, class) = match (bus, device, function) {
                    (0, 0, 0) => (0x14d8_1022, 0x0600),
                    (0, 0x14, 0) if isa => (0x790e_1022, 0x0601),
                    _ => return None,
                };
                Some(match offset {
                    0 => id,
                    8 => class << 16,
                    _ => 0,
                })
            })
        };
        assert_eq!((amd(true).chipset, amd(true).marked), (0x790e_1022, false));
        assert_eq!((amd(false).chipset, amd(false).port), (0x14d8_1022, None));
        assert_eq!(Mainboard::read(1, |_, _, _, _| None), Mainboard::UNKNOWN);
    }
}
