//! Facts about Windows in the private data of an adapter (`D3DKMTQueryAdapterInfo`, type 0, the form with 0xcdf8 bytes).
//!
//! `nvoglv64.dll` and `nvwgf2umx.dll` (621.47) take the version of Windows from there, not from Windows. When it is 0, nvoglv64
//! describes a shared texture in the layout of Windows before build 15024 (`0x180a887a0`). Direct3D 12 then sees a texture
//! without a size, refuses the copy into the window and gives up its device, and no Vulkan window shows a picture.

use super::info_tables;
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

/// Characters in the place of [`software_key`], the zero at the end included.
pub const KEY_CHARACTERS: usize = 260;
const SOFTWARE_KEY: usize = 0xb760;

/// The registry key of the driver (`\REGISTRY\MACHINE\...\Class\{...}\0000`), as Windows names it at the start of the device, with
/// zeros behind it. When this is empty, `d3d9.dll` jumps to address 0 while it makes a device.
pub fn software_key(key: &[u16; KEY_CHARACTERS], out: &mut [u8]) {
    if out.len() == UMDRIVERPRIVATE_SIZE_621 {
        let (place, _) = out[SOFTWARE_KEY..].as_chunks_mut::<2>();
        for (to, c) in place.iter_mut().zip(key) {
            *to = c.to_le_bytes();
        }
    }
}

/// The picture formats the display engine scans out, as the stock driver lists them on an RTX 4060, an RTX 3050 6GB and an RTX PRO
/// 4000 Blackwell alike (also when no monitor hangs on the card). `nvwgf2umx.dll` (0x180223637) marks them as formats a window
/// may be shown with.
const DISPLAY_FORMATS: [u32; 10] = [
    0x07,
    0x09,
    0x20,
    0x36,
    0x29,
    0x2a,
    u32::from_le_bytes(*b"NV12"),
    u32::from_le_bytes(*b"P010"),
    u32::from_le_bytes(*b"P016"),
    u32::from_le_bytes(*b"YUY2"),
];

/// The display formats at `+0x721b`: their number, then the formats.
pub fn display_formats(out: &mut [u8]) {
    if out.len() == UMDRIVERPRIVATE_SIZE_621 {
        let count = DISPLAY_FORMATS.len() as u32;
        for (i, v) in core::iter::once(count).chain(DISPLAY_FORMATS).enumerate() {
            out[0x721b + i * 4..0x721f + i * 4].copy_from_slice(&v.to_le_bytes());
        }
    }
}

/// The memory segments at `+0x7803`: a number, then 0x64 bytes for each. `nvwgf2umx.dll` (0x18021b7c4) adds up the video memory and
/// the system memory from the size at `+0x00` and the segment flags of Windows at `+0x14`. The first one is empty.
pub fn memory_segments(system: u64, video: u64, out: &mut [u8]) {
    // Aperture, CacheCoherent, PreservedDuringStandby, NonLocalBudgetGroup.
    const SYSTEM: u32 = 0x0010_0091;
    // DirectFlip, Use64KBPages, SupportsCpuHostAperture, VprSupported, LocalBudgetGroup.
    const VIDEO: u32 = 0x0009_2c00;
    if out.len() == UMDRIVERPRIVATE_SIZE_621 {
        out[0x7803..0x7807].copy_from_slice(&3u32.to_le_bytes());
        for (at, bytes, flags) in [(0x786b, system, SYSTEM), (0x78cf, video, VIDEO)] {
            out[at..at + 8].copy_from_slice(&bytes.to_le_bytes());
            out[at + 0x14..at + 0x18].copy_from_slice(&flags.to_le_bytes());
        }
    }
}

/// The sizes at `+0xb968`, and the low half of each at `+0xbcc4`: how much of the video memory can be used, what Windows hands out of
/// it, the system memory for the card, and the video memory. `cuDeviceTotalMem` is the first one.
pub fn memory_sizes(total: u64, video: u64, system: u64, out: &mut [u8]) {
    if out.len() != UMDRIVERPRIVATE_SIZE_621 || total == 0 {
        return;
    }
    let usable = u64::from(info_tables::usable((total >> 10) as u32)) << 10;
    for (i, bytes) in [usable, video, system, total].into_iter().enumerate() {
        out[0xb968 + i * 8..0xb970 + i * 8].copy_from_slice(&bytes.to_le_bytes());
        out[0xbcc4 + i * 4..0xbcc8 + i * 4].copy_from_slice(&(bytes as u32).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn the_sizes_of_the_memory_of_an_rtx_4060() {
        let mut out = std::vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        memory_sizes(0x1_ffc0_0000, 0x1_f3a4_e000, 0xf_f61e_4000, &mut out);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        // As the stock driver has them on this card and this PC.
        assert_eq!(
            [0xb968, 0xb970, 0xb978, 0xb980].map(|at| [word(at + 4), word(at)]),
            [
                [1, 0xffb8_0000],
                [1, 0xf3a4_e000],
                [0xf, 0xf61e_4000],
                [1, 0xffc0_0000]
            ]
        );
        assert_eq!(
            [0xbcc4, 0xbcc8, 0xbccc, 0xbcd0].map(word),
            [0xffb8_0000, 0xf3a4_e000, 0xf61e_4000, 0xffc0_0000]
        );
    }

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

    #[test]
    fn formats_and_segments_are_as_the_stock_driver_has_them() {
        let mut out = std::vec![0u8; UMDRIVERPRIVATE_SIZE_621];
        display_formats(&mut out);
        memory_segments(0x1f_ec3c_8000, 0x1_f140_0000, &mut out);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!(
            [word(0x721b), word(0x721f), word(0x7243)],
            [10, 7, 0x3259_5559]
        );
        assert_eq!(&out[0x7237..0x7247], b"NV12P010P016YUY2");
        assert_eq!([word(0x7803), word(0x7807), word(0x781b)], [3, 0, 0]);
        assert_eq!(
            [word(0x786b), word(0x786f), word(0x787f)],
            [0xec3c_8000, 0x1f, 0x0010_0091]
        );
        assert_eq!(
            [word(0x78cf), word(0x78d3), word(0x78e3)],
            [0xf140_0000, 1, 0x0009_2c00]
        );
    }
    #[test]
    fn the_key_of_the_driver_ends_before_the_video_memory() {
        let mut key = [0; KEY_CHARACTERS];
        for (to, c) in key.iter_mut().zip(r"\REGISTRY\0000".encode_utf16()) {
            *to = c;
        }
        let mut out = std::vec![0xffu8; UMDRIVERPRIVATE_SIZE_621];
        software_key(&key, &mut out);
        assert_eq!(&out[0xb75f..0xb765], b"\xff\\\0R\0E");
        assert_eq!(out[0xb77a..0xb77e], [b'0', 0, 0, 0]);
        // The size of the video memory is next.
        assert_eq!(out[0xb964..0xb96c], [0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        let mut small = [0u8; 0x40d];
        software_key(&key, &mut small);
        assert_eq!(small, [0; 0x40d]);
    }
}
