//! A program's context gets its channel with its first job. A Vulkan program opens every queue of the card, `ffmpeg` 60 of
//! them, and most never see a job, while GSP-RM takes 10 ms and more for each channel.
//!
//! `DxgkDdiSetRootPageTable` notes the root of such a context here. Its first jobs go to the completion poller, which starts
//! a thread that makes the channel, keeps the jobs meanwhile, and goes on with those of other contexts. A job that has no room in
//! the ring of its channel waits in the same line.

use super::*;
use nv_win_core::gpu::opening::Way;
pub(super) use nv_win_core::gpu::opening::{Root, Roots};

/// Takes job number `place` of the queue: to its channel, to those that wait for theirs, or for good. False when it has to
/// stay in the queue, because too many wait.
///
/// # Safety
/// The completion poller only, with `hw_exec` there.
pub(super) unsafe fn take(ctx: &mut WddmAdapterContext, place: usize) -> bool {
    let job = &raw const ctx.d3d_q[place];
    let before = ctx.waiting_n.load(Ordering::Relaxed);
    if !unsafe { waits(ctx, job, before) } {
        unsafe { run(ctx, job) };
        return true;
    }
    if before == ctx.waiting.len() {
        return false;
    }
    ctx.waiting[before] = ctx.d3d_q[place];
    ctx.waiting_n.store(before + 1, Ordering::Release);
    true
}

/// Whether a job that brings its entries itself, or has none, has to go to the completion poller too: another job of its context
/// is still there, or its ring has no room now. `DxgkDdiSubmitCommandVirtual` hands it to the channel otherwise, and nobody else
/// hands jobs to that channel meanwhile.
///
/// # Safety
/// `DxgkDdiSubmitCommandVirtual` only, with `hw_exec` there. `channel` is that of `context`.
pub(super) unsafe fn has_to_queue(
    ctx: &mut WddmAdapterContext,
    context: u32,
    channel: Option<usize>,
    counts: &[u32; JOB_LISTS],
) -> bool {
    let head = ctx.d3d_q_head.load(Ordering::Acquire);
    let tail = ctx.d3d_q_tail.load(Ordering::Acquire);
    // The queue first: a job is among those that wait before its place in the queue is free.
    (0..tail.wrapping_sub(head)).any(|i| {
        let place = (head.wrapping_add(i) & 63) as usize;
        ctx.d3d_q[place].ch == context
    }) || ctx.waiting_n.load(Ordering::Acquire) != 0
        || channel.is_some_and(|i| unsafe { (*ctx.hw_exec).room_for(i, counts) } == Room::Later)
}

/// Hands the jobs whose channel is there now to it, and fails those whose channel will not come. True while others wait.
///
/// # Safety
/// The completion poller only.
pub(super) unsafe fn serve(ctx: &mut WddmAdapterContext) -> bool {
    if ctx.hw_exec.is_null() {
        return false;
    }
    let mut kept = 0;
    for i in 0..ctx.waiting_n.load(Ordering::Relaxed) {
        let job = &raw const ctx.waiting[i];
        if !unsafe { waits(ctx, job, kept) } {
            unsafe { run(ctx, job) };
            continue;
        }
        if kept != i {
            ctx.waiting[kept] = ctx.waiting[i];
        }
        kept += 1;
    }
    ctx.waiting_n.store(kept, Ordering::Release);
    kept != 0
}

/// Whether a job has to wait: for its channel, which somebody makes from now on, for room in the ring of it, or behind one of the
/// first `before` jobs that wait.
unsafe fn waits(ctx: &mut WddmAdapterContext, job: *const PendingD3dSub, before: usize) -> bool {
    let (context, counted, node) = unsafe { ((*job).ch, (*job).waits, (*job).node_ord) };
    if ctx.nodes.turn(node) != unsafe { (*job).turn } {
        // Windows has taken it back. `run_queued_job` throws it away.
        return false;
    }
    let held = |p: &nodes::Preemption| p.holds_programs();
    if ctx.nodes.preemptions.get(node as usize).is_some_and(held) {
        return true;
    }
    let way = if counted {
        let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
        ctx.roots.way(context)
    } else {
        Way::Free
    };
    if way == Way::Waits(true) {
        unsafe { start(ctx, context) };
    }
    matches!(way, Way::Waits(_))
        || ctx.waiting[..before].iter().any(|w| w.ch == context)
        || unsafe {
            let hw = &mut *ctx.hw_exec;
            let channel = hw.find_channel(context);
            channel.map(|i| hw.room_for(i, &(*job).counts())) == Some(Room::Later)
        }
}

unsafe fn run(ctx: &mut WddmAdapterContext, job: *const PendingD3dSub) {
    unsafe { run_queued_job(ctx, job) };
    let (context, counted) = unsafe { ((*job).ch, (*job).waits) };
    if counted {
        let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
        ctx.roots.served(context);
    }
}

struct Order {
    adapter: *mut WddmAdapterContext,
    context: u32,
}

/// Starts the thread that makes the channel of `context`.
unsafe fn start(ctx: &mut WddmAdapterContext, context: u32) {
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Order>(), NVWIN_POOL_TAG) };
    let mut status = NtStatus::INSUFFICIENT_RESOURCES.raw();
    if !raw.is_null() {
        let adapter: *mut WddmAdapterContext = ctx;
        unsafe { raw.cast::<Order>().write(Order { adapter, context }) };
        status = unsafe { ended::spawn(adapter, open, raw) };
        if status < 0 {
            unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
        }
    }
    if status < 0 {
        klog::record(b"OpenErr", u64::from(context), status as u64, 0, 0);
        let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
        ctx.roots.opened(context, false);
    }
}

unsafe extern "system" fn open(order: Pvoid) {
    let Order { adapter, context } = unsafe { order.cast::<Order>().read() };
    unsafe { ExFreePoolWithTag(order, NVWIN_POOL_TAG) };
    {
        let ctx = unsafe { &mut *adapter };
        // DestroyContext takes this lock too, and forgets the root: no channel is made for a context that is gone.
        let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
        let root = {
            let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
            ctx.roots.root_to_open(context)
        };
        if let Some(root) = root {
            // A program begins to work: the clocks are up by the time the channel is there.
            unsafe { boost_clocks(adapter) };
            let began = crate::nt::qpc_us();
            let host = {
                let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
                ctx.roots.host_to_open(&root)
            };
            if let Some(host) = host {
                let open = unsafe { open_context(ctx, &host) };
                let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
                ctx.roots.opened(host.context, open);
            }
            let open = unsafe { open_context(ctx, &root) };
            // `Opened`: context, node, whether there is a channel, time in us.
            klog::record(
                b"Opened",
                u64::from(context),
                u64::from(root.node),
                u64::from(open),
                crate::nt::qpc_us().saturating_sub(began),
            );
            let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
            ctx.roots.opened(context, open);
        }
        ctx.shared.wake.wake();
    }
    unsafe { ended::leave(adapter) };
}
