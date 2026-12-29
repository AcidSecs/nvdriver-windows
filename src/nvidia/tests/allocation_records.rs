//! The answers to 140 allocations of Direct3D 12, Vulkan and CUDA (NVENC, NVDEC), recorded on the stock driver 621.47 with
//! an RTX 4060, an RTX 3050 and an RTX PRO 4000 Blackwell: `card | what the library sent | what the driver changed`, as
//! `offset:value`. The recordings end at 180h. The word at 102h is a random number and stands as 5a5a5a5a. Allocations made
//! without the kernel driver (`NoKmdAccess`) are left out.

use nv_win_core::allocation::{
    self,
    kinds::{Memory, PteKinds},
    pages::Class,
    pool::PoolPages,
    Private, PRIVATE_BYTES,
};
use nv_win_core::mmu::TagLines;

const RECORDS: &str = include_str!("data/allocations_621_47.txt");

/// `NV2080_CTRL_CMD_INTERNAL_MEMSYS_GET_STATIC_CONFIG`: raw mode, compression pages of 64 KiB.
const CONFIG: [u8; 0x28] = {
    let mut c = [0; 0x28];
    c[2] = 1;
    c[0x16] = 1;
    c[0x18] = 16;
    c
};

fn memory() -> Memory {
    Memory::new(Some(&CONFIG))
}

fn words(text: &str) -> impl Iterator<Item = (usize, u32)> + '_ {
    text.split_whitespace().map(|pair| {
        let (at, value) = pair.split_once(':').unwrap();
        (
            usize::from_str_radix(at, 16).unwrap(),
            u32::from_str_radix(value, 16).unwrap(),
        )
    })
}

