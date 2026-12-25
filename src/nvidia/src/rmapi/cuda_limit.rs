//! The limit of the clocks that CUDA wants. `nvcuda64.dll` asks for it when it makes a context, and takes it back when it ends one
//! (`NV0080_CTRL_CMD_PERF_CUDA_LIMIT_SET_CONTROL`). With it the memory of a card is a little slower for all programs: 8251 MHz and
//! not 8501 on an RTX 4060, 6801 and not 7001 on an RTX 3050 6GB, 13365 and not 14001 on an RTX PRO 4000 Blackwell.
//!
//! GSP-RM counts for each device object how often the limit is wanted, and here all programs share the one of the kernel driver.
//! So the wish of a program that was killed stayed until the driver started again. NVIDIA's driver has a device object for each
//! program and takes the wish back with it (`deviceKPerfCudaLimitCliDisable` of open-gpu-kernel-modules 620.85.02). This one
//! counts for each device of Windows, and tells GSP-RM when the first one wants the limit and when the last one no longer does.
//! Pure logic; the kernel driver asks GSP-RM.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use nv_win_abi::NvStatus;

/// `NV0080_CTRL_CMD_PERF_CUDA_LIMIT_SET_CONTROL`: one byte, 1 for the limit.
pub const CMD: u32 = 0x0080_1909;
/// Where the parameters begin in an escape with an inline RM control.
const PARAMS: usize = 0x44;

/// What the packet of an escape wants, when it is about the limit.
pub fn wish(packet: &[u8]) -> Option<bool> {
    let is = |at: usize, value: u32| packet.get(at..at + 4) == Some(&value.to_le_bytes()[..]);
    if is(0x10, 0x0500_002b) && is(0x38, CMD) && is(0x3c, 1) {
        packet.get(PARAMS).map(|&on| on != 0)
    } else {
        None
    }
}

/// How often one device of Windows wants the limit now.
#[derive(Default)]
pub struct Wishes(AtomicU32);

impl Wishes {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }
}

/// The limit of one card. The kernel driver owns the lock of GSP-RM whenever it calls something here.
#[derive(Default)]
pub struct CudaLimit {
    /// Devices that want it.
    devices: AtomicU32,
    /// What GSP-RM was told last.
    told: AtomicBool,
}

impl CudaLimit {
    /// `device` wants the limit once more, or once less.
    pub fn ask(&self, device: &Wishes, on: bool) -> NvStatus {
        let before = device.0.load(Relaxed);
        let now = if on {
            before.checked_add(1)
        } else {
            before.checked_sub(1)
        };
        let Some(now) = now else {
            return NvStatus::INVALID_REQUEST;
        };
        device.0.store(now, Relaxed);
        self.changed(before, now);
        NvStatus::OK
    }

    /// `device` goes away, with whatever it still wants.
    pub fn device_gone(&self, device: &Wishes) {
        self.changed(device.0.swap(0, Relaxed), 0);
    }

    fn changed(&self, before: u32, now: u32) {
        match (before, now) {
            (0, 1..) => self.devices.fetch_add(1, Relaxed),
            (1.., 0) => self.devices.fetch_sub(1, Relaxed),
            _ => return,
        };
    }

    /// What GSP-RM has to be told now, if anything.
    pub fn news(&self) -> Option<bool> {
        let wanted = self.devices.load(Relaxed) != 0;
        (wanted != self.told.load(Relaxed)).then_some(wanted)
    }

    /// GSP-RM knows it now.
    pub fn told(&self, on: bool) {
        self.told.store(on, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    /// What the kernel driver does after each change: the answer is what GSP-RM hears.
    fn tell(limit: &CudaLimit) -> Option<bool> {
        let news = limit.news();
        if let Some(on) = news {
            limit.told(on);
        }
        assert_eq!(limit.news(), None);
        news
    }

    #[test]
    fn the_first_one_turns_it_on_and_the_last_one_off() {
        let (limit, a, b) = (CudaLimit::default(), Wishes::default(), Wishes::default());
        assert_eq!(tell(&limit), None);
        assert_eq!(limit.ask(&a, true), NvStatus::OK);
        assert_eq!(tell(&limit), Some(true));
        // A program with two contexts, and another program.
        assert_eq!(limit.ask(&a, true), NvStatus::OK);
        assert_eq!(limit.ask(&b, true), NvStatus::OK);
        assert_eq!(tell(&limit), None);
        for device in [&a, &a] {
            assert_eq!(limit.ask(device, false), NvStatus::OK);
            assert_eq!(tell(&limit), None);
        }
        assert_eq!(limit.ask(&b, false), NvStatus::OK);
        assert_eq!(tell(&limit), Some(false));
    }

    #[test]
    fn a_program_that_was_killed_leaves_nothing_behind() {
        let (limit, a, b) = (CudaLimit::default(), Wishes::default(), Wishes::default());
        for device in [&a, &a, &b] {
            assert_eq!(limit.ask(device, true), NvStatus::OK);
        }
        assert_eq!(tell(&limit), Some(true));
        limit.device_gone(&a);
        assert_eq!(tell(&limit), None);
        limit.device_gone(&b);
        assert_eq!(tell(&limit), Some(false));
        // A device that wants nothing, or has taken it back already.
        limit.device_gone(&b);
        limit.device_gone(&Wishes::default());
        assert_eq!(tell(&limit), None);
        assert_eq!(limit.ask(&b, true), NvStatus::OK);
        assert_eq!(tell(&limit), Some(true));
    }

    #[test]
    fn nobody_takes_back_what_another_one_wants() {
        let (limit, a, b) = (CudaLimit::default(), Wishes::default(), Wishes::default());
        assert_eq!(limit.ask(&a, true), NvStatus::OK);
        assert_eq!(limit.ask(&b, false), NvStatus::INVALID_REQUEST);
        assert_eq!(tell(&limit), Some(true));
    }

    #[test]
    fn the_packet_of_nvcuda64() {
        // As 621.47 sends it.
        let mut packet = [0u8; 0x45];
        for (at, value) in [
            (0x00, 0x4e56_4441u32),
            (0x04, 0x0001_0002),
            (0x08, 0x45),
            (0x0c, 0x4e56_2a2a),
            (0x10, 0x0500_002b),
            (0x30, 0xff02_8010),
            (0x34, 0xff02_0010),
            (0x38, CMD),
            (0x3c, 1),
        ] {
            packet[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        assert_eq!(wish(&packet), Some(false));
        packet[PARAMS] = 1;
        assert_eq!(wish(&packet), Some(true));
        assert_eq!(wish(&packet[..PARAMS]), None);
        packet[0x38] = 8;
        assert_eq!(wish(&packet), None);
    }

    #[test]
    fn after_a_new_start_the_card_is_told_again() {
        let (limit, a) = (CudaLimit::default(), Wishes::default());
        assert_eq!(limit.ask(&a, true), NvStatus::OK);
        assert_eq!(tell(&limit), Some(true));
        limit.told(false);
        assert_eq!(tell(&limit), Some(true));
        // Nobody wants it any more when the card starts again: there is nothing to say.
        limit.device_gone(&a);
        limit.told(false);
        assert_eq!(tell(&limit), None);
    }
}
