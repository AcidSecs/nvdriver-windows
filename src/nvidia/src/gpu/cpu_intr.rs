//! The CPU interrupt tree of Turing and later, for the notifications of the engines ("non-stall" interrupts: the host's
//! `NON_STALL_INTERRUPT` method behind every job this driver submits).
//!
//! `NVIDIA/open-gpu-kernel-modules` 620.85.02: `intr_tu102.c`, `intr_nonstall_tu102.c`, `intr_cpu_tu102.c`, `dev_vm.h` and
//! `ctrl2080internal.h`. A vector `v` is bit `v % 32` of leaf `v / 32`; two leaves are one subtree, a bit of the top
//! register. The registers lie in the virtual-function window at `0x00b8_0000` of BAR0.

/// Leaves of GH100 and later. Turing to Ada have the first eight.
pub const LEAVES: usize = 16;

const WINDOW: u32 = 0x00b8_0000;
/// Pending subtrees, and their enables (write 1 to set, to clear).
pub const TOP: u32 = WINDOW + 0x1600;
pub const TOP_EN_SET: u32 = WINDOW + 0x1608;
pub const TOP_EN_CLEAR: u32 = WINDOW + 0x1610;
/// Turing to Ada (`PDB_PROP_KBIF_USE_CONFIG_SPACE_TO_REARM_MSI`): any write here lets the card send its next message,
/// `NV_XVE_CYA_2` of the PCI configuration space at `0x0008_8000`.
pub const MSI_REARM: u32 = 0x0008_8704;

/// Pending vectors of a leaf (write 1 to clear), and their enables.
pub const fn leaf(i: usize) -> u32 {
    WINDOW + 0x1000 + 4 * i as u32
}
pub const fn leaf_en_set(i: usize) -> u32 {
    WINDOW + 0x1200 + 4 * i as u32
}
pub const fn leaf_en_clear(i: usize) -> u32 {
    WINDOW + 0x1400 + 4 * i as u32
}

/// `NV2080_CTRL_CMD_INTERNAL_INTR_GET_KERNEL_TABLE`: the vectors of every engine.
pub const CMD_KERNEL_TABLE: u32 = 0x2080_0a5c;
/// Entries of 16 bytes: engine (u16), PMC mask, stall vector, non-stall vector. Their number comes first.
const ENTRIES: usize = 128;
const ENTRY: usize = 16;
/// Number, entries, eight subtree masks (u64, aligned) and one more vector.
pub const KERNEL_TABLE_SIZE: usize = (4 + ENTRIES * ENTRY + 4) + 8 * 8 + 8;

/// Which bits of the tree belong to the notifications.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Notifications {
    pub leaves: [u32; LEAVES],
    /// Their subtrees.
    pub top: u32,
}

impl Notifications {
    pub const NONE: Self = Self {
        leaves: [0; LEAVES],
        top: 0,
    };

    /// From a finished [`CMD_KERNEL_TABLE`]. `None` when there is no believable vector in it.
    pub fn from_table(reply: &[u8]) -> Option<Self> {
        let word = |at: usize| {
            reply
                .get(at..at + 4)
                .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        };
        let count = word(0)? as usize;
        if count == 0 || count > ENTRIES || reply.len() < KERNEL_TABLE_SIZE {
            return None;
        }
        let mut found = Self::NONE;
        for i in 0..count {
            let vector = word(4 + i * ENTRY + 12)? as usize;
            if vector < LEAVES * 32 {
                found.leaves[vector / 32] |= 1 << (vector % 32);
                found.top |= 1 << (vector / 64);
            }
        }
        (found.top != 0).then_some(found)
    }

    /// The leaves with a bit in here, of the subtrees that are set in `top`.
    pub fn leaves_of(&self, top: u32) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.leaves
            .iter()
            .copied()
            .enumerate()
            .filter(move |&(i, bits)| bits != 0 && top >> (i / 2) & 1 != 0)
    }
}

/// How the driver learned that a job has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// An interrupt came.
    Interrupt,
    /// It slept, and no interrupt came until it looked by the clock.
    Clock,
    /// It was awake anyway.
    Awake,
}

