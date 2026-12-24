//! When a WDDM submission fence may be reported to `dxgkrnl`. Pure logic: the kernel driver keeps
//! the per-node atomics (submitted and notified fences, packet queues, pending preemptions) and
//! asks these functions what to do with them.
//!
//! Background: `dxgmms2` accepts a completion for every fence from the last completed one up to the
//! last submitted one, which it notes before it calls `DxgkDdiSubmitCommand*`. An older fence after a
//! newer one, or a `DMA_PREEMPTED` reported while earlier packets are still running, ends in
//! `BUGCHECK 0x119` (`VIDEO_SCHEDULER_INTERNAL_ERROR`) Arg1 = 1, with the reported fence and the last
//! completed one.
//!
//! Fence ids are 32-bit and wrap: `a` is "after" `b` when `a - b` (mod 2^32) is in `1..2^31`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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

/// Whether the semaphore of a channel without open jobs has to get a new value before the job with fence `next`: what stands there
/// would look like the end of that job. `last` is the fence of its last job, 0 when it had none.
///
/// The semaphore of a new channel is 0, and that is "after" every fence of the upper half of the range. A node gets there after
/// 2^31 jobs.
#[inline]
pub fn needs_new_start(last: u32, next: u32) -> bool {
    last == 0 || !fence_after(next, last)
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
    // Both are 0 at first. Later a fence of 0 is one like the others: it comes after 2^32 jobs.
    fence_after(last_submitted, last_notified)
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
    /// When the packet came in, went to its channel and was seen done (us).
    times: [AtomicU64; 3],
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
    /// See [`NodeFifo::take_times`].
    sums: [AtomicU64; 4],
    longest: [AtomicU64; 4],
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
                    times: [const { AtomicU64::new(0) }; 3],
                }
            }; NODE_FIFO_LEN],
            sums: [const { AtomicU64::new(0) }; 4],
            longest: [const { AtomicU64::new(0) }; 4],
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
    pub fn push(&self, fence: u32, context: u32, engine: u32, now_us: u64) -> bool {
        let tail = self.tail.load(Ordering::Acquire);
        if tail.wrapping_sub(self.head.load(Ordering::Acquire)) as usize >= NODE_FIFO_LEN {
            return false;
        }
        let slot = &self.slots[tail as usize % NODE_FIFO_LEN];
        slot.fence.store(fence, Ordering::Relaxed);
        slot.context.store(context, Ordering::Relaxed);
        slot.engine.store(engine, Ordering::Relaxed);
        slot.state.store(SLOT_WAITING, Ordering::Relaxed);
        slot.times[0].store(now_us, Ordering::Relaxed);
        slot.times[1].store(now_us, Ordering::Relaxed);
        slot.times[2].store(0, Ordering::Relaxed);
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
    pub fn mark_on_gpu(&self, fence: u32, now_us: u64) {
        self.for_each(|s| {
            if s.fence.load(Ordering::Relaxed) == fence {
                s.times[1].store(now_us, Ordering::Relaxed);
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
    pub fn mark_context_done_to(&self, context: u32, fence: u32, now_us: u64) {
        self.for_each(|s| {
            if s.context.load(Ordering::Relaxed) == context
                && s.state.load(Ordering::Acquire) == SLOT_ON_GPU
                && !fence_after(s.fence.load(Ordering::Relaxed), fence)
            {
                s.times[2].store(now_us, Ordering::Relaxed);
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

    /// This packet never reaches the GPU: no channel, or no room. It is reported as failed, so that its program notices.
    pub fn fail_packet(&self, fence: u32, fault: Fault) {
        self.for_each(|s| {
            if s.fence.load(Ordering::Relaxed) == fence
                && s.state.load(Ordering::Acquire) == SLOT_WAITING
            {
                let write = if fault.write { FAULT_WRITE } else { 0 };
                s.fault_address.store(fault.address, Ordering::Relaxed);
                s.fault_code
                    .store((fault.code & !FAULT_WRITE) | write, Ordering::Relaxed);
                s.state.store(SLOT_FAILED, Ordering::Release);
            }
        });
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
    /// dropped silently; nothing after `limit`, the last submitted packet, is removed.
    pub fn drain(&self, last_notified: u32, limit: u32, now_us: u64) -> Option<Finished> {
        let mut report = None;
        let tail = self.tail.load(Ordering::Acquire);
        let mut head = self.head.load(Ordering::Acquire);
        while head != tail {
            let s = &self.slots[head as usize % NODE_FIFO_LEN];
            let fence = s.fence.load(Ordering::Relaxed);
            if fence_after(fence, last_notified) {
                let state = s.state.load(Ordering::Acquire);
                let finished = matches!(state, SLOT_DONE | SLOT_FAILED);
                if !finished || fence_after(fence, limit) {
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
                self.account(s, now_us);
            }
            head = head.wrapping_add(1);
        }
        self.head.store(head, Ordering::Release);
        report
    }

    /// Adds the times of a packet that is reported now to the sums.
    fn account(&self, s: &FifoSlot, now_us: u64) {
        let t = [0, 1, 2].map(|i| s.times[i].load(Ordering::Relaxed));
        let done = if t[2] == 0 { t[1] } else { t[2] };
        let add = |i: usize, us: u64| {
            self.sums[i].fetch_add(us.min(1 << 20), Ordering::Relaxed);
            self.longest[i].fetch_max(us, Ordering::Relaxed);
        };
        add(0, 1);
        add(1, t[1].saturating_sub(t[0]));
        add(2, done.saturating_sub(t[1]));
        add(3, now_us.saturating_sub(done));
    }

    /// Since the last call: packets reported, and the sums of their times (us) from the submit DDI to the channel, on the
    /// GPU, and from its end to the report.
    pub fn take_times(&self) -> [u64; 4] {
        [0, 1, 2, 3].map(|i| self.sums[i].swap(0, Ordering::Relaxed))
    }

    /// The longest of each of these times since the last call.
    pub fn take_longest(&self) -> [u64; 4] {
        [0, 1, 2, 3].map(|i| self.longest[i].swap(0, Ordering::Relaxed))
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

/// Whether a preemption request that `DxgkDdiPreemptCommand` left pending may be reported now (`preempt_fence` 0 = no
/// request): only once the node has no work in flight, however long that takes.
///
/// `DMA_PREEMPTED` makes `dxgkrnl` take back every packet after the last completed one and submit it again, but a job on
/// the GPU does not stop for that. When the request was answered after 500 ms with a job still running, that job ran
/// twice, and the next preemption named a last completed fence `dxgkrnl` had taken back: `BUGCHECK 0x119`, Arg1 = 1 (two
/// CUDA programs on an RTX 4060, one with a kernel of 1.3 s). A job that never ends is a matter for the GPU watchdog.
pub fn preemption_done(preempt_fence: u32, in_flight: bool) -> bool {
    preempt_fence != 0 && !in_flight
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Work without a channel is reported, as failed, and in its turn; a packet that is already on the GPU is left alone.
    #[test]
    fn lost_work_is_an_error_for_its_program() {
        let q = NodeFifo::new();
        for fence in 1..=3 {
            assert!(q.push(fence, 7, 0, 0));
        }
        q.mark_on_gpu(1, 0);
        q.fail_packet(1, Fault::default());
        q.fail_packet(2, Fault::default());
        q.mark_done(3);
        assert_eq!(q.drain(0, 3, 0), None);
        q.mark_done(1);
        let fine = |fence| Finished {
            fence,
            engine: 0,
            fault: None,
        };
        assert_eq!(q.drain(0, 3, 0), Some(fine(1)));
        let failed = q.drain(1, 3, 0).unwrap();
        assert_eq!((failed.fence, failed.fault), (2, Some(Fault::default())));
        assert_eq!(q.drain(2, 3, 0), Some(fine(3)));
    }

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

    /// How the driver sees the end of a job: the semaphore is at its fence or after it.
    fn ended(semaphore: u32, fence: u32) -> bool {
        !fence_after(fence, semaphore)
    }

    #[test]
    fn a_job_does_not_look_ended_before_it_ran() {
        for next in [1, 2, 5000, 0x8000_0000, 0x8000_0001, 0xffff_ffff, 1] {
            for last in [0, 1, 4999, 0x7fff_fffe, 0x9000_0000, 0xffff_fff0] {
                if last == next {
                    continue;
                }
                let semaphore = if needs_new_start(last, next) {
                    next.wrapping_sub(1)
                } else {
                    last
                };
                assert!(!ended(semaphore, next), "{last:#x} {next:#x}");
                assert!(ended(next, next));
            }
        }
        // A new channel, and one that had no job for 2^31 others.
        assert!(ended(0, 0x8000_0001) && needs_new_start(0, 0x8000_0001));
        assert!(ended(7, 0x8000_0008) && needs_new_start(7, 0x8000_0008));
        assert!(!needs_new_start(4999, 5000));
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
        assert!(work_in_flight(0, u32::MAX));
    }

    #[test]
    fn preemption_waits_for_in_flight_work() {
        assert!(!preemption_done(0, false));
        assert!(!preemption_done(7, true));
        assert!(preemption_done(7, false));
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
            assert!(q.push(fence, context, 0, 0));
            q.mark_on_gpu(fence, 0);
        }
        let fault = Fault {
            address: 0x7_0000_0000,
            write: true,
            code: 31,
        };
        assert_eq!(q.fail_context(0xC, fault), None);
        assert_eq!(q.fail_context(0xA, fault), Some(2));
        q.mark_context_done_to(0xA, 3, 0);
        // Another context's older packet is still running.
        assert_eq!(q.drain(0, 4, 0), None);
        q.mark_context_done_to(0xB, 4, 0);
        assert_eq!(q.drain(0, 4, 0), done(1, 0));
        assert_eq!(
            q.drain(1, 4, 0),
            Some(Finished {
                fence: 2,
                engine: 0,
                fault: Some(fault),
            })
        );
        assert_eq!(q.drain(2, 4, 0), done(4, 0));
        assert!(q.is_empty());
    }

    /// Two processes on one node: the younger packet finishes first and must wait for the older one.
    #[test]
    fn fifo_holds_back_out_of_order_completions() {
        let q = NodeFifo::new();
        assert!(q.push(10, 0xA, 0, 0) && q.push(11, 0xB, 1, 0));
        q.mark_on_gpu(10, 0);
        q.mark_on_gpu(11, 0);
        q.mark_context_done_to(0xB, 11, 0);
        assert_eq!(q.drain(9, 11, 0), None);
        assert_eq!(q.held_back(), Some((10, 11)));
        q.mark_context_done_to(0xA, 10, 0);
        assert_eq!(q.held_back(), None);
        assert_eq!(q.drain(9, 11, 0), done(11, 1));
        assert!(q.is_empty());
    }

    /// A channel's progress says nothing about packets it has not been given yet.
    #[test]
    fn fifo_keeps_waiting_packets() {
        let q = NodeFifo::new();
        assert_eq!(q.front(), None);
        assert!(q.push(1, 0xA, 0, 0) && q.push(2, 0xA, 0, 0));
        q.mark_on_gpu(1, 0);
        assert_eq!(q.front(), Some((1, 0xA, 1)));
        q.mark_context_done_to(0xA, 2, 0);
        assert_eq!(q.drain(0, 2, 0), done(1, 0));
        assert_eq!(q.drain(1, 2, 0), None);
        q.mark_context_gone(0xA);
        assert_eq!(q.drain(1, 2, 0), done(2, 0));
    }

    /// Nothing above the returned-DDI limit is reported; fences a reset already covered are dropped silently.
    #[test]
    fn fifo_respects_limit_and_resets() {
        let q = NodeFifo::new();
        for f in 5..9 {
            assert!(q.push(f, 0xA, 0, 0));
            q.mark_done(f);
        }
        assert_eq!(q.drain(4, 0, 0), None);
        assert_eq!(q.drain(4, 6, 0), done(6, 0));
        assert_eq!(q.drain(8, 8, 0), None);
        assert!(q.is_empty());
    }

    /// After 2^32 jobs a node starts again at 0. The job with this fence was reported only when the next one came, and a
    /// program that waited for it did not send one.
    #[test]
    fn fifo_reports_fence_zero() {
        let q = NodeFifo::new();
        assert!(q.push(0, 0xA, 0, 0));
        assert_eq!(q.drain(u32::MAX, 0, 0), None);
        q.mark_done(0);
        assert_eq!(q.drain(u32::MAX, u32::MAX, 0), None);
        assert_eq!(q.drain(u32::MAX, 0, 0), done(0, 0));
    }

    #[test]
    fn fifo_full_and_wrap() {
        let q = NodeFifo::new();
        let start = u32::MAX - 100;
        for round in 0..3u32 {
            let base = start.wrapping_add(round * NODE_FIFO_LEN as u32);
            for i in 0..NODE_FIFO_LEN as u32 {
                assert!(q.push(base.wrapping_add(i), 1, 0, 0));
            }
            assert!(!q.push(7, 1, 0, 0));
            for i in 0..NODE_FIFO_LEN as u32 {
                q.mark_done(base.wrapping_add(i));
            }
            let mut last = base.wrapping_sub(1);
            let end = base.wrapping_add(NODE_FIFO_LEN as u32 - 1);
            while let Some(f) = q.drain(last, end, 0) {
                last = f.fence;
            }
            assert_eq!(last, end);
            assert!(q.is_empty());
        }
    }
}
