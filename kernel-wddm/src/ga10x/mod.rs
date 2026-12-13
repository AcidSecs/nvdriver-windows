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
pub unsafe fn boot_live(
    bar0: &MappedBar0,
    bar1: PciResourceBar,
    bar2: PciResourceBar,
    bar0_res: PciResourceBar,
    device_handle: *mut c_void,
    read_space: Option<DeviceSpaceFn>,
    write_space: Option<DeviceSpaceFn>,
) -> Result<Ga10xLive, i32> {
    let o = os::nv_rs_clock_store_alloc_typed::<Ga10xOs>();
    let Some(o) = o else { return Err(gsp::ENOMEM) };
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
    klog::record(
        b"G10start",
        u64::from(id),
        u64::from(sub),
        u64::from(rev),
        bar0.mapped_len() as u64,
    );
    klog::record_u64x2(b"G10bar1", bar1.physical_address, bar1.size);
    klog::record_u64x2(b"G10bar3", bar2.physical_address, bar2.size);

    let pci = (o as *mut Ga10xOs).cast::<c_void>();
    // GSP-RM 620.85.02 first (the RM API generation the rest of this driver speaks, over the
    // GMCAPI queues); 580.178.04 (verified on GA106) as the fallback.
    let dma32 = file_exists(b"\\SystemRoot\\Temp\\nvwin_ga10x_dma32");
    os::DMA32.store(dma32, core::sync::atomic::Ordering::Relaxed);
    klog::record(b"G10dma32", u64::from(dma32), 0, 0, 0);
    if file_exists(b"\\SystemRoot\\Temp\\nvwin_ga10x_prime580") {
        // Experiment: a complete 580 boot and unload before 620.
        nv_rs_core::profile::select(None);
        let p = unsafe { run_once(pci) }.map(|gsp| {
            unsafe {
                Ga10xLive {
                    gsp,
                    os: core::ptr::null_mut(),
                }
                .shutdown()
            };
        });
        klog::record(b"G10prime", p.err().map_or(0, |e| e as u64), 0, 0, 0);
    }
    let mut r = gmc_profile_index().map_or(Err(gsp::EOPNOTSUPP), |i| {
        nv_rs_core::profile::select(Some(i));
        klog::record(b"G10gmc", i as u64, 0, 0, 0);
        let r = unsafe { run_once(pci) };
        klog::record(
            b"G10gmcRc",
            r.as_ref().err().map_or(0, |&e| e as u64),
            0,
            0,
            0,
        );
        r
    });
    if r.is_err() {
        nv_rs_core::profile::select(None);
        r = unsafe { run_once(pci) };
    }
    unsafe { klog::flush_to_file() };
    match r {
        Ok(gsp) => Ok(Ga10xLive {
            gsp,
            os: pci.cast(),
        }),
        Err(e) => {
            unsafe { os::nv_rs_clock_store_free(pci) };
            Err(e)
        }
    }
}

/// Boot test: [`boot_live`], then [`Ga10xLive::shutdown`]. Returns 0 or the boot's errno.
///
/// # Safety
/// As [`boot_live`].
pub unsafe fn boot_probe(
    bar0: &MappedBar0,
    bar1: PciResourceBar,
    bar2: PciResourceBar,
    bar0_res: PciResourceBar,
    device_handle: *mut c_void,
    read_space: Option<DeviceSpaceFn>,
    write_space: Option<DeviceSpaceFn>,
) -> i32 {
    match unsafe {
        boot_live(
            bar0,
            bar1,
            bar2,
            bar0_res,
            device_handle,
            read_space,
            write_space,
        )
    } {
        Ok(mut live) => {
            unsafe { live.shutdown() };
            0
        }
        Err(e) => e,
    }
}

fn gmc_profile_index() -> Option<usize> {
    nv_rs_core::profile::PROFILES
        .iter()
        .position(|p| p.firmware.gsp_ga10x.starts_with(b"nvidia/620.85."))
}

/// A running GA10x GSP-RM session (nvdriver's Linux core) and the OS block it was booted with.
pub struct Ga10xLive {
    gsp: *mut gsp::Ga10xGsp,
    os: *mut Ga10xOs,
}

// The session is only touched under the adapter's GSP lock.
unsafe impl Send for Ga10xLive {}

