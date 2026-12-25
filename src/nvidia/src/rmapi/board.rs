//! What the started board says about itself. No table can hold every card: NVIDIA switches off other units on each of them, and they
//! have other memory and other clocks. GSP-RM knows all of it. NVIDIA's libraries do not ask, they read it in the private data of the
//! adapter, where the stock driver has put the same answers.

use super::{info_tables, pstates};
use crate::gpu::{card_of, ProbedIdentity, MAX_CARDS};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use info_tables::{BUS_COUNT, BUS_QUESTION, FB_COUNT, FB_QUESTION};

/// Entries of `NV2080_CTRL_GR_INFO`.
const GRAPHICS: usize = 63;
/// Fields of `NV2080_CTRL_GR_GET_ZCULL_INFO_PARAMS`.
const DEPTH: usize = 10;
/// Clusters (GPCs) that a chip of these generations can have.
const CLUSTERS: usize = 12;
/// `NV0080_CTRL_GR_CAPS_TBL_SIZE`.
const CAPS: usize = 23;
/// Bytes of a name in `NV2080_CTRL_GPU_GET_NAME_STRING_PARAMS`, with the 0 at its end.
pub const NAME: usize = 64;

/// What the driver has nodes for, by the number of the engine: graphics, four copy engines, the first decoder, software, SEC2 and
/// optical flow. The stock driver leaves out the other copy engines too, except the fifth one on Turing. Those cards have no engine
/// for optical flow.
const OFFERED: u64 = 1 << 1 | 0xf << 9 | 1 << 0x13 | 1 << 0x22 | 1 << 0x26 | OPTICAL_FLOW;
const OPTICAL_FLOW: u64 = 1 << 0x33;
const FIFTH_COPY: u64 = 1 << 0x0d;
/// The encoders. There is one node for them, and it gets the first one that the card has: an RTX 4090 has the second and the third.
pub const FIRST_ENCODER: u32 = 0x1b;
const ENCODERS: u64 = 7 << FIRST_ENCODER;

/// Which clocks of [`rated`] are meant.
const BOOST: u32 = 0x400;
const BASE: u32 = 0x800;

/// What the driver asks GSP-RM at the start.
pub struct Question {
    pub cmd: u32,
    pub bytes: usize,
    pub ask: fn(&mut [u8]),
    pub learn: fn(&Board, &[u8]),
}

const fn question(cmd: u32, bytes: usize, learn: fn(&Board, &[u8])) -> Question {
    Question {
        cmd,
        bytes,
        ask: |_| {},
        learn,
    }
}

