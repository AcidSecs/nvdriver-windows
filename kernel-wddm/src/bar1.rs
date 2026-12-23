//! BAR1 address space and the CPU host aperture of the local segment.
//!
//! 621.47 `nvlddmkm.sys`: the host RM creates the BAR1 address space over
//! `[0, BAR1 length)` (14065de30), writes its instance block (1403348f0,
//! 14085efd0) and binds it through `NV_VIRTUAL_FUNCTION_PRIV` `+0F60h` /
//! `+0F64h` (140a384e0). No RPC to GSP-RM takes part. The WDDM layer
//! reserves one range of it (1419a2a30), publishes that range as the
//! segment's `DXGK_CPUHOSTAPERTURE` (1419a92b0, 1419c3110) and fills it
//! from `DxgkDdiMapCpuHostAperture` (1419a41e0) and
//! `DxgkDdiUnmapCpuHostAperture` (1419a9ac0) with control `0080_1802`.
//!
//! Different from stock: the instance block and the page tables are
//! system-memory pages here. Stock keeps the instance block at a fixed
//! offset of its reserved framebuffer region (1406f9960), which this
//! driver does not own; where stock keeps the directories is not derived.
//! Every table is allocated at start, so the two DDIs only store entries.

use core::ptr;
use core::sync::atomic::{fence, Ordering};

use nv_win_core::gpu::MmioAccess;
use nv_win_core::mmu::bar1 as fmt;
use nv_win_core::mmu::host_aperture;
use nv_win_core::mmu::{Aperture, V3_PDE_INVALID};
use nv_win_core::segments::HostAperture;

use crate::dma::{DmaAllocation, DEFAULT_DMA_MAX_PHYS};
use crate::klog;

/// 32 GiB of BAR1 in 512 MiB directory entries. A larger BAR is covered
/// up to here.
const MAX_CHUNKS: usize = 64;
/// 14018ea70 supplies the kind when the fill carries none. The WDDM path
/// never sets flag bit 30: 1419a4565..1419a458b requires the allocation's
/// `+190h` virtual to return 1, and 1400a6460 never returns 1. Video
/// memory without a compression kind is kind 6 throughout this driver.
const KIND_GENERIC: u8 = 6;

pub struct Bar1 {
    instance: Option<DmaAllocation>,
    /// PD4, PD3, PD2, PD1.
    upper: [Option<DmaAllocation>; 4],
    /// One 4 KiB PD0 page (256 dual entries) for each 512 MiB.
    directories: Option<DmaAllocation>,
    /// 8192 entries for 64 KiB pages for each 512 MiB.
    tables: Option<DmaAllocation>,
    physical: u64,
    /// Bytes of BAR1 the tables cover.
    span: u64,
    /// The host aperture is `[0, aperture)`; the rest up to `span` is the
    /// driver's own window.
    aperture: u64,
    /// The bind registers took the instance block.
    bound: bool,
    /// [`Self::probe`] read back through two different translations what
    /// it had written, so the tables are the ones the hardware walks.
    usable: bool,
    /// The segment publishes the host aperture.
    publish: bool,
    /// 64 KiB pages of the window that currently hold entries.
    window_pages: u32,
}

/// Read, or write and read back, one qword of BAR1 at CPU address `cpu`.
///
/// # Safety
/// PASSIVE_LEVEL; `cpu` is a 4 KiB aligned address inside BAR1.
unsafe fn qword(cpu: u64, write: Option<u64>) -> Option<u64> {
    let map = unsafe { crate::nt::MmMapIoSpaceEx(cpu, 0x1000, crate::nt::PAGE_READWRITE) };
    if map.is_null() {
        return None;
    }
    let p = map.cast::<u64>();
    if let Some(v) = write {
        // SAFETY: the mapping covers one page.
        unsafe { ptr::write_volatile(p, v) };
        fence(Ordering::SeqCst);
    }
    // SAFETY: as above.
    let v = unsafe { ptr::read_volatile(p) };
    unsafe { crate::nt::MmUnmapIoSpace(map, 0x1000) };
    Some(v)
}

fn fill(dma: &mut DmaAllocation, value: u64) {
    let words = dma.size() / 8;
    let p = dma.as_mut_ptr().cast::<u64>();
    let mut i = 0usize;
    while i < words {
        // SAFETY: `i` stays inside the allocation.
        unsafe { ptr::write_volatile(p.add(i), value) };
        i += 1;
    }
}

fn store(dma: &mut DmaAllocation, word: usize, value: u64) {
    if word < dma.size() / 8 {
        // SAFETY: bounds checked above.
        unsafe { ptr::write_volatile(dma.as_mut_ptr().cast::<u64>().add(word), value) };
    }
}

