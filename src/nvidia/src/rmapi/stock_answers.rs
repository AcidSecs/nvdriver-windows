//! Private questions of NVIDIA's libraries to the driver, with the answers of 621.47, as recorded with an RTX 4060, an RTX 3050 and
//! an RTX PRO 4000 Blackwell in one PC. The libraries go by them. With other answers nvoglv64.dll presented the pictures of a
//! Vulkan window in a way of its own, which Windows refused, and not through a DXGI swap chain.
//!
//! An answer is a number in the packet header, not an NV_STATUS: 1 is success, a negative one says why there is no answer.

use super::gpu_list;
use crate::gpu::chip_arch::ArchFamily;
use crate::gpu::ProbedIdentity;
use core::sync::atomic::{AtomicU64, Ordering};
use nv_win_abi::wddm::{esc_id, NVL_ESC_HEADER_BYTES, NVL_ESC_SIGNATURE};
use nv_win_abi::NvStatus;

fn word(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([p[4 * i], p[4 * i + 1], p[4 * i + 2], p[4 * i + 3]])
}

fn put(p: &mut [u8], i: usize, v: u32) {
    p[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
}

const DISPLAY_CAPS: u32 = 0x0073_0101;
const DISPLAY_HEADS: u32 = 0x0073_0102;
const DISPLAY_ACTIVE: u32 = 0x0073_010c;
/// The displays the connectors could have, and those that are there.
const DISPLAY_SUPPORTED: u32 = 0x0073_0107;
const DISPLAY_CONNECTED: u32 = 0x0073_0108;
/// Unknown name, on the NV2081 object: zeros.
const BINARY_0108: u32 = 0x2081_0108;
/// Unknown name, on the NV208F object: 2 and 0. NVML asks it for the checksum of the board's settings.
const DIAG_1105: u32 = 0x208f_1105;
/// `NV0000_CTRL_CMD_GPUACCT_GET_ACCOUNTING_STATE`: 1 is off. This driver keeps no accounts of ended programs, so they can only be
/// turned off, and there is nothing to clear.
const ACCOUNTING_STATE: u32 = 0x0000_0b02;
const SET_ACCOUNTING: u32 = 0x0000_0b01;
const CLEAR_ACCOUNTING: u32 = 0x0000_0b05;
/// `NV0000_CTRL_CMD_SYSTEM_GET_P2P_CAPS_V2`: up to 32 GPUs and what they can do with each other's memory.
const PEER_CAPS: u32 = 0x0000_012b;
const PEER_CAPS_BYTES: usize = 0x209c;
/// `NV2080_CTRL_GPU_GET_NVENC_SW_SESSION_INFO`: how many encoder sessions there are, and an address for the list of them.
const ENCODER_SESSIONS: u32 = 0x2080_016e;
/// `NV0000_CTRL_CMD_SYSTEM_GET_RM_INSTANCE_ID` tells one run of the driver from the next: the microseconds since 1970 at which it was
/// loaded.
const INSTANCE_ID: u32 = 0x0000_0139;
/// `NV2080_CTRL_CMD_BUS_GET_PCIE_CPL_ATOMICS_CAPS`, from the config space of the card: see [`super::bus_info::Link::atomics`].
pub const ATOMICS: u32 = 0x2080_1830;

static LOADED_US: AtomicU64 = AtomicU64::new(0);

/// The driver was loaded at this time of Windows: 100 ns since 1601.
pub fn note_load(now: i64) {
    const YEAR_1970: i64 = 116_444_736_000_000_000;
    let us = now.saturating_sub(YEAR_1970).max(0) / 10;
    LOADED_US.store(us.cast_unsigned(), Ordering::Relaxed);
}

/// Whether [`control`] answers this control. The firmware must not be asked then.
pub fn is_control(cmd: u32) -> bool {
    matches!(
        cmd,
        DISPLAY_CAPS
            | DISPLAY_HEADS
            | DISPLAY_ACTIVE
            | DISPLAY_SUPPORTED
            | DISPLAY_CONNECTED
            | BINARY_0108
            | DIAG_1105
            | ACCOUNTING_STATE
            | SET_ACCOUNTING
            | CLEAR_ACCOUNTING
            | PEER_CAPS
            | ENCODER_SESSIONS
            | INSTANCE_ID
            | ATOMICS
    )
}

/// No GPU reaches the memory of another one. 621.47 says the same about these cards.
fn peer_caps(p: &mut [u8]) {
    const GPUS: usize = 32;
    const CAPS: usize = GPUS + 1;
    const PEER_IDS: usize = CAPS + 6;
    const NOT_SUPPORTED: u8 = 5;
    let gpus = (word(p, GPUS) as usize).min(GPUS);
    for (i, v) in [0x800, 0, 0].into_iter().enumerate() {
        put(p, CAPS + i, v);
    }
    // Reads, writes, NVLink, atomics and so on, a byte for each.
    p[4 * (CAPS + 3)..][..9].fill(NOT_SUPPORTED);
    for i in 0..gpus * gpus {
        put(p, PEER_IDS + i, u32::MAX);
    }
}

/// Controls of the RM that no code of this driver stands behind, answered as recorded on cards without a monitor. A card that
/// says it has no display heads makes nvoglv64.dll present the pictures of a Vulkan window itself, which Windows refuses.
pub fn control(identity: Option<ProbedIdentity>, cmd: u32, p: &mut [u8]) -> Option<NvStatus> {
    match (cmd, p.len()) {
        (DISPLAY_CAPS, 2) => p.copy_from_slice(match identity?.arch_family {
            ArchFamily::Ampere => &[0x81, 0x6f],
            ArchFamily::Ada => &[0x81, 0x2f],
            _ => &[0x91, 0x2c],
        }),
        // All of them, or with flag 1 only those a client drives.
        (DISPLAY_HEADS, 12) => {
            let heads = if word(p, 1) & 1 == 0 { 4 } else { 0 };
            put(p, 2, heads);
        }
        // The display of a head: none.
        (DISPLAY_ACTIVE, 20) => p[12..].fill(0),
        (DISPLAY_SUPPORTED, 12) => {
            let displays = match identity?.arch_family {
                ArchFamily::Blackwell2 => 0xff00,
                _ => 0x3f00,
            };
            put(p, 1, displays);
            put(p, 2, displays);
        }
        // None of those asked for, and no reason to ask again.
        (DISPLAY_CONNECTED, 16) => p[8..].fill(0),
        (DIAG_1105, 8) => {
            put(p, 0, 2);
            put(p, 1, 0);
        }
        (ACCOUNTING_STATE, 12) => put(p, 2, 1),
        (SET_ACCOUNTING, 12) if word(p, 2) != 1 => return Some(NvStatus::NOT_SUPPORTED),
        (SET_ACCOUNTING, 12) | (CLEAR_ACCOUNTING, 8) => {}
        (PEER_CAPS, PEER_CAPS_BYTES) => peer_caps(p),
        // None, as the stock driver says without statistics of the encoder.
        (ENCODER_SESSIONS, 16) => put(p, 0, 0),
        (INSTANCE_ID, 8) => p.copy_from_slice(&LOADED_US.load(Ordering::Relaxed).to_le_bytes()),
        (BINARY_0108, _) => p.fill(0),
        _ => return None,
    }
    Some(NvStatus::OK)
}

/// Tables of a control that has the address for them in its packet: `NV0080_CTRL_CMD_NVENC_GET_CAPS`, `NV0080_CTRL_CMD_BSP_GET_CAPS`.
/// The same on all three cards.
pub fn caps_table(cmd: u32) -> Option<&'static [u8]> {
    match cmd {
        0x0080_1b01 => Some(&[0; 6]),
        0x0080_1c01 => Some(&[1, 0, 0, 0, 0x16, 0, 0, 0]),
        _ => None,
    }
}

