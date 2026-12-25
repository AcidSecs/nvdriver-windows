//! What the stock driver puts into the private data of an adapter (`D3DKMTQueryAdapterInfo`, `KMTQAITYPE_UMDRIVERPRIVATE`) for every
//! card of these generations, and GSP-RM does not say. Read with 621.47 on an RTX 3050 6GB, an RTX 3050 8GB and an RTX 4060, by
//! @FrcJules on an RTX 2060 SUPER, and with 621.24 on an RTX 3060 Ti; the layout is the same. What differs from card to card is in
//! [`super::board`].

use super::board::board;
use crate::gpu::{chip_arch::ArchFamily, ga10x_admit::uses_ga10x_boot, ProbedIdentity};

/// Whether these values are for the card.
pub(super) fn has(identity: Option<ProbedIdentity>) -> bool {
    identity.is_some_and(|id| uses_ga10x_boot(id.arch_family, id.boot_id.implementation))
}

/// Classes of the device in the order of the stock driver (`+0xb998`).
const CLASSES_GA10X: [u16; 125] = [
    0x000f, 0x906f, 0x90cc, 0x0093, 0x83de, 0x0090, 0x0100, 0x0101, 0xb1cc, 0xb2cc, 0x900e, 0x0020,
    0x0092, 0x0002, 0x0080, 0x0005, 0x0078, 0x007e, 0x0079, 0x90ce, 0x0076, 0x00b1, 0x0082, 0x0083,
    0x0081, 0x00c2, 0x003f, 0x003e, 0x0071, 0x0000, 0x0041, 0x0001, 0x0004, 0x2081, 0x2082, 0x2080,
    0x208f, 0x30f1, 0x00db, 0x402c, 0x9010, 0xa0bc, 0xa0bd, 0x0050, 0x90cd, 0x00c1, 0x00e0, 0x00fe,
    0x90d0, 0x90e8, 0x00da, 0xb297, 0x0091, 0xb0ce, 0xb0cd, 0x83df, 0xc574, 0xc639, 0xc638, 0xc640,
    0xc637, 0xc763, 0x00f1, 0x00f8, 0x00fb, 0x00f9, 0xc365, 0xc797, 0xc56f, 0xc7c0, 0xc7b5, 0xc561,
    0x9067, 0x902d, 0x90f1, 0x844c, 0x9072, 0x90ec, 0x90e7, 0x90e6, 0x9074, 0x9096, 0xc076, 0x85b6,
    0xa06c, 0xa080, 0xa140, 0x008f, 0xb6b9, 0xc369, 0x0060, 0x0072, 0x0040, 0x0070, 0x0073, 0x007d,
    0x5080, 0x50a0, 0x503b, 0x503c, 0x95a1, 0xa081, 0xa082, 0xa084, 0xc372, 0xc670, 0xc671, 0xc673,
    0xc67a, 0xc67b, 0xc67d, 0xc67e, 0xc77f, 0xc7b0, 0xc7b7, 0xc7fa, 0xcb33, 0xc572, 0x00de, 0xc46f,
    0xc461, 0xc58b, 0xc36f, 0xc310, 0xc361,
];
const CLASSES_AD10X: [u16; 127] = [
    0x000f, 0x906f, 0x90cc, 0x0093, 0x83de, 0x0090, 0x0100, 0x0101, 0xb1cc, 0xb2cc, 0x900e, 0x0020,
    0x0092, 0x0002, 0x0080, 0x0005, 0x0078, 0x007e, 0x0079, 0x90ce, 0x0076, 0x00b1, 0x0082, 0x0083,
    0x0081, 0x00c2, 0x003f, 0x003e, 0x0071, 0x0000, 0x0041, 0x0001, 0x0004, 0x2081, 0x2082, 0x2080,
    0x208f, 0x30f1, 0x00db, 0x402c, 0x9010, 0xa0bc, 0xa0bd, 0x0050, 0x90cd, 0x00c1, 0x00e0, 0x00fe,
    0x90d0, 0x90e8, 0x00da, 0xb297, 0x0091, 0xb0ce, 0xb0cd, 0x83df, 0xc574, 0xc639, 0xc638, 0xc640,
    0xc637, 0xc763, 0x00f1, 0x00f8, 0x00fb, 0x00f9, 0xc365, 0xc997, 0xc9c0, 0xc56f, 0xc7b5, 0xc561,
    0xcbcc, 0x9067, 0x902d, 0x90f1, 0x844c, 0x9072, 0x90ec, 0x90e7, 0x90e6, 0x9074, 0x9096, 0xc076,
    0x85b6, 0xa06c, 0xa080, 0xa140, 0x008f, 0xb6b9, 0xc369, 0x0060, 0x0072, 0x0040, 0x0070, 0x0073,
    0x007d, 0x5080, 0x50a0, 0x503b, 0x503c, 0x95a1, 0xa081, 0xa082, 0xa084, 0xc372, 0xc67a, 0xc67b,
    0xc67e, 0xc770, 0xc771, 0xc773, 0xc77d, 0xc77f, 0xc9b0, 0xc9b7, 0xc9fa, 0xcb33, 0xcbcb, 0xc572,
    0x00de, 0xc46f, 0xc461, 0xc58b, 0xc36f, 0xc310, 0xc361,
];
const CLASSES_TU10X: [u16; 110] = [
    0x000f, 0x906f, 0x90cc, 0x0093, 0x83de, 0x0090, 0x0100, 0x0101, 0xb1cc, 0xb2cc, 0x900e, 0x0020,
    0x0092, 0x0002, 0x0080, 0x0005, 0x0078, 0x007e, 0x0079, 0x90ce, 0x0076, 0x00b1, 0x0082, 0x0083,
    0x0081, 0x00c2, 0x003f, 0x003e, 0x0071, 0x0000, 0x0041, 0x0001, 0x0004, 0x2081, 0x2082, 0x2080,
    0x208f, 0x30f1, 0x00db, 0x402c, 0x9010, 0xa0bc, 0xa0bd, 0x0050, 0x90cd, 0x00c1, 0x00e0, 0x00fe,
    0x90d0, 0x90e8, 0x00da, 0xb297, 0x0091, 0xb0ce, 0xb0cd, 0x83df, 0xc574, 0xc365, 0x9067, 0x902d,
    0x90f1, 0x844c, 0x9072, 0x90ec, 0x90e7, 0x90e6, 0x9074, 0x9096, 0xc076, 0x85b6, 0xa06c, 0xa080,
    0xa140, 0x008f, 0xb6b9, 0xc369, 0x0060, 0x0040, 0x0070, 0x0073, 0x007d, 0x5080, 0x50a0, 0x503b,
    0x503c, 0x95a1, 0xa081, 0xa082, 0xa084, 0xc371, 0xc372, 0xc4b0, 0xc4b7, 0xc570, 0xc573, 0xc57a,
    0xc57b, 0xc57d, 0xc57e, 0xc572, 0x00de, 0xc597, 0xc46f, 0xc5c0, 0xc5b5, 0xc461, 0xc58b, 0xc36f,
    0xc310, 0xc361,
];

