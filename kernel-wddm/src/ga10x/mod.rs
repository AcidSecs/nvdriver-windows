//! GA10x (Ampere GA102..GA107) GSP-RM boot: FWSEC-FRTS from the VBIOS on the GSP falcon,
//! Booter Load on SEC2, the RISC-V bootloader and GSP-RM 580.178.04.
//!
//! `gsp.rs` and `dma.rs` are `nvdriver/src/nvidia/kernel/{ga10x_gsp,dma}.rs` at
//! `74cd12d2631706533562b1fe3e4d9d8f05469577`, with their `extern "C"` blocks replaced by the
//! Windows services in `os.rs`. Keeping them close to the Linux files keeps them comparable
//! with the sequence verified there on GA102 and GA106.
#![allow(dead_code, unused_imports, unused_variables, clippy::all)]

pub mod compat;
pub mod dma;
pub mod fw;
pub mod gsp;
pub mod os;

use core::ffi::c_void;

use nv_win_abi::wddm::PciResourceBar;

use crate::klog;
use crate::pci::MappedBar0;
use os::{DeviceSpaceFn, Ga10xOs};

fn cfg32(o: &Ga10xOs, off: u32) -> u32 {
    let mut v = 0u32;
    let p = (o as *const Ga10xOs).cast_mut().cast::<c_void>();
    let _ = unsafe { os::nv_rs_ga10x_cfg_read32(p, off, &mut v) };
    v
}

/// Boots GSP-RM on a GA10x adapter, records the outcome in the klog, and tears it back
/// down. Returns 0 when GSP-RM sent `GSP_INIT_DONE` (and was then unloaded cleanly), else
/// the negative errno of the step that failed.
///
/// Milestone 1 of the GA106 port (issue #2): the adapter is still not admitted afterwards;
/// this proves the firmware chain (FWSEC-FRTS, Booter Load, GSP-RM) on Windows first.
///
/// # Safety
/// `bar0` must be the adapter's mapped BAR0; called at PASSIVE_LEVEL from StartDevice.
pub unsafe fn boot_probe(
    bar0: &MappedBar0,
    bar1: PciResourceBar,
    bar2: PciResourceBar,
    bar0_res: PciResourceBar,
    device_handle: *mut c_void,
    read_space: Option<DeviceSpaceFn>,
    write_space: Option<DeviceSpaceFn>,
) -> i32 {
    let o = os::nv_rs_clock_store_alloc_typed::<Ga10xOs>();
    let Some(o) = o else { return gsp::ENOMEM };
    o.bar0 = bar0.base_ptr();
    o.bar0_len = bar0.mapped_len();
    o.device_handle = device_handle;
    o.read_space = read_space;
    o.write_space = write_space;
    let id = cfg32(o, 0x00);
    let sub = cfg32(o, 0x2c);
    let rev = cfg32(o, 0x08) & 0xff;
    let i = &mut o.info;
    i.bar[0] = bar0_res.physical_address;
    i.bar_len[0] = bar0_res.size;
    i.bar[1] = bar1.physical_address;
    i.bar_len[1] = bar1.size;
    i.bar[3] = bar2.physical_address;
    i.bar_len[3] = bar2.size;
    i.vendor = id as u16;
    i.device = (id >> 16) as u16;
    i.subsystem_vendor = sub as u16;
    i.subsystem_device = (sub >> 16) as u16;
    i.revision = rev as u8;
    i.page_size = 0x1000;
    i.max_user_va = 0x0000_7fff_ffff_0000;
    i.oor_arch = 0;
    i.hypervisor_type = 2; // Hyper-V (the only tested guest); 4 = none
    i.is_passthru = 1;
    klog::record(b"G10start", u64::from(id), u64::from(sub), u64::from(rev), bar0.mapped_len() as u64);
    klog::record_u64x2(b"G10bar1", bar1.physical_address, bar1.size);
    klog::record_u64x2(b"G10bar3", bar2.physical_address, bar2.size);

    let pci = (o as *mut Ga10xOs).cast::<c_void>();
    // Try GSP-RM 620.85 (the RM API generation the rest of this driver speaks) through the
    // GMCAPI path first; fall back to 580.178.04, whose chain is verified on GA106.
    let gmc = gmc_profile_index();
    let mut rc = gmc.map_or(gsp::EOPNOTSUPP, |i| {
        nv_rs_core::profile::select(Some(i));
        klog::record(b"G10gmc", i as u64, 0, 0, 0);
        let r = unsafe { run_once(pci) };
        klog::record(b"G10gmcRc", r as u64, 0, 0, 0);
        r
    });
    if rc != 0 {
        nv_rs_core::profile::select(None);
        rc = unsafe { run_once(pci) };
    }
    unsafe { klog::flush_to_file() };
    unsafe { os::nv_rs_clock_store_free(pci) };
    rc
}

fn gmc_profile_index() -> Option<usize> {
    nv_rs_core::profile::PROFILES
        .iter()
        .position(|p| p.firmware.gsp_ga10x.starts_with(b"nvidia/620.85."))
}

unsafe fn run_once(pci: *mut c_void) -> i32 {
    let Some(state) = gsp::alloc_state() else {
        return gsp::ENOMEM;
    };
    match gsp::boot(state, pci, 0) {
        Ok(mut g) => {
            klog::record(b"G10UP", 0, 0, 0, 0);
            unsafe { klog::flush_to_file() };
            let st = g.get().fini();
            klog::record(b"G10fini", u64::from(st.dma_closed), 0, 0, 0);
            if !st.dma_closed {
                // Firmware may still reach the DMA: leak the state rather than free it under the GPU.
                let _ = g.into_raw();
                unsafe { klog::flush_to_file() };
                return 0;
            }
            0
        }
        Err(f) => {
            klog::record(
                b"G10FAIL",
                f.error as u64,
                u64::from(f.dma_leaked),
                u64::from(f.launch_reached),
                u64::from(f.retained.is_some()),
            );
            if let Some(mut g) = f.retained {
                let st = g.get().fini();
                klog::record(b"G10fini", u64::from(st.dma_closed), 1, 0, 0);
                if !st.dma_closed {
                    let _ = g.into_raw();
                    unsafe { klog::flush_to_file() };
                    return f.error;
                }
            }
            f.error
        }
    }
}
