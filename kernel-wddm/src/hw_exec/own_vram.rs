//! VRAM that the driver keeps for itself below WDDM's segment 1 (GA10x and AD10x).

use super::{AtomicU32, AtomicU64, Ordering, M2};
use core::ptr;
use core::sync::atomic::fence;

/// All of it on one card. Zero-valid: there is none.
pub struct OwnMemory {
    /// BAR1's CPU physical address once BAR1 is a 1:1 window onto VRAM (GA10x after `ga10x_bar1_physical`), else 0.
    pub window: AtomicU64,
    base: AtomicU64,
    size: AtomicU64,
    /// Bytes of one part: 1 MiB, or more, so that the bits of `used` are enough.
    part: AtomicU64,
    /// Number of parts, and a bit for each one in use.
    parts: AtomicU32,
    used: AtomicU64,
}

impl OwnMemory {
    /// Before the first channel of a start: base and size in bytes. Nobody uses it yet.
    pub fn set(&self, (base, size): (u64, u64)) {
        let part = (1 << 20) * size.div_ceil(64 << 20).next_power_of_two();
        self.used.store(0, Ordering::Relaxed);
        self.base.store(base, Ordering::Relaxed);
        self.size.store(size, Ordering::Relaxed);
        self.part.store(part, Ordering::Relaxed);
        self.parts
            .store((size / part).min(63) as u32, Ordering::Release);
    }

    /// The first byte after it: what is there belongs to Windows. 0 when there is none.
    pub fn end(&self) -> u64 {
        self.base.load(Ordering::Relaxed) + self.size.load(Ordering::Relaxed)
    }
}

/// Parts of it, one after the other.
pub struct OwnVram {
    /// SAFETY: it belongs to the adapter, which goes after its channels.
    memory: *const OwnMemory,
    first: u32,
    parts: u32,
}

impl OwnVram {
    /// Zeroed. From 2 MiB on it has whole large pages. `None` when so much is not free, or the CPU cannot reach it.
    /// PASSIVE_LEVEL.
    pub(super) fn alloc(memory: &OwnMemory, size: usize) -> Option<Self> {
        let bar1 = memory.window.load(Ordering::Relaxed);
        let all = memory.parts.load(Ordering::Acquire);
        if bar1 == 0 || all == 0 || size == 0 {
            return None;
        }
        let part = memory.part.load(Ordering::Relaxed);
        let step = if size as u64 >= M2 {
            M2.div_ceil(part)
        } else {
            1
        };
        let parts = (size as u64).div_ceil(part).next_multiple_of(step) as u32;
        if parts > all {
            return None;
        }
        let block = (1u64 << parts) - 1;
        // It starts on 2 MiB, so every place for a large page does, too.
        let first = (0..=all - parts).step_by(step as usize).find(|first| {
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
            parts,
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

    fn part(&self) -> u64 {
        self.memory().part.load(Ordering::Relaxed)
    }

    pub(super) fn address(&self) -> u64 {
        self.memory().base.load(Ordering::Relaxed) + u64::from(self.first) * self.part()
    }

    pub(super) fn bytes(&self) -> usize {
        self.parts as usize * self.part() as usize
    }
}

impl Drop for OwnVram {
    fn drop(&mut self) {
        let mask = ((1u64 << self.parts) - 1) << self.first;
        self.memory().used.fetch_and(!mask, Ordering::AcqRel);
    }
}
