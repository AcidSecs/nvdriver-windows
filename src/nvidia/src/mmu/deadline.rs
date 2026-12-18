//! Deadline dispatch for an initialized R620 wait descriptor (621.01,
//! 140119C80). Clock selection, context ownership and report delivery
//! belong to the caller. No fixed spin count represents this deadline.

use nv_win_abi::NvStatus;

const SKIP_LOCAL: u32 = 2;
const SKIP_EXTERNAL: u32 = 4;
const QUIET: u32 = 0x40;
const SKIP_AUXILIARY: u32 = 0x100;
const LOCAL_EXPIRED: u32 = 0x4000_0000;
const EXTERNAL_EXPIRED: u32 = 0x8000_0000;

/// One context for the whole wait. The owner keeps the local clock or
/// countdown and external state alive across successive checks.
pub trait Providers {
    /// Check A52, A53, A54 and A65 again at checker entry. Absent device
    /// context skips this test. The outer loop has its own earlier gate.
    fn stopped(&self) -> bool;
    /// 1401323C0, independent of the local and external expiration checks.
    fn auxiliary(&mut self, quiet: bool);
    /// 140119A20, including any changes to the local countdown.
    fn local(&mut self) -> NvStatus;
    /// 140131260 with its second argument zero.
    fn external(&mut self) -> NvStatus;
    /// 1401594A0, after dispatch and before conditional reporting.
    fn finish(&mut self);
    /// 140131FE0, with the caller's original site identifier.
    fn report(&mut self, site: u32);
}

/// Flags from offset 8 of the wait descriptor. Timeout markers accumulate
/// until the owner initializes a new descriptor.
#[derive(Debug, PartialEq, Eq)]
pub struct Deadline {
    flags: u32,
}

impl Deadline {
    pub const fn new(flags: u32) -> Self {
        Self { flags }
    }

    pub const fn flags(&self) -> u32 {
        self.flags
    }

    #[must_use]
    pub fn check(&mut self, site: u32, providers: &mut impl Providers) -> NvStatus {
        if providers.stopped() {
            return NvStatus::TIMEOUT;
        }
        let quiet = self.flags & QUIET != 0;
        if self.flags & SKIP_AUXILIARY == 0 {
            providers.auxiliary(quiet);
        }
        let skip_local = self.flags & SKIP_LOCAL != 0;
        let mut status = NvStatus::OK;
        if !skip_local {
            status = self.check_local(providers);
        }
        if status != NvStatus::TIMEOUT && self.flags & SKIP_EXTERNAL == 0 {
            // The external result replaces even a nonzero local result.
            status = providers.external();
            if status == NvStatus::TIMEOUT {
                self.flags |= EXTERNAL_EXPIRED;
            } else if status != NvStatus::OK && skip_local {
                status = self.check_local(providers);
            }
        }
        providers.finish();
        if status == NvStatus::TIMEOUT && !quiet {
            providers.report(site);
        }
        status
    }

    fn check_local(&mut self, providers: &mut impl Providers) -> NvStatus {
        let status = providers.local();
        if status == NvStatus::TIMEOUT {
            self.flags |= LOCAL_EXPIRED;
        }
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mmu::progress::{Decision, Progress};

    struct Script {
        stopped: bool,
        local: NvStatus,
        external: NvStatus,
        calls: u32,
    }

    impl Providers for Script {
        fn stopped(&self) -> bool {
            self.stopped
        }
        fn auxiliary(&mut self, quiet: bool) {
            self.calls = self.calls * 10 + if quiet { 2 } else { 1 };
        }
        fn local(&mut self) -> NvStatus {
            self.calls = self.calls * 10 + 3;
            self.local
        }
        fn external(&mut self) -> NvStatus {
            self.calls = self.calls * 10 + 4;
            self.external
        }
        fn finish(&mut self) {
            self.calls = self.calls * 10 + 5;
        }
        fn report(&mut self, site: u32) {
            assert_eq!(site, 0xce);
            self.calls = self.calls * 10 + 6;
        }
    }

    #[test]
    fn dispatch_status_markers_and_call_order() {
        // 1/2 auxiliary (normal/quiet), 3 local, 4 external, 5 finish, 6 report.
        for (flags, local, external, expected, added, calls) in [
            (0, 0x65, 0x65, 0x65, LOCAL_EXPIRED, 1356),
            (0, 0x40, 0, 0, 0, 1345),
            (0, 0, 0x40, 0x40, 0, 1345),
            (0, 0x10065, 0x65, 0x65, EXTERNAL_EXPIRED, 13456),
            (2, 0x65, 0x40, 0x65, LOCAL_EXPIRED, 14356),
            (2, 0x65, 0x65, 0x65, EXTERNAL_EXPIRED, 1456),
            (2, 0x65, 0, 0, 0, 145),
            (4, 0x40, 0x65, 0x40, 0, 135),
            (6, 0x65, 0x65, 0, 0, 15),
            (0x40, 0x65, 0, 0x65, LOCAL_EXPIRED, 235),
            (0x142, 0, 0x65, 0x65, EXTERNAL_EXPIRED, 45),
            (0x8000_0100, 0x65, 0, 0x65, LOCAL_EXPIRED, 356),
        ] {
            let mut script = Script {
                stopped: false,
                local: NvStatus(local),
                external: NvStatus(external),
                calls: 0,
            };
            let mut deadline = Deadline::new(flags);
            assert_eq!(deadline.check(0xce, &mut script), NvStatus(expected));
            assert_eq!((deadline.flags(), script.calls), (flags | added, calls));
        }
    }

    #[test]
    fn device_stop_between_outer_gate_and_checker_preserves_flags() {
        let mut script = Script {
            stopped: true,
            local: NvStatus::OK,
            external: NvStatus::OK,
            calls: 0,
        };
        let mut deadline = Deadline::new(8);
        let mut wait = Progress::new(12);
        let busy = 0x8000_000c;
        assert_eq!(
            wait.observe(busy, || true, || deadline.check(0xdb0, &mut script)),
            Decision::Poll
        );
        assert_eq!((deadline.flags(), script.calls), (8, 0));
        assert_eq!(
            wait.observe(busy, || unreachable!(), || unreachable!()),
            Decision::Timeout
        );
    }
}
