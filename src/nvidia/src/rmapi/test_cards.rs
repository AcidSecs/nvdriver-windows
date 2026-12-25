//! For the tests: six cards whose owners have read the private data of the adapter with the stock driver, and what GSP-RM says on
//! them. The driver was 621.47, and 621.24 on the RTX 3060 Ti. The values of that card are from onepercentlows, those of the
//! RTX 3050 8GB from matiasblancor, those of the RTX 4090 from Olif (PR #87) and those of the RTX 2060 SUPER from FrcJules. The stock
//! driver puts the answers of GSP-RM there as they are.

extern crate std;
use super::board::{board, Board, Clocks, QUESTIONS};
use crate::gpu::{
    chip_arch::{ArchFamily, BootId},
    gsp_rpc::GspAbiVersion,
    ProbedIdentity,
};
use std::{vec, vec::Vec};

pub struct Card {
    pub device: u16,
    pub chip: u32,
    pub family: ArchFamily,
    pub name: &'static [u8],
    /// KiB of memory, width of the memory bus, bytes of the L2 cache.
    pub memory: [u32; 3],
    /// The clusters that are there, and the units of each one.
    pub clusters: u32,
    pub units: &'static [u32],
    /// Bytes 21 and 22 of `NV0080_CTRL_CMD_GR_GET_CAPS_V2`, the only ones that differ.
    pub caps: [u8; 2],
    pub depth: [u32; 10],
    pub depth_buffer: u32,
    pub clocks: Clocks,
    /// Base, boost, memory. The base clock is 0 where nobody has read it.
    pub rated: [u32; 3],
    /// Tenths of a degree in `DXGK_ADAPTER_PERFDATACAPS`, where somebody has read them.
    pub temperatures: Option<(u32, u32)>,
    /// The numbers of the encoders.
    pub encoders: &'static [u32],
    /// What the private data has there, as (place, value).
    pub words: &'static [(usize, u32)],
}

/// Entry `index` of `NV2080_CTRL_GR_INFO` in the private data.
const fn gr(index: usize, value: u32) -> (usize, u32) {
    (0x01eb + index * 8 + 4, value)
}

