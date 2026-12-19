//! Synthetic BAR0. Compare only the already selected F10/F14 pair.
//! The other reads keep the unrelated FB and TLB loops idle.
use super::flush_tlb_gb202;
use core::cell::Cell;
use nv_win_core::gpu::MmioAccess;

struct Pair<'a> {
    request: u32,
    replies: &'a [u32],
    reads: Cell<usize>,
}

impl MmioAccess for Pair<'_> {
    fn read32(&self, offset: u32) -> u32 {
        let n = self.reads.get();
        match offset {
            0x0007_0000 | 0x00b8_30b0 => {
                assert_eq!(n, 0);
                0
            }
            0x00b8_0f10 => {
                assert_eq!(n, 0, "resampled request");
                self.reads.set(1);
                self.request
            }
            0x00b8_0f14 => {
                assert_ne!(n, 0, "missing request sample");
                self.reads.set(n + 1);
                *self.replies.get(n - 1).expect("extra completion read")
            }
            _ => panic!("unexpected read {offset:#x}"),
        }
    }

    fn write32(&mut self, offset: u32, _value: u32) {
        assert_eq!(self.reads.get(), 0);
        assert!(matches!(offset, 0x0007_0000 | 0x00b8_30b0));
    }
}

fn check(request: u32, replies: &[u32]) {
    let mut pair = Pair {
        request,
        replies,
        reads: Cell::new(0),
    };
    flush_tlb_gb202(&mut pair);
    assert_eq!(pair.reads.get(), replies.len() + 1);
}

// 621.01 1409F733E and 140A1EED5 both include zero and 8Ch.
#[test]
fn busy_equality_still_requires_another_sample() {
    check(17, &[0x8000_0011, 0x8000_0011, 17]);
    check(0x8000_0001, &[0x8000_0001, 1]);
}

#[test]
fn busy_window_has_an_inclusive_upper_bound() {
    check(0x8d, &[0x8000_0001, 0x8000_0000]);
    check(0x7fff_ffff, &[0x8000_0000]);
    check(1, &[0x8000_0002]);
}

#[test]
fn pending_distance_wraps_in_the_low_31_bits() {
    check(0, &[0xffff_ff74, 0xffff_ffff, 0x8000_0000, 0]);
    check(0x8000_0000, &[0xffff_ff73]);
    check(0, &[0x7fff_ffff]);
}

#[test]
fn adapter_indices_use_one_queued_lock_and_restore_irql() {
    use crate::{host, nt};
    use nv_win_core::scheduler::indices::{Access, Bank, Operation};
    let m = unsafe { super::HwExecManager::alloc_uninit() };
    assert!(!m.is_null());
    let indices = unsafe { &mut (*m).indices };
    host::set_irql(1);
    host::trace_begin();
    for i in 0..128 {
        assert_eq!(indices.change(Bank::Secondary, Operation::Reserve), Some(i));
    }
    assert_eq!(indices.change(Bank::Secondary, Operation::Reserve), None);
    assert_eq!(indices.change(Bank::Channel, Operation::Reserve), Some(0));
    assert_eq!(
        indices.change(Bank::Secondary, Operation::Release(44)),
        Some(44)
    );
    assert_eq!(
        indices.change(Bank::Secondary, Operation::Reserve),
        Some(44)
    );
    let events = host::trace_end();
    assert_eq!(unsafe { nt::KeGetCurrentIrql() }, 1);
    host::set_irql(0);
    assert_eq!(events.len(), 132 * 2);
    let addr = events[0].1;
    for pair in events.chunks_exact(2) {
        assert_eq!(
            pair,
            [(3, addr, nt::DISPATCH_LEVEL), (4, addr, nt::DISPATCH_LEVEL)]
        );
    }
    unsafe {
        core::ptr::drop_in_place(m);
        nt::ExFreePoolWithTag(m.cast(), nt::NVWIN_POOL_TAG);
    }
}
