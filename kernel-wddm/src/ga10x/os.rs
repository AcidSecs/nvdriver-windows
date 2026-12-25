//! Windows kernel implementations of the OS services the shared GA10x GSP-RM boot
//! (`ga10x/gsp.rs`, `ga10x/dma.rs`, ported from `nvdriver/src/nvidia/kernel`) calls.
//!
//! The Linux module reaches its kernel through `nv_rs_*` C functions; here each one is a
//! Rust function of the same name and signature, so the boot sequence itself stays
//! byte-for-byte comparable with the Linux file. The opaque `pci` handle is a
//! [`Ga10xOs`]: the mapped BAR0, the PCI identity and the dxgkrnl config-space callbacks.
#![allow(non_snake_case, clippy::missing_safety_doc)]

use core::ffi::c_void;
use core::ptr;

use crate::dma::{DmaAllocation, DEFAULT_DMA_MAX_PHYS};
use crate::klog;
use crate::nt::{
    ExAllocatePool2, ExFreePoolWithTag, KeDelayExecutionThread, KeQueryUnbiasedInterruptTime,
    KeStallExecutionProcessor, NVWIN_POOL_TAG, POOL_FLAG_NON_PAGED,
};

use nv_win_core::gpu::channel_errors::ChannelErrors;

use super::dma::{RawBacking, RawMapping};
use super::gsp::PciInfo;

/// `DxgkCbRead/WriteDeviceSpace(DeviceHandle, DataType, Buffer, Offset, Length, *Bytes)`.
pub type DeviceSpaceFn =
    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32, u32, *mut u32) -> i32;
const DXGK_WHICHSPACE_CONFIG: u32 = 0;

/// What the boot needs of the adapter. Lives as long as the GSP session that owns it.
pub struct Ga10xOs {
    pub bar0: *mut u8,
    pub bar0_len: usize,
    pub device_handle: *mut c_void,
    pub read_space: Option<DeviceSpaceFn>,
    pub write_space: Option<DeviceSpaceFn>,
    pub(crate) info: PciInfo,
    pub(crate) card: Card,
    pub(crate) monitor: super::Monitor,
}

/// Which card it is, for what the session tells the rest of the driver. Zero-valid: none.
#[derive(Clone, Copy)]
pub struct Card {
    /// `ProbedIdentity::card`.
    pub number: u8,
    pub pci_bus: u32,
    /// Where channels are noted that GSP-RM has shut down. It outlives the session.
    pub errors: *const ChannelErrors,
}

/// [`Card::number`] of the card behind `pci`.
pub(crate) fn card_number(pci: *mut c_void) -> u8 {
    os(pci).map_or(0, |o| o.card.number)
}

fn os<'a>(pci: *mut c_void) -> Option<&'a Ga10xOs> {
    if pci.is_null() {
        None
    } else {
        Some(unsafe { &*pci.cast::<Ga10xOs>() })
    }
}

// ---- registers --------------------------------------------------------------------------

pub unsafe fn nv_rs_pci_read32_irq(pci: *mut c_void, offset: u64, value: *mut u32) -> i32 {
    let Some(o) = os(pci) else { return -19 };
    if value.is_null() || offset & 3 != 0 || offset + 4 > o.bar0_len as u64 {
        return -22;
    }
    unsafe { *value = ptr::read_volatile(o.bar0.add(offset as usize).cast::<u32>()) };
    0
}

pub unsafe fn nv_rs_pci_write32_irq(pci: *mut c_void, offset: u64, value: u32) -> i32 {
    let Some(o) = os(pci) else { return -19 };
    if offset & 3 != 0 || offset + 4 > o.bar0_len as u64 {
        return -22;
    }
    unsafe { ptr::write_volatile(o.bar0.add(offset as usize).cast::<u32>(), value) };
    0
}

pub unsafe fn nv_rs_pci_write32_unless_suspend_revoked(
    pci: *mut c_void,
    offset: u64,
    value: u32,
) -> i32 {
    unsafe { nv_rs_pci_write32_irq(pci, offset, value) }
}

pub unsafe fn nv_rs_pci_widen_dma(_pci: *mut c_void, _bits: u32) -> i32 {
    0
}

