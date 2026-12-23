//! Device capability tables shared by RM control and adapter discovery.
//! The model covers the single GB202, default route observed on Windows 621.01.
//! See analysis/closed-driver-621/wddm-submission-audit.md for provenance.

use super::controls::cmd;
use crate::gpu::{gsp_rpc::GspAbiVersion, ProbedIdentity};
use nv_win_abi::NvStatus;

pub(super) fn gb202(identity: Option<ProbedIdentity>) -> bool {
    // The offline RM server uses None for the default 5090.
    identity.is_none_or(|id| {
        matches!(id.boot_id.chip_id, 0x1b2 | 0x1b3) && id.gsp_abi == GspAbiVersion::R620
    })
}

// [O] 621.01 single-device GB202 attach snapshot. Volatile PCIe
// link status and memory availability can change after attach. Only
// use this profile in the private snapshot and CPU-side responder.
// Never replace those fields in a live hardware response.
pub(super) const GB202_RAM_KIB: u32 = 0x01fd_7c00;
const L2_BYTES: u32 = 96 * 1024 * 1024;

#[inline(never)]
pub(super) fn fb_entry(idx: u32, vram_kb: u32) -> u32 {
    let heap_kb = vram_kb.saturating_sub(0x20c40);
    match idx {
        0x01 => 0xffff_0000,
        0x02 => 0x0002_0000,
        0x04 => 0x0000_0008,
        0x05 => 0x0200_0000, // BAR1_SIZE
        0x06 => 0x0001_0000,
        0x07 | 0x08 => vram_kb, // RAM_SIZE / TOTAL_RAM_SIZE (KiB)
        0x09 | 0x0a | 0x12 | 0x16 => heap_kb, // HEAP_SIZE / USABLE_SIZE (KiB)
        0x0b => 512,            // BUS_WIDTH (512-bit GDDR7)
        0x0d => 0x15,           // RAM_TYPE = GDDR7 (21)
        0x0e => 1,
        0x14 => 0xff,
        0x15 => 0x400,
        0x19 => 8, // FBP_COUNT
        0x1a => 0xff,
        0x1b => L2_BYTES, // L2_CACHE_SIZE (96 MiB = 0x0600_0000)
        0x1c => 1,
        0x1d | 0x1f => 0x0200_0000,
        0x20 => vram_kb.saturating_sub(0x6d00), // 0x01fd_0f00
        0x22 => 16,                             // LTC_COUNT
        0x23 => 0x30,
        0x29 => 0x2000_0000,
        0x2a => 1,
        0x2b => 0xffff,
        0x30 => 0x0008_0000,
        0x31 => 0x0001_0000,
        0x32 => 0x0080_0000,
        0x35 => 4,
        0x39 => 1,
        0x3b => 0xffff_ffff,
        _ => 0,
    }
}

#[inline(never)]
pub(super) fn bus_entry(idx: u32, gpu_id: u32) -> u32 {
    // 0x14041ce9d and 0x14041cec1 split the same GPU maximum VA
    // size at bits 20 and 52. [O] GB202 returns (low, high) = (0, 32).
    const GART_MIB: u64 = (1u64 << 57) >> 20;
    match idx {
        0x00 => 0x03, // BUS_TYPE = PCI_EXPRESS
        0x03 | 0x05 | 0x16 => 0x0045_7905,
        0x04 | 0x06 => 0x1530_0604,
        0x07 | 0x09 | 0x17 => 0x1105_0040,
        0x08 | 0x0a => 0x0104_0000,
        0x0b | 0x0c => 0x05,
        0x0e => 0x02,
        0x0f => (gpu_id >> 8) & 0xff, // BUS_NUMBER
        0x13 => 0x03,
        0x14 | 0x2d | 0x2f | 0x30 => 0x0044_4000,
        0x18 => 0x09,
        0x1b => 0x01,
        0x2e => 0x03,
        0x0d => GART_MIB as u32,
        0x32 => (GART_MIB >> 32) as u32,
        _ => 0,
    }
}

