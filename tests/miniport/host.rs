//! Offline timing, pool, DMA, BAR and spinlock primitives for the miniport tests.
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
    TEST_TICKS.get()
}

std::thread_local! {
    static TEST_TICKS: core::cell::Cell<i64> = const {core::cell::Cell::new(0)};
    static TEST_IRQL: core::cell::Cell<Kirql> = const {core::cell::Cell::new(0)};
    static FAIL_ONE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

pub fn set_ticks(value: i64) {
    TEST_TICKS.set(value)
}

pub fn set_irql(value: Kirql) {
    TEST_IRQL.set(value)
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

// Only the queue tests use these mappings. The addresses are synthetic
// identifiers and every read/write goes to ordinary test process memory.
#[unsafe(no_mangle)]
unsafe extern "system" fn MmMapIoSpaceEx(_: u64, n: usize, _: u32) -> crate::nt::Pvoid {
    unsafe { ExAllocatePool2(0, n, 0) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn MmUnmapIoSpace(p: crate::nt::Pvoid, _: usize) {
    unsafe { ExFreePoolWithTag(p, 0) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn MmAllocateContiguousMemorySpecifyCache(
    n: usize,
    _: u64,
    _: u64,
    _: u64,
    _: u32,
) -> crate::nt::Pvoid {
    unsafe { ExAllocatePool2(0, n, 0) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn MmFreeContiguousMemorySpecifyCache(
    p: crate::nt::Pvoid,
    _: usize,
    _: u32,
) {
    unsafe { ExFreePoolWithTag(p, 0) }
}

#[unsafe(no_mangle)]
extern "system" fn MmGetPhysicalAddress(_: crate::nt::Pvoid) -> u64 {
    0x1000
}

#[unsafe(no_mangle)]
extern "system" fn KeGetCurrentIrql() -> Kirql {
    TEST_IRQL.get()
}

#[unsafe(no_mangle)]
extern "system" fn KeStallExecutionProcessor(_: u32) {}

#[unsafe(no_mangle)]
extern "system" fn KeDelayExecutionThread(_: i8, _: u8, _: *const i64) -> crate::nt::NtStatusRaw {
    0
}

#[unsafe(no_mangle)]
extern "system" fn PsGetCurrentProcessId() -> crate::nt::Handle {
    std::process::id() as usize as crate::nt::Handle
}

// The offline model checks the call convention and mutual exclusion
// on the dedicated queue guard. No other dispatcher objects use this
// wait in the host fixtures.
#[unsafe(no_mangle)]
unsafe extern "system" fn KeInitializeMutex(m: crate::nt::Pvoid, level: u32) {
    debug_assert_eq!(level, 0);
    unsafe { m.cast::<usize>().write(0) };
}
#[unsafe(no_mangle)]
unsafe extern "system" fn KeWaitForSingleObject(
    m: crate::nt::Pvoid,
    reason: u32,
    mode: i8,
    alert: u8,
    timeout: *const i64,
) -> i32 {
    debug_assert_eq!((reason, mode, alert), (0, 0, 0));
    debug_assert!(timeout.is_null());
    let word = unsafe { AtomicUsize::from_ptr(m.cast()) };
    while word.swap(1, Ordering::Acquire) != 0 {
        std::thread::yield_now();
    }
    0
}
#[unsafe(no_mangle)]
unsafe extern "system" fn KeReleaseMutex(m: crate::nt::Pvoid, wait: u8) -> i32 {
    debug_assert_eq!(wait, 0);
    let old = unsafe { AtomicUsize::from_ptr(m.cast()) }.swap(0, Ordering::Release);
    debug_assert_eq!(old, 1);
    0
}
