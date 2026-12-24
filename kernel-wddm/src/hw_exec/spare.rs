//! An address space of GSP-RM that is made ahead. GSP-RM needs 5 ms for one on an AD107 and 14 ms on a GB203, and
//! every program wants one with its first job. So the driver makes the next one while the card has nothing to do. It has no
//! page tables until a program takes it.

use super::{GspRuntimeSession, MappedBar0, CLASS_FERMI_VASPACE_A};
use crate::klog;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use nv_win_abi::NvStatus;

/// Bytes of `NV_VASPACE_ALLOCATION_PARAMETERS`.
pub(super) const PARAMS: usize = 0x38;
/// After a refusal the next try waits so long.
const PAUSE_US: u64 = 10_000_000;

/// `Spare::handle` when there is none.
const NONE: u32 = 0;
/// `Spare::handle` while somebody makes one.
const ORDERED: u32 = 1;

/// Zero-valid: there is none.
pub(crate) struct Spare {
    handle: AtomicU32,
    client: AtomicU32,
    device: AtomicU32,
    not_before_us: AtomicU64,
}

/// A new space (index 0) whose page tables belong to the driver, with big pages of 64 KiB.
pub(super) fn fill(params: &mut [u8]) {
    const EXTERNALLY_OWNED: u32 = 8;
    params.fill(0);
    params[0x04..0x08].copy_from_slice(&EXTERNALLY_OWNED.to_le_bytes());
    params[0x20..0x24].copy_from_slice(&0x1_0000u32.to_le_bytes());
}

impl Spare {
    /// Whether one should be made now. The caller sees to it then, with `make` or `give_up`.
    pub(crate) fn order(&self, now_us: u64) -> bool {
        self.handle.load(Ordering::Relaxed) == NONE
            && now_us >= self.not_before_us.load(Ordering::Relaxed)
            && self
                .handle
                .compare_exchange(NONE, ORDERED, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
    }

    /// Nobody could make the one that was ordered.
    pub(crate) fn give_up(&self) {
        let later = crate::nt::qpc_us().saturating_add(PAUSE_US);
        self.not_before_us.store(later, Ordering::Relaxed);
        self.handle.store(NONE, Ordering::Release);
    }

    /// Makes the one that was ordered, with this handle. The caller owns `gsp_lock`.
    #[inline(never)]
    pub(crate) fn make(&self, gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0, handle: u32) {
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        let mut params = [0u8; PARAMS];
        fill(&mut params);
        let class = CLASS_FERMI_VASPACE_A;
        let began = crate::nt::qpc_us();
        let status = gsp
            .forward_rm_alloc_live(bar0, client, device, handle, class, &mut params)
            .unwrap_or_else(|status| status);
        // `HwVaAhead`: handle, status, time in us.
        let took = crate::nt::qpc_us().saturating_sub(began);
        klog::record(
            b"HwVaAhead",
            u64::from(handle),
            u64::from(status.0),
            took,
            0,
        );
        if status == NvStatus::OK {
            self.client.store(client, Ordering::Relaxed);
            self.device.store(device, Ordering::Relaxed);
            self.handle.store(handle, Ordering::Release);
        } else {
            self.give_up();
        }
    }

    /// The handle of the space, which belongs to the caller then. `None` when there is none for this client and device of
    /// GSP-RM. The caller owns `gsp_lock`.
    pub(super) fn take(&self, client: u32, device: u32) -> Option<u32> {
        let handle = self.handle.load(Ordering::Acquire);
        if handle == NONE
            || handle == ORDERED
            || self.client.load(Ordering::Relaxed) != client
            || self.device.load(Ordering::Relaxed) != device
        {
            return None;
        }
        self.handle.store(NONE, Ordering::Release);
        Some(handle)
    }

    /// Gives it back to GSP-RM. The caller owns `gsp_lock`.
    pub(super) fn free(&self, gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0) {
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        if let Some(handle) = self.take(client, device) {
            let _ = gsp.forward_rm_free_live(bar0, client, device, handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Spare {
        Spare {
            handle: AtomicU32::new(NONE),
            client: AtomicU32::new(0),
            device: AtomicU32::new(0),
            not_before_us: AtomicU64::new(0),
        }
    }

    #[test]
    fn one_is_ordered_once() {
        let spare = none();
        assert!(spare.order(5));
        assert!(!spare.order(6));
        // It is not there yet.
        assert_eq!(spare.take(0, 0), None);
        assert!(!spare.order(7));
    }

    #[test]
    fn a_program_takes_it_once_and_only_from_its_own_session() {
        let spare = none();
        assert!(spare.order(0));
        spare.client.store(0xc1, Ordering::Relaxed);
        spare.device.store(0xde, Ordering::Relaxed);
        spare.handle.store(0x7700_0005, Ordering::Relaxed);
        assert!(!spare.order(1));
        assert_eq!(spare.take(0xc2, 0xde), None);
        assert_eq!(spare.take(0xc1, 0xdf), None);
        assert_eq!(spare.take(0xc1, 0xde), Some(0x7700_0005));
        assert_eq!(spare.take(0xc1, 0xde), None);
        assert!(spare.order(2));
    }

    #[test]
    fn the_request_is_an_empty_space_of_the_driver() {
        let mut params = [0xffu8; PARAMS];
        fill(&mut params);
        let mut expected = [0u8; PARAMS];
        expected[4] = 8;
        expected[0x22] = 1;
        assert_eq!(params, expected);
    }
}
