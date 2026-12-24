//! What the started board says about itself. No table can hold every card: NVIDIA switches off other units on each of them, and they
//! have other memory and other clocks. GSP-RM knows all of it. NVIDIA's libraries do not ask, they read it in the private data of the
//! adapter, where the stock driver has put the same answers.

use super::{info_tables, pstates};
use info_tables::{BUS_COUNT, BUS_QUESTION, FB_COUNT, FB_QUESTION};

/// Entries of `NV2080_CTRL_GR_INFO`.
const GRAPHICS: usize = 63;
/// Fields of `NV2080_CTRL_GR_GET_ZCULL_INFO_PARAMS`.
const DEPTH: usize = 10;
/// Clusters (GPCs) that a chip of this generation can have.
const CLUSTERS: usize = 12;
/// `NV0080_CTRL_GR_CAPS_TBL_SIZE`.
const CAPS: usize = 23;
/// Bytes of a name in `NV2080_CTRL_GPU_GET_NAME_STRING_PARAMS`, with the 0 at its end.
pub const NAME: usize = 64;

/// Which clocks of [`rated`] are meant.
const BOOST: u32 = 0x400;
const BASE: u32 = 0x800;

/// What the driver asks GSP-RM at the start.
pub struct Question {
    pub cmd: u32,
    pub bytes: usize,
    pub ask: fn(&mut [u8]),
    pub learn: fn(&mut Board, &[u8]),
}

const fn question(cmd: u32, bytes: usize, learn: fn(&mut Board, &[u8])) -> Question {
    Question {
        cmd,
        bytes,
        ask: |_| {},
        learn,
    }
}

/// First `NV2080_CTRL_CMD_FB_GET_INFO_V2` and `NV2080_CTRL_CMD_BUS_GET_INFO_V2`. The next five are
/// `NV2080_CTRL_CMD_INTERNAL_STATIC_KGR_GET_INFO`, `..._CAPS`, `..._FLOORSWEEPING_MASKS`, `..._ZCULL_INFO` and
/// `..._CONTEXT_BUFFERS_INFO`. The answers have room for eight graphics engines, and the first one is ours. Then
/// `NV2080_CTRL_CMD_PERF_PSTATES_GET_INFO`, `NV2080_CTRL_CMD_GPU_GET_NAME_STRING` and `..._SHORT_NAME_STRING`, the limits of the
/// temperature as nvidia-smi asks for them, and the clocks on the box.
pub static QUESTIONS: [Question; 13] = [
    Question {
        cmd: 0x2080_1303,
        bytes: FB_QUESTION,
        ask: info_tables::question::<FB_COUNT>,
        learn: |board, reply| learn_list(&mut board.memory, reply),
    },
    Question {
        cmd: 0x2080_1823,
        bytes: BUS_QUESTION,
        ask: info_tables::question::<BUS_COUNT>,
        learn: |board, reply| learn_list(&mut board.bus, reply),
    },
    question(0x2080_0a2a, 0xfc0, Board::learn_graphics),
    question(0x2080_0a1f, 0xb8, Board::learn_caps),
    question(0x2080_0a26, 0x2c80, Board::learn_clusters),
    question(0x2080_0a2c, 0x140, Board::learn_depth),
    question(0x2080_0a32, 0x680, Board::learn_buffers),
    question(pstates::RANGES, pstates::RANGES_BYTES, Board::learn_clocks),
    question(0x2080_0110, 4 + NAME, |board, reply| {
        // Flags (0 is ASCII), then the name.
        board.name = text(reply.get(4..).unwrap_or_default());
    }),
    question(0x2080_0111, NAME, |board, reply| board.chip = text(reply)),
    question(0x2080_852a, 0x6f8, Board::learn_limits),
    rated(|p| ask_rated(p, BASE)),
    rated(|p| ask_rated(p, BOOST)),
];

/// 621.47 makes this out of control 2080_a016, whose list is in the memory of the program: which clocks, flags and a count, then a
/// clock and its kHz four times.
const fn rated(ask: fn(&mut [u8])) -> Question {
    Question {
        cmd: 0x2080_a026,
        bytes: 0x214,
        ask,
        learn: Board::learn_rated,
    }
}

const RATED_LIST: usize = 0x14;

fn ask_rated(p: &mut [u8], which: u32) {
    const GRAPHICS_CLOCK: u32 = 1;
    const MEMORY_CLOCK: u32 = 0x10;
    let words = [
        (0x00, which),
        (0x08, 0x1000_0000),
        (0x10, 2),
        (RATED_LIST, GRAPHICS_CLOCK),
        (RATED_LIST + 0x10, MEMORY_CLOCK),
    ];
    for (at, value) in words {
        put(p, at, value);
    }
}

