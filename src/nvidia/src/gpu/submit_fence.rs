//! When a WDDM submission fence may be reported to `dxgkrnl`. Pure logic: the kernel driver keeps
//! the per-node atomics (submitted, returned and notified fences, packet queues, pending
//! preemptions) and asks these functions what to do with them.
//!
//! Background: `dxgkrnl` puts a DMA packet on a node's hardware queue only after
//! `DxgkDdiSubmitCommand*` returns. A `DMA_COMPLETED` interrupt that names a fence above the queue
//! (raised from inside the submit DDI, or by the completion poller while the DDI has not returned
//! yet) or a `DMA_PREEMPTED` reported while earlier packets are still running ends in
//! `BUGCHECK 0x119` (`VIDEO_SCHEDULER_INTERNAL_ERROR`) Arg1 = 1.
//!
//! Fence ids are 32-bit and wrap: `a` is "after" `b` when `a - b` (mod 2^32) is in `1..2^31`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Grace period (us) after the submit DDI returned before its own fence may be reported.
pub const RETURNED_GRACE_US: u64 = 50;
/// A preemption waiting for in-flight work is reported anyway after this long (us), rather than
/// letting the TDR timer fire.
pub const PREEMPT_MAX_WAIT_US: u64 = 500_000;

/// Largest granted clock tick (100 ns units, 1 ms) at which the completion poller sleeps one tick
/// instead of spinning while work is in flight.
pub const POLLER_FINE_TICK_MAX_100NS: u32 = 10_000;

/// True when the clock tick granted by `ExSetTimerResolution` (100 ns units, 0 = not granted) is
/// fine enough for the poller to sleep instead of spin. Spinning keeps one CPU core busy (the spin
/// deadline only advances once per tick); a sleep costs at most one tick of completion latency,
/// which is only acceptable at 1 ms or less, not at the default 15.6 ms.
#[inline]
pub fn poller_can_sleep(granted_tick_100ns: u32) -> bool {
    granted_tick_100ns != 0 && granted_tick_100ns <= POLLER_FINE_TICK_MAX_100NS
}

/// True when fence `a` comes after fence `b` (wrap-around aware). Equal fences are not "after".
#[inline]
pub fn fence_after(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < 0x8000_0000
}

/// New value for a per-node "highest fence" watermark when `fence` is observed, or `None` when
/// the watermark must stay (it is already at or after `fence`). 0 means "nothing recorded yet".
#[inline]
pub fn raise_watermark(current: u32, fence: u32) -> Option<u32> {
    if current == 0 || fence_after(fence, current) {
        Some(fence)
    } else {
        None
    }
}

/// True while the node has submitted work that has not been reported complete.
#[inline]
pub fn work_in_flight(last_submitted: u32, last_notified: u32) -> bool {
    last_submitted != 0 && fence_after(last_submitted, last_notified)
}

/// Highest fence `<= fence` that may be reported as completed right now, or 0 if none.
///
/// `returned` is the highest fence whose submit DDI has returned (0 = none yet) and `returned_us`
/// when that happened. The returned fence itself becomes reportable `RETURNED_GRACE_US` later;
/// until then only the fences before it are.
#[inline]
pub fn reportable_fence(returned: u32, returned_us: u64, now_us: u64, fence: u32) -> u32 {
    if returned == 0 {
        return 0;
    }
    let limit = if now_us.saturating_sub(returned_us) >= RETURNED_GRACE_US {
        returned
    } else {
        returned.wrapping_sub(1)
    };
    if fence_after(fence, limit) {
        limit
    } else {
        fence
    }
}

/// Packets one node can have between its submit DDI and its completion report.
pub const NODE_FIFO_LEN: usize = 256;
const SLOT_WAITING: u32 = 0;
const SLOT_ON_GPU: u32 = 1;
const SLOT_DONE: u32 = 2;
/// The GPU gave up on this packet: it is reported with its [`Fault`] and never as completed.
const SLOT_FAILED: u32 = 3;

struct FifoSlot {
    fence: AtomicU32,
    context: AtomicU32,
    engine: AtomicU32,
    state: AtomicU32,
    /// [`Fault`] of a failed packet.
    fault_address: AtomicU64,
    fault_code: AtomicU32,
}

/// Bit 31 of `FifoSlot::fault_code`: [`Fault::write`].
const FAULT_WRITE: u32 = 1 << 31;

