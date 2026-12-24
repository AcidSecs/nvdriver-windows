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
    LOCKS.set(LOCKS.get() + 1);
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeReleaseSpinLock(lock: *mut KSpinLock, _: Kirql) {
    LOCKS.set(LOCKS.get() - 1);
    unsafe { AtomicUsize::from_ptr(lock) }.store(0, Ordering::Release);
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeQueryPerformanceCounter(frequency: *mut i64) -> i64 {
    if !frequency.is_null() {
        unsafe { frequency.write(10_000_000) };
    }
    others_go_on();
    TEST_TICKS.get()
}

std::thread_local! {
    // Queue waits must advance only with reads from this fixture's thread.
    static INTERRUPT_TIME: core::cell::Cell<u64> = const {core::cell::Cell::new(0)};
    static TEST_TICKS: core::cell::Cell<i64> = const {core::cell::Cell::new(0)};
    static KEPT: core::cell::RefCell<Option<std::collections::VecDeque<Thread>>> = const { core::cell::RefCell::new(None) };
    static SWITCH: core::cell::Cell<Option<(Switch, usize)>> = const { core::cell::Cell::new(None) };
    /// Spin locks that this test thread holds.
    static LOCKS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    static OTHERS: core::cell::Cell<Option<(fn(usize), usize)>> = const { core::cell::Cell::new(None) };
}

/// What the other processors do, whenever the driver asks for the time and holds no spin lock.
pub fn on_time(hook: Option<(fn(usize), usize)>) {
    OTHERS.set(hook)
}

fn others_go_on() {
    if LOCKS.get() == 0
        && let Some((hook, argument)) = OTHERS.get()
    {
        hook(argument);
    }
}

type Thread = (
    unsafe extern "system" fn(crate::nt::Pvoid),
    crate::nt::Pvoid,
);
/// What GSP-RM answers when a group of channels shall leave the card or come back: the argument, its context, whether it shall run.
pub type Switch = fn(usize, u32, bool) -> bool;

/// System threads do not run at once, but with [`run_thread`].
pub fn keep_threads(on: bool) {
    KEPT.set(on.then(std::collections::VecDeque::new));
}

pub fn threads() -> usize {
    KEPT.with_borrow(|kept| kept.as_ref().map_or(0, |k| k.len()))
}

/// Runs the oldest kept thread to its end.
pub fn run_thread() {
    let next = KEPT.with_borrow_mut(|kept| kept.as_mut().and_then(|k| k.pop_front()));
    if let Some((routine, context)) = next {
        unsafe { routine(context) };
    }
}

pub fn on_switch(hook: Option<(Switch, usize)>) {
    SWITCH.set(hook)
}

pub fn switched(context: u32, run: bool) -> Option<bool> {
    SWITCH
        .get()
        .map(|(hook, argument)| hook(argument, context, run))
}

pub fn pass_time(us: u64) {
    INTERRUPT_TIME.set(INTERRUPT_TIME.get().wrapping_add(us * 10));
    TEST_TICKS.set(TEST_TICKS.get().wrapping_add(us as i64 * 10));
}

// Allocate zeroed, 16-byte aligned test objects and remember their lengths.
// Only invoked by the callback tests, never linked into the kernel image.
#[unsafe(no_mangle)]
unsafe extern "system" fn ExAllocatePool2(_: u64, n: usize, _: u32) -> crate::nt::Pvoid {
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
extern "system" fn KeQuerySystemTimePrecise(now: *mut i64) {
    unsafe { now.write(0) };
}
#[unsafe(no_mangle)]
extern "system" fn KeQueryUnbiasedInterruptTime() -> u64 {
    others_go_on();
    INTERRUPT_TIME.replace(INTERRUPT_TIME.get().wrapping_add(10))
}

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
    0
}

#[unsafe(no_mangle)]
extern "system" fn KeStallExecutionProcessor(_: u32) {}
#[unsafe(no_mangle)]
extern "system" fn KeEnterCriticalRegion() {}
#[unsafe(no_mangle)]
extern "system" fn KeLeaveCriticalRegion() {}

#[unsafe(no_mangle)]
extern "system" fn KeDelayExecutionThread(_: i8, _: u8, _: *const i64) -> crate::nt::NtStatusRaw {
    others_go_on();
    0
}

#[unsafe(no_mangle)]
extern "system" fn PsGetCurrentProcessId() -> crate::nt::Handle {
    std::process::id() as usize as crate::nt::Handle
}

#[unsafe(no_mangle)]
extern "system" fn IoGetCurrentProcess() -> crate::nt::Pvoid {
    std::process::id() as usize as crate::nt::Pvoid
}

/// The token of a process is its ID here, too, and the test is no administrator.
#[unsafe(no_mangle)]
extern "system" fn PsReferencePrimaryToken(process: crate::nt::Pvoid) -> crate::nt::Pvoid {
    process
}

#[unsafe(no_mangle)]
extern "system" fn PsDereferencePrimaryToken(_: crate::nt::Pvoid) {}

#[unsafe(no_mangle)]
extern "system" fn SeTokenIsAdmin(_: crate::nt::Pvoid) -> u8 {
    0
}

/// The memory of the test itself is the memory of the program.
#[unsafe(no_mangle)]
unsafe extern "system" fn MmCopyVirtualMemory(
    _: crate::nt::Pvoid,
    from: *const u8,
    _: crate::nt::Pvoid,
    to: *mut u8,
    bytes: usize,
    _: u8,
    copied: *mut usize,
) -> crate::nt::NtStatusRaw {
    unsafe {
        core::ptr::copy(from, to, bytes);
        *copied = bytes;
    }
    0
}

/// The process with this ID is exiting, and Windows waits for its jobs; every other one lives.
pub static EXITING: AtomicUsize = AtomicUsize::new(0);
/// Process IDs that `PsLookupProcessByProcessId` finds. The object of a process is its ID.
pub const PROCESSES: core::ops::Range<usize> = 0x2_0000_0000..0x3_0000_0000;

#[unsafe(no_mangle)]
unsafe extern "system" fn PsLookupProcessByProcessId(
    pid: crate::nt::Handle,
    process: *mut crate::nt::Pvoid,
) -> crate::nt::NtStatusRaw {
    assert!(PROCESSES.contains(&(pid as usize)));
    unsafe { process.write(pid) };
    0
}
#[unsafe(no_mangle)]
extern "system" fn PsGetProcessExitProcessCalled(_: crate::nt::Pvoid) -> u8 {
    // Windows says so only after the jobs.
    0
}
#[unsafe(no_mangle)]
extern "system" fn PsGetProcessExitStatus(process: crate::nt::Pvoid) -> crate::nt::NtStatusRaw {
    if process as usize == EXITING.load(Ordering::Acquire) {
        1
    } else {
        0x103
    }
}
/// Runs the thread to its end before it returns.
#[unsafe(no_mangle)]
unsafe extern "system" fn IoCreateSystemThread(
    _: crate::nt::Pvoid,
    thread: *mut crate::nt::Handle,
    _: u32,
    _: *mut crate::nt::ObjectAttributes,
    _: crate::nt::Handle,
    _: crate::nt::Pvoid,
    routine: unsafe extern "system" fn(crate::nt::Pvoid),
    context: crate::nt::Pvoid,
) -> crate::nt::NtStatusRaw {
    unsafe { thread.write(core::ptr::dangling_mut::<u64>().cast()) };
    let kept = KEPT.with_borrow_mut(|kept| {
        kept.as_mut()
            .map(|k| k.push_back((routine, context)))
            .is_some()
    });
    if !kept {
        unsafe { routine(context) };
    }
    0
}

/// The number of installed process callbacks. The real call fails with
/// STATUS_INVALID_PARAMETER for a second install or an unknown removal.
pub static PROCESS_CALLBACKS: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
unsafe extern "system" fn PsSetCreateProcessNotifyRoutineEx(
    _: crate::nt::CreateProcessNotifyEx,
    remove: u8,
) -> crate::nt::NtStatusRaw {
    let from = usize::from(remove != 0);
    match PROCESS_CALLBACKS.compare_exchange(from, 1 - from, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => 0,
        Err(_) => 0xc000_000d_u32 as i32,
    }
}

// No device here raises an interrupt.
#[unsafe(no_mangle)]
unsafe extern "system" fn KeInitializeDpc(
    _: *mut crate::nt::KDpc,
    _: crate::nt::KDpcRoutine,
    _: crate::nt::Pvoid,
) {
}
#[unsafe(no_mangle)]
unsafe extern "system" fn KeInsertQueueDpc(
    _: *mut crate::nt::KDpc,
    _: crate::nt::Pvoid,
    _: crate::nt::Pvoid,
) -> u8 {
    1
}
#[unsafe(no_mangle)]
extern "system" fn KeFlushQueuedDpcs() {}
#[unsafe(no_mangle)]
unsafe extern "system" fn KeSetPriorityThread(_: crate::nt::Pvoid, _: i32) -> i32 {
    8
}

/// No other image of this driver runs here, so no question goes to one.
#[unsafe(no_mangle)]
unsafe extern "system" fn IoBuildDeviceIoControlRequest(
    _: u32,
    _: *mut crate::nt::DeviceObject,
    _: crate::nt::Pvoid,
    _: u32,
    _: crate::nt::Pvoid,
    _: u32,
    _: u8,
    _: *mut crate::nt::KEvent,
    _: *mut crate::nt::IoStatusBlock,
) -> *mut crate::nt::Irp {
    core::ptr::null_mut()
}

/// Nobody waits here: the others go on once, and the wait is over.
#[unsafe(no_mangle)]
unsafe extern "system" fn KeWaitForSingleObject(
    _: crate::nt::Pvoid,
    _: u32,
    _: i8,
    _: u8,
    _: *const i64,
) -> i32 {
    others_go_on();
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeInitializeSpinLock(lock: *mut KSpinLock) {
    unsafe {
        lock.write(0);
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeSetEvent(
    event: *mut crate::nt::KEvent,
    increment: i32,
    wait: u8,
) -> i32 {
    assert_eq!((increment, wait), (0, 0));
    // Model the notification bit only in the synthetic event storage.
    unsafe { AtomicUsize::from_ptr(event.cast::<usize>()) }.swap(1, Ordering::AcqRel) as i32
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeAcquireSpinLockAtDpcLevel(lock: *mut KSpinLock) {
    unsafe { KeAcquireSpinLockRaiseToDpc(lock) };
}

#[unsafe(no_mangle)]
unsafe extern "system" fn KeReleaseSpinLockFromDpcLevel(lock: *mut KSpinLock) {
    unsafe { KeReleaseSpinLock(lock, 2) };
}

// No file is written, and no thread ends itself here.
#[unsafe(no_mangle)]
unsafe extern "system" fn RtlInitUnicodeString(_: *mut crate::nt::UnicodeString, _: *const u16) {}

#[unsafe(no_mangle)]
unsafe extern "system" fn ZwCreateFile(
    _: *mut crate::nt::Handle,
    _: u32,
    _: *mut crate::nt::ObjectAttributes,
    _: *mut crate::nt::IoStatusBlock,
    _: *const i64,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: crate::nt::Pvoid,
    _: u32,
) -> crate::nt::NtStatusRaw {
    0xc000_0022_u32 as i32
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ZwWriteFile(
    _: crate::nt::Handle,
    _: crate::nt::Handle,
    _: crate::nt::Pvoid,
    _: crate::nt::Pvoid,
    _: *mut crate::nt::IoStatusBlock,
    _: crate::nt::Pvoid,
    _: u32,
    _: *const i64,
    _: *const u32,
) -> crate::nt::NtStatusRaw {
    0xc000_0022_u32 as i32
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ZwClose(_: crate::nt::Handle) -> crate::nt::NtStatusRaw {
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ExSetTimerResolution(_: u32, _: u8) -> u32 {
    // The clock of Windows as it is: 15.6 ms.
    156_250
}

#[unsafe(no_mangle)]
unsafe extern "system" fn PsTerminateSystemThread(
    _: crate::nt::NtStatusRaw,
) -> crate::nt::NtStatusRaw {
    0
}

#[unsafe(no_mangle)]
unsafe extern "system" fn ObfDereferenceObject(_: crate::nt::Pvoid) {}

#[unsafe(no_mangle)]
unsafe extern "system" fn PsGetCurrentThread() -> crate::nt::Pvoid {
    core::ptr::dangling_mut::<u64>().cast()
}