/// Graphics, memory and video in kHz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clocks {
    /// The highest ones of P0.
    pub highest: [u32; 3],
    /// The highest ones of P1, the state in which CUDA works on these chips.
    pub compute: [u32; 3],
    /// Where the video clock starts in P0.
    pub video: u32,
}

/// All answers together. The memory of a new adapter is all 0, which is a board that has not said anything.
#[derive(Clone)]
pub struct Board {
    known: bool,
    /// `NV2080_CTRL_FB_INFO` and `NV2080_CTRL_BUS_INFO`.
    memory: [u32; FB_COUNT],
    bus: [u32; BUS_COUNT],
    graphics: [u32; GRAPHICS],
    caps: [u8; CAPS],
    clusters: u32,
    units: [u32; CLUSTERS],
    depth: [u32; DEPTH],
    /// Bytes and alignment.
    depth_buffer: [u32; 2],
    clocks: Clocks,
    /// Base, boost, memory.
    rated: [u32; 3],
    /// The highest temperature, and the one that the fan holds.
    limits: [u32; 2],
    name: [u8; NAME],
    chip: [u8; NAME],
    /// Device and vendor, subsystem and its vendor, from the config space.
    pci: [u32; 2],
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

/// Always with a 0 at its end.
fn text(from: &[u8]) -> [u8; NAME] {
    let mut text = [0; NAME];
    for (to, from) in text[..NAME - 1].iter_mut().zip(from) {
        *to = *from;
    }
    text
}

fn learn_list(list: &mut [u32], reply: &[u8]) {
    for (slot, value) in list.iter_mut().zip(info_tables::answer(reply)) {
        *slot = value;
    }
}

impl Board {
    pub const UNKNOWN: Self = Self {
        known: false,
        memory: [0; FB_COUNT],
        bus: [0; BUS_COUNT],
        graphics: [0; GRAPHICS],
        caps: [0; CAPS],
        clusters: 0,
        units: [0; CLUSTERS],
        depth: [0; DEPTH],
        depth_buffer: [0; 2],
        clocks: Clocks {
            highest: [0; 3],
            compute: [0; 3],
            video: 0,
        },
        rated: [0; 3],
        limits: [0; 2],
        name: [0; NAME],
        chip: [0; NAME],
        pci: [0; 2],
    };

    /// Whether GSP-RM has named the memory, the shader units and the depth buffers. Without them none of this counts, and the driver
    /// keeps to the values of a GB202.
    pub fn known(&self) -> bool {
        self.known
    }

    /// Call it when all questions have been asked.
    pub fn settle(&mut self) -> bool {
        // Clusters, processors, and units of two processors.
        let units = [7, 8, 9].iter().all(|&i| self.graphics[i] != 0);
        self.known = units && self.clusters != 0 && self.memory_kib() != 0 && self.depth[0] != 0;
        self.known
    }

    /// Before the questions of the next start.
    pub fn forget(&mut self) {
        self.known = false;
    }

    fn learn_graphics(&mut self, reply: &[u8]) {
        for entry in reply.as_chunks::<8>().0.iter().take(GRAPHICS) {
            if let Some(slot) = self.graphics.get_mut(word(entry, 0) as usize) {
                *slot = word(entry, 4);
            }
        }
    }

    fn learn_caps(&mut self, reply: &[u8]) {
        for (slot, value) in self.caps.iter_mut().zip(reply) {
            *slot = *value;
        }
    }

    fn learn_clusters(&mut self, reply: &[u8]) {
        self.clusters = word(reply, 0);
        for (i, slot) in self.units.iter_mut().enumerate() {
            *slot = word(reply, 4 + i * 4);
        }
    }

    fn learn_depth(&mut self, reply: &[u8]) {
        for (i, slot) in self.depth.iter_mut().enumerate() {
            *slot = word(reply, i * 4);
        }
    }

    /// Size and alignment for each buffer. `NV0080_CTRL_FIFO_GET_ENGINE_CONTEXT_PROPERTIES_ENGINE_ID_GRAPHICS_ZCULL` is 8.
    fn learn_buffers(&mut self, reply: &[u8]) {
        self.depth_buffer = [word(reply, 8 * 8), word(reply, 8 * 8 + 4)];
    }

    /// See [`pstates::main_clocks`].
    fn learn_clocks(&mut self, reply: &[u8]) {
        const HIGHEST: usize = 0x10;
        const USUAL: usize = 0x14;
        let [top, below] = [0, 1].map(|rank| pstates::main_clocks(reply, rank).unwrap_or_default());
        self.clocks = Clocks {
            highest: top.map(|clock| word(clock, HIGHEST)),
            compute: below.map(|clock| word(clock, HIGHEST)),
            video: word(top[2], USUAL),
        };
    }