/// `NV0080_CTRL_CMD_GPU_GET_CLASSLIST_V2` as host RM answers it. GSP-RM's own list has 114 of the 127 on the RTX 4060.
pub fn classes(identity: Option<ProbedIdentity>) -> Option<&'static [u16]> {
    let id = identity.filter(|_| has(identity))?;
    Some(match id.arch_family {
        ArchFamily::Turing => &CLASSES_TU10X,
        ArchFamily::Ada => &CLASSES_AD10X,
        _ => &CLASSES_GA10X,
    })
}

/// The numbers of the engines that the driver hands out (`NV2080_CTRL_CMD_GPU_GET_ENGINES_V2`), `None` before GSP-RM has named them.
pub fn engines(identity: Option<ProbedIdentity>) -> Option<impl Iterator<Item = u32> + Clone> {
    let board = board(identity);
    let engines = board.engines();
    (has(identity) && board.known()).then(|| (0..64).filter(move |e| engines >> e & 1 != 0))
}

/// `NV0080_CTRL_CMD_BSP_GET_CAPS_V2`: eight caps bytes.
pub(super) const BSP_CAPS: [u8; 8] = [1, 0, 0, 0, 0x16, 0, 0, 0];

/// The rest of the private data that depends neither on the board nor on the PC, as (offset, dword).
const WORDS: [(usize, u32); 19] = [
    (0x0020, 3), // PCI Express
    (0x0094, 0x8000),
    (0x0098, 0x8000),
    (0x009c, 0x2_0000),
    (0x00a0, 0x2_0000),
    (0x00a4, 0x800),
    (0x0100, 2), // GPU cache mode for system memory
    (0x189f, 0x0640_0600),
    (0x18a7, 0),
    // One GPU: no linked adapter, no list of them.
    (0x3df8, 0),
    (0x3e04, 0),
    (0x6fc7, 0x1000),
    (0xcc90, 1),
    (0xcca0, 5),
    (0xcca8, 1),
    (0xccbc, 1),
    (0xccc0, 1),
    // Compute shaders can be interrupted. Without it `nvcuda64.dll` leaves the node for CUDA alone and does all its work on the 3D
    // node, where Windows ends a kernel after some seconds when somebody else waits.
    (0xcce8, 1),
    // Attached nodes 0 to 4, one bit each; their records follow in `write_attachments`.
    (0x1cdb, 0x1f),
];
/// The one that is different on Turing.
const WORD_TU10X: (usize, u32) = (0x189f, 0x0440_0600);
/// `+0x58`: the features stock derives from the class list.
const FEATURES_TU10X: [u8; 36] = [
    0x20, 0x02, 0x00, 0x08, 0x80, 0x00, 0x04, 0x20, 0x00, 0x00, 0xc0, 0x20, 0x00, 0x80, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00,
    0x00, 0x00, 0x02, 0x00,
];
const FEATURES_GA10X: [u8; 36] = [
    0x20, 0x01, 0x00, 0x10, 0x00, 0x00, 0x10, 0x20, 0x00, 0x03, 0x80, 0x20, 0x01, 0x00, 0x04, 0x00,
    0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x01, 0x80, 0x00, 0x00,
    0x00, 0x00, 0x02, 0x00,
];
const FEATURES_AD10X: [u8; 36] = [
    0x20, 0x00, 0x20, 0x10, 0x00, 0x00, 0x80, 0x21, 0x80, 0x20, 0x80, 0x20, 0x01, 0x00, 0x08, 0x00,
    0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x02, 0x00,
];

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    if let Some(slot) = out.get_mut(at..at + bytes.len()) {
        slot.copy_from_slice(bytes);
    }
}

