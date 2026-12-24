//! Frees the RM clients of a program when it ends (issue #133). A program that is ended from outside, or that crashes,
//! never frees them itself, and the table of clients filled up with them.
//!
//! 621.47 does the same: its `DriverEntry` installs a process callback (`1419540d0`, `141954170`), every new client is
//! noted for the process that makes it, and the callback frees what is left when that process ends. This is the GA10x form
//! of #137: here `gsp_lock` alone guards the clients, so the callback, which runs at PASSIVE_LEVEL, takes that lock.

use crate::dxgk::{GspLock, GspLockGuard, WddmAdapterContext};
use crate::nt::{Handle, PsGetCurrentProcessId, PsSetCreateProcessNotifyRoutineEx, Pvoid};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use nv_win_abi::NtStatus;
use nv_win_core::gpu::MAX_CARDS;

static REGISTERED: AtomicBool = AtomicBool::new(false);
/// Held while the callback uses one of `ADAPTERS`, and taken before its `gsp_lock`.
static GATE: GspLock = GspLock::new();
/// The started adapters of this image.
static ADAPTERS: [AtomicPtr<WddmAdapterContext>; MAX_CARDS] =
    [const { AtomicPtr::new(null_mut()) }; MAX_CARDS];

/// The process of the calling thread, the owner of the clients it makes.
pub fn current_process() -> u64 {
    unsafe { PsGetCurrentProcessId() as usize as u64 }
}

/// Listens for the end of processes from now on.
///
/// # Safety
/// PASSIVE_LEVEL. `unregister` has to run before the image unloads.
pub unsafe fn register() -> NtStatus {
    if REGISTERED.swap(true, Ordering::AcqRel) {
        return NtStatus::SUCCESS;
    }
    unsafe { GATE.init() };
    let status = NtStatus(unsafe { PsSetCreateProcessNotifyRoutineEx(on_process_notify, 0) });
    if !status.is_success() {
        REGISTERED.store(false, Ordering::Release);
    }
    status
}

/// Stops listening. On return no callback runs any more.
///
/// # Safety
/// PASSIVE_LEVEL, with none of our locks held.
pub unsafe fn unregister() {
    if REGISTERED.swap(false, Ordering::AcqRel) {
        unsafe { PsSetCreateProcessNotifyRoutineEx(on_process_notify, 1) };
    }
}

/// `ctx` has started.
pub fn add_adapter(ctx: *mut WddmAdapterContext) {
    let _gate = GspLockGuard::acquire(&GATE);
    let holds = |card| ADAPTERS.iter().find(|a| a.load(Ordering::Acquire) == card);
    if holds(ctx).is_none() {
        if let Some(free) = holds(null_mut()) {
            free.store(ctx, Ordering::Release);
        }
    }
}

/// `ctx` stops. On return the callback no longer uses it.
pub fn remove_adapter(ctx: *mut WddmAdapterContext) {
    let _gate = GspLockGuard::acquire(&GATE);
    for adapter in &ADAPTERS {
        let _ = adapter.compare_exchange(ctx, null_mut(), Ordering::AcqRel, Ordering::Acquire);
    }
}

/// Runs in the last thread of the process that ends (`create_info` is null then), which can ask for nothing more.
unsafe extern "system" fn on_process_notify(_process: Pvoid, pid: Handle, create_info: Pvoid) {
    if !create_info.is_null() {
        return;
    }
    let pid = pid as usize as u64;
    for adapter in &ADAPTERS {
        let _gate = GspLockGuard::acquire(&GATE);
        // It stays valid while the gate is held.
        if let Some(ctx) = unsafe { adapter.load(Ordering::Acquire).as_mut() } {
            let _gsp = GspLockGuard::acquire(&ctx.gsp_lock);
            ctx.rm_server.release_process_clients(pid);
        }
    }
    crate::admin::release_process_clients(pid);
}
