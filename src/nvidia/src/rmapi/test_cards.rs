//! For the tests: an RTX PRO 4000 Blackwell, as the stock driver 621.47 has it in the private data of the adapter, and what GSP-RM
//! says on it. The stock driver puts the answers of GSP-RM there as they are.

extern crate std;
use super::board::{Board, Clocks, QUESTIONS};
use crate::gpu::{
    chip_arch::{ArchFamily, BootId},
    gsp_rpc::GspAbiVersion,
    ProbedIdentity,
};
use std::vec;

pub struct Card {
    /// Device and vendor, subsystem and its vendor.
    pub pci: [u32; 2],
    pub chip: u32,
    pub name: &'static [u8],
    pub chip_name: &'static [u8],
    /// KiB of memory, width of the memory bus, bytes of the L2 cache.
    pub memory: [u32; 3],
    /// The clusters that are there, and the units of each one.
    pub clusters: u32,
    pub units: &'static [u32],
    /// `NV2080_CTRL_GR_INFO` from 0 on.
    pub graphics: [u32; 63],
    pub caps: [u8; 23],
    pub depth: [u32; 10],
    pub depth_buffer: [u32; 2],
    pub clocks: Clocks,
    /// Base, boost, memory.
    pub rated: [u32; 3],
    /// Tenths of a degree in `DXGK_ADAPTER_PERFDATACAPS`.
    pub temperatures: (u32, u32),
    /// What the private data has there, as (place, value).
    pub words: &'static [(usize, u32)],
}

pub static CARDS: [Card; 1] = [Card {
    pci: [0x2c34_10de, 0x2052_1028],
    chip: 0x1b3,
    name: b"NVIDIA RTX PRO 4000 Blackwell\0",
    chip_name: b"GB203GL-A\0",
    memory: [0x017e_4c00, 192, 48 << 20],
    clusters: 0x7e,
    units: &[0, 0x3e, 0x3f, 0x3f, 0x3f, 0x3f, 0x3f],
    graphics: [
        8, 0, 0, 0x200, 0, 0x10, 0, 6, 70, 35, 0, 0, 0xa04, 0x30, 0x20, 0xa0, 0xa0, 0x20, 0x20, 0,
        0xc, 8, 4, 8, 1, 8, 1, 8, 4, 0x2300, 2, 2, 2, 4, 70, 0x118, 4, 0x10, 8, 1, 2, 2, 8, 1,
        0x40, 2, 0x40, 0x10, 0xc, 8, 4, 2, 0xf, 2, 6, 8, 0xc, 4, 1, 0, 0, 0, 0,
    ],
    caps: [
        0xb0, 0x2e, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0x10, 1, 8, 0, 0x10, 0x10, 0, 0x80, 0, 4, 0, 0,
    ],
    depth: [560, 32, 5973, 5120, 192, 384, 2304, 16, 560, 64],
    depth_buffer: [0xf_0c00, 0x1000],
    clocks: Clocks {
        highest: [3_090_000, 14_001_000, 3_090_000],
        compute: [3_090_000, 13_365_000, 3_090_000],
        video: 600_000,
    },
    rated: [1_230_000, 2_055_000, 14_001_000],
    temperatures: (900, 0),
    words: &[
        (0x00b4, 3_090_000),
        (0x00b8, 14_001_000),
        (0x00bc, 3_090_000),
        (0x00c0, 3_090_000),
        (0x00c4, 13_365_000),
        (0x00c8, 3_090_000),
        (0x00cc, 2_055_000),
        (0x00d0, 14_001_000),
        (0x00d4, 600_000),
        (0x01ef, 8),
        (0x0227, 6),
        (0x022f, 70),
        (0x024f, 0xa04),
        (0x02d7, 0x2300),
        (0x18bb, 0x7e),
        (0x18db, 0),
        (0x18df, 0x3e),
        (0x18e3, 0x3f),
        (0x18f3, 0x3f),
        (0x18f7, 0),
        (0x1adb, 1),
        (0x1aef, 6),
        (0x1af3, 0),
        (0x6fc3, 0xf_0c00),
        (0x6fc7, 0x1000),
        (0x6fcb, 560),
        (0x6fd3, 5973),
        (0x6fef, 64),
    ],
}];

