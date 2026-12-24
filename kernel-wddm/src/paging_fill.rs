//! `DXGK_OPERATION_VIRTUAL_FILL` support: zero (or pattern-fill) VRAM that VidMm hands to a process.
//!
//! VidMm asks the driver to fill new allocations before giving them to a process (and, with leaf
//! page tables in VRAM, before reusing VRAM as page tables). The fill names a GPU virtual address
//! inside the *paging process* address space, which VidMm maps with `UPDATE_PAGE_TABLE` right
//! before it builds the fill. This driver executes `UPDATE_PAGE_TABLE` on the CPU, so it sees every
//! paging-process PTE as it is written.
//!
//! Approach:
//! 1. Remember which KMD process handles are system processes (`DXGK_CREATEPROCESSFLAGS.SystemProcess`);
//!    VidMm's paging process is one of them.
//! 2. For level-0 `UPDATE_PAGE_TABLE` writes owned by such a process and inside the low paging window
//!    (`SHADOW_VA_LIMIT`), keep a shadow of each PTE (segment + page address).
//! 3. On `VIRTUAL_FILL`, translate the destination range through the shadow and write the pattern
//!    into VRAM through BAR1 (physical mode, base 0), coalescing physically contiguous pages.
//!
//! Pages that are not in the shadow, or that live in system memory, are skipped and counted, never
//! guessed: a wrong translation would overwrite another process's memory. System-memory pages handed
//! out by VidMm come from the OS and were never covered by this path before either.

use core::mem::size_of;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::dxgk::DxgkPte;
use crate::nt::{
    ExAllocatePool2, ExFreePoolWithTag, MmMapIoSpaceEx, MmUnmapIoSpace, NVWIN_POOL_TAG,
    PAGE_READWRITE, PAGE_WRITECOMBINE, POOL_FLAG_NON_PAGED,
};

/// Paging-process VA range covered by the shadow (observed fills use a window at `0x0040_0000`
/// of at most 64 MiB). 256 MiB of 4 KiB pages = 65,536 entries = 512 KiB of non-paged pool for each card.
pub const SHADOW_VA_LIMIT: u64 = 0x1000_0000;
const SHADOW_PAGES: usize = (SHADOW_VA_LIMIT >> 12) as usize;

const MAX_SYSTEM_PROCS: usize = 8;

/// What it remembers of one card.
struct Table {
    /// Bit 0 = valid, bits 1..=5 = WDDM segment id, bits 12.. = page address.
    shadow: [AtomicU64; SHADOW_PAGES],
    /// KMD process handles (`WddmProcessWrapper` pointers) created with the `SystemProcess` flag.
    system_procs: [AtomicUsize; MAX_SYSTEM_PROCS],
    /// Fills, bytes requested, bytes filled, bytes skipped.
    totals: [AtomicU64; 4],
}

/// The table of a card.
pub struct Fills(NonNull<Table>);

impl Drop for Fills {
    fn drop(&mut self) {
        unsafe { ExFreePoolWithTag(self.0.as_ptr().cast(), NVWIN_POOL_TAG) };
    }
}

/// WDDM segment id of the CPU-visible VRAM segment.
const VRAM_SEGMENT: u64 = 1;
/// Largest single BAR1 mapping used while filling.
const MAP_CHUNK: u64 = 16 << 20;

/// `DXGK_CREATEPROCESSFLAGS.SystemProcess`.
pub const CREATEPROCESS_SYSTEM: u32 = 1;

