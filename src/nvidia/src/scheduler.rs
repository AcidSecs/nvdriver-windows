//! Legacy WDDM scheduler state. Each adapter owns one instance per
//! (node, physical engine). The ISR never waits for a DISPATCH_LEVEL lock.
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// 140e2e95f uses the sign of the subtraction. The separate 140e25810
/// polling path uses an unsigned comparison. Neither accepts equality.
#[derive(Clone, Copy)]
pub enum Observation {
    Synchronized,
    Polled,
}

impl Observation {
    fn newer(self, value: u32, previous: u32) -> bool {
        match self {
            Self::Synchronized => (value.wrapping_sub(previous) as i32) > 0,
            Self::Polled => value > previous,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preempted {
    pub preemption: u32,
    pub completed: u32,
}

// A request and its pending flag must be observed together. Neither zero
// nor any other fence identifier can be reserved for the idle state.
const PENDING: u64 = 1 << 32;

/// 140e2d4d6..dd (+384c and +3754), 140e2e6c1..cc (+3c2c).
/// Bits 33..63 distinguish publications across an interrupted read.
pub struct Preemption {
    request: AtomicU64,
    acknowledged: AtomicU32,
}

impl Preemption {
    pub const fn new(acknowledged: u32) -> Self {
        Self {
            request: AtomicU64::new(acknowledged as u64),
            acknowledged: AtomicU32::new(acknowledged),
        }
    }

    pub fn request(&self, id: u32) {
        self.request
            .update(Ordering::AcqRel, Ordering::Acquire, |old| {
                let generation = (old >> 33).wrapping_add(1);
                (generation << 33) | PENDING | u64::from(id)
            });
    }

    pub fn pending(&self) -> Option<u32> {
        let word = self.request.load(Ordering::Acquire);
        (word & PENDING != 0).then_some(word as u32)
    }

    pub fn acknowledged(&self) -> u32 {
        self.acknowledged.load(Ordering::Acquire)
    }

    pub fn ready(&self, source: Observation) -> Option<u32> {
        self.pending()
            .filter(|id| source.newer(*id, self.acknowledged()))
    }

    /// The caller serializes completions with the interrupt and reset
    /// workers. Concurrent producers can publish a new request at any time.
    /// Do not consume the old request before entering synchronization.
    pub fn confirm(
        &self,
        source: Observation,
        observed: u32,
        drained: bool,
        completed: u32,
        alternate: Option<u32>,
    ) -> Option<Preempted> {
        let original = self.request.load(Ordering::Acquire);
        if !drained
            || original & PENDING == 0
            || observed != original as u32
            || !source.newer(observed, self.acknowledged())
        {
            return None;
        }
        // 140e2e54b..5fb selects a newer completed DMA fence locally.
        let completed = alternate
            .filter(|value| Observation::Synchronized.newer(*value, completed))
            .unwrap_or(completed);
        self.request
            .compare_exchange(
                original,
                original & !PENDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()?;
        self.acknowledged.store(observed, Ordering::Release);
        Some(Preempted {
            preemption: observed,
            completed,
        })
    }

    /// 140e372ed and 140e37bd5 copy the request on successful engine
    /// reset. This is not a DMA completion or a preemption interrupt.
    pub fn reset_engine(&self) {
        let old = self.request.fetch_and(!PENDING, Ordering::AcqRel);
        self.acknowledged.store(old as u32, Ordering::Release);
    }

    pub fn discard_pending(&self) {
        self.request.fetch_and(!PENDING, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_observation_or_live_work_keeps_the_exact_request() {
        let p = Preemption::new(4);
        p.request(6);
        for (observed, drained) in [(6, false), (4, true), (7, true)] {
            assert_eq!(
                p.confirm(Observation::Synchronized, observed, drained, 48, None),
                None
            );
            assert_eq!((p.pending(), p.acknowledged()), (Some(6), 4));
        }
        p.request(8);
        assert_eq!(
            p.confirm(Observation::Synchronized, 6, true, 49, None),
            None
        );
        assert_eq!(
            p.confirm(Observation::Synchronized, 8, true, 49, Some(50)),
            Some(Preempted {
                preemption: 8,
                completed: 50
            })
        );
        assert_eq!((p.pending(), p.acknowledged()), (None, 8));
        assert_eq!(
            p.confirm(Observation::Synchronized, 8, true, 51, None),
            None
        );
    }

    #[test]
    fn wrapped_zero_is_pending_and_uses_the_selected_comparison() {
        let p = Preemption::new(u32::MAX);
        p.request(0);
        assert_eq!(p.pending(), Some(0));
        assert_eq!(p.confirm(Observation::Polled, 0, true, 7, None), None);
        assert_eq!(
            p.confirm(Observation::Synchronized, 0, true, u32::MAX, Some(0)),
            Some(Preempted {
                preemption: 0,
                completed: 0
            })
        );
        p.request(0x8000_0000);
        assert_eq!(p.ready(Observation::Synchronized), None);
        assert_eq!(p.ready(Observation::Polled), Some(0x8000_0000));
        p.reset_engine();
        assert_eq!((p.pending(), p.acknowledged()), (None, 0x8000_0000));
        p.request(0x8000_0001);
        p.discard_pending();
        assert_eq!((p.pending(), p.acknowledged()), (None, 0x8000_0000));
    }
}
