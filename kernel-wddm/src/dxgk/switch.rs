//! Long kernels of CUDA leave a node when Windows wants it for another program, and go on later where they were.
//!
//! Windows asks for a node (`DxgkDdiPreemptCommand`) when a program there has worked for its share of the time and another one
//! waits. It resets the node when nobody answers for two seconds, and the programs on it lose their work. A kernel of CUDA can
//! take minutes, and the more than four programs that use the four nodes for CUDA were lost that way.
//!
//! The completion poller gives the running jobs a moment to end. Then a thread has GSP-RM take the programs of the node off the
//! card, which stops a compute shader at any instruction, and the poller notes what has ended, lets Windows take back the rest
//! and answers. The packets come again with new fences ([`nv_win_core::gpu::taken_back`]). The first one of a program that the
//! GPU still has brings the program back.

use super::ended::{leave, spawn};
use super::*;
use crate::hw_exec::HwChannel;
use nv_win_core::gpu::submit_fence::{Again, Stage};
use nv_win_core::gpu::taken_back::Place;

struct Order {
    adapter: *mut WddmAdapterContext,
    node: u32,
    /// The request of Windows, 0 when programs come back.
    request: u32,
}

pub(super) fn place(ch: &HwChannel) -> Place {
    Place::from_word(ch.place.load(Ordering::Acquire))
}

fn move_to(ch: &HwChannel, from: Place, to: Place) -> bool {
    ch.place
        .compare_exchange(from as u32, to as u32, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

fn of_node(hw: &HwExecManager, node: u32) -> impl Iterator<Item = &HwChannel> {
    let slots = hw.slots().iter();
    slots.filter(move |ch| ch.in_use && ch.node_ordinal == node)
}

/// It is on the card, and the end of one of its jobs has not been seen.
fn at_work(ch: &HwChannel) -> bool {
    place(ch) == Place::OnCard && ch.has_open_jobs()
}

/// Whether every program that works on this node can be stopped at any instruction, and the driver can remember its jobs.
pub(super) fn can_leave(ctx: &WddmAdapterContext, node: usize) -> bool {
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return false;
    };
    cuda_nodes::may_take_hours(node as u32)
        && ctx.nodes.fifo[node].can_take_back()
        && of_node(hw, node as u32).all(|ch| ch.preempt_va != 0 || !at_work(ch))
}

/// Starts the thread that takes the programs of a node off the card, for request number `request` of Windows.
///
/// # Safety
/// The completion poller only.
pub(super) unsafe fn take_off(ctx: &mut WddmAdapterContext, node: usize, request: u32) {
    ctx.nodes.preemptions[node].go_on(request, Stage::Open, Stage::Asked);
    if !unsafe { start(ctx, off, node as u32, request) } {
        ctx.nodes.preemptions[node].go_on(request, Stage::Asked, Stage::Refused);
    }
}

/// Starts the thread that brings back the programs that have work again, unless there is one.
///
/// Who comes back is decided here, by the one that reports the ends of jobs: from this moment on a program counts as running.
///
/// # Safety
/// The completion poller only.
pub(super) unsafe fn bring_back(ctx: &mut WddmAdapterContext) {
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return;
    };
    let mut some = false;
    for ch in hw.slots().iter().filter(|ch| ch.in_use) {
        some |= match place(ch) {
            Place::OnCard => false,
            Place::ComesBack => true,
            Place::Off => has_work(ctx, ch) && move_to(ch, Place::Off, Place::ComesBack),
        };
    }
    if some && ctx.returning.swap(1, Ordering::AcqRel) == 0 && !unsafe { start(ctx, back, 0, 0) } {
        ctx.returning.store(0, Ordering::Release);
    }
}

/// Windows has given a program that is off the card work again, and nobody else gets its node now.
fn has_work(ctx: &WddmAdapterContext, ch: &HwChannel) -> bool {
    let node = ch.node_ordinal as usize;
    let (Some(fifo), Some(request)) = (ctx.nodes.fifo.get(node), ctx.nodes.preemptions.get(node))
    else {
        return false;
    };
    !request.holds_programs() && fifo.works_for(ch.context_handle)
}

unsafe fn start(
    ctx: &mut WddmAdapterContext,
    work: unsafe extern "system" fn(Pvoid),
    node: u32,
    request: u32,
) -> bool {
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Order>(), NVWIN_POOL_TAG) };
    if raw.is_null() {
        return false;
    }
    let order = Order {
        adapter: ctx,
        node,
        request,
    };
    unsafe { raw.cast::<Order>().write(order) };
    let started = unsafe { spawn(ctx, work, raw) } >= 0;
    if !started {
        unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
    }
    started
}

