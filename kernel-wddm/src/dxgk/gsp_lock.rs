//! The lock around the calls to GSP-RM and around the channels.
//!
//! A call takes 0.1 to 10 ms. Who has to wait for longer than a moment sleeps, and the owner wakes it when it lets go. Sleeping
//! for a while and looking again would take a whole clock tick each time, up to 15.6 ms.

use crate::klog;
use crate::nt::{
    qpc_us, KEvent, KeDelayExecutionThread, KeEnterCriticalRegion, KeInitializeEvent,
    KeLeaveCriticalRegion, KeSetEvent, KeStallExecutionProcessor, KeWaitForSingleObject,
};
use crate::sync::SpinLock;
use core::cell::UnsafeCell;
use core::panic::Location;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// A thread stays awake for so many steps of 5 us before it sleeps. To wake it takes about as long.
const AWAKE_STEPS: u32 = 10;
/// The longest sleep, in 100 ns units: whatever happens, a thread looks again after that.
const LONGEST_SLEEP: i64 = -100_000;

/// A thread at DISPATCH_LEVEL has waited for a lock, which keeps its processor busy. `GspLkDpc` names the first one.
static AT_DISPATCH: AtomicBool = AtomicBool::new(false);

/// Zero-valid. Before `init` a thread that waits sleeps for a clock tick at a time.
pub(crate) struct GspLock {
    /// The source line where the owner took it, so that a waiter can name the path it waits for. 0 when free.
    word: AtomicU32,
    /// Threads that sleep until it is free, or are about to.
    waiting: AtomicU32,
    /// A synchronization event: each time it is set, one of them looks again.
    free: UnsafeCell<KEvent>,
    ready: AtomicBool,
}

unsafe impl Sync for GspLock {}

impl GspLock {
    pub(crate) const fn new() -> Self {
        Self {
            word: AtomicU32::new(0),
            waiting: AtomicU32::new(0),
            free: UnsafeCell::new(KEvent::zeroed()),
            ready: AtomicBool::new(false),
        }
    }

    /// # Safety
    /// Nobody uses the lock, and it does not move any more.
    pub(crate) unsafe fn init(&self) {
        unsafe { KeInitializeEvent(self.free.get(), 1, 0) };
        self.waiting.store(0, Ordering::Release);
        self.word.store(0, Ordering::Release);
        self.ready.store(true, Ordering::Release);
    }

    pub(crate) fn is_taken(&self) -> bool {
        self.word.load(Ordering::Relaxed) != 0
    }

    /// Somebody else has it, or lets go of it.
    #[cfg(test)]
    pub(crate) fn set_taken(&self, taken: bool) {
        self.word.store(u32::from(taken), Ordering::Release);
    }