/// Why the GPU gave up on a packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fault {
    /// GPU virtual address of a page fault, 0 for any other error.
    pub address: u64,
    /// The access that faulted was a write.
    pub write: bool,
    /// Error number of GSP-RM (its "Xid"), 0 when it reported none.
    pub code: u32,
}

/// What [`NodeFifo::drain`] takes from the front of a queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    pub fence: u32,
    pub engine: u32,
    /// Set for a packet that failed. `None`: this packet and all before it are done.
    pub fault: Option<Fault>,
}

/// Packets of one node in submission order.
///
/// Fence ids are per node, but a node serves the channels of many processes, and those finish in any
/// order. `DMA_COMPLETED` for a fence retires every older packet of the node as well, so a fence may be
/// reported only when all packets before it are done too: otherwise `dxgkrnl` frees or reuses memory
/// another channel is still working on.
///
/// `push` is called by the submit DDIs, `drain` by the completion poller only; the `mark_*` calls may come
/// from either.
pub struct NodeFifo {
    head: AtomicU32,
    tail: AtomicU32,
    slots: [FifoSlot; NODE_FIFO_LEN],
}

impl Default for NodeFifo {
    fn default() -> Self {
        Self::new()
    }
}

impl NodeFifo {
    pub const fn new() -> Self {
        Self {
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            slots: [const {
                FifoSlot {
                    fence: AtomicU32::new(0),
                    context: AtomicU32::new(0),
                    engine: AtomicU32::new(0),
                    state: AtomicU32::new(SLOT_WAITING),
                    fault_address: AtomicU64::new(0),
                    fault_code: AtomicU32::new(0),
                }
            }; NODE_FIFO_LEN],
        }
    }

    pub fn reset(&self) {
        self.head.store(0, Ordering::Release);
        self.tail.store(0, Ordering::Release);
    }

