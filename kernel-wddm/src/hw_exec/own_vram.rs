//! VRAM that the driver keeps for itself below WDDM's segment 1 (GA10x and AD10x).

use super::{AtomicU32, AtomicU64, Ordering, M2};
use core::ptr;
use core::sync::atomic::fence;

/// All of it on one card. Zero-valid: there is none.
pub struct OwnMemory {
    /// BAR1's CPU physical address once BAR1 is a 1:1 window onto VRAM (GA10x after `ga10x_bar1_physical`), else 0.
    pub window: AtomicU64,
    base: AtomicU64,
    /// Number of 2 MiB pages, and a bit for each one in use.
    pages: AtomicU32,
    used: AtomicU64,
}

impl OwnMemory {
    /// Before the first channel of a start: base and size in bytes. Nobody uses it yet.
    pub fn set(&self, (base, size): (u64, u64)) {
        self.used.store(0, Ordering::Relaxed);
        self.base.store(base, Ordering::Relaxed);
        self.pages
            .store((size / M2).min(63) as u32, Ordering::Release);
    }
}

/// 2 MiB pages of it, one after the other.
pub struct OwnVram {
    /// SAFETY: it belongs to the adapter, which goes after its channels.
    memory: *const OwnMemory,
    first: u32,
    pages: u32,
}

impl OwnVram {
    /// Zeroed. `None` when so much is not free, or the CPU cannot reach it. PASSIVE_LEVEL.
    pub(super) fn alloc(memory: &OwnMemory, size: usize) -> Option<Self> {
        let bar1 = memory.window.load(Ordering::Relaxed);
        let all = memory.pages.load(Ordering::Acquire);
        let pages = (size as u64).div_ceil(M2) as u32;
        if bar1 == 0 || pages == 0 || pages > all {
            return None;
        }
        let block = (1u64 << pages) - 1;
        let first = (0..=all - pages).find(|first| {
            let mask = block << first;
            memory
                .used
                .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                    (used & mask == 0).then_some(used | mask)
                })
                .is_ok()
        })?;
        let own = Self {
            memory,
            first,
            pages,
        };
        let bytes = own.bytes();
        let view = unsafe {
            crate::nt::MmMapIoSpaceEx(
                bar1 + own.address(),
                bytes,
                crate::nt::PAGE_READWRITE | crate::nt::PAGE_WRITECOMBINE,
            )
        };
        if view.is_null() {
            return None;
        }
        let words = view.cast::<u64>();
        for i in 0..bytes / 8 {
            unsafe { ptr::write_volatile(words.add(i), 0) };
        }
        fence(Ordering::SeqCst);
        // Reading brings the last writes to the card.
        let _ = unsafe { ptr::read_volatile(words.add(bytes / 8 - 1)) };
        unsafe { crate::nt::MmUnmapIoSpace(view, bytes) };
        Some(own)
    }

    fn memory(&self) -> &OwnMemory {
        unsafe { &*self.memory }
    }

    pub(super) fn address(&self) -> u64 {
        self.memory().base.load(Ordering::Relaxed) + u64::from(self.first) * M2
    }

    pub(super) fn bytes(&self) -> usize {
        self.pages as usize * M2 as usize
    }
}

impl Drop for OwnVram {
    fn drop(&mut self) {
        let mask = ((1u64 << self.pages) - 1) << self.first;
        self.memory().used.fetch_and(!mask, Ordering::AcqRel);
    }
}