/// First `NV2080_CTRL_CMD_FB_GET_INFO_V2` and `NV2080_CTRL_CMD_BUS_GET_INFO_V2`. The next five are `NV2080_CTRL_CMD_INTERNAL_STATIC_KGR_GET_INFO`, `..._CAPS`, `..._FLOORSWEEPING_MASKS`, `..._ZCULL_INFO` and
/// `..._CONTEXT_BUFFERS_INFO`. The answers have room for eight graphics engines, and the first one is ours. Then
/// `NV2080_CTRL_CMD_PERF_PSTATES_GET_INFO`, `NV2080_CTRL_CMD_GPU_GET_ENGINES_V2`, `NV2080_CTRL_CMD_GPU_GET_NAME_STRING`, the limits
/// of the temperature as nvidia-smi asks for them, and the clocks on the box.
pub static QUESTIONS: [Question; 13] = [
    Question {
        cmd: 0x2080_1303,
        bytes: FB_QUESTION,
        ask: info_tables::question::<FB_COUNT>,
        learn: |board, reply| learn_list(&board.memory, reply),
    },
    Question {
        cmd: 0x2080_1823,
        bytes: BUS_QUESTION,
        ask: info_tables::question::<BUS_COUNT>,
        learn: |board, reply| learn_list(&board.bus, reply),
    },
    question(0x2080_0a2a, 0xfc0, Board::learn_graphics),
    question(0x2080_0a1f, 0xb8, Board::learn_caps),
    question(0x2080_0a26, 0x2c80, Board::learn_clusters),
    question(0x2080_0a2c, 0x140, Board::learn_depth),
    question(0x2080_0a32, 0x680, Board::learn_buffers),
    question(pstates::RANGES, pstates::RANGES_BYTES, Board::learn_clocks),
    question(0x2080_0170, 0x154, Board::learn_engines),
    question(0x2080_0110, 4 + NAME, Board::learn_name),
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

fn learn_list(list: &[AtomicU32], reply: &[u8]) {
    for (slot, value) in list.iter().zip(info_tables::answer(reply)) {
        keep(slot, value);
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

/// Clocks in kHz. "Compute" is the state below the highest one, in which CUDA works: P2, on GB20x P1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clocks {
    pub compute_graphics: u32,
    pub compute_memory: u32,
    pub compute_video: u32,
    pub memory: u32,
    /// Where the video clock starts in P0.
    pub video: u32,
}

/// All answers together.
pub struct Board {
    known: AtomicBool,
    /// `NV2080_CTRL_FB_INFO` and `NV2080_CTRL_BUS_INFO`.
    memory: [AtomicU32; FB_COUNT],
    bus: [AtomicU32; BUS_COUNT],
    graphics: [AtomicU32; GRAPHICS],
    caps: [AtomicU32; CAPS],
    clusters: AtomicU32,
    units: [AtomicU32; CLUSTERS],
    depth: [AtomicU32; DEPTH],
    depth_buffer: AtomicU32,
    clocks: [AtomicU32; 5],
    /// Base, boost, memory.
    rated: [AtomicU32; 3],
    /// The highest temperature, and the one that the fan holds.
    limits: [AtomicU32; 2],
    engines: AtomicU64,
    name: [AtomicU32; NAME / 4],
    /// Device and vendor, subsystem and its vendor, from the config space.
    pci: [AtomicU32; 2],
}

type Boards = [Board; MAX_CARDS];

/// Card number `card` of this driver file.
#[cfg(not(test))]
pub fn board_of(card: u8) -> &'static Board {
    static BOARDS: Boards = [const { Board::new() }; MAX_CARDS];
    &BOARDS[usize::from(card) % MAX_CARDS]
}

/// Every test has cards of its own.
#[cfg(test)]
pub fn board_of(card: u8) -> &'static Board {
    extern crate std;
    std::thread_local! {
        static BOARDS: &'static Boards =
            std::boxed::Box::leak(std::boxed::Box::new([const { Board::new() }; MAX_CARDS]));
    }
    BOARDS.with(|boards| &boards[usize::from(card) % MAX_CARDS])
}

/// What GSP-RM has said about this card.
pub fn board(identity: Option<ProbedIdentity>) -> &'static Board {
    board_of(card_of(identity))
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

fn load(from: &AtomicU32) -> u32 {
    from.load(Ordering::Relaxed)
}

fn keep(to: &AtomicU32, value: u32) {
    to.store(value, Ordering::Relaxed);
}

impl Board {
    #[expect(clippy::new_without_default, reason = "only for statics")]
    pub const fn new() -> Self {
        Self {
            known: AtomicBool::new(false),
            memory: [const { AtomicU32::new(0) }; FB_COUNT],
            bus: [const { AtomicU32::new(0) }; BUS_COUNT],
            graphics: [const { AtomicU32::new(0) }; GRAPHICS],
            caps: [const { AtomicU32::new(0) }; CAPS],
            clusters: AtomicU32::new(0),
            units: [const { AtomicU32::new(0) }; CLUSTERS],
            depth: [const { AtomicU32::new(0) }; DEPTH],
            depth_buffer: AtomicU32::new(0),
            clocks: [const { AtomicU32::new(0) }; 5],
            rated: [const { AtomicU32::new(0) }; 3],
            limits: [const { AtomicU32::new(0) }; 2],
            engines: AtomicU64::new(0),
            name: [const { AtomicU32::new(0) }; NAME / 4],
            pci: [const { AtomicU32::new(0) }; 2],
        }
    }

    /// Whether GSP-RM has named the shader units, the engines and the depth buffers. Without them none of this counts, and the driver
    /// keeps to the values of one card with the same chip.
    pub fn known(&self) -> bool {
        self.known.load(Ordering::Acquire)
    }

    /// Call it when all questions have been asked.
    pub fn settle(&self) -> bool {
        // Clusters, processors, and units of two processors.
        let units = [7, 8, 9].iter().all(|&i| self.graphics(i) != 0);
        let known = units && self.clusters() != 0 && self.engines() != 0 && self.depth()[0] != 0;
        self.known.store(known, Ordering::Release);
        known
    }

    #[cfg(test)]
    pub fn forget(&self) {
        self.known.store(false, Ordering::Release);
    }