impl Card {
    pub fn identity(&self) -> ProbedIdentity {
        let (boot0, boot42) = ((self.chip << 20) | 0xa1, (self.chip << 20) | (0xa1 << 12));
        ProbedIdentity {
            boot0,
            boot42,
            boot_id: BootId::decode(boot0, boot42),
            arch_family: ArchFamily::Blackwell2,
            gsp_abi: GspAbiVersion::R620,
            gsp_firmware: Some("gsp_ga10x.bin"),
        }
    }

    /// What GSP-RM leaves in the parameters `p` of question `cmd`.
    fn reply(&self, cmd: u32, p: &mut [u8]) {
        let boost = usize::from(p[1] == 4);
        let mut put = |at: usize, value: u32| p[at..at + 4].copy_from_slice(&value.to_le_bytes());
        match cmd {
            0x2080_1303 => {
                for (index, value) in [7, 0x0b, 0x1b].into_iter().zip(self.memory) {
                    put(4 + index * 8 + 4, value);
                }
            }
            0x2080_1823 => {}
            0x2080_0a2a => {
                for (index, value) in self.graphics.into_iter().enumerate() {
                    put(index * 8, index as u32);
                    put(index * 8 + 4, value);
                }
            }
            0x2080_0a1f => p[..23].copy_from_slice(&self.caps),
            0x2080_0a26 => {
                put(0, self.clusters);
                for (i, units) in self.units.iter().enumerate() {
                    put(4 + i * 4, *units);
                }
            }
            0x2080_0a2c => {
                for (i, value) in self.depth.into_iter().enumerate() {
                    put(i * 4, value);
                }
            }
            0x2080_0a32 => {
                put(8 * 8, self.depth_buffer[0]);
                put(8 * 8 + 4, self.depth_buffer[1]);
            }
            0x2080_a0a7 => {
                // Entry, its bit, and the records 0, 2 and 4: graphics, memory and video. The state below P0 is P1.
                let Clocks {
                    highest,
                    compute,
                    video,
                } = self.clocks;
                for (entry, bit, clocks) in [(0, 0x100, compute), (5, 2, compute), (6, 1, highest)]
                {
                    let at = 0x0c + entry * 0x228;
                    put(at, 8);
                    put(at + 4, bit);
                    for (i, khz) in clocks.into_iter().enumerate() {
                        put(at + 0x14 + i * 2 * 0x1c + 0x10, khz);
                    }
                    put(at + 0x14 + 4 * 0x1c + 0x14, video);
                }
            }
            0x2080_0110 => p[4..4 + self.name.len()].copy_from_slice(self.name),
            0x2080_0111 => p[..self.chip_name.len()].copy_from_slice(self.chip_name),
            // No limit for noise. The second one is that of the memory.
            0x2080_852a => {
                put(0x10, 0x0004_ffff);
                put(0x38 + 0x10, self.temperatures.0 / 10 * 256);
                put(0x38 + 0x6c + 0x10, 105 * 256);
            }
            0x2080_a026 => {
                put(0x1c, self.rated[boost]);
                put(0x2c, self.rated[2]);
            }
            _ => panic!("{cmd:08x}"),
        }
    }

    /// Asks all questions on this card, as the kernel driver does.
    pub fn board(&self) -> Board {
        let mut board = Board::UNKNOWN;
        board.set_pci_ids(self.pci[0], self.pci[1]);
        for question in &QUESTIONS {
            let mut p = vec![0u8; question.bytes];
            (question.ask)(&mut p);
            self.reply(question.cmd, &mut p);
            (question.learn)(&mut board, &p);
        }
        assert!(board.settle());
        board
    }
}