/// The nodes whose jobs end without an interrupt, learned from the jobs themselves. For them the thread that looks for
/// finished jobs stays awake longer: asleep, it would see each end half a millisecond late.
pub struct Silent {
    /// How often an end came by the clock, less the ends that came with an interrupt.
    score: [u8; 64],
    nodes: u64,
}

impl Silent {
    pub const NONE: Self = Self {
        score: [0; 64],
        nodes: 0,
    };

    /// A bit for each such node.
    pub fn nodes(&self) -> u64 {
        self.nodes
    }

    /// Jobs have ended on the nodes with a bit in `ended`. True when a node is new in the list.
    pub fn note(&mut self, ended: u64, found: Found) -> bool {
        let before = self.nodes;
        let mut rest = ended;
        while rest != 0 {
            let node = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            let score = &mut self.score[node];
            // One end by the clock outweighs a few interrupts, which may have been those of other nodes.
            *score = match found {
                Found::Clock => (*score + 8).min(64),
                Found::Interrupt => score.saturating_sub(1),
                Found::Awake => *score,
            };
            let bit = 1u64 << node;
            self.nodes = if *score != 0 {
                self.nodes | bit
            } else {
                self.nodes & !bit
            };
        }
        self.nodes & !before != 0
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn table(vectors: &[u32]) -> std::vec::Vec<u8> {
        let mut t = std::vec![0u8; KERNEL_TABLE_SIZE];
        t[..4].copy_from_slice(&(vectors.len() as u32).to_le_bytes());
        for (i, v) in vectors.iter().enumerate() {
            let at = 4 + i * ENTRY + 12;
            t[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        t
    }

    #[test]
    fn registers_are_those_of_dev_vm() {
        assert_eq!(
            (TOP, TOP_EN_SET, TOP_EN_CLEAR),
            (0xb8_1600, 0xb8_1608, 0xb8_1610)
        );
        assert_eq!(
            (leaf(0), leaf_en_set(1), leaf_en_clear(2)),
            (0xb8_1000, 0xb8_1204, 0xb8_1408)
        );
        assert_eq!(KERNEL_TABLE_SIZE, 2128);
    }

    #[test]
    fn vectors_become_leaf_and_subtree_bits() {
        let n = Notifications::from_table(&table(&[0, 5, 33, 130, u32::MAX])).unwrap();
        assert_eq!(n.leaves[0], 1 | 1 << 5);
        assert_eq!(n.leaves[1], 1 << 1);
        assert_eq!(n.leaves[4], 1 << 2);
        assert_eq!(n.top, 1 | 1 << 2);
        let of = |top| n.leaves_of(top).collect::<std::vec::Vec<_>>();
        assert_eq!(of(1), [(0, 0x21), (1, 2)]);
        assert_eq!(of(1 << 2), [(4, 4)]);
        assert_eq!(of(1 << 1), []);
    }

    #[test]
    fn a_node_without_interrupts_is_found_out_and_forgiven() {
        let mut s = Silent::NONE;
        assert!(!s.note(0b101, Found::Interrupt));
        assert!(!s.note(0b101, Found::Awake));
        assert_eq!(s.nodes(), 0);
        assert!(s.note(0b100, Found::Clock));
        assert!(!s.note(0b100, Found::Clock));
        assert_eq!(s.nodes(), 0b100);
        // Interrupts of node 0 come at the same time now and then.
        for _ in 0..15 {
            assert!(!s.note(0b101, Found::Interrupt));
        }
        assert_eq!(s.nodes(), 0b100);
        s.note(0b100, Found::Interrupt);
        assert_eq!(s.nodes(), 0);
        for _ in 0..100 {
            s.note(1 << 63, Found::Clock);
        }
        assert_eq!(s.nodes(), 1 << 63);
    }

    #[test]
    fn a_table_without_vectors_is_none() {
        assert_eq!(Notifications::from_table(&table(&[u32::MAX])), None);
        assert_eq!(Notifications::from_table(&table(&[])), None);
        assert_eq!(Notifications::from_table(&[1, 0, 0, 0]), None);
    }
}
