//! The other NVIDIA display adapters of this PC. User mode keeps one table for all of them, with a slot for each: two
//! adapters that give the same slot hide each other. Several drivers can be at work side by side, NVIDIA's own and more
//! than one image of this one, so the slot follows from what is there and not from a counter in one of them.

use crate::nt::{
    DeviceObject, DriverObject, ExAllocatePool2, ExFreePoolWithTag, IoEnumerateDeviceObjectList,
    IoGetAttachedDeviceReference, IoGetDeviceAttachmentBaseRef, IoGetDeviceObjectPointer,
    IoGetDeviceProperty, ObfDereferenceObject, UnicodeString, NVWIN_POOL_TAG, POOL_FLAG_NON_PAGED,
};
use core::mem::size_of;
use core::ptr::{null_mut, NonNull};

/// `STATUS_BUFFER_TOO_SMALL`.
const TOO_SMALL: i32 = 0xc000_0023u32 as i32;
/// `DO_BUS_ENUMERATED_DEVICE`: a device the PCI bus driver found, not one of its own.
const ENUMERATED: u32 = 0x1000;
const FILE_DEVICE_VIDEO: u32 = 0x23;
// `DEVICE_REGISTRY_PROPERTY`.
const HARDWARE_ID: u32 = 1;
const CLASS_NAME: u32 = 5;
const BUS_NUMBER: u32 = 14;

struct Device(NonNull<DeviceObject>);

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { ObfDereferenceObject(self.0.as_ptr().cast()) };
    }
}

/// `\Device\NTPNP_PCI0000` and up: the names of the PCI devices. They end after 21 characters, without a NUL.
fn pci_name(mut i: u32) -> [u16; 21] {
    let mut buf = [0u16; 21];
    for (slot, c) in buf.iter_mut().zip(br"\Device\NTPNP_PCI") {
        *slot = u16::from(*c);
    }
    for slot in buf[17..].iter_mut().rev() {
        *slot = u16::from(b'0') + (i % 10) as u16;
        i /= 10;
    }
    buf
}

/// The lowest device in the stack of any PCI device. It belongs to the PCI bus driver.
fn any_pci_device() -> Option<Device> {
    for i in 0..10_000 {
        let mut text = pci_name(i);
        let path = UnicodeString {
            length: 42,
            maximum_length: 42,
            buffer: text.as_mut_ptr(),
        };
        let (mut file, mut device) = (null_mut(), null_mut());
        if unsafe { IoGetDeviceObjectPointer(&path, 0x8000_0000, &mut file, &mut device) } < 0 {
            continue;
        }
        let base = if device.is_null() {
            None
        } else {
            NonNull::new(unsafe { IoGetDeviceAttachmentBaseRef(device) }).map(Device)
        };
        if !file.is_null() {
            unsafe { ObfDereferenceObject(file.cast()) };
        }
        return base;
    }
    None
}

/// Nonpaged memory, zeroed: the id lists of a device are too long for the kernel stack.
struct Buffer<T>(NonNull<T>);

impl<T> Buffer<T> {
    fn new(bytes: usize) -> Option<Self> {
        let p = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, bytes, NVWIN_POOL_TAG) };
        NonNull::new(p.cast()).map(Self)
    }
}

impl<T> Drop for Buffer<T> {
    fn drop(&mut self) {
        unsafe { ExFreePoolWithTag(self.0.as_ptr().cast(), NVWIN_POOL_TAG) };
    }
}

/// All devices of the PCI bus driver, each with a reference.
struct PciDevices {
    list: Buffer<*mut DeviceObject>,
    count: usize,
}

impl PciDevices {
    fn enumerate() -> Option<Self> {
        let base = any_pci_device()?;
        let driver = unsafe { (*base.0.as_ptr()).driver_object };
        if driver.is_null() {
            return None;
        }
        let mut n = 0u32;
        let status = unsafe { IoEnumerateDeviceObjectList(driver, null_mut(), 0, &mut n) };
        if n == 0 || (status < 0 && status != TOO_SMALL) {
            return None;
        }
        let bytes = n.checked_mul(size_of::<*mut DeviceObject>() as u32)?;
        // When the list grew in between, the references that were taken are still given back.
        let mut all = Self {
            list: Buffer::new(bytes as usize)?,
            count: n as usize,
        };
        let at = all.list.0.as_ptr();
        let status = unsafe { IoEnumerateDeviceObjectList(driver, at, bytes, &mut n) };
        if status < 0 || n as usize > all.count {
            return None;
        }
        all.count = n as usize;
        Some(all)
    }

