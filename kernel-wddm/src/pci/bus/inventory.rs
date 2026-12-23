//! 141901C60 and 14197DDC0. One PCI enumeration before WDDM
//! registration. No reference or borrowed pointer escapes the scan.
use super::{Bus, ADDRESS, BUS_NUMBER, TAG};
use crate::nt::{
    DeviceObject, DriverObject, ExAllocatePool2, ExFreePoolWithTag, IoEnumerateDeviceObjectList,
    IoGetAttachedDeviceReference, IoGetDeviceAttachmentBaseRef, IoGetDeviceObjectPointer,
    IoGetDeviceProperty, ObfDereferenceObject, UnicodeString, POOL_FLAG_NON_PAGED,
};
use core::{
    mem::{offset_of, size_of},
    ptr::{from_mut, null_mut, NonNull},
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};
use nv_win_abi::NtStatus;
use nv_win_core::gpu::pci_inventory::{Bridge, Inventory, Property, Provider};

const _: () = {
    assert!(offset_of!(DeviceObject, driver_object) == 8);
    assert!(offset_of!(DeviceObject, flags) == 0x30);
    assert!(size_of::<*mut DeviceObject>() == 8);
};
const TOO_SMALL: i32 = 0xc0000023u32 as i32;
const ENUMERATED: u32 = 0x1000;
static DIAGNOSTICS: AtomicU32 = AtomicU32::new(0);
static SELECTED: AtomicU64 = AtomicU64::new(0);
// DriverEntry is the sole owner. Keep the display headers out of
// the kernel stack, and publish only the immutable four-word selection.
static mut INVENTORY: Inventory = Inventory::EMPTY;

/// `text` begins with `want`, in any case.
fn starts_with(mut text: impl Iterator<Item = u16>, want: &[u8]) -> bool {
    want.iter().all(|w| {
        text.next()
            .is_some_and(|c| c < 0x80 && (c as u8).eq_ignore_ascii_case(w))
    })
}

/// Whether `driver` is an image of this driver: its name begins with `\Driver\nvdriver`.
pub(crate) unsafe fn is_this_driver(driver: *const DriverObject) -> bool {
    let Some(driver) = (unsafe { driver.as_ref() }) else {
        return false;
    };
    let name = &driver.driver_name;
    if name.buffer.is_null() {
        return false;
    }
    let text = unsafe { core::slice::from_raw_parts(name.buffer, usize::from(name.length) / 2) };
    starts_with(text.iter().copied(), br"\Driver\nvdriver")
}