pub unsafe fn nv_rs_ga10x_cfg_read32(pci: *mut c_void, offset: u32, value: *mut u32) -> i32 {
    let Some(o) = os(pci) else { return -19 };
    let Some(f) = o.read_space else { return -95 };
    let mut v = 0u32;
    let mut n = 0u32;
    let st = unsafe {
        f(
            o.device_handle,
            DXGK_WHICHSPACE_CONFIG,
            (&raw mut v).cast(),
            offset,
            4,
            &mut n,
        )
    };
    if st < 0 || n != 4 {
        return -5;
    }
    if !value.is_null() {
        unsafe { *value = v };
    }
    0
}

pub unsafe fn nv_rs_ga10x_cfg_write32(pci: *mut c_void, offset: u32, value: u32) -> i32 {
    let Some(o) = os(pci) else { return -19 };
    let Some(f) = o.write_space else { return -95 };
    let mut v = value;
    let mut n = 0u32;
    let st = unsafe {
        f(
            o.device_handle,
            DXGK_WHICHSPACE_CONFIG,
            (&raw mut v).cast(),
            offset,
            4,
            &mut n,
        )
    };
    if st < 0 || n != 4 {
        -5
    } else {
        0
    }
}

pub(crate) unsafe fn nv_rs_ga10x_pci_info(pci: *mut c_void, info: *mut PciInfo) -> i32 {
    let Some(o) = os(pci) else { return -19 };
    if info.is_null() {
        return -22;
    }
    unsafe { *info = o.info };
    0
}

pub unsafe fn nv_rs_ga10x_fill_acpi_sysinfo(_pci: *mut c_void, _sysinfo: *mut u8, _len: u32) {}

pub unsafe fn nv_rs_pci_gpu_id(_pci: *mut c_void) -> u32 {
    0x100
}

pub unsafe fn nv_rs_pci_bdf(
    _pci: *mut c_void,
    domain: *mut u16,
    bus: *mut u8,
    dev: *mut u8,
    func: *mut u8,
) -> bool {
    unsafe {
        if !domain.is_null() {
            *domain = 0
        }
        if !bus.is_null() {
            *bus = 0
        }
        if !dev.is_null() {
            *dev = 0
        }
        if !func.is_null() {
            *func = 0
        }
    }
    true
}

// ---- time and memory --------------------------------------------------------------------

pub unsafe fn nv_rs_os_busy_us(microseconds: u32) {
    unsafe { KeStallExecutionProcessor(microseconds) };
}

pub unsafe fn nv_rs_os_sleep_us(microseconds: u32) {
    // Relative interval in 100 ns units (negative = relative). StartDevice runs at PASSIVE_LEVEL.
    let t = -(i64::from(microseconds.max(1)) * 10);
    unsafe {
        let _ = KeDelayExecutionThread(0, 0, &t);
    }
}

pub unsafe fn nv_rs_clock_monotonic_ns() -> u64 {
    unsafe { KeQueryUnbiasedInterruptTime() }.saturating_mul(100)
}

pub unsafe fn nv_rs_clock_store_alloc(bytes: usize) -> *mut c_void {
    // ExAllocatePool2 zeroes unless POOL_FLAG_UNINITIALIZED is given.
    unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, bytes.max(1), NVWIN_POOL_TAG) }
}

pub unsafe fn nv_rs_clock_store_free(pointer: *mut c_void) -> i32 {
    if !pointer.is_null() {
        unsafe { ExFreePoolWithTag(pointer, NVWIN_POOL_TAG) };
    }
    0
}

// ---- firmware and provenance ------------------------------------------------------------

pub unsafe fn nv_rs_firmware_release(handle: *mut c_void) {
    super::fw::release(handle);
}

pub unsafe fn nv_rs_provenance_begin(_pci: *mut c_void, _generation: u64) -> u64 {
    0
}

pub unsafe fn nv_rs_provenance_staged(
    _pci: *mut c_void,
    _attempt: u64,
    _role: u32,
    _handle: *const c_void,
    _version: *const u8,
    _version_len: u32,
) {
}

// ---- logging ----------------------------------------------------------------------------

fn text_of(what: *const u8) -> &'static [u8] {
    if what.is_null() {
        return b"";
    }
    let mut n = 0usize;
    while n < 160 && unsafe { *what.add(n) } != 0 {
        n += 1;
    }
    unsafe { core::slice::from_raw_parts(what, n) }
}

