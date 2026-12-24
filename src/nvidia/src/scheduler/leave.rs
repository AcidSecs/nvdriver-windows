//! Windows wants a node for another program (`DxgkDdiPreemptCommand`), and the jobs that run there are long ones.
//!
//! The driver could wait until they have ended. A kernel of CUDA can take minutes, though, and Windows resets the node when
//! nobody answers for two seconds. So the jobs get a moment to end by themselves, and then a thread has GSP-RM take the
//! programs of the node off the card. Windows takes back what has not ended ([`super::taken_back`]).

use core::sync::atomic::{AtomicU64, Ordering};

/// How far the driver is with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Stage {
    /// The jobs may end by themselves.
    Open = 0,
    /// A thread takes the programs off the card.
    Asked = 1,
    /// None of them runs any more.
    Off = 2,
    /// GSP-RM did not take one of them off, and all of them run.
    Refused = 3,
}

/// What the completion poller does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    /// Start the thread.
    TakeOff,
    /// Let Windows take back what has not ended.
    GiveBack,
}

/// The running jobs get this long to end by themselves. To take a program off the card and to bring it back costs half a
/// millisecond, and the card works meanwhile.
pub const PATIENCE_US: u64 = 8_000;

/// The last request for a node. All zero is valid.
pub struct Leave {
    /// Its number in the upper half, a [`Stage`] in the lower one: a thread that comes late changes nothing for the next request.
    word: AtomicU64,
    since_us: AtomicU64,
}

impl Default for Leave {
    fn default() -> Self {
        Self::new()
    }
}

const fn word(request: u32, stage: Stage) -> u64 {
    (request as u64) << 32 | stage as u64
}

impl Leave {
    pub const fn new() -> Self {
        Self {
            word: AtomicU64::new(0),
            since_us: AtomicU64::new(0),
        }
    }

    /// For the poller, while Windows waits for an answer to `request`. `can_leave`: every program that works on the node can be
    /// stopped at any instruction, and there is room to remember its jobs.
    pub fn next(&self, request: u32, now_us: u64, can_leave: impl FnOnce() -> bool) -> Step {
        let seen = self.word.load(Ordering::Acquire);
        if (seen >> 32) as u32 != request {
            self.since_us.store(now_us, Ordering::Relaxed);
            self.word
                .store(word(request, Stage::Open), Ordering::Release);
            return Step::Wait;
        }
        let waited = now_us.saturating_sub(self.since_us.load(Ordering::Relaxed));
        if seen == word(request, Stage::Off) {
            Step::GiveBack
        } else if seen == word(request, Stage::Open) && waited >= PATIENCE_US && can_leave() {
            Step::TakeOff
        } else {
            Step::Wait
        }
    }

    /// The thread is about to start.
    pub fn ask(&self, request: u32) {
        self.word
            .store(word(request, Stage::Asked), Ordering::Release);
    }

    /// The thread is ready, or there was none. Nothing changes when another request is there.
    pub fn end(&self, request: u32, stage: Stage) {
        let _ = self.word.compare_exchange(
            word(request, Stage::Asked),
            word(request, stage),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// The programs of the node leave the card for `request`, or have left it: none of them may come back now.
    pub fn holds(&self, request: u32) -> bool {
        let word_now = self.word.load(Ordering::Acquire);
        word_now == word(request, Stage::Asked) || word_now == word(request, Stage::Off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_is_left_after_a_while_and_only_for_its_request() {
        let leave = Leave::new();
        assert_eq!(leave.next(6, 100, || panic!()), Step::Wait);
        assert_eq!(leave.next(6, 99 + PATIENCE_US, || panic!()), Step::Wait);
        assert_eq!(leave.next(6, 100 + PATIENCE_US, || false), Step::Wait);
        assert!(!leave.holds(6));
        assert_eq!(leave.next(6, 100 + PATIENCE_US, || true), Step::TakeOff);
        leave.ask(6);
        assert!(leave.holds(6) && !leave.holds(7));
        assert_eq!(leave.next(6, 9 * PATIENCE_US, || true), Step::Wait);
        // The node was reset meanwhile, and Windows asks again before the thread is ready.
        assert_eq!(leave.next(7, 9 * PATIENCE_US, || true), Step::Wait);
        leave.end(6, Stage::Off);
        assert!(!leave.holds(6) && !leave.holds(7));
        assert_eq!(leave.next(7, 10 * PATIENCE_US, || true), Step::TakeOff);
        leave.ask(7);
        leave.end(7, Stage::Off);
        assert!(leave.holds(7));
        assert_eq!(leave.next(7, 10 * PATIENCE_US, || true), Step::GiveBack);
        assert_eq!(leave.next(8, 20 * PATIENCE_US, || true), Step::Wait);
        leave.ask(8);
        leave.end(8, Stage::Refused);
        assert_eq!(leave.next(8, 90 * PATIENCE_US, || true), Step::Wait);
        assert!(!leave.holds(8));
    }
}
