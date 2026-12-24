//! Long jobs of programs that have ended. Windows takes a program down only when its last job is off the card, so a shader
//! that runs for a minute, or for ever, kept the program and the engine for that long. Stock 621.47 interrupts such a
//! shader. Here GSP-RM takes the channel off its engine (`STOP_CHANNEL` with `bImmediate`), and resets the engine when the
//! job does not let go of it.

use super::*;
use crate::hw_exec::{HwChannel, STOP_ASKED, STOP_DONE, STOP_NONE};
use crate::nt::{
    IoCreateSystemThread, PsGetProcessExitProcessCalled, PsGetProcessExitStatus,
    PsLookupProcessByProcessId,
};

/// Shorter jobs end by themselves before anybody notices.
const LONG_US: u64 = 50_000;
/// `STATUS_PENDING`, the exit status of a process that runs.
const RUNNING: NtStatusRaw = 0x103;

struct Order {
    adapter: *mut WddmAdapterContext,
    channel: usize,
    context: u32,
}

/// The process is gone or on its way out. 0 is nobody. IRQL <= APC_LEVEL.
fn has_ended(pid: u64) -> bool {
    if pid == 0 {
        return false;
    }
    let mut process = core::ptr::null_mut();
    if unsafe { PsLookupProcessByProcessId(pid as usize as Handle, &mut process) } < 0 {
        return true;
    }
    // The last thread of a program sets the exit status and then waits for Windows to take the graphics down, which waits for
    // the job. Only after that comes the other sign.
    let ended = unsafe {
        PsGetProcessExitStatus(process) != RUNNING || PsGetProcessExitProcessCalled(process) != 0
    };
    unsafe { ObfDereferenceObject(process) };
    ended
}

/// Nothing has finished on `ch`, channel number `channel`, for `still_us`. When its program has ended, a thread of its own
/// stops the job: that can take seconds, and the jobs on the other engines go on meanwhile.
///
/// # Safety
/// The completion poller only, which keeps the channel in place.
pub(super) unsafe fn look_after(
    adapter: *mut WddmAdapterContext,
    channel: usize,
    ch: &HwChannel,
    still_us: u64,
) {
    if still_us < LONG_US || ch.stopping.load(Ordering::Relaxed) != 0 || !has_ended(ch.process) {
        return;
    }
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Order>(), NVWIN_POOL_TAG) };
    if raw.is_null() {
        return;
    }
    unsafe {
        raw.cast::<Order>().write(Order {
            adapter,
            channel,
            context: ch.context_handle,
        })
    };
    ch.stopping.store(STOP_ASKED, Ordering::Release);
    if unsafe { spawn(adapter, stop_job, raw) } < 0 {
        unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
        ch.stopping.store(STOP_NONE, Ordering::Release);
    }
}

/// Runs `work` for the card in a thread of its own, which owns `order` from then on, calls `leave` at its end and returns.
/// When there is no thread, `order` still belongs to the caller.
///
/// # Safety
/// PASSIVE_LEVEL. `order` is what `work` expects.
pub(super) unsafe fn spawn(
    adapter: *mut WddmAdapterContext,
    work: unsafe extern "system" fn(Pvoid),
    order: Pvoid,
) -> NtStatusRaw {
    let threads = unsafe { &(*adapter).threads };
    threads.fetch_add(1, Ordering::AcqRel);
    let mut thread = core::ptr::null_mut();
    // The I/O manager keeps the image until the thread is gone.
    let status = unsafe {
        IoCreateSystemThread(
            crate::admin::driver_object().cast(),
            &mut thread,
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            work,
            order,
        )
    };
    if status < 0 {
        threads.fetch_sub(1, Ordering::AcqRel);
    } else {
        unsafe { crate::nt::ZwClose(thread) };
    }
    status
}

/// The last step of such a thread: its start routine returns right after it. The I/O manager then ends the thread and gives
/// back its reference to the driver object. A thread that ended itself with `PsTerminateSystemThread` would keep that
/// reference, and the image could not leave the memory until the next start of Windows.
///
/// # Safety
/// The thread does not use the card any more: it may be gone at once.
pub(super) unsafe fn leave(adapter: *mut WddmAdapterContext) {
    unsafe { (*adapter).threads.fetch_sub(1, Ordering::AcqRel) };
}

unsafe extern "system" fn stop_job(order: Pvoid) {
    let Order {
        adapter,
        channel,
        context,
    } = unsafe { order.cast::<Order>().read() };
    unsafe { ExFreePoolWithTag(order, NVWIN_POOL_TAG) };
    {
        let ctx = unsafe { &mut *adapter };
        // The channel stays: whoever frees one needs this lock.
        let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
        let began = crate::nt::qpc_us();
        let ch = unsafe { ctx.hw_exec.as_ref() }
            .and_then(|hw| hw.channels.get(channel))
            .filter(|ch| ch.in_use && ch.context_handle == context);
        if let (Some(ch), Some(gsp)) = (ch, unsafe { ctx.gsp_session.as_mut() }) {
            let stopped = ch.stop_now(gsp, &mut ctx.bar0_map);
            // From now on the poller takes the channel for dead.
            let state = if stopped { STOP_DONE } else { STOP_ASKED };
            ch.stopping.store(state, Ordering::Release);
            // `EndedJob`: context, node, whether GSP-RM has stopped it, time in us.
            klog::record(
                b"EndedJob",
                u64::from(context),
                u64::from(ch.node_ordinal),
                u64::from(stopped),
                crate::nt::qpc_us().saturating_sub(began),
            );
        }
        ctx.shared.wake.wake();
    }
    unsafe { leave(adapter) };
}

/// Returns when no such thread is at work for the card any more. PASSIVE_LEVEL, without `gsp_lock`.
pub(super) fn finish(ctx: &WddmAdapterContext) {
    while ctx.threads.load(Ordering::Acquire) != 0 {
        let interval = -10_000i64;
        unsafe { KeDelayExecutionThread(0, 0, &interval) };
    }
}