pub unsafe fn nv_rs_ga10x_note(_pci: *mut c_void, what: *const u8, a: u64, b: u64, c: u64, d: u64) {
    klog::record_str(b"G10", text_of(what));
    klog::record(b"G10v", a, b, c, d);
}

pub unsafe fn nv_rs_ga10x_error(pci: *mut c_void, what: *const u8, a: u64, b: u64, c: u64, d: u64) {
    klog::record_str(b"G10ERR", text_of(what));
    if text_of(what).windows(12).any(|w| w == b"RC triggered") {
        // SAFETY: null, or it outlives the session.
        if let Some(errors) = os(pci).and_then(|o| unsafe { o.card.errors.as_ref() }) {
            errors.report(a as u32, b as u32, c as u32, d);
        }
    }
    klog::record(b"G10ERRv", a, b, c, d);
}

pub unsafe fn nv_rs_ga10x_text(
    _pci: *mut c_void,
    what: *const u8,
    a: u32,
    b: u32,
    c: u32,
    text: *const u8,
    len: u32,
) {
    klog::record_str(b"G10t", text_of(what));
    klog::record(b"G10tv", u64::from(a), u64::from(b), u64::from(c), 0);
    if !text.is_null() && len != 0 {
        let s = unsafe { core::slice::from_raw_parts(text, (len as usize).min(160)) };
        klog::record_str(b"G10tx", s);
    }
}

// ---- options the Linux module reads from module parameters: all off -------------------

/// Full-rate FP32-accumulate tensor cores. The core writes the two selectors only when the card's own gate already
/// accepts CPU writes (a pre-boot tool opened it) and they are not at full rate yet; else it only reads.
pub unsafe fn nv_rs_unlock_ada_tensor() -> bool {
    true
}
/// Klog `G10tens`: status (1 set now, 2 already full rate, 3 gate closed, 4 other chip, 5 bus error), gate, SS0, SS1.
pub unsafe fn nv_rs_ada_tensor_unlock_log(_gpu_id: u32, status: u8, plm: u32, ss0: u32, ss1: u32) {
    crate::klog::record(
        b"G10tens",
        u64::from(status),
        u64::from(plm),
        u64::from(ss0),
        u64::from(ss1),
    );
}
/// Klog `G10rate`: 0 unknown, 1 half, 2 full rate.
pub unsafe fn nv_rs_rmapi_set_tensor_fp32_rate(_gpu_id: u32, rate: u8) {
    crate::klog::record(b"G10rate", u64::from(rate), 0, 0, 0);
}
pub unsafe fn nv_rs_dyn_bar1_p2p() -> bool {
    false
}
pub unsafe fn nv_rs_unpriv_profiling() -> bool {
    false
}
pub unsafe fn nv_rs_disable_ecc() -> bool {
    false
}
pub unsafe fn nv_rs_ga100_hbm_ndiv() -> u32 {
    0
}
pub unsafe fn nv_rs_ga100_hbm_ndiv_map_copy(_out: *mut u8, _cap: usize) -> usize {
    0
}
pub unsafe fn nv_rs_hbm_clock_arch_log(
    _arch_id: u32,
    _from_khz: u32,
    _to_khz: u32,
    _from_ndiv: u32,
    _to_ndiv: u32,
    _lock_us: u32,
) {
}
pub unsafe fn nv_rs_rmapi_engine_events_later() {}

// ---- GSP-RM image under a radix3 table (nvdriver `gsp_dma_adapter.c`) -------------------

const GSP_PAGE: usize = 0x1000;
/// Data is staged in contiguous runs of this many bytes (256 GSP pages).
const RUN_BYTES: usize = 1 << 20;
const MAX_RUNS: usize = 256;
const MAX_TABLE_PAGES: usize = 130;

struct Radix3 {
    runs: [Option<DmaAllocation>; MAX_RUNS],
    tables: [Option<DmaAllocation>; MAX_TABLE_PAGES],
}

impl Radix3 {
    /// Physical address of a page of the data.
    fn page(&self, page: usize) -> u64 {
        let at = page * GSP_PAGE;
        self.runs[at / RUN_BYTES]
            .as_ref()
            .map_or(0, |d| d.phys_addr() + (at % RUN_BYTES) as u64)
    }
}