// [O] Fixed-size controls, independently cross-checked against the corresponding
// KMTQAITYPE_UMDRIVERPRIVATE regions. Preserve every bit within each table.
const HOST: [u8; 3] = [0; 3];
const FB: [u8; 3] = [0x0b, 0x81, 0x10];
const FIFO: [u8; 2] = [0x06, 0x20];
const GR: [u8; 23] = [
    0xb0, 0x62, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0x10, 1, 8, 0, 0x10, 0x10, 0, 0, 0, 4, 0, 0,
];
const CACHED_SYSMEM: u8 = 1 << 3;
const WRITE_THROUGH: u32 = 0;
const WRITE_BACK: u32 = 1;
const CACHE_INFO: [u32; 4] = [0, WRITE_THROUGH, 0, 0];

#[inline(never)]
pub(super) fn control(command: u32, params: &mut [u8]) -> NvStatus {
    // 621.01 descriptor sizes are exact. The legacy pointer-bearing forms
    // have different layouts and cannot be used here.
    match command {
        cmd::NV0080_CTRL_CMD_HOST_GET_CAPS_V2 if params.len() == HOST.len() => {
            params.copy_from_slice(&HOST)
        }
        cmd::NV0080_CTRL_CMD_FB_GET_CAPS_V2 if params.len() == FB.len() => {
            params.copy_from_slice(&FB)
        }
        cmd::NV0080_CTRL_CMD_FIFO_GET_CAPS_V2 if params.len() == FIFO.len() => {
            params.copy_from_slice(&FIFO)
        }
        cmd::NV0080_CTRL_CMD_GR_GET_CAPS_V2 if params.len() == 48 => {
            // Preserve padding, input route flags and route handle.
            if params[40] != 0 || params[24..28] != [0; 4] || params[32..40] != [0; 8] {
                return NvStatus::NOT_SUPPORTED;
            }
            params[..GR.len()].copy_from_slice(&GR);
            params[40] = 1;
        }
        cmd::NV2080_CTRL_CMD_FB_GET_GPU_CACHE_INFO if params.len() == 16 => {
            for (dst, value) in params.as_chunks_mut::<4>().0.iter_mut().zip(CACHE_INFO) {
                dst.copy_from_slice(&value.to_le_bytes());
            }
        }
        _ => return NvStatus::INVALID_ARGUMENT,
    }
    NvStatus::OK
}

// 0x14196b2bb..4b0. The RM writeMode enum and UMD mode encodings differ.
// Missing support or an unsuccessful query leaves the UMD mode disabled.
fn cache_mode(fb: u8, query: impl FnOnce(&mut [u8]) -> NvStatus) -> u32 {
    if fb & CACHED_SYSMEM == 0 {
        return 0;
    }
    let mut reply = [0; 16];
    if query(&mut reply) != NvStatus::OK {
        return 0;
    }
    match u32::from_le_bytes([reply[4], reply[5], reply[6], reply[7]]) {
        WRITE_THROUGH => 2,
        WRITE_BACK => 1,
        _ => 0,
    }
}

