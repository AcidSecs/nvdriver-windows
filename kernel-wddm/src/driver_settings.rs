//! Read-only driver settings. All registry and version calls run in
//! DriverEntry at PASSIVE_LEVEL. No key or DriverEntry pointer survives
//! the call. Per-adapter copies are immutable after AddDevice.
use crate::dma::policy::{Isolation, Models, Platform, Windows};
use crate::nt::{
    DriverObject, Handle, IoOpenDriverRegistryKey, ObjectAttributes, OsVersionInfoEx,
    RtlGetVersion, UnicodeString, ZwClose, ZwOpenKey, ZwQueryValueKey, OBJ_CASE_INSENSITIVE,
    OBJ_KERNEL_HANDLE,
};
use core::{
    mem::size_of,
    ptr::{from_mut, null_mut},
    sync::atomic::{AtomicU32, AtomicU8, Ordering},
};
use nv_win_core::settings::{self, DriverKey, DriverRegistry, Value};

static EMULATOR: AtomicU32 = AtomicU32::new(0);
static MAJOR: AtomicU32 = AtomicU32::new(0);
static MINOR: AtomicU32 = AtomicU32::new(0);
static MODEL: AtomicU32 = AtomicU32::new(0x3200);
static ISOLATION: AtomicU8 = AtomicU8::new(1);
static BUILD: AtomicU32 = AtomicU32::new(0);
static PREEMPTION: AtomicU8 = AtomicU8::new(0);
static VPR_SETTING: AtomicU8 = AtomicU8::new(0);
const KEY_READ: u32 = 0x20019;
const DRIVER_REG_KEY_PARAMETERS: u32 = 0;
const KEY_VALUE_PARTIAL_INFORMATION: u32 = 2;

struct Registry<'a> {
    driver: *mut DriverObject,
    path: &'a UnicodeString,
}

#[repr(C)]
#[derive(Default)]
struct PartialValue {
    title: u32,
    kind: u32,
    len: u32,
    data: [u8; 8],
}
const _: () = assert!(size_of::<PartialValue>() == 20);

impl DriverRegistry for Registry<'_> {
    type Key = Handle;

    fn open(&self, source: DriverKey) -> Option<Handle> {
        let mut key = null_mut();
        // SAFETY: DriverEntry owns the live object and incoming path
        // during these synchronous calls. All access is read-only.
        let status = match source {
            DriverKey::Parameters => unsafe {
                IoOpenDriverRegistryKey(
                    self.driver,
                    DRIVER_REG_KEY_PARAMETERS,
                    KEY_READ,
                    0,
                    &mut key,
                )
            },
            DriverKey::Service => {
                let mut path = *self.path;
                if path.buffer.is_null() || path.length == 0 {
                    return None;
                }
                let attrs = ObjectAttributes {
                    length: size_of::<ObjectAttributes>() as u32,
                    root_directory: null_mut(),
                    object_name: &mut path,
                    attributes: OBJ_CASE_INSENSITIVE | OBJ_KERNEL_HANDLE,
                    security_descriptor: null_mut(),
                    security_quality_of_service: null_mut(),
                };
                unsafe { ZwOpenKey(&mut key, KEY_READ, &attrs) }
            }
        };
        (status >= 0 && !key.is_null()).then_some(key)
    }

    #[inline(never)]
    fn query(&self, key: &Handle, name: &str) -> Option<Value> {
        let mut buf = [0u16; 64];
        let mut count = 0;
        for c in name.encode_utf16() {
            *buf.get_mut(count)? = c;
            count += 1;
        }
        let len = (count * 2) as u16;
        let name = UnicodeString {
            length: len,
            maximum_length: len,
            buffer: buf.as_mut_ptr(),
        };
        let mut data = PartialValue::default();
        let mut used = 0;
        // 141959a60 uses a 20-byte partial value. The buffer and
        // counted name stay live until ZwQueryValueKey returns.
        let status = unsafe {
            ZwQueryValueKey(
                *key,
                &name,
                KEY_VALUE_PARTIAL_INFORMATION,
                from_mut(&mut data).cast(),
                size_of::<PartialValue>() as u32,
                &mut used,
            )
        };
        if status != 0 || !(16..=20).contains(&used) || data.len > used - 12 {
            return None;
        }
        Some(Value {
            kind: data.kind,
            len: data.len,
            bytes: data.data[..4].try_into().unwrap(),
        })
    }

    fn close(&self, key: Handle) {
        // The caller transfers the single successful open here.
        unsafe { ZwClose(key) };
    }
}

