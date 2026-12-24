//! Long kernels of CUDA leave a node when Windows wants it for another program, and go on later where they were.
//!
//! Windows asks for a node (`DxgkDdiPreemptCommand`) when a program there has worked for its share of the time and another one
//! waits. It resets the node when nobody answers for two seconds, and the programs on it lose their work. A kernel of CUDA can
//! take minutes, and the more than four programs that use the four nodes for CUDA were lost that way.
//!
//! The completion poller gives the running jobs a moment to end ([`nv_win_core::scheduler::leave`]). Then a thread has GSP-RM
//! take the programs of the node off the card, which stops a compute shader at any instruction, and the poller lets Windows
//! take back what has not ended. The packets come again with new fences ([`nv_win_core::scheduler::taken_back`]). The first one
//! of a program that the GPU still has to work for brings the program back.

use super::ended::on_a_thread;
use super::*;
use crate::hw_exec::{now_us, HwChannel};
use nv_win_core::rmapi::cuda::{index, COUNT};
use nv_win_core::scheduler::leave::{Stage, Step};
use nv_win_core::scheduler::taken_back::{Place, TakenBack};

/// The jobs that Windows has taken back, for each of the nodes for CUDA.
pub(super) type Lists = [TakenBack; COUNT];

/// `DXGK_SUBMITCOMMANDFLAGS::Resubmission`: Windows had taken this packet back.
pub(super) const RESUBMISSION: u32 = 1 << 7;

struct Order {
    adapter: *mut WddmAdapterContext,
    lane: usize,
    /// The request of Windows. Programs that come back have none.
    request: u32,
}

/// How often it happened since the last record in the log. Zero-valid.
#[derive(Default)]
pub(super) struct Counts {
    /// Programs that left the card and that came back: how many, longest time in us.
    off: [AtomicU32; 2],
    back: [AtomicU32; 2],
    /// Packets that Windows took back, and those that came again while the GPU had them, or after their end.
    given: AtomicU32,
    again: [AtomicU32; 2],
    logged_us: AtomicU64,
}

impl Counts {
    fn note(counter: &[AtomicU32; 2], programs: u32, began_us: u64) {
        let took = now_us().saturating_sub(began_us) as u32;
        counter[0].fetch_add(programs, Ordering::Relaxed);
        counter[1].fetch_max(took, Ordering::Relaxed);
    }

    /// Writes it into the log every two seconds.
    pub fn log(&self, now_us: u64) {
        if now_us.saturating_sub(self.logged_us.load(Ordering::Relaxed)) < 2_000_000 {
            return;
        }
        self.logged_us.store(now_us, Ordering::Relaxed);
        let take = |counter: &AtomicU32| u64::from(counter.swap(0, Ordering::Relaxed));
        let pair = |c: &[AtomicU32; 2]| take(&c[0]) << 32 | take(&c[1]);
        let (off, back, again) = (pair(&self.off), pair(&self.back), pair(&self.again));
        if off | back | again != 0 {
            // `StatP`: programs that left the card << 32 | longest time in us, the same for those that came back, packets that
            // Windows took back, those that came again while the GPU had them << 32 | after their end.
            klog::record(b"StatP", off, back, take(&self.given), again);
        }
    }
}

/// The list of a lane, when it is that of a node for CUDA.
pub(super) fn list(lists: &mut Lists, lane: usize) -> Option<&mut TakenBack> {
    let node = index((lane / 8) as u32).filter(|_| lane.is_multiple_of(8))?;
    lists.get_mut(node)
}

pub(super) fn place(ch: &HwChannel) -> Place {
    Place::from_word(ch.place.load(Ordering::Acquire))
}

