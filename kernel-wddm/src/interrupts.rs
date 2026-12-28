//! Interrupts for finished work. Every job this driver gives to a channel ends with the host's `NON_STALL_INTERRUPT`; that
//! interrupt wakes the completion poller, so the poller need not look all the time.
//!
//! Only with message-signaled interrupts: they are never shared, and one that nobody expects costs nothing. A shared line
//! that stays asserted would stop the PC.

use crate::klog;
use crate::nt::{KDpc, KDpcRoutine, KeFlushQueuedDpcs, KeInitializeDpc, KeInsertQueueDpc, Pvoid};
use crate::pci::MappedBar0;
use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use nv_win_core::gpu::cpu_intr::{
    leaf, leaf_en_clear, leaf_en_set, Notifications, MSI_REARM, TOP, TOP_EN_CLEAR, TOP_EN_SET,
};
use nv_win_core::gpu::display::evo::VECTOR;
use nv_win_core::gpu::MmioAccess;

/// So many interrupts in a row without anything pending: something is wrong, and they are switched off.
const EMPTY_LIMIT: u32 = 10_000;

/// All zero: switched off.
pub struct Interrupts {
    on: AtomicBool,
    /// Interrupts that came since `enable`.
    seen: AtomicU32,
    /// Interrupts in a row that had nothing pending.
    empty: AtomicU32,
    /// Written while `on` is false only.
    bits: UnsafeCell<Notifications>,
    /// Turing to Ada: the PCI interface sends the next message only after a write to `MSI_REARM`.
    rearm: AtomicBool,
    dpc: UnsafeCell<KDpc>,
}

unsafe impl Sync for Interrupts {}

impl Interrupts {
    /// Switches the notifications in `bits` on. After each, `wake` runs once at DISPATCH_LEVEL with `context`. `rearm`:
    /// the card is older than Hopper.
    ///
    /// # Safety
    /// PASSIVE_LEVEL, on a started adapter with message-signaled interrupts. `self` does not move, and `disable` runs
    /// before the adapter stops.
    pub unsafe fn enable(
        &self,
        bar0: &mut MappedBar0,
        bits: Notifications,
        rearm: bool,
        wake: KDpcRoutine,
        context: Pvoid,
    ) {
        if self.on.load(Ordering::Acquire) {
            return;
        }
        unsafe {
            *self.bits.get() = bits;
            KeInitializeDpc(self.dpc.get(), wake, context);
        }
        self.rearm.store(rearm, Ordering::Release);
        self.seen.store(0, Ordering::Release);
        self.empty.store(0, Ordering::Release);
        // `IntrWas`: top enables, top pending. `IntrOn`: subtrees, then leaves 0 to 5, two at a time.
        klog::record(
            b"IntrWas",
            u64::from(bar0.read32(TOP_EN_SET)),
            u64::from(bar0.read32(TOP)),
            0,
            0,
        );
        let two = |i: usize| u64::from(bits.leaves[i + 1]) << 32 | u64::from(bits.leaves[i]);
        klog::record(b"IntrOn", u64::from(bits.top), two(0), two(2), two(4));
        // Nobody else handles interrupts here: what an earlier driver left switched on would hold a subtree up for ever.
        bar0.write32(TOP_EN_CLEAR, u32::MAX);
        for (i, &ours) in bits.leaves.iter().enumerate() {
            if bits.top >> (i / 2) & 1 != 0 {
                bar0.write32(leaf_en_clear(i), !ours);
                bar0.write32(leaf(i), ours); // what is pending is old
                bar0.write32(leaf_en_set(i), ours);
            }
        }
        self.on.store(true, Ordering::Release);
        self.send_messages(bar0);
        bar0.write32(TOP_EN_SET, bits.top);
    }

    /// Switches them off. On return `wake` does not run any more.
    ///
    /// # Safety
    /// PASSIVE_LEVEL. The registers are still mapped.
    pub unsafe fn disable(&self, bar0: &mut MappedBar0) {
        if !self.on.swap(false, Ordering::AcqRel) {
            return;
        }
        let bits = unsafe { *self.bits.get() };
        bar0.write32(TOP_EN_CLEAR, bits.top);
        for (i, ours) in bits.leaves_of(bits.top) {
            bar0.write32(leaf_en_clear(i), ours);
        }
        let pending = bar0.read32(TOP); // the writes have arrived
        klog::record(
            b"IntrOff",
            u64::from(self.seen.load(Ordering::Acquire)),
            u64::from(pending),
            u64::from(self.empty.load(Ordering::Acquire)),
            0,
        );
        unsafe { KeFlushQueuedDpcs() };
    }

    /// The interrupt routine, at DIRQL: takes what is pending and queues `wake`. False when there was nothing of ours.
    /// `display` runs first when the display engine has something.
    ///
    /// # Safety
    /// `bar0` are the registers of the adapter whose interrupt this is.
    pub unsafe fn take(&self, bar0: &mut MappedBar0, display: impl Fn(&mut MappedBar0)) -> bool {
        if !self.on.load(Ordering::Acquire) {
            return false;
        }
        let bits = unsafe { &*self.bits.get() };
        // The next message comes when a subtree that is switched on becomes pending. With the subtrees off until the end
        // of this routine, one that is pending again by then counts too (`intrRetriggerTopLevel_TU102`).
        bar0.write32(TOP_EN_CLEAR, bits.top);
        self.send_messages(bar0);
        let mut found = false;
        for (i, ours) in bits.leaves_of(bar0.read32(TOP)) {
            let pending = bar0.read32(leaf(i)) & ours;
            if i == VECTOR.0 && pending & VECTOR.1 != 0 {
                display(bar0);
            }
            if pending != 0 {
                // Cleared before anybody looks for finished work, so nothing that ends later goes unnoticed.
                bar0.write32(leaf(i), pending);
                found = true;
            }
        }
        if found {
            self.empty.store(0, Ordering::Relaxed);
            self.seen.fetch_add(1, Ordering::Relaxed);
            unsafe { KeInsertQueueDpc(self.dpc.get(), null_mut(), null_mut()) };
        } else if self.empty.fetch_add(1, Ordering::Relaxed) >= EMPTY_LIMIT {
            // The subtrees stay off; `disable` does the rest later.
            self.seen.store(0, Ordering::Relaxed);
            return false;
        }
        bar0.write32(TOP_EN_SET, bits.top);
        found
    }

    fn send_messages(&self, bar0: &mut MappedBar0) {
        if self.rearm.load(Ordering::Relaxed) {
            bar0.write32(MSI_REARM, 0);
        }
    }

    /// Interrupts have come: the poller may rely on them.
    pub fn working(&self) -> bool {
        self.on.load(Ordering::Relaxed) && self.seen.load(Ordering::Relaxed) != 0
    }
}
