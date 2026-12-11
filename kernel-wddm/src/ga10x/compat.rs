//! The small pieces of the Linux module the GA10x boot uses outside its own file.

use core::ffi::c_void;

use super::os::{nv_rs_ga10x_cfg_read32, nv_rs_ga10x_cfg_write32};

pub(crate) const ESTALE: i32 = -116;

/// Windows has no suspend generation the boot could outlive: a started device keeps its DMA.
pub(crate) unsafe fn boot_dma_invalidated_for(_pci: *mut c_void, _generation: u64) -> bool {
    false
}

const PCI_COMMAND: u32 = 0x04;
const PCI_COMMAND_MASTER: u32 = 1 << 2;

/// Whether the boot turned bus mastering on (PCI COMMAND bit 2), so teardown can turn it off.
#[derive(Default)]
pub(crate) struct BootBusMaster(bool);

impl BootBusMaster {
    pub(crate) fn may_be_enabled(&self) -> bool {
        self.0
    }

    pub(crate) unsafe fn enable(&mut self, pci: *mut c_void) -> Result<(), i32> {
        let mut cmd = 0u32;
        let rc = unsafe { nv_rs_ga10x_cfg_read32(pci, PCI_COMMAND, &mut cmd) };
        if rc != 0 {
            return Err(rc);
        }
        if cmd & PCI_COMMAND_MASTER == 0 {
            let rc = unsafe { nv_rs_ga10x_cfg_write32(pci, PCI_COMMAND, cmd | PCI_COMMAND_MASTER) };
            self.0 |= rc == 0 || rc == -5;
            if rc != 0 {
                return Err(rc);
            }
        } else {
            self.0 = true;
        }
        Ok(())
    }

    pub(crate) unsafe fn confirm_disabled_for_gen(
        &mut self,
        pci: *mut c_void,
        _suspend_gen: u64,
    ) -> Result<(), i32> {
        if self.0 {
            let mut cmd = 0u32;
            let rc = unsafe { nv_rs_ga10x_cfg_read32(pci, PCI_COMMAND, &mut cmd) };
            if rc != 0 {
                return Err(rc);
            }
            let rc =
                unsafe { nv_rs_ga10x_cfg_write32(pci, PCI_COMMAND, cmd & !PCI_COMMAND_MASTER) };
            if rc != 0 {
                return Err(rc);
            }
            self.0 = false;
        }
        Ok(())
    }
}

/// One adapter, one boot at a time (dxgkrnl serializes StartDevice/StopDevice): no lock needed.
pub(crate) struct VersionLockGuard;
impl VersionLockGuard {
    pub(crate) fn acquire() -> Self {
        Self
    }
}
pub(crate) struct NodeLockGuard;
impl NodeLockGuard {
    pub(crate) fn acquire() -> Self {
        Self
    }
}

pub fn gsp_abi() -> nv_rs_core::gpu::gsp_rpc::GspAbiVersion {
    nv_rs_core::gpu::gsp_rpc::GspAbiVersion::R580
}

/// The Linux opt-in PCIe generation override is off here.
pub(crate) fn apply_opt_in_pcie_gen_override<R: nv_rs_core::gpu::registers::RegisterIo>(
    _pci: *mut c_void,
    _io: &mut R,
    _device_max: nv_rs_core::gpu::pcie_bif::PcieSpeed,
    _delay_us: impl FnMut(u32),
) -> Option<(
    nv_rs_core::gpu::pcie_bif::PcieSpeed,
    nv_rs_core::gpu::pcie_bif::PcieSpeed,
    nv_rs_core::gpu::pcie_bif::PcieSpeed,
)> {
    None
}
