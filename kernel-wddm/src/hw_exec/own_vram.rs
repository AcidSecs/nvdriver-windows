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

/// What was in the parts in use. The card loses it when it sleeps.
pub struct Saved {
    used: u64,
    bytes: usize,
    /// One part after the other.
    copy: *mut u64,
}

impl OwnMemory {
    /// BAR1 onto one part of it, as long as `job` runs.
    unsafe fn with_part<T>(&self, part: usize, job: impl FnOnce(*mut u64) -> T) -> Option<T> {
        let window = self.window.load(Ordering::Relaxed);
        if window == 0 {
            return None;
        }
        let bytes = self.part.load(Ordering::Relaxed);
        let at = window + self.base.load(Ordering::Relaxed) + part as u64 * bytes;
        let protect = crate::nt::PAGE_READWRITE | crate::nt::PAGE_WRITECOMBINE;
        let view = unsafe { crate::nt::MmMapIoSpaceEx(at, bytes as usize, protect) };
        if view.is_null() {
            return None;
        }
        let out = job(view.cast());
        unsafe { crate::nt::MmUnmapIoSpace(view, bytes as usize) };
        Some(out)
    }

    /// Copies the parts in use to system memory. Nothing on the card uses them meanwhile. PASSIVE_LEVEL.
    pub fn save(&self) -> Option<Saved> {
        let mut saved = Saved {
            used: self.used.load(Ordering::Acquire),
            bytes: self.part.load(Ordering::Relaxed) as usize,
            copy: ptr::null_mut(),
        };
        if saved.used == 0 {
            return Some(saved);
        }
        saved.copy = unsafe {
            crate::nt::ExAllocatePool2(
                crate::nt::POOL_FLAG_NON_PAGED,
                saved.size() as usize,
                crate::nt::NVWIN_POOL_TAG,
            )
        }
        .cast();
        if saved.copy.is_null() {
            return None;
        }
        for (part, copy) in saved.each() {
            unsafe { self.with_part(part, |view| read_combined(view, copy, saved.bytes)) }?;
        }
        Some(saved)
    }

    /// Puts it back. Returns false when the CPU does not reach the video memory.
    pub fn restore(&self, saved: &Saved) -> bool {
        let words = saved.bytes / 8;
        saved.each().all(|(part, copy)| {
            unsafe {
                self.with_part(part, |view| {
                    for i in 0..words {
                        ptr::write_volatile(view.add(i), ptr::read(copy.add(i)));
                    }
                    fence(Ordering::SeqCst);
                    // Reading brings the last writes to the card.
                    ptr::read_volatile(view.add(words - 1))
                })
            }
            .is_some()
        })
    }
}

/// Reads write-combined memory a line at a time: other loads fetch 8 bytes for each trip to the card. Both are on 64 bytes.
unsafe fn read_combined(from: *const u64, to: *mut u64, bytes: usize) {
    fence(Ordering::SeqCst);
    for at in (0..bytes / 8).step_by(8) {
        unsafe {
            core::arch::asm!(
                "movntdqa xmm0, [{from}]",
                "movntdqa xmm1, [{from} + 16]",
                "movntdqa xmm2, [{from} + 32]",
                "movntdqa xmm3, [{from} + 48]",
                "movdqu [{to}], xmm0",
                "movdqu [{to} + 16], xmm1",
                "movdqu [{to} + 32], xmm2",
                "movdqu [{to} + 48], xmm3",
                from = in(reg) from.add(at),
                to = in(reg) to.add(at),
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
                options(nostack, preserves_flags),
            );
        }
    }
}

impl Saved {
    /// The parts in use, and where the copy of each one is.
    fn each(&self) -> impl Iterator<Item = (usize, *mut u64)> + use<> {
        let (used, copy, words) = (self.used, self.copy, self.bytes / 8);
        (0..64)
            .filter(move |part| used >> part & 1 != 0)
            .enumerate()
            .map(move |(at, part)| (part, copy.wrapping_add(at * words)))
    }

    pub fn size(&self) -> u64 {
        u64::from(self.used.count_ones()) * self.bytes as u64
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        if !self.copy.is_null() {
            unsafe { crate::nt::ExFreePoolWithTag(self.copy.cast(), crate::nt::NVWIN_POOL_TAG) };
        }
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
    pub(crate) fn alloc(memory: &OwnMemory, size: usize) -> Option<Self> {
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

    pub(crate) fn address(&self) -> u64 {
        self.memory().base.load(Ordering::Relaxed) + u64::from(self.first) * self.part()
    }

    /// Writes words `at` bytes into it, all of them into one part. PASSIVE_LEVEL.
    pub(crate) fn write_words(&self, at: usize, words: &[u32]) {
        let memory = self.memory();
        let part = self.part() as usize;
        let (number, at) = (at / part, at % part);
        if number >= self.parts as usize || at + 4 * words.len() > part {
            return;
        }
        unsafe {
            memory.with_part(self.first as usize + number, |view| {
                let to = view.cast::<u32>().add(at / 4);
                for (i, word) in words.iter().enumerate() {
                    to.add(i).write_volatile(*word);
                }
                fence(Ordering::SeqCst);
                // Reading brings the writes to the card.
                to.read_volatile()
            })
        };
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
