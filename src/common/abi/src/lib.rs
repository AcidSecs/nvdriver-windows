//! Clean-room Windows WDDM and NVIDIA RM wire layouts (`nv-win-abi`).
//! Mirrors `nvdriver/src/common/abi` (`nv-rs-abi`): `#![no_std]`, `#![forbid(unsafe_code)]`.
//! Pointer-shaped fields are opaque integers; codecs never dereference caller addresses.
#![no_std]
#![forbid(unsafe_code)]

pub mod wddm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    Length { expected: usize, actual: usize },
}

pub trait Wire: Sized {
    const SIZE: usize;
    fn decode(bytes: &[u8]) -> Result<Self, WireError>;
    fn encode(&self, bytes: &mut [u8]) -> Result<(), WireError>;
}

pub(crate) fn check(bytes: &[u8], expected: usize) -> Result<(), WireError> {
    if bytes.len() == expected {
        Ok(())
    } else {
        Err(WireError::Length {
            expected,
            actual: bytes.len(),
        })
    }
}

/// NVIDIA RM status codes (aligned 1:1 with `nv-rs-abi::NvStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct NvStatus(pub u32);

impl NvStatus {
    pub const OK: Self = Self(0);
    pub const INSUFFICIENT_RESOURCES: Self = Self(0x1a);
    pub const INVALID_CLIENT: Self = Self(0x1d);
    pub const INVALID_ARGUMENT: Self = Self(0x1f);
    pub const INVALID_CLASS: Self = Self(0x22);
    pub const INVALID_DATA: Self = Self(0x25);
    pub const INVALID_LOCK_STATE: Self = Self(0x2f);
    pub const INVALID_OBJECT_HANDLE: Self = Self(0x33);
    pub const INVALID_POINTER: Self = Self(0x3d);
    pub const INVALID_REQUEST: Self = Self(0x3f);
    pub const OBJECT_NOT_FOUND: Self = Self(0x39);
    pub const NOT_SUPPORTED: Self = Self(0x56);
    pub const STATE_IN_USE: Self = Self(0x63);
    pub const TIMEOUT: Self = Self(0x65);
}

/// Windows NT kernel `NTSTATUS` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct NtStatus(pub i32);

impl NtStatus {
    pub const SUCCESS: Self = Self(0x0000_0000_u32 as i32);
    pub const PENDING: Self = Self(0x0000_0103_u32 as i32);
    pub const UNSUCCESSFUL: Self = Self(0xC000_0001_u32 as i32);
    pub const NOT_IMPLEMENTED: Self = Self(0xC000_0002_u32 as i32);
    pub const INVALID_PARAMETER: Self = Self(0xC000_000D_u32 as i32);
    pub const NO_SUCH_DEVICE: Self = Self(0xC000_000E_u32 as i32);
    pub const INVALID_DEVICE_REQUEST: Self = Self(0xC000_0010_u32 as i32);
    pub const BUFFER_TOO_SMALL: Self = Self(0xC000_0023_u32 as i32);
    pub const OBJECT_NAME_COLLISION: Self = Self(0xC000_0035_u32 as i32);
    pub const REVISION_MISMATCH: Self = Self(0xC000_0059_u32 as i32);
    pub const INSUFFICIENT_RESOURCES: Self = Self(0xC000_009A_u32 as i32);
    pub const NOT_SUPPORTED: Self = Self(0xC000_00BB_u32 as i32);
    pub const DEVICE_REMOVED: Self = Self(0xC000_02B6_u32 as i32);

    pub const fn is_success(self) -> bool {
        self.0 >= 0
    }

    pub const fn raw(self) -> i32 {
        self.0
    }

    pub const fn from_nv_status(status: NvStatus) -> Self {
        match status {
            NvStatus::OK => Self::SUCCESS,
            NvStatus::INSUFFICIENT_RESOURCES => Self::INSUFFICIENT_RESOURCES,
            NvStatus::INVALID_ARGUMENT
            | NvStatus::INVALID_CLASS
            | NvStatus::INVALID_CLIENT
            | NvStatus::INVALID_OBJECT_HANDLE => Self::INVALID_PARAMETER,
            NvStatus::NOT_SUPPORTED => Self::NOT_SUPPORTED,
            _ => Self::UNSUCCESSFUL,
        }
    }
}