    pub fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
    }

    /// Adds a packet that is not on the GPU yet. False when the queue is full (the packet is not tracked).
    pub fn push(&self, fence: u32, context: u32, engine: u32) -> bool {
        let tail = self.tail.load(Ordering::Acquire);
        if tail.wrapping_sub(self.head.load(Ordering::Acquire)) as usize >= NODE_FIFO_LEN {
            return false;
        }
        let slot = &self.slots[tail as usize % NODE_FIFO_LEN];
        slot.fence.store(fence, Ordering::Relaxed);
        slot.context.store(context, Ordering::Relaxed);
        slot.engine.store(engine, Ordering::Relaxed);
        slot.state.store(SLOT_WAITING, Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    fn for_each(&self, mut f: impl FnMut(&FifoSlot)) {
        let tail = self.tail.load(Ordering::Acquire);
        let mut i = self.head.load(Ordering::Acquire);
        while i != tail {
            f(&self.slots[i as usize % NODE_FIFO_LEN]);
            i = i.wrapping_add(1);
        }
    }

    /// The packet is about to be handed to its channel.
    pub fn mark_on_gpu(&self, fence: u32) {
        self.for_each(|s| {
            if s.fence.load(Ordering::Relaxed) == fence {
                s.state.store(SLOT_ON_GPU, Ordering::Release);
            }
        });
    }

    /// Exactly this packet is done.
    pub fn mark_done(&self, fence: u32) {
        self.for_each(|s| {
            if s.fence.load(Ordering::Relaxed) == fence {
                s.state.store(SLOT_DONE, Ordering::Release);
            }
        });
    }

    /// The channel of `context` has finished everything it was given up to `fence`. Packets still waiting to
    /// be handed to it are not touched.
    pub fn mark_context_done_to(&self, context: u32, fence: u32) {
        self.for_each(|s| {
            if s.context.load(Ordering::Relaxed) == context
                && s.state.load(Ordering::Acquire) == SLOT_ON_GPU
                && !fence_after(s.fence.load(Ordering::Relaxed), fence)
            {
                s.state.store(SLOT_DONE, Ordering::Release);
            }
        });
    }

    /// The channel of `context` is dead: its oldest packet on the GPU failed with `fault`. Returns the fence of that
    /// packet. The later ones never run; the caller marks them done, for `dxgkrnl` stops the device anyway.
    pub fn fail_context(&self, context: u32, fault: Fault) -> Option<u32> {
        let mut failed = None;
        self.for_each(|s| {
            if failed.is_none()
                && s.context.load(Ordering::Relaxed) == context
                && s.state.load(Ordering::Acquire) == SLOT_ON_GPU
            {
                let write = if fault.write { FAULT_WRITE } else { 0 };
                s.fault_address.store(fault.address, Ordering::Relaxed);
                s.fault_code
                    .store((fault.code & !FAULT_WRITE) | write, Ordering::Relaxed);
                s.state.store(SLOT_FAILED, Ordering::Release);
                failed = Some(s.fence.load(Ordering::Relaxed));
            }
        });
        failed
    }

    /// The context is gone: none of its packets will run any more.
    pub fn mark_context_gone(&self, context: u32) {
        self.for_each(|s| {
            if s.context.load(Ordering::Relaxed) == context {
                s.state.store(SLOT_DONE, Ordering::Release);
            }
        });
    }

    /// Removes the finished packets at the front and returns what to report, if anything. A failed packet comes alone,
    /// after the ones before it. Packets at or before `last_notified` (already reported, or aborted by a reset) are
    /// dropped silently; nothing after `limit` (0 = nothing) is removed, see [`reportable_fence`].
    pub fn drain(&self, last_notified: u32, limit: u32) -> Option<Finished> {
        let mut report = None;
        let tail = self.tail.load(Ordering::Acquire);
        let mut head = self.head.load(Ordering::Acquire);
        while head != tail {
            let s = &self.slots[head as usize % NODE_FIFO_LEN];
            let fence = s.fence.load(Ordering::Relaxed);
            if fence_after(fence, last_notified) {
                let state = s.state.load(Ordering::Acquire);
                let finished = matches!(state, SLOT_DONE | SLOT_FAILED);
                if !finished || limit == 0 || fence_after(fence, limit) {
                    break;
                }
                let engine = s.engine.load(Ordering::Relaxed);
                if state == SLOT_FAILED {
                    if report.is_some() {
                        break;
                    }
                    let code = s.fault_code.load(Ordering::Relaxed);
                    self.head.store(head.wrapping_add(1), Ordering::Release);
                    return Some(Finished {
                        fence,
                        engine,
                        fault: Some(Fault {
                            address: s.fault_address.load(Ordering::Relaxed),
                            write: code & FAULT_WRITE != 0,
                            code: code & !FAULT_WRITE,
                        }),
                    });
                }
                report = Some(Finished {
                    fence,
                    engine,
                    fault: None,
                });
            }
            head = head.wrapping_add(1);
        }
        self.head.store(head, Ordering::Release);
        report
    }

    /// The oldest packet: (fence, context, state: 0 waiting, 1 on the GPU, 2 done, 3 failed).
    pub fn front(&self) -> Option<(u32, u32, u32)> {
        if self.is_empty() {
            return None;
        }
        let s = &self.slots[self.head.load(Ordering::Acquire) as usize % NODE_FIFO_LEN];
        Some((
            s.fence.load(Ordering::Relaxed),
            s.context.load(Ordering::Relaxed),
            s.state.load(Ordering::Acquire),
        ))
    }

    /// A finished packet behind an unfinished one: (unfinished head fence, finished fence).
    pub fn held_back(&self) -> Option<(u32, u32)> {
        let (mut first, mut held) = (None, None);
        self.for_each(|s| {
            let fence = s.fence.load(Ordering::Relaxed);
            let done = s.state.load(Ordering::Acquire) == SLOT_DONE;
            match first {
                None if !done => first = Some(fence),
                Some(f) if done && held.is_none() => held = Some((f, fence)),
                _ => {}
            }
        });
        held
    }
}

/// What to do with a preemption request that `DxgkDdiPreemptCommand` left pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingPreemption {
    /// No preemption pending.
    Nothing,
    /// The node still has work in flight: poll again.
    Wait,
    /// Report `DMA_PREEMPTED` now; `timed_out` when the work did not drain within
    /// `PREEMPT_MAX_WAIT_US`.
    Report { timed_out: bool },
}