#[inline(never)]
pub(super) fn write_private(out: &mut [u8]) {
    // 0x1419695aa, 0x141969a40, 0x141950539. The summary and both
    // indexed caches describe the same successful BUS and FB queries.
    out[0x20..0x24].copy_from_slice(&bus_entry(0, 0).to_le_bytes());
    out[0x24..0x28].copy_from_slice(&fb_entry(0x0b, GB202_RAM_KIB).to_le_bytes());
    let l2_bytes = fb_entry(0x1b, GB202_RAM_KIB);
    // Successful 621.01 adapter initialization, 0x14196a187 and
    // 0x14196b1bb..1e3. 0x14195058c..5e3 skips internal +0x17d4.
    // These five fields surround other, independently computed values.
    for (offset, value) in [
        (0x78, 0x2_0000u32),
        (0x94, 0x8000),
        (0x98, 0x8000),
        (0x9c, 0x2_0000),
        (0xa0, 0x2_0000),
    ] {
        out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    // 0x14196ad27..ae81, 0x1419506a4..8ae. Offsets relative to the full
    // private reply, including the 32-byte envelope.
    out[0x124..0x127].copy_from_slice(&HOST);
    out[0x127..0x12a].copy_from_slice(&FB);
    out[0x12a..0x12c].copy_from_slice(&FIFO);
    out[0x12c..0x143].copy_from_slice(&GR);
    let mode = cache_mode(FB[0], |reply| {
        control(cmd::NV2080_CTRL_CMD_FB_GET_GPU_CACHE_INFO, reply)
    });
    out[0x100..0x104].copy_from_slice(&mode.to_le_bytes());
    out[0xfc..0x100].copy_from_slice(&(l2_bytes >> 10).to_le_bytes());
    let gr_flags = u32::from(GR[1] & 0x20) << 6;
    out[0xa4..0xa8].copy_from_slice(&gr_flags.to_le_bytes());
}

/// Chip facts of the RTX PRO 4000 Blackwell (GB203, 10de:2c34) in the full 621.47 private
/// reply, as (offset, dword). Read from the stock driver on that card; everything else in
/// the reply keeps the GB202 profile. Only geometry, memory layout, clocks and the chip
/// name are listed. Fields whose meaning is open stay out.
const GB203_PRIVATE: &[(usize, u32)] = &[
    // Memory bus width.
    (0x0024, 0xc0),
    // Clocks in kHz: graphics, memory and video now, then their limits.
    (0x00a8, 1_785_000),
    (0x00ac, 13_365_000),
    (0x00b0, 1_680_000),
    (0x00b4, 3_090_000),
    (0x00b8, 14_001_000),
    (0x00bc, 3_090_000),
    (0x00c0, 3_090_000),
    (0x00c4, 13_365_000),
    (0x00c8, 3_090_000),
    (0x00cc, 2_055_000),
    (0x00d0, 14_001_000),
    (0x00d4, 600_000),
    // L2 in KiB.
    (0x00fc, 0xc000),
    // GR caps where they differ from GB202, then NVENC (the byte at 0x143) and BSP caps.
    (0x012c, 0x2eb0),
    (0x013c, 0x0080_0010),
    (0x0140, 0x1400_0004),
    (0x0144, 1),
    (0x0148, 0x16),
    // Present GPCs, TPCs of each physical GPC, logical to physical GPC.
    (0x18bb, 0x7e),
    (0x18df, 0x3e),
    (0x18e3, 0x3f),
    (0x18e7, 0x3f),
    (0x18eb, 0x3f),
    (0x18ef, 0x3f),
    (0x18f3, 0x3f),
    (0x1adb, 1),
    (0x1adf, 2),
    (0x1ae3, 3),
    (0x1ae7, 4),
    (0x1aeb, 5),
    (0x1aef, 6),
    // GR_GET_ZCULL_INFO: header, width alignment, squares per aliquot, region bytes,
    // subregion width alignment.
    (0x6fc3, 0x000f_0c00),
    (0x6fc7, 0x1000),
    (0x6fcb, 0x230),
    (0x6fd3, 0x1755),
    (0x6fdb, 0xc0),
    (0x6feb, 0x230),
    // No PCI address for another copy of the card (only with bit 27 of +0x189f).
    (0x18a7, 0),
    // "GB203GL-A"
    (0xcd78, u32::from_le_bytes(*b"GB20")),
    (0xcd7c, u32::from_le_bytes(*b"3GL-")),
    (0xcd80, u32::from_le_bytes(*b"A\0\0\0")),
];
/// `NV2080_CTRL_GR_INFO` entries that differ: (index, value).
const GB203_GR: &[(usize, u32)] = &[(0x00, 8), (0x07, 6), (0x33, 2), (0x35, 2), (0x36, 6)];
/// `NV2080_CTRL_FB_INFO` entries that differ: three partitions with six slices groups on a
/// 192-bit bus, 48 MiB of L2, one partition slot fused off (masks 0xb and 0xcf).
const GB203_FB: &[(usize, u32)] = &[
    (0x02, 0xc000),
    (0x04, 3),
    (0x09, 0x017a_0440),
    (0x0a, 0x017a_0440),
    (0x0b, 0xc0),
    (0x0c, 5),
    (0x12, 0x017a_0440),
    (0x14, 0xb),
    (0x16, 0x017a_0440),
    (0x19, 3),
    (0x1a, 0xb),
    (0x1b, 48 << 20),
    (0x1c, 6),
    (0x22, 6),
    (0x23, 0x18),
    (0x29, 0x1000_0000),
    (0x2b, 0xcf),
];

/// `NV2080_CTRL_BUS_INFO` entries that differ: link capabilities of the board (PCIe 5.0 x16).
const GB203_BUS: &[(usize, u32)] = &[
    (0x03, 0x0047_f905),
    (0x05, 0x0047_f905),
    (0x16, 0x0047_f905),
];

/// Replaces the GB202 chip facts of a finished 621 reply.
#[inline(never)]
pub(super) fn refine_gb203(out: &mut [u8]) {
    let mut put = |at: usize, value: u32| {
        if let Some(word) = out.get_mut(at..at + 4) {
            word.copy_from_slice(&value.to_le_bytes());
        }
    };
    for &(at, value) in GB203_PRIVATE {
        put(at, value);
    }
    for &(index, value) in GB203_GR {
        put(0x01eb + index * 8 + 4, value);
    }
    for &(index, value) in GB203_FB {
        put(0x11ab + index * 8 + 4, value);
    }
    for &(index, value) in GB203_BUS {
        put(0x13d3 + index * 8 + 4, value);
    }
    // Workstation board: the information 0x20 of NV2080_CTRL_CMD_GPU_GET_INFO, which nvoglv64 answers from this bit
    // (0x180a79eb0).
    if let Some(flags) = out.get_mut(0x189f..0x18a3) {
        flags[0] |= 0x20;
    }
}

#[cfg(test)]
mod tests {
    use super::super::controls::dispatch_rm_control;
    use super::*;

    #[test]
    fn device_dma_caps_are_local_in_both_r620_control_encodings() {
        use crate::gpu::gsp_pointer_controls::{escape_forwards_flat, forwards_flat};
        use nv_win_abi::wddm::esc_id;
        for id in [0x0080_1806u32, 0x0080_180d] {
            assert!(!forwards_flat(GspAbiVersion::R620, id));
            for op in [esc_id::RM_CONTROL, esc_id::RM_CONTROL_INLINE] {
                let mut head = [0; 20];
                head[8..12].copy_from_slice(&id.to_le_bytes());
                assert!(!escape_forwards_flat(GspAbiVersion::R620, op, &head));
            }
        }
    }

    #[test]
    fn device_dma_caps_never_accept_partial_or_extended_records() {
        for (cmd, n) in [(0x0080_1806, 0xc0), (0x0080_180d, 12)] {
            for size in (0..=n + 1).filter(|&s| s != n) {
                let mut buf = [0x88; 193];
                buf[..4].copy_from_slice(&8u32.to_le_bytes());
                buf[0xa4..0xa8].fill(0);
                let original = buf;
                assert_ne!(
                    dispatch_rm_control(None, cmd, &mut buf[..size]),
                    NvStatus::OK,
                    "{cmd:x}, size={size}"
                );
                assert_eq!(buf, original);
            }
        }
    }

    #[test]
    fn va_caps_lookup_distinguishes_missing_client_and_object() {
        use super::super::RmServer;
        // 1401c4ef3..f22 wraps the client error and propagates the
        // missing-reference status from 14027bc87.
        let mut server = RmServer::new();
        let mut buf = [0; 0xc0];
        assert_eq!(
            server
                .dispatch_control_params(None, 1, 2, 0x0080_1806, &mut buf)
                .0,
            0x23
        );
        let client = server.alloc_root(0).unwrap();
        assert_eq!(
            server
                .dispatch_control_params(None, client, 2, 0x0080_1806, &mut buf)
                .0,
            0x57
        );
        assert_eq!(buf, [0; 0xc0]);
    }

    #[test]
    fn va_caps_without_a_client_describe_the_private_device() {
        use super::super::RmServer;
        // nvoglv64 621.47 during vkEnumeratePhysicalDevices: client 0,
        // Device ff020000h, hVASpace 0.
        let mut server = RmServer::new();
        let mut stateless = [0x5a; 0xc0];
        stateless[0xa4..0xa8].fill(0);
        let mut buf = stateless;
        assert_eq!(
            server.dispatch_control_params(None, 0, 0xff02_0000, 0x0080_1806, &mut buf),
            NvStatus::OK
        );
        assert_eq!(
            dispatch_rm_control(None, 0x0080_1806, &mut stateless),
            NvStatus::OK
        );
        assert_eq!(buf, stateless);
        assert_eq!(&buf[0xa8..0xb0], &0x1_0000u64.to_le_bytes());
        // An explicit selector still has no table to resolve against.
        let mut buf = [0; 0xc0];
        buf[0xa4..0xa8].copy_from_slice(&0x1234u32.to_le_bytes());
        assert_eq!(
            server
                .dispatch_control_params(None, 0, 0xff02_0000, 0x0080_1806, &mut buf)
                .0,
            0x57
        );
    }

    #[test]
    fn va_caps_resolve_handle_by_class_and_client_before_any_write() {
        use super::super::RmServer;
        let mut server = RmServer::new();
        let client = server.alloc_root(0).unwrap();
        let device = server.alloc_object(client, client, 0x1001, 0x80).unwrap();
        let other = server.alloc_root(0).unwrap();
        let other_device = server.alloc_object(other, other, 0x1002, 0x80).unwrap();
        let unrelated = server
            .alloc_object(other, other_device, 0x3001, 0x90f1)
            .unwrap();
        for (space, expected) in [(device, 0x33), (unrelated, 0x57), (0x1234, 0x57)] {
            let mut data = [0x5a; 0xc0];
            data[0xa4..0xa8].copy_from_slice(&space.to_le_bytes());
            let orig = data;
            assert_eq!(
                server
                    .dispatch_control_params(None, client, device, 0x0080_1806, &mut data)
                    .0,
                expected
            );
            assert_eq!(data, orig);
        }
    }

    // [VM/O] 621.01 implicit Device space, GB202. Compare the entire reply and
    // the two guard regions, including the untouched 15 spare format entries.
    #[test]
    fn implicit_va_caps_match_stock_formats_and_masks() {
        for fill in [0, 0x5a, 0xa5] {
            let mut data = [fill; 0xc2];
            data[0xa5..0xa9].fill(0);
            let mut want = data;
            for (i, v) in [
                57u32, 21, 1, 65536, 65536, 1, 65536, 256, 2097152, 4096, 2097152,
            ]
            .into_iter()
            .enumerate()
            {
                want[1 + i * 4..5 + i * 4].copy_from_slice(&v.to_le_bytes());
            }
            want[0xa9..0xb1].copy_from_slice(&65536u64.to_le_bytes());
            want[0xb1..0xb5].fill(0);
            want[0xb9..0xc1].copy_from_slice(&0x2021_1000u64.to_le_bytes());
            for _ in 0..2 {
                assert_eq!(
                    dispatch_rm_control(None, 0x0080_1806, &mut data[1..0xc1]),
                    NvStatus::OK
                );
                assert_eq!(data, want);
            }
        }
    }

    #[test]
    fn implicit_va_caps_keep_inline_spare_bytes_and_padding() {
        use super::super::{RmControlInlineHeader, RmServer};
        use nv_win_abi::Wire;
        let mut server = RmServer::new();
        let client = server.alloc_root(0).unwrap();
        let device = server.alloc_object(client, client, 0x1001, 0x80).unwrap();
        let mut data = [0x5a; RmControlInlineHeader::SIZE + 0xc0 + 8];
        RmControlInlineHeader {
            h_client: client,
            h_object: device,
            cmd: 0x0080_1806,
            params_size: 0xc0,
            status: 0x55,
        }
        .encode(&mut data[..RmControlInlineHeader::SIZE])
        .unwrap();
        data[RmControlInlineHeader::SIZE + 0xa4..RmControlInlineHeader::SIZE + 0xa8].fill(0);
        server.handle_control_inline(None, &mut data).unwrap();
        let status = RmControlInlineHeader::decode(&data[..RmControlInlineHeader::SIZE])
            .unwrap()
            .status;
        assert_eq!(status, 0);
        let payload = &data[RmControlInlineHeader::SIZE..];
        assert_eq!(payload[0x2c..0xa4], [0x5a; 120]);
        assert_eq!(payload[0xb4..0xb8], [0x5a; 4]);
        assert_eq!(payload[0xc0..], [0x5a; 8]);
        assert_eq!(payload[0xb8..0xc0], 0x2021_1000u64.to_le_bytes());
        assert_eq!(server.free_object(client, client), NvStatus::OK);
    }

    #[test]
    fn device_dma_caps_overwrite_only_the_inline_eight_bytes() {
        for fill in [0, 0x5a, 0xa5] {
            let mut data = [fill; 14];
            data[1..5].copy_from_slice(&8u32.to_le_bytes());
            assert_eq!(
                dispatch_rm_control(None, 0x0080_180d, &mut data[1..13]),
                NvStatus::OK
            );
            assert_eq!(data, [fill, 8, 0, 0, 0, 0x19, 0, 0, 0, 0, 0, 0, 0, fill]);
        }
    }

    #[test]
    fn device_dma_caps_reject_wrong_count_before_writing() {
        // [D] 14040c554..582 validates the embedded length before clearing.
        for count in [0u32, 1, 7, 9, 12, u32::MAX] {
            let mut data = [0x5a; 12];
            data[..4].copy_from_slice(&count.to_le_bytes());
            let saved = data;
            assert_eq!(
                dispatch_rm_control(None, 0x0080_180d, &mut data),
                NvStatus::INVALID_ARGUMENT
            );
            assert_eq!(data, saved);
        }
    }

    #[test]
    fn cache_mode_requires_capability_and_successful_full_width_reply() {
        assert_eq!(cache_mode(3, |_| panic!("unexpected cache query")), 0);
        assert_eq!(cache_mode(8, |_| NvStatus::NOT_SUPPORTED), 0);
        for (value, expected) in [(0u32, 2), (1, 1), (2, 0), (256, 0), (u32::MAX, 0)] {
            let result = cache_mode(0xb, |reply| {
                assert_eq!(reply, &[0; 16]);
                reply.fill(0xaa);
                reply[4..8].copy_from_slice(&value.to_le_bytes());
                NvStatus::OK
            });
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn gb202_controls_and_private_tables_agree_without_overwriting_neighbors() {
        let mut area = [0xa5; 0x144];
        write_private(&mut area);
        assert_eq!(&area[0xa4..0xa8], &0x800u32.to_le_bytes());
        assert_eq!(&area[0xfc..0x100], &0x18000u32.to_le_bytes());
        assert_eq!(&area[0x100..0x104], &2u32.to_le_bytes());
        assert_eq!(area[0x78..0x7c], 0x20000u32.to_le_bytes());
        assert_eq!(area[0x94..0x9c], 0x0000_8000_0000_8000u64.to_le_bytes());
        assert_eq!(area[0x9c..0xa4], 0x0002_0000_0002_0000u64.to_le_bytes());
        for i in [0x77, 0x7c, 0x93, 0xa8, 0xfb, 0x104, 0x123, 0x143] {
            assert_eq!(area[i], 0xa5);
        }
        for (id, size, offset, len) in [
            (0x801402, 3, 0x124, 3),
            (0x801307, 3, 0x127, 3),
            (0x801713, 2, 0x12a, 2),
            (0x801109, 48, 0x12c, 23),
            (0x20801315, 16, 0, 0),
        ] {
            let mut data = [0xa5; 49];
            for bad in [size - 1, size + 1] {
                assert_eq!(
                    dispatch_rm_control(None, id, &mut data[..bad]),
                    NvStatus::INVALID_ARGUMENT
                );
                assert_eq!(data, [0xa5; 49]);
            }
            if id == 0x801109 {
                assert_eq!(
                    dispatch_rm_control(None, id, &mut data[..size]),
                    NvStatus::NOT_SUPPORTED
                );
                assert_eq!(data, [0xa5; 49]);
                data[24..28].fill(0);
                data[32..40].fill(0);
                data[40] = 0;
            }
            assert_eq!(
                dispatch_rm_control(None, id, &mut data[..size]),
                NvStatus::OK
            );
            assert_eq!(&data[..len], &area[offset..offset + len]);
            assert_eq!(data[size], 0xa5);
            if id == 0x801109 {
                assert_eq!(data[23], 0xa5);
                assert_eq!(&data[24..28], &[0; 4]);
                assert_eq!(&data[28..32], &[0xa5; 4]);
                assert_eq!(&data[32..40], &[0; 8]);
                assert_eq!(data[40], 1);
                assert_eq!(&data[41..48], &[0xa5; 7]);
            }
            if id == 0x20801315 {
                assert_eq!(&data[..16], &[0; 16]);
            }
        }
        // 0x80170d is the pointer-bearing channel list command.
        let mut list = [0x5a; 24];
        assert_eq!(
            dispatch_rm_control(None, 0x80170d, &mut list),
            NvStatus::NOT_SUPPORTED
        );
        assert_eq!(list, [0x5a; 24]);
    }
}

#[cfg(test)]
mod indexed_tests {
    use super::super::controls::{dispatch_rm_control_with_gpu_id, finish_bus_info};
    use super::*;

    #[test]
    fn bus_halves_and_pci_identity_are_independent_and_ordered() {
        let mut params = [0xa5; 0x1a4];
        let indices = [0x32u32, 0x0d, 0x0f, 0x0b, 0x0c, 0x0e, 0, 0x0d];
        params[..4].copy_from_slice(&(indices.len() as u32).to_le_bytes());
        for (i, id) in indices.iter().enumerate() {
            params[4 + 8 * i..8 + 8 * i].copy_from_slice(&id.to_le_bytes());
        }
        assert_eq!(
            dispatch_rm_control_with_gpu_id(None, 0x0600, 0x20801823, &mut params),
            NvStatus::OK
        );
        for (i, value) in [32u32, 0, 6, 5, 5, 2, 3, 0].iter().enumerate() {
            assert_eq!(&params[4 + 8 * i..8 + 8 * i], &indices[i].to_le_bytes());
            assert_eq!(&params[8 + 8 * i..12 + 8 * i], &value.to_le_bytes());
        }
        params[8..12].copy_from_slice(&77u32.to_le_bytes());
        params[64..68].copy_from_slice(&81u32.to_le_bytes());
        let mut expected = params;
        assert_eq!(
            finish_bus_info(NvStatus::NOT_SUPPORTED, 0x0700, None, &mut params),
            NvStatus::NOT_SUPPORTED
        );
        assert_eq!(params, expected);
        expected[24..28].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(
            finish_bus_info(NvStatus::OK, 0x0700, None, &mut params),
            NvStatus::OK
        );
        assert_eq!(params, expected);
    }

    #[test]
    fn malformed_inventory_is_bounded_and_bad_bus_index_stops_immediately() {
        for (cmd, len, cap) in [(0x20801823, 0x1a4, 52u32), (0x20801303, 0x404, 128)] {
            for count in [0, cap + 1] {
                let mut p = [0xa5; 0x405];
                p[..4].copy_from_slice(&count.to_le_bytes());
                let before = p;
                assert_eq!(
                    dispatch_rm_control_with_gpu_id(None, 0x0600, cmd, &mut p[..len]),
                    NvStatus::INVALID_ARGUMENT
                );
                assert_eq!(p, before);
            }
            for n in [len - 1, len + 1] {
                let mut p = [0; 0x405];
                p[..4].copy_from_slice(&1u32.to_le_bytes());
                assert_eq!(
                    dispatch_rm_control_with_gpu_id(None, 0x0600, cmd, &mut p[..n]),
                    NvStatus::INVALID_ARGUMENT
                );
            }
        }
        let mut p = [0xa5; 0x1a4];
        for (i, x) in [3u32, 0, 99, 52, 99, 0, 99].iter().enumerate() {
            p[4 * i..4 * i + 4].copy_from_slice(&x.to_le_bytes());
        }
        assert_eq!(
            dispatch_rm_control_with_gpu_id(None, 0x0600, 0x20801823, &mut p),
            NvStatus::INVALID_ARGUMENT
        );
        assert_eq!(&p[8..12], &3u32.to_le_bytes());
        assert_eq!(&p[16..20], &0u32.to_le_bytes());
        assert_eq!(&p[24..28], &99u32.to_le_bytes());
    }
}
