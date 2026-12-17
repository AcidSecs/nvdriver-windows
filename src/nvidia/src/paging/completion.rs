//! Paging manager publication on the two retirement paths. The WDDM
//! submission fence, tracking ticket and build sequence are independent.
use crate::scheduler::SubmissionRecord;

/// Owned fields from 140e3a4f3..55d. Only the known paging initializer
/// installs 140e50410. Never call through an address in private storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub sequence: u32,
    pub callback: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Processed,
    Cleaned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Adapter,
    Ready,
}

/// 1419a3d4a. Shared by all lanes belonging to the same manager.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Progress {
    pub issued: [u32; 8],
    pub completed: [u32; 8],
}

impl Progress {
    /// The caller owns the records and has established completion. A
    /// callback is independent of the private kind. It samples member
    /// zero before the deferred assignment, even on a different lane.
    pub fn apply(
        &mut self,
        phase: Phase,
        member: u32,
        record: &SubmissionRecord,
        mut signal: impl FnMut(Event),
    ) {
        let Some(snapshot) = record.paging else {
            return;
        };
        if !record.eligible() || member as usize >= self.completed.len() {
            return;
        }
        if phase == Phase::Cleaned && snapshot.callback {
            signal(Event::Adapter);
            if self.completed[0] >= self.issued[0] {
                signal(Event::Ready);
            }
        }
        // 140e408b5, 140e40364. The second pass may revisit an older
        // sequence. Both stores are assignments, including on wrap.
        if record.private_kind == 0 {
            self.completed[member as usize] = snapshot.sequence;
        }
    }
}