fn store32(dma: &mut DmaAllocation, offset: usize, value: u32) {
    if offset + 4 <= dma.size() {
        // SAFETY: bounds checked above; the page is 4 KiB aligned.
        unsafe { ptr::write_volatile(dma.as_mut_ptr().add(offset).cast::<u32>(), value) };
    }
}

impl Bar1 {
    pub const fn new() -> Self {
        Self {
            instance: None,
            upper: [const { None }; 4],
            directories: None,
            tables: None,
            physical: 0,
            span: 0,
            aperture: 0,
            bound: false,
            usable: false,
            publish: false,
            window_pages: 0,
        }
    }

    /// The bind registers name this address space.
    pub fn bound(&self) -> bool {
        self.bound
    }

    /// The driver window reaches video memory.
    pub fn usable(&self) -> bool {
        self.usable
    }

    /// The host fixture maps every BAR1 access onto fresh pool, which
    /// cannot answer [`Self::probe`]. Its tests take the window as proven.
    #[cfg(test)]
    pub fn trust(&mut self) {
        self.usable = self.bound;
    }

    /// The segment's `DXGK_CPUHOSTAPERTURE`, once the address space is
    /// bound. 1419a2e44..1419a2e60: CPU address of the range and its
    /// length in 64 KiB units.
    pub fn host_aperture(&self) -> Option<HostAperture> {
        (self.usable && self.publish && self.aperture != 0).then_some(HostAperture {
            physical: self.physical,
            pages: (self.aperture >> 16) as u32,
        })
    }

    /// Build the tables and bind the address space. False leaves BAR1
    /// untouched and the segment without a host aperture.
    ///
    /// # Safety
    /// PASSIVE_LEVEL, with the device started and `bar0` mapped.
    #[inline(never)]
    pub unsafe fn start(
        &mut self,
        bar0: &mut impl MmioAccess,
        physical: u64,
        bytes: u64,
        scratch_fb: u64,
        publish: bool,
    ) -> bool {
        if self.bound {
            return self.usable;
        }
        let span = bytes.min(MAX_CHUNKS as u64 * fmt::CHUNK_BYTES) & !(fmt::CHUNK_BYTES - 1);
        // Capability 24h, which would widen the reserve to a quarter of
        // BAR1 (1418bf7b8), depends on a query that is not derived. It is
        // taken as clear. One adapter.
        let Some(aperture) = host_aperture::aperture_bytes(span, false, false) else {
            return false;
        };
        let aperture = aperture & !(fmt::BIG_PAGE - 1);
        if physical == 0 || span == 0 || !unsafe { self.build(span) } {
            self.release();
            return false;
        }
        let (Some(instance), Some(root)) = (self.instance.as_mut(), self.upper[0].as_ref()) else {
            self.release();
            return false;
        };
        let root = root.phys_addr();
        let (Ok(lo), Ok((bind_lo, bind_hi))) = (
            fmt::instance_pdb_lo(root, Aperture::SystemCoherent, true),
            fmt::bind_words(instance.phys_addr(), Aperture::SystemCoherent),
        ) else {
            self.release();
            return false;
        };
        store32(instance, fmt::INSTANCE_PDB_LO, lo);
        store32(instance, fmt::INSTANCE_PDB_HI, (root >> 32) as u32);
        store32(instance, fmt::INSTANCE_MAGIC, fmt::INSTANCE_MAGIC_VALUE);
        fence(Ordering::SeqCst);
        // What the registers and BAR1 hold before this driver's bind:
        // the block words, and video memory read at its own offset.
        klog::record(
            b"Bar1Pre",
            u64::from(bar0.read32(fmt::BAR1_BLOCK_LOW)),
            u64::from(bar0.read32(fmt::BAR1_BLOCK_HIGH)),
            unsafe { qword(physical, None) }.unwrap_or(u64::MAX),
            if scratch_fb < bytes {
                unsafe { qword(physical + scratch_fb, None) }.unwrap_or(u64::MAX)
            } else {
                u64::MAX
            },
        );
        // 1403348f0 flushes after the instance block, before 140a384e0.
        crate::hw_exec::flush_tlb_gb202(bar0);
        bar0.write32(fmt::BAR1_BLOCK_LOW, bind_lo);
        bar0.write32(fmt::BAR1_BLOCK_HIGH, bind_hi);
        let mut spins = 0u32;
        let mut status = bar0.read32(fmt::BAR1_BLOCK_LOW);
        while status & fmt::BAR1_BLOCK_BUSY != 0 && spins < 2_000_000 {
            core::hint::spin_loop();
            status = bar0.read32(fmt::BAR1_BLOCK_LOW);
            spins += 1;
        }
        klog::record(
            b"Bar1Bind",
            u64::from(status),
            u64::from(bind_lo),
            aperture,
            span,
        );
        if status == u32::MAX || status & fmt::BAR1_BLOCK_BUSY != 0 {
            // The register keeps the pages; they are not returned.
            self.leak();
            return false;
        }
        self.physical = physical;
        self.span = span;
        self.aperture = aperture;
        self.bound = true;
        self.usable = unsafe { self.probe(bar0, scratch_fb) };
        self.publish = publish;
        self.usable
    }

