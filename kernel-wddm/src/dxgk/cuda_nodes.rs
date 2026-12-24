//! Which of the nodes for CUDA a program gets, see [`nv_win_core::rmapi::cuda`].
//!
//! `nvcuda64.dll` reads the node from the private data of the adapter, and Windows asks the driver for that data in the program
//! that wants it. Every node serves every program: a wrong guess here costs time, nothing else.
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use nv_win_core::rmapi::cuda::{choose, index, name_node, COUNT, FIRST};

/// A bit for each of these nodes.
pub(super) const MASK: u64 = ((1 << COUNT) - 1) << FIRST;

/// The programs on the nodes for CUDA of one card. Zero-valid.
pub(super) struct Users {
    /// Contexts on each of the nodes.
    contexts: [AtomicU32; COUNT],
    /// The process that was given this node last.
    given: [AtomicU64; COUNT],
    /// How often a node was given to another process.
    turn: AtomicU32,
}

impl Users {
    /// Names the node of the calling process in the private data that it gets.
    #[inline(never)]
    pub fn name(&self, out: &mut [u8]) {
        let process = crate::process_exit::current_process();
        let given = self.given.each_ref().map(|p| p.load(Ordering::Acquire));
        let contexts = self.contexts.each_ref().map(|n| n.load(Ordering::Acquire));
        let turn = self.turn.load(Ordering::Acquire) as usize;
        let i = choose(process, &given, &contexts, turn);
        if given[i] != process {
            self.given[i].store(process, Ordering::Release);
            self.turn.fetch_add(1, Ordering::AcqRel);
        }
        name_node(i, out);
    }

    pub fn context_made(&self, node: u32) {
        if let Some(i) = index(node) {
            self.contexts[i].fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn context_gone(&self, node: u32) {
        if let Some(i) = index(node) {
            self.contexts[i].fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Whether a kernel on this node may take as long as it wants, as with the stock driver. The engine gives the other nodes their time
/// meanwhile, and the kernel goes when its program ends.
pub(super) fn may_take_hours(node: u32) -> bool {
    index(node).is_some()
}
