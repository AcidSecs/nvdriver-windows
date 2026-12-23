//! Room for the stock driver next to this one, so that each card of a PC can run its own.
//!
//! `nvlddmkm.sys` makes `\Device\NvAdminDevice` and `\DosDevices\NvAdminDevice` in its `DriverEntry`, which ends with an error when
//! one of the names is taken (621.47: `1419969c0`, called from `1418b3734`). Windows then shows code 37 for its card. So the
//! control device of this driver has a name of its own. Only the link has NVIDIA's name, for CUDA and for tools, and it goes when
//! Windows loads the file of the stock driver, which is before its `DriverEntry` runs.

use crate::klog;
use crate::nt::{
    Handle, IoCreateSymbolicLink, IoDeleteSymbolicLink, PsRemoveLoadImageNotifyRoutine,
    PsSetLoadImageNotifyRoutine, Pvoid, RtlInitUnicodeString, UnicodeString,
};
use core::sync::atomic::{AtomicBool, Ordering};
use nv_win_abi::NtStatus;

/// The link has NVIDIA's name, and it is ours.
static LINKED: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static STOCK_LINK: [u16; 32] = crate::admin::utf16z(br"\DosDevices\NvAdminDevice");

/// Gives `device` NVIDIA's name, too, until the stock driver comes. Not when that one is there already, or another image of
/// this driver has the name.
///
/// # Safety
/// PASSIVE_LEVEL. `leave` has to run before the image unloads.
pub unsafe fn enter(device: &UnicodeString) {
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut link = UnicodeString::empty();
    unsafe { RtlInitUnicodeString(&mut link, STOCK_LINK.as_ptr()) };
    if unsafe { IoCreateSymbolicLink(&link, device) } < 0 {
        WATCHING.store(false, Ordering::Release);
        return;
    }
    LINKED.store(true, Ordering::Release);
    let status = unsafe { PsSetLoadImageNotifyRoutine(on_load) };
    if status < 0 {
        // Nobody would tell when the stock driver comes.
        klog::record(b"StockNtf", status as u32 as u64, 0, 0, 0);
        give_up();
        WATCHING.store(false, Ordering::Release);
    }
}

/// Takes everything back. On return no callback runs any more.
///
/// # Safety
/// PASSIVE_LEVEL, with none of our locks held.
pub unsafe fn leave() {
    if WATCHING.swap(false, Ordering::AcqRel) {
        let status = unsafe { PsRemoveLoadImageNotifyRoutine(on_load) };
        debug_assert!(NtStatus(status).is_success());
        give_up();
    }
}

fn give_up() -> bool {
    let ours = LINKED.swap(false, Ordering::AcqRel);
    if ours {
        let mut link = UnicodeString::empty();
        // SAFETY: a constant string, and the link was made by this image.
        unsafe {
            RtlInitUnicodeString(&mut link, STOCK_LINK.as_ptr());
            IoDeleteSymbolicLink(&link);
        }
    }
    ours
}

/// Runs at PASSIVE_LEVEL for each file that Windows maps, before any of its code runs. `process` is 0 for a driver.
unsafe extern "system" fn on_load(name: *const UnicodeString, process: Handle, _info: Pvoid) {
    if !process.is_null() || !LINKED.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: Windows keeps the name valid during the call.
    let Some(name) = (unsafe { name.as_ref() }) else {
        return;
    };
    if name.buffer.is_null() {
        return;
    }
    let path = unsafe { core::slice::from_raw_parts(name.buffer, usize::from(name.length) / 2) };
    if nv_win_core::neighbour::is_stock_driver(path) && give_up() {
        klog::record(b"StockLd", 1, 0, 0, 0);
    }
}
