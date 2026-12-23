//! The answers to 140 allocations of Direct3D 12, Vulkan and CUDA (NVENC, NVDEC), recorded on the stock driver 621.47 with
//! an RTX 4060, an RTX 3050 and an RTX PRO 4000 Blackwell: `card | what the library sent | what the driver changed`, as
//! `offset:value`. The recordings end at 180h. The word at 102h is a random number and stands as 5a5a5a5a. Allocations made
//! without the kernel driver (`NoKmdAccess`) are left out.

use nv_win_core::surface::layout::{Kinds, Mmu, Policy};
use nv_win_core::wddm_state::allocation::{access::Versions, kinds::Rm, Metadata};
use nv_win_core::wddm_state::AllocationInput;

const RECORDS: &str = include_str!("data/allocations_621_47.txt");

type Private = [u8; AllocationInput::PRIVATE_BYTES];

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

fn answer(p: &mut Private, memory: &Rm) {
    let versions = Versions {
        major: 10,
        build: 26200,
        provider: 0x2600,
    };
    let mut input = AllocationInput::decode_for(p, versions).unwrap();
    let mut m = Metadata::capture(p);
    let (_, alignment) = m.answer(&mut input, memory).unwrap();
    assert!(
        alignment.is_power_of_two()
            && input
                .size
                .is_multiple_of(u64::from(alignment.min(0x1_0000)))
    );
    m.publish(&input, p);
}

#[test]
fn the_answers_are_those_of_the_stock_driver() {
    let memory = Rm {
        layout: Policy {
            mmu: Some(Mmu {
                big_page: 65536,
                large: [true, true, false],
            }),
            force_small: false,
            prefer_2m: false,
            compression_quantum: 65536,
            compression_floor: false,
            round_small_compressed: false,
        },
        kinds: Kinds::default(),
    };
    let word = |p: &Private, at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
    let mut wrong = 0;
    for line in RECORDS.lines() {
        let mut parts = line.split('|').skip(1);
        let mut ours: Private = [0; AllocationInput::PRIVATE_BYTES];
        put(&mut ours, words(parts.next().unwrap()));
        let mut stock = ours;
        put(&mut stock, words(parts.next().unwrap()));
        answer(&mut ours, &memory);
        let steps = (0..0x68).step_by(4).chain((0x6a..0x17e).step_by(4));
        let differences: Vec<_> = steps
            .filter(|&at| word(&ours, at) != word(&stock, at))
            .map(|at| format!("{at:x}: {:x} {:x}", word(&ours, at), word(&stock, at)))
            .collect();
        if !differences.is_empty() {
            wrong += 1;
            println!("{line}\n   at: ours stock: {differences:?}");
        }
        let mut again = ours;
        answer(&mut again, &memory);
        assert!(again == ours, "{line}");
    }
    assert_eq!(wrong, 0);
}