unsafe extern "system" fn off(order: Pvoid) {
    let Order {
        adapter,
        node,
        request,
    } = unsafe { order.cast::<Order>().read() };
    unsafe { ExFreePoolWithTag(order, NVWIN_POOL_TAG) };
    {
        let ctx = unsafe { &mut *adapter };
        // The channels stay: whoever frees one needs this lock.
        let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
        let began = crate::nt::qpc_us();
        let (mut programs, mut refused) = (0, 0);
        let mut stage = Stage::Refused;
        let session = unsafe { ctx.gsp_session.as_mut() };
        if let (Some(hw), Some(gsp)) = (unsafe { ctx.hw_exec.as_ref() }, session) {
            stage = Stage::Off;
            for ch in of_node(hw, node) {
                // Nobody has brought it back yet, or it has nothing to do.
                if move_to(ch, Place::ComesBack, Place::Off) || !at_work(ch) {
                    continue;
                }
                if !ch.switch(gsp, &mut ctx.bar0_map, false) {
                    // Windows gets the node when the jobs have ended. The poller brings back the others.
                    let _ = ch.switch(gsp, &mut ctx.bar0_map, true);
                    refused = ch.context_handle;
                    stage = Stage::Refused;
                    break;
                }
                ch.place.store(Place::Off as u32, Ordering::Release);
                programs += 1;
            }
        }
        ctx.nodes.preemptions[node as usize].go_on(request, Stage::Asked, stage);
        let took = crate::nt::qpc_us().saturating_sub(began);
        ctx.stats.taken_off(took, programs);
        if refused != 0 {
            // `Stays`: context that GSP-RM did not take off, node, how many programs it took off before, time in us.
            klog::record(
                b"Stays",
                u64::from(refused),
                u64::from(node),
                u64::from(programs),
                took,
            );
        }
        ctx.shared.wake.wake();
    }
    unsafe { leave(adapter) };
}

unsafe extern "system" fn back(order: Pvoid) {
    let Order { adapter, .. } = unsafe { order.cast::<Order>().read() };
    unsafe { ExFreePoolWithTag(order, NVWIN_POOL_TAG) };
    {
        let ctx = unsafe { &mut *adapter };
        let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
        let session = unsafe { ctx.gsp_session.as_mut() };
        if let (Some(hw), Some(gsp)) = (unsafe { ctx.hw_exec.as_ref() }, session) {
            let comes = |ch: &&HwChannel| ch.in_use && place(ch) == Place::ComesBack;
            for ch in hw.slots().iter().filter(comes) {
                let began = crate::nt::qpc_us();
                if !ch.switch(gsp, &mut ctx.bar0_map, true) {
                    // `NotBack`: context, node. Its jobs fail.
                    klog::record(
                        b"NotBack",
                        u64::from(ch.context_handle),
                        u64::from(ch.node_ordinal),
                        0,
                        0,
                    );
                    ch.stopping
                        .store(crate::hw_exec::STOP_DONE, Ordering::Release);
                }
                ch.place.store(Place::OnCard as u32, Ordering::Release);
                ctx.stats
                    .brought_back(crate::nt::qpc_us().saturating_sub(began));
            }
        }
        ctx.returning.store(0, Ordering::Release);
        ctx.shared.wake.wake();
    }
    unsafe { leave(adapter) };
}

/// A packet came again of which the GPU has something.
pub(super) fn came_again(ctx: &WddmAdapterContext, again: Again) {
    ctx.stats.came_again(again == Again::Open);
    ctx.shared.wake.wake();
}

/// Whether the GPU works for this context, or may do so at any moment.
pub(super) fn on_card(ctx: &WddmAdapterContext, context: u32) -> bool {
    unsafe { ctx.hw_exec.as_ref() }.is_some_and(|hw| {
        let mut slots = hw.slots().iter();
        slots.any(|ch| ch.in_use && ch.context_handle == context && place(ch) != Place::Off)
    })
}

/// None of the programs of a node is on the card. Notes which of their jobs have ended, reports them, and gives the others back to
/// Windows, which is about to hear that it has the node.
///
/// # Safety
/// The completion poller only.
pub(super) unsafe fn give_back(ctx: &mut WddmAdapterContext, node: usize) {
    if let Some(hw) = unsafe { ctx.hw_exec.as_ref() } {
        for ch in hw.slots() {
            let sem_va = ch.sem_cpu_va.load(Ordering::Acquire);
            if ch.in_use && ch.node_ordinal as usize == node && sem_va != 0 {
                if let Some(done) = newly_ended(ch, sem_va) {
                    let now_us = crate::nt::qpc_us();
                    ctx.nodes.fifo[node].mark_context_done_to(ch.context_handle, done, now_us);
                }
            }
        }
    }
    while unsafe { report_next(ctx, node) } {}
    let n = ctx.nodes.give_back(node);
    ctx.stats.given_back(n);
}