fn move_to(ch: &HwChannel, from: Place, to: Place) -> bool {
    ch.place
        .compare_exchange(from as u32, to as u32, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Goes on with request number `request` of Windows for the node of `lane`.
///
/// # Safety
/// The completion poller only.
#[inline(never)]
pub(super) unsafe fn go_on(adapter: *mut WddmAdapterContext, lane: usize, request: u32) {
    let ctx = unsafe { &mut *adapter };
    let Some(room) = list(&mut ctx.taken, lane).map(|taken| taken.room()) else {
        return;
    };
    let leave = &ctx.lanes[lane].leave;
    let can_leave = || unsafe { can_leave(adapter, lane, room) };
    match leave.next(request, now_us(), can_leave) {
        Step::Wait => {}
        Step::TakeOff => {
            leave.ask(request);
            if !unsafe { start(adapter, off, lane, request) } {
                leave.end(request, Stage::Refused);
            }
        }
        Step::GiveBack => {
            let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
            let Some(taken) = list(&mut ctx.taken, lane) else {
                return;
            };
            let mut packets = 0;
            let all = ctx.tracking[lane].take_back(|record| {
                taken.put(record);
                packets += 1;
            });
            if all {
                let lane = &ctx.lanes[lane];
                let completed = lane.completed.load(Ordering::Acquire);
                lane.submitted.store(completed, Ordering::Release);
                lane.tracked.store(false, Ordering::Release);
                ctx.switches.given.fetch_add(packets, Ordering::Relaxed);
            }
        }
    }
}

/// Whether every program that works on the node can be stopped at any instruction, and `room` is enough for its jobs.
unsafe fn can_leave(adapter: *mut WddmAdapterContext, lane: usize, room: usize) -> bool {
    let ctx = unsafe { &*adapter };
    let Some(_owner) = GspLockGuard::try_acquire(&ctx.exec_lock) else {
        return false;
    };
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return false;
    };
    let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
    let records = &ctx.tracking[lane];
    let stops = |r: &scheduler::SubmissionRecord| {
        let channel = hw.find_channel(r.context).map(|i| &hw.channels[i]);
        r.mark != 0
            && r.eligible()
            && !r.withdrawn
            && (r.finished
                || channel.is_some_and(|ch| ch.interruptible && ch.chan_handle == r.channel))
    };
    records.open().count() <= room && records.open().all(stops)
}

/// Starts the thread that brings back the programs that have work again, unless it is there.
///
/// Who comes back is decided here, by the one that reports the ends of jobs: from this moment on a program counts as running.
///
/// # Safety
/// The completion poller only.
#[inline(never)]
pub(super) unsafe fn bring_back(adapter: *mut WddmAdapterContext) {
    let ctx = unsafe { &*adapter };
    let Some(_owner) = GspLockGuard::try_acquire(&ctx.exec_lock) else {
        return;
    };
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return;
    };
    let mut some = false;
    for ch in hw.slots().iter().filter(|ch| ch.in_use) {
        some |= match place(ch) {
            Place::OnCard => false,
            Place::ComesBack => true,
            Place::Off => unsafe { has_work(ctx, ch) },
        };
    }
    if some
        && ctx.returning.swap(1, Ordering::AcqRel) == 0
        && !unsafe { start(adapter, back, 0, 0) }
    {
        ctx.returning.store(0, Ordering::Release);
    }
}

/// Windows has given a program that is off the card work again, and nobody else gets its node now. True: it comes back.
unsafe fn has_work(ctx: &WddmAdapterContext, ch: &HwChannel) -> bool {
    let engine = ch.engine_ordinal.load(Ordering::Acquire);
    let Some(i) = gp_lane(ch.node_ordinal, engine) else {
        return false;
    };
    let lane = &ctx.lanes[i];
    let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
    let request = lane.preemption.ready(Observation::Synchronized);
    !request.is_some_and(|request| lane.leave.holds(request))
        && ctx.tracking[i]
            .open()
            .any(|r| r.context == ch.context_handle && r.is_running())
        && move_to(ch, Place::Off, Place::ComesBack)
}

unsafe fn start(
    adapter: *mut WddmAdapterContext,
    work: unsafe extern "system" fn(Pvoid),
    lane: usize,
    request: u32,
) -> bool {
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Order>(), NVWIN_POOL_TAG) };
    if raw.is_null() {
        return false;
    }
    let order = Order {
        adapter,
        lane,
        request,
    };
    unsafe { raw.cast::<Order>().write(order) };
    let started = unsafe { on_a_thread(adapter, work, raw) };
    if !started {
        unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
    }
    started
}