impl Ga10xLive {
    /// No session (all-zero memory is this too).
    pub const NONE: Self = Self {
        gsp: core::ptr::null_mut(),
        os: core::ptr::null_mut(),
    };

    /// Whether a GA10x GSP-RM session is running.
    pub fn is_up(&self) -> bool {
        !self.gsp.is_null()
    }

    /// One RM RPC: the request is `buf[..tx_len]`, the reply payload replaces it.
    /// Returns `(rpc_result, reply bytes)`.
    pub fn rpc(
        &mut self,
        function: u32,
        buf: &mut [u8],
        tx_len: usize,
    ) -> Result<(u32, usize), i32> {
        if self.gsp.is_null() {
            return Err(-19);
        }
        unsafe { &mut *self.gsp }.rpc_inplace(function, buf, tx_len)
    }

    /// Whether GSP-RM uses the 6xx (GMCAPI) queues.
    pub fn is_gmc(&self) -> bool {
        !self.gsp.is_null() && unsafe { &*self.gsp }.is_gmc()
    }

    /// Stops GSP-RM (FWSEC-SB, Booter Unload) and frees the session. When firmware may still
    /// reach system memory the memory is leaked instead of freed under the GPU.
    ///
    /// # Safety
    /// Called once, at PASSIVE_LEVEL, with no RPC in flight.
    pub unsafe fn shutdown(&mut self) {
        let this = core::mem::replace(self, Self::NONE);
        let Some(mut g) = (unsafe { gsp::Heap::from_raw(this.gsp) }) else {
            return;
        };
        let st = g.get().fini();
        klog::record(b"G10fini", u64::from(st.dma_closed), 0, 0, 0);
        unsafe { klog::flush_to_file() };
        if st.dma_closed {
            drop(g);
            unsafe { os::nv_rs_clock_store_free(this.os.cast()) };
        } else {
            let _ = g.into_raw();
        }
    }
}

unsafe fn run_once(pci: *mut c_void) -> Result<*mut gsp::Ga10xGsp, i32> {
    let Some(state) = gsp::alloc_state() else {
        return Err(gsp::ENOMEM);
    };
    match gsp::boot(state, pci, 0) {
        Ok(g) => {
            klog::record(b"G10UP", 0, 0, 0, 0);
            Ok(g.into_raw())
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
                }
            }
            Err(f.error)
        }
    }
}

impl Ga10xLive {
    /// Copies what the WDDM layer reads from GSP-RM's static info (VRAM size, BAR PDE bases,
    /// GSP-RM's internal client/device/subdevice handles).
    pub fn fill_static(&self, out: &mut nv_win_core::gpu::gsp_rpc::GspStaticConfigInfo) {
        if self.gsp.is_null() {
            return;
        }
        let s = &unsafe { &*self.gsp }.static_gmc;
        out.fb_length = s.fb_length;
        out.bar1_pde_base = s.bar1_pde;
        out.bar2_pde_base = s.bar2_pde;
        out.internal_client = s.client;
        out.internal_device = s.device;
        out.internal_subdevice = s.subdevice;
        klog::record(
            b"G10si",
            s.fb_length,
            s.bar1_pde,
            u64::from(s.client),
            u64::from(s.subdevice),
        );
    }
}

const fn utf16z<const N: usize>(s: &[u8]) -> [u16; N] {
    let mut o = [0u16; N];
    let mut i = 0;
    while i < s.len() && i + 1 < N {
        o[i] = s[i] as u16;
        i += 1;
    }
    o
}

