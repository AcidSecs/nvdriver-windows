//! Only the timing, pool and spinlock primitives used by the offline callbacks.
//! No entry point, driver imports, hardware, display or device file access.
use crate::nt::{KSpinLock, Kirql};
use core::sync::atomic::{AtomicUsize, Ordering};

// SAFETY: these names match the extern declarations in nt.rs. The test
// executable does not link ntoskrnl or hal. Each lock points to a valid,
// aligned, zero-initialized usize accessed atomically while the tests run.
#[unsafe(no_mangle)]
unsafe extern "system" fn KeAcquireSpinLockRaiseToDpc(lock: *mut KSpinLock) -> Kirql {
    let lock = unsafe { AtomicUsize::from_ptr(lock) };
    while lock.swap(1, Ordering::Acquire) != 0 {
        std::thread::yield_now();
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeReleaseSpinLock(lock: *mut KSpinLock, _: Kirql) {
    unsafe { AtomicUsize::from_ptr(lock) }.store(0, Ordering::Release);
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeQueryPerformanceCounter(frequency: *mut i64) -> i64 {
    if !frequency.is_null() {
        unsafe { frequency.write(10_000_000) };
    }
    0
}

std::thread_local! {
    static FAIL_ONE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

pub fn fail_next_allocation() {
    FAIL_ONE.set(true)
}

// Allocate zeroed, 16-byte aligned test objects and remember their lengths.
// Only invoked by the callback tests, never linked into the kernel image.
#[unsafe(no_mangle)]
unsafe extern "system" fn ExAllocatePool2(_: u64, n: usize, _: u32) -> crate::nt::Pvoid {
    if FAIL_ONE.replace(false) {
        return core::ptr::null_mut();
    }
    let Some(layout) = n
        .checked_add(16)
        .and_then(|size| std::alloc::Layout::from_size_align(size, 16).ok())
    else {
        return core::ptr::null_mut();
    };
    let p = unsafe { std::alloc::alloc_zeroed(layout) };
    if p.is_null() {
        return p.cast();
    }
    unsafe {
        p.cast::<usize>().write(layout.size());
        p.add(16).cast()
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ExFreePoolWithTag(ptr: crate::nt::Pvoid, _: u32) {
    let p = unsafe { ptr.cast::<u8>().sub(16) };
    let layout =
        std::alloc::Layout::from_size_align(unsafe { p.cast::<usize>().read() }, 16).unwrap();
    unsafe { std::alloc::dealloc(p, layout) };
}

#[unsafe(no_mangle)]
extern "system" fn KeQueryUnbiasedInterruptTime() -> u64 {
    static NOW: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    NOW.fetch_add(10, Ordering::Relaxed)
}