/// Takes the programs that work on a node off the card.
unsafe extern "system" fn off(order: Pvoid) {
    let Order {
        adapter,
        lane,
        request,
    } = unsafe { order.cast::<Order>().read() };
    unsafe { ExFreePoolWithTag(order, NVWIN_POOL_TAG) };
    {
        let ctx = unsafe { &mut *adapter };
        // The channels stay: whoever frees one needs this lock.
        let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
        let began = now_us();
        let (mut programs, mut refused) = (0, 0);
        let mut stage = Stage::Refused;
        let session = unsafe { ctx.gsp_session.as_mut() };
        if let (Some(hw), Some(gsp)) = (unsafe { ctx.hw_exec.as_ref() }, session) {
            stage = Stage::Off;
            let of_node = |ch: &&HwChannel| ch.in_use && ch.node_ordinal as usize == lane / 8;
            for ch in hw.slots().iter().filter(of_node) {
                // Nobody has brought it back yet, or it has nothing to do.
                if move_to(ch, Place::ComesBack, Place::Off)
                    || place(ch) == Place::Off
                    || ch.submitted_fence.load(Ordering::Acquire)
                        == ch.notified_fence.load(Ordering::Acquire)
                {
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
        ctx.lanes[lane].leave.end(request, stage);
        Counts::note(&ctx.switches.off, programs, began);
        if refused != 0 {
            // `Stays`: context that GSP-RM did not take off, node, how many programs it took off before, time in us.
            klog::record(
                b"Stays",
                u64::from(refused),
                (lane / 8) as u64,
                u64::from(programs),
                now_us().saturating_sub(began),
            );
        }
        ctx.poller.wake();
    }
    // Nothing after this but the return: see `ended`.
    unsafe { (*adapter).stops.fetch_sub(1, Ordering::AcqRel) };
}

/// Lets the programs that come back go on where they were.
unsafe extern "system" fn back(order: Pvoid) {
    let Order { adapter, .. } = unsafe { order.cast::<Order>().read() };
    unsafe { ExFreePoolWithTag(order, NVWIN_POOL_TAG) };
    {
        let ctx = unsafe { &mut *adapter };
        let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
        let session = unsafe { ctx.gsp_session.as_mut() };
        if let (Some(hw), Some(gsp)) = (unsafe { ctx.hw_exec.as_ref() }, session) {
            let comes = |ch: &&HwChannel| ch.in_use && place(ch) == Place::ComesBack;
            for ch in hw.slots().iter().filter(comes) {
                let began = now_us();
                if !ch.switch(gsp, &mut ctx.bar0_map, true) {
                    // `NotBack`: context, node. The poller takes it for dead, and its job fails.
                    klog::record(
                        b"NotBack",
                        u64::from(ch.context_handle),
                        u64::from(ch.node_ordinal),
                        0,
                        0,
                    );
                    ch.stopping.store(STOP_DONE, Ordering::Release);
                }
                // It has stood still for a good reason.
                ch.pending_since_us.store(now_us(), Ordering::Release);
                ch.place.store(Place::OnCard as u32, Ordering::Release);
                Counts::note(&ctx.switches.back, 1, began);
            }
        }
        ctx.returning.store(0, Ordering::Release);
        ctx.poller.wake();
    }
    unsafe { (*adapter).stops.fetch_sub(1, Ordering::AcqRel) };
}

/// Windows sends a packet again, with a new fence. True: the GPU has it, or had it, and nothing is handed over a second time.
///
/// IRQL <= DISPATCH_LEVEL.
#[inline(never)]
pub(super) fn comes_again(
    ctx: &mut WddmAdapterContext,
    lane: usize,
    context: u32,
    fence: u32,
    mark: u64,
) -> bool {
    let Some(taken) = list(&mut ctx.taken, lane) else {
        return false;
    };
    let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
    let records = &mut ctx.tracking[lane];
    if records.full() {
        return false;
    }
    let Some(mut record) = taken.take(context, mark) else {
        return false;
    };
    let ended = usize::from(record.finished);
    record.sequence = reserve_gp_sequence(&mut ctx.gp_sequences, lane).unwrap_or(0);
    record.fence = fence;
    record.issue_ticks = scheduler_ticks();
    queue_record(&ctx.lanes[lane], records, record);
    mark_lane_active(&ctx.lane_mask_used, &ctx.active_lanes_mask, lane);
    let _ = ctx.wddm_state.submit_command(context, fence, true);
    ctx.switches.again[ended].fetch_add(1, Ordering::Relaxed);
    true
}