/// How many NVIDIA display adapters come before the one on PCI bus `own`. User mode keeps one
/// table for all of them, and two adapters that give the same slot hide each other. Started ones
/// that another driver runs own the first slots; ours follow in the order of their bus, whichever
/// image runs them.
///
/// A started one is a PCI device whose hardware id begins with `PCI\VEN_10DE`, whose setup class
/// is `Display`, and that has a video function device on top of the stack. Disabled or driverless
/// cards are not counted.
///
/// # Safety
/// PASSIVE_LEVEL only.
pub(crate) unsafe fn adapters_before(own: u32) -> u32 {
    // Hardware id lists run to several hundred bytes: keep them off the kernel stack.
    struct Text(NonNull<[u16; 512]>);
    impl Drop for Text {
        fn drop(&mut self) {
            unsafe { ExFreePoolWithTag(self.0.as_ptr().cast(), TAG) };
        }
    }
    fn starts(buf: &[u16], used: u32, want: &[u8]) -> bool {
        starts_with(buf.iter().copied().take(used as usize / 2), want)
    }
    let pool = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<[u16; 512]>(), TAG) };
    let Some(mut text) = NonNull::new(pool.cast()).map(Text) else {
        return 0;
    };
    let buf: &mut [u16; 512] = unsafe { text.0.as_mut() };
    let Some(mut list) = List::enumerate() else {
        return 0;
    };
    let mut count = 0;
    for i in 0..list.count {
        if let Some(d) = list.at(i) {
            let pdo = d.as_ptr();
            if unsafe { (*pdo).flags } & ENUMERATED != 0 {
                buf.fill(0);
                let mut used = 0u32;
                // DevicePropertyHardwareID = 1, DevicePropertyClassName = 5.
                let id = unsafe {
                    IoGetDeviceProperty(pdo, 1, 1024, buf.as_mut_ptr().cast(), &mut used)
                };
                let nvidia = id >= 0 && starts(buf, used, br"PCI\VEN_10DE");
                if nvidia {
                    buf.fill(0);
                    used = 0;
                    let class = unsafe {
                        IoGetDeviceProperty(pdo, 5, 1024, buf.as_mut_ptr().cast(), &mut used)
                    };
                    if class >= 0 && starts(buf, used, b"Display") {
                        let top = unsafe { IoGetAttachedDeviceReference(pdo) };
                        if !top.is_null() {
                            // A started display stack ends in the miniport FDO
                            // (FILE_DEVICE_VIDEO). A disabled card ends in the PDO or
                            // in the ACPI filter above it.
                            if top != pdo && unsafe { (*top).device_type } == 0x23 {
                                let mut bus = u32::MAX;
                                let at = from_mut(&mut bus).cast();
                                let read = unsafe {
                                    IoGetDeviceProperty(pdo, BUS_NUMBER, 4, at, &mut used)
                                };
                                let lower = read >= 0 && bus < own;
                                if lower || !unsafe { is_this_driver((*top).driver_object) } {
                                    count += 1;
                                }
                            }
                            unsafe { ObfDereferenceObject(top.cast()) };
                        }
                    }
                }
            }
        }
        list.release(i);
    }
    count
}

pub(crate) fn bridge() -> Bridge {
    let b = SELECTED.load(Ordering::Acquire);
    Bridge {
        vendor: b as u16,
        device: (b >> 16) as u16,
        subvendor: (b >> 32) as u16,
        subdevice: (b >> 48) as u16,
    }
}

/// # Safety
/// Serialized DriverEntry at PASSIVE_LEVEL before any registration.
pub(crate) unsafe fn initialize() -> NtStatus {
    let inventory = unsafe { &mut *(&raw mut INVENTORY) };
    let status = inventory.scan(&mut Pci::default());
    if status == NtStatus::SUCCESS {
        let b = inventory.bridge;
        SELECTED.store(
            u64::from(b.vendor)
                | (u64::from(b.device) << 16)
                | (u64::from(b.subvendor) << 32)
                | (u64::from(b.subdevice) << 48),
            Ordering::Release,
        );
    }
    status
}

