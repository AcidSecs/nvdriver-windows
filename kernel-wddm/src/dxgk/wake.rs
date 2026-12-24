//! Ends the idle sleep of a card's completion poller: without it new work waited up to 1 ms for the next poll.

use super::{AtomicU32, KEvent, Ordering};
use crate::nt::{KeInitializeEvent, KeSetEvent, KeWaitForSingleObject};
use core::cell::UnsafeCell;

/// Zero-valid.
pub(crate) struct Wake {
    event: UnsafeCell<KEvent>,
    /// Nonzero once the event is initialized.
    ready: AtomicU32,
}

// Only ever touched through the kernel's event routines.
unsafe impl Sync for Wake {}

impl Wake {
    /// Before the first poller of the card.
    pub fn prepare(&self) {
        if self.ready.load(Ordering::Acquire) == 0 {
            // Synchronization event (type 1): each wake-up is consumed by one wait.
            unsafe { KeInitializeEvent(self.event.get(), 1, 0) };
            self.ready.store(1, Ordering::Release);
        }
    }

    /// Callable at IRQL <= DISPATCH_LEVEL.
    pub fn wake(&self) {
        if self.ready.load(Ordering::Acquire) != 0 {
            unsafe { KeSetEvent(self.event.get(), 0, 0) };
        }
    }

    /// The poller sleeps for `ticks` of 100 ns, or until somebody wakes it. PASSIVE_LEVEL.
    pub fn sleep(&self, ticks: i64) {
        let interval = -ticks;
        unsafe { KeWaitForSingleObject(self.event.get().cast(), 0, 0, 0, &interval) };
    }
}
