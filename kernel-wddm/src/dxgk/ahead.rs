//! What the next program will want from GSP-RM, made while the card has nothing to do ([`crate::hw_exec::spare`]). A thread of
//! its own waits for GSP-RM, so the poller still sees at once when a job ends.

use super::*;

/// After so long without a job there is time for it.
const QUIET_US: u64 = 50_000;

/// Nothing has happened on the card since `moved_us`.
///
/// # Safety
/// PASSIVE_LEVEL, from the completion poller only.
pub(super) unsafe fn prepare(ctx: &mut WddmAdapterContext, moved_us: u64) {
    let now_us = crate::nt::qpc_us();
    if now_us.saturating_sub(moved_us) < QUIET_US {
        return;
    }
    let adapter: *mut WddmAdapterContext = ctx;
    let (Some(hw), Some(gsp)) = (unsafe { ctx.hw_exec.as_ref() }, unsafe {
        ctx.gsp_session.as_ref()
    }) else {
        return;
    };
    if gsp.ready
        && hw.spare.order(now_us)
        && unsafe { ended::spawn(adapter, work, adapter.cast()) } < 0
    {
        hw.spare.give_up();
    }
}

unsafe extern "system" fn work(adapter: Pvoid) {
    let adapter = adapter.cast::<WddmAdapterContext>();
    {
        let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
        // GSP-RM needs some milliseconds. Jobs go on meanwhile.
        let (hw, gsp) = unsafe { (&mut *(*adapter).hw_exec, &mut *(*adapter).gsp_session) };
        let handle = hw.alloc_rm_handle();
        hw.spare
            .make(gsp, unsafe { &mut (*adapter).bar0_map }, handle);
    }
    unsafe { ended::leave(adapter) };
}