pub static CARDS: [Card; 6] = [
    Card {
        device: 0x2489,
        chip: 0x174,
        family: ArchFamily::Ampere,
        name: b"NVIDIA GeForce RTX 3060 Ti",
        memory: [8192 << 10, 256, 3 << 20],
        clusters: 0x3e,
        units: &[0, 0xe, 0xf, 0xf, 0xf, 0xf],
        caps: [0xc0, 5],
        depth: [304, 32, 4864, 5120, 160, 224, 1344, 16, 304, 64],
        depth_buffer: 0xc_8a00,
        clocks: Clocks {
            compute_graphics: 2_100_000,
            compute_memory: 6_801_000,
            compute_video: 1_950_000,
            memory: 7_001_000,
            video: 900_000,
        },
        rated: [1_410_000, 1_755_000, 7_001_000],
        temperatures: Some((930, 830)),
        encoders: &[0x1b],
        words: &[
            gr(0x07, 5),
            gr(0x08, 0x26),
            gr(0x09, 0x13),
            gr(0x0c, 0x806),
            gr(0x14, 7),
            gr(0x1d, 0x1300),
            gr(0x22, 0x26),
            gr(0x23, 0x98),
            gr(0x36, 7),
            gr(0x37, 9),
            (0x00c0, 2_100_000),
            (0x00c4, 6_801_000),
            (0x00c8, 1_950_000),
            (0x00cc, 1_755_000),
            (0x00d0, 7_001_000),
            (0x00d4, 900_000),
            (0x18bb, 0x3e),
            (0x18db, 0),
            (0x18df, 0xe),
            (0x18e3, 0xf),
            (0x18e7, 0xf),
            (0x18eb, 0xf),
            (0x18ef, 0xf),
            (0x18f3, 0),
            (0x1adb, 1),
            (0x1adf, 2),
            (0x1ae3, 3),
            (0x1ae7, 4),
            (0x1aeb, 5),
            (0x1aef, 0),
            (0x6fc3, 0xc_8a00),
            (0x6fcb, 304),
            (0x6fef, 64),
        ],
    },
    // The one with 8 GB.
    Card {
        device: 0x2507,
        chip: 0x176,
        family: ArchFamily::Ampere,
        name: b"NVIDIA GeForce RTX 3050",
        memory: [8192 << 10, 128, 0x18_0000],
        clusters: 5,
        units: &[0x1f, 0, 0x1f],
        caps: [0xc0, 5],
        depth: [160, 32, 2048, 5120, 64, 224, 1344, 16, 160, 64],
        depth_buffer: 0x5_0400,
        clocks: Clocks {
            compute_graphics: 2_100_000,
            compute_memory: 6_801_000,
            compute_video: 1_950_000,
            memory: 7_001_000,
            video: 900_000,
        },
        rated: [1_552_000, 1_777_000, 7_001_000],
        temperatures: Some((920, 830)),
        encoders: &[0x1b],
        words: &[
            gr(0x07, 2),
            gr(0x08, 0x14),
            gr(0x09, 0xa),
            gr(0x0c, 0x806),
            gr(0x14, 7),
            gr(0x1d, 0xa00),
            gr(0x22, 0x14),
            gr(0x23, 0x50),
            gr(0x36, 7),
            gr(0x37, 9),
            (0x00c0, 0x20_0b20),
            (0x00c4, 0x67_c668),
            (0x00c8, 0x1d_c130),
            (0x00cc, 0x1b_1d68),
            (0x00d0, 0x6a_d3a8),
            (0x00d4, 0xd_bba0),
            (0x18bb, 5),
            (0x18db, 0x1f),
            (0x18df, 0),
            (0x18e3, 0x1f),
            (0x1adb, 0),
            (0x1adf, 2),
            (0x1ae3, 0),
            (0x6fc3, 0x5_0400),
            (0x6fcb, 160),
            (0x6fd7, 5120),
        ],
    },
    // The one with 12 GB (GA102), read by Horizon82 on stock 621.47.
    Card {
        device: 0x220a,
        chip: 0x172,
        family: ArchFamily::Ampere,
        name: b"NVIDIA GeForce RTX 3080",
        memory: [12288 << 10, 384, 0x60_0000],
        clusters: 0x6f,
        units: &[0x1f, 0x3f, 0x3f, 0x3f, 0, 0x3f, 0x3f],
        caps_21: 0xc0,
        depth: [560, 32, 5973, 5120, 192, 224, 1344, 16, 560, 64],
        depth_buffer: 0xf_0c00,
        clocks: Clocks {
            compute_graphics: 2_100_000,
            compute_memory: 9_251_000,
            compute_video: 1_950_000,
            memory: 9_501_000,
            video: 1_215_000,
        },
        rated: [1_260_000, 1_860_000, 9_501_000],
        temperatures: None,
        encoders: &[0x1b],
        words: &[
            gr(0x07, 6),
            gr(0x08, 0x46),
            gr(0x09, 0x23),
            gr(0x0c, 0x806),
            gr(0x14, 7),
            gr(0x1d, 0x2300),
            gr(0x22, 0x46),
            gr(0x23, 0x118),
            gr(0x36, 7),
            gr(0x37, 9),
            (0x00c0, 2_100_000),
            (0x00c4, 9_251_000),
            (0x00c8, 1_950_000),
            (0x00cc, 1_860_000),
            (0x00d0, 9_501_000),
            (0x00d4, 1_215_000),
            (0x18bb, 0x6f),
            (0x18db, 0x1f),
            (0x18df, 0x3f),
            (0x18e3, 0x3f),
            (0x18e7, 0x3f),
            (0x18eb, 0),
            (0x18ef, 0x3f),
            (0x18f3, 0x3f),
            (0x18f7, 0),
            (0x1adb, 0),
            (0x1adf, 1),
            (0x1ae3, 2),
            (0x1ae7, 3),
            (0x1aeb, 5),
            (0x1aef, 6),
            (0x1af3, 0),
            (0x6fc3, 0xf_0c00),
            (0x6fcb, 560),
            (0x6fd3, 5973),
        ],
    },
    // The one with 6 GB.
    Card {
        device: 0x2584,
        chip: 0x177,
        family: ArchFamily::Ampere,
        name: b"NVIDIA GeForce RTX 3050",
        memory: [6144 << 10, 96, 0x18_0000],
        clusters: 3,
        units: &[0x1e, 0x1f],
        caps: [0x40, 5],
        depth: [144, 32, 1843, 5120, 64, 224, 1344, 16, 144, 64],
        depth_buffer: 0x5_0400,
        clocks: Clocks {
            compute_graphics: 2_115_000,
            compute_memory: 6_801_000,
            compute_video: 1_950_000,
            memory: 7_001_000,
            video: 900_000,
        },
        rated: [1_042_000, 1_477_000, 7_001_000],
        temperatures: Some((920, 830)),
        encoders: &[0x1b],
        words: &[
            gr(0x07, 2),
            gr(0x08, 0x12),
            gr(0x09, 9),
            gr(0x0c, 0x806),
            gr(0x14, 7),
            gr(0x1d, 0x900),
            gr(0x22, 0x12),
            gr(0x23, 0x48),
            gr(0x36, 7),
            gr(0x37, 9),
            (0x00c0, 2_115_000),
            (0x00c4, 6_801_000),
            (0x00c8, 1_950_000),
            (0x00cc, 1_477_000),
            (0x00d0, 7_001_000),
            (0x00d4, 900_000),
            (0x18bb, 3),
            (0x18db, 0x1e),
            (0x18df, 0x1f),
            (0x18e3, 0),
            (0x1adb, 0),
            (0x1adf, 1),
            (0x1ae3, 0),
            (0x6fc3, 0x5_0400),
            (0x6fcb, 144),
            (0x6fd3, 1843),
        ],
    },
    Card {
        device: 0x2684,
        chip: 0x192,
        family: ArchFamily::Ada,
        name: b"NVIDIA GeForce RTX 4090",
        memory: [24_564 << 10, 384, 72 << 20],
        clusters: 0xffe,
        units: &[
            0, 0x3e, 0x3e, 0x3f, 0x3f, 0x3f, 0x3f, 0x3f, 0x3f, 0x3f, 0x3f, 0x3f,
        ],
        caps: [0x40, 5],
        depth: [1024, 32, 10922, 5120, 352, 384, 2304, 16, 1024, 64],
        depth_buffer: 0x1b_9600,
        clocks: Clocks {
            compute_graphics: 3_105_000,
            compute_memory: 10_251_000,
            compute_video: 2_415_000,
            memory: 10_501_000,
            video: 1_185_000,
        },
        rated: [0, 2_520_000, 10_501_000],
        temperatures: None,
        encoders: &[0x1c, 0x1d],
        words: &[
            gr(0x07, 0xb),
            gr(0x08, 0x80),
            gr(0x09, 0x40),
            gr(0x0c, 0x809),
            gr(0x14, 0xc),
            gr(0x1d, 0x4000),
            gr(0x22, 0x80),
            gr(0x23, 0x200),
            gr(0x36, 0xc),
            gr(0x37, 5),
            (0x00c0, 3_105_000),
            (0x00c4, 10_251_000),
            (0x00c8, 2_415_000),
            (0x00cc, 2_520_000),
            (0x00d0, 10_501_000),
            (0x00d4, 1_185_000),
            (0x18bb, 0xffe),
            (0x18db, 0),
            (0x18df, 0x3e),
            (0x18e3, 0x3e),
            (0x18e7, 0x3f),
            (0x1907, 0x3f),
            (0x1adb, 1),
            (0x1b03, 0xb),
            (0x6fc3, 0x1b_9600),
            (0x6fcb, 1024),
            (0x6fdf, 384),
        ],
    },
    Card {
        device: 0x2882,
        chip: 0x197,
        family: ArchFamily::Ada,
        name: b"NVIDIA GeForce RTX 4060",
        memory: [8188 << 10, 128, 24 << 20],
        clusters: 7,
        units: &[0xf, 0xf, 0xf],
        caps: [0x40, 5],
        depth: [192, 32, 3072, 5120, 96, 384, 2304, 16, 192, 64],
        depth_buffer: 0x7_8600,
        clocks: Clocks {
            compute_graphics: 3_105_000,
            compute_memory: 8_251_000,
            compute_video: 2_415_000,
            memory: 8_501_000,
            video: 1_185_000,
        },
        rated: [1_830_000, 2_475_000, 8_501_000],
        temperatures: Some((900, 830)),
        encoders: &[0x1b],
        words: &[
            gr(0x07, 3),
            gr(0x08, 0x18),
            gr(0x09, 0xc),
            gr(0x0c, 0x809),
            gr(0x14, 0xc),
            gr(0x1d, 0xc00),
            gr(0x22, 0x18),
            gr(0x23, 0x60),
            gr(0x36, 0xc),
            gr(0x37, 5),
            (0x00c0, 3_105_000),
            (0x00c4, 8_251_000),
            (0x00c8, 2_415_000),
            (0x00cc, 2_475_000),
            (0x00d0, 8_501_000),
            (0x00d4, 1_185_000),
            (0x18bb, 7),
            (0x18db, 0xf),
            (0x18df, 0xf),
            (0x18e3, 0xf),
            (0x1adb, 0),
            (0x1adf, 1),
            (0x1ae3, 2),
            (0x6fc3, 0x7_8600),
            (0x6fcb, 192),
            (0x6fdf, 384),
        ],
    },
    Card {
        device: 0x1f06,
        chip: 0x166,
        family: ArchFamily::Turing,
        name: b"NVIDIA GeForce RTX 2060 SUPER",
        memory: [8192 << 10, 256, 4 << 20],
        clusters: 7,
        units: &[0x3f, 0x3b, 0x3f],
        caps: [0xa0, 0x0f],
        depth: [272, 32, 2901, 5120, 96, 192, 1152, 16, 272, 64],
        depth_buffer: 0x7_8600,
        clocks: Clocks {
            compute_graphics: 2_115_000,
            compute_memory: 6_801_000,
            compute_video: 1_950_000,
            memory: 7_001_000,
            video: 555_000,
        },
        rated: [0, 1_665_000, 7_001_000],
        temperatures: None,
        encoders: &[0x1b],
        words: &[
            gr(0x07, 3),
            gr(0x08, 0x22),
            gr(0x09, 0x11),
            gr(0x0c, 0x705),
            gr(0x0d, 0x20),
            gr(0x14, 6),
            gr(0x1b, 0x10),
            gr(0x1d, 0x880),
            gr(0x22, 0x22),
            gr(0x23, 0x110),
            gr(0x24, 0),
            gr(0x25, 0x10),
            gr(0x36, 0),
            (0x00c0, 2_115_000),
            (0x00c4, 6_801_000),
            (0x00c8, 1_950_000),
            (0x00cc, 1_665_000),
            (0x00d0, 7_001_000),
            (0x00d4, 555_000),
            (0x18bb, 7),
            (0x18db, 0x3f),
            (0x18df, 0x3b),
            (0x18e3, 0x3f),
            (0x1ae3, 2),
            (0x6fc3, 0x7_8600),
            (0x6fcb, 272),
            (0x6fd3, 2901),
        ],
    },
];