/// Test switch (`C:\\Windows\\Temp\\nvwin_ga10x_dma32`, read once per boot attempt by `boot_live`): keep every
/// GA10x DMA page below 4 GiB. The only 620.85.02 GSP_INIT that answered had all its pages there.
pub static DMA32: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn alloc_dma(bytes: usize) -> Option<DmaAllocation> {
    if DMA32.load(core::sync::atomic::Ordering::Relaxed) {
        return unsafe { DmaAllocation::alloc_coherent(bytes, 0xffff_ffff) };
    }
    unsafe {
        DmaAllocation::alloc_coherent(bytes, 0xffff_ffff_ffff)
            .or_else(|| DmaAllocation::alloc_coherent(bytes, DEFAULT_DMA_MAX_PHYS))
    }
}

/// Without data (`fw` null) the pages are blank, for GSP-RM to write into. They are write-combined then, so no old line of a
/// cache lands on what GSP-RM has written.
pub unsafe fn nv_rs_gsp_radix3_alloc(
    _pci: *mut c_void,
    fw: *const u8,
    len: usize,
    out_lvl0: *mut u64,
    out_handle: *mut *mut c_void,
) -> i32 {
    if len == 0 || out_lvl0.is_null() || out_handle.is_null() {
        return -22;
    }
    let pages = len.div_ceil(GSP_PAGE);
    let last = pages - 1;
    if (last >> 27) != 0 {
        return -27;
    }
    let n_lvl1 = (last >> 18) + 1;
    let n_lvl2 = (last >> 9) + 1;
    let runs = len.div_ceil(RUN_BYTES);
    if runs > MAX_RUNS || 1 + n_lvl1 + n_lvl2 > MAX_TABLE_PAGES {
        return -27;
    }
    let r = unsafe { nv_rs_clock_store_alloc(core::mem::size_of::<Radix3>()) }.cast::<Radix3>();
    if r.is_null() {
        return -12;
    }
    // Pool memory is zeroed: every Option starts None.
    let rr = unsafe { &mut *r };
    let src = (!fw.is_null()).then(|| unsafe { core::slice::from_raw_parts(fw, len) });
    for i in 0..runs {
        let off = i * RUN_BYTES;
        let n = (len - off).min(RUN_BYTES);
        let bytes = n.div_ceil(GSP_PAGE) * GSP_PAGE;
        let run = match src {
            Some(_) => alloc_dma(bytes),
            None => unsafe { DmaAllocation::alloc_write_combined(bytes, 0xffff_ffff_ffff) },
        };
        let Some(mut d) = run else {
            unsafe { free_radix3(r) };
            return -12;
        };
        if let Some(src) = src {
            unsafe { ptr::copy_nonoverlapping(src[off..off + n].as_ptr(), d.as_mut_ptr(), n) };
        }
        rr.runs[i] = Some(d);
    }
    // tables[0] = lvl0, [1..=n_lvl1] = lvl1, then lvl2.
    for t in 0..1 + n_lvl1 + n_lvl2 {
        let Some(d) = alloc_dma(GSP_PAGE) else {
            unsafe { free_radix3(r) };
            return -12;
        };
        rr.tables[t] = Some(d);
    }
    let tbl = |rr: &mut Radix3, t: usize| -> (*mut u64, u64) {
        let d = rr.tables[t].as_mut().unwrap();
        (d.as_mut_ptr().cast::<u64>(), d.phys_addr())
    };
    for i in 0..n_lvl2 {
        let (pt, _) = tbl(rr, 1 + n_lvl1 + i);
        for j in 0..512 {
            let p = i * 512 + j;
            if p >= pages {
                break;
            }
            let a = rr.page(p);
            unsafe { ptr::write_volatile(pt.add(j), a) };
        }
    }
    for i in 0..n_lvl1 {
        let (pt, _) = tbl(rr, 1 + i);
        for j in 0..512 {
            let l2 = i * 512 + j;
            if l2 >= n_lvl2 {
                break;
            }
            let (_, a) = tbl(rr, 1 + n_lvl1 + l2);
            unsafe { ptr::write_volatile(pt.add(j), a) };
        }
    }
    let (l0, l0_phys) = tbl(rr, 0);
    for i in 0..n_lvl1 {
        let (_, a) = tbl(rr, 1 + i);
        unsafe { ptr::write_volatile(l0.add(i), a) };
    }
    unsafe {
        *out_lvl0 = l0_phys;
        *out_handle = r.cast();
    }
    0
}

