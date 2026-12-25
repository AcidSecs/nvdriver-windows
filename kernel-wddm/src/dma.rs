//! Clean-room Windows kernel coherent DMA allocation wrappers for `nvdriver_wddm.sys`.
//!
//! Uses `ntoskrnl.exe!MmAllocateContiguousMemorySpecifyCache`, `MmGetPhysicalAddress`,
//! and `MmFreeContiguousMemorySpecifyCache` (all verified statically imported by
//! `621.47` `nvlddmkm.sys`). Must be called at `IRQL <= APC_LEVEL` (alloc) /
//! `IRQL <= DISPATCH_LEVEL` (free).

use crate::nt::{
    MmAllocateContiguousMemorySpecifyCache, MmFreeContiguousMemorySpecifyCache,
    MmGetPhysicalAddress, MM_CACHED, MM_NON_CACHED, MM_WRITE_COMBINED,
};
use core::ffi::c_void;
use core::ptr;
use nv_win_core::gpu::gsp_boot::PageRun;

/// Default 47-bit physical DMA ceiling compatible with Blackwell/Hopper/Ada/Ampere GPU engines.
pub const DEFAULT_DMA_MAX_PHYS: u64 = 0x0000_7fff_ffff_ffff;

/// RAII handle to physically contiguous kernel-mode DMA memory allocated from `ntoskrnl.exe`.
pub struct DmaAllocation {
    va: *mut u8,
    phys: u64,
    size: usize,
    cache_type: u32,
}

impl DmaAllocation {
    /// Allocates zeroed physically contiguous coherent (cached) DMA memory below `max_phys`.
    ///
    /// # Safety
    /// Must be called at `IRQL <= APC_LEVEL` on Windows x64 kernel threads.
    pub unsafe fn alloc_coherent(size: usize, max_phys: u64) -> Option<Self> {
        unsafe { Self::alloc_with_cache(size, max_phys, MM_CACHED) }
    }

    /// Allocates zeroed physically contiguous uncached DMA memory below `max_phys`.
    ///
    /// # Safety
    /// Must be called at `IRQL <= APC_LEVEL` on Windows x64 kernel threads.
    pub unsafe fn alloc_uncached(size: usize, max_phys: u64) -> Option<Self> {
        unsafe { Self::alloc_with_cache(size, max_phys, MM_NON_CACHED) }
    }

    /// Allocates zeroed physically contiguous write-combined DMA memory below `max_phys`.
    ///
    /// # Safety
    /// Must be called at `IRQL <= APC_LEVEL` on Windows x64 kernel threads.
    pub unsafe fn alloc_write_combined(size: usize, max_phys: u64) -> Option<Self> {
        unsafe { Self::alloc_with_cache(size, max_phys, MM_WRITE_COMBINED) }
    }

    unsafe fn alloc_with_cache(size: usize, max_phys: u64, cache_type: u32) -> Option<Self> {
        if size == 0 || max_phys < 0x1000 {
            return None;
        }
        let raw =
            unsafe { MmAllocateContiguousMemorySpecifyCache(size, 0, max_phys, 0, cache_type) };
        if raw.is_null() {
            return None;
        }
        let va = raw as *mut u8;
        // Volatile u64 zero-fill avoids implicit SIMD/CRT memset emission in kernel mode.
        let words = size / 8;
        let wp = va.cast::<u64>();
        let mut w = 0usize;
        while w < words {
            unsafe { ptr::write_volatile(wp.add(w), 0) };
            w += 1;
        }
        let mut i = words * 8;
        while i < size {
            unsafe { ptr::write_volatile(va.add(i), 0) };
            i += 1;
        }
        let phys = unsafe { MmGetPhysicalAddress(raw) };
        if phys == 0 {
            unsafe { MmFreeContiguousMemorySpecifyCache(raw, size, cache_type) };
            return None;
        }
        Some(Self {
            va,
            phys,
            size,
            cache_type,
        })
    }

    #[inline]
    pub const fn phys_addr(&self) -> u64 {
        self.phys
    }

    #[inline]
    pub const fn size(&self) -> usize {
        self.size
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const u8 {
        self.va
    }

    #[inline]
    pub const fn as_mut_ptr(&mut self) -> *mut u8 {
        self.va
    }

    /// Returns this contiguous allocation as a 4 KiB-aligned `PageRun` for Radix3 builders.
    #[inline]
    pub const fn as_page_run(&self) -> PageRun {
        let aligned_len = (self.size as u64) & !0xfff;
        PageRun::new(self.phys, aligned_len)
    }

    /// Returns a byte slice covering the allocated DMA buffer.
    ///
    /// # Safety
    /// Caller must ensure no concurrent GPU DMA writes race with CPU reads.
    pub unsafe fn as_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.va, self.size) }
    }

    /// Returns a mutable byte slice covering the allocated DMA buffer.
    ///
    /// # Safety
    /// Caller must ensure exclusive access while writing to the DMA buffer.
    pub unsafe fn as_bytes_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.va, self.size) }
    }

    /// Writes the cache lines of the memory back, for a reader that does not look into the caches of the CPU.
    pub fn write_back(&self) {
        let mut at = 0usize;
        while at < self.size() {
            // SAFETY: the line is inside the allocation, which stays mapped as long as `self`.
            unsafe {
                core::arch::asm!("clflush [{}]", in(reg) self.as_ptr().add(at), options(nostack, preserves_flags));
            }
            at += 64;
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }

    /// Explicitly frees the contiguous DMA allocation.
    pub fn free(&mut self) {
        if !self.va.is_null() {
            let p = self.va as *mut c_void;
            let sz = self.size;
            let ct = self.cache_type;
            self.va = ptr::null_mut();
            self.phys = 0;
            self.size = 0;
            unsafe { MmFreeContiguousMemorySpecifyCache(p, sz, ct) };
        }
    }
}

impl Drop for DmaAllocation {
    fn drop(&mut self) {
        self.free();
    }
}
