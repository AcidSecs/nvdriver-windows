//! What the next program will want from GSP-RM, made while the card has nothing to do ([`crate::hw_exec::spare`]). A thread of
//! its own waits for GSP-RM, so the poller still sees at once when a job ends.

use super::*;

/// After so long without a job and without a new context there is time for it.
const QUIET_US: u64 = 50_000;

/// Nothing has happened on the card for `quiet_us`.
///
/// # Safety
/// PASSIVE_LEVEL, from the poller only.
pub(super) unsafe fn prepare(ptr: *mut WddmAdapterContext, quiet_us: u64, now_us: u64) {
    if quiet_us < QUIET_US {
        return;
    }
    let ctx = unsafe { &*ptr };
    let (Some(hw), Some(gsp)) = (unsafe { ctx.hw_exec.as_ref() }, unsafe {
        ctx.gsp_session.as_ref()
    }) else {
        return;
    };
    if gsp.ready && hw.spare.order(now_us) && !unsafe { ended::on_a_thread(ptr, work, ptr.cast()) }
    {
        hw.spare.give_up();
    }
}

unsafe extern "system" fn work(adapter: Pvoid) {
    let ptr = adapter.cast::<WddmAdapterContext>();
    {
        let _gsp = GspLockGuard::acquire(unsafe { &(*ptr).gsp_lock });
        let handle = {
            let _exec = GspLockGuard::acquire(unsafe { &(*ptr).exec_lock });
            unsafe { (*(*ptr).hw_exec).alloc_rm_handle() }
        };
        // GSP-RM needs some milliseconds. Jobs go on meanwhile.
        let (spare, gsp) = unsafe { (&(*(*ptr).hw_exec).spare, &mut *(*ptr).gsp_session) };
        spare.make(gsp, unsafe { &mut (*ptr).bar0_map }, handle);
    }
    // As in `ended::stop_job`: nothing after this but the return.
    unsafe { (*ptr).stops.fetch_sub(1, Ordering::AcqRel) };
}
