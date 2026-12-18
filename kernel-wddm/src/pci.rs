//! PCIe BAR0/BAR1 resource translation and volatile MMIO implementation of `nv_win_core::gpu::MmioAccess`.

pub(crate) mod bus;
pub(crate) mod resources;
use crate::nt::{MmMapIoSpace, MmUnmapIoSpace, Pvoid};
use nv_win_abi::wddm::PciResourceBar;
use nv_win_core::gpu::MmioAccess;

/// Uncached BAR0 MMIO mapping owned by `WddmAdapterContext`.
pub struct MappedBar0 {
    base: *mut u8,
    size: usize,
    secondary: Pvoid,
    secondary_size: usize,
}

impl MappedBar0 {
    pub(crate) fn contains32(&self, offset: u32) -> bool {
        !self.base.is_null()
            && (offset as usize)
                .checked_add(4)
                .is_some_and(|end| end <= self.size)
    }
    pub const fn unmapped() -> Self {
        Self {
            base: core::ptr::null_mut(),
            size: 0,
            secondary: core::ptr::null_mut(),
            secondary_size: 0,
        }
    }

    /// # Safety
    /// The caller owns this translated memory range at PASSIVE_LEVEL
    /// until unmap. 1419368B0 uses its entire length noncached.
    pub unsafe fn map(bar: PciResourceBar) -> Option<Self> {
        const NONCACHED: u32 = 0;
        let map_len = valid_length(bar.physical_address, bar.size)?;
        let va = unsafe { MmMapIoSpace(bar.physical_address, map_len, NONCACHED) };
        if va.is_null() {
            return None;
        }
        Some(Self {
            base: va.cast(),
            size: map_len,
            ..Self::unmapped()
        })
    }

    /// # Safety
    /// StartDevice owns both translated memory ranges. A failed second
    /// map leaves the first owned until common StartDevice cleanup.
    pub(crate) unsafe fn map_ranges(
        &mut self,
        first: PciResourceBar,
        second: PciResourceBar,
        limit: u64,
    ) -> bool {
        if !self.base.is_null() || !self.secondary.is_null() {
            return false;
        }
        let Some(first) = (unsafe { Self::map(first) }) else {
            return false;
        };
        *self = first;
        let length = second.size.min(limit);
        if length == 0 {
            return true;
        }
        let Some(n) = valid_length(second.physical_address, length) else {
            return false;
        };
        const WRITE_COMBINED: u32 = 2;
        let ptr = unsafe { MmMapIoSpace(second.physical_address, n, WRITE_COMBINED) };
        if ptr.is_null() {
            return false;
        }
        self.secondary = ptr;
        self.secondary_size = n;
        true
    }

    /// # Safety
    /// Exclusive owner, after quiescing all users. 141937530 releases
    /// the optional second mapping before the register mapping.
    pub unsafe fn unmap(&mut self) {
        if !self.secondary.is_null() {
            unsafe { MmUnmapIoSpace(self.secondary, self.secondary_size) };
            self.secondary = core::ptr::null_mut();
            self.secondary_size = 0;
        }
        if !self.base.is_null() && self.size != 0 {
            unsafe { MmUnmapIoSpace(self.base.cast(), self.size) };
            self.base = core::ptr::null_mut();
            self.size = 0;
        }
    }
}

fn valid_length(base: u64, len: u64) -> Option<usize> {
    base.checked_add(len.checked_sub(1)?)?;
    (base != 0 && len <= isize::MAX as u64).then_some(len as usize)
}

impl MmioAccess for MappedBar0 {
    fn read32(&self, offset: u32) -> u32 {
        let off = offset as usize;
        if self.base.is_null() || off.checked_add(4).is_none_or(|end| end > self.size) {
            return u32::MAX;
        }
        unsafe { core::ptr::read_volatile(self.base.add(off).cast::<u32>()) }
    }

    fn write32(&mut self, offset: u32, value: u32) {
        let off = offset as usize;
        if self.base.is_null() || off.checked_add(4).is_none_or(|end| end > self.size) {
            return;
        }
        unsafe { core::ptr::write_volatile(self.base.add(off).cast::<u32>(), value) }
    }
}