    fn take(&mut self, i: usize) -> Option<Device> {
        let slot = unsafe { self.list.0.as_ptr().add(i) };
        NonNull::new(unsafe { slot.replace(null_mut()) }).map(Device)
    }
}

impl Drop for PciDevices {
    fn drop(&mut self) {
        for i in 0..self.count {
            drop(self.take(i));
        }
    }
}

fn starts_with(text: impl Iterator<Item = u16>, want: &[u8]) -> bool {
    let mut same = 0;
    for (c, w) in text.zip(want) {
        if c >= 0x80 || !(c as u8).eq_ignore_ascii_case(w) {
            return false;
        }
        same += 1;
    }
    same == want.len()
}

/// Whether text property `id` of `pdo` begins with `want`.
fn property_starts_with(
    pdo: *mut DeviceObject,
    id: u32,
    text: &mut Buffer<[u16; 512]>,
    want: &[u8],
) -> bool {
    let buf = unsafe { text.0.as_mut() };
    let mut used = 0u32;
    let status = unsafe {
        IoGetDeviceProperty(
            pdo,
            id,
            size_of::<[u16; 512]>() as u32,
            buf.as_mut_ptr().cast(),
            &mut used,
        )
    };
    status >= 0 && starts_with(buf.iter().copied().take(used as usize / 2), want)
}

/// Whether `driver` is an image of this driver: its name begins with `\Driver\nvdriver`.
///
/// # Safety
/// `driver` is a loaded driver.
pub unsafe fn is_this_driver(driver: *const DriverObject) -> bool {
    if driver.is_null() {
        return false;
    }
    let name = unsafe { &(*driver).driver_name };
    if name.buffer.is_null() {
        return false;
    }
    let text = unsafe { core::slice::from_raw_parts(name.buffer, name.length as usize / 2) };
    starts_with(text.iter().copied(), br"\Driver\nvdriver")
}

/// How many NVIDIA display adapters come before the one on PCI bus `own`: every started one that another driver runs, for
/// those own the first slots of the table in user mode, and ours on a lower bus, whichever image runs them.
///
/// A started one is a PCI device whose hardware id begins with `PCI\VEN_10DE`, whose setup class is `Display`, and which
/// has a video function device on top of its stack. Disabled cards and cards without a driver do not count.
///
/// # Safety
/// PASSIVE_LEVEL only.
pub unsafe fn adapters_before(own: u32) -> u32 {
    let (Some(mut text), Some(mut all)) = (
        Buffer::new(size_of::<[u16; 512]>()),
        PciDevices::enumerate(),
    ) else {
        return 0;
    };
    let mut before = 0;
    for i in 0..all.count {
        let Some(device) = all.take(i) else {
            continue;
        };
        let pdo = device.0.as_ptr();
        if unsafe { (*pdo).flags } & ENUMERATED == 0
            || !property_starts_with(pdo, HARDWARE_ID, &mut text, br"PCI\VEN_10DE")
            || !property_starts_with(pdo, CLASS_NAME, &mut text, b"Display")
        {
            continue;
        }
        let Some(top) = NonNull::new(unsafe { IoGetAttachedDeviceReference(pdo) }).map(Device)
        else {
            continue;
        };
        // The stack of a disabled card ends in the device of the bus driver or in the ACPI filter above it.
        let top = top.0.as_ptr();
        if top == pdo || unsafe { (*top).device_type } != FILE_DEVICE_VIDEO {
            continue;
        }
        let (mut bus, mut used) = (u32::MAX, 0u32);
        let status = unsafe {
            IoGetDeviceProperty(
                pdo,
                BUS_NUMBER,
                4,
                core::ptr::from_mut(&mut bus).cast(),
                &mut used,
            )
        };
        let lower = status >= 0 && bus < own;
        if lower || !unsafe { is_this_driver((*top).driver_object) } {
            before += 1;
        }
    }
    before
}