/// Decides on a pending preemption (`preempt_fence` 0 = none, requested at `requested_us`).
pub fn pending_preemption(
    preempt_fence: u32,
    requested_us: u64,
    in_flight: bool,
    now_us: u64,
) -> PendingPreemption {
    if preempt_fence == 0 {
        return PendingPreemption::Nothing;
    }
    let timed_out = now_us.saturating_sub(requested_us) >= PREEMPT_MAX_WAIT_US;
    if in_flight && !timed_out {
        return PendingPreemption::Wait;
    }
    PendingPreemption::Report { timed_out }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The poller sleeps one tick instead of spinning, but only when the granted tick is fine.
    #[test]
    fn poller_sleeps_only_with_a_fine_clock_tick() {
        assert!(poller_can_sleep(5_000)); // 0.5 ms, what the poller requests
        assert!(poller_can_sleep(POLLER_FINE_TICK_MAX_100NS)); // 1 ms
        assert!(!poller_can_sleep(POLLER_FINE_TICK_MAX_100NS + 1));
        assert!(!poller_can_sleep(156_250)); // default 15.625 ms tick
        assert!(!poller_can_sleep(0)); // not granted
    }

    #[test]
    fn fence_order_wraps_around() {
        assert!(fence_after(2, 1));
        assert!(!fence_after(1, 2));
        assert!(!fence_after(7, 7));
        assert!(fence_after(0, u32::MAX));
        assert!(fence_after(3, 0xFFFF_FFF0));
        assert!(!fence_after(0xFFFF_FFF0, 3));
        // Half the range apart is never "after".
        assert!(!fence_after(0x8000_0000, 0));
    }

    #[test]
    fn watermark_only_moves_forward() {
        assert_eq!(raise_watermark(0, 5), Some(5));
        assert_eq!(raise_watermark(5, 6), Some(6));
        assert_eq!(raise_watermark(6, 5), None);
        assert_eq!(raise_watermark(6, 6), None);
        assert_eq!(raise_watermark(u32::MAX, 1), Some(1));
    }

    #[test]
    fn work_in_flight_follows_submitted_and_notified() {
        assert!(!work_in_flight(0, 0));
        assert!(work_in_flight(10, 9));
        assert!(!work_in_flight(10, 10));
        assert!(work_in_flight(1, u32::MAX));
    }

    /// The fix in `dbb2c4d`: the poller saw the GPU semaphore at 0x33 while the submit DDI for
    /// 0x33 had not returned (watermark 0x32). Reporting 0x33 caused BUGCHECK 0x119 Arg1 = 1.
    #[test]
    fn never_reports_a_fence_whose_submit_has_not_returned() {
        let now = 1_000_000;
        assert_eq!(reportable_fence(0x32, now - 1_000, now, 0x33), 0x32);
        assert_eq!(reportable_fence(0x32, now - 1_000, now, 0x31), 0x31);
        // Nothing returned yet: nothing reportable.
        assert_eq!(reportable_fence(0, 0, now, 0x33), 0);
    }

    #[test]
    fn returned_fence_is_reportable_after_the_grace_period() {
        let t = 1_000_000;
        assert_eq!(reportable_fence(0x33, t, t, 0x33), 0x32);
        assert_eq!(
            reportable_fence(0x33, t, t + RETURNED_GRACE_US - 1, 0x33),
            0x32
        );
        assert_eq!(reportable_fence(0x33, t, t + RETURNED_GRACE_US, 0x33), 0x33);
        // Across the wrap: fence 0 just returned, so only u32::MAX is reportable yet.
        assert_eq!(reportable_fence(0, t, t, 0), 0);
        assert_eq!(reportable_fence(1, t, t, 1), 0);
        assert_eq!(reportable_fence(1, t, t, u32::MAX), u32::MAX);
    }

    /// The fix in `50b7d40`: a paging fence completed inside `DxgkDdiSubmitCommand` must wait
    /// until the DDI has returned instead of being reported from inside it.
    /// The fix in `4e4d50d`: `DMA_PREEMPTED` reported while earlier packets were still running
    /// caused BUGCHECK 0x119 Arg1 = 1 (Arg2 = reported fence, Arg3 = dxgkrnl's queue head).
    #[test]
    fn preemption_waits_for_in_flight_work() {
        let t = 2_000_000;
        assert_eq!(
            pending_preemption(0, t, true, t),
            PendingPreemption::Nothing
        );
        assert_eq!(pending_preemption(7, t, true, t), PendingPreemption::Wait);
        assert_eq!(
            pending_preemption(7, t, true, t + PREEMPT_MAX_WAIT_US - 1),
            PendingPreemption::Wait
        );
        assert_eq!(
            pending_preemption(7, t, false, t + 10),
            PendingPreemption::Report { timed_out: false }
        );
    }

    #[test]
    fn preemption_is_reported_anyway_after_the_maximum_wait() {
        let t = 2_000_000;
        assert_eq!(
            pending_preemption(7, t, true, t + PREEMPT_MAX_WAIT_US),
            PendingPreemption::Report { timed_out: true }
        );
    }

    fn done(fence: u32, engine: u32) -> Option<Finished> {
        Some(Finished {
            fence,
            engine,
            fault: None,
        })
    }

    /// A failed packet is reported by itself, after the ones before it and before the ones behind it.
    #[test]
    fn fifo_reports_a_failed_packet_alone() {
        let q = NodeFifo::new();
        for (fence, context) in [(1, 0xB), (2, 0xA), (3, 0xA), (4, 0xB)] {
            assert!(q.push(fence, context, 0));
            q.mark_on_gpu(fence);
        }
        let fault = Fault {
            address: 0x7_0000_0000,
            write: true,
            code: 31,
        };
        assert_eq!(q.fail_context(0xC, fault), None);
        assert_eq!(q.fail_context(0xA, fault), Some(2));
        q.mark_context_done_to(0xA, 3);
        // Another context's older packet is still running.
        assert_eq!(q.drain(0, 4), None);
        q.mark_context_done_to(0xB, 4);
        assert_eq!(q.drain(0, 4), done(1, 0));
        assert_eq!(
            q.drain(1, 4),
            Some(Finished {
                fence: 2,
                engine: 0,
                fault: Some(fault),
            })
        );
        assert_eq!(q.drain(2, 4), done(4, 0));
        assert!(q.is_empty());
    }

    /// Two processes on one node: the younger packet finishes first and must wait for the older one.
    #[test]
    fn fifo_holds_back_out_of_order_completions() {
        let q = NodeFifo::new();
        assert!(q.push(10, 0xA, 0) && q.push(11, 0xB, 1));
        q.mark_on_gpu(10);
        q.mark_on_gpu(11);
        q.mark_context_done_to(0xB, 11);
        assert_eq!(q.drain(9, 11), None);
        assert_eq!(q.held_back(), Some((10, 11)));
        q.mark_context_done_to(0xA, 10);
        assert_eq!(q.held_back(), None);
        assert_eq!(q.drain(9, 11), done(11, 1));
        assert!(q.is_empty());
    }

    /// A channel's progress says nothing about packets it has not been given yet.
    #[test]
    fn fifo_keeps_waiting_packets() {
        let q = NodeFifo::new();
        assert_eq!(q.front(), None);
        assert!(q.push(1, 0xA, 0) && q.push(2, 0xA, 0));
        q.mark_on_gpu(1);
        assert_eq!(q.front(), Some((1, 0xA, 1)));
        q.mark_context_done_to(0xA, 2);
        assert_eq!(q.drain(0, 2), done(1, 0));
        assert_eq!(q.drain(1, 2), None);
        q.mark_context_gone(0xA);
        assert_eq!(q.drain(1, 2), done(2, 0));
    }

    /// Nothing above the returned-DDI limit is reported; fences a reset already covered are dropped silently.
    #[test]
    fn fifo_respects_limit_and_resets() {
        let q = NodeFifo::new();
        for f in 5..9 {
            assert!(q.push(f, 0xA, 0));
            q.mark_done(f);
        }
        assert_eq!(q.drain(4, 0), None);
        assert_eq!(q.drain(4, 6), done(6, 0));
        assert_eq!(q.drain(8, 8), None);
        assert!(q.is_empty());
    }

    #[test]
    fn fifo_full_and_wrap() {
        let q = NodeFifo::new();
        let start = u32::MAX - 100;
        for round in 0..3u32 {
            let base = start.wrapping_add(round * NODE_FIFO_LEN as u32);
            for i in 0..NODE_FIFO_LEN as u32 {
                assert!(q.push(base.wrapping_add(i), 1, 0));
            }
            assert!(!q.push(7, 1, 0));
            for i in 0..NODE_FIFO_LEN as u32 {
                q.mark_done(base.wrapping_add(i));
            }
            let mut last = base.wrapping_sub(1);
            let end = base.wrapping_add(NODE_FIFO_LEN as u32 - 1);
            while let Some(f) = q.drain(last, if end == 0 { 1 } else { end }) {
                last = f.fence;
            }
            assert_eq!(last, end);
            assert!(q.is_empty());
        }
    }
}