/// The entries of `NV2080_CTRL_GR_INFO` that are the same on all of them.
const SHARED: [(u32, u32); 35] = [
    (0x00, 0x1),
    (0x03, 0x200),
    (0x05, 0x10),
    (0x0d, 0x30),
    (0x0e, 0x20),
    (0x0f, 0xa0),
    (0x10, 0xa0),
    (0x11, 0x20),
    (0x12, 0x20),
    (0x15, 0x6),
    (0x16, 0x4),
    (0x17, 0x6),
    (0x18, 0x1),
    (0x19, 0x8),
    (0x1a, 0x1),
    (0x1b, 0x6),
    (0x1c, 0x3),
    (0x1e, 0x2),
    (0x1f, 0x8),
    (0x20, 0x2),
    (0x21, 0x2),
    (0x24, 0x1),
    (0x25, 0xc),
    (0x26, 0x8),
    (0x27, 0x1),
    (0x28, 0x2),
    (0x29, 0x2),
    (0x2a, 0x8),
    (0x2b, 0x1),
    (0x2c, 0x40),
    (0x2d, 0x2),
    (0x2e, 0x40),
    (0x32, 0x4),
    (0x34, 0xf),
    (0x35, 0x1),
];

/// Bytes 0 to 20 of `NV0080_CTRL_CMD_GR_GET_CAPS_V2`. The next two are those of the card.
const CAPS: [u8; 21] = [
    0xb0, 0x62, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0x10, 1, 8, 0, 0x10, 0x10, 0, 0, 0, 4,
];