fn put(p: &mut Private, words: impl Iterator<Item = (usize, u32)>) {
    for (at, value) in words {
        p[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
}

fn differences(a: &Private, b: &Private) -> String {
    let steps = (0..0x68).step_by(4).chain((0x6a..0x17e).step_by(4));
    let word = |p: &Private, at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
    steps
        .filter(|&at| word(a, at) != word(b, at))
        .map(|at| format!(" {at:x}: ours {:x} stock {:x}", word(a, at), word(b, at)))
        .collect()
}

#[test]
fn the_answers_are_those_of_the_stock_driver() {
    let mut wrong = 0;
    for line in RECORDS.lines() {
        let mut parts = line.split('|');
        let card = parts.next().unwrap().trim();
        let (sent, changed) = (parts.next().unwrap(), parts.next().unwrap());
        let mut ours: Private = [0; PRIVATE_BYTES];
        put(&mut ours, words(sent));
        let mut stock = ours;
        put(&mut stock, words(changed));
        let first = allocation::answer(&mut ours, &memory());
        let d = differences(&ours, &stock);
        if first.is_err() || !d.is_empty() {
            wrong += 1;
            println!("{card} |{sent}\n   {:?}{d}", first.err());
            continue;
        }
        // The answer to an answer is the same.
        let mut again = ours;
        allocation::answer(&mut again, &memory()).unwrap();
        assert!(again == ours, "{line}");
    }
    assert_eq!(wrong, 0);
}

/// A texture of 1024 x 1024 as the Direct3D 11 library sends it: attributes (`NVOS32_ATTR_*`), flags, bytes per element.
fn texture(attributes: u32, flags: u32, element: u32) -> Private {
    let mut p: Private = [0; PRIVATE_BYTES];
    let bytes = 1024 * 1024 * element;
    put(
        &mut p,
        [
            (0, nv_win_abi::wddm::NVL_ESC_SIGNATURE),
            (4, 0x1_0004),
            (8, PRIVATE_BYTES as u32),
            (0xc, 0x4e56_4458),
            (0x10, flags),
            (0x18, 0x40_0000),
            (0x20, 0x12),
            (0x30, 1024),
            (0x34, 1024),
            (0x6a, 1024),
            (0x6e, element),
            (0x72, 0x41),
            (0x76, 0x41),
            (0x7a, 1),
            (0x10e, 1024 * element),
            (0x112, bytes),
            (0x11e, attributes),
            (0x122, 4),
            (0x12a, 4),
            (0x132, 16 * element),
            (0x136, 8),
            (0x13a, 1),
            (0x146, bytes),
        ]
        .into_iter(),
    );
    p
}

#[test]
fn a_depth_buffer_has_the_kind_of_its_format() {
    // As recorded with Direct3D 11: D16, D24S8, D32, D32S8. Then a colour target and one that is not compressed.
    for (attributes, flags, element, plain, packed) in [
        (0x3a_2002, 0x810, 2, 1, 0xb),
        (0x0a_2004, 0x810, 4, 3, 0xc),
        (0x16_2004, 0x810, 4, 6, 9),
        (0x2e_2005, 0x810, 8, 4, 0xd),
        (0x0a_0004, 0x810, 4, 3, 3),
        (0x02_2004, 0x808, 4, 6, 8),
        (0x02_0004, 0x808, 4, 6, 6),
    ] {
        let mut p = texture(attributes, flags, element);
        let d = allocation::answer(&mut p, &memory()).unwrap();
        assert_eq!(d.kinds.kinds, [packed, packed, plain], "{attributes:x}");
        assert_eq!(d.kinds.compressed, attributes & 0x3000 != 0);
        assert_eq!(d.kinds.of_mapping(0, true), packed);
        assert_eq!(d.kinds.of_mapping(0, false), plain);
        // The library reads both here.
        assert_eq!([p[0x1ae], p[0x1b2]], [packed, plain]);
        assert_eq!(d.pages.alignment, 2 << 20);
        assert_eq!(d.pages.class, Class::Large);
        assert!(d.input.access.host && d.input.access.cached && d.input.access.local());
    }
}

#[test]
fn a_shared_texture_is_not_for_the_processor() {
    let mut p = texture(0x02_2004, 0x828, 4);
    put(&mut p, [(0x20, 0x8011), (0x72, 3), (0x76, 3)].into_iter());
    let d = allocation::answer(&mut p, &memory()).unwrap();
    assert!(!d.input.access.host && !d.input.access.cached && d.input.access.local());
}

#[test]
fn a_mapping_may_name_its_kind() {
    // The memory of an image, for Direct3D and for Vulkan (`pool`). The mappings are those of the libraries: 10000011h and
    // 10000015h for colours, 10000009h and 10000209h for depth.
    for pool in [false, true] {
        let image = PteKinds {
            kinds: [8, 8, 6],
            compressed: true,
            pool,
        };
        for (protection, local, kind) in [
            // Nothing named.
            (0, true, 8),
            (0, false, 6),
            (0x2000_0301, true, 8),
            // A kind as it is.
            (0x0301, true, 3),
            // Generic memory.
            (0x1000_0005, true, 8),
            (0x1000_0015, true, 8),
            (0x1000_0009, true, 9),
            (0x1000_0001, true, 9),
            (0x1000_0011, true, 9),
            (0x1000_0f09, true, 9),
            (0x1000_0015, false, 6),
            // S8, Z16, S8Z24, Z24S8, ZF32_X24S8.
            (0x1000_0109, true, 0xa),
            (0x1000_0209, true, 0xb),
            (0x1000_0309, true, 0xc),
            (0x1000_0305, true, 0xc),
            (0x1000_0409, true, 0xe),
            (0x1000_0509, true, 0xd),
            (0x1000_0309, false, 3),
        ] {
            assert_eq!(image.of_mapping(protection, local), kind, "{protection:x}");
        }
        // The driver has said that there is no compression.
        let plain = PteKinds {
            kinds: [6; 3],
            compressed: false,
            pool,
        };
        for (protection, kind) in [(0, 6), (0x1000_0015, 6), (0x1000_0209, 1), (0x1000_0509, 4)] {
            assert_eq!(plain.of_mapping(protection, true), kind, "{protection:x}");
        }
    }
    // An image of Vulkan that is not compressed, in a pool that can be.
    let (pool, pages) = (
        PteKinds {
            kinds: [8, 8, 6],
            compressed: true,
            pool: true,
        },
        PoolPages::default(),
    );
    for (first, protection, local, kind) in [
        (0, 0x1000_0011, true, 6),
        (0, 0x1000_0009, true, 6),
        (0, 0x1000_0209, true, 1),
        (0, 0x1000_0509, true, 4),
        (0, 0, true, 6),
        (1, 0, true, 8),
        (1, 0x1000_0015, false, 6),
        (1, 0x1000_0015, true, 8),
        (1, 0x1000_0009, true, 9),
        (1, 0x1000_0209, true, 0xb),
    ] {
        let found = pool.of_pages(&pages, first, 1, protection, local);
        assert_eq!(found, kind, "{first} {protection:x}");
    }
    assert_eq!((pool.for_windows(true), pool.for_windows(false)), (9, 6));
    let image = PteKinds {
        pool: false,
        ..pool
    };
    assert_eq!(image.of_pages(&pages, 0, 1, 0x1000_0011, true), 9);
    assert_eq!(PteKinds::PLAIN.for_windows(true), 6);
    assert!((0..=15)
        .filter(|&k| PteKinds::is_compressible(k))
        .eq(8..=14));
}

#[test]
fn a_card_that_cannot_compress_says_so() {
    let mut lines = CONFIG;
    lines[2] = 0;
    let mut off = CONFIG;
    off[3] = 1;
    for config in [None, Some(&lines), Some(&off)] {
        // D24S8, compressed if possible.
        let mut p = texture(0x0a_2004, 0x810, 4);
        let d = allocation::answer(&mut p, &Memory::new(config)).unwrap();
        assert_eq!(d.kinds.kinds, [3; 3]);
        assert!(!d.kinds.compressed);
        for at in [0xde, 0x11e] {
            assert_eq!(p[at + 1] & 0x30, 0, "{at:x}");
        }
    }
    // Turing has no raw mode. Its lines follow from the address.
    let mut turing = lines;
    turing[0] = 1;
    let memory = Memory::new(Some(&turing));
    assert_eq!(memory.lines, TagLines::ByAddress);
    assert_eq!(Memory::new(Some(&CONFIG)).lines, TagLines::One);
    let mut p = texture(0x0a_2004, 0x810, 4);
    let d = allocation::answer(&mut p, &memory).unwrap();
    assert!(d.kinds.compressed);
    // Without post-L2 compression a colour target has kind 9.
    let mut config = CONFIG;
    config[4] = 1;
    let mut p = texture(0x02_2004, 0x808, 4);
    let d = allocation::answer(&mut p, &Memory::new(Some(&config))).unwrap();
    assert_eq!(d.kinds.kinds, [9, 9, 6]);
}