unsafe fn free_radix3(r: *mut Radix3) {
    if r.is_null() {
        return;
    }
    unsafe {
        ptr::drop_in_place(r);
        nv_rs_clock_store_free(r.cast());
    }
}

/// Physical address of a page of the data. `handle` is live, `page` below the number of its pages.
pub unsafe fn nv_rs_gsp_radix3_page(handle: *mut c_void, page: usize) -> u64 {
    unsafe { &*handle.cast::<Radix3>() }.page(page)
}

pub unsafe fn nv_rs_gsp_radix3_free(handle: *mut c_void) {
    unsafe { free_radix3(handle.cast()) };
}

pub unsafe fn nv_rs_gsp_radix3_abandon_pci(_handle: *mut c_void) {}

// ---- DMA backend (nvdriver `kernel/dma.rs` C side) ---------------------------------------

/// One context per GSP session; allocations are individual [`DmaAllocation`]s.
pub(crate) unsafe fn nv_rs_dma_context_create(
    _pci: *mut c_void,
    _bits: u32,
    result: *mut *mut c_void,
) -> i32 {
    if result.is_null() {
        return -22;
    }
    // Any non-null token: the backend keeps no per-context state.
    unsafe { *result = 1usize as *mut c_void };
    0
}
pub(crate) unsafe fn nv_rs_dma_context_create_dev(
    dev: *mut c_void,
    bits: u32,
    result: *mut *mut c_void,
) -> i32 {
    unsafe { nv_rs_dma_context_create(dev, bits, result) }
}
pub(crate) unsafe fn nv_rs_dma_context_close(_ctx: *mut c_void) -> i32 {
    0
}
pub(crate) unsafe fn nv_rs_dma_context_force_close(_ctx: *mut c_void, freed: *mut u32) -> i32 {
    if !freed.is_null() {
        unsafe { *freed = 0 };
    }
    0
}
pub(crate) unsafe fn nv_rs_dma_context_leaked(_ctx: *mut c_void) {}
pub(crate) unsafe fn nv_rs_dma_context_abandon_pci(_ctx: *mut c_void) -> i32 {
    0
}

pub(crate) unsafe fn nv_rs_dma_allocate(
    _ctx: *mut c_void,
    bytes: u64,
    alignment: u64,
    result: *mut RawBacking,
) -> i32 {
    if result.is_null() || bytes == 0 || alignment > GSP_PAGE as u64 * 16 {
        return -22;
    }
    let size = (bytes as usize).div_ceil(GSP_PAGE) * GSP_PAGE;
    let Some(mut d) = alloc_dma(size) else {
        return -12;
    };
    let va = d.as_mut_ptr();
    let phys = d.phys_addr();
    if alignment > 1 && phys % alignment != 0 {
        return -22;
    }
    let boxed = unsafe { nv_rs_clock_store_alloc(core::mem::size_of::<DmaAllocation>()) }
        .cast::<DmaAllocation>();
    if boxed.is_null() {
        return -12;
    }
    unsafe {
        ptr::write(boxed, d);
        *result = RawBacking {
            token: boxed as u64,
            cpu_token: va as u64,
            bytes,
            alignment,
            coherent: 1,
            reserved: 0,
        };
    }
    0
}

fn alloc_of<'a>(b: *const RawBacking) -> Option<&'a mut DmaAllocation> {
    if b.is_null() {
        return None;
    }
    let t = unsafe { (*b).token } as *mut DmaAllocation;
    if t.is_null() {
        None
    } else {
        Some(unsafe { &mut *t })
    }
}