impl Card {
    pub fn identity(&self) -> ProbedIdentity {
        identity(self.chip, self.family)
    }

    fn graphics(&self) -> Vec<(u32, u32)> {
        let units: u32 = self.units.iter().map(|u| u.count_ones()).sum();
        let (lanes, warps, generation): (_, _, &[_]) = match self.family {
            // Some entries of the others are 0 here.
            ArchFamily::Turing => (
                64,
                8,
                &[
                    (0x0c, 0x705),
                    (0x0d, 0x20),
                    (0x14, 6),
                    (0x15, 8),
                    (0x1b, 0x10),
                    (0x1f, 4),
                    (0x24, 0),
                    (0x25, 0x10),
                    (0x27, 0),
                    (0x29, 0),
                    (0x32, 0),
                ],
            ),
            ArchFamily::Ada => (
                128,
                4,
                &[(0x0c, 0x809), (0x14, 0xc), (0x36, 0xc), (0x37, 5)],
            ),
            _ => (128, 4, &[(0x0c, 0x806), (0x14, 7), (0x36, 7), (0x37, 9)]),
        };
        let own = [
            (0x07, self.clusters.count_ones()),
            (0x08, units * 2),
            (0x09, units),
            (0x1d, units * 2 * lanes),
            (0x22, units * 2),
            (0x23, units * 2 * warps),
        ];
        let generation = generation.iter().copied();
        SHARED.into_iter().chain(generation).chain(own).collect()
    }