/// The number in the header when the RM refused a control.
const RM_REFUSED: i32 = -19;

const REFUSED: u32 = 0x0100_00a7;

/// Whether 621.47 as well fails this escape (`failed`) or answers the question with another number than success: nothing is
/// wrong then.
pub fn is_usual(id: u32, failed: bool) -> bool {
    if failed {
        return id == REFUSED;
    }
    matches!(
        id,
        0x0100_00a4
            | 0x0100_00fb
            | esc_id::KMD_CUDA_QUERY_UVA_RANGE
            | 0x0100_0116
            | 0x0100_0152
            | 0x0200_000c
            | esc_id::RM_CONTROL_INLINE
    )
}

/// The header of an answered packet: 1 at +14h, and without success the size of the header alone.
pub fn finish(packet: &mut [u8]) {
    if packet.len() < NVL_ESC_HEADER_BYTES || word(packet, 0) != NVL_ESC_SIGNATURE {
        return;
    }
    put(packet, 5, 1);
    if word(packet, 4) == esc_id::RM_CONTROL_INLINE && packet.len() >= 0x44 && word(packet, 16) != 0
    {
        put(packet, 11, RM_REFUSED as u32);
    }
    if word(packet, 11) as i32 <= 0 {
        put(packet, 2, NVL_ESC_HEADER_BYTES as u32);
    }
}