    /// Prove the bound tables translate: two neighbouring 64 KiB pages of
    /// video memory at `fb` take different patterns through the window,
    /// then the window is pointed at the second page alone and must show
    /// the second pattern at the address that showed the first. Both
    /// pages are left zeroed. The caller owns `[fb, fb + 128 KiB)`.
    ///
    /// # Safety
    /// PASSIVE_LEVEL, bound, no other user of the window.
    #[inline(never)]
    unsafe fn probe(&mut self, bar0: &mut impl MmioAccess, fb: u64) -> bool {
        const A: u64 = 0x1bad_cafe_5a5a_0001;
        const B: u64 = 0x2bad_cafe_a5a5_0002;
        let cpu = self.physical + self.aperture;
        if fb & (fmt::BIG_PAGE - 1) != 0 || !self.put(self.aperture, 2, Some(fb)) {
            return false;
        }
        crate::hw_exec::flush_tlb_gb202(bar0);
        let a = unsafe { qword(cpu, Some(A)) };
        let b = unsafe { qword(cpu + fmt::BIG_PAGE, Some(B)) };
        crate::hw_exec::flush_tlb_gb202(bar0);
        let _ = self.put(self.aperture, 2, None);
        let ok = self.put(self.aperture, 1, Some(fb + fmt::BIG_PAGE));
        crate::hw_exec::flush_tlb_gb202(bar0);
        let moved = unsafe { qword(cpu, None) };
        let _ = unsafe { qword(cpu, Some(0)) };
        crate::hw_exec::flush_tlb_gb202(bar0);
        let _ = self.put(self.aperture, 1, Some(fb));
        crate::hw_exec::flush_tlb_gb202(bar0);
        let first = unsafe { qword(cpu, None) };
        let _ = unsafe { qword(cpu, Some(0)) };
        crate::hw_exec::flush_tlb_gb202(bar0);
        let _ = self.put(self.aperture, 1, None);
        crate::hw_exec::flush_tlb_gb202(bar0);
        let pass = ok && a == Some(A) && b == Some(B) && moved == Some(B) && first == Some(A);
        klog::record(
            if pass { b"Bar1TestOk" } else { b"Bar1TestBad" },
            a.unwrap_or(u64::MAX),
            b.unwrap_or(u64::MAX),
            moved.unwrap_or(u64::MAX),
            first.unwrap_or(u64::MAX),
        );
        pass
    }