    /// What GSP-RM leaves in the parameters `p` of question `cmd`.
    fn reply(&self, cmd: u32, p: &mut [u8]) {
        let mut put = |at: usize, value: u32| p[at..at + 4].copy_from_slice(&value.to_le_bytes());
        match cmd {
            0x2080_1303 => {
                for (index, value) in [7, 0x0b, 0x1b].into_iter().zip(self.memory) {
                    put(4 + index * 8 + 4, value);
                }
            }
            0x2080_1823 => {}
            0x2080_0a2a => {
                for index in 0..63u32 {
                    put(index as usize * 8, index);
                }
                for (index, value) in self.graphics() {
                    put(index as usize * 8 + 4, value);
                }
            }
            0x2080_0a1f => {
                p[..21].copy_from_slice(&CAPS);
                p[21..23].copy_from_slice(&self.caps);
            }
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
            0x2080_0a32 => put(8 * 8, self.depth_buffer),
            0x2080_a0a7 => {
                // State, its bit, and clock, field, kHz.
                let c = self.clocks;
                let p2 = [
                    (0, 0x10, c.compute_graphics),
                    (2, 0x10, c.compute_memory),
                    (5, 0x10, c.compute_video),
                ];
                let p0 = [
                    (0, 0x10, c.compute_graphics),
                    (2, 0x10, c.memory),
                    (5, 0x14, c.video),
                ];
                for (state, bit, clocks) in [(4, 4, p2), (6, 1, p0)] {
                    let at = 0x0c + state * 0x228;
                    put(at, 4);
                    put(at + 4, bit);
                    for (clock, field, khz) in clocks {
                        put(at + 0x14 + clock * 0x1c + field, khz);
                    }
                }
            }
            0x2080_0170 => {
                // The fifth copy engine is only in the list of GSP-RM, except on Turing, which has no engine for optical flow.
                let others = [1, 9, 0xa, 0xb, 0xc, 0xd, 0x13, 0x22, 0x26, 0x33];
                let turing = usize::from(self.family == ArchFamily::Turing);
                let others = &others[..others.len() - turing];
                put(0, (others.len() + self.encoders.len()) as u32);
                for (i, &engine) in others.iter().chain(self.encoders).enumerate() {
                    put(4 + i * 4, engine);
                }
            }
            0x2080_0110 => p[4..4 + self.name.len()].copy_from_slice(self.name),
            0x2080_852a => {
                if let Some((highest, held)) = self.temperatures {
                    put(0x10, 0x00ff_02ff);
                    put(0x38 + 0x10, highest / 10 * 256);
                    put(0x38 + 2 * 0x6c + 0x0c, held / 10 * 256);
                }
            }
            0x2080_a026 => {
                let boost = usize::from(p[1] == 4);
                let mut put =
                    |at: usize, value: u32| p[at..at + 4].copy_from_slice(&value.to_le_bytes());
                put(0x1c, self.rated[boost]);
                put(0x2c, self.rated[2]);
            }
            _ => panic!("{cmd:08x}"),
        }
    }
}

/// Asks all questions on this card, as the kernel driver does.
pub fn answer(card: &Card, board: &Board) {
    board.set_pci_ids(u32::from(card.device) << 16 | 0x10de, 0x4107_1458);
    board.forget();
    for question in &QUESTIONS {
        let mut p = vec![0u8; question.bytes];
        (question.ask)(&mut p);
        card.reply(question.cmd, &mut p);
        (question.learn)(board, &p);
    }
    assert!(board.settle());
}

pub fn identity(chip: u32, arch_family: ArchFamily) -> ProbedIdentity {
    let (boot0, boot42) = ((chip << 20) | 0xa1, (chip << 20) | (0xa1 << 12));
    ProbedIdentity {
        card: 0,
        boot0,
        boot42,
        boot_id: BootId::decode(boot0, boot42),
        arch_family,
        gsp_abi: GspAbiVersion::R620,
        gsp_firmware: Some("gsp_ga10x.bin"),
    }
}

/// The card with this device number is the one of the running test.
pub fn start(device: u16) -> ProbedIdentity {
    let card = CARDS.iter().find(|card| card.device == device).unwrap();
    answer(card, board(None));
    card.identity()
}