/// What the answers say about the card.
#[derive(Clone, Copy)]
pub struct Card {
    /// The RM's number of the GPU.
    pub gpu_id: u32,
    /// An RTX PRO, a Quadro or a Tesla, and no GeForce.
    pub professional: bool,
}

/// NVAPI's question what kind of GPU this is: the id of the GPU, the kind, and what it can do.
pub const GPU_KIND: u32 = 0x0700_0033;

/// NVAPI's question for the memory of the card, in bytes: 0x48 of them, see [`memory_info`].
const MEMORY_INFO: u32 = 0x0100_0169;

/// The numbers for the answer, in bytes.
pub struct Memory {
    /// On the board.
    pub board: u64,
    /// The part of it that programs can have.
    pub usable: u64,
    /// What they have now.
    pub used: u64,
    /// The memory of the PC.
    pub system: u64,
}

/// Answers the question for the memory: on the board, usable, 0, the half of the PC's memory that a card can use, and the
/// free part of the second number. The counters of evictions behind them stay 0.
pub fn memory_info(packet: &mut [u8], now: impl FnOnce() -> Memory) {
    if packet.len() != NVL_ESC_HEADER_BYTES + 0x48 || word(packet, 4) != MEMORY_INFO {
        return;
    }
    let m = now();
    let free = m.usable.saturating_sub(m.used);
    let places = packet[NVL_ESC_HEADER_BYTES..].as_chunks_mut::<8>().0;
    let numbers = [m.board, m.usable, 0, m.system / 2, free, 0, 0, 0, 0];
    for (place, v) in places.iter_mut().zip(numbers) {
        *place = v.to_le_bytes();
    }
}