/// `+0x1d02`: a record of 0x110 bytes per node with flags, count of copy engines and copy engine. Stock's rows for
/// the roles of the first five nodes; the video nodes have none. The one for CUDA comes from `cuda::name_node`.
fn write_attachments(out: &mut [u8]) {
    const ROWS: [(u32, u32); 8] = [
        (0x1b4, 9),
        (0x1b0, 0xb),
        (0x1b0, 0xc),
        (0x1b4, 9),
        (0x1a4, 9),
        (0, 0),
        (0, 0),
        (0, 0),
    ];
    for (node, (flags, copy)) in ROWS.into_iter().enumerate() {
        let at = 0x1d02 + node * 0x110;
        put(out, at, &flags.to_le_bytes());
        put(out, at + 8, &u32::from(copy != 0).to_le_bytes());
        put(out, at + 12, &copy.to_le_bytes());
    }
}

/// Writes a class list as `count, id, id, ...` at `at`.
fn write_classes(out: &mut [u8], at: usize, list: &[u16]) {
    put(out, at, &(list.len() as u32).to_le_bytes());
    for (i, &class) in list.iter().enumerate() {
        put(out, at + 4 + i * 4, &u32::from(class).to_le_bytes());
    }
}

/// Completes the full private reply. The node tables are written before; the fields that describe the PC (chipset, CPU, Windows
/// version, UUID), the memory and the bus are not from here.
#[inline(never)]
pub(super) fn complete_private(identity: Option<ProbedIdentity>, out: &mut [u8]) {
    let (Some(id), Some(list)) = (identity, classes(identity)) else {
        return;
    };
    let turing = id.arch_family == ArchFamily::Turing;
    let (features, caps, generation) = match id.arch_family {
        ArchFamily::Turing => (&FEATURES_TU10X, 0x10, b"TU10"),
        ArchFamily::Ada => (&FEATURES_AD10X, 0x10, b"AD10"),
        _ => (&FEATURES_GA10X, 0x18, b"GA10"),
    };
    put(out, 0x58, features);
    for (at, value) in WORDS.into_iter().chain(turing.then_some(WORD_TU10X)) {
        put(out, at, &value.to_le_bytes());
    }
    // HOST, FB and FIFO caps, then NVENC and BSP. Those of GR are the board's.
    put(out, 0x124, &[0, 0, 0, 0x0b, 0x81, caps, 0x06, 0x20]);
    put(out, 0x143, &[0x14]);
    put(out, 0x144, &BSP_CAPS);
    write_attachments(out);
    write_classes(out, 0xb998, list);
    // Generation, number and major revision of the chip.
    let (generation, number) = match (turing, id.boot_id.implementation) {
        (true, 8) => (b"TU11", 6),
        (true, 7) => (b"TU11", 7),
        (_, number) => (generation, number as u8),
    };
    let chip = [*generation, [b'0' + number, b'-', b'A', 0], [0; 4]];
    put(out, 0xcd78, chip.as_flattened());
    let board = board(identity);
    if board.known() {
        // Bit per engine, as the video libraries read it.
        put(out, 0x1d2, &[if turing { 0x34 } else { 0x24 }]);
        put(out, 0x1d3, &board.engines().to_le_bytes());
        board.write(out);
    }
}