    fn learn_rated(&mut self, reply: &[u8]) {
        let graphics = usize::from(word(reply, 0) == BOOST);
        self.rated[graphics] = word(reply, RATED_LIST + 0x08);
        self.rated[2] = word(reply, RATED_LIST + 0x18);
    }

    /// From 38h on 6ch bytes for each limit, with its lowest, set and highest value at +8 as degrees in 24.8 bits. The first one is
    /// that of the chip. Byte 11h names the one for the noise of the fan, ffh when the card has none.
    fn learn_limits(&mut self, reply: &[u8]) {
        let degrees = |limit: u8, field: usize| {
            let value = word(reply, 0x38 + usize::from(limit) * 0x6c + 8 + field * 4);
            value.saturating_mul(10) / 256
        };
        let noise = reply.get(0x11).copied().filter(|&limit| limit != 0xff);
        self.limits = [degrees(0, 2), noise.map_or(0, |limit| degrees(limit, 1))];
    }

    /// The memory of the card in KiB.
    pub fn memory_kib(&self) -> u32 {
        self.memory[7]
    }

    /// The width of the memory bus in bits.
    pub fn memory_bus(&self) -> u32 {
        self.memory[0x0b]
    }

    /// Entry `index` of `NV2080_CTRL_GR_INFO`.
    pub fn graphics(&self, index: u32) -> u32 {
        self.graphics
            .get(index as usize)
            .copied()
            .unwrap_or_default()
    }

    /// `NV2080_CTRL_CMD_GR_GET_CAPS_V2`.
    pub fn caps(&self) -> &[u8; CAPS] {
        &self.caps
    }

    /// A bit for each cluster that is there.
    pub fn clusters(&self) -> u32 {
        self.clusters
    }

    pub fn clocks(&self) -> Clocks {
        self.clocks
    }

    /// Base and boost clock of the graphics engine and the memory clock as they are on the box, in kHz.
    pub fn rated(&self) -> Option<[u32; 3]> {
        (!self.rated.contains(&0)).then_some(self.rated)
    }

    /// The highest temperature and the one that the fan holds, in tenths of a degree. The second one is 0 on a card without it.
    pub fn temperatures(&self) -> Option<(u32, u32)> {
        let [highest, held] = self.limits;
        (highest != 0).then_some((highest, held))
    }

    /// The name on the box, with zeros behind it.
    pub fn name(&self) -> Option<&[u8; NAME]> {
        (self.name[0] != 0).then_some(&self.name)
    }

    /// The name of the chip with zeros behind it, such as `GB202-A`.
    pub fn chip(&self) -> Option<&[u8; NAME]> {
        (self.chip[0] != 0).then_some(&self.chip)
    }

    /// Whether this is a card for workstations or servers, and no GeForce. False for one that is not known.
    pub fn is_professional(&self) -> bool {
        self.name()
            .is_some_and(|name| !name.windows(7).any(|part| part == b"GeForce"))
    }

    /// Dwords 0 and 2ch of the config space. Anything but a function of NVIDIA clears them.
    pub fn set_pci_ids(&mut self, id: u32, subsystem: u32) {
        let ok = id & 0xffff == 0x10de && subsystem != 0 && subsystem != u32::MAX;
        self.pci = if ok { [id, subsystem] } else { [0; 2] };
    }

    /// The number of the card and that of its maker's version (each with the vendor in the low half), `None` while unknown.
    pub fn pci_ids(&self) -> Option<[u32; 2]> {
        (self.pci[0] != 0).then_some(self.pci)
    }