impl Fills {
    /// `None`: there is not enough memory.
    pub fn new() -> Option<Self> {
        // Zero is valid for every atomic: nothing is known yet.
        let raw =
            unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Table>(), NVWIN_POOL_TAG) };
        NonNull::new(raw.cast()).map(Self)
    }

    fn table(&self) -> &Table {
        unsafe { self.0.as_ref() }
    }

    /// Records a newly created KMD process if it is a system process.
    pub fn note_process_created(&self, h_kmd_process: usize, flags: u32) {
        if flags & CREATEPROCESS_SYSTEM == 0 || h_kmd_process == 0 {
            return;
        }
        for slot in &self.table().system_procs {
            if slot
                .compare_exchange(0, h_kmd_process, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Forgets a destroyed KMD process.
    pub fn note_process_destroyed(&self, h_kmd_process: usize) {
        for slot in &self.table().system_procs {
            let _ = slot.compare_exchange(h_kmd_process, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    /// Whether it is a process in which Windows moves memory.
    pub fn is_system_process(&self, h_process: usize) -> bool {
        h_process != 0
            && self
                .table()
                .system_procs
                .iter()
                .any(|s| s.load(Ordering::Acquire) == h_process)
    }

    /// Shadows a level-0 PTE update if it belongs to a system process and lies in the paging window.
    /// Returns the number of entries shadowed.
    ///
    /// # Safety
    /// `entries` must point to `count` readable `DxgkPte` values (or 1 if `repeat`).
    pub unsafe fn note_leaf_update(
        &self,
        h_process: usize,
        first_va: u64,
        entries: *const DxgkPte,
        count: usize,
        repeat: bool,
    ) -> usize {
        if entries.is_null() || count == 0 || !self.is_system_process(h_process) {
            return 0;
        }
        let mut n = 0usize;
        for i in 0..count {
            let va = first_va.wrapping_add((i as u64) << 12);
            if va >= SHADOW_VA_LIMIT {
                break;
            }
            let src = unsafe { &*entries.add(if repeat { 0 } else { i }) };
            let valid = (src.flags & 1) != 0 && (src.flags & 2) == 0;
            let seg = (src.flags >> 5) & 0x1f;
            let val = if valid {
                1 | (seg << 1) | (src.page_address << 12)
            } else {
                0
            };
            self.table().shadow[(va >> 12) as usize].store(val, Ordering::Release);
            n += 1;
        }
        n
    }

    /// The same for one page of 2 MiB, an entry of level 1.
    ///
    /// # Safety
    /// As [`note_leaf_update`].
    pub unsafe fn note_large_update(&self, h_process: usize, va: u64, entry: &DxgkPte) {
        if va >= SHADOW_VA_LIMIT || !self.is_system_process(h_process) {
            return;
        }
        for i in 0..512u64 {
            let page = DxgkPte {
                page_address: entry.page_address + i,
                ..*entry
            };
            unsafe { self.note_leaf_update(h_process, va + (i << 12), &page, 1, false) };
        }
    }

    /// Accumulates fill statistics (replaces a klog line per fill).
    fn note_result(&self, requested: u64, r: &FillResult) {
        let added = [1, requested, r.filled, r.unmapped + r.sysmem];
        for (total, n) in self.table().totals.iter().zip(added) {
            total.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Fills, bytes requested, bytes filled and bytes skipped since the card was added.
    pub fn totals(&self) -> [u64; 4] {
        self.table()
            .totals
            .each_ref()
            .map(|n| n.load(Ordering::Relaxed))
    }

    /// Executes a `VIRTUAL_FILL` of `size` bytes at paging-process VA `dest_va` with the 32-bit
    /// `pattern`. Must run at PASSIVE_LEVEL (`DxgkDdiBuildPagingBuffer` is pageable).
    ///
    /// # Safety
    /// `bar1_pa`/`bar1_size` must describe the adapter's BAR1, running in physical mode at base 0.
    pub unsafe fn execute(
        &self,
        bar1_pa: u64,
        bar1_size: u64,
        dest_va: u64,
        size: u64,
        pattern: u32,
    ) -> FillResult {
        let mut res = FillResult::default();
        if size == 0 {
            return res;
        }
        if bar1_pa == 0 || (dest_va | size) & 3 != 0 {
            res.unmapped = size;
            return res;
        }
        let end = dest_va.saturating_add(size);
        // Current physically contiguous VRAM run: (fb offset, length, offset into the fill).
        let mut run: Option<(u64, u64, u64)> = None;
        let mut va = dest_va;
        while va < end {
            let page_va = va & !0xfff;
            let in_page = va - page_va;
            let chunk = (0x1000 - in_page).min(end - va);
            let e = if page_va < SHADOW_VA_LIMIT {
                self.table().shadow[(page_va >> 12) as usize].load(Ordering::Acquire)
            } else {
                0
            };
            let fb = if e & 1 != 0 && (e >> 1) & 0x1f == VRAM_SEGMENT {
                let off = (e & !0xfff) + in_page;
                if off.saturating_add(chunk) <= bar1_size {
                    Some(off)
                } else {
                    None
                }
            } else {
                None
            };
            match fb {
                Some(off) => {
                    run = match run {
                        Some((start, len, f0)) if start + len == off => {
                            Some((start, len + chunk, f0))
                        }
                        other => {
                            if let Some((s, l, f0)) = other {
                                res.filled += unsafe { fill_fb(bar1_pa, s, l, f0, pattern) };
                            }
                            Some((off, chunk, va - dest_va))
                        }
                    };
                }
                None => {
                    if let Some((s, l, f0)) = run.take() {
                        res.filled += unsafe { fill_fb(bar1_pa, s, l, f0, pattern) };
                    }
                    if e & 1 != 0 {
                        res.sysmem += chunk;
                    } else {
                        res.unmapped += chunk;
                    }
                }
            }
            va += chunk;
        }
        if let Some((s, l, f0)) = run {
            res.filled += unsafe { fill_fb(bar1_pa, s, l, f0, pattern) };
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        self.note_result(size, &res);
        res
    }
}

/// Result of [`Fills::execute`].
#[derive(Clone, Copy, Default)]
pub struct FillResult {
    /// Bytes written into VRAM.
    pub filled: u64,
    /// Bytes skipped because the page was not shadowed.
    pub unmapped: u64,
    /// Bytes skipped because the page is in system memory.
    pub sysmem: u64,
}

/// Writes `len` bytes of `pattern` at framebuffer offset `fb_off` through BAR1. `fill_off` is the
/// byte offset of this run within the whole fill, to keep the 32-bit pattern phase. Returns the
/// number of bytes written.
unsafe fn fill_fb(bar1_pa: u64, fb_off: u64, len: u64, fill_off: u64, pattern: u32) -> u64 {
    // Rotate the pattern so byte 0 of this run matches byte (fill_off % 4) of the pattern.
    let rot = ((fill_off & 3) * 8) as u32;
    let p32 = pattern.rotate_right(rot);
    let p64 = u64::from(p32) | (u64::from(p32) << 32);
    let mut done = 0u64;
    while done < len {
        let this = (len - done).min(MAP_CHUNK);
        let pa = bar1_pa + fb_off + done;
        // Map whole pages; write only the requested bytes.
        let page_pa = pa & !0xfff;
        let lead = pa - page_pa;
        let map_len = ((lead + this + 0xfff) & !0xfff) as usize;
        let base = unsafe { MmMapIoSpaceEx(page_pa, map_len, PAGE_READWRITE | PAGE_WRITECOMBINE) };
        if base.is_null() {
            break;
        }
        let p = unsafe { base.cast::<u8>().add(lead as usize) };
        let mut i = 0u64;
        // Head: 4-byte writes until 8-byte aligned.
        while i < this && (p as u64 + i) & 7 != 0 {
            unsafe { core::ptr::write_volatile(p.add(i as usize).cast::<u32>(), p32) };
            i += 4;
        }
        while i + 8 <= this {
            unsafe { core::ptr::write_volatile(p.add(i as usize).cast::<u64>(), p64) };
            i += 8;
        }
        while i < this {
            unsafe { core::ptr::write_volatile(p.add(i as usize).cast::<u32>(), p32) };
            i += 4;
        }
        // Drain write-combining buffers before the GPU can see the memory.
        core::sync::atomic::fence(Ordering::SeqCst);
        unsafe { MmUnmapIoSpace(base, map_len) };
        done += this;
    }
    done
}
