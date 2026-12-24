//! What the driver remembers about the nodes of a card: the packets that Windows has handed over, and what it was told about
//! them. Every card has its own, because several cards can share one driver file.

use super::{AtomicU32, AtomicU64, Ordering};
use crate::klog;
use nv_win_core::gpu::submit_fence::{self, raise_watermark, NodeFifo};

/// Entries of the per-node arrays.
pub(super) const NODES: usize = nv_win_core::rmapi::video::MAX_NODES as usize;

/// Zero-valid: nothing has happened yet.
pub(super) struct Nodes {
    /// The last fence that was reported.
    pub notified: [AtomicU32; NODES],
    /// The last fence that was handed over.
    pub submitted: [AtomicU32; NODES],
    /// Completions found inside `DxgkDdiSubmitCommand*` are not reported from there: the submit paths mark the packet done in
    /// the node's packet queue, and `hw_completion_poller` alone reports it, once every older packet of the node is done too.
    ///
    /// That may be while the DDI still runs. `dxgmms2` (10.0.26100.10270) writes the fence into the node's "last submitted"
    /// field and puts the packet on its hardware queue before it calls the DDI (`VidSchiSendToExecutionQueue`), and
    /// `VidSchiVerifyDriverReportedFenceId` accepts every fence from the last completed one up to that field. BUGCHECK
    /// 0x119 with Arg1 = 1 names the reported fence (Arg2) and the last completed one (Arg3): the crashes seen live with
    /// 0x2/0x3 and 0x32/0x33 were an older fence after a newer one, not a report that came too early.
    pub fifo: [NodeFifo; NODES],
    pub preemptions: [Preemption; NODES],
}

/// A preemption request that waits for the running jobs of its node.
pub(super) struct Preemption {
    /// 0 = there is none.
    pub fence: AtomicU32,
    pub engine: AtomicU32,
    pub since_us: AtomicU64,
}

impl Preemption {
    pub fn forget(&self) {
        self.fence.store(0, Ordering::Release);
        self.since_us.store(0, Ordering::Release);
    }
}

impl Nodes {
    /// For a new start of the card.
    pub fn reset(&self) {
        for fence in self.notified.iter().chain(&self.submitted) {
            fence.store(0, Ordering::Release);
        }
        for fifo in &self.fifo {
            fifo.reset();
        }
        self.forget_preemptions();
    }

    pub fn forget_preemptions(&self) {
        for preemption in &self.preemptions {
            preemption.forget();
        }
    }

    /// First step of a submit DDI: the packet joins its node's queue, not on the GPU yet.
    pub fn take(&self, fence_id: u32, context: u32, node_ordinal: u32, engine_ordinal: u32) {
        let node = node_ordinal as usize;
        let (Some(submitted), Some(fifo)) = (self.submitted.get(node), self.fifo.get(node)) else {
            return;
        };
        raise(submitted, fence_id);
        if fence_id != 0 && !fifo.push(fence_id, context, engine_ordinal, crate::nt::qpc_us()) {
            // Untracked: the next reported fence covers it, finished or not.
            klog::record(
                b"FenFull",
                u64::from(node_ordinal),
                u64::from(fence_id),
                u64::from(context),
                0,
            );
        }
    }

    /// Records the completion of exactly this packet; reported later by the poller.
    pub fn done(&self, fence_id: u32, node_ordinal: u32) {
        if let Some(fifo) = self.fifo.get(node_ordinal as usize) {
            fifo.mark_done(fence_id);
        }
    }

    /// This packet had work in it that never reaches the GPU. Its program loses the device instead of going on with results
    /// that nobody computed.
    pub fn lost(&self, fence_id: u32, node_ordinal: u32) {
        if let Some(fifo) = self.fifo.get(node_ordinal as usize) {
            fifo.fail_packet(fence_id, Default::default());
        }
    }

    pub fn busy(&self, node: usize) -> bool {
        submit_fence::work_in_flight(
            self.submitted[node].load(Ordering::Acquire),
            self.notified[node].load(Ordering::Acquire),
        )
    }
}

/// Raises a per-node fence watermark to `fence_id` unless it is already at or after it.
pub(super) fn raise(mark: &AtomicU32, fence_id: u32) {
    let mut cur = mark.load(Ordering::Acquire);
    while let Some(new) = raise_watermark(cur, fence_id) {
        match mark.compare_exchange(cur, new, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => break,
            Err(v) => cur = v,
        }
    }
}
