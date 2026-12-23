//! Per-start system thread. 621.01 141934510, 141932500 and 140E21B90.
//! The Windows thread handle pins the executive thread object from creation
//! until the nonalertable join has completed. All creator calls are serialized
//! by the adapter lifecycle at PASSIVE_LEVEL. Only the worker calls arrive.
use crate::nt::{
    ExAllocateTimer, ExDeleteTimer, ExSetTimer, KEvent, KeInitializeEvent, KeReadStateEvent,
    KeSetEvent, KeWaitForMultipleObjects, KeWaitForSingleObject, NtStatusRaw, PsCreateSystemThread,
    PsGetCurrentThread, Pvoid, ZwClose,
};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use nv_win_abi::NtStatus;

// Zero-valid in the nonpaged adapter allocation. Neither event may move
// after initialization. The handle and object refer to the same generation.
pub(super) struct Worker {
    handle: AtomicPtr<c_void>,
    thread: AtomicPtr<c_void>,
    ready: UnsafeCell<KEvent>,
    stop: UnsafeCell<KEvent>,
    cancelled: AtomicBool,
    /// Ends a rest of the worker: new work, or `timer`. One wait takes it.
    rested: UnsafeCell<KEvent>,
    /// Somebody called `wake` since the last `called`.
    call: AtomicBool,
    /// For a rest that is shorter than a clock tick. Null when Windows gave none.
    timer: AtomicPtr<c_void>,
}

/// `EX_TIMER_HIGH_RESOLUTION` (WDK `wdm.h`).
const HIGH_RESOLUTION: u32 = 4;

unsafe extern "system" fn rest_is_over(_timer: Pvoid, event: Pvoid) {
    unsafe { KeSetEvent(event.cast(), 0, 0) };
}

/// Calls `Worker::wake` when it goes out of scope: whichever way a DDI returns, the worker sees what it has queued.
pub(super) struct WakeAfter(pub *const Worker);

impl Drop for WakeAfter {
    fn drop(&mut self) {
        // The adapter outlives every DDI call on it.
        unsafe { (*self.0).wake() };
    }
}

impl Worker {
    /// There is something for the worker to do: a rest ends now. IRQL <= DISPATCH_LEVEL.
    pub(super) fn wake(&self) {
        if self.owned() {
            self.call.store(true, Ordering::Release);
            unsafe { KeSetEvent(self.rested.get(), 0, 0) };
        }
    }

    /// Was there a `wake` since the last call?
    pub(super) fn called(&self) -> bool {
        self.call.load(Ordering::Relaxed) && self.call.swap(false, Ordering::AcqRel)
    }

    /// The worker calls this before its first rest, and `close_timer` before it ends.
    pub(super) unsafe fn open_timer(&self) {
        let event = self.rested.get().cast();
        let timer = unsafe { ExAllocateTimer(Some(rest_is_over), event, HIGH_RESOLUTION) };
        self.timer.store(timer, Ordering::Release);
    }

    pub(super) unsafe fn close_timer(&self) {
        let timer = self.timer.swap(null_mut(), Ordering::AcqRel);
        if !timer.is_null() {
            // Cancels it and waits for its callback.
            unsafe { ExDeleteTimer(timer, 1, 1, null_mut()) };
        }
    }

    /// The worker sleeps until `wake`, at most to a clock tick from now.
    pub(super) unsafe fn rest(&self) {
        let limit = -10_000i64;
        unsafe { KeWaitForSingleObject(self.rested.get().cast(), 0, 0, 0, &limit) };
    }

    /// The worker sleeps until `wake` or for `us` microseconds. False, at once, when Windows gave no fine timer.
    pub(super) unsafe fn rest_for(&self, us: i64) -> bool {
        let timer = self.timer.load(Ordering::Acquire);
        if timer.is_null() {
            return false;
        }
        unsafe { ExSetTimer(timer, us * -10, 0, null_mut()) };
        unsafe { self.rest() };
        true
    }

    pub(super) fn owned(&self) -> bool {
        !self.handle.load(Ordering::Acquire).is_null()
    }

    pub(super) fn stopping(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) unsafe fn arrive(&self, initialized: bool) {
        // Publish even on failed initialization so cleanup can join the
        // exiting thread. Only the creator clears this borrowed object.
        let thread = unsafe { PsGetCurrentThread() };
        self.thread.store(thread, Ordering::Release);
        let event = if initialized { &self.ready } else { &self.stop };
        unsafe { KeSetEvent(event.get(), 0, 0) };
    }

    unsafe fn wait_for_start(&self) -> NtStatusRaw {
        // Two resident NotificationEvents fit in THREAD_WAIT_OBJECTS.
        // WaitAny, Executive, KernelMode, nonalertable and no timeout.
        let mut events = [self.ready.get().cast(), self.stop.get().cast()];
        unsafe { KeWaitForMultipleObjects(2, events.as_mut_ptr(), 1, 0, 0, 0, null(), null_mut()) }
    }

    /// On failure after creation the caller must still invoke stop before
    /// releasing any state. The worker can start before creation returns.
    pub(super) unsafe fn start(
        &self,
        context: Pvoid,
        entry: unsafe extern "system" fn(Pvoid),
    ) -> NtStatusRaw {
        if self.owned() {
            return NtStatus::INSUFFICIENT_RESOURCES.raw();
        }
        self.cancelled.store(false, Ordering::Release);
        unsafe {
            KeInitializeEvent(self.ready.get(), 0, 0);
            KeInitializeEvent(self.stop.get(), 0, 0);
            // 1: a synchronization event.
            KeInitializeEvent(self.rested.get(), 1, 0);
        }
        let mut handle = null_mut();
        let status = unsafe {
            PsCreateSystemThread(
                &mut handle,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                entry,
                context,
            )
        };
        if status < 0 {
            return status;
        }
        self.handle.store(handle, Ordering::Release);
        let status = unsafe { self.wait_for_start() };
        if status < 0 {
            return status;
        }
        if status != 0
            || unsafe { KeReadStateEvent(self.stop.get()) } != 0
            || self.thread.load(Ordering::Acquire).is_null()
        {
            return NtStatus::INSUFFICIENT_RESOURCES.raw();
        }
        status
    }

    pub(super) unsafe fn stop(&self) -> NtStatusRaw {
        let handle = self.handle.load(Ordering::Acquire);
        if handle.is_null() {
            return NtStatus::SUCCESS.raw();
        }
        self.cancelled.store(true, Ordering::Release);
        let mut thread = self.thread.load(Ordering::Acquire);
        if thread.is_null() {
            // Creator's first wait failed before entry. Do not signal our
            // own stop event until the worker has published its object.
            let status = unsafe { self.wait_for_start() };
            if status < 0 {
                return status;
            }
            thread = self.thread.load(Ordering::Acquire);
            if thread.is_null() {
                return NtStatus::INSUFFICIENT_RESOURCES.raw();
            }
        }
        // Keep the handle open across the join. The notification is sticky,
        // so no IRQL handoff between Set and Wait is needed here.
        unsafe { KeSetEvent(self.stop.get(), 0, 0) };
        let status = unsafe { KeWaitForSingleObject(thread, 0, 0, 0, null()) };
        if status != 0 {
            return if status < 0 {
                status
            } else {
                NtStatus::UNSUCCESSFUL.raw()
            };
        }
        let status = unsafe { ZwClose(handle) };
        if status < 0 {
            return status;
        }
        self.thread.store(null_mut(), Ordering::Release);
        self.handle.store(null_mut(), Ordering::Release);
        NtStatus::SUCCESS.raw()
    }
}
