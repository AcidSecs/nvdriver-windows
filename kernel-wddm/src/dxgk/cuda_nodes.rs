//! Which of the nodes for CUDA a program gets, see [`nv_win_core::rmapi::cuda`].
//!
//! `nvcuda64.dll` reads the node from the private data of the adapter, and Windows asks the driver for that data in the program
//! that wants it. Every node serves every program: a wrong guess here costs time, nothing else.
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use nv_win_core::rmapi::cuda::{choose, index, name_node, COUNT};

/// Contexts on each of the nodes.
static CONTEXTS: [AtomicU32; COUNT] = [const { AtomicU32::new(0) }; COUNT];
/// The process that was given this node last.
static GIVEN: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
/// How often a node was given to another process.
static TURN: AtomicU32 = AtomicU32::new(0);

/// Names the node of the calling process in the private data that it gets.
#[inline(never)]
pub(super) fn name(out: &mut [u8]) {
    let process = crate::process_exit::current_process();
    let given = GIVEN.each_ref().map(|p| p.load(Ordering::Acquire));
    let contexts = CONTEXTS.each_ref().map(|n| n.load(Ordering::Acquire));
    let turn = TURN.load(Ordering::Acquire) as usize;
    let i = choose(process, &given, &contexts, turn);
    if given[i] != process {
        GIVEN[i].store(process, Ordering::Release);
        TURN.fetch_add(1, Ordering::AcqRel);
    }
    name_node(i, out);
}

/// Whether a kernel on this node may take as long as it wants, as with the stock driver. The engine gives the other nodes their time
/// meanwhile, and the kernel goes when its program ends.
pub(super) fn may_take_hours(node: u32) -> bool {
    index(node).is_some()
}

pub(super) fn context_made(node: u32) {
    if let Some(i) = index(node) {
        CONTEXTS[i].fetch_add(1, Ordering::AcqRel);
    }
}

pub(super) fn context_gone(node: u32) {
    if let Some(i) = index(node) {
        CONTEXTS[i].fetch_sub(1, Ordering::AcqRel);
    }
}