    fn learn_graphics(&self, reply: &[u8]) {
        for entry in reply.as_chunks::<8>().0.iter().take(GRAPHICS) {
            if let Some(slot) = self.graphics.get(word(entry, 0) as usize) {
                keep(slot, word(entry, 4));
            }
        }
    }

    fn learn_caps(&self, reply: &[u8]) {
        for (slot, value) in self.caps.iter().zip(reply) {
            keep(slot, u32::from(*value));
        }
    }

    fn learn_clusters(&self, reply: &[u8]) {
        keep(&self.clusters, word(reply, 0));
        for (i, slot) in self.units.iter().enumerate() {
            keep(slot, word(reply, 4 + i * 4));
        }
    }

    fn learn_depth(&self, reply: &[u8]) {
        for (i, slot) in self.depth.iter().enumerate() {
            keep(slot, word(reply, i * 4));
        }
    }

    /// Size and alignment for each buffer. `NV0080_CTRL_FIFO_GET_ENGINE_CONTEXT_PROPERTIES_ENGINE_ID_GRAPHICS_ZCULL` is 8.
    fn learn_buffers(&self, reply: &[u8]) {
        keep(&self.depth_buffer, word(reply, 8 * 8));
    }

    /// See [`pstates::main_clocks`].
    fn learn_clocks(&self, reply: &[u8]) {
        const HIGHEST: usize = 0x10;
        const USUAL: usize = 0x14;
        let [top, below] = [0, 1].map(|rank| pstates::main_clocks(reply, rank).unwrap_or_default());
        let clocks = [
            word(below[0], HIGHEST),
            word(below[1], HIGHEST),
            word(below[2], HIGHEST),
            word(top[1], HIGHEST),
            word(top[2], USUAL),
        ];
        for (slot, khz) in self.clocks.iter().zip(clocks) {
            keep(slot, khz);
        }
    }

    /// A count, then the numbers.
    fn learn_engines(&self, reply: &[u8]) {
        let count = word(reply, 0) as usize;
        let list = reply.get(4..).unwrap_or_default().as_chunks::<4>().0;
        let engines = list.iter().take(count).fold(0, |all, e| {
            all | 1u64.checked_shl(word(e, 0)).unwrap_or_default()
        });
        let first = (engines & ENCODERS).isolate_lowest_one();
        let offered = if engines & OPTICAL_FLOW == 0 {
            OFFERED | FIFTH_COPY
        } else {
            OFFERED
        };
        self.engines
            .store(engines & offered | first, Ordering::Relaxed);
    }

    /// Flags (0 is ASCII), then the name.
    fn learn_name(&self, reply: &[u8]) {
        for (i, slot) in self.name.iter().enumerate() {
            keep(slot, word(reply, 4 + i * 4));
        }
    }

    fn learn_rated(&self, reply: &[u8]) {
        let [base, boost, memory] = &self.rated;
        let graphics = if word(reply, 0) == BOOST { boost } else { base };
        keep(graphics, word(reply, RATED_LIST + 0x08));
        keep(memory, word(reply, RATED_LIST + 0x18));
    }

    /// From 38h on 6ch bytes for each limit, with its lowest, set and highest value at +8 as degrees in 24.8 bits. The first one is
    /// that of the chip. Byte 11h names the one for the noise of the fan, ffh when the card has none.
    fn learn_limits(&self, reply: &[u8]) {
        let degrees = |limit: u8, field: usize| {
            let value = word(reply, 0x38 + usize::from(limit) * 0x6c + 8 + field * 4);
            value.saturating_mul(10) / 256
        };
        let noise = reply.get(0x11).copied().filter(|&limit| limit != 0xff);
        let limits = [degrees(0, 2), noise.map_or(0, |limit| degrees(limit, 1))];
        for (slot, tenths) in self.limits.iter().zip(limits) {
            keep(slot, tenths);
        }
    }

    /// Entry `index` of `NV2080_CTRL_GR_INFO`.
    pub fn graphics(&self, index: usize) -> u32 {
        self.graphics.get(index).map_or(0, load)
    }

    /// Bytes of `NV0080_CTRL_CMD_GR_GET_CAPS_V2`.
    pub fn caps(&self) -> [u8; CAPS] {
        self.caps.each_ref().map(|byte| load(byte) as u8)
    }

    /// A bit for each cluster that is there.
    pub fn clusters(&self) -> u32 {
        load(&self.clusters)
    }