/// Answers the packet with this id, whose parameters are `p`. `None`: it is none of those here. An error fails the whole
/// escape.
pub fn answer(id: u32, card: Card, p: &mut [u8]) -> Option<Result<i32, NvStatus>> {
    let gpu_id = card.gpu_id;
    let code = match (id, p.len()) {
        (0x0100_0083, 0xf0) if word(p, 0) == 4 && word(p, 3) == 0x12 => {
            for (i, v) in [(4, 8), (6, 1), (8, 0x0101_0101), (9, 1)] {
                put(p, i, v);
            }
            1
        }
        (0x0100_00a4, 0x36) if word(p, 2) == 0x1_0000 => -1,
        (REFUSED, 0x990) => return Some(Err(NvStatus::INVALID_ARGUMENT)),
        (0x0100_00fb, 4) => 0,
        (esc_id::KMD_GET_GPU_ID, 4) => {
            put(p, 0, gpu_id);
            1
        }
        // Where CUDA may put addresses of 32 bits: valid (a byte), alignment, first and last address.
        (esc_id::KMD_CUDA_QUERY_UVA_RANGE, 0x15) => {
            p[0] = 1;
            p[1..5].copy_from_slice(&0x20_0000u32.to_le_bytes());
            p[5..13].copy_from_slice(&0x2000_0000u64.to_le_bytes());
            p[13..].copy_from_slice(&0xffff_ffffu64.to_le_bytes());
            0
        }
        (0x0100_0116, 9) => {
            put(p, 1, 1);
            -14
        }
        (0x0100_0124, 0x18) => {
            p.fill(0);
            1
        }
        (0x0100_0152, 0xe) => -23,
        (0x0200_000c, 0x7c) if word(p, 2) == 1 => -14,
        (0x0200_001d, 4) => {
            put(p, 0, 1);
            1
        }
        (0x0200_001e, 8) => 1,
        (0x0200_003f, 5) => {
            p.fill(0);
            1
        }
        (gpu_list::ID, gpu_list::BYTES) => {
            gpu_list::write(p, [gpu_id].into_iter());
            1
        }
        (gpu_list::LOGICAL_ID, gpu_list::LOGICAL_BYTES) => {
            gpu_list::write_logical(p, [gpu_id].into_iter());
            1
        }
        (gpu_list::GROUP_ID, gpu_list::GROUP_BYTES) => {
            gpu_list::write_group(p, [gpu_id].into_iter());
            1
        }
        (gpu_list::MEMBERS_ID, gpu_list::MEMBERS_BYTES) => {
            gpu_list::write_members(p, [gpu_id].into_iter());
            1
        }
        // The displays of a GPU that has none.
        (0x0700_0008, 0x20) => 1,
        (0x0700_0016, 8) => {
            put(p, 1, word(p, 0));
            1
        }
        (0x0700_0023, 0x20) => 0,
        (GPU_KIND, 0xc) => {
            let kind = if card.professional {
                [0x11, 0x1_0101]
            } else {
                [1, 0x1_0000]
            };
            put(p, 1, kind[0]);
            put(p, 2, kind[1]);
            1
        }
        _ => return None,
    };
    Some(Ok(code))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    fn asked(id: u32, size: usize, words: &[u32]) -> (Option<Result<i32, NvStatus>>, Vec<u32>) {
        let mut p = vec![0u8; size.next_multiple_of(4)];
        for (i, w) in words.iter().enumerate() {
            put(&mut p, i, *w);
        }
        let card = Card {
            gpu_id: 0xb00,
            professional: false,
        };
        let answer = answer(id, card, &mut p[..size]);
        (answer, (0..p.len() / 4).map(|i| word(&p, i)).collect())
    }

    #[test]
    fn the_ids_of_the_gpus() {
        assert_eq!(asked(0x0100_010e, 4, &[]), (Some(Ok(1)), vec![0xb00]));
        assert_eq!(
            asked(0x0700_0016, 8, &[0x200]),
            (Some(Ok(1)), vec![0x200; 2])
        );
        let (code, list) = asked(gpu_list::ID, 0x208, &[1]);
        assert_eq!((code, &list[..4]), (Some(Ok(1)), &[1, 1, 0xb00, 0][..]));
        assert_eq!((list.len(), &list[66..68]), (130, &[1, 0][..]));
        let mut p = vec![7u8; 0x208];
        gpu_list::write(&mut p, [0x100, 0x200, 0xb00].into_iter());
        let words: Vec<u32> = (1..7).map(|i| word(&p, i)).collect();
        assert_eq!(words, [3, 0x100, 0x200, 0xb00, 0, 0]);
        assert_eq!([word(&p, 66), word(&p, 68), word(&p, 69)], [1, 1, 0]);
    }

    /// The handle of the logical GPU number `n` in the recording.
    fn recorded_row(n: usize) -> [u8; 4] {
        [0xaa00_0001u32, 0xaa00_0102, 0xaa00_0203][n].to_le_bytes()
    }

    /// The words of the recording, of an RTX 4060, an RTX 3050 and an RTX PRO 4000 Blackwell.
    #[test]
    fn what_nvapi_asks() {
        let mut p = vec![7u8; gpu_list::LOGICAL_BYTES];
        gpu_list::write_logical(&mut p, [0x100, 0xb00, 0x200].into_iter());
        let words: Vec<(usize, u32)> = (1..p.len() / 4)
            .map(|i| (4 * i, word(&p, i)))
            .filter(|w| w.1 != 0)
            .collect();
        let row = |at: usize, handle: u32, gpu: u32| {
            [
                (at, handle),
                (at + 4, gpu),
                (at + 0x204, 1),
                (at + 0x208, gpu),
                (at + 0x210, 1),
            ]
        };
        let mut recorded = vec![(4, 3)];
        recorded.extend(row(8, 0xaa00_0001, 0x100));
        recorded.extend(row(0x21c, 0xaa00_0102, 0xb00));
        recorded.extend(row(0x430, 0xaa00_0203, 0x200));
        assert_eq!(words, recorded);
        let (code, own) = asked(gpu_list::LOGICAL_ID, 0x8508, &[1]);
        assert_eq!(code, Some(Ok(1)));
        assert_eq!(own[..4], [1, 1, 0xaa00_0001, 0xb00]);
        assert_eq!(
            asked(GPU_KIND, 0xc, &[0xb00, 0x7fff, 1]),
            (Some(Ok(1)), vec![0xb00, 1, 0x1_0000])
        );
        // From a card to its logical GPU and back.
        assert_eq!(
            asked(gpu_list::GROUP_ID, 8, &[0xb00]),
            (Some(Ok(1)), vec![0xb00, 0xaa00_0001])
        );
        let (code, members) = asked(gpu_list::MEMBERS_ID, 0x108, &[0xaa00_0001]);
        assert_eq!(code, Some(Ok(1)));
        assert_eq!(members[..4], [0xaa00_0001, 1, 0xb00, 0]);
        let cards = || [0x100, 0xb00, 0x200].into_iter();
        for (n, gpu) in (0..).zip(cards()) {
            let mut p = vec![0u8; gpu_list::GROUP_BYTES];
            put(&mut p, 0, gpu);
            gpu_list::write_group(&mut p, cards());
            let handle = word(&p, 1);
            assert_eq!(handle, word(&recorded_row(n), 0));
            let mut p = vec![0u8; gpu_list::MEMBERS_BYTES];
            put(&mut p, 0, handle);
            gpu_list::write_members(&mut p, cards());
            assert_eq!([0, 1, 2, 3].map(|i| word(&p, i)), [handle, 1, gpu, 0]);
        }
        // Nobody has this card and this handle.
        assert_eq!(asked(gpu_list::GROUP_ID, 8, &[0x300]).1, [0x300, 0]);
        assert_eq!(
            asked(gpu_list::MEMBERS_ID, 0x108, &[0xb00]).1[..3],
            [0xb00, 0, 0]
        );
        gpu_list::write_group(&mut [0; 7], cards());
        gpu_list::write_members(&mut [0; 9], cards());
        let mut p = [0u8; 12];
        let card = Card {
            gpu_id: 0x200,
            professional: true,
        };
        assert_eq!(answer(GPU_KIND, card, &mut p), Some(Ok(1)));
        assert_eq!([1, 2].map(|i| word(&p, i)), [0x11, 0x1_0101]);
        let displays = asked(0x0700_0008, 0x20, &[0xb00, 1]);
        assert_eq!((displays.0, displays.1[1]), (Some(Ok(1)), 1));
        assert_eq!(asked(0x0700_0023, 0x20, &[0xb00, 2]).0, Some(Ok(0)));
    }

    #[test]
    fn the_memory_nvapi_shows() {
        let mut packet = vec![0u8; NVL_ESC_HEADER_BYTES + 0x48];
        put(&mut packet, 4, 0x0100_0169);
        // The numbers of the RTX 4060.
        let now = || Memory {
            board: 0x1_ffc0_0000,
            usable: 0x1_f140_0000,
            used: 0x1000,
            system: 0x1f_ec3c_8000,
        };
        memory_info(&mut packet, now);
        let long = |i: usize| {
            u64::from(word(&packet, 12 + 2 * i)) | u64::from(word(&packet, 13 + 2 * i)) << 32
        };
        assert_eq!([0, 1, 2].map(long), [0x1_ffc0_0000, 0x1_f140_0000, 0]);
        assert_eq!([3, 4].map(long), [0xf_f61e_4000, 0x1_f13f_f000]);
        assert_eq!([5, 6, 7, 8].map(long), [0; 4]);
        let mut other = vec![0u8; NVL_ESC_HEADER_BYTES + 0x48];
        memory_info(&mut other, || unreachable!());
        assert!(other.iter().all(|b| *b == 0));
    }

    #[test]
    fn answers_as_recorded() {
        // The words of the packets as they stand in the recording, the last one cut at the end of the packet.
        let uva = [0x2000_0001, 0, 0x20, 0xffff_ff00, 0xff, 0];
        assert_eq!(asked(0x0100_0113, 0x15, &[]), (Some(Ok(0)), uva.to_vec()));
        assert_eq!(asked(0x0100_0116, 9, &[]), (Some(Ok(-14)), vec![0, 1, 0]));
        assert_eq!(
            asked(0x0100_0124, 0x18, &[1, 0, 0x470, 0, 0x46c]),
            (Some(Ok(1)), vec![0; 6])
        );
        assert_eq!(
            asked(0x0200_003f, 5, &[0x147800]),
            (Some(Ok(1)), vec![0; 2])
        );
        assert_eq!(
            asked(0x0200_001e, 8, &[0x32, 5]),
            (Some(Ok(1)), vec![0x32, 5])
        );
        let (code, words) = asked(0x0100_0083, 0xf0, &[4, 0, 0, 0x12]);
        assert_eq!(code, Some(Ok(1)));
        assert_eq!(words[..11], [4, 0, 0, 0x12, 8, 0, 1, 0, 0x0101_0101, 1, 0]);
        let refused = Some(Err(NvStatus::INVALID_ARGUMENT));
        assert_eq!(asked(REFUSED, 0x990, &[]).0, refused);
        assert!(is_usual(REFUSED, true) && !is_usual(REFUSED, false));
        for (id, size, words, code) in [
            (0x0100_00a4, 0x36, &[0, 0, 0x1_0000][..], -1),
            (0x0100_00fb, 4, &[], 0),
            (0x0100_0152, 0xe, &[], -23),
            (0x0200_000c, 0x7c, &[0, 3, 1], -14),
        ] {
            let (answer, after) = asked(id, size, words);
            assert_eq!(answer, Some(Ok(code)), "{id:x}");
            assert_eq!(after[..words.len()], *words);
        }
    }

    #[test]
    fn no_encoder_sessions() {
        let mut p = [0x10u8; 16];
        assert!(is_control(ENCODER_SESSIONS));
        assert_eq!(control(None, ENCODER_SESSIONS, &mut p), Some(NvStatus::OK));
        assert_eq!((word(&p, 0), word(&p, 2)), (0, 0x1010_1010));
        assert_eq!(control(None, ENCODER_SESSIONS, &mut p[..8]), None);
    }

    #[test]
    fn a_run_of_the_driver_has_a_number() {
        // 621.47 had this number after its start at 02:45:14.496804 UTC on 2026-12-24.
        note_load(116_444_736_000_000_000 + 1_798_080_314_496_804 * 10 + 3);
        let mut p = [0u8; 8];
        assert_eq!(control(None, INSTANCE_ID, &mut p), Some(NvStatus::OK));
        assert_eq!(u64::from_le_bytes(p), 0x6_6358_326c_5724);
        note_load(0);
        assert_eq!(control(None, INSTANCE_ID, &mut p), Some(NvStatus::OK));
        assert_eq!(p, [0; 8]);
        // This one needs the card.
        assert!(is_control(INSTANCE_ID) && is_control(ATOMICS));
        assert_eq!(control(None, ATOMICS, &mut p[..4]), None);
    }

    #[test]
    fn a_card_without_a_monitor_has_display_heads() {
        let heads = |flags: u32| {
            let mut p = [0u8; 12];
            put(&mut p, 1, flags);
            assert_eq!(control(None, DISPLAY_HEADS, &mut p), Some(NvStatus::OK));
            [0, 1, 2].map(|i| word(&p, i))
        };
        assert_eq!([heads(0), heads(1)], [[0, 0, 4], [0, 1, 0]]);
        let mut p = [0u8; 20];
        put(&mut p, 1, 3);
        put(&mut p, 3, 7);
        assert_eq!(control(None, DISPLAY_ACTIVE, &mut p), Some(NvStatus::OK));
        assert_eq!([0, 1, 2, 3, 4].map(|i| word(&p, i)), [0, 3, 0, 0, 0]);
        assert_eq!(control(None, 0x0073_0120, &mut p), None);
        assert!(is_control(DISPLAY_HEADS) && !is_control(0x0073_0120));
        assert_eq!(control(None, DISPLAY_CAPS, &mut [0; 2]), None);
        assert_eq!(control(None, DISPLAY_SUPPORTED, &mut [0; 12]), None);
        let mut p = [0u8; 16];
        put(&mut p, 2, 0x3f00);
        put(&mut p, 3, 9);
        assert_eq!(control(None, DISPLAY_CONNECTED, &mut p), Some(NvStatus::OK));
        assert_eq!(p, [0; 16]);
    }

    #[test]
    fn what_nvml_asks_besides() {
        let mut p = [0u8; 12];
        put(&mut p, 0, 0xb00);
        assert_eq!(control(None, ACCOUNTING_STATE, &mut p), Some(NvStatus::OK));
        assert_eq!([0, 1, 2].map(|i| word(&p, i)), [0xb00, 0, 1]);
        assert_eq!(control(None, SET_ACCOUNTING, &mut p), Some(NvStatus::OK));
        assert_eq!(
            control(None, CLEAR_ACCOUNTING, &mut p[..8]),
            Some(NvStatus::OK)
        );
        put(&mut p, 2, 0);
        let on = control(None, SET_ACCOUNTING, &mut p);
        assert_eq!(on, Some(NvStatus::NOT_SUPPORTED));
        assert!(is_control(SET_ACCOUNTING) && is_control(CLEAR_ACCOUNTING));
        assert_eq!(control(None, DIAG_1105, &mut p[..8]), Some(NvStatus::OK));
        assert_eq!([0, 1].map(|i| word(&p, i)), [2, 0]);
        assert_eq!(control(None, DIAG_1105, &mut p), None);
    }

    #[test]
    fn gpus_do_not_reach_each_others_memory() {
        // The words of the recording: the RTX 4060 and the RTX 3050.
        let mut p = vec![0u8; PEER_CAPS_BYTES];
        for (i, v) in [(0, 0x100), (1, 0xb00), (32, 2)] {
            put(&mut p, i, v);
        }
        assert_eq!(control(None, PEER_CAPS, &mut p), Some(NvStatus::OK));
        let words: Vec<u32> = (0..p.len() / 4).map(|i| word(&p, i)).collect();
        assert_eq!(words[..3], [0x100, 0xb00, 0]);
        assert_eq!(words[32..39], [2, 0x800, 0, 0, 0x0505_0505, 0x0505_0505, 5]);
        assert_eq!(words[39..43], [u32::MAX; 4]);
        assert!(words[43..].iter().all(|w| *w == 0));
        put(&mut p, 32, u32::MAX);
        assert_eq!(control(None, PEER_CAPS, &mut p), Some(NvStatus::OK));
        assert_eq!(word(&p, 39 + 1024), 0);
        assert_eq!(control(None, PEER_CAPS, &mut p[..16]), None);
        assert!(is_control(PEER_CAPS));
    }

    #[test]
    fn the_header_of_an_answer() {
        // From a recording: the RTX 4060 does not know NV2080_CTRL_CMD_GPU_QUERY_ECC_STATUS.
        let packet = |status: u32, code: u32| {
            let mut p = vec![0u8; 0x764];
            for (i, w) in [
                (0, NVL_ESC_SIGNATURE),
                (2, 0x764),
                (4, esc_id::RM_CONTROL_INLINE),
            ] {
                put(&mut p, i, w);
            }
            put(&mut p, 11, code);
            put(&mut p, 16, status);
            finish(&mut p);
            [2, 5, 11, 16].map(|i| word(&p, i))
        };
        assert_eq!(packet(0x56, 1), [0x30, 1, 0xffff_ffed, 0x56]);
        assert_eq!(packet(0, 1), [0x764, 1, 1, 0]);
        let mut other = vec![0u8; 0x764];
        finish(&mut other);
        assert!(other.iter().all(|b| *b == 0));
        finish(&mut [0u8; 8]);
    }

    #[test]
    fn other_questions_are_not_for_this_list() {
        assert_eq!(asked(0x0100_010e, 8, &[]).0, None);
        assert_eq!(asked(0x0100_00a4, 0x36, &[]).0, None);
        assert_eq!(asked(0x0500_002b, 4, &[]).0, None);
    }
}
