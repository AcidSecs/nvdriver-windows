//! Facts about Windows in the private data of an adapter (`D3DKMTQueryAdapterInfo`, type 0, the form with 0xcdf8 bytes).
//!
//! `nvoglv64.dll` and `nvwgf2umx.dll` (621.47) take the version of Windows from there, not from Windows. When it is 0, nvoglv64
//! describes a shared texture in the layout of Windows before build 15024 (`0x180a887a0`). Direct3D 12 then sees a texture
//! without a size, refuses the copy into the window and gives up its device, and no Vulkan window shows a picture.

use nv_win_abi::wddm::UMDRIVERPRIVATE_SIZE_621;

/// Bytes of `RTL_OSVERSIONINFOEXW`.
pub const OS_VERSION_BYTES: usize = 0x11c;
const OS_VERSION: usize = 0x1767;

/// The version of Windows as `RtlGetVersion` gives it. The stock driver has the same copy at `+0x1767` (`0x1419633ce`).
pub fn os_version(version: &[u8; OS_VERSION_BYTES], out: &mut [u8]) {
    if out.len() == UMDRIVERPRIVATE_SIZE_621 {
        out[OS_VERSION..OS_VERSION + OS_VERSION_BYTES].copy_from_slice(version);
    }
}

/// The number of the adapter among the NVIDIA ones, from 0. The stock driver has it in three places.
pub fn adapter_number(number: u32, out: &mut [u8]) {
    if out.len() == UMDRIVERPRIVATE_SIZE_621 {
        for at in [0x18, 0x1c, 0x3e64] {
            out[at..at + 4].copy_from_slice(&number.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn windows_is_where_the_user_mode_drivers_read_it() {
        let mut version = [0u8; OS_VERSION_BYTES];
        for (i, v) in [0x11c, 10, 0, 26320u32].into_iter().enumerate() {
            version[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut out = std::vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        os_version(&version, &mut out);
        adapter_number(2, &mut out);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        // nvoglv64 0x180a887dc and 0x180a887ec, nvwgf2umx 0x1802498dd.
        assert_eq!([word(0x176b), word(0x1773)], [10, 26320]);
        assert_eq!([word(0x18), word(0x1c), word(0x3e64)], [2; 3]);
        assert_eq!(word(0x1763), 0);
        let mut small = [0u8; 0x40d];
        os_version(&version, &mut small);
        adapter_number(2, &mut small);
        assert_eq!(small, [0; 0x40d]);
    }
}