/// Opens or creates `path` (`\\SystemRoot\\...`); `None` when that fails.
fn zw_open(path: &[u8], access: u32, disposition: u32) -> Option<crate::nt::Handle> {
    use crate::nt::{
        Handle, IoStatusBlock, ObjectAttributes, RtlInitUnicodeString, UnicodeString, ZwCreateFile,
        FILE_ATTRIBUTE_NORMAL, FILE_NON_DIRECTORY_FILE, FILE_SHARE_READ,
        FILE_SYNCHRONOUS_IO_NONALERT, OBJ_CASE_INSENSITIVE, OBJ_KERNEL_HANDLE,
    };
    let wide: [u16; 64] = utf16z(path);
    let mut ustr = UnicodeString::empty();
    unsafe { RtlInitUnicodeString(&mut ustr, wide.as_ptr()) };
    let mut oa = ObjectAttributes {
        length: core::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: core::ptr::null_mut(),
        object_name: &mut ustr,
        attributes: OBJ_CASE_INSENSITIVE | OBJ_KERNEL_HANDLE,
        security_descriptor: core::ptr::null_mut(),
        security_quality_of_service: core::ptr::null_mut(),
    };
    let mut handle: Handle = core::ptr::null_mut();
    let mut iosb = IoStatusBlock::default();
    let st = unsafe {
        ZwCreateFile(
            &mut handle,
            access,
            &mut oa,
            &mut iosb,
            core::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ,
            disposition,
            FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE,
            core::ptr::null_mut(),
            0,
        )
    };
    (st >= 0 && !handle.is_null()).then_some(handle)
}

fn file_exists(path: &[u8]) -> bool {
    const FILE_OPEN: u32 = 1;
    const GENERIC_READ: u32 = 0x8000_0000;
    zw_open(path, GENERIC_READ, FILE_OPEN)
        .map(|h| unsafe { crate::nt::ZwClose(h) })
        .is_some()
}

/// One whole LibOS log buffer to `\\SystemRoot\\Temp\\nvwin_libos_<tag><index>.bin`.
fn save_libos_log(tag: u8, index: u8, bytes: &[u8]) {
    use crate::nt::{IoStatusBlock, ZwClose, ZwWriteFile, FILE_OVERWRITE_IF, GENERIC_WRITE};
    let mut path = *b"\\SystemRoot\\Temp\\nvwin_libos_xx.bin";
    let n = path.len();
    path[n - 6] = tag;
    path[n - 5] = b'0' + index;
    let Some(h) = zw_open(&path, GENERIC_WRITE, FILE_OVERWRITE_IF) else {
        return;
    };
    let mut iosb = IoStatusBlock::default();
    let offset = 0i64;
    unsafe {
        let _ = ZwWriteFile(
            h,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &mut iosb,
            bytes.as_ptr().cast_mut().cast(),
            bytes.len() as u32,
            &offset,
            core::ptr::null(),
        );
        ZwClose(h);
    }
}

/// Crash guard for `ga10x-admit` test builds: creates `\SystemRoot\Temp\nvwin_ga10x_admit.lock`
/// and returns `true` only if it did not exist. A test that crashes the guest leaves the file
/// behind, so the next boot refuses the adapter instead of crashing again; the test harness
/// deletes the file after a clean run.
pub fn admit_marker_claim() -> bool {
    use crate::nt::{
        Handle, IoStatusBlock, ObjectAttributes, RtlInitUnicodeString, UnicodeString, ZwClose,
        ZwCreateFile, FILE_ATTRIBUTE_NORMAL, FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT,
        GENERIC_WRITE, OBJ_CASE_INSENSITIVE, OBJ_KERNEL_HANDLE,
    };
    const FILE_CREATE: u32 = 2;
    static PATH: [u16; 48] = utf16z(b"\\SystemRoot\\Temp\\nvwin_ga10x_admit.lock");
    let mut ustr = UnicodeString::empty();
    unsafe { RtlInitUnicodeString(&mut ustr, PATH.as_ptr()) };
    let mut oa = ObjectAttributes {
        length: core::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: core::ptr::null_mut(),
        object_name: &mut ustr,
        attributes: OBJ_CASE_INSENSITIVE | OBJ_KERNEL_HANDLE,
        security_descriptor: core::ptr::null_mut(),
        security_quality_of_service: core::ptr::null_mut(),
    };
    let mut handle: Handle = core::ptr::null_mut();
    let mut iosb = IoStatusBlock::default();
    let st = unsafe {
        ZwCreateFile(
            &mut handle,
            GENERIC_WRITE,
            &mut oa,
            &mut iosb,
            core::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            0,
            FILE_CREATE,
            FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE,
            core::ptr::null_mut(),
            0,
        )
    };
    klog::record(b"G10lock", st as u32 as u64, 0, 0, 0);
    if st < 0 || handle.is_null() {
        return false;
    }
    unsafe { ZwClose(handle) };
    true
}