/// Windows target driver version string (aligned with 621.47 R620 primary baseline).
pub const DRIVER_VERSION: &[u8] = b"621.47";

/// PCI location and device identity (layout-compatible with `nv-rs-abi::PciInfo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct PciInfo {
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
}

impl Wire for PciInfo {
    const SIZE: usize = 12;

    fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check(bytes, Self::SIZE)?;
        Ok(Self {
            domain: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            bus: bytes[4],
            slot: bytes[5],
            function: bytes[6],
            vendor_id: u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
            device_id: u16::from_le_bytes(bytes[10..12].try_into().unwrap()),
        })
    }

    fn encode(&self, bytes: &mut [u8]) -> Result<(), WireError> {
        check(bytes, Self::SIZE)?;
        bytes.fill(0);
        bytes[0..4].copy_from_slice(&self.domain.to_le_bytes());
        bytes[4] = self.bus;
        bytes[5] = self.slot;
        bytes[6] = self.function;
        bytes[8..10].copy_from_slice(&self.vendor_id.to_le_bytes());
        bytes[10..12].copy_from_slice(&self.device_id.to_le_bytes());
        Ok(())
    }
}

/// RM control parameter block (32 bytes, layout-compatible with `nv-rs-abi::RmControl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RmControl {
    pub h_client: u32,
    pub h_object: u32,
    pub cmd: u32,
    pub flags: u32,
    pub params: u64,
    pub params_size: u32,
    pub status: u32,
}

impl Wire for RmControl {
    const SIZE: usize = 32;

    fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check(bytes, Self::SIZE)?;
        Ok(Self {
            h_client: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            h_object: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            cmd: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            flags: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            params: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            params_size: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            status: u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
        })
    }

    fn encode(&self, bytes: &mut [u8]) -> Result<(), WireError> {
        check(bytes, Self::SIZE)?;
        bytes.fill(0);
        bytes[0..4].copy_from_slice(&self.h_client.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.h_object.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.cmd.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.flags.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.params.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.params_size.to_le_bytes());
        bytes[28..32].copy_from_slice(&self.status.to_le_bytes());
        Ok(())
    }
}

/// RM allocation parameter block (48 bytes, layout-compatible with `nv-rs-abi::RmAlloc`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RmAlloc {
    pub h_root: u32,
    pub h_parent: u32,
    pub h_new: u32,
    pub class: u32,
    pub params: u64,
    pub rights: u64,
    pub params_size: u32,
    pub flags: u32,
    pub status: u32,
}

impl Wire for RmAlloc {
    const SIZE: usize = 48;

    fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check(bytes, Self::SIZE)?;
        Ok(Self {
            h_root: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            h_parent: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            h_new: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            class: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            params: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            rights: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            params_size: u32::from_le_bytes(bytes[32..36].try_into().unwrap()),
            flags: u32::from_le_bytes(bytes[36..40].try_into().unwrap()),
            status: u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
        })
    }

    fn encode(&self, bytes: &mut [u8]) -> Result<(), WireError> {
        check(bytes, Self::SIZE)?;
        bytes.fill(0);
        bytes[0..4].copy_from_slice(&self.h_root.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.h_parent.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.h_new.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.class.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.params.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.rights.to_le_bytes());
        bytes[32..36].copy_from_slice(&self.params_size.to_le_bytes());
        bytes[36..40].copy_from_slice(&self.flags.to_le_bytes());
        bytes[40..44].copy_from_slice(&self.status.to_le_bytes());
        Ok(())
    }
}

/// RM free parameter block (16 bytes, layout-compatible with `nv-rs-abi::RmFree`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RmFree {
    pub h_root: u32,
    pub h_parent: u32,
    pub h_object: u32,
    pub status: u32,
}

