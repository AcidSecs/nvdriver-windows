//! Firmware requests of the GA10x boot (`nvdriver` `kernel/firmware_pack.rs` interface).
//!
//! A Linux firmware name such as `nvidia/580.178.04/gsp_ga10x.bin` is read from
//! `\SystemRoot\System32\drivers\nvdriver_fw\nvidia\580.178.04\gsp_ga10x.bin`: the same
//! tree as `/lib/firmware`, staged under the driver directory.

use core::ffi::c_void;
use core::ptr::NonNull;

use crate::firmware::{load_firmware_file, FirmwareBuffer};
use crate::nt::UnicodeString;

pub(crate) struct Requested {
    pub handle: NonNull<c_void>,
    pub data: NonNull<u8>,
    pub size: usize,
}

pub(crate) use nv_rs_core::gpu::gsp_image::FirmwareRequestError as RequestError;

const PREFIX: &[u8] = b"\\SystemRoot\\System32\\drivers\\nvdriver_fw\\";
const MAX_PATH: usize = 160;

/// Loads a NUL-terminated firmware name. The handle is a pool-allocated [`FirmwareBuffer`].
pub(crate) unsafe fn request_cstr(
    _pci: *mut c_void,
    name: *const u8,
) -> Result<Requested, RequestError> {
    if name.is_null() {
        return Err(RequestError::Loader(-22));
    }
    let mut path = [0u16; MAX_PATH];
    let mut n = 0usize;
    for &b in PREFIX {
        path[n] = u16::from(b);
        n += 1;
    }
    let mut i = 0usize;
    loop {
        let b = unsafe { *name.add(i) };
        if b == 0 {
            break;
        }
        if n + 1 >= MAX_PATH || b == b'\\' || (b == b'.' && unsafe { *name.add(i + 1) } == b'.') {
            return Err(RequestError::Loader(-22));
        }
        path[n] = u16::from(if b == b'/' { b'\\' } else { b });
        n += 1;
        i += 1;
    }
    let mut us = UnicodeString {
        length: (n * 2) as u16,
        maximum_length: (MAX_PATH * 2) as u16,
        buffer: path.as_mut_ptr(),
    };
    let fw = match unsafe { load_firmware_file(&mut us) } {
        Ok(f) => f,
        Err(st) => {
            crate::klog::record(b"G10fwNo", u64::from(st.raw() as u32), n as u64, 0, 0);
            return Err(RequestError::Loader(-2));
        }
    };
    let slice = fw.as_slice();
    let (Some(data), size) = (NonNull::new(slice.as_ptr().cast_mut()), slice.len()) else {
        return Err(RequestError::NoData);
    };
    let boxed =
        unsafe { super::os::nv_rs_clock_store_alloc(core::mem::size_of::<FirmwareBuffer>()) }
            .cast::<FirmwareBuffer>();
    let Some(handle) = NonNull::new(boxed) else {
        return Err(RequestError::Loader(-12));
    };
    unsafe { core::ptr::write(boxed, fw) };
    crate::klog::record(b"G10fwOk", size as u64, 0, 0, 0);
    Ok(Requested {
        handle: handle.cast(),
        data,
        size,
    })
}

pub(crate) unsafe fn request_bytes(
    pci: *mut c_void,
    raw: &[u8],
) -> Result<Requested, RequestError> {
    if raw.is_empty() || raw.len() >= 96 {
        return Err(RequestError::Loader(-22));
    }
    let mut buf = [0u8; 96];
    buf[..raw.len()].copy_from_slice(raw);
    unsafe { request_cstr(pci, buf.as_ptr()) }
}

/// Releases a handle [`request_cstr`] returned.
pub(crate) fn release(handle: *mut c_void) {
    if handle.is_null() {
        return;
    }
    let p = handle.cast::<FirmwareBuffer>();
    unsafe {
        core::ptr::drop_in_place(p);
        super::os::nv_rs_clock_store_free(p.cast());
    }
}