    /// Writes all that the libraries read about the units, the memory, the bus and the clocks into the private data of 621.47. The
    /// clocks of this moment (+a8h) are those on the box, and the link is not in it.
    pub fn write(&self, out: &mut [u8]) {
        const GRAPHICS_AT: usize = 0x01eb;
        for (index, value) in self.graphics.iter().enumerate() {
            put(out, GRAPHICS_AT + index * 8, index as u32);
            put(out, GRAPHICS_AT + index * 8 + 4, *value);
        }
        const CAPS_AT: usize = 0x012c;
        if let Some(caps) = out.get_mut(CAPS_AT..CAPS_AT + CAPS) {
            caps.copy_from_slice(&self.caps);
        }
        let boost = match self.rated[1] {
            0 => self.clocks.highest[0],
            khz => khz,
        };
        let usual = [boost, self.clocks.highest[1], self.clocks.video];
        let rows = [
            (0x00a8, usual),
            (0x00b4, self.clocks.highest),
            (0x00c0, self.clocks.compute),
            (0x00cc, usual),
        ];
        for (at, row) in rows {
            for (i, khz) in row.into_iter().enumerate() {
                put(out, at + i * 4, khz);
            }
        }
        const DEPTH_AT: usize = 0x6fc3;
        for (i, value) in self.depth_buffer.iter().chain(&self.depth).enumerate() {
            put(out, DEPTH_AT + i * 4, *value);
        }
        // The clusters that are there, the units of each cluster, and the numbers of the clusters one after the other.
        put(out, 0x18bb, self.clusters);
        let mut next = 0x1adb;
        for (i, units) in self.units.iter().enumerate() {
            put(out, 0x18db + i * 4, *units);
            if self.clusters >> i & 1 != 0 {
                put(out, next, i as u32);
                next += 4;
            }
        }
        info_tables::write(&self.memory, &self.bus, out);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::super::test_cards::CARDS;
    use super::*;
    use std::vec;

    #[test]
    fn every_card_has_its_own_units_and_clocks() {
        for card in &CARDS {
            let mut board = card.board();
            assert!(board.known());
            assert_eq!(board.clocks(), card.clocks);
            assert_eq!(board.temperatures(), Some(card.temperatures));
            assert_eq!(board.name().unwrap()[..card.name.len()], *card.name);
            assert_eq!(
                board.chip().unwrap()[..card.chip_name.len()],
                *card.chip_name
            );
            let mut out = vec![0u8; 0xcdf8];
            board.write(&mut out);
            for &(at, value) in card.words {
                assert_eq!(word(&out, at), value, "{:08x} at {at:x}", card.pci[0]);
            }
            assert_eq!(out[0x012c..0x0143], card.caps);
            let [size, width, cache] = card.memory;
            assert_eq!(
                [word(&out, 0x11ab + 7 * 8 + 4), word(&out, 0x24)],
                [size, width]
            );
            assert_eq!(
                [word(&out, 0x00fc), word(&out, 0x13d3 + 4)],
                [cache >> 10, 3]
            );
            board.forget();
            assert!(!board.known());
        }
    }

    #[test]
    fn the_question_for_the_clocks_on_the_box() {
        let mut p = vec![0u8; 0x214];
        (QUESTIONS[12].ask)(&mut p);
        let words = [0x400, 0, 0x1000_0000, 0, 2, 1, 0, 0, 0, 0x10];
        for (i, value) in words.into_iter().enumerate() {
            assert_eq!(word(&p, i * 4), value);
        }
        let mut board = Board::UNKNOWN;
        assert_eq!(board.rated(), None);
        put(&mut p, 0x1c, 2_055_000);
        put(&mut p, 0x2c, 14_001_000);
        board.learn_rated(&p);
        assert_eq!(board.rated(), None);
        put(&mut p, 0, 0x800);
        put(&mut p, 0x1c, 1_230_000);
        board.learn_rated(&p);
        assert_eq!(board.rated(), Some([1_230_000, 2_055_000, 14_001_000]));
    }

    /// An RTX 4060 has a limit for the noise of its fan too, the third one here.
    #[test]
    fn a_card_with_a_limit_for_noise() {
        let mut p = [0u8; 0x6f8];
        put(&mut p, 0x10, 0x0004_02ff);
        for (at, degrees) in [(0x48, 90), (0x38 + 2 * 0x6c + 0x0c, 83)] {
            put(&mut p, at, degrees << 8);
        }
        let mut board = Board::UNKNOWN;
        board.learn_limits(&p);
        assert_eq!(board.temperatures(), Some((900, 830)));
    }

    #[test]
    fn half_an_answer_is_none() {
        let mut board = Board::UNKNOWN;
        for question in &QUESTIONS {
            (question.learn)(&mut board, &[]);
            (question.learn)(&mut board, &vec![0; question.bytes]);
        }
        assert!(!board.settle());
        assert_eq!((board.rated(), board.name()), (None, None));
        assert_eq!((board.chip(), board.pci_ids()), (None, None));
        assert_eq!(board.temperatures(), None);
        for question in &QUESTIONS {
            (question.learn)(&mut board, &[1; 7]);
        }
        assert!(!board.settle());
        board.write(&mut [0; 0x100]);
    }

    #[test]
    fn only_a_card_of_nvidia_has_a_number() {
        let mut board = Board::UNKNOWN;
        board.set_pci_ids(0x2c34_10de, 0x2052_1028);
        assert_eq!(board.pci_ids(), Some([0x2c34_10de, 0x2052_1028]));
        for (id, subsystem) in [(u32::MAX, u32::MAX), (0x1234_8086, 1), (0x2c34_10de, 0)] {
            board.set_pci_ids(id, subsystem);
            assert_eq!(board.pci_ids(), None);
        }
    }

    #[test]
    fn a_geforce_is_not_for_workstations() {
        let mut board = Board::UNKNOWN;
        assert!(!board.is_professional());
        for (name, professional) in [
            ("NVIDIA RTX PRO 4000 Blackwell", true),
            ("NVIDIA GeForce RTX 5090", false),
        ] {
            board.name = text(name.as_bytes());
            assert_eq!(board.is_professional(), professional);
        }
    }
}
