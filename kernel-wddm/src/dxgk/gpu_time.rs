//! The time of the card and the time of the PC.
use super::MappedBar0;
use nv_win_core::gpu::MmioAccess;
use nv_win_core::rmapi::time_pairs::{self, Clock};

const PTIMER_TIME_0: u32 = 0x9400;
const PTIMER_TIME_1: u32 = 0x9410;

/// The timer of the card, in ns.
pub(super) fn of_card(bar: &MappedBar0) -> u64 {
    time_pairs::card_time(|| bar.read32(PTIMER_TIME_1), || bar.read32(PTIMER_TIME_0))
}

/// The performance counter of Windows.
pub(super) fn counter() -> u64 {
    unsafe { crate::nt::KeQueryPerformanceCounter(core::ptr::null_mut()) as u64 }
}

fn of_pc(clock: Clock) -> u64 {
    if clock == Clock::Counter {
        return counter();
    }
    if clock == Clock::Stamp {
        return unsafe { core::arch::x86_64::_rdtsc() };
    }
    let mut now = 0;
    unsafe { crate::nt::KeQuerySystemTimePrecise(&mut now) };
    time_pairs::since_1970(now as u64)
}

/// Answers a program that asks for both times in an escape packet.
pub(super) fn fill_pairs(bar: &MappedBar0, packet: &mut [u8]) {
    time_pairs::fill(packet, |clock| (of_pc(clock), of_card(bar)));
}
