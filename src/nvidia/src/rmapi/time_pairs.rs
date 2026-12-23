//! `NV2080_CTRL_CMD_TIMER_GET_GPU_CPU_TIME_CORRELATION_INFO`: up to 16 pairs of the time of the PC and the time of the card, read
//! together, for a program that wants to turn one into the other. Vulkan and NVML ask for five at a time.

use nv_win_abi::wddm::esc_id;
use nv_win_abi::NvStatus;

pub const CMD: u32 = 0x2080_0406;
/// In the escape packet: the clock, the number of pairs, and the pairs.
const CLOCK: usize = 0x44;
const COUNT: usize = 0x45;
const PAIRS: usize = 0x4c;
const MOST: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// Microseconds since 1970.
    System,
    /// The time stamp counter of the processor.
    Stamp,
    /// The performance counter of Windows.
    Counter,
}

/// Fills the answer of an escape packet when it is this question. `read` gives the time of the PC and that of the card in ns.
pub fn fill(packet: &mut [u8], mut read: impl FnMut(Clock) -> (u64, u64)) {
    let word = |at: usize| {
        packet
            .get(at..at + 4)
            .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if word(0x10) != esc_id::RM_CONTROL_INLINE
        || word(0x38) != CMD
        || word(0x40) != 0
        || packet.len() < PAIRS + MOST * 16
    {
        return;
    }
    let count = usize::from(packet[COUNT]);
    let clock = match packet[CLOCK] & 0xf {
        1 => Clock::System,
        2 => Clock::Stamp,
        3 => Clock::Counter,
        _ => {
            packet[0x40..0x44].copy_from_slice(&NvStatus::INVALID_ARGUMENT.0.to_le_bytes());
            return;
        }
    };
    let pairs = packet[PAIRS..PAIRS + MOST * 16].as_chunks_mut::<16>().0;
    for pair in pairs.iter_mut().take(count) {
        let (cpu, gpu) = read(clock);
        pair[..8].copy_from_slice(&cpu.to_le_bytes());
        pair[8..].copy_from_slice(&gpu.to_le_bytes());
    }
}

/// Microseconds since 1970 from the system time of Windows (100 ns since 1601).
pub fn since_1970(system_time: u64) -> u64 {
    (system_time / 10).wrapping_sub(11_644_473_600_000_000)
}

/// The timer of the card in ns: two registers, the low half runs over every 4 s.
pub fn card_time(mut high: impl FnMut() -> u32, low: impl Fn() -> u32) -> u64 {
    let mut h = high();
    loop {
        let l = low();
        let after = high();
        // All ones: the card is gone.
        if after == h || after == u32::MAX {
            return u64::from(h) << 32 | u64::from(l);
        }
        h = after;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    fn question(clock: u8, count: u8, status: u32) -> Vec<u8> {
        let mut p = vec![0u8; 0x14c];
        p[0x10..0x14].copy_from_slice(&esc_id::RM_CONTROL_INLINE.to_le_bytes());
        p[0x38..0x3c].copy_from_slice(&CMD.to_le_bytes());
        p[0x40..0x44].copy_from_slice(&status.to_le_bytes());
        p[CLOCK..PAIRS].copy_from_slice(&[clock, count, 0, 0, 0, 0, 0, 0]);
        p
    }

    fn pairs(p: &[u8]) -> Vec<(u64, u64)> {
        p[PAIRS..]
            .as_chunks::<16>()
            .0
            .iter()
            .map(|c| {
                let at = |i: usize| u64::from_le_bytes(c[i..i + 8].try_into().unwrap());
                (at(0), at(8))
            })
            .take_while(|p| *p != (0, 0))
            .collect()
    }

    #[test]
    fn as_many_pairs_as_asked_for() {
        let mut n = 0;
        let mut p = question(1, 5, 0);
        fill(&mut p, |clock| {
            assert_eq!(clock, Clock::System);
            n += 1;
            (n, 100 + n)
        });
        assert_eq!(
            pairs(&p),
            [(1, 101), (2, 102), (3, 103), (4, 104), (5, 105)]
        );
        for (clock, count, status) in [(1, 5, 0x57), (1, 0, 0), (4, 5, 0)] {
            let mut p = question(clock, count, status);
            fill(&mut p, |_| (1, 1));
            assert_eq!(pairs(&p), []);
        }
        let mut p = question(3, 255, 0);
        fill(&mut p, |_| (1, 1));
        assert_eq!(pairs(&p).len(), 16);
        fill(&mut p[..0x44], |_| panic!("too short"));
    }

    #[test]
    fn times() {
        // 23 December 2026 11:32:30 UTC, from a recording: 0x6634b_9cc1ed61 us.
        assert_eq!(
            since_1970(134_424_991_502_000_000) / 1_000_000,
            1_798_025_550
        );
        let highs = std::cell::RefCell::new(vec![7, 6, 6, 5]);
        let time = card_time(|| highs.borrow_mut().pop().unwrap(), || 3);
        assert_eq!(time, 6 << 32 | 3);
        assert_eq!(card_time(|| u32::MAX, || u32::MAX), u64::MAX);
    }
}