    fn take(&self, site: u32) -> bool {
        self.word
            .compare_exchange(0, site, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn give_back(&self) {
        // Either this sees the thread that waits, or that thread sees the free lock.
        self.word.store(0, Ordering::SeqCst);
        if self.waiting.load(Ordering::SeqCst) != 0 && self.ready.load(Ordering::Acquire) {
            unsafe { KeSetEvent(self.free.get(), 0, 0) };
        }
    }

    /// Sleeps until an owner lets go, or for the longest sleep. Not at DISPATCH_LEVEL, and `waiting` counts the caller.
    fn sleep(&self) {
        unsafe {
            if self.ready.load(Ordering::Acquire) {
                KeWaitForSingleObject(self.free.get().cast(), 0, 0, 0, &LONGEST_SLEEP);
            } else {
                KeDelayExecutionThread(0, 0, &-10_000i64);
            }
        }
    }

    /// Waits for it until `deadline` (`qpc_us`), awake when the thread cannot sleep. True: it belongs to the caller.
    fn wait(&self, site: u32, can_sleep: bool, deadline: u64) -> bool {
        let mut steps = 0;
        while !can_sleep || steps < AWAKE_STEPS {
            if self.take(site) {
                return true;
            }
            if !can_sleep && !AT_DISPATCH.swap(true, Ordering::Relaxed) {
                let level = u64::from(SpinLock::current_irql());
                klog::record(b"GspLkDpc", level, u64::from(site), 0, 0);
            }
            if qpc_us() >= deadline {
                return false;
            }
            steps += 1;
            unsafe { KeStallExecutionProcessor(5) };
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let ours = loop {
            if self.take(site) {
                break true;
            }
            if qpc_us() >= deadline {
                break false;
            }
            self.sleep();
        };
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        ours
    }
}

/// Owns a [`GspLock`]. Its thread cannot be suspended: a debugger or a crash report that stops a program would stop the GPU
/// for everybody.
pub(crate) struct GspLockGuard<'a> {
    lock: &'a GspLock,
    /// Taken below DISPATCH_LEVEL, where threads can be suspended.
    region: bool,
}

impl<'a> GspLockGuard<'a> {
    fn enter() -> bool {
        let passive = !SpinLock::at_or_above_dpc();
        if passive {
            unsafe { KeEnterCriticalRegion() };
        }
        passive
    }

    fn leave(region: bool) {
        if region {
            unsafe { KeLeaveCriticalRegion() };
        }
    }

    #[track_caller]
    pub(super) fn try_acquire(lock: &'a GspLock) -> Option<Self> {
        let site = Location::caller().line();
        let region = Self::enter();
        if lock.take(site) {
            return Some(Self { lock, region });
        }
        Self::leave(region);
        None
    }

    #[inline(never)]
    #[track_caller]
    pub(crate) fn acquire(lock: &'a GspLock) -> Self {
        let site = Location::caller().line();
        let region = Self::enter();
        lock.wait(site, region, u64::MAX);
        Self { lock, region }
    }

    /// The acquisition of the timeout reset paths. Stock takes its adapter
    /// mutex with an unbounded `KeWaitForSingleObject` (140e5ed90, called
    /// from the reset core 140e67b10 and the engine reset 140e7c0d0) and has
    /// no refusal: work in flight is waited for, then reset. Records the owner
    /// (klog `GspWait`: owner line, ms waited) once the wait is long.
    ///
    /// # Safety
    /// PASSIVE_LEVEL, holding no spinlock. No owner of this lock may wait
    /// for a lock the caller holds.
    #[inline(never)]
    #[track_caller]
    pub(super) unsafe fn acquire_passive(lock: &'a GspLock) -> Self {
        let site = Location::caller().line();
        let region = Self::enter();
        let began = qpc_us();
        let mut tell_at = 100_000;
        while !lock.wait(site, true, began + tell_at) {
            let owner = lock.word.load(Ordering::Relaxed);
            klog::record(b"GspWait", u64::from(owner), tell_at / 1000, 0, 0);
            if tell_at >= 1_000_000 {
                unsafe { klog::flush_to_tdr_file() };
            }
            tell_at = (tell_at / 1_000_000 + 1) * 1_000_000;
        }
        if tell_at > 100_000 {
            klog::record(b"GspWaitOk", (qpc_us() - began) / 1000, 0, 0, 0);
        }
        Self { lock, region }
    }
}

impl Drop for GspLockGuard<'_> {
    fn drop(&mut self) {
        self.lock.give_back();
        Self::leave(self.region);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_owner_at_a_time_and_a_waiter_is_woken() {
        let lock = GspLock::new();
        let first = GspLockGuard::try_acquire(&lock).unwrap();
        assert!(lock.is_taken() && GspLockGuard::try_acquire(&lock).is_none());
        assert!(!lock.wait(1, true, qpc_us()) && lock.waiting.load(Ordering::SeqCst) == 0);
        drop(first);
        assert!(!lock.is_taken());
        // With an event, which is set only when somebody waits.
        unsafe { lock.init() };
        let set = || unsafe { (*lock.free.get()).opaque[0] } != 0;
        drop(GspLockGuard::acquire(&lock));
        assert!(!set());
        let owner = GspLockGuard::acquire(&lock);
        lock.waiting.fetch_add(1, Ordering::SeqCst);
        drop(owner);
        assert!(set() && !lock.is_taken());
    }

    #[test]
    fn many_threads_take_turns() {
        extern crate std;
        let lock = GspLock::new();
        unsafe { lock.init() };
        let count = AtomicU32::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..500 {
                        let _owner = GspLockGuard::acquire(&lock);
                        let n = count.load(Ordering::Relaxed);
                        std::thread::yield_now();
                        count.store(n + 1, Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(count.load(Ordering::Relaxed), 2_000);
        assert_eq!(lock.waiting.load(Ordering::SeqCst), 0);
    }
}