    unsafe fn build(&mut self, span: u64) -> bool {
        let page = || unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) };
        let Some(instance) = page() else { return false };
        self.instance = Some(instance);
        let mut level = 0usize;
        while level < 4 {
            let Some(mut dma) = page() else { return false };
            fill(&mut dma, V3_PDE_INVALID);
            self.upper[level] = Some(dma);
            level += 1;
        }
        // PD4[0] -> PD3[0] -> PD2[0] -> PD1.
        level = 0;
        while level < 3 {
            let child = match self.upper[level + 1].as_ref() {
                Some(c) => c.phys_addr(),
                None => return false,
            };
            let Ok(entry) = fmt::directory_entry(child, Aperture::SystemCoherent) else {
                return false;
            };
            if let Some(dma) = self.upper[level].as_mut() {
                store(dma, 0, entry);
            }
            level += 1;
        }
        let chunks = (span >> fmt::CHUNK_SHIFT) as usize;
        let (Some(mut directories), Some(tables)) = (
            unsafe { DmaAllocation::alloc_coherent(chunks * fmt::PD0_BYTES, DEFAULT_DMA_MAX_PHYS) },
            unsafe {
                DmaAllocation::alloc_coherent(chunks * fmt::BIG_TABLE_BYTES, DEFAULT_DMA_MAX_PHYS)
            },
        ) else {
            return false;
        };
        let mut c = 0usize;
        while c < chunks {
            let table = tables.phys_addr() + (c * fmt::BIG_TABLE_BYTES) as u64;
            let mut i = 0usize;
            while i < 256 {
                let Ok(pair) = fmt::pd0_entry(table, i, Aperture::SystemCoherent) else {
                    return false;
                };
                let word = c * (fmt::PD0_BYTES / 8) + i * 2;
                store(&mut directories, word, pair[0]);
                store(&mut directories, word + 1, pair[1]);
                i += 1;
            }
            let directory = directories.phys_addr() + (c * fmt::PD0_BYTES) as u64;
            let Ok(entry) = fmt::directory_entry(directory, Aperture::SystemCoherent) else {
                return false;
            };
            if let Some(pd1) = self.upper[3].as_mut() {
                store(pd1, c, entry);
            }
            c += 1;
        }
        self.directories = Some(directories);
        self.tables = Some(tables);
        fence(Ordering::SeqCst);
        true
    }

    fn release(&mut self) {
        self.instance = None;
        for slot in &mut self.upper {
            *slot = None;
        }
        self.directories = None;
        self.tables = None;
        self.physical = 0;
        self.span = 0;
        self.aperture = 0;
        self.bound = false;
        self.usable = false;
        self.publish = false;
        self.window_pages = 0;
    }

    fn leak(&mut self) {
        if let Some(dma) = self.instance.take() {
            core::mem::forget(dma);
        }
        for slot in &mut self.upper {
            if let Some(dma) = slot.take() {
                core::mem::forget(dma);
            }
        }
        if let Some(dma) = self.directories.take() {
            core::mem::forget(dma);
        }
        if let Some(dma) = self.tables.take() {
            core::mem::forget(dma);
        }
        self.release();
    }

    fn entry(&mut self, va: u64) -> Option<(&mut DmaAllocation, usize)> {
        if va >= self.span {
            return None;
        }
        let slot = fmt::slot(va)?;
        let tables = self.tables.as_mut()?;
        Some((tables, slot.chunk * (fmt::BIG_TABLE_BYTES / 8) + slot.entry))
    }

    fn put(&mut self, va: u64, pages: u64, fb: Option<u64>) -> bool {
        let mut i = 0u64;
        while i < pages {
            let value = match fb {
                Some(base) => match fmt::video_entry(base + i * fmt::BIG_PAGE, KIND_GENERIC) {
                    Ok(v) => v,
                    Err(_) => return false,
                },
                None => 0,
            };
            let Some((table, word)) = self.entry(va + i * fmt::BIG_PAGE) else {
                return false;
            };
            store(table, word, value);
            i += 1;
        }
        fence(Ordering::SeqCst);
        true
    }

    /// One run of `DxgkDdiMapCpuHostAperture`: `pages` 64 KiB pages from
    /// aperture page `aperture_page` onto segment page `segment_page`.
    /// The caller invalidates once after its last run.
    pub fn map(&mut self, aperture_page: u32, segment_page: u64, pages: u32, limit: u64) -> bool {
        let va = u64::from(aperture_page) << 16;
        let bytes = u64::from(pages) << 16;
        let Some(fb) = segment_page.checked_mul(fmt::BIG_PAGE) else {
            return false;
        };
        if !self.usable
            || va.checked_add(bytes).is_none_or(|end| end > self.aperture)
            || fb.checked_add(bytes).is_none_or(|end| end > limit)
        {
            return false;
        }
        self.put(va, u64::from(pages), Some(fb))
    }

    /// One run of `DxgkDdiUnmapCpuHostAperture`. 1419a9d56: the entries
    /// become invalid and the invalidate is deferred.
    pub fn unmap(&mut self, aperture_page: u32, pages: u32) -> bool {
        let va = u64::from(aperture_page) << 16;
        let bytes = u64::from(pages) << 16;
        if !self.usable || va.checked_add(bytes).is_none_or(|end| end > self.aperture) {
            return false;
        }
        self.put(va, u64::from(pages), None)
    }

    /// Map framebuffer range `[fb, fb + len)` into the driver's window
    /// and return its CPU physical address. One window at a time; the
    /// caller invalidates, uses it and calls [`Self::close_window`].
    pub fn open_window(&mut self, fb: u64, len: usize) -> Option<u64> {
        if !self.usable || len == 0 || self.window_pages != 0 {
            return None;
        }
        let first = fb & !(fmt::BIG_PAGE - 1);
        let end = fb.checked_add(len as u64)?;
        let pages = (end - first).div_ceil(fmt::BIG_PAGE);
        if pages << 16 > self.span - self.aperture {
            return None;
        }
        if !self.put(self.aperture, pages, Some(first)) {
            let _ = self.put(self.aperture, pages, None);
            return None;
        }
        self.window_pages = pages as u32;
        Some(self.physical + self.aperture + (fb - first))
    }

    pub fn close_window(&mut self) {
        let pages = core::mem::take(&mut self.window_pages);
        let _ = self.put(self.aperture, u64::from(pages), None);
    }

    /// The device is going away or being reset. 14065ce40 frees the
    /// address space without writing the bind registers, and what value
    /// withdraws a bind is not derived. The block register therefore
    /// still names these system pages, so they are kept allocated rather
    /// than handed back while the hardware may walk them (about 4.4 MiB
    /// for a 32 GiB BAR, once per device stop).
    pub fn stop(&mut self) {
        if self.bound {
            self.leak();
        } else {
            self.release();
        }
    }
}

impl Default for Bar1 {
    fn default() -> Self {
        Self::new()
    }
}
