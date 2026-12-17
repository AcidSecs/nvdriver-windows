//! Windows RM pool buffers. Nonpaged descriptor 140103740 is used at
//! IRQL <= DISPATCH_LEVEL. The paged descriptor 140103750 is used by
//! registry tables at PASSIVE_LEVEL.
use crate::nt::{
    ExAllocatePool2, ExFreePoolWithTag, KeGetCurrentIrql, POOL_FLAG_NON_PAGED, POOL_FLAG_PAGED,
};
use nv_win_abi::NvStatus;
use nv_win_core::rmapi::RmServer;

const TABLE_TAG: u32 = u32::from_le_bytes(*b"NVRM");

pub struct Buffer {
    base: *mut u8,
    len: usize,
}
impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        // ExAllocatePool2 initializes the complete allocation.
        unsafe { core::slice::from_raw_parts(self.base, self.len) }
    }
}
impl AsMut<[u8]> for Buffer {
    fn as_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.base, self.len) }
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { ExFreePoolWithTag(self.base.cast(), TABLE_TAG) };
    }
}

impl Buffer {
    fn allocate(bytes: usize, flags: u64) -> Option<Self> {
        if bytes == 0 || bytes > isize::MAX as usize {
            return None;
        }
        let base = unsafe { ExAllocatePool2(flags, bytes, TABLE_TAG) }.cast::<u8>();
        if base.is_null() {
            None
        } else {
            Some(Self { base, len: bytes })
        }
    }

    pub(super) fn nonpaged(bytes: usize) -> Option<Self> {
        if unsafe { KeGetCurrentIrql() } > 2 {
            return None;
        }
        Self::allocate(bytes, POOL_FLAG_NON_PAGED)
    }

    pub(super) fn paged(bytes: usize) -> Option<Self> {
        if unsafe { KeGetCurrentIrql() } > 1 {
            return None;
        }
        Self::allocate(bytes, POOL_FLAG_PAGED)
    }
}

fn control_storage(bytes: usize, visit: &mut dyn FnMut(&mut [u8]) -> NvStatus) -> NvStatus {
    let Some(mut storage) = Buffer::nonpaged(bytes) else {
        return NvStatus(0x51);
    };
    visit(storage.as_mut())
}

pub(crate) fn initialize(server: &mut RmServer) {
    server.init_zeroed();
    server.set_control_storage(control_storage);
}
