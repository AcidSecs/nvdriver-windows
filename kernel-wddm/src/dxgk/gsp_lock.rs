//! The lock around the calls to GSP-RM.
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

    /// None: another thread has kept it for `timeout_us`, or for 1 ms when this one cannot sleep.
    #[inline(never)]
    #[track_caller]
    pub(crate) fn acquire_timeout(lock: &'a GspLock, timeout_us: u64) -> Option<Self> {
        let site = Location::caller().line();
        let region = Self::enter();
        let longest = if region {
            timeout_us
        } else {
            timeout_us.min(1_000)
        };
        if lock.wait(site, region, qpc_us().saturating_add(longest)) {
            return Some(Self { lock, region });
        }
        Self::leave(region);
        None
    }
}

impl Drop for GspLockGuard<'_> {
    fn drop(&mut self) {
        self.lock.give_back();
        Self::leave(self.region);
    }
}
