//! `NV2080_CTRL_CMD_BUS_GET_INFO_V2`: what the driver on the PC adds to the answer of GSP-RM. The firmware knows neither the bus
//! number nor the config space of the card, and leaves those entries at 0. nvidia-smi then shows a link of generation 1 (it takes
//! the generation from entry 2dh) with an unknown width (entries 3 and 7).

/// The PCI Express link as the config space of the card has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub capabilities: u32,
    /// Control in the low half, status in the high one: the speed and the width right now.
    pub status: u32,
    /// Device Capabilities 2.
    pub device: u32,
    /// The same two of the port above the card, from [`Self::below`].
    pub(super) port: Option<(u32, u32)>,
}

impl Link {
    /// Goes through the list of capabilities; `word` reads the config space at an offset.
    pub fn read(word: impl Fn(u32) -> Option<u32>) -> Option<Self> {
        let mut at = word(0x34)? & 0xfc;
        for _ in 0..48 {
            if at < 0x40 {
                return None;
            }
            let head = word(at)?;
            if head == u32::MAX {
                return None;
            }
            if head & 0xff == 0x10 {
                return Some(Self {
                    capabilities: word(at + 0x0c)?,
                    status: word(at + 0x10)?,
                    device: word(at + 0x24).unwrap_or(0),
                    port: None,
                });
            }
            at = head >> 8 & 0xfc;
        }
        None
    }

    /// Which atomic operations the card carries out for others on the bus: `NV2080_CTRL_CMD_BUS_GET_PCIE_CPL_ATOMICS_CAPS` has bits
    /// for FETCHADD, SWAP and CAS with 32 and with 64 bits, and for CAS with 128 bits.
    pub fn atomics(self) -> u32 {
        [(7, 0x15), (8, 0x2a), (9, 0x40)]
            .into_iter()
            .filter(|(bit, _)| self.device >> bit & 1 != 0)
            .fold(0, |bits, (_, operations)| bits | operations)
    }

    /// With the port above, when it is known.
    pub fn below(self, port: Option<Self>) -> Self {
        Self {
            port: port.map(|p| (p.capabilities, p.status)),
            ..self
        }
    }

    /// The card itself (3, 7), the port above it (6, 0ah), the root port (4, 8) and the board: without a PCI Express switch the card
    /// and the board are the same, and so are both ports.
    fn entry(self, index: u32, value: u32) -> u32 {
        /// Speed and width: always the same at both ends of a link.
        const NOW: u32 = 0x03ff_0000;
        match (index, self.port) {
            (0x03 | 0x05 | 0x16, _) => self.capabilities,
            (0x07 | 0x09 | 0x17, _) => self.status,
            (0x04 | 0x06, Some((capabilities, _))) => capabilities,
            (0x08 | 0x0a, Some((_, status))) => status & !NOW | self.status & NOW,
            // NVAPI reads the width between the card and the PC here. The port also says that the link is there (bit 29).
            (0x0a, None) if value == 0 => self.status & (0x1000_0040 | NOW) | 1 << 29,
            // Generations as numbers from 0: what the PC allows (bits 12 to 15), right now (16 to 19) and of the card (20 to 23).
            (0x14 | 0x2d | 0x2f | 0x30, port) => {
                let now = (self.status >> 16 & 0xf).saturating_sub(1);
                let value = value & !0x000f_0000 | now << 16;
                let Some((above, _)) = port else { return value };
                let best = (above & 0xf).min(self.capabilities & 0xf);
                value & !0x0000_f000 | best.saturating_sub(1) << 12
            }
            _ => value,
        }
    }
}

const BUS_NUMBER: u32 = 0x0f;

/// `params`: the number of entries, then pairs of index and value. `gpu_id` has the bus number in its second byte.
pub fn finish(params: &mut [u8], gpu_id: u32, link: Option<Link>) {
    let Some((count, entries)) = params.split_first_chunk_mut::<4>() else {
        return;
    };
    let count = (u32::from_le_bytes(*count) as usize).min(entries.len() / 8);
    finish_entries(&mut entries[..8 * count], gpu_id, link);
}