    /// Units of the largest cluster.
    pub fn most_units(&self) -> u32 {
        self.units
            .iter()
            .map(|u| load(u).count_ones())
            .max()
            .unwrap_or_default()
    }

    pub fn depth(&self) -> [u32; DEPTH] {
        self.depth.each_ref().map(load)
    }

    pub fn clocks(&self) -> Clocks {
        let [compute_graphics, compute_memory, compute_video, memory, video] =
            self.clocks.each_ref().map(load);
        Clocks {
            compute_graphics,
            compute_memory,
            compute_video,
            memory,
            video,
        }
    }

    /// Base and boost clock of the graphics engine and the memory clock as they are on the box, in kHz.
    pub fn rated(&self) -> Option<[u32; 3]> {
        let rated = self.rated.each_ref().map(load);
        (!rated.contains(&0)).then_some(rated)
    }

    /// The highest temperature and the one that the fan holds, in tenths of a degree. The second one is 0 on a card without it.
    pub fn temperatures(&self) -> Option<(u32, u32)> {
        let [highest, held] = self.limits.each_ref().map(load);
        (highest != 0).then_some((highest, held))
    }

    /// A bit for each engine that the driver hands out.
    pub fn engines(&self) -> u64 {
        self.engines.load(Ordering::Relaxed)
    }

    /// The name on the box, with zeros behind it.
    pub fn name(&self) -> Option<[u8; NAME]> {
        let mut name = [0; NAME];
        for (bytes, slot) in name.as_chunks_mut::<4>().0.iter_mut().zip(&self.name) {
            *bytes = load(slot).to_le_bytes();
        }
        name[NAME - 1] = 0;
        (name[0] != 0).then_some(name)
    }

    /// Dwords 0 and 2ch of the config space. Anything but a function of NVIDIA clears them.
    pub fn set_pci_ids(&self, id: u32, subsystem: u32) {
        let ok = id & 0xffff == 0x10de && subsystem != 0 && subsystem != u32::MAX;
        for (slot, value) in self.pci.iter().zip([id, subsystem]) {
            keep(slot, if ok { value } else { 0 });
        }
    }

    /// Device and vendor, 0 while unknown.
    pub fn pci_id(&self) -> u32 {
        load(&self.pci[0])
    }

    /// The subsystem and its vendor, 0 while unknown.
    pub fn pci_subsystem(&self) -> u32 {
        load(&self.pci[1])
    }

    /// Writes the lists about memory and bus into the private data. The link of this moment is not in them.
    pub fn write_lists(&self, out: &mut [u8]) {
        info_tables::write(|i| load(&self.memory[i]), |i| load(&self.bus[i]), out);
    }