/// Called once with the non-null DriverEntry arguments before
/// registering callbacks with dxgkrnl. Both objects must remain live.
#[inline(never)]
pub(super) unsafe fn init(driver: *mut DriverObject, path: &UnicodeString) {
    // SAFETY: zero is valid for every scalar and the service-pack array.
    let mut version: OsVersionInfoEx = unsafe { core::mem::zeroed() };
    version.size = size_of::<OsVersionInfoEx>() as u32;
    unsafe { RtlGetVersion(&mut version) };
    let registry = Registry { driver, path };
    let os = Windows {
        major: version.major,
        minor: version.minor,
        build: version.build,
    };
    let config = settings::Startup::read(&registry, os.major, os.build);
    let [general, sli, old] = config.isolation;
    let isolation = Isolation::settings(os, general, sli, old);
    let bits = u8::from(isolation.enable)
        | (u8::from(isolation.on_sli) << 1)
        | (u8::from(isolation.on_wddm216) << 2);
    MAJOR.store(os.major, Ordering::Release);
    MINOR.store(os.minor, Ordering::Release);
    BUILD.store(os.build, Ordering::Release);
    MODEL.store(
        config.model.unwrap_or(Models::default().global),
        Ordering::Release,
    );
    ISOLATION.store(bits, Ordering::Release);
    VPR_SETTING.store(config.vpr, Ordering::Release);
    PREEMPTION.store(config.preemption.packed(), Ordering::Release);
    EMULATOR.store(config.emulator, Ordering::Release);
}

pub(super) fn emulator() -> bool {
    EMULATOR.load(Ordering::Acquire) != 0
}

pub(super) fn platform() -> Platform {
    // DriverEntry completes all stores before registering AddDevice.
    let bits = ISOLATION.load(Ordering::Acquire);
    Platform {
        os: Windows {
            major: MAJOR.load(Ordering::Acquire),
            minor: MINOR.load(Ordering::Acquire),
            build: BUILD.load(Ordering::Acquire),
        },
        models: Models {
            global: MODEL.load(Ordering::Acquire),
            ..Models::default()
        },
        isolation: Isolation {
            enable: bits & 1 != 0,
            on_sli: bits & 2 != 0,
            on_wddm216: bits & 4 != 0,
        },
    }
}

pub(super) fn preemption() -> settings::PreemptionSettings {
    settings::PreemptionSettings::unpack(PREEMPTION.load(Ordering::Acquire))
}

