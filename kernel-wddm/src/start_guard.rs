//! A start that takes Windows down is not repeated at once. Otherwise a PC whose driver crashes at its start would crash at
//! every boot.
//!
//! While a card starts, and for one minute after that, it has a file in `C:\Windows\Temp`, `nvwin_start_<PCI bus>.lock`. A
//! start that finds the file knows that the last one was cut off: by a crash, a hang or a power loss. It is refused, once.
//! Windows comes up without this card then, and the start after that one tries again.

use crate::klog;
use crate::nt::{
    Handle, IoStatusBlock, NtStatusRaw, ObjectAttributes, RtlInitUnicodeString, UnicodeString,
    ZwClose, ZwCreateFile, ZwDeleteFile, ZwFlushBuffersFile, FILE_ATTRIBUTE_NORMAL,
    FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, GENERIC_WRITE, OBJ_CASE_INSENSITIVE,
    OBJ_KERNEL_HANDLE,
};
use core::sync::atomic::{AtomicU32, Ordering};
use nv_win_abi::NtStatus;

/// So long after its start a card has proved itself.
pub const PROVED_US: u64 = 60_000_000;

/// The file of one card. Zero-valid.
pub struct StartGuard {
    /// 100h and the PCI bus while there is a file.
    held: AtomicU32,
}

impl StartGuard {
    /// False: the last start of the card on `bus` was cut off, and this one has to fail.
    ///
    /// # Safety
    /// PASSIVE_LEVEL.
    pub unsafe fn enter(&self, bus: u8) -> bool {
        let status = unsafe { make(bus) };
        klog::record(b"StartGrd", u64::from(bus), status as u32 as u64, 0, 0);
        if status == NtStatus::OBJECT_NAME_COLLISION.raw() {
            unsafe { take_away(bus) };
            return false;
        }
        // No file, no guard: a full disk must not cost the card.
        if status >= 0 {
            self.held.store(0x100 | u32::from(bus), Ordering::Release);
        }
        true
    }

    /// The start has proved itself, or the card stops in an orderly way.
    ///
    /// # Safety
    /// PASSIVE_LEVEL.
    pub unsafe fn passed(&self) {
        let held = self.held.swap(0, Ordering::AcqRel);
        if held != 0 {
            unsafe { take_away(held as u8) };
        }
    }
}

/// The NT path of the file for the card on `bus`, with a NUL at its end.
fn path(bus: u8) -> [u16; 40] {
    const PATH: &[u8] = br"\SystemRoot\Temp\nvwin_start_00.lock";
    const DIGITS: usize = br"\SystemRoot\Temp\nvwin_start_".len();
    let mut path: [u16; 40] = crate::admin::utf16z(PATH);
    for (at, shift) in [(DIGITS, 4), (DIGITS + 1, 0)] {
        path[at] = u16::from(b"0123456789abcdef"[usize::from(bus >> shift & 15)]);
    }
    path
}

fn object(name: &mut UnicodeString) -> ObjectAttributes {
    ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root_directory: core::ptr::null_mut(),
        object_name: name,
        attributes: OBJ_CASE_INSENSITIVE | OBJ_KERNEL_HANDLE,
        security_descriptor: core::ptr::null_mut(),
        security_quality_of_service: core::ptr::null_mut(),
    }
}

/// Makes the file, and does not come back before it is on the disk. An error when there is one already.
unsafe fn make(bus: u8) -> NtStatusRaw {
    /// `ZwCreateFile`: only a new file.
    const FILE_CREATE: u32 = 2;
    const FILE_WRITE_THROUGH: u32 = 2;
    let path = path(bus);
    let mut name = UnicodeString::empty();
    unsafe { RtlInitUnicodeString(&mut name, path.as_ptr()) };
    let mut attributes = object(&mut name);
    let mut file: Handle = core::ptr::null_mut();
    let mut done = IoStatusBlock::default();
    let status = unsafe {
        ZwCreateFile(
            &mut file,
            GENERIC_WRITE,
            &mut attributes,
            &mut done,
            core::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            0,
            FILE_CREATE,
            FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE | FILE_WRITE_THROUGH,
            core::ptr::null_mut(),
            0,
        )
    };
    if status >= 0 {
        unsafe {
            ZwFlushBuffersFile(file, &mut done);
            ZwClose(file);
        }
    }
    status
}

unsafe fn take_away(bus: u8) {
    let path = path(bus);
    let mut name = UnicodeString::empty();
    unsafe { RtlInitUnicodeString(&mut name, path.as_ptr()) };
    let status = unsafe { ZwDeleteFile(&mut object(&mut name)) };
    if status < 0 {
        klog::record(b"StartGrd", u64::from(bus), status as u32 as u64, 1, 0);
    }
}

#[cfg(test)]
#[path = "../../tests/miniport/start_guard.rs"]
pub(crate) mod tests;