impl Wire for RmFree {
    const SIZE: usize = 16;

    fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        check(bytes, Self::SIZE)?;
        Ok(Self {
            h_root: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            h_parent: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            h_object: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            status: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
        })
    }

    fn encode(&self, bytes: &mut [u8]) -> Result<(), WireError> {
        check(bytes, Self::SIZE)?;
        bytes.fill(0);
        bytes[0..4].copy_from_slice(&self.h_root.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.h_parent.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.h_object.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.status.to_le_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn rm_wire_layouts_match_nvdriver() {
        assert_eq!(size_of::<PciInfo>(), 12);
        assert_eq!(align_of::<PciInfo>(), 4);
        assert_eq!(offset_of!(PciInfo, domain), 0);
        assert_eq!(offset_of!(PciInfo, bus), 4);
        assert_eq!(offset_of!(PciInfo, slot), 5);
        assert_eq!(offset_of!(PciInfo, function), 6);
        assert_eq!(offset_of!(PciInfo, vendor_id), 8);
        assert_eq!(offset_of!(PciInfo, device_id), 10);

        assert_eq!(size_of::<RmControl>(), 32);
        assert_eq!(align_of::<RmControl>(), 8);
        assert_eq!(offset_of!(RmControl, h_client), 0);
        assert_eq!(offset_of!(RmControl, h_object), 4);
        assert_eq!(offset_of!(RmControl, cmd), 8);
        assert_eq!(offset_of!(RmControl, flags), 12);
        assert_eq!(offset_of!(RmControl, params), 16);
        assert_eq!(offset_of!(RmControl, params_size), 24);
        assert_eq!(offset_of!(RmControl, status), 28);

        assert_eq!(size_of::<RmAlloc>(), 48);
        assert_eq!(align_of::<RmAlloc>(), 8);
        assert_eq!(offset_of!(RmAlloc, h_root), 0);
        assert_eq!(offset_of!(RmAlloc, h_parent), 4);
        assert_eq!(offset_of!(RmAlloc, h_new), 8);
        assert_eq!(offset_of!(RmAlloc, class), 12);
        assert_eq!(offset_of!(RmAlloc, params), 16);
        assert_eq!(offset_of!(RmAlloc, rights), 24);
        assert_eq!(offset_of!(RmAlloc, params_size), 32);
        assert_eq!(offset_of!(RmAlloc, flags), 36);
        assert_eq!(offset_of!(RmAlloc, status), 40);

        assert_eq!(size_of::<RmFree>(), 16);
        assert_eq!(align_of::<RmFree>(), 4);
        assert_eq!(offset_of!(RmFree, h_root), 0);
        assert_eq!(offset_of!(RmFree, h_parent), 4);
        assert_eq!(offset_of!(RmFree, h_object), 8);
        assert_eq!(offset_of!(RmFree, status), 12);
    }

    #[test]
    fn roundtrip_and_status_mapping() {
        assert!(NtStatus::SUCCESS.is_success());
        assert!(!NtStatus::INVALID_PARAMETER.is_success());
        assert_eq!(NtStatus::from_nv_status(NvStatus::OK), NtStatus::SUCCESS);
        assert_eq!(
            NtStatus::from_nv_status(NvStatus::NOT_SUPPORTED),
            NtStatus::NOT_SUPPORTED
        );

        assert!(PciInfo::decode(&[0; 11]).is_err());
        let pci = PciInfo {
            domain: 0,
            bus: 1,
            slot: 0,
            function: 0,
            vendor_id: 0x10de,
            device_id: 0x2b85,
        };
        let mut buf = [0u8; PciInfo::SIZE];
        pci.encode(&mut buf).unwrap();
        assert_eq!(PciInfo::decode(&buf).unwrap(), pci);

        let mut cbuf = [0u8; RmControl::SIZE];
        let ctrl = RmControl::decode(&[0x5a; RmControl::SIZE]).unwrap();
        ctrl.encode(&mut cbuf).unwrap();
        assert_eq!(RmControl::decode(&cbuf).unwrap(), ctrl);
    }
}