/// Completes the short reply `nvcuvid.dll` and `nvEncodeAPI64.dll` ask for.
#[inline(never)]
pub(super) fn complete_compact(identity: Option<ProbedIdentity>, out: &mut [u8]) {
    let board = board(identity);
    let Some(list) = classes(identity).filter(|_| board.known()) else {
        return;
    };
    put(out, 0x18, &board.clocks().compute_video.to_le_bytes());
    put(out, 0x1c, &board.engines().to_le_bytes());
    put(out, 0x40, &board.caps());
    put(out, 0x57, &BSP_CAPS);
    write_classes(out, 0xe9, list);
}

#[cfg(test)]
mod tests {
    use super::super::test_cards;
    use super::*;

    fn word(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn private_reply_lists_the_engines_and_classes_of_the_board() {
        for (device, count, features, chip, encoder) in [
            (0x220au16, 125, 0x1000_0120, b"GA102-A\0", 0x1b),
            (0x2489, 125, 0x1000_0120, b"GA104-A\0", 0x1b),
            (0x2507, 125, 0x1000_0120, b"GA106-A\0", 0x1b),
            (0x2584, 125, 0x1000_0120, b"GA107-A\0", 0x1b),
            (0x2684, 127, 0x1020_0020, b"AD102-A\0", 0x1c),
            (0x2882, 127, 0x1020_0020, b"AD107-A\0", 0x1b),
            (0x1f06, 110, 0x0800_0220, b"TU106-A\0", 0x1b),
        ] {
            let turing = device == 0x1f06;
            let mask = if turing {
                0x0044_0008_3e02u64
            } else {
                0x0008_0044_0008_1e02
            };
            let mask = mask | 1 << encoder;
            let id = Some(test_cards::start(device));
            let mut out = [0u8; 0xcdf8];
            complete_private(id, &mut out);
            assert_eq!(out[0x1d2], if turing { 0x34 } else { 0x24 });
            let word_189f = if turing { 0x0440_0600 } else { 0x0640_0600 };
            assert_eq!(word(&out, 0x189f), word_189f);
            assert_eq!(out[0x1d3..0x1db], mask.to_le_bytes());
            assert_eq!(word(&out, 0xb998), count);
            assert_eq!(word(&out, 0xb99c), 0x0f);
            assert_eq!(word(&out, 0x58), features);
            assert_eq!(out[0x12c..0x12e], [0xb0, 0x62]);
            assert_eq!(out[0x143..0x14c], [0x14, 1, 0, 0, 0, 0x16, 0, 0, 0]);
            assert_eq!(word(&out, 0x1d02), 0x1b4);
            assert_eq!(word(&out, 0x1d02 + 4 * 0x110), 0x1a4);
            assert_eq!(word(&out, 0x1d02 + 5 * 0x110), 0);
            assert_eq!(word(&out, 0x1cdb), 0x1f);
            assert_eq!(&out[0xcd78..0xcd80], chip);
            let mut short = [0u8; 0x40d];
            complete_compact(id, &mut short);
            assert_eq!(short[0x1c..0x24], mask.to_le_bytes());
            assert_eq!(short[0x57..0x5f], BSP_CAPS);
            assert_eq!(word(&short, 0xe9), count);
            let bits = (0..64).filter(|e| mask >> e & 1 != 0);
            assert!(engines(id).unwrap().eq(bits));
            assert_eq!(engines(id).unwrap().count(), 10);
            assert!(engines(None).is_none() && classes(None).is_none());
        }
        // Before GSP-RM has said anything only what all cards share is there.
        board(None).forget();
        let id = Some(test_cards::CARDS[0].identity());
        let mut out = [0u8; 0xcdf8];
        complete_private(id, &mut out);
        assert_eq!((word(&out, 0xb998), word(&out, 0x18bb)), (125, 0));
        assert!(engines(id).is_none());
        let mut short = [0u8; 0x40d];
        complete_compact(id, &mut short);
        assert_eq!(short, [0; 0x40d]);
        // Among it, on every chip, that compute shaders can be interrupted.
        for (chips, family) in [
            ([0x172, 0x173, 0x174, 0x176, 0x177], ArchFamily::Ampere),
            ([0x192, 0x193, 0x194, 0x196, 0x197], ArchFamily::Ada),
            ([0x162, 0x164, 0x166, 0x167, 0x168], ArchFamily::Turing),
        ] {
            for chip in chips {
                let mut out = [0u8; 0xcdf8];
                complete_private(Some(test_cards::identity(chip, family)), &mut out);
                assert_eq!((word(&out, 0xcce8), word(&out, 0x1cdb)), (1, 0x1f));
            }
        }
    }
}