/// The pairs alone.
pub fn finish_entries(entries: &mut [u8], gpu_id: u32, link: Option<Link>) {
    for entry in entries.as_chunks_mut::<8>().0 {
        let (index, value) = entry.split_at_mut(4);
        let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let v = match (word(index), link) {
            (BUS_NUMBER, _) => gpu_id >> 8 & 0xff,
            (index, Some(link)) => link.entry(index, word(value)),
            (_, None) => continue,
        };
        value.copy_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// The config space of an RTX 4060 as far as it matters: power management at 60h, MSI at 68h, PCI Express at 78h.
    fn config(at: u32) -> Option<u32> {
        Some(match at {
            0x34 => 0x60,
            0x60 => 0x0003_6801,
            0x68 => 0x0080_7805,
            0x78 => 0x0012_0010,
            0x84 => 0x0045_6884,
            0x88 => 0x1084_0140,
            0x9c => 0x0007_0993,
            _ => 0,
        })
    }

    #[test]
    fn the_link_of_the_card() {
        let link = Link::read(config).unwrap();
        assert_eq!(link.capabilities & 0xf, 4);
        assert_eq!(
            (link.capabilities >> 4 & 0x3f, link.status >> 20 & 0x3f),
            (8, 8)
        );
        assert_eq!(link.atomics(), 0x3f);
        let with = |device: u32| Link { device, ..link }.atomics();
        assert_eq!([with(0x80), with(0x100), with(0x200)], [0x15, 0x2a, 0x40]);
        assert_eq!(Link::read(|_| Some(0)), None);
        assert_eq!(Link::read(|_| Some(u32::MAX)), None);
        assert_eq!(Link::read(|_| None), None);
        // A list that goes in a circle ends.
        assert_eq!(
            Link::read(|at| Some(if at == 0x34 { 0x40 } else { 0x4001 })),
            None
        );
    }

    #[test]
    fn only_what_the_firmware_cannot_know() {
        let mut p: Vec<u8> = [5u32, 3, 0, 0x0f, 0, 0x2d, 0x30_3000, 7, 0, 0x14, 77, 3, 5]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let words = |p: &[u8]| -> Vec<u32> {
            let words = p.as_chunks::<4>().0.iter();
            words.map(|b| u32::from_le_bytes(*b)).collect()
        };
        let mut same = p.clone();
        finish(&mut same, 0x0b00, None);
        assert_eq!(words(&same)[..7], [5, 3, 0, 0x0f, 0x0b, 0x2d, 0x30_3000]);
        finish(&mut p, 0x0b00, Link::read(config));
        assert_eq!(words(&p)[..5], [5, 3, 0x0045_6884, 0x0f, 0x0b]);
        // The link runs at generation 4 now, as it is written by the stock driver.
        assert_eq!(words(&p)[5..9], [0x2d, 0x33_3000, 7, 0x1084_0140]);
        // The sixth pair is behind the count.
        assert_eq!(words(&p)[9..], [0x14, 0x3_004d, 3, 5]);
        finish(&mut p[..3], 0, None);
        // Eight lanes above the card; an answer of the firmware stays.
        let link = Link::read(config).unwrap();
        assert_eq!(link.entry(0x0a, 0), 0x3084_0040);
        assert_eq!(link.entry(0x0a, 7), 7);
    }

    #[test]
    fn with_the_port_above() {
        let card = Link::read(config).unwrap();
        let port = |capabilities, status| {
            let port = Link {
                capabilities,
                status,
                device: 0,
                port: None,
            };
            card.below(Some(port))
        };
        // An RTX 4060 below a port of generation 5, as with the stock driver; the port was read before the link sped up.
        let link = port(0x0272_6085, 0xf081_0040);
        assert_eq!([4, 6].map(|i| link.entry(i, 0)), [0x0272_6085; 2]);
        assert_eq!([8, 0x0a].map(|i| link.entry(i, 7)), [0xf084_0040; 2]);
        assert_eq!(link.entry(0x2d, 0x30_0000), 0x33_3000);
        // The PC allows generation 3 only.
        assert_eq!(
            port(0x0261_ad03, 0xd103_0040).entry(0x14, 0x33_3000),
            0x33_2000
        );
        assert_eq!(card.below(None), card);
    }
}
