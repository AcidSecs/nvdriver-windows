//! Throughput counters of a card, logged once a second by `hw_completion_poller` while work is flowing (`StatA` / `StatB` klog
//! lines) to find where per-packet latency goes.

use super::nodes::Nodes;
use super::{AtomicU32, Ordering};
use crate::klog;

/// Zero-valid.
pub(super) struct Stats {
    submits: AtomicU32,
    pub notifies: AtomicU32,
    pub polls: AtomicU32,
    ddi_us_sum: AtomicU32,
    ddi_us_max: AtomicU32,
    /// Completions seen on a channel, of queued jobs, and reported by the poller.
    pub channel: AtomicU32,
    pub queued: AtomicU32,
    pub reported: AtomicU32,
}

pub(super) fn count(counter: &AtomicU32) {
    counter.fetch_add(1, Ordering::Relaxed);
}

impl Stats {
    /// A submit DDI that began at `t0_us` is done.
    pub fn submitted(&self, t0_us: u64) {
        let now_us = crate::nt::qpc_us();
        let dt = now_us.saturating_sub(t0_us).min(u64::from(u32::MAX)) as u32;
        count(&self.submits);
        self.ddi_us_sum.fetch_add(dt, Ordering::Relaxed);
        self.ddi_us_max.fetch_max(dt, Ordering::Relaxed);
    }

    /// Logs and resets the counters if any packet was submitted since the last call.
    pub fn flush(&self, nodes: &Nodes, elapsed_ms: u64) {
        let take = |counter: &AtomicU32| counter.swap(0, Ordering::Relaxed);
        let submits = take(&self.submits);
        let notifies = take(&self.notifies);
        let polls = take(&self.polls);
        let ddi_sum = take(&self.ddi_us_sum);
        let ddi_max = take(&self.ddi_us_max);
        let n_ch = take(&self.channel);
        let n_d3d = take(&self.queued);
        let n_def = take(&self.reported);
        if submits == 0 && notifies == 0 {
            return;
        }
        klog::record(
            b"StatA",
            u64::from(submits),
            u64::from(notifies),
            u64::from(polls),
            elapsed_ms,
        );
        // `StatN`: node << 32 | packets, then their times in us, longest << 32 | average: from the submit DDI to the channel, on
        // the GPU, and from the end to the report.
        for (node, fifo) in nodes.fifo.iter().enumerate() {
            let [n, wait, run, report] = fifo.take_times();
            let longest = fifo.take_longest();
            if n != 0 {
                klog::record(
                    b"StatN",
                    (node as u64) << 32 | n,
                    longest[1] << 32 | wait / n,
                    longest[2] << 32 | run / n,
                    longest[3] << 32 | report / n,
                );
            }
        }
        klog::record(
            b"StatB",
            u64::from(ddi_sum),
            u64::from(ddi_max),
            u64::from(n_ch & 0xffff) | (u64::from(n_d3d & 0xffff) << 16),
            u64::from(n_def),
        );
    }
}
