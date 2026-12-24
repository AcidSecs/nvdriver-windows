//! When to ask GSP-RM for its highest clocks. By itself it looks at the load now and then, so a card that was idle works at
//! its lowest clocks for the first 0.3 to 1 second (RTX 4060: 750 us for a small copy, and 100 us afterwards). When it is
//! asked, the clocks are up after 4 to 7 ms.
//!
//! The stock driver asks for one second when a program's context gets its first work, and it holds the clocks up as long as
//! there is a CUDA context. This one asks when a context gets its first work, when work goes on after a pause, and for every
//! kernel of CUDA: a program with a small one now and then does not wait longer for it than with the stock driver, and one that
//! does nothing leaves the card at rest.

/// `NV2080_CTRL_PERF_BOOST_FLAGS`: `_CMD_BOOST_TO_MAX` and `_ASYNC_YES` (the answer does not wait for the clocks).
pub const FLAGS: u8 = 1 << 5 | 2;
/// For how long, in seconds. After that GSP-RM goes by the load again.
pub const SECONDS: u32 = 2;

/// The load is measured over this long.
const WINDOW_US: u64 = 10_000;
/// Under a load that goes on, the next request comes this long after the last one.
const AGAIN_US: u64 = 1_500_000;

/// The last request was at `asked_us` (0: never). Is it time for another one?
pub fn due(now_us: u64, asked_us: u64) -> bool {
    asked_us == 0 || now_us.saturating_sub(asked_us) >= AGAIN_US
}

/// How much of the time there is work on the card.
#[derive(Default)]
pub struct Load {
    since_us: u64,
    last_us: u64,
    work_us: u64,
    working: bool,
    cuda: bool,
}

impl Load {
    /// `working`: there is work on the card now, `cuda`: some of it is for CUDA. True after a while with work for at least half
    /// of the time, or with any for CUDA.
    pub fn note(&mut self, now_us: u64, working: bool, cuda: bool) -> bool {
        self.cuda |= cuda;
        if self.working {
            self.work_us += now_us.saturating_sub(self.last_us);
        }
        self.last_us = now_us;
        self.working = working;
        let window_us = now_us.saturating_sub(self.since_us);
        if window_us < WINDOW_US {
            return false;
        }
        let wanted = self.cuda || self.work_us >= window_us / 2;
        self.since_us = now_us;
        self.work_us = 0;
        self.cuda = false;
        wanted
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    /// When the driver asks, with `job_us` of work every `every_us`, from `from_us` to `to_us`.
    fn asks(load: &mut Load, asked: &mut u64, from_us: u64, to_us: u64, job_us: u64) -> Vec<u64> {
        let mut when = Vec::new();
        for now in (from_us..to_us).step_by(50) {
            if load.note(now, (now - from_us) % 1_000 < job_us, false) && due(now, *asked) {
                *asked = now;
                when.push(now - from_us);
            }
        }
        when
    }

    #[test]
    fn asks_soon_after_work_starts_and_again_while_it_goes_on() {
        let (mut load, mut asked) = (Load::default(), 0);
        assert!(asks(&mut load, &mut asked, 1_000_000, 2_000_000, 0).is_empty());
        let when = asks(&mut load, &mut asked, 2_000_000, 5_200_000, 700);
        assert_eq!(when.len(), 3);
        assert!(when[0] <= 2 * WINDOW_US, "{when:?}");
        assert!(when.windows(2).all(|w| w[1] - w[0] >= AGAIN_US));
        // After a pause it does not have to wait, unless the last request still holds.
        assert!(asks(&mut load, &mut asked, 5_200_000, 9_000_000, 0).is_empty());
        let again = asks(&mut load, &mut asked, 9_000_000, 9_100_000, 700);
        assert_eq!(again.len(), 1);
        assert!(asks(&mut load, &mut asked, 9_100_000, 9_200_000, 700).is_empty());
    }

    #[test]
    fn small_jobs_now_and_then_leave_the_clocks_low() {
        let (mut load, mut asked) = (Load::default(), 0);
        assert!(asks(&mut load, &mut asked, 1_000_000, 4_000_000, 150).is_empty());
    }

    #[test]
    fn one_long_job_is_work_too() {
        let mut load = Load::default();
        assert!(!load.note(1_000_000, false, false));
        assert!(!load.note(1_000_100, true, false));
        assert!(!load.note(1_005_000, true, false));
        assert!(load.note(1_010_200, true, false));
        assert!(!load.note(1_015_000, true, false));
        assert!(load.note(1_020_300, true, false));
        assert!(!load.note(1_020_400, false, false));
        assert!(!load.note(1_040_000, false, false));
    }

    #[test]
    fn a_small_kernel_of_cuda_is_enough() {
        let mut load = Load::default();
        assert!(!load.note(1_000_000, false, false));
        // After a pause at once, and when another one has come a moment later.
        assert!(load.note(1_500_000, true, true));
        assert!(!load.note(1_500_050, false, false));
        assert!(!load.note(1_505_000, true, true));
        assert!(load.note(1_510_100, false, false));
        assert!(!load.note(1_530_000, false, false));
    }
}
