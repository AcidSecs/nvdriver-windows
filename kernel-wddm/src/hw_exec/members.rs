//! The channels in the group of a context besides its first one.

use super::*;
use core::ops::{Deref, DerefMut};

/// So many hardware queues fit into the group of a context. `ffmpeg` opens 24 with Vulkan: 16 for graphics and 8 for compute.
pub const MOST_QUEUES: usize = 28;
const _: () = assert!(MOST_QUEUES >= GR0_SIBLING_COUNT);

/// Seven for the lists of a job, or [`MOST_QUEUES`] for hardware queues. Zero-valid.
pub struct Members {
    few: [SiblingChannel; GR0_SIBLING_COUNT],
    /// Null, or memory that stays until [`Self::free`]: the poller looks at it without a lock.
    many: *mut [SiblingChannel; MOST_QUEUES],
}

impl Members {
    /// Makes room for hardware queues. False: there is no memory.
    ///
    /// None of the members is in use.
    pub fn grow(&mut self) -> bool {
        if self.many.is_null() {
            let bytes = size_of::<[SiblingChannel; MOST_QUEUES]>();
            let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, bytes, NVWIN_POOL_TAG) };
            if !raw.is_null() {
                // SAFETY: the memory is that large, and a member of zeros is one that nobody uses.
                unsafe { ptr::write_bytes(raw.cast::<u8>(), 0, bytes) };
                fence(Ordering::Release);
                self.many = raw.cast();
            }
        }
        !self.many.is_null()
    }

    /// Nobody looks at the members any more, and none is in use.
    pub fn free(&mut self) {
        let many = core::mem::replace(&mut self.many, ptr::null_mut());
        if !many.is_null() {
            unsafe { ExFreePoolWithTag(many.cast(), NVWIN_POOL_TAG) };
        }
    }
}

impl Deref for Members {
    type Target = [SiblingChannel];

    fn deref(&self) -> &[SiblingChannel] {
        // SAFETY: `grow` made it, and it stays as long as anybody looks.
        match unsafe { self.many.as_ref() } {
            Some(many) => many,
            None => &self.few,
        }
    }
}

impl DerefMut for Members {
    fn deref_mut(&mut self) -> &mut [SiblingChannel] {
        // SAFETY: as above.
        match unsafe { self.many.as_mut() } {
            Some(many) => many,
            None => &mut self.few,
        }
    }
}