    /// Writes all that the libraries read about shader units, depth buffers and clocks into the private data.
    pub fn write(&self, out: &mut [u8]) {
        const GRAPHICS_AT: usize = 0x01eb;
        for index in 0..GRAPHICS {
            put(out, GRAPHICS_AT + index * 8, index as u32);
            put(out, GRAPHICS_AT + index * 8 + 4, self.graphics(index));
        }
        const CAPS_AT: usize = 0x012c;
        if let Some(caps) = out.get_mut(CAPS_AT..CAPS_AT + CAPS) {
            caps.copy_from_slice(&self.caps());
        }
        const DEPTH_AT: usize = 0x6fcb;
        for (i, value) in self.depth().into_iter().enumerate() {
            put(out, DEPTH_AT + i * 4, value);
        }
        put(out, 0x6fc3, load(&self.depth_buffer));
        let clocks = self.clocks();
        let boost = match load(&self.rated[1]) {
            0 => clocks.compute_graphics,
            khz => khz,
        };
        let words = [
            (0x00c0, clocks.compute_graphics),
            (0x00c4, clocks.compute_memory),
            (0x00c8, clocks.compute_video),
            (0x00cc, boost),
            (0x00d0, clocks.memory),
            (0x00d4, clocks.video),
        ];
        for (at, value) in words {
            put(out, at, value);
        }
        // The clusters that are there, the units of each cluster, and the numbers of the clusters one after the other.
        let clusters = self.clusters();
        put(out, 0x18bb, clusters);
        let mut next = 0x1adb;
        for (i, units) in self.units.each_ref().map(load).into_iter().enumerate() {
            put(out, 0x18db + i * 4, units);
            if clusters >> i & 1 != 0 {
                put(out, next, i as u32);
                next += 4;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::super::test_cards::{self, CARDS};
    use super::*;
    use std::vec;

    #[test]
    fn every_card_has_its_own_units_and_clocks() {
        for card in &CARDS {
            let board = Board::new();
            test_cards::answer(card, &board);
            assert!(board.known());
            assert_eq!(board.clocks(), card.clocks);
            assert_eq!(board.temperatures(), card.temperatures);
            assert_eq!(board.name().unwrap()[..card.name.len()], *card.name);
            let mut out = vec![0u8; 0xcdf8];
            board.write(&mut out);
            for &(at, value) in card.words {
                assert_eq!(word(&out, at), value, "{:04x} at {at:x}", card.device);
            }
            assert_eq!(out[0x012c + 21..0x012c + 23], card.caps);
            board.write_lists(&mut out);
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
    fn only_engines_with_a_node() {
        let board = Board::new();
        let mut p = [0u8; 0x154];
        // An AD103 also has a second encoder (1ch), and all have more copy engines.
        let list = [
            1, 9, 0xa, 0xb, 0xc, 0xd, 0xe, 0x13, 0x1b, 0x1c, 0x22, 0x26, 0x33, 0x40, 0x54,
        ];
        put(&mut p, 0, list.len() as u32);
        for (i, engine) in list.into_iter().enumerate() {
            put(&mut p, 4 + i * 4, engine);
        }
        put(&mut p, 4 + list.len() * 4, 0x33);
        board.learn_engines(&p);
        assert_eq!(board.engines(), 0x0008_0044_0808_1e02);
        put(&mut p, 0, 3);
        board.learn_engines(&p);
        assert_eq!(board.engines(), 0x602);
        put(&mut p, 0, u32::MAX);
        board.learn_engines(&p);
        assert_eq!(board.engines(), 0x0008_0044_0808_1e02);
        // The first encoder is switched off, or all of them are.
        put(&mut p, 0, list.len() as u32);
        put(&mut p, 4 + 8 * 4, 0x1d);
        board.learn_engines(&p);
        assert_eq!(board.engines(), 0x0008_0044_1008_1e02);
        put(&mut p, 0, 14);
        put(&mut p, 4 + 8 * 4, 0x1f);
        put(&mut p, 4 + 9 * 4, 0x20);
        board.learn_engines(&p);
        assert_eq!(board.engines(), 0x0008_0044_0008_1e02);
        // Turing: no engine for optical flow, and the fifth copy engine counts.
        put(&mut p, 0, 8);
        board.learn_engines(&p);
        assert_eq!(board.engines(), 0x0008_3e02);
    }

    #[test]
    fn the_question_for_the_clocks_on_the_box() {
        let mut p = vec![0u8; 0x214];
        (QUESTIONS[12].ask)(&mut p);
        let words = [0x400, 0, 0x1000_0000, 0, 2, 1, 0, 0, 0, 0x10];
        for (i, value) in words.into_iter().enumerate() {
            assert_eq!(word(&p, i * 4), value);
        }
        let board = Board::new();
        assert_eq!(board.rated(), None);
        put(&mut p, 0x1c, 2_475_000);
        put(&mut p, 0x2c, 8_501_000);
        board.learn_rated(&p);
        assert_eq!(board.rated(), None);
        put(&mut p, 0, 0x800);
        put(&mut p, 0x1c, 1_830_000);
        board.learn_rated(&p);
        assert_eq!(board.rated(), Some([1_830_000, 2_475_000, 8_501_000]));
    }

    /// An RTX PRO 4000 Blackwell has a limit for the chip and two for its memory, and none for noise.
    #[test]
    fn a_card_without_a_limit_for_noise() {
        let mut p = [0u8; 0x6f8];
        put(&mut p, 0x10, 0x0004_ffff);
        for at in [0x40, 0x44, 0x48] {
            put(&mut p, at, 90 << 8);
        }
        put(&mut p, 0x1f4, 105 << 8);
        let board = Board::new();
        board.learn_limits(&p);
        assert_eq!(board.temperatures(), Some((900, 0)));
    }

    #[test]
    fn half_an_answer_is_none() {
        let board = Board::new();
        for question in &QUESTIONS {
            (question.learn)(&board, &[]);
            (question.learn)(&board, &vec![0; question.bytes]);
            (question.learn)(&board, &[1; 7]);
        }
        assert!(!board.settle());
        assert_eq!((board.rated(), board.name()), (None, None));
        assert_eq!(board.temperatures(), None);
        board.write(&mut [0; 0x100]);
    }
}
