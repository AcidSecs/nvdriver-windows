//! Errors GSP-RM reports on hardware channels (`RC_TRIGGERED`). It has shut such a channel down for good: nothing that
//! was submitted to it since runs any more, so the driver must not wait for it and must not call the work done.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Why the GPU gave up on a job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fault {
    /// GPU virtual address of a page fault, 0 for any other error.
    pub address: u64,
    /// Error number of GSP-RM (its "Xid"), 0 when it reported none.
    pub code: u32,
}

const ENGINE_GR0: u32 = 1;
/// `NV2080_ENGINE_TYPE_COPY0` to `COPY9`.
const ENGINE_COPIES: core::ops::RangeInclusive<u32> = 9..=18;
/// Hardware channel id in a work submit token; the runlist is above it (bits 16 to 22).
const TOKEN_CHID: u32 = 0xfff;

const fn runlist(token: u32) -> u32 {
    token >> 16 & 0x7f
}

fn is_graphics_or_copy(engine: u32) -> bool {
    engine == ENGINE_GR0 || ENGINE_COPIES.contains(&engine)
}

/// Whether a report for (`engine`, `chid`) means the channel with work submit token `token` that was made for engine
/// `own`. Channel ids are counted per runlist, and a report names an engine instead of a runlist. Graphics and the copy
/// engines behind it share runlist 0, so a graphics channel can also fail on a copy engine.
fn is_about(engine: u32, chid: u32, own: u32, token: u32) -> bool {
    chid == token & TOKEN_CHID
        && (engine == own
            || (runlist(token) == 0 && is_graphics_or_copy(engine) && is_graphics_or_copy(own)))
}

const SLOTS: usize = 32;
/// Set in [`Slot::chid`] of a slot in use.
const USED: u32 = 1 << 31;

struct Slot {
    chid: AtomicU32,
    engine: AtomicU32,
    code: AtomicU32,
    address: AtomicU64,
}

/// The last reports. Written and cleared under the lock of the GSP session, read without it.
pub struct ChannelErrors {
    next: AtomicU32,
    slots: [Slot; SLOTS],
}

impl Default for ChannelErrors {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelErrors {
    pub const fn new() -> Self {
        Self {
            next: AtomicU32::new(0),
            slots: [const {
                Slot {
                    chid: AtomicU32::new(0),
                    engine: AtomicU32::new(0),
                    code: AtomicU32::new(0),
                    address: AtomicU64::new(0),
                }
            }; SLOTS],
        }
    }

    /// GSP-RM shut channel `chid` of the runlist behind `engine` (`NV2080_ENGINE_TYPE`) down with error `code`.
    pub fn report(&self, engine: u32, chid: u32, code: u32, address: u64) {
        let slot = &self.slots[self.next.fetch_add(1, Ordering::AcqRel) as usize % SLOTS];
        slot.chid.store(0, Ordering::Release);
        slot.engine.store(engine, Ordering::Relaxed);
        slot.code.store(code, Ordering::Relaxed);
        slot.address.store(address, Ordering::Relaxed);
        slot.chid.store(USED | chid, Ordering::Release);
    }

    fn matching(&self, own: u32, token: u32) -> impl Iterator<Item = &Slot> {
        self.slots.iter().filter(move |s| {
            let chid = s.chid.load(Ordering::Acquire);
            chid & USED != 0 && is_about(s.engine.load(Ordering::Relaxed), chid & !USED, own, token)
        })
    }

    /// The error that ended the channel with work submit token `token`, made for engine `own`, if there was one.
    pub fn find(&self, own: u32, token: u32) -> Option<Fault> {
        self.matching(own, token).next().map(|s| Fault {
            address: s.address.load(Ordering::Relaxed),
            code: s.code.load(Ordering::Relaxed),
        })
    }

    /// The hardware channel is made anew: forget what happened to the one before it.
    pub fn clear(&self, own: u32, token: u32) {
        for slot in self.matching(own, token) {
            slot.chid.store(0, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NVENC0: u32 = 0x1b;

    #[test]
    fn a_report_reaches_only_its_channel() {
        let errors = ChannelErrors::new();
        assert_eq!(errors.find(ENGINE_GR0, 2), None);
        errors.report(ENGINE_GR0, 2, 31, 0x7_0000_0000);
        let fault = Fault {
            address: 0x7_0000_0000,
            code: 31,
        };
        assert_eq!(errors.find(ENGINE_GR0, 2), Some(fault));
        assert_eq!(errors.find(ENGINE_GR0, 3), None);
        // The same channel id on the encoder's runlist, and on a runlist of a copy engine of its own.
        assert_eq!(errors.find(NVENC0, 5 << 16 | 2), None);
        assert_eq!(errors.find(11, 2 << 16 | 2), None);
        errors.report(NVENC0, 2, 68, 0);
        assert_eq!(errors.find(NVENC0, 5 << 16 | 2).unwrap().code, 68);
        errors.clear(ENGINE_GR0, 2);
        assert_eq!(errors.find(ENGINE_GR0, 2), None);
        assert!(errors.find(NVENC0, 5 << 16 | 2).is_some());
    }

    /// A graphics channel's copy work runs on a copy engine of runlist 0.
    #[test]
    fn graphics_channels_fail_on_copy_engines_too() {
        let errors = ChannelErrors::new();
        errors.report(9, 7, 31, 0x1000);
        assert!(errors.find(ENGINE_GR0, 7).is_some());
        assert!(errors.find(9, 1 << 16 | 7).is_some());
    }

    #[test]
    fn old_reports_make_room() {
        let errors = ChannelErrors::new();
        for chid in 0..SLOTS as u32 + 1 {
            errors.report(ENGINE_GR0, chid, 13, 0);
        }
        assert_eq!(errors.find(ENGINE_GR0, 0), None);
        assert!(errors.find(ENGINE_GR0, SLOTS as u32).is_some());
    }
}