pub(crate) unsafe fn nv_rs_dma_map(
    _ctx: *mut c_void,
    backing: *const RawBacking,
    result: *mut RawMapping,
) -> i32 {
    let Some(d) = alloc_of(backing) else {
        return -22;
    };
    if result.is_null() {
        return -22;
    }
    unsafe {
        *result = RawMapping {
            token: (*backing).token,
            address: d.phys_addr(),
            bytes: (*backing).bytes,
        };
    }
    0
}
pub(crate) unsafe fn nv_rs_dma_unmap(
    _ctx: *mut c_void,
    _b: *const RawBacking,
    _m: *const RawMapping,
) -> i32 {
    0
}
pub(crate) unsafe fn nv_rs_dma_release(_ctx: *mut c_void, backing: *const RawBacking) -> i32 {
    if backing.is_null() {
        return -22;
    }
    let t = unsafe { (*backing).token } as *mut DmaAllocation;
    if !t.is_null() {
        unsafe {
            ptr::drop_in_place(t);
            nv_rs_clock_store_free(t.cast());
        }
    }
    0
}

fn span(backing: *const RawBacking, offset: u64, bytes: u64) -> Option<*mut u8> {
    let d = alloc_of(backing)?;
    let total = unsafe { (*backing).bytes };
    if offset.checked_add(bytes)? > total {
        return None;
    }
    Some(unsafe { d.as_mut_ptr().add(offset as usize) })
}

pub(crate) unsafe fn nv_rs_dma_read(
    _ctx: *mut c_void,
    backing: *const RawBacking,
    offset: u64,
    destination: *mut u8,
    bytes: u64,
) -> i32 {
    let Some(p) = span(backing, offset, bytes) else {
        return -22;
    };
    unsafe { ptr::copy_nonoverlapping(p, destination, bytes as usize) };
    0
}
pub(crate) unsafe fn nv_rs_dma_write(
    _ctx: *mut c_void,
    backing: *const RawBacking,
    offset: u64,
    source: *const u8,
    bytes: u64,
) -> i32 {
    let Some(p) = span(backing, offset, bytes) else {
        return -22;
    };
    unsafe { ptr::copy_nonoverlapping(source, p, bytes as usize) };
    0
}
pub(crate) unsafe fn nv_rs_dma_read_word(
    _ctx: *mut c_void,
    b: *const RawBacking,
    _m: *const RawMapping,
    offset: u64,
    value: *mut u32,
) -> i32 {
    let Some(p) = span(b, offset, 4) else {
        return -22;
    };
    unsafe { *value = ptr::read_volatile(p.cast::<u32>()) };
    0
}
pub(crate) unsafe fn nv_rs_dma_write_word(
    _ctx: *mut c_void,
    b: *const RawBacking,
    _m: *const RawMapping,
    offset: u64,
    value: u32,
) -> i32 {
    let Some(p) = span(b, offset, 4) else {
        return -22;
    };
    unsafe { ptr::write_volatile(p.cast::<u32>(), value) };
    0
}
pub(crate) unsafe fn nv_rs_dma_cpu_ptr(
    _ctx: *mut c_void,
    b: *const RawBacking,
    _m: *const RawMapping,
    cpu_out: *mut *mut c_void,
    bytes_out: *mut u64,
) -> i32 {
    let Some(p) = span(b, 0, 0) else { return -22 };
    unsafe {
        *cpu_out = p.cast();
        *bytes_out = (*b).bytes;
    }
    0
}
pub(crate) unsafe fn nv_rs_dma_flush_sysmem(
    _context: *mut c_void,
    _backing: *const RawBacking,
) -> i32 {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    0
}
pub(crate) unsafe fn nv_rs_dma_sync_device(
    _ctx: *mut c_void,
    _b: *const RawBacking,
    _m: *const RawMapping,
    _offset: u64,
    _bytes: u64,
) -> i32 {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    0
}
pub(crate) unsafe fn nv_rs_dma_sync_cpu(
    _ctx: *mut c_void,
    _b: *const RawBacking,
    _m: *const RawMapping,
    _offset: u64,
    _bytes: u64,
) -> i32 {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    0
}

/// Zeroed non-paged pool block for `T` (valid all-zero types only).
pub fn nv_rs_clock_store_alloc_typed<'a, T>() -> Option<&'a mut T> {
    let p = unsafe { nv_rs_clock_store_alloc(core::mem::size_of::<T>()) }.cast::<T>();
    if p.is_null() {
        None
    } else {
        Some(unsafe { &mut *p })
    }
}