pub(super) fn vpr_setting() -> u8 {
    VPR_SETTING.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ffi::c_void;
    use std::cell::RefCell;
    use std::vec::Vec;

    // Exercise the actual handle, length and name boundaries with an
    // isolated WDK implementation. No system keys are opened by tests.
    std::thread_local! {
        static EVENTS:RefCell<Vec<(u32,u32)>>=const{RefCell::new(Vec::new())};
    }
    fn event(kind: u32, val: u32) {
        EVENTS.with(|s| s.borrow_mut().push((kind, val)));
    }
    #[unsafe(no_mangle)]
    unsafe extern "system" fn IoOpenDriverRegistryKey(
        driver: *mut DriverObject,
        ty: u32,
        access: u32,
        flags: u32,
        out: *mut Handle,
    ) -> i32 {
        event(1, access);
        if driver.is_null() || ty != 0 || flags != 0 {
            return -1;
        }
        unsafe {
            *out = 1usize as Handle;
        }
        0
    }
    #[unsafe(no_mangle)]
    unsafe extern "system" fn ZwOpenKey(
        out: *mut Handle,
        access: u32,
        attrs: *const ObjectAttributes,
    ) -> i32 {
        event(2, access);
        if attrs.is_null() {
            return -1;
        }
        let attrs = unsafe { &*attrs };
        if attrs.length != 48 || attrs.attributes != 0x240 || attrs.object_name.is_null() {
            return -1;
        }
        unsafe {
            *out = 2usize as Handle;
        }
        0
    }
    #[unsafe(no_mangle)]
    unsafe extern "system" fn ZwQueryValueKey(
        key: Handle,
        name: *const UnicodeString,
        class: u32,
        out: *mut c_void,
        size: u32,
        used: *mut u32,
    ) -> i32 {
        event(3, key as u32);
        if size != 20 || class != 2 || name.is_null() {
            return -1;
        }
        let name = unsafe { &*name };
        let text = unsafe { core::slice::from_raw_parts(name.buffer, (name.length / 2) as usize) };
        let names = core::iter::once(settings::VPR_PAGING_CONTEXT)
            .chain(settings::PREEMPTION_NAMES)
            .chain(["Emulator", settings::DRIVER_MODEL])
            .chain(settings::IOMMU);
        let Some(which) = names
            .into_iter()
            .position(|s| text.iter().copied().eq(s.encode_utf16()))
        else {
            return -1;
        };
        event(6, which as u32);
        let p = unsafe { &mut *out.cast::<PartialValue>() };
        p.kind = if key as usize == 1 { 3 } else { 5 };
        p.len = if key as usize == 1 { 3 } else { 4 };
        let value = [
            257u32, 0x100, 2, 3, 4, 5, 0x101, 0x100, 0x2900, 0x100, 0x102, 0x101,
        ][which];
        p.data[..4].copy_from_slice(&value.to_le_bytes());
        unsafe {
            *used = 12 + p.len;
        }
        0
    }
    #[unsafe(no_mangle)]
    unsafe extern "system" fn ZwClose(key: Handle) -> i32 {
        event(4, key as u32);
        0
    }

    #[unsafe(no_mangle)]
    unsafe extern "system" fn RtlGetVersion(out: *mut OsVersionInfoEx) -> i32 {
        let v = unsafe { &mut *out };
        event(5, v.size);
        v.major = 10;
        v.build = 25849;
        0
    }

    #[test]
    fn driver_entry_reads_the_low_byte_and_releases_both_handles() {
        let mut name = [65u16];
        let path = UnicodeString {
            length: 2,
            maximum_length: 2,
            buffer: name.as_mut_ptr(),
        };
        unsafe { init(core::ptr::dangling_mut::<DriverObject>(), &path) };
        let setting = vpr_setting();
        VPR_SETTING.store(0, Ordering::Release);
        let cfg = preemption();
        assert!(emulator());
        EMULATOR.store(0, Ordering::Release);
        let platform = platform();
        assert_eq!(
            platform.os,
            Windows {
                major: 10,
                minor: 0,
                build: 25849
            }
        );
        assert_eq!(
            platform.models,
            Models {
                global: 0x2900,
                fallback: 0x3200
            }
        );
        assert_eq!(
            platform.isolation,
            Isolation {
                enable: false,
                on_sli: true,
                on_wddm216: true
            }
        );
        MAJOR.store(0, Ordering::Release);
        MINOR.store(0, Ordering::Release);
        MODEL.store(0x3200, Ordering::Release);
        ISOLATION.store(1, Ordering::Release);
        BUILD.store(0, Ordering::Release);
        PREEMPTION.store(0, Ordering::Release);
        assert_eq!(setting, 1);
        assert!(!cfg.mid_buffer() && cfg.asynchronous() && cfg.scg());
        assert!(cfg.copy_engine() && !cfg.cuda() && cfg.kernel_reset());
        EVENTS.with(|s| {
            let mut expected = std::vec![(5, 284)];
            // Descriptor order, independent of the test's value indices.
            for i in [7, 8, 1, 4, 2, 3, 9, 10, 11, 6, 5, 0] {
                expected.extend([
                    (1, 0x20019),
                    (3, 1),
                    (6, i),
                    (4, 1),
                    (2, 0x20019),
                    (3, 2),
                    (6, i),
                    (4, 2),
                ]);
            }
            assert_eq!(*s.borrow(), expected);
        });
    }
}