/// The counted string has exactly 21 UTF-16 units, without a trailing
/// NUL. Every five-digit suffix overflows the stock formatter.
fn name(mut i: u32) -> [u16; 21] {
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

struct Bottom(NonNull<DeviceObject>);
impl Drop for Bottom {
    fn drop(&mut self) {
        unsafe { ObfDereferenceObject(self.0.as_ptr().cast()) };
    }
}
impl Bottom {
    #[inline(never)]
    fn first() -> Option<Self> {
        for i in 0..10_000 {
            let mut text = name(i);
            let path = UnicodeString {
                length: 42,
                maximum_length: 42,
                buffer: text.as_mut_ptr(),
            };
            let mut file = null_mut();
            let mut device = null_mut();
            let status =
                unsafe { IoGetDeviceObjectPointer(&path, 0x80000000, &mut file, &mut device) };
            if status < 0 {
                continue;
            }
            let base = if device.is_null() {
                None
            } else {
                NonNull::new(unsafe { IoGetDeviceAttachmentBaseRef(device) }).map(Self)
            };
            if !file.is_null() {
                unsafe { ObfDereferenceObject(file.cast()) };
            }
            return base;
        }
        None
    }
    fn driver(&self) -> Option<NonNull<DriverObject>> {
        NonNull::new(unsafe { (*self.0.as_ptr()).driver_object })
    }
}

struct List {
    data: NonNull<*mut DeviceObject>,
    count: usize,
}
impl List {
    #[inline(never)]
    fn enumerate() -> Option<Self> {
        // Hold the extra device reference while using DriverObject.
        let base = Bottom::first()?;
        let driver = base.driver()?.as_ptr();
        let mut n = 0;
        let status = unsafe { IoEnumerateDeviceObjectList(driver, null_mut(), 0, &mut n) };
        if n == 0 || (status < 0 && status != TOO_SMALL) {
            return None;
        }
        let bytes = n.checked_mul(8)?;
        let data = NonNull::new(
            unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, bytes as usize, TAG) }
                .cast::<*mut DeviceObject>(),
        )?;
        // The pool is zeroed. On concurrent list growth the second
        // call can still return referenced devices in the prefix.
        let mut list = Self {
            data,
            count: n as usize,
        };
        let status = unsafe { IoEnumerateDeviceObjectList(driver, data.as_ptr(), bytes, &mut n) };
        if status < 0 || n as usize > list.count {
            return None;
        }
        list.count = n as usize;
        Some(list)
    }
    fn at(&self, i: usize) -> Option<NonNull<DeviceObject>> {
        if i >= self.count {
            return None;
        }
        NonNull::new(unsafe { *self.data.as_ptr().add(i) })
    }
    fn release(&mut self, i: usize) {
        if let Some(device) = self.at(i) {
            unsafe {
                *self.data.as_ptr().add(i) = null_mut();
                ObfDereferenceObject(device.as_ptr().cast());
            }
        }
    }
}
impl Drop for List {
    fn drop(&mut self) {
        for i in 0..self.count {
            self.release(i);
        }
        unsafe { ExFreePoolWithTag(self.data.as_ptr().cast(), TAG) };
    }
}

#[derive(Default)]
pub(super) struct Pci {
    interface: Option<Bus>,
    list: Option<List>,
}
impl Pci {
    fn at(&self, i: usize) -> Option<NonNull<DeviceObject>> {
        self.list.as_ref()?.at(i)
    }
}

impl Provider for Pci {
    fn begin(&mut self) -> Option<usize> {
        self.list = List::enumerate();
        Some(self.list.as_ref()?.count)
    }
    fn allow_missing(&mut self) -> bool {
        // Physical PCI driver. The alternate non-PCI mode at 1400F89F0
        // is not established for this provider.
        false
    }
    fn enumerated(&self, i: usize) -> bool {
        self.at(i)
            .is_some_and(|d| unsafe { (*d.as_ptr()).flags & ENUMERATED != 0 })
    }
    fn open(&mut self, i: usize) -> Option<bool> {
        let device = self.at(i)?;
        self.interface = unsafe { Bus::query(device.as_ptr()) };
        let v = unsafe { self.interface.as_ref()?.0.as_ref() };
        Some(v.get.is_some() && v.set.is_some())
    }
    fn config(&mut self, _: usize, out: &mut [u8; 256]) -> bool {
        self.interface.as_ref().is_some_and(|v| v.read(0, out))
    }
    fn property(&mut self, i: usize, key: Property) -> Option<u32> {
        let device = self.at(i)?;
        let k = match key {
            Property::Bus => BUS_NUMBER,
            Property::Address => ADDRESS,
        };
        let mut out = 0u32;
        let mut used = 0;
        let status = unsafe {
            IoGetDeviceProperty(device.as_ptr(), k, 4, from_mut(&mut out).cast(), &mut used)
        };
        (status >= 0).then_some(out)
    }
    fn close(&mut self) {
        self.interface = None;
    }
    fn release(&mut self, i: usize) {
        if let Some(list) = &mut self.list {
            list.release(i);
        }
    }
    fn end(&mut self) {
        self.list = None;
    }
    fn diagnostic(&mut self) {
        DIAGNOSTICS.fetch_add(1, Ordering::Relaxed);
    }
}
