//! Live RTX 5090 (`GB202` / R620) hardware execution engine:
//! - Per-process Blackwell `GMMU_FMT_VERSION_3` 6-level wrapper (`PD4 -> PD3 -> WDDM PD2`)
//!   with private KMD 40-bit sub-window at `0x0000_00ff_ffe0_0000` (`PD2[3] -> KMD_PD1[511] -> KMD_PD0[255] -> KMD_PT_4K`).
//! - Live GSP-RM `FERMI_VASPACE_A` (`0x90f1`, externally owned) + `NV0080_CTRL_CMD_DMA_SET_PAGE_DIRECTORY` (`0x0080_1813`).
//! - Per-context live GSP-RM `KEPLER_CHANNEL_GROUP_A` (`0xa06c`) + `BLACKWELL_CHANNEL_GPFIFO_B` (`0xca6f`)
//!   + `BLACKWELL_COMPUTE_B` (`0xcec0`) / `BLACKWELL_B` (`0xce97`) / `BLACKWELL_DMA_COPY_B` (`0xcab5`).
//! - Hardware GPFIFO ring submission + 64-bit WFI semaphore release + BAR0 `0x00BB_0090` doorbell.
//!
//! Allocated exclusively in NonPagedPool to maintain `largest_stack <= 1024` and `simd_instructions == 0`.

use crate::dma::{DmaAllocation, DEFAULT_DMA_MAX_PHYS};
use crate::gsp_session::GspRuntimeSession;
use crate::klog;
use crate::nt::{
    ExAllocatePool2, ExFreePoolWithTag, KeDelayExecutionThread, KeQueryUnbiasedInterruptTime,
    NVWIN_POOL_TAG, POOL_FLAG_NON_PAGED,
};
use crate::pci::MappedBar0;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use nv_win_abi::NvStatus;
use nv_win_core::channels::{GpEntry, HostFormat};
use nv_win_core::fifo::{NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, USERD_GP_GET, USERD_GP_PUT};
use nv_win_core::gpu::MmioAccess;
use nv_win_core::mmu::{
    encode_dual_pde0_v2, encode_dual_pde0_v3, encode_pde_v2, encode_pde_v3,
    encode_pte_v2_with_kind, encode_pte_v3_with_kind, Aperture, Protection, Pte, K4,
    V2_PDE_INVALID, V3_PDE_INVALID,
};

pub const MAX_HW_VASPACES: usize = 32;
/// Channel slots over all processes. A context without a slot gets no channel and its work is lost (`HwNoSlot`).
pub const MAX_HW_CHANNELS: usize = 64;
/// Channels in one address space: the KMD's GPU VA windows below hold 16 (`HwChannel::win`).
const KMD_CH_WINDOWS: usize = 16;

/// Private 2 MiB KMD GPU VA window inside 40-bit GPFIFO segment (`PD2[3] -> PD1[511] -> PD0[255]`).
/// Covers `512` x `4 KiB` pages: 16 windows (`HwChannel::win`) x 32 pages (`0x2_0000` B per channel).
pub const KMD_VA_BASE: u64 = 0x0000_00ff_ffe0_0000;
/// Private 254 MiB KMD GR context buffer GPU VA window (`PD2[3] -> PD1[511] -> PD0[128..254]`):
/// - `0x0000_00ff_f000_0000..0x0000_00ff_f800_0000` (128 MiB): GPU-global GR context buffers
/// - `0x0000_00ff_f800_0000..0x0000_00ff_fc00_0000` (64 MiB): 16 x 4 MiB fixed per-channel `MAIN` + `PATCH`
pub const KMD_GR_VA_BASE: u64 = 0x0000_00ff_f000_0000;
const KMD_CH_GR_VA_BASE: u64 = 0x0000_00ff_f800_0000;
const KMD_CH_GR_STRIDE: u64 = 0x0040_0000; // 4 MiB per channel (>= 0x377000 + 0x9000)
/// `0x0000_00ff_fc00_0000..0x0000_00ff_fd00_0000` (16 MiB): 16 channels x 7 siblings x 128 KiB
const KMD_SIB_VA_BASE: u64 = 0x0000_00ff_fc00_0000;
const KMD_SIB_CH_STRIDE: u64 = 0x0010_0000; // 1 MiB per HwChannel (up to 8 x 128 KiB)
const KMD_SIB_SLOT_STRIDE: u64 = 0x0002_0000; // 128 KiB per sibling channel
const GR0_SIBLING_COUNT: usize = 7;
const SIB_GPFIFO_RING_BYTES: usize = 0x4000; // 16 KiB = 2,048 GPFIFO entries per sibling
const SIB_GPFIFO_ENTRIES: u32 = (SIB_GPFIFO_RING_BYTES / 8) as u32;
const SIB_GPFIFO_MASK: u32 = SIB_GPFIFO_ENTRIES - 1;
const KMD_GR_PD0_START: usize = 128;
const KMD_GR_PT_SLOTS: usize = 127;
const KMD_PD2_INDEX: usize = 3;
const KMD_PD1_INDEX: usize = 511;
const KMD_PD0_INDEX: usize = 255;

/// Number of GPU-wide global GR context buffers managed for `PROMOTE_CTX`; the last two (`FECS_EVENT`,
/// `PRIV_ACCESS_MAP`) are promoted on GA10x only and have size 0 on `GB202`.
const GR_GLOBAL_COUNT: usize = 9;
/// `PROMOTE_CTX` buffer IDs of the global buffers: BUNDLE_CB, PAGEPOOL, ATTRIBUTE_CB, RTV_CB, GFXP_POOL,
/// GFXP_CTRL_BLK, UNRESTRICTED_PRIV_ACCESS_MAP, FECS_EVENT, PRIV_ACCESS_MAP.
/// PRIVILEGE_KERNEL channels on PF map bufferId = 11 (UNRESTRICTED_PRIV_ACCESS_MAP), NOT 10.
const GR_GLOBAL_IDS: [u16; GR_GLOBAL_COUNT] = [3, 4, 5, 6, 7, 8, 11, 9, 10];
/// Their slots in `engineContextBuffersInfo` (`0x2080_0a32`).
const GR_GLOBAL_SLOTS: [usize; GR_GLOBAL_COUNT] =
    [0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x18, 0x17, 0x18];
/// The ones `PROMOTE_CTX` initializes, once per GPU.
const GR_GLOBAL_INIT_ONCE: [bool; GR_GLOBAL_COUNT] =
    [false, false, false, false, false, true, true, true, true];
/// Index of `PRIV_ACCESS_MAP` (id 10): initialized but never mapped for a privileged channel (`bNonmapped`).
const GR_GLOBAL_NONMAPPED: usize = 8;
/// `NV_LITTER_NUM_SUBCTX` on Blackwell `GB202`: 64 x 4 KiB per-VEID subcontext headers appended to `MAIN`.
const GB202_SUBCTX_HEADER_BYTES: usize = 64 * 0x1000;

/// Per-channel GPFIFO ring size: `64 KiB` (`8,192` x `8 B` entries = `16` x `4 KiB` pages).
const GPFIFO_RING_BYTES: usize = 0x1_0000;
const GPFIFO_ENTRIES: u32 = (GPFIFO_RING_BYTES / 8) as u32;
const GPFIFO_MASK: u32 = GPFIFO_ENTRIES - 1;

/// RM class IDs verified against `NVIDIA/open-gpu-kernel-modules` `621.73.03` for `GB202` (RTX 5090).
const CLASS_FERMI_VASPACE_A: u32 = 0x90f1;
const CLASS_KEPLER_CHANNEL_GROUP_A: u32 = 0xa06c;
const CLASS_BLACKWELL_CHANNEL_GPFIFO_B: u32 = 0xca6f;
const CLASS_BLACKWELL_COMPUTE_B: u32 = 0xcec0;
const CLASS_BLACKWELL_B: u32 = 0xce97;
const CLASS_BLACKWELL_DMA_COPY_B: u32 = 0xcab5;
const CLASS_KEPLER_INLINE_TO_MEMORY_B: u32 = 0xa140;
const CLASS_FERMI_TWOD_A: u32 = 0x902d;

/// RM control commands verified against `621.73.03` / `620.85.02`.
const CTRL_DMA_SET_PAGE_DIRECTORY: u32 = 0x0080_1813;
const CTRL_STATIC_KGR_GET_CTX_BUFS: u32 = 0x2080_0a32;
/// `NV2080_CTRL_CMD_INTERNAL_STATIC_KGR_GET_INFO` (620: `0xfc0` B, `MAX_SUBCTX_COUNT` at `+0x164`).
const CTRL_STATIC_KGR_GET_INFO: u32 = 0x2080_0a2a;
/// `bPerSubctxHeaderSupported` at `+0x00` (8 B).
const CTRL_STATIC_KGR_GET_SUBCTX_HDR: u32 = 0x2080_0a48;
const CTRL_GPU_PROMOTE_CTX: u32 = 0x2080_012b;
const CTRL_GR_CTXSW_ZCULL_BIND: u32 = 0x2080_1207;
const CTRL_GPU_EVICT_CTX: u32 = 0x2080_012c;
const CTRL_TSG_GPFIFO_SCHEDULE: u32 = 0xa06c_0101;
/// `NVA06C_CTRL_CMD_INTERNAL_PROMOTE_FAULT_METHOD_BUFFERS` (0x58 B).
const CTRL_TSG_PROMOTE_METHOD_BUFFERS: u32 = 0xa06c_010a;
/// `NV2080_CTRL_CMD_CE_GET_FAULT_METHOD_BUFFER_SIZE` (u32).
const CTRL_CE_GET_METHOD_BUFFER_SIZE: u32 = 0x2080_2a08;
const CTRL_CHAN_GPFIFO_SCHEDULE: u32 = 0xa06f_0103;
/// `NVA06F_CTRL_CMD_BIND` (engineType u32): ties a channel to its engine (nouveau `r535_chan_ramfc_write`).
const CTRL_CHAN_BIND: u32 = 0xa06f_0104;
const CTRL_CHAN_STOP_CHANNEL: u32 = 0xa06f_0112;
const CTRL_CHAN_GET_WORK_SUBMIT_TOKEN: u32 = 0xc36f_0108;

/// Blackwell `GB202` PF VREG MMU TLB invalidate & L2 sysmem invalidate BAR0 offsets (`gb100/dev_vm.h`).
const BAR0_MMU_INVALIDATE: u32 = 0x00b8_30b0;
const BAR0_L2_SYSMEM_INVALIDATE: u32 = 0x00b8_0f10;
const BAR0_L2_SYSMEM_INVALIDATE_COMPLETED: u32 = 0x00b8_0f14;

/// Exact R620.85.02 Blackwell `GB202` synchronous MMU TLB flush (`ACK_GLOBALLY | SYS_MEMBAR | ALL_PDB | ALL_VA`)
/// + GPU L2 sysmem cache invalidation so newly updated PTEs/PDEs and user-mode pushbuffers are immediately coherent.
#[inline(never)]
pub fn flush_tlb_gb202(bar0: &mut MappedBar0) {
    if is_ampere() {
        flush_tlb_ga10x(bar0);
        return;
    }
    fence(Ordering::SeqCst);
    let mut attempt = 0u32;
    while attempt < 2 {
        let mut spins = 0u32;
        while (bar0.read32(BAR0_MMU_INVALIDATE) & 0x8000_0000) != 0 && spins < 100_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        // TRIGGER(31) | ACK_GLOBALLY(7) | SYS_MEMBAR(6) | ALL_PDB(1) | ALL_VA(0) = 0x8000_00c3
        bar0.write32(BAR0_MMU_INVALIDATE, 0x8000_00c3);
        let mut status = bar0.read32(BAR0_MMU_INVALIDATE);
        spins = 0;
        while (status & 0x8000_0000) != 0 && spins < 100_000 {
            core::hint::spin_loop();
            status = bar0.read32(BAR0_MMU_INVALIDATE);
            spins += 1;
        }
        // Retry once if HW reported SKIPPED (bit 30).
        if (status & 0x4000_0000) == 0 {
            break;
        }
        attempt += 1;
    }
    // Also flush GPU L2 cached sysmem lines (GB202 NV_VIRTUAL_FUNCTION_PRIV_FUNC_L2_SYSMEM_INVALIDATE).
    let tok = bar0.read32(BAR0_L2_SYSMEM_INVALIDATE) & 0x7fff_ffff;
    let mut spins = 0u32;
    while spins < 50_000 {
        let comp = bar0.read32(BAR0_L2_SYSMEM_INVALIDATE_COMPLETED);
        if (comp & 0x8000_0000) == 0 {
            break;
        }
        let diff = tok.wrapping_sub(comp & 0x7fff_ffff) & 0x7fff_ffff;
        if diff > 140 {
            break;
        }
        core::hint::spin_loop();
        spins += 1;
    }
    fence(Ordering::SeqCst);
}

/// GA10x (Ampere) adapter: GMMU Ver2 page tables, Ampere classes and the GA10x TLB invalidate. Set once when
/// a GA10x GSP-RM session is admitted (before any context exists); false = Blackwell GB202 (the default).
pub static AMPERE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn is_ampere() -> bool {
    AMPERE.load(Ordering::Relaxed)
}

/// Single PDE in the adapter's format (Ver2 on GA10x, Ver3 on GB202).
pub fn mmu_pde(pa: u64, ap: Aperture, volatile: bool) -> Result<u64, nv_win_core::mmu::Error> {
    if is_ampere() {
        encode_pde_v2(pa, ap, volatile)
    } else {
        encode_pde_v3(pa, ap, volatile)
    }
}

/// Dual PDE0 in the adapter's format.
pub fn mmu_dual_pde0(
    big: Option<(u64, Aperture, bool)>,
    small: Option<(u64, Aperture, bool)>,
) -> Result<[u64; 2], nv_win_core::mmu::Error> {
    if is_ampere() {
        encode_dual_pde0_v2(big, small)
    } else {
        encode_dual_pde0_v3(big, small)
    }
}

/// 4 KiB PTE with `kind` in the adapter's format (GENERIC_MEMORY is 6 on both).
pub fn mmu_pte_kind(p: Pte, kind: u8) -> Result<u64, nv_win_core::mmu::Error> {
    if is_ampere() {
        encode_pte_v2_with_kind(p, kind)
    } else {
        encode_pte_v3_with_kind(p, kind)
    }
}

/// Invalid PDE value in the adapter's format.
#[inline]
pub fn mmu_pde_invalid() -> u64 {
    if is_ampere() {
        V2_PDE_INVALID
    } else {
        V3_PDE_INVALID
    }
}

/// Physical address in a PDE (aperture `ap`: 1 video, 2/3 system) in the adapter's format.
fn entry_pa(e: u64, ap: u64) -> u64 {
    if is_ampere() {
        ((e >> 8)
            & if ap >= 2 {
                0x3fff_ffff_ffff
            } else {
                0x01ff_ffff
            })
            << 12
    } else {
        e & 0x000f_ffff_ffff_f000
    }
}

/// Physical address in a PTE (aperture `ap`: 0 video, 2/3 system); the Ver2 address field is the same as a PDE's.
fn pte_pa(e: u64, ap: u64) -> u64 {
    entry_pa(e, ap)
}

/// Zeroes one 4 KiB page of video memory through the BAR0 window (`NV_PBUS_BAR0_WINDOW` 0x1700, 64 KiB steps,
/// seen at BAR0 0x70_0000), restoring the window after.
fn vram_zero_page(bar0: &mut MappedBar0, pa: u64) {
    let old = bar0.read32(0x1700);
    bar0.write32(0x1700, (pa >> 16) as u32);
    let _ = bar0.read32(0x1700);
    let base = 0x0070_0000 + (pa & 0xffff) as u32;
    for i in 0..0x400u32 {
        bar0.write32(base + i * 4, 0);
    }
    let _ = bar0.read32(base);
    bar0.write32(0x1700, old);
}

/// GA10x engine clock/power gating snapshot (`tag`): NV_PMC_ENABLE 0x200 and
/// NV_PMC_DEVICE_ENABLE 0x600 (ga102 dev_pmc.h), then the 32 engine gate-control words at 0x20200 + 4 i
/// (NV_THERM_GATE_CTRL in nouveau gk104 therm: ENG_CLK 1:0 run/auto/stop, BLK_CLK 3:2, ENG_PWR 5:4, filters
/// 15:8), six words a line from 0x20200 + 24 a. With `topo`, also the raw device-info table (0x22800, `GtTop`).
#[inline(never)]
pub fn log_gate_state(bar0: &MappedBar0, tag: &[u8], topo: bool) {
    // six words a line after the first: (first << 32 | second) pairs
    let line = |tag: &[u8], a: u64, base: u32, n: u32| {
        let w = |k: u32| if k < n { u64::from(bar0.read32(base + k * 4)) } else { 0 };
        klog::record(tag, a, w(0) << 32 | w(1), w(2) << 32 | w(3), w(4) << 32 | w(5));
    };
    klog::record(tag, 0xff, u64::from(bar0.read32(0x200)), u64::from(bar0.read32(0x600)), 0);
    for l in 0..6u32 {
        line(tag, u64::from(l), 0x0002_0200 + l * 24, if l == 5 { 2 } else { 6 });
    }
    if topo {
        let rows = (bar0.read32(0x0002_24fc) >> 20).min(64);
        for r in (0..rows).step_by(6) {
            line(b"GtTop", u64::from(r), 0x0002_2800 + r * 4, (rows - r).min(6));
        }
    }
}

/// Finds channel `chid` in the runlist GSP-RM submitted for copy engine `ce` (device info type 0x13, instance `ce`)
/// and returns its NV_RAMRL entry: (instance pa, instance target 5:4, USERD pa, USERD target 7:6). Only a runlist
/// in video memory is read (through PRAMIN).
fn find_rl_chan(bar0: &mut MappedBar0, ce: u32, chid: u32) -> Option<(u64, u32, u64, u32)> {
    let rows = (bar0.read32(0x0002_24fc) >> 20).min(256);
    let (mut n, mut ty, mut inst, mut rl) = (0u32, u32::MAX, 0u32, 0u32);
    let mut found = 0u32;
    for i in 0..rows {
        let d = bar0.read32(0x0002_2800 + i * 4);
        if d == 0 && n == 0 {
            continue;
        }
        match n {
            0 => {
                ty = (d >> 24) & 0x3f;
                inst = (d >> 16) & 0xf;
            }
            2 => rl = d & 0x00ff_fc00,
            _ => {}
        }
        n += 1;
        if d & 0x8000_0000 != 0 {
            continue;
        }
        if ty == 0x13 && inst == ce && rl != 0 {
            found = rl;
            break;
        }
        (n, ty, rl) = (0, u32::MAX, 0);
    }
    if found == 0 {
        return None;
    }
    let (blo, bhi, sub) = (bar0.read32(found + 0x80), bar0.read32(found + 0x84), bar0.read32(found + 0x88));
    if blo & 3 != 0 {
        return None;
    }
    let base = u64::from(bhi & 0xff) << 32 | u64::from(blo & 0xffff_f000);
    for k in 0..u64::from(sub & 0xffff).min(64) {
        let lo = vram_read64(bar0, base + k * 16);
        let hi = vram_read64(bar0, base + k * 16 + 8);
        if lo & 1 == 0 && (hi & 0xfff) as u32 == chid {
            let userd = (lo & 0xffff_ff00) | ((lo >> 32) & 0xff) << 32;
            let inst_pa = (hi & 0xffff_f000) | (hi >> 32) << 32;
            return Some((inst_pa, ((lo >> 4) & 3) as u32, userd, ((lo >> 6) & 3) as u32));
        }
    }
    None
}

/// Writes 8 bytes of video memory through the BAR0 window (0x1700), restoring the window after.
fn vram_write64(bar0: &mut MappedBar0, pa: u64, v: u64) {
    let old = bar0.read32(0x1700);
    bar0.write32(0x1700, (pa >> 16) as u32);
    let _ = bar0.read32(0x1700);
    let at = 0x0070_0000 + (pa & 0xffff) as u32;
    bar0.write32(at, v as u32);
    bar0.write32(at + 4, (v >> 32) as u32);
    let _ = bar0.read32(at);
    bar0.write32(0x1700, old);
}

/// Reads 8 bytes of video memory through the BAR0 window (0x1700), restoring the window after.
fn vram_read64(bar0: &mut MappedBar0, pa: u64) -> u64 {
    let old = bar0.read32(0x1700);
    bar0.write32(0x1700, (pa >> 16) as u32);
    let _ = bar0.read32(0x1700);
    let at = 0x0070_0000 + (pa & 0xffff) as u32;
    let v = u64::from(bar0.read32(at)) | u64::from(bar0.read32(at + 4)) << 32;
    bar0.write32(0x1700, old);
    v
}

/// Walks BAR2's GMMU Ver2 page tables for `va` (`B2walk`): NV_PBUS_BAR2_BLOCK 0x1714 (MODE 31, TARGET 29:28,
/// PTR 27:0 << 12) gives the instance block, its 0x200 the page directory (TARGET 1:0, VER2 10, BIG 64K 11,
/// address 63:12). Ver2, 49-bit VA (`mmu.rs`): PD3 48:47, PD2 46:38, PD1 37:29 (8 B entries), PD0 28:21 (16 B:
/// big then small), PT 20:16 (64 KiB) or 20:12 (4 KiB). PDE: APERTURE 2:1 (1 = VID), address 53:8 = pa >> 12;
/// PTE: VALID 0, APERTURE 2:1 (0 = VID, 2/3 = SYS), address 53:8. One line per level: level, entry pa, entry, va.
/// Stops at the first entry outside video memory (system memory is not readable here).
#[inline(never)]
pub fn log_bar2_walk(bar0: &mut MappedBar0, va: u64) {
    let blk = bar0.read32(0x1714);
    let inst = u64::from(blk & 0x0fff_ffff) << 12;
    let pdb = vram_read64(bar0, inst + 0x200);
    klog::record(b"B2walk", 0xb, u64::from(blk), pdb, va);
    if blk & 0x3000_0000 != 0 || pdb & 3 != 0 {
        return;
    }
    let mut table = pdb & 0xffff_ffff_ffff_f000;
    let levels: [(u32, u64, u64); 4] = [(3, 47, 0x3), (2, 38, 0x1ff), (1, 29, 0x1ff), (0, 21, 0xff)];
    for (lvl, shift, mask) in levels {
        let idx = (va >> shift) & mask;
        let size = if lvl == 0 { 16 } else { 8 };
        let at = table + idx * size;
        let e = vram_read64(bar0, at);
        let e2 = if lvl == 0 { vram_read64(bar0, at + 8) } else { 0 };
        klog::record(b"B2walk", u64::from(lvl), at, e, e2);
        let (pde, big) = if lvl == 0 {
            // small 4 KiB table first, then the big 64 KiB one
            if (e2 >> 1) & 3 != 0 { (e2, false) } else { (e, true) }
        } else {
            (e, false)
        };
        if (pde >> 1) & 3 != 1 {
            return;
        }
        table = ((pde >> 8) & 0x3f_ffff_ffff_ffff) << 12;
        if lvl == 0 {
            let (s, m) = if big { (16, 0x1f) } else { (12, 0x1ff) };
            let at = table + ((va >> s) & m) * 8;
            let pte = vram_read64(bar0, at);
            klog::record(b"B2walk", if big { 0x64 } else { 0x4 }, at, pte, ((pte >> 8) & 0x3f_ffff_ffff_ffff) << 12);
        }
    }
}

/// GA10x: logs host state for a hang, register layout from nouveau `ga100` (`top`, `fifo`): for GR and each copy
/// engine in the device info (0x22800), its runlist's engine status (`HgEng`: type << 8 | instance, runlist base,
/// ENGINE_STATUS +0x200 + 0x40 e, +0x224 + 0x40 e, runlist interrupts +0x100); then each PBDMA that has an
/// interrupt or is busy (`HgPbd`: id, INTR_0 0x40108, INTR_1 0x40148, CHID 0x40120 << 32 | STATUS 0x4015c).
#[inline(never)]
pub fn log_fifo_state(bar0: &mut MappedBar0) {
    if !is_ampere() {
        return;
    }
    let rows = (bar0.read32(0x0002_24fc) >> 20).min(256);
    let (mut n, mut ty, mut inst, mut rl, mut eng) = (0u32, u32::MAX, 0u32, 0u32, 0u32);
    for i in 0..rows {
        let d = bar0.read32(0x0002_2800 + i * 4);
        if d == 0 && n == 0 {
            continue;
        }
        match n {
            0 => {
                ty = (d >> 24) & 0x3f;
                inst = (d >> 16) & 0xf;
            }
            2 => {
                rl = d & 0x00ff_fc00;
                eng = d & 3;
            }
            _ => {}
        }
        n += 1;
        if d & 0x8000_0000 != 0 {
            continue;
        }
        if (ty == 0 || ty == 0x13) && rl != 0 {
            klog::record(
                b"HgEng",
                u64::from(ty << 8 | inst),
                u64::from(rl),
                u64::from(bar0.read32(rl + 0x200 + eng * 0x40)) << 32
                    | u64::from(bar0.read32(rl + 0x224 + eng * 0x40)),
                u64::from(bar0.read32(rl + 0x100)),
            );
            if ty == 0x13 {
                // ga100 dev_runlist.ref: the scheduler side of a suspended PBDMA. `HgRl`: SCHED_DISABLE 0x94 <<
                // 32 | PREEMPT 0x98, INFO 0x108 << 32 | INTR_BAD_TSG 0x174, SUBMIT 0x88 << 32 | SUBMIT_INFO 0x8c.
                // `HgRl2`: ENGINE_STATUS1 << 32 | STATUS_DEBUG (0x204/0x228 + 0x40 e), STATUS_INST << 32 |
                // NEXT_INST (0x210/0x218), CTXSW_TIMEOUT_CONFIG 0x220 << 32 | CHANNEL_CONFIG 0x004.
                // `HgChr`: channel RAM (CHANNEL_CONFIG & ~0xf) of channels 0..7, two per word.
                let r = |o: u32| u64::from(bar0.read32(rl + o));
                let e = eng * 0x40;
                klog::record(
                    b"HgRl",
                    u64::from(ty << 8 | inst),
                    r(0x94) << 32 | r(0x98),
                    r(0x108) << 32 | r(0x174),
                    r(0x88) << 32 | r(0x8c),
                );
                klog::record(
                    b"HgRl2",
                    r(0x204 + e) << 32 | r(0x228 + e),
                    r(0x210 + e) << 32 | r(0x218 + e),
                    r(0x220 + e) << 32 | r(0x004),
                    r(0x000) << 32 | r(0x008),
                );
                // The runlist RM submitted (`HgRlB`: SUBMIT_BASE_LO 0x80 (TARGET 1:0, PTR 31:12), BASE_HI 0x84,
                // SUBMIT 0x88 (LENGTH 15:0, OFFSET 31:16)), then each 16-byte entry (`HgRlE`, dev_ram.ref
                // NV_RAMRL_ENTRY: TSG = word0 bit 0, TIMESLICE_SCALE 19:16, TIMEOUT 31:24, LENGTH word1, TSGID word2;
                // channel = USERD target 7:6 / ptr word0 31:8 + word1, INST target 5:4, CHID word2 11:0, inst
                // ptr word2 31:12 + word3) while it is in video memory (read through PRAMIN).
                let (blo, bhi, sub) = (bar0.read32(rl + 0x80), bar0.read32(rl + 0x84), bar0.read32(rl + 0x88));
                let base = u64::from(bhi & 0xff) << 32 | u64::from(blo & 0xffff_f000);
                klog::record(b"HgRlB", u64::from(ty << 8 | inst), u64::from(blo), u64::from(bhi), u64::from(sub));
                if blo & 3 == 0 && base != 0 {
                    for k in 0..u64::from(sub & 0xffff).min(8) {
                        let lo = vram_read64(bar0, base + k * 16);
                        let hi = vram_read64(bar0, base + k * 16 + 8);
                        klog::record(b"HgRlE", u64::from(ty << 8 | inst) << 32 | k, lo, hi, base + k * 16);
                    }
                }
                let ch = bar0.read32(rl + 0x004) & 0xffff_fff0;
                if ch != 0 && ch != 0xbadf_5040 & 0xffff_fff0 {
                    let c = |i: u32| u64::from(bar0.read32(ch + i * 4));
                    klog::record(
                        b"HgChr",
                        u64::from(ch),
                        c(0) << 32 | c(1),
                        c(2) << 32 | c(3),
                        c(4) << 32 | c(5),
                    );
                }
            }
        }
        (n, ty, rl, eng) = (0, u32::MAX, 0, 0);
    }
    for id in 0..16u32 {
        let b = 0x0004_0000 + id * 0x800;
        let (i0, i1, st) = (bar0.read32(b + 0x108), bar0.read32(b + 0x148), bar0.read32(b + 0x15c));
        if i0 == 0xbadf_5040 || (i0 == 0 && i1 == 0 && st & 0xe000 == 0) {
            continue;
        }
        klog::record(
            b"HgPbd",
            u64::from(id),
            u64::from(i0),
            u64::from(i1),
            u64::from(bar0.read32(b + 0x120)) << 32 | u64::from(st),
        );
        if st & 0xe000 != 0 && i0 != 0xbadf_1100 {
            // The whole busy PBDMA, 0x000..0x210: offset, then six words as three pairs (`HgPbR`).
            for o in (0..0x210u32).step_by(0x18) {
                let w = |k: u32| u64::from(bar0.read32(b + o + k * 4));
                klog::record(b"HgPbR", u64::from(o), w(0) << 32 | w(1), w(2) << 32 | w(3), w(4) << 32 | w(5));
            }
        }
    }
}

/// GA10x (not GA100) classes: upstream nvdriver `chip_arch.rs` `PrimaryClasses` (Ampere, impl != 0).
const CLASS_AMPERE_CHANNEL_GPFIFO_A: u32 = 0xc56f;
/// engine-selftest experiment: the copy test channel passes no instance/RAMFC/USERD memory to GSP-RM. Off: GSP-RM
/// refuses that (NV_ERR_INVALID_ARGUMENT, 13 Dec); on GSP a client channel's memory must come from the client.
const RM_OWNED_COPY_CHANNEL: bool = false;
/// engine-selftest experiment: the copy test channel gets its own GSP-RM address space whose page-table tree
/// (root, PD2, PD1, PD0, PT: five pages at KMD VRAM + 0x20000) is in video memory, covering only the KMD window.
/// Off: works (host runs through it, 13 Dec) but the copy engine still blocks, so page-table placement is not it.
const VRAM_PT_COPY_CHANNEL: bool = false;
/// engine-selftest experiment: privilege level (NV_KERNELCHANNEL_ALLOC_INTERNALFLAGS_PRIVILEGE: 0 USER, 1 ADMIN,
/// 2 KERNEL) for the copy test channel. nouveau allocates its channels as USER or ADMIN, never KERNEL.
/// ADMIN (1) tried 13 Dec: same RAMFC, copy engine still blocks.
const COPY_CHANNEL_PRIVILEGE: u32 = 2;
/// engine-selftest: run `probe_gsp_ce` (GSP-RM's own copy channel state + a VRAM alloc/free) before and after the
/// copy semaphore tests.
const CE_PROBE_GSP: bool = false;
/// engine-selftest: busy-wait this long before each copy semaphore test.
const CE_TEST_GAP_US: u64 = 0;
const CLASS_AMPERE_COMPUTE_B: u32 = 0xc7c0;
const CLASS_AMPERE_B: u32 = 0xc797;
const CLASS_AMPERE_DMA_COPY_B: u32 = 0xc7b5;

fn class_channel() -> u32 {
    if is_ampere() {
        CLASS_AMPERE_CHANNEL_GPFIFO_A
    } else {
        CLASS_BLACKWELL_CHANNEL_GPFIFO_B
    }
}
fn class_compute() -> u32 {
    if is_ampere() {
        CLASS_AMPERE_COMPUTE_B
    } else {
        CLASS_BLACKWELL_COMPUTE_B
    }
}
fn class_3d() -> u32 {
    if is_ampere() {
        CLASS_AMPERE_B
    } else {
        CLASS_BLACKWELL_B
    }
}
fn class_copy() -> u32 {
    if is_ampere() {
        CLASS_AMPERE_DMA_COPY_B
    } else {
        CLASS_BLACKWELL_DMA_COPY_B
    }
}

/// GA10x TLB invalidate (upstream nvdriver `ga10x_gsp.rs` `VfTlbInvalidate::AllPdbs`): wait idle, write
/// `TRIGGER | ALL_PDB | ALL_VA` (0x8000_0003) to `NV_VIRTUAL_FUNCTION_PRIV_MMU_INVALIDATE`, wait idle. No GB202
/// L2 sysmem step.
#[inline(never)]
fn flush_tlb_ga10x(bar0: &mut MappedBar0) {
    fence(Ordering::SeqCst);
    let wait = |bar0: &mut MappedBar0| {
        let mut spins = 0u32;
        while (bar0.read32(BAR0_MMU_INVALIDATE) & 0x8000_0000) != 0 && spins < 100_000 {
            core::hint::spin_loop();
            spins += 1;
        }
    };
    wait(bar0);
    bar0.write32(BAR0_MMU_INVALIDATE, 0x8000_0003);
    wait(bar0);
    fence(Ordering::SeqCst);
}

/// Engine types (`NV2080_ENGINE_TYPE_*`, `621.73.03`).
const ENGINE_GR0: u32 = 1;
const ENGINE_COPY0: u32 = 9;

/// `NV_ADDRESS_SPACE` / `NV_MEMORY_*` (`621.73.03`).
const ADDR_SYSMEM: u32 = 1;
const NV_MEMORY_CACHED: u32 = 0;

/// Per-WDDM-process hardware VASpace wrapping WDDM's 47-bit `PD2` under `PD4[0] -> PD3[0]`.
pub struct HwVaSpace {
    pub in_use: bool,
    /// GPU-side address of WDDM's root `PD2`, as encoded in `PD3[0]`: a host physical address
    /// when `root_ap` is system memory, a framebuffer offset when `root_ap` is `Video`. Also the
    /// lookup key for this address space.
    pub root_pd2_pa: u64,
    pub root_ap: Aperture,
    /// CPU physical address of the same root `PD2` page, for `MmMapIoSpaceEx`: equal to
    /// `root_pd2_pa` for system memory, `BAR1 base + offset` for a root in VRAM. Never map
    /// `root_pd2_pa` directly: for a VRAM root it is not a host address.
    pub root_host_pa: u64,
    pub gsp_vaspace_handle: u32,
    pub pd_bound: bool,
    pub pd4_dma: Option<DmaAllocation>,
    pub pd3_dma: Option<DmaAllocation>,
    pub kmd_pd1_dma: Option<DmaAllocation>,
    pub kmd_pd0_dma: Option<DmaAllocation>,
    pub kmd_pt_dma: Option<DmaAllocation>,
    /// Lazy 4 KiB page tables for `PD0[224..254]` (`KMD_GR_VA_BASE`, 62 MiB GR context window).
    pub kmd_gr_pts: [Option<DmaAllocation>; KMD_GR_PT_SLOTS],
    /// Mapped GPU VAs for the 8 GPU-global GR context buffers inside this VASpace.
    pub global_gr_vas: [u64; GR_GLOBAL_COUNT],
    /// Next free 64 KiB-aligned GPU VA inside `KMD_GR_VA_BASE..KMD_VA_BASE`.
    pub next_gr_va: u64,
}

/// GPU-wide global GR context buffer descriptors & DMA allocations (`GB202` `bClientRmAllocatedCtxBuffer`).
pub struct GrGlobalCtx {
    pub queried: bool,
    pub initialized: bool,
    pub main_size: usize,
    pub patch_size: usize,
    pub sizes: [usize; GR_GLOBAL_COUNT],
    pub bufs: [Option<DmaAllocation>; GR_GLOBAL_COUNT],
    /// Status of the last `PROMOTE_CTX`.
    pub promote_status: u32,
    /// GA10x golden context: an attempt was made / GSP-RM captured the image.
    pub golden_tried: bool,
    pub golden_done: bool,
}

/// Sibling hardware channel (`subctx 1..7`) inside a `GR0` TSG for concurrent multi-PB execution.
pub struct SiblingChannel {
    pub ready: bool,
    pub chan_handle: u32,
    pub compute_handle: u32,
    pub gr3d_handle: u32,
    pub twod_handle: u32,
    pub work_submit_token: u32,
    pub gp_put: u32,
    pub gpfifo_va: u64,
    pub fence_pb_va: u64,
    pub sem_va: u64,
    pub submitted_fence: AtomicU32,
    pub sem_cpu_va: AtomicU64,
    pub instance_dma: Option<DmaAllocation>,
    pub userd_dma: Option<DmaAllocation>,
    pub mthdbuf_dma: Option<DmaAllocation>,
    pub gpfifo_dma: Option<DmaAllocation>,
    pub fence_pb_dma: Option<DmaAllocation>,
    pub sem_dma: Option<DmaAllocation>,
}

/// Per-WDDM-context live GSP-RM Blackwell hardware channel.
pub struct HwChannel {
    pub in_use: bool,
    pub ready: bool,
    pub context_handle: u32,
    pub node_ordinal: u32,
    pub vaspace_idx: usize,
    /// Index of this channel's KMD GPU VA windows, unique among the channels of its address space.
    pub win: usize,
    pub tsg_handle: u32,
    pub chan_handle: u32,
    pub compute_handle: u32,
    pub gr3d_handle: u32,
    pub i2m_handle: u32,
    pub twod_handle: u32,
    pub copy_handle: u32,
    pub work_submit_token: u32,
    pub cid: u32,
    pub gp_put: u32,
    pub gpfifo_va: u64,
    pub fence_pb_va: u64,
    pub sem_va: u64,
    pub main_ctx_va: u64,
    pub patch_ctx_va: u64,
    pub pb0_ring_base: u64,
    pub last_gp_count: AtomicU32,
    pub last_gp0: AtomicU64,
    pub last_gp1: AtomicU64,
    pub last_gp2: AtomicU64,
    pub stall_fence: AtomicU32,
    pub stall_gp_count: AtomicU32,
    pub stall_gp0: AtomicU64,
    pub stall_gp1: AtomicU64,
    pub submitted_fence: AtomicU32,
    pub notified_fence: AtomicU32,
    pub pending_sib_mask: AtomicU32,
    pub engine_ordinal: AtomicU32,
    pub sem_cpu_va: AtomicU64,
    pub pending_since_us: AtomicU64,
    pub hung_logged: AtomicU32,
    pub instance_dma: Option<DmaAllocation>,
    pub userd_dma: Option<DmaAllocation>,
    pub mthdbuf_dma: Option<DmaAllocation>,
    pub err_notif_dma: Option<DmaAllocation>,
    pub gpfifo_dma: Option<DmaAllocation>,
    pub fence_pb_dma: Option<DmaAllocation>,
    pub sem_dma: Option<DmaAllocation>,
    pub main_ctx_dma: Option<DmaAllocation>,
    pub patch_ctx_dma: Option<DmaAllocation>,
    pub num_siblings: u8,
    pub siblings: [SiblingChannel; GR0_SIBLING_COUNT],
    /// engine-selftest, GA10x copy channels: CPU address of a USERD page in VRAM (BAR1 mapping), else 0.
    pub userd_io: usize,
}

/// BAR1's CPU physical address once BAR1 is a 1:1 window onto VRAM (GA10x after `ga10x_bar1_physical`), else 0.
pub static BAR1_PHYS: AtomicU64 = AtomicU64::new(0);
/// GA10x: VRAM the KMD may use for itself (base, size): the free heap below WDDM's segment 0, from GSP-RM's heap
/// start up to the segment base (rounded up to 2 MiB). 0 when there is none.
pub static KMD_VRAM_BASE: AtomicU64 = AtomicU64::new(0);
pub static KMD_VRAM_SIZE: AtomicU64 = AtomicU64::new(0);

/// USERD base for CPU access: the VRAM page's BAR1 mapping when the channel has one, else its sysmem page.
#[inline]
fn userd_base(io: usize, sysmem: *mut u8) -> *mut u8 {
    if io != 0 {
        io as *mut u8
    } else {
        sysmem
    }
}

/// Adapter-wide NonPagedPool manager for live Blackwell VASpaces and hardware channels.
pub struct HwExecManager {
    pub next_rm_handle: u32,
    pub last_ce_pb_pa: u64,
    pub poller_epoch: AtomicU64,
    pub gr_global: GrGlobalCtx,
    pub vaspaces: [HwVaSpace; MAX_HW_VASPACES],
    pub channels: [HwChannel; MAX_HW_CHANNELS],
    /// Off-stack scratch buffer for GSP-RM alloc/control payloads (largest: `0xfc0` B KGR_GET_INFO).
    pub rpc_buf: [u8; 0x1000],
    /// Off-stack scratch buffer for D3D12 GPU-resident GPFIFO entries.
    pub d3d_gp_scratch: [u64; 256],
    /// engine-selftest: the KMD fence leaves out RELEASE_WFI (false = normal fence).
    pub fence_no_wfi: bool,
}

#[inline(never)]
fn fill_invalid_pdes_4k(dma: &mut DmaAllocation, dual: bool) {
    let ptr = dma.as_mut_ptr().cast::<u64>();
    let count = dma.size() / 8;
    let mut i = 0usize;
    while i < count {
        unsafe { ptr::write_volatile(ptr.add(i), mmu_pde_invalid()) };
        i += 1;
    }
    let _ = dual;
}

#[inline(never)]
fn write_mem_desc(buf: &mut [u8], off: usize, base: u64, size: u64) {
    buf[off..off + 8].copy_from_slice(&base.to_le_bytes());
    buf[off + 8..off + 16].copy_from_slice(&size.to_le_bytes());
    buf[off + 16..off + 20].copy_from_slice(&ADDR_SYSMEM.to_le_bytes());
    buf[off + 20..off + 24].copy_from_slice(&NV_MEMORY_CACHED.to_le_bytes());
}

#[inline(never)]
fn zero_slice(buf: &mut [u8]) {
    let mut i = 0usize;
    while i < buf.len() {
        buf[i] = 0;
        i += 1;
    }
}

static D3D_SEM_CHECK: AtomicU64 = AtomicU64::new(0);

#[inline]
fn now_us() -> u64 {
    crate::nt::qpc_us()
}

#[inline(never)]
fn sleep_100us() {
    if crate::sync::SpinLock::at_or_above_dpc() {
        let dl = now_us().saturating_add(50);
        while now_us() < dl {
            core::hint::spin_loop();
        }
        return;
    }
    let ticks: i64 = -1_000; // 100 us
    unsafe {
        let _ = KeDelayExecutionThread(0, 0, &ticks);
    }
}

impl HwExecManager {
    /// Allocates and zero-initializes `HwExecManager` in NonPagedPool.
    #[inline(never)]
    pub unsafe fn alloc_uninit() -> *mut Self {
        let raw =
            unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Self>(), NVWIN_POOL_TAG) };
        if raw.is_null() {
            return ptr::null_mut();
        }
        let p = raw.cast::<Self>();
        unsafe {
            ptr::write_bytes(p, 0, 1);
            (*p).next_rm_handle = 0x7700_0001;
        }
        p
    }

    #[inline]
    fn alloc_rm_handle(&mut self) -> u32 {
        let h = self.next_rm_handle;
        self.next_rm_handle = self.next_rm_handle.wrapping_add(1);
        if self.next_rm_handle < 0x7700_0001 {
            self.next_rm_handle = 0x7700_0001;
        }
        h
    }

    /// Finds or allocates a `HwVaSpace` keyed by WDDM's root `PD2` physical address.
    #[inline(never)]
    pub unsafe fn get_or_create_vaspace(&mut self, root_pd2_pa: u64) -> Option<usize> {
        if root_pd2_pa == 0 {
            return None;
        }
        for i in 0..MAX_HW_VASPACES {
            if self.vaspaces[i].in_use && self.vaspaces[i].root_pd2_pa == root_pd2_pa {
                return Some(i);
            }
        }
        let mut slot = None;
        for i in 0..MAX_HW_VASPACES {
            if !self.vaspaces[i].in_use {
                slot = Some(i);
                break;
            }
        }
        let idx = slot?;
        let mut pd4 = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let mut pd3 = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let mut kmd_pd1 = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let mut kmd_pd0 = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let kmd_pt = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };

        fill_invalid_pdes_4k(&mut pd4, false);
        fill_invalid_pdes_4k(&mut pd3, false);
        fill_invalid_pdes_4k(&mut kmd_pd1, false);
        fill_invalid_pdes_4k(&mut kmd_pd0, true);

        // Wire PD4[0] -> PD3
        if let Ok(pde4) = mmu_pde(pd3.phys_addr(), Aperture::SystemCoherent, is_ampere()) {
            unsafe { ptr::write_volatile(pd4.as_mut_ptr().cast::<u64>(), pde4) };
        }
        // Wire KMD_PD1[511] -> KMD_PD0
        if let Ok(pde1) = mmu_pde(kmd_pd0.phys_addr(), Aperture::SystemCoherent, is_ampere()) {
            unsafe {
                ptr::write_volatile(kmd_pd1.as_mut_ptr().cast::<u64>().add(KMD_PD1_INDEX), pde1);
            }
        }
        // Wire KMD_PD0[255] -> KMD_PT (SMALL 4K half)
        if let Ok([lo, hi]) = mmu_dual_pde0(
            None,
            Some((kmd_pt.phys_addr(), Aperture::SystemCoherent, is_ampere())),
        ) {
            unsafe {
                let p0 = kmd_pd0.as_mut_ptr().cast::<u64>().add(KMD_PD0_INDEX * 2);
                ptr::write_volatile(p0, lo);
                ptr::write_volatile(p0.add(1), hi);
            }
        }
        fence(Ordering::SeqCst);

        let va = &mut self.vaspaces[idx];
        va.in_use = true;
        va.root_pd2_pa = root_pd2_pa;
        va.root_ap = Aperture::SystemCoherent;
        va.root_host_pa = root_pd2_pa;
        va.gsp_vaspace_handle = 0;
        va.pd_bound = false;
        va.pd4_dma = Some(pd4);
        va.pd3_dma = Some(pd3);
        va.kmd_pd1_dma = Some(kmd_pd1);
        va.kmd_pd0_dma = Some(kmd_pd0);
        va.kmd_pt_dma = Some(kmd_pt);
        va.next_gr_va = KMD_GR_VA_BASE;
        Some(idx)
    }

    /// Patches `PD2[3]` inside WDDM's CPU-mapped root `PD2` page to point to our KMD subtree.
    #[inline(never)]
    pub unsafe fn patch_wddm_pd2(
        &mut self,
        pd2_pa: u64,
        pd2_host_pa: u64,
        pd2_ap: Aperture,
        pd2_cpu: *mut u8,
    ) {
        if pd2_pa == 0 || pd2_cpu.is_null() {
            return;
        }
        let Some(idx) = (unsafe { self.get_or_create_vaspace(pd2_pa) }) else {
            return;
        };
        self.vaspaces[idx].root_ap = pd2_ap;
        self.vaspaces[idx].root_host_pa = pd2_host_pa;
        if let Some(ref kmd_pd1) = self.vaspaces[idx].kmd_pd1_dma {
            if let Ok(pde) = mmu_pde(kmd_pd1.phys_addr(), Aperture::SystemCoherent, is_ampere()) {
                unsafe {
                    ptr::write_volatile(pd2_cpu.cast::<u64>().add(KMD_PD2_INDEX), pde);
                }
                fence(Ordering::SeqCst);
            }
        }
    }

    /// Maps `num_pages` contiguous 4 KiB SysMem pages into `vaspace[va_idx]`'s KMD PT at `gpu_va`.
    #[inline(never)]
    fn map_kmd_pages(&mut self, va_idx: usize, gpu_va: u64, phys_base: u64, num_pages: usize) {
        let Some(ref mut pt) = self.vaspaces[va_idx].kmd_pt_dma else {
            return;
        };
        let start_idx = ((gpu_va >> 12) & 0x1ff) as usize;
        let pt_ptr = pt.as_mut_ptr().cast::<u64>();
        let mut i = 0usize;
        while i < num_pages && start_idx + i < 512 {
            let pa = phys_base + (i as u64) * K4;
            if let Ok(pte) = mmu_pte_kind(
                Pte {
                    address: pa,
                    aperture: Aperture::SystemCoherent,
                    protection: Protection::ReadWriteAtomic,
                    // GA10x: system memory uncached in L2 (VOL), as nouveau maps host memory; else a re-used push buffer
                    // slot runs stale bytes from L2 (copy engine "hang", 13 Dec).
                    cached: !is_ampere(),
                    access_counters_disabled: true,
                },
                6, // NV_MMU_PTE_KIND_GENERIC_MEMORY
            ) {
                unsafe { ptr::write_volatile(pt_ptr.add(start_idx + i), pte) };
            }
            i += 1;
        }
        fence(Ordering::SeqCst);
    }

    /// Maps `size` bytes (4 KiB multiple) of contiguous SysMem at `phys_base` to explicit `va_start`
    /// inside `vaspaces[va_idx]`'s 254 MiB KMD GR context window (`PD0[128..254]`).
    #[inline(never)]
    unsafe fn map_gr_va_at(
        &mut self,
        va_idx: usize,
        va_start: u64,
        phys_base: u64,
        size: usize,
    ) -> Option<u64> {
        let aligned = (size + 0xfff) & !0xfff;
        if va_start < KMD_GR_VA_BASE || va_start.checked_add(aligned as u64)? > KMD_VA_BASE {
            return None;
        }
        let pages = aligned / 0x1000;
        let mut p = 0usize;
        while p < pages {
            let cur_va = va_start + (p as u64) * K4;
            let pd0_idx = ((cur_va >> 21) & 0xff) as usize;
            if pd0_idx < KMD_GR_PD0_START || pd0_idx >= KMD_GR_PD0_START + KMD_GR_PT_SLOTS {
                return None;
            }
            let slot = pd0_idx - KMD_GR_PD0_START;
            if self.vaspaces[va_idx].kmd_gr_pts[slot].is_none() {
                let pt = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
                let pt_pa = pt.phys_addr();
                if let Some(ref mut pd0) = self.vaspaces[va_idx].kmd_pd0_dma {
                    if let Ok([lo, hi]) =
                        mmu_dual_pde0(None, Some((pt_pa, Aperture::SystemCoherent, is_ampere())))
                    {
                        unsafe {
                            let dst = pd0.as_mut_ptr().cast::<u64>().add(pd0_idx * 2);
                            ptr::write_volatile(dst, lo);
                            ptr::write_volatile(dst.add(1), hi);
                        }
                    }
                }
                self.vaspaces[va_idx].kmd_gr_pts[slot] = Some(pt);
            }
            let pt_idx = ((cur_va >> 12) & 0x1ff) as usize;
            if let Some(ref mut pt) = self.vaspaces[va_idx].kmd_gr_pts[slot] {
                if let Ok(pte) = mmu_pte_kind(
                    Pte {
                        address: phys_base + (p as u64) * K4,
                        aperture: Aperture::SystemCoherent,
                        protection: Protection::ReadWriteAtomic,
                        cached: !is_ampere(),
                        access_counters_disabled: true,
                    },
                    6,
                ) {
                    unsafe { ptr::write_volatile(pt.as_mut_ptr().cast::<u64>().add(pt_idx), pte) };
                }
            }
            p += 1;
        }
        fence(Ordering::SeqCst);
        Some(va_start)
    }

    #[inline(never)]
    unsafe fn alloc_and_map_gr_va(
        &mut self,
        va_idx: usize,
        phys_base: u64,
        size: usize,
    ) -> Option<u64> {
        let aligned = (size + 0xfff) & !0xfff;
        // GA10x: each buffer's VA aligned to its size (`kgraphicsMapCtxBuffer` needs it for the attribute CB).
        let align = if is_ampere() {
            (aligned.next_power_of_two() as u64).max(0x1_0000)
        } else {
            0x1_0000
        };
        let va_start = (self.vaspaces[va_idx].next_gr_va + (align - 1)) & !(align - 1);
        if va_start.checked_add(aligned as u64)? > KMD_CH_GR_VA_BASE {
            return None;
        }
        let mapped = unsafe { self.map_gr_va_at(va_idx, va_start, phys_base, aligned)? };
        self.vaspaces[va_idx].next_gr_va = va_start + (aligned as u64);
        Some(mapped)
    }

    /// Queries `NV2080_CTRL_CMD_INTERNAL_STATIC_KGR_GET_CONTEXT_BUFFERS_INFO` (`0x2080_0a32`) once
    /// and allocates GPU-wide global GR context buffers for `GB202` (`bClientRmAllocatedCtxBuffer`).
    #[inline(never)]
    unsafe fn ensure_gr_global_ctx(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
    ) -> bool {
        if self.gr_global.queried {
            return self.gr_global.main_size > 0;
        }
        let client = gsp.static_info.internal_client;
        let subdev = gsp.static_info.internal_subdevice;
        zero_slice(&mut self.rpc_buf[..0x680]);
        let res = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_STATIC_KGR_GET_CTX_BUFS,
            &mut self.rpc_buf[..0x680],
        );
        let st = match res {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        if !matches!(res, Ok(NvStatus::OK)) {
            klog::record(b"GrBufErr", u64::from(st), u64::from(subdev), 0, 0);
            return false;
        }
        let rd_sz = |buf: &[u8], idx: usize| -> usize {
            let off = idx * 8;
            u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize
        };
        let main_raw = rd_sz(&self.rpc_buf, 0x00);
        let patch_raw = rd_sz(&self.rpc_buf, 0x10);
        let mut gsz = [0usize; GR_GLOBAL_COUNT];
        let mut i = 0usize;
        while i < GR_GLOBAL_COUNT {
            let s = rd_sz(&self.rpc_buf, GR_GLOBAL_SLOTS[i]);
            gsz[i] = if s > 0 { (s + 0xfff) & !0xfff } else { 0 };
            i += 1;
        }
        // Only allocate GFXP_CTRL_BLK ([5]) if GFXP_POOL ([4]) is also non-zero.
        if gsz[4] == 0 {
            gsz[5] = 0;
        }
        let mut header_bytes = GB202_SUBCTX_HEADER_BYTES;
        if is_ampere() {
            // No GfxP pool (as upstream nvdriver `ga10x_objects.rs`); FECS event and priv-access map are kept.
            gsz[4] = 0;
            gsz[5] = 0;
            let align_of = |buf: &[u8], idx: usize| -> u64 {
                u64::from(u32::from_le_bytes(
                    buf[idx * 8 + 4..idx * 8 + 8].try_into().unwrap(),
                ))
            };
            klog::record(
                b"GrAlign",
                align_of(&self.rpc_buf, 0x00),
                align_of(&self.rpc_buf, 0x11),
                align_of(&self.rpc_buf, 0x12),
                align_of(&self.rpc_buf, 0x13),
            );
            header_bytes = unsafe { self.query_subctx_header_bytes(gsp, bar0) };
        } else {
            gsz[7] = 0;
            gsz[8] = 0;
        }
        self.gr_global.main_size = if main_raw > 0 {
            ((main_raw + 0xfff) & !0xfff) + header_bytes
        } else {
            0
        };
        self.gr_global.patch_size = if patch_raw > 0 {
            (patch_raw + 0xfff) & !0xfff
        } else {
            0
        };
        self.gr_global.sizes = gsz;
        klog::record(
            b"GrBuf0",
            self.gr_global.main_size as u64,
            self.gr_global.patch_size as u64,
            gsz[0] as u64,
            gsz[1] as u64,
        );
        klog::record(
            b"GrBuf1",
            gsz[2] as u64,
            gsz[3] as u64,
            gsz[4] as u64,
            gsz[6] as u64,
        );

        let mut g = 0usize;
        while g < GR_GLOBAL_COUNT {
            if gsz[g] > 0 {
                let dma = unsafe { DmaAllocation::alloc_coherent(gsz[g], DEFAULT_DMA_MAX_PHYS) };
                if dma.is_none() {
                    klog::record(b"GrOom", g as u64, gsz[g] as u64, 0, 0);
                }
                self.gr_global.bufs[g] = dma;
            }
            g += 1;
        }
        self.gr_global.queried = true;
        self.gr_global.main_size > 0
    }

    /// GA10x: bytes of per-subcontext headers after `MAIN` (upstream nvdriver `Ga10xGpu::ctx_sizes`):
    /// `MAX_SUBCTX_COUNT` pages when GSP-RM reports per-subcontext headers, else 0.
    #[inline(never)]
    unsafe fn query_subctx_header_bytes(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
    ) -> usize {
        let client = gsp.static_info.internal_client;
        let subdev = gsp.static_info.internal_subdevice;
        zero_slice(&mut self.rpc_buf[..0xfc0]);
        let r_info = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_STATIC_KGR_GET_INFO,
            &mut self.rpc_buf[..0xfc0],
        );
        let max_subctx = if matches!(r_info, Ok(NvStatus::OK)) {
            u32::from_le_bytes(self.rpc_buf[0x164..0x168].try_into().unwrap())
        } else {
            0
        };
        zero_slice(&mut self.rpc_buf[..8]);
        let r_hdr = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_STATIC_KGR_GET_SUBCTX_HDR,
            &mut self.rpc_buf[..8],
        );
        let supported = matches!(r_hdr, Ok(NvStatus::OK)) && self.rpc_buf[0] != 0;
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        klog::record(
            b"GrSubctx",
            code(r_info),
            u64::from(max_subctx),
            code(r_hdr),
            u64::from(supported),
        );
        if supported {
            (max_subctx.min(64) as usize) * 0x1000
        } else {
            0
        }
    }

    /// The GA10x golden context (upstream nvdriver `ga10x_objects.rs` `golden_run`). Before any client GR
    /// context, one privileged GR channel outside any TSG gets `PROMOTE_CTX` of its main, patch and all global
    /// buffers, then a 3D object without parameters: GSP-RM captures the golden image there. Then the channel and
    /// its VA space are freed. One attempt per GSP session.
    ///
    /// Call before [`Self::bind_vaspace_live`] of the caller's own VA space: binding reclaims spaces without channels.
    #[inline(never)]
    pub unsafe fn ensure_golden_ctx(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
    ) -> bool {
        if !is_ampere() || self.gr_global.golden_done {
            return true;
        }
        if self.gr_global.golden_tried || !gsp.ready {
            return false;
        }
        self.gr_global.golden_tried = true;
        if !unsafe { self.ensure_gr_global_ctx(gsp, bar0) } {
            return false;
        }
        let (Some(mut pd2), Some(inst), Some(userd), Some(mthd)) = (
            unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
            unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
            unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
            unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS) },
        ) else {
            klog::record(b"GoldOom", 0, 0, 0, 0);
            return false;
        };
        fill_invalid_pdes_4k(&mut pd2, false);
        let pd2_pa = pd2.phys_addr();
        let Some(va_idx) =
            (unsafe { self.bind_vaspace_live(gsp, bar0, pd2_pa, Aperture::SystemCoherent, pd2_pa) })
        else {
            return false;
        };
        unsafe { self.patch_wddm_pd2(pd2_pa, pd2_pa, Aperture::SystemCoherent, pd2.as_mut_ptr()) };
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        let vas_h = self.vaspaces[va_idx].gsp_vaspace_handle;

        // The channel as NVIDIA's: under the device, no GPFIFO, 0x20 entries, PRIVILEGED, engine GR0.
        let chan_h = self.alloc_rm_handle();
        let group_h = self.alloc_rm_handle();
        zero_slice(&mut self.rpc_buf[..0x178]);
        self.rpc_buf[0x10..0x14].copy_from_slice(&0x20u32.to_le_bytes());
        self.rpc_buf[0x14..0x18].copy_from_slice(&0x20u32.to_le_bytes()); // PRIVILEGED_CHANNEL
        self.rpc_buf[0x1c..0x20].copy_from_slice(&vas_h.to_le_bytes());
        self.rpc_buf[0x88..0x8c].copy_from_slice(&ENGINE_GR0.to_le_bytes());
        write_mem_desc(&mut self.rpc_buf, 0x98, inst.phys_addr(), 0x1000);
        write_mem_desc(&mut self.rpc_buf, 0xb0, userd.phys_addr(), 0x200);
        write_mem_desc(&mut self.rpc_buf, 0xc8, inst.phys_addr(), 0x200);
        write_mem_desc(&mut self.rpc_buf, 0xe0, mthd.phys_addr(), 0x1_0000);
        self.rpc_buf[0xf8..0xfc].copy_from_slice(&group_h.to_le_bytes()); // hPhysChannelGroup
        self.rpc_buf[0xfc..0x100].copy_from_slice(&0x16u32.to_le_bytes());
        let r_ch = gsp.forward_rm_alloc_live(
            bar0,
            client,
            device,
            chan_h,
            class_channel(),
            &mut self.rpc_buf[..0x178],
        );
        let cid = u32::from_le_bytes(self.rpc_buf[0x8c..0x90].try_into().unwrap());
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        klog::record(
            b"GoldCh",
            code(r_ch),
            u64::from(cid),
            u64::from(vas_h),
            inst.phys_addr(),
        );

        let mut bufs = (None, None, 0u64, 0u64);
        // A transport error leaves open whether GSP-RM has the channel; only a refusal says it has not.
        let mut owned = r_ch.is_err();
        if matches!(r_ch, Ok(NvStatus::OK)) {
            bufs = unsafe {
                self.promote_gr_channel_ctx(gsp, bar0, va_idx, KMD_CH_WINDOWS - 1, chan_h, &inst)
            };
            if bufs.2 != 0 && self.gr_global.promote_status == 0 {
                let gr_h = self.alloc_rm_handle();
                let r_3d =
                    gsp.forward_rm_alloc_live(bar0, client, chan_h, gr_h, class_3d(), &mut []);
                klog::record(b"Gold3D", code(r_3d), u64::from(class_3d()), bufs.2, bufs.3);
                self.gr_global.golden_done = matches!(r_3d, Ok(NvStatus::OK));
            }
            gsp.drain_events_to_klog(bar0);
            let r_free = gsp.forward_rm_free_live(bar0, client, device, chan_h);
            klog::record(b"GoldFree", code(r_free), 0, 0, 0);
            owned = !matches!(r_free, Ok(NvStatus::OK));
        }
        let r_vas = if owned {
            Err(NvStatus::INVALID_DATA)
        } else {
            gsp.forward_rm_free_live(bar0, client, device, vas_h)
        };
        if matches!(r_vas, Ok(NvStatus::OK)) {
            let va = &mut self.vaspaces[va_idx];
            va.gsp_vaspace_handle = 0;
            va.pd_bound = false;
            va.pd4_dma.take();
            va.pd3_dma.take();
            va.kmd_pd1_dma.take();
            va.kmd_pd0_dma.take();
            va.kmd_pt_dma.take();
            for pt in &mut va.kmd_gr_pts {
                pt.take();
            }
            va.global_gr_vas = [0; GR_GLOBAL_COUNT];
            va.next_gr_va = KMD_GR_VA_BASE;
            va.root_pd2_pa = 0;
            va.in_use = false;
            flush_tlb_gb202(bar0);
        } else {
            // GSP-RM may still use all of it: keep the memory (leaked) rather than free it under the GPU.
            klog::record(b"GoldHeld", code(r_vas), 0, 0, 0);
            core::mem::forget((pd2, inst, userd, mthd, bufs.0, bufs.1));
        }
        self.gr_global.golden_done
    }

    /// Allocates per-channel `MAIN` & `PATCH` GR context buffers, maps all GR context buffers into
    /// `va_idx`, and promotes the channel via `NV2080_CTRL_CMD_GPU_PROMOTE_CTX` (`0x2080_012b`).
    #[inline(never)]
    unsafe fn promote_gr_channel_ctx(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        win: usize,
        chan_h: u32,
        instance_dma: &DmaAllocation,
    ) -> (Option<DmaAllocation>, Option<DmaAllocation>, u64, u64) {
        if !unsafe { self.ensure_gr_global_ctx(gsp, bar0) } {
            return (None, None, 0, 0);
        }
        let Some(main_dma) = (unsafe {
            DmaAllocation::alloc_coherent(self.gr_global.main_size, DEFAULT_DMA_MAX_PHYS)
        }) else {
            klog::record(b"GrOom", 0xfe, self.gr_global.main_size as u64, 0, 0);
            return (None, None, 0, 0);
        };
        let patch_dma = if self.gr_global.patch_size > 0 {
            unsafe {
                DmaAllocation::alloc_coherent(self.gr_global.patch_size, DEFAULT_DMA_MAX_PHYS)
            }
        } else {
            None
        };

        // Ensure GPU-global GR buffers are mapped into `va_idx` (once per VASpace).
        let mut g = 0usize;
        while g < GR_GLOBAL_COUNT {
            if g != GR_GLOBAL_NONMAPPED && self.vaspaces[va_idx].global_gr_vas[g] == 0 {
                if let Some((pa, sz)) = self.gr_global.bufs[g]
                    .as_ref()
                    .map(|d| (d.phys_addr(), d.size()))
                {
                    if let Some(va) = unsafe { self.alloc_and_map_gr_va(va_idx, pa, sz) } {
                        self.vaspaces[va_idx].global_gr_vas[g] = va;
                    }
                }
            }
            g += 1;
        }
        // Map per-channel MAIN + PATCH into fixed non-leaking 4 MiB slot for window `win`.
        let ch_gr_base = KMD_CH_GR_VA_BASE + (win as u64) * KMD_CH_GR_STRIDE;
        let Some(main_va) = (unsafe {
            self.map_gr_va_at(va_idx, ch_gr_base, main_dma.phys_addr(), main_dma.size())
        }) else {
            return (Some(main_dma), patch_dma, 0, 0);
        };
        let patch_off = ((main_dma.size() as u64) + 0xffff) & !0xffff;
        let patch_va = match patch_dma.as_ref() {
            Some(d) => unsafe {
                self.map_gr_va_at(va_idx, ch_gr_base + patch_off, d.phys_addr(), d.size())
            },
            None => None,
        };

        // Synchronous GB202 TLB + L2 flush so GSP/FECS sees the newly mapped GR context buffer PTEs.
        flush_tlb_gb202(bar0);

        // Build NV2080_CTRL_GPU_PROMOTE_CTX_PARAMS (0x230 B).
        let client = gsp.static_info.internal_client;
        let subdev = gsp.static_info.internal_subdevice;
        zero_slice(&mut self.rpc_buf[..0x230]);
        self.rpc_buf[0x00..0x04].copy_from_slice(&ENGINE_GR0.to_le_bytes());
        self.rpc_buf[0x0c..0x10].copy_from_slice(&client.to_le_bytes());
        self.rpc_buf[0x10..0x14].copy_from_slice(&chan_h.to_le_bytes());

        let mut count = 0usize;
        let push_entry = |buf: &mut [u8],
                          idx: &mut usize,
                          pa: u64,
                          va: u64,
                          sz: u64,
                          buf_id: u16,
                          init: bool| {
            let nonmapped = va == 0 && init && buf_id == 10;
            if *idx >= 16 || (va == 0 && !nonmapped) || (init && (pa == 0 || sz == 0)) {
                return;
            }
            let base = 0x30 + (*idx) * 0x20;
            // Per R620 kgrctxPreparePromoteCtxBuffer_IMPL: only pass PA/size/physAttr when bInitialize == 1.
            if init {
                buf[base..base + 8].copy_from_slice(&pa.to_le_bytes());
                buf[base + 16..base + 24].copy_from_slice(&sz.to_le_bytes());
                // physAttr = APERTURE_COH_SYS (1) | (GPU_CACHEABLE_NO (1) << 2) = 0x5
                buf[base + 24..base + 28].copy_from_slice(&0x5u32.to_le_bytes());
            }
            buf[base + 8..base + 16].copy_from_slice(&va.to_le_bytes());
            buf[base + 28..base + 30].copy_from_slice(&buf_id.to_le_bytes());
            buf[base + 30] = u8::from(init);
            buf[base + 31] = u8::from(nonmapped); // bNonmapped
            *idx += 1;
        };

        // Per-channel MAIN (id=0) & PATCH (id=2)
        push_entry(
            &mut self.rpc_buf,
            &mut count,
            main_dma.phys_addr(),
            main_va,
            main_dma.size() as u64,
            0,
            true,
        );
        if let (Some(pd), Some(pva)) = (&patch_dma, patch_va) {
            push_entry(
                &mut self.rpc_buf,
                &mut count,
                pd.phys_addr(),
                pva,
                pd.size() as u64,
                2,
                true,
            );
        }
        let first_init = !self.gr_global.initialized;
        let mut gi = 0usize;
        while gi < GR_GLOBAL_COUNT {
            if let Some(ref gd) = self.gr_global.bufs[gi] {
                let gva = self.vaspaces[va_idx].global_gr_vas[gi];
                push_entry(
                    &mut self.rpc_buf,
                    &mut count,
                    gd.phys_addr(),
                    gva,
                    gd.size() as u64,
                    GR_GLOBAL_IDS[gi],
                    first_init && GR_GLOBAL_INIT_ONCE[gi],
                );
            }
            gi += 1;
        }

        self.rpc_buf[0x28..0x2c].copy_from_slice(&(count as u32).to_le_bytes());
        let res = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_GPU_PROMOTE_CTX,
            &mut self.rpc_buf[..0x230],
        );
        let st = match res {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        self.gr_global.promote_status = st;
        if matches!(res, Ok(NvStatus::OK)) {
            self.gr_global.initialized = true;
        }
        let inst_p = instance_dma.as_ptr().cast::<u32>();
        let wfi_lo = unsafe { ptr::read_volatile(inst_p.add(0x210 / 4)) };
        let wfi_hi = unsafe { ptr::read_volatile(inst_p.add(0x214 / 4)) };
        klog::record(
            b"GrProm",
            u64::from(st),
            count as u64,
            u64::from(wfi_lo),
            u64::from(wfi_hi),
        );
        (Some(main_dma), patch_dma, main_va, patch_va.unwrap_or(0))
    }

    /// Binds a separate ZCull context-switch buffer to a promoted GR0 channel via
    /// `NV2080_CTRL_CMD_GR_CTXSW_ZCULL_BIND` (`0x2080_1207`, `zcullMode = 2` `SEPARATE_BUFFER`).
    #[allow(dead_code)]
    #[inline(never)]
    pub unsafe fn bind_gr_zcull_ctx(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        chan_h: u32,
        zcull_va: u64,
    ) -> Result<NvStatus, NvStatus> {
        let client = gsp.static_info.internal_client;
        let subdev = gsp.static_info.internal_subdevice;
        zero_slice(&mut self.rpc_buf[..24]);
        self.rpc_buf[0x00..0x04].copy_from_slice(&client.to_le_bytes());
        self.rpc_buf[0x04..0x08].copy_from_slice(&chan_h.to_le_bytes());
        self.rpc_buf[0x08..0x10].copy_from_slice(&zcull_va.to_le_bytes());
        self.rpc_buf[0x10..0x14].copy_from_slice(&2u32.to_le_bytes()); // SEPARATE_BUFFER
        gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_GR_CTXSW_ZCULL_BIND,
            &mut self.rpc_buf[..24],
        )
    }

    /// Promotes a sibling `GR0` TSG channel (`k = 1..7`) reusing the TSG's shared `MAIN`/`PATCH`/global
    /// VAs with `bInitialize = 0` (programming `NV_RAMIN_ENGINE_WFI_PTR` without re-initializing).
    #[inline(never)]
    unsafe fn promote_gr_sibling_ctx(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        chan_h: u32,
        main_va: u64,
        patch_va: u64,
        instance_dma: &DmaAllocation,
    ) {
        let inst_p = instance_dma.as_ptr().cast::<u32>();
        let wfi_lo = unsafe { ptr::read_volatile(inst_p.add(0x210 / 4)) };
        let wfi_hi = unsafe { ptr::read_volatile(inst_p.add(0x214 / 4)) };
        if wfi_lo != 0 || wfi_hi != 0 || main_va == 0 {
            return;
        }
        let client = gsp.static_info.internal_client;
        let subdev = gsp.static_info.internal_subdevice;
        zero_slice(&mut self.rpc_buf[..0x230]);
        self.rpc_buf[0x00..0x04].copy_from_slice(&ENGINE_GR0.to_le_bytes());
        self.rpc_buf[0x0c..0x10].copy_from_slice(&client.to_le_bytes());
        self.rpc_buf[0x10..0x14].copy_from_slice(&chan_h.to_le_bytes());

        let mut count = 0usize;
        let push_va = |buf: &mut [u8], idx: &mut usize, va: u64, buf_id: u16| {
            if *idx >= 16 || va == 0 {
                return;
            }
            let base = 0x30 + (*idx) * 0x20;
            buf[base + 8..base + 16].copy_from_slice(&va.to_le_bytes());
            buf[base + 28..base + 30].copy_from_slice(&buf_id.to_le_bytes());
            // bInitialize = 0, bNonmapped = 0, PA/size/physAttr = 0
            *idx += 1;
        };
        push_va(&mut self.rpc_buf, &mut count, main_va, 0);
        if patch_va != 0 {
            push_va(&mut self.rpc_buf, &mut count, patch_va, 2);
        }
        let mut gi = 0usize;
        while gi < GR_GLOBAL_COUNT {
            if self.gr_global.bufs[gi].is_some() {
                push_va(
                    &mut self.rpc_buf,
                    &mut count,
                    self.vaspaces[va_idx].global_gr_vas[gi],
                    GR_GLOBAL_IDS[gi],
                );
            }
            gi += 1;
        }
        self.rpc_buf[0x28..0x2c].copy_from_slice(&(count as u32).to_le_bytes());
        let _ = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_GPU_PROMOTE_CTX,
            &mut self.rpc_buf[..0x230],
        );
    }

    /// Allocates 7 sibling `GR0` channels inside `tsg_h` before `CTRL_TSG_GPFIFO_SCHEDULE`.
    #[inline(never)]
    unsafe fn alloc_gr0_siblings(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        ch_idx: usize,
        tsg_h: u32,
        main_va: u64,
        patch_va: u64,
    ) -> u8 {
        let client = gsp.static_info.internal_client;
        let mut created = 0u8;
        let mut s = 0usize;
        while s < GR0_SIBLING_COUNT {
            let (Some(inst), Some(userd), Some(mthd), Some(gp), Some(fpb), Some(sem)) = (
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
                unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS) },
                unsafe {
                    DmaAllocation::alloc_coherent(SIB_GPFIFO_RING_BYTES, DEFAULT_DMA_MAX_PHYS)
                },
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
            ) else {
                break;
            };
            let base_va = KMD_SIB_VA_BASE
                + (self.channels[ch_idx].win as u64) * KMD_SIB_CH_STRIDE
                + (s as u64) * KMD_SIB_SLOT_STRIDE;
            let gp_va = base_va;
            let fpb_va = base_va + 0x1_0000;
            let sem_va = base_va + 0x1_1000;
            if unsafe { self.map_gr_va_at(va_idx, gp_va, gp.phys_addr(), SIB_GPFIFO_RING_BYTES) }
                .is_none()
                || unsafe { self.map_gr_va_at(va_idx, fpb_va, fpb.phys_addr(), 0x1000) }.is_none()
                || unsafe { self.map_gr_va_at(va_idx, sem_va, sem.phys_addr(), 0x1000) }.is_none()
            {
                break;
            }
            let chan_h = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x178]);
            self.rpc_buf[0x08..0x10].copy_from_slice(&gp_va.to_le_bytes());
            self.rpc_buf[0x10..0x14].copy_from_slice(&SIB_GPFIFO_ENTRIES.to_le_bytes());
            self.rpc_buf[0x88..0x8c].copy_from_slice(&ENGINE_GR0.to_le_bytes());
            write_mem_desc(&mut self.rpc_buf, 0x98, inst.phys_addr(), 0x1000);
            write_mem_desc(&mut self.rpc_buf, 0xb0, userd.phys_addr(), 0x200);
            write_mem_desc(&mut self.rpc_buf, 0xc8, inst.phys_addr(), 0x200);
            write_mem_desc(&mut self.rpc_buf, 0xe0, mthd.phys_addr(), 0x1_0000);
            self.rpc_buf[0xfc..0x100].copy_from_slice(&0x16u32.to_le_bytes());
            let r_ch = gsp.forward_rm_alloc_live(
                bar0,
                client,
                tsg_h,
                chan_h,
                class_channel(),
                &mut self.rpc_buf[..0x178],
            );
            if !matches!(r_ch, Ok(NvStatus::OK)) {
                break;
            }
            let mut cmp_h = 0u32;
            let mut g3d_h = 0u32;
            let mut g2d_h = 0u32;
            let h_cmp = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x10]);
            self.rpc_buf[0x00..0x04].copy_from_slice(&2u32.to_le_bytes());
            self.rpc_buf[0x08..0x0c].copy_from_slice(&16u32.to_le_bytes());
            if matches!(
                gsp.forward_rm_alloc_live(
                    bar0,
                    client,
                    chan_h,
                    h_cmp,
                    class_compute(),
                    &mut self.rpc_buf[..0x10]
                ),
                Ok(NvStatus::OK)
            ) {
                cmp_h = h_cmp;
            }
            let h_3d = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x10]);
            self.rpc_buf[0x00..0x04].copy_from_slice(&2u32.to_le_bytes());
            self.rpc_buf[0x08..0x0c].copy_from_slice(&16u32.to_le_bytes());
            if matches!(
                gsp.forward_rm_alloc_live(
                    bar0,
                    client,
                    chan_h,
                    h_3d,
                    class_3d(),
                    &mut self.rpc_buf[..0x10]
                ),
                Ok(NvStatus::OK)
            ) {
                g3d_h = h_3d;
            }
            let h_2d = self.alloc_rm_handle();
            if matches!(
                gsp.forward_rm_alloc_live(bar0, client, chan_h, h_2d, CLASS_FERMI_TWOD_A, &mut []),
                Ok(NvStatus::OK)
            ) {
                g2d_h = h_2d;
            }
            unsafe {
                self.promote_gr_sibling_ctx(gsp, bar0, va_idx, chan_h, main_va, patch_va, &inst);
            }
            let sib = &mut self.channels[ch_idx].siblings[s];
            sib.ready = false;
            sib.chan_handle = chan_h;
            sib.compute_handle = cmp_h;
            sib.gr3d_handle = g3d_h;
            sib.twod_handle = g2d_h;
            sib.work_submit_token = 0;
            sib.gp_put = 0;
            sib.gpfifo_va = gp_va;
            sib.fence_pb_va = fpb_va;
            sib.sem_va = sem_va;
            sib.submitted_fence.store(0, Ordering::Release);
            sib.sem_cpu_va.store(0, Ordering::Release);
            sib.instance_dma = Some(inst);
            sib.userd_dma = Some(userd);
            sib.mthdbuf_dma = Some(mthd);
            sib.gpfifo_dma = Some(gp);
            sib.fence_pb_dma = Some(fpb);
            sib.sem_dma = Some(sem);
            created += 1;
            s += 1;
        }
        flush_tlb_gb202(bar0);
        created
    }

    /// Schedules sibling `GR0` channels (`0..num_siblings`), binds subchannels 0/1/3, and verifies WFI.
    #[inline(never)]
    unsafe fn schedule_and_init_gr0_siblings(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        num_siblings: u8,
    ) {
        let client = gsp.static_info.internal_client;
        let mut ok_cnt = 0u32;
        let mut s = 0usize;
        while s < num_siblings as usize {
            let chan_h = self.channels[ch_idx].siblings[s].chan_handle;
            if chan_h == 0 {
                s += 1;
                continue;
            }
            self.rpc_buf[0] = 1;
            self.rpc_buf[1] = 0;
            self.rpc_buf[2] = 0;
            let _ = gsp.forward_rm_control_obj_live(
                bar0,
                client,
                chan_h,
                CTRL_CHAN_GPFIFO_SCHEDULE,
                &mut self.rpc_buf[..3],
            );
            zero_slice(&mut self.rpc_buf[..4]);
            let r_tok = gsp.forward_rm_control_obj_live(
                bar0,
                client,
                chan_h,
                CTRL_CHAN_GET_WORK_SUBMIT_TOKEN,
                &mut self.rpc_buf[..4],
            );
            let tok = u32::from_le_bytes(self.rpc_buf[0..4].try_into().unwrap());
            let sib = &mut self.channels[ch_idx].siblings[s];
            sib.work_submit_token = tok;
            sib.ready = tok != 0
                && (matches!(r_tok, Ok(NvStatus::OK)) || matches!(r_tok, Ok(NvStatus(0x40))));
            if sib.ready {
                let mut init_gp = 0u64;
                if let Some(ref mut fpb) = sib.fence_pb_dma {
                    const INIT_OFF: usize = 0xF80;
                    let p = unsafe { fpb.as_mut_ptr().add(INIT_OFF).cast::<u32>() };
                    let mut nw = 0usize;
                    let mut push_set_obj = |subch: u32, class_id: u32| {
                        let hdr = 0x2001_0000u32 | ((subch & 7) << 13);
                        unsafe {
                            ptr::write_volatile(p.add(nw), hdr);
                            ptr::write_volatile(p.add(nw + 1), class_id);
                        }
                        nw += 2;
                    };
                    if sib.gr3d_handle != 0 {
                        push_set_obj(0, class_3d());
                    }
                    if sib.compute_handle != 0 {
                        push_set_obj(1, class_compute());
                    }
                    if sib.twod_handle != 0 {
                        push_set_obj(3, CLASS_FERMI_TWOD_A);
                    }
                    if nw > 0 {
                        fence(Ordering::SeqCst);
                        let init_va = sib.fence_pb_va + (INIT_OFF as u64);
                        if let Ok(gp) = GpEntry::encode(
                            HostFormat::Hopper { segment_base: 0 },
                            init_va,
                            (nw * 4) as u32,
                            false,
                        ) {
                            init_gp = gp.0;
                        }
                    }
                }
                unsafe { self.ring_sibling(bar0, ch_idx, s, init_gp, 0x55aa) };
                // Spin up to 50 ms for init SET_OBJECT + WFI self-test.
                if let Some(ref mut sem) = self.channels[ch_idx].siblings[s].sem_dma {
                    let p = sem.as_mut_ptr().cast::<u64>();
                    let dl = now_us().saturating_add(50_000);
                    while unsafe { ptr::read_volatile(p) } < 0x55aa && now_us() < dl {
                        core::hint::spin_loop();
                    }
                    if unsafe { ptr::read_volatile(p) } >= 0x55aa {
                        ok_cnt += 1;
                    }
                    unsafe { ptr::write_volatile(p, 0) };
                    fence(Ordering::SeqCst);
                    self.channels[ch_idx].siblings[s]
                        .sem_cpu_va
                        .store(p as u64, Ordering::Release);
                }
            }
            s += 1;
        }
        klog::record(
            b"HwSibs",
            u64::from(ch_idx as u32),
            u64::from(num_siblings),
            u64::from(ok_cnt),
            0,
        );
    }

    /// Enqueues a slice of GPFIFO entries + WFI `SEM_RELEASE(fence_id)` on `siblings[s]` and rings doorbell.
    #[inline(never)]
    unsafe fn ring_sibling_slice(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        s: usize,
        entries: &[u64],
        fence_id: u32,
    ) {
        let sib = &mut self.channels[ch_idx].siblings[s];
        let (Some(ref mut gpfifo), Some(ref mut fence_pb), Some(ref mut userd)) = (
            sib.gpfifo_dma.as_mut(),
            sib.fence_pb_dma.as_mut(),
            sib.userd_dma.as_mut(),
        ) else {
            return;
        };
        let gp_ptr = gpfifo.as_mut_ptr().cast::<u64>();
        let mut put = sib.gp_put;
        for &entry in entries {
            if entry != 0 {
                unsafe { ptr::write_volatile(gp_ptr.add((put & SIB_GPFIFO_MASK) as usize), entry) };
                put = (put + 1) & SIB_GPFIFO_MASK;
            }
        }
        let slot_off = ((fence_id % 62) as usize) * 64;
        let pb_ptr = unsafe { fence_pb.as_mut_ptr().add(slot_off).cast::<u32>() };
        unsafe {
            ptr::write_volatile(pb_ptr.add(0), 0x2005_0017);
            ptr::write_volatile(pb_ptr.add(1), sib.sem_va as u32);
            ptr::write_volatile(pb_ptr.add(2), (sib.sem_va >> 32) as u32);
            ptr::write_volatile(pb_ptr.add(3), fence_id);
            ptr::write_volatile(pb_ptr.add(4), 0);
            ptr::write_volatile(pb_ptr.add(5), 0x0110_0001);
            ptr::write_volatile(pb_ptr.add(6), 0x2001_0008);
            ptr::write_volatile(pb_ptr.add(7), 0);
        }
        let pb_va = sib.fence_pb_va + (slot_off as u64);
        if let Ok(gp_fence) =
            GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 32, false)
        {
            unsafe {
                ptr::write_volatile(gp_ptr.add((put & SIB_GPFIFO_MASK) as usize), gp_fence.0)
            };
            put = (put + 1) & SIB_GPFIFO_MASK;
        }
        sib.gp_put = put;
        fence(Ordering::SeqCst);
        unsafe {
            ptr::write_volatile(
                userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                put,
            );
        }
        fence(Ordering::SeqCst);
        bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, sib.work_submit_token);
    }

    #[inline(never)]
    unsafe fn ring_sibling(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        s: usize,
        entry: u64,
        fence_id: u32,
    ) {
        let arr = [entry];
        let slice = if entry != 0 { &arr[..] } else { &[][..] };
        unsafe { self.ring_sibling_slice(bar0, ch_idx, s, slice, fence_id) };
    }

    /// Ensures the `HwVaSpace` has a live GSP-RM `FERMI_VASPACE_A` bound to `PD4 -> PD3 -> root_pd2_pa`.
    #[inline(never)]
    pub unsafe fn bind_vaspace_live(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        root_pd2_pa: u64,
        root_ap: Aperture,
        root_host_pa: u64,
    ) -> Option<usize> {
        if !gsp.ready {
            return None;
        }
        // Reclaim any unreferenced HwVaSpace slots (e.g. transient DWM contexts) so the table never exhausts.
        let client_r = gsp.static_info.internal_client;
        let device_r = gsp.static_info.internal_device;
        for v in 0..MAX_HW_VASPACES {
            if !self.vaspaces[v].in_use || self.vaspaces[v].root_pd2_pa == root_pd2_pa {
                continue;
            }
            let mut has_ch = false;
            for c in 0..MAX_HW_CHANNELS {
                if self.channels[c].in_use && self.channels[c].vaspace_idx == v {
                    has_ch = true;
                    break;
                }
            }
            if !has_ch {
                if self.vaspaces[v].gsp_vaspace_handle != 0 {
                    let _ = gsp.forward_rm_free_live(
                        bar0,
                        client_r,
                        device_r,
                        self.vaspaces[v].gsp_vaspace_handle,
                    );
                    self.vaspaces[v].gsp_vaspace_handle = 0;
                }
                self.vaspaces[v].pd4_dma.take();
                self.vaspaces[v].pd3_dma.take();
                self.vaspaces[v].kmd_pd1_dma.take();
                self.vaspaces[v].kmd_pd0_dma.take();
                self.vaspaces[v].kmd_pt_dma.take();
                for pt in &mut self.vaspaces[v].kmd_gr_pts {
                    pt.take();
                }
                self.vaspaces[v].global_gr_vas = [0; GR_GLOBAL_COUNT];
                self.vaspaces[v].next_gr_va = KMD_GR_VA_BASE;
                self.vaspaces[v].root_pd2_pa = 0;
                self.vaspaces[v].in_use = false;
            }
        }
        let idx = unsafe { self.get_or_create_vaspace(root_pd2_pa)? };
        // Always refresh PD3[0] -> WDDM's root PD2
        if let Some(ref mut pd3) = self.vaspaces[idx].pd3_dma {
            if let Ok(pde3) = mmu_pde(root_pd2_pa, root_ap, is_ampere() && !matches!(root_ap, Aperture::Video)) {
                unsafe { ptr::write_volatile(pd3.as_mut_ptr().cast::<u64>(), pde3) };
                fence(Ordering::SeqCst);
            }
        }
        self.vaspaces[idx].root_ap = root_ap;
        self.vaspaces[idx].root_host_pa = root_host_pa;

        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;

        // 1. Allocate externally owned FERMI_VASPACE_A (0x90f1) if not yet allocated.
        if self.vaspaces[idx].gsp_vaspace_handle == 0 {
            let va_h = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x38]);
            // +0x00 index = 0 (GPU_NEW), +0x04 flags = 0x08 (IS_EXTERNALLY_OWNED)
            self.rpc_buf[0x04..0x08].copy_from_slice(&0x08u32.to_le_bytes());
            // +0x20 bigPageSize = 0x10000 (64 KiB)
            self.rpc_buf[0x20..0x24].copy_from_slice(&0x1_0000u32.to_le_bytes());
            let res = gsp.forward_rm_alloc_live(
                bar0,
                client,
                device,
                va_h,
                CLASS_FERMI_VASPACE_A,
                &mut self.rpc_buf[..0x38],
            );
            let st_raw = match res {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            klog::record(
                b"HwVaAl",
                u64::from(va_h),
                u64::from(st_raw),
                root_pd2_pa,
                0,
            );
            if matches!(res, Ok(NvStatus::OK)) {
                self.vaspaces[idx].gsp_vaspace_handle = va_h;
            } else {
                return None;
            }
        }

        // 2. Bind PD4 PA via NV0080_CTRL_CMD_DMA_SET_PAGE_DIRECTORY (0x0080_1813).
        if !self.vaspaces[idx].pd_bound {
            // Root: Ver3 PD4 (2 entries, VA 56) on GB202; Ver2 PDE3 (4 entries, VA 48:47) on GA10x, which is
            // the PD3 page here (its entry 0 covers VA 0..2^47 in both formats and points at WDDM's PD2).
            let (pd4_pa, root_entries) = if is_ampere() {
                (self.vaspaces[idx].pd3_dma.as_ref()?.phys_addr(), 4u32)
            } else {
                (self.vaspaces[idx].pd4_dma.as_ref()?.phys_addr(), 2u32)
            };
            let va_h = self.vaspaces[idx].gsp_vaspace_handle;
            zero_slice(&mut self.rpc_buf[..0x20]);
            // +0x00 physAddress = root PA
            self.rpc_buf[0x00..0x08].copy_from_slice(&pd4_pa.to_le_bytes());
            // +0x08 numEntries = root entries
            self.rpc_buf[0x08..0x0c].copy_from_slice(&root_entries.to_le_bytes());
            // +0x0c flags = SYSMEM_COH(1) | ALL_CHANNELS(8) | IGNORE_CHANNEL_BUSY(0x10)
            self.rpc_buf[0x0c..0x10].copy_from_slice(&0x19u32.to_le_bytes());
            // +0x10 hVASpace = va_h
            self.rpc_buf[0x10..0x14].copy_from_slice(&va_h.to_le_bytes());
            let res = gsp.forward_rm_control_obj_live(
                bar0,
                client,
                device,
                CTRL_DMA_SET_PAGE_DIRECTORY,
                &mut self.rpc_buf[..0x20],
            );
            let st_raw = match res {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            klog::record(b"HwVaPd", u64::from(va_h), u64::from(st_raw), pd4_pa, 0);
            if matches!(res, Ok(NvStatus::OK)) {
                self.vaspaces[idx].pd_bound = true;
            }
        }
        Some(idx)
    }

    /// GA10x experiment: builds a Ver2 page-table tree in the KMD's own VRAM that maps only the KMD window
    /// (`KMD_VA_BASE`, PD2[3] -> PD1[511] -> PD0[255] -> PT, the PT a copy of `vaspaces[va_idx]`'s KMD PT, so the
    /// data pages stay where they are), and a new externally owned `FERMI_VASPACE_A` bound to its root with
    /// SET_PAGE_DIRECTORY aperture VIDMEM. `HwVramPt`: vaspace handle, alloc status, bind status, root pa.
    #[inline(never)]
    unsafe fn vram_tree_vaspace(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
    ) -> Option<u32> {
        let (kb, ks) = (KMD_VRAM_BASE.load(Ordering::Relaxed), KMD_VRAM_SIZE.load(Ordering::Relaxed));
        if kb == 0 || ks < 0x2_5000 {
            return None;
        }
        let root = kb + 0x2_0000;
        let (pd2, pd1, pd0, pt) = (root + 0x1000, root + 0x2000, root + 0x3000, root + 0x4000);
        for p in [root, pd2, pd1, pd0, pt] {
            vram_zero_page(bar0, p);
        }
        vram_write64(bar0, root, mmu_pde(pd2, Aperture::Video, false).ok()?);
        vram_write64(bar0, pd2 + KMD_PD2_INDEX as u64 * 8, mmu_pde(pd1, Aperture::Video, false).ok()?);
        vram_write64(bar0, pd1 + KMD_PD1_INDEX as u64 * 8, mmu_pde(pd0, Aperture::Video, false).ok()?);
        let [lo, hi] = mmu_dual_pde0(None, Some((pt, Aperture::Video, false))).ok()?;
        vram_write64(bar0, pd0 + KMD_PD0_INDEX as u64 * 16, lo);
        vram_write64(bar0, pd0 + KMD_PD0_INDEX as u64 * 16 + 8, hi);
        let src = self.vaspaces[va_idx].kmd_pt_dma.as_ref()?.as_ptr().cast::<u64>();
        let mut mapped = 0u64;
        for i in 0..512u64 {
            let e = unsafe { ptr::read_volatile(src.add(i as usize)) };
            if e != 0 {
                vram_write64(bar0, pt + i * 8, e);
                mapped += 1;
            }
        }
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        let va_h = self.alloc_rm_handle();
        zero_slice(&mut self.rpc_buf[..0x38]);
        self.rpc_buf[0x04..0x08].copy_from_slice(&0x08u32.to_le_bytes()); // IS_EXTERNALLY_OWNED
        self.rpc_buf[0x20..0x24].copy_from_slice(&0x1_0000u32.to_le_bytes()); // big pages 64 KiB
        let r_al = gsp.forward_rm_alloc_live(bar0, client, device, va_h, CLASS_FERMI_VASPACE_A, &mut self.rpc_buf[..0x38]);
        let st_al = match r_al {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        let mut st_pd = u32::MAX;
        if matches!(r_al, Ok(NvStatus::OK)) {
            zero_slice(&mut self.rpc_buf[..0x20]);
            self.rpc_buf[0x00..0x08].copy_from_slice(&root.to_le_bytes());
            self.rpc_buf[0x08..0x0c].copy_from_slice(&4u32.to_le_bytes());
            // flags = APERTURE_VIDMEM(0) | ALL_CHANNELS(8) | IGNORE_CHANNEL_BUSY(0x10)
            self.rpc_buf[0x0c..0x10].copy_from_slice(&0x18u32.to_le_bytes());
            self.rpc_buf[0x10..0x14].copy_from_slice(&va_h.to_le_bytes());
            let r = gsp.forward_rm_control_obj_live(bar0, client, device, CTRL_DMA_SET_PAGE_DIRECTORY, &mut self.rpc_buf[..0x20]);
            st_pd = match r {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
        }
        klog::record(b"HwVramPt", u64::from(va_h), u64::from(st_al), u64::from(st_pd), root | mapped << 48);
        (st_al == 0 && st_pd == 0).then_some(va_h)
    }

    /// Ensures WDDM context `context_handle` (`node_ordinal`) has a live scheduled Blackwell hardware channel.
    #[inline(never)]
    pub unsafe fn ensure_channel_live(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        context_handle: u32,
        node_ordinal: u32,
        va_idx: usize,
    ) -> Option<usize> {
        if !gsp.ready || context_handle == 0 || va_idx >= MAX_HW_VASPACES {
            return None;
        }
        for i in 0..MAX_HW_CHANNELS {
            if self.channels[i].in_use && self.channels[i].context_handle == context_handle {
                return if self.channels[i].ready {
                    Some(i)
                } else {
                    None
                };
            }
        }
        let mut slot = None;
        for i in 0..MAX_HW_CHANNELS {
            if !self.channels[i].in_use {
                slot = Some(i);
                break;
            }
        }
        // `HwSlots`: new peak of channel slots in use. `HwNoSlot`: none left, the context gets no channel.
        {
            static PEAK: AtomicU32 = AtomicU32::new(0);
            let used = self.channels.iter().filter(|c| c.in_use).count() as u32 + 1;
            if slot.is_none() {
                klog::record(b"HwNoSlot", u64::from(context_handle), u64::from(node_ordinal), va_idx as u64, 0);
            } else if PEAK.fetch_max(used, Ordering::Relaxed) < used {
                klog::record(b"HwSlots", u64::from(used), u64::from(context_handle), u64::from(node_ordinal), va_idx as u64);
            }
        }
        let ch_idx = slot?;
        // Lowest window no other channel of this address space uses.
        let win = (0..KMD_CH_WINDOWS).find(|w| {
            !self.channels.iter().any(|c| c.in_use && c.vaspace_idx == va_idx && c.win == *w)
        });
        let Some(win) = win else {
            klog::record(b"HwNoWin", u64::from(context_handle), u64::from(node_ordinal), va_idx as u64, 0);
            return None;
        };
        self.channels[ch_idx].win = win;
        let va_h = self.vaspaces[va_idx].gsp_vaspace_handle;
        if va_h == 0 {
            return None;
        }

        let instance_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let userd_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let mthdbuf_dma = unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS)? };
        let err_notif_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let gpfifo_dma =
            unsafe { DmaAllocation::alloc_coherent(GPFIFO_RING_BYTES, DEFAULT_DMA_MAX_PHYS)? };
        let fence_pb_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let sem_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };

        let ch_va_base = KMD_VA_BASE + (win as u64) * 0x2_0000;
        let gpfifo_va = ch_va_base;
        let fence_pb_va = ch_va_base + 0x1_0000;
        let sem_va = ch_va_base + 0x1_1000;

        self.map_kmd_pages(va_idx, gpfifo_va, gpfifo_dma.phys_addr(), 16);
        self.map_kmd_pages(va_idx, fence_pb_va, fence_pb_dma.phys_addr(), 1);
        self.map_kmd_pages(va_idx, sem_va, sem_dma.phys_addr(), 1);
        let rpd2 = self.vaspaces[va_idx].root_host_pa;
        if rpd2 != 0 {
            if let Some(ref kmd_pd1) = self.vaspaces[va_idx].kmd_pd1_dma {
                if let Ok(pde) = mmu_pde(kmd_pd1.phys_addr(), Aperture::SystemCoherent, is_ampere()) {
                    let rp = unsafe {
                        crate::nt::MmMapIoSpaceEx(rpd2, 0x1000, crate::nt::PAGE_READWRITE)
                    };
                    if !rp.is_null() {
                        unsafe { ptr::write_volatile(rp.cast::<u64>().add(KMD_PD2_INDEX), pde) };
                        unsafe { crate::nt::MmUnmapIoSpace(rp, 0x1000) };
                        fence(Ordering::SeqCst);
                    }
                }
            }
        }

        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        // Node 4 is a GR channel: dxgkrnl puts D3D12 compute queues there (copy queues land on node 3).
        let copy_node = node_ordinal == 1 || node_ordinal == 2;
        let engine_type = if copy_node
            && cfg!(feature = "engine-selftest")
            && is_ampere()
        {
            // COPY2 (LCE2, the engine GSP-RM's own channel uses) for both copy nodes in this test build
            ENGINE_COPY0 + 2
        } else if copy_node {
            ENGINE_COPY0
        } else {
            ENGINE_GR0
        };

        let mut va_h = va_h;
        if VRAM_PT_COPY_CHANNEL && cfg!(feature = "engine-selftest") && is_ampere() && engine_type != ENGINE_GR0 {
            if let Some(h) = unsafe { self.vram_tree_vaspace(gsp, bar0, va_idx) } {
                va_h = h;
            }
        }
        // 1. Allocate TSG (KEPLER_CHANNEL_GROUP_A 0xa06c, 0x20 B).
        let tsg_h = self.alloc_rm_handle();
        zero_slice(&mut self.rpc_buf[..0x20]);
        self.rpc_buf[0x08..0x0c].copy_from_slice(&va_h.to_le_bytes());
        self.rpc_buf[0x0c..0x10].copy_from_slice(&engine_type.to_le_bytes());
        let res_tsg = gsp.forward_rm_alloc_live(
            bar0,
            client,
            device,
            tsg_h,
            CLASS_KEPLER_CHANNEL_GROUP_A,
            &mut self.rpc_buf[..0x20],
        );
        let st_tsg = match res_tsg {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        klog::record(
            b"HwTsg",
            u64::from(context_handle),
            u64::from(engine_type),
            u64::from(tsg_h),
            u64::from(st_tsg),
        );
        if !matches!(res_tsg, Ok(NvStatus::OK)) {
            return None;
        }
        if is_ampere() {
            self.promote_method_buffers(gsp, bar0, tsg_h, &mthdbuf_dma);
        }

        // 2. Allocate Channel (BLACKWELL_CHANNEL_GPFIFO_B 0xca6f, 0x178 B) under TSG.
        let chan_h = self.alloc_rm_handle();
        zero_slice(&mut self.rpc_buf[..0x178]);
        self.rpc_buf[0x08..0x10].copy_from_slice(&gpfifo_va.to_le_bytes());
        self.rpc_buf[0x10..0x14].copy_from_slice(&GPFIFO_ENTRIES.to_le_bytes());
        self.rpc_buf[0x88..0x8c].copy_from_slice(&engine_type.to_le_bytes());
        // Physical memory descriptors for GSP-RM client mode
        write_mem_desc(&mut self.rpc_buf, 0x98, instance_dma.phys_addr(), 0x1000);
        write_mem_desc(&mut self.rpc_buf, 0xb0, userd_dma.phys_addr(), 0x200);
        write_mem_desc(&mut self.rpc_buf, 0xc8, instance_dma.phys_addr(), 0x200);
        // Experiment (engine-selftest builds): copy channels get their instance block and USERD in video memory, as
        // nouveau does on GSP-RM: two pages per channel slot in the KMD's own VRAM below WDDM's segment 0, USERD
        // reached by the CPU through BAR1 (physical mode). Without that VRAM, the old fixed spot at 8 GiB.
        let mut userd_io = 0usize;
        if cfg!(feature = "engine-selftest") && is_ampere() && engine_type != ENGINE_GR0 {
            let (kb, ks) = (
                KMD_VRAM_BASE.load(Ordering::Relaxed),
                KMD_VRAM_SIZE.load(Ordering::Relaxed),
            );
            let bar1 = BAR1_PHYS.load(Ordering::Relaxed);
            let slot = (ch_idx as u64 + 1) * 0x2000;
            let (inst_pa, userd_pa) = if kb != 0 && ks >= slot && bar1 != 0 {
                let p = kb + ch_idx as u64 * 0x2000;
                (p, Some(p + 0x1000))
            } else {
                (0x2_0000_0000u64 + (ch_idx as u64) * 0x1000, None)
            };
            if RM_OWNED_COPY_CHANNEL {
                // Experiment: no instance block, RAMFC or USERD memory from us; GSP-RM decides (`HwRmOwn`).
                for off in [0x98usize, 0xb0, 0xc8] {
                    self.rpc_buf[off..off + 24].fill(0);
                }
            }
            if !RM_OWNED_COPY_CHANNEL {
            vram_zero_page(bar0, inst_pa);
            let mut descs = [(0x98usize, inst_pa, 0x1000u64), (0xc8, inst_pa, 0x200), (0xb0, 0, 0)];
            if let Some(u) = userd_pa {
                vram_zero_page(bar0, u);
                let io = unsafe {
                    crate::nt::MmMapIoSpaceEx(
                        bar1 + u,
                        0x1000,
                        crate::nt::PAGE_READWRITE | crate::nt::PAGE_NOCACHE,
                    )
                };
                if !io.is_null() {
                    userd_io = io as usize;
                    descs[2] = (0xb0, u, 0x200);
                }
            }
            for (off, pa, size) in descs {
                if size == 0 {
                    continue;
                }
                self.rpc_buf[off..off + 8].copy_from_slice(&pa.to_le_bytes());
                self.rpc_buf[off + 8..off + 16].copy_from_slice(&size.to_le_bytes());
                self.rpc_buf[off + 16..off + 20].copy_from_slice(&2u32.to_le_bytes()); // ADDR_FBMEM
                self.rpc_buf[off + 20..off + 24].copy_from_slice(&1u32.to_le_bytes()); // UNCACHED
            }
            klog::record(
                b"HwVinst",
                inst_pa,
                u64::from(engine_type),
                ch_idx as u64,
                userd_pa.unwrap_or(0) | (userd_io != 0) as u64,
            );
            }
        }
        write_mem_desc(&mut self.rpc_buf, 0xe0, mthdbuf_dma.phys_addr(), 0x1_0000);
        // internalFlags = PRIVILEGE_KERNEL(2) | ERROR_NOTIFIER_NONE(1<<2) | ECC_NONE(1<<4) = 0x16
        let mut iflags = 0x16u32;
        if cfg!(feature = "engine-selftest") && is_ampere() && engine_type != ENGINE_GR0 {
            // Experiment: the copy test channel at nouveau's privilege (ADMIN for priv channels) instead of KERNEL.
            iflags = (iflags & !3) | COPY_CHANNEL_PRIVILEGE;
        }
        self.rpc_buf[0xfc..0x100].copy_from_slice(&iflags.to_le_bytes());

        let res_ch = gsp.forward_rm_alloc_live(
            bar0,
            client,
            tsg_h,
            chan_h,
            class_channel(),
            &mut self.rpc_buf[..0x178],
        );
        let st_ch = match res_ch {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        let cid = u32::from_le_bytes(self.rpc_buf[0x8c..0x90].try_into().unwrap());
        klog::record(
            b"HwCh",
            u64::from(context_handle),
            u64::from(chan_h),
            u64::from(cid),
            u64::from(st_ch),
        );
        if !matches!(res_ch, Ok(NvStatus::OK)) {
            let _ = gsp.forward_rm_free_live(bar0, client, device, tsg_h);
            return None;
        }

        // 3. Allocate engine class objects on the channel.
        let mut compute_h = 0u32;
        let mut gr3d_h = 0u32;
        let mut i2m_h = 0u32;
        let mut twod_h = 0u32;
        let mut copy_h = 0u32;
        let mut main_ctx_dma: Option<DmaAllocation> = None;
        let mut patch_ctx_dma: Option<DmaAllocation> = None;
        let mut main_ctx_va: u64 = 0;
        let mut patch_ctx_va: u64 = 0;
        let mut num_siblings: u8 = 0;
        if node_ordinal == 0 || node_ordinal == 3 || node_ordinal == 4 {
            // GA10x: the context buffers go to GSP-RM before the first GR object (upstream `gr_object_alloc`).
            if is_ampere() {
                let (m_dma, p_dma, m_va, p_va) = unsafe {
                    self.promote_gr_channel_ctx(gsp, bar0, va_idx, win, chan_h, &instance_dma)
                };
                if m_va == 0 || self.gr_global.promote_status != 0 {
                    let _ = gsp.forward_rm_free_live(bar0, client, tsg_h, chan_h);
                    let _ = gsp.forward_rm_free_live(bar0, client, device, tsg_h);
                    return None;
                }
                main_ctx_dma = m_dma;
                patch_ctx_dma = p_dma;
                main_ctx_va = m_va;
                patch_ctx_va = p_va;
            }
            let h_cmp = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x10]);
            self.rpc_buf[0x00..0x04].copy_from_slice(&2u32.to_le_bytes()); // version = 2
            self.rpc_buf[0x08..0x0c].copy_from_slice(&16u32.to_le_bytes());
            let r_cmp = gsp.forward_rm_alloc_live(
                bar0,
                client,
                chan_h,
                h_cmp,
                class_compute(),
                &mut self.rpc_buf[..0x10],
            );
            let s_cmp = match r_cmp {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            if matches!(r_cmp, Ok(NvStatus::OK)) {
                compute_h = h_cmp;
            }

            let h_3d = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x10]);
            self.rpc_buf[0x00..0x04].copy_from_slice(&2u32.to_le_bytes()); // version = 2
            self.rpc_buf[0x08..0x0c].copy_from_slice(&16u32.to_le_bytes());
            let r_3d = gsp.forward_rm_alloc_live(
                bar0,
                client,
                chan_h,
                h_3d,
                class_3d(),
                &mut self.rpc_buf[..0x10],
            );
            let s_3d = match r_3d {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            if matches!(r_3d, Ok(NvStatus::OK)) {
                gr3d_h = h_3d;
            }

            let h_i2m = self.alloc_rm_handle();
            let r_i2m = gsp.forward_rm_alloc_live(
                bar0,
                client,
                chan_h,
                h_i2m,
                CLASS_KEPLER_INLINE_TO_MEMORY_B,
                &mut [],
            );
            let s_i2m = match r_i2m {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            if matches!(r_i2m, Ok(NvStatus::OK)) {
                i2m_h = h_i2m;
            }

            let h_2d = self.alloc_rm_handle();
            let r_2d =
                gsp.forward_rm_alloc_live(bar0, client, chan_h, h_2d, CLASS_FERMI_TWOD_A, &mut []);
            let s_2d = match r_2d {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            if matches!(r_2d, Ok(NvStatus::OK)) {
                twod_h = h_2d;
            }
            // GA10x D3D12 copy/compute queues: the UMD also sends copy-class methods on subch 4 (UAV clears, copies).
            if is_ampere() && (node_ordinal == 3 || node_ordinal == 4) {
                let h_ce = self.alloc_rm_handle();
                zero_slice(&mut self.rpc_buf[..0x08]);
                self.rpc_buf[0x00..0x04].copy_from_slice(&1u32.to_le_bytes());
                self.rpc_buf[0x04..0x08].copy_from_slice(&ENGINE_COPY0.to_le_bytes());
                let r_ce = gsp.forward_rm_alloc_live(
                    bar0,
                    client,
                    chan_h,
                    h_ce,
                    class_copy(),
                    &mut self.rpc_buf[..0x08],
                );
                let s_ce = match r_ce {
                    Ok(s) => s.0,
                    Err(e) => e.0,
                };
                klog::record(b"HwN3Ce", u64::from(chan_h), u64::from(h_ce), u64::from(s_ce), 0);
                if matches!(r_ce, Ok(NvStatus::OK)) {
                    copy_h = h_ce;
                }
            }

            // Do NOT allocate ENGINE_COPY0 (async CE runlist) on a GR0 channel:
            // sending SET_OBJECT(subch 4, 0xcab5) on GR0 runlist causes Xid 32!
            klog::record(
                b"HwEng",
                u64::from(chan_h),
                (u64::from(s_cmp) << 16) | u64::from(s_3d & 0xffff),
                (u64::from(s_i2m) << 16) | u64::from(s_2d & 0xffff),
                0,
            );

            // Promote GR0 context buffers (GB202 bClientRmAllocatedCtxBuffer = NV_TRUE) before scheduling!
            if !is_ampere() {
                let (m_dma, p_dma, m_va, p_va) = unsafe {
                    self.promote_gr_channel_ctx(gsp, bar0, va_idx, win, chan_h, &instance_dma)
                };
                main_ctx_dma = m_dma;
                patch_ctx_dma = p_dma;
                main_ctx_va = m_va;
                patch_ctx_va = p_va;
            }
            // Allocate 7 sibling GR0 channels inside the same TSG BEFORE CTRL_TSG_GPFIFO_SCHEDULE!
            num_siblings = unsafe {
                self.alloc_gr0_siblings(gsp, bar0, va_idx, ch_idx, tsg_h, main_ctx_va, patch_ctx_va)
            };
        } else {
            let h_ce = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x08]);
            // NVB0B5_ALLOCATION_PARAMETERS: version=1, engineType=COPY0(9)
            self.rpc_buf[0x00..0x04].copy_from_slice(&1u32.to_le_bytes());
            self.rpc_buf[0x04..0x08].copy_from_slice(&engine_type.to_le_bytes());
            let r_ce = gsp.forward_rm_alloc_live(
                bar0,
                client,
                chan_h,
                h_ce,
                class_copy(),
                &mut self.rpc_buf[..0x08],
            );
            let s_ce = match r_ce {
                Ok(s) => s.0,
                Err(e) => e.0,
            };
            if matches!(r_ce, Ok(NvStatus::OK)) {
                copy_h = h_ce;
            }
            klog::record(b"HwEng", u64::from(chan_h), 0, 0, u64::from(s_ce));
        }

        // 3b. GA10x copy channels: bind the channel to its engine before scheduling, as nouveau does on GSP-RM.
        if is_ampere() && engine_type != ENGINE_GR0 {
            self.rpc_buf[..4].copy_from_slice(&engine_type.to_le_bytes());
            let r_bind = gsp.forward_rm_control_obj_live(
                bar0,
                client,
                chan_h,
                CTRL_CHAN_BIND,
                &mut self.rpc_buf[..4],
            );
            klog::record(
                b"HwBind",
                u64::from(chan_h),
                u64::from(engine_type),
                u64::from(r_bind.map_or_else(|e| e.0, |v| v.0)),
                0,
            );
        }

        // 4. Schedule TSG & Channel (`bEnable = 1`).
        self.rpc_buf[0] = 1;
        self.rpc_buf[1] = 0;
        self.rpc_buf[2] = 0;
        let r_stsg = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            tsg_h,
            CTRL_TSG_GPFIFO_SCHEDULE,
            &mut self.rpc_buf[..3],
        );
        self.rpc_buf[0] = 1;
        self.rpc_buf[1] = 0;
        self.rpc_buf[2] = 0;
        let r_sch = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            chan_h,
            CTRL_CHAN_GPFIFO_SCHEDULE,
            &mut self.rpc_buf[..3],
        );
        let s_stsg = match r_stsg {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        let s_sch = match r_sch {
            Ok(s) => s.0,
            Err(e) => e.0,
        };

        // 5. Query work submit token (`NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN = 0xc36f_0108`).
        zero_slice(&mut self.rpc_buf[..4]);
        let r_tok = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            chan_h,
            CTRL_CHAN_GET_WORK_SUBMIT_TOKEN,
            &mut self.rpc_buf[..4],
        );
        let s_tok = match r_tok {
            Ok(s) => s.0,
            Err(e) => e.0,
        };
        let work_submit_token = u32::from_le_bytes(self.rpc_buf[0..4].try_into().unwrap());
        if RM_OWNED_COPY_CHANNEL && cfg!(feature = "engine-selftest") && is_ampere() && engine_type != ENGINE_GR0 {
            // Where GSP-RM put this channel's instance block and USERD (its runlist entry), USERD mapped through
            // BAR1 when it is in video memory (`HwRmOwn`: inst | target, USERD | target, chid, mapped).
            let chid = work_submit_token & 0xfff;
            let e = find_rl_chan(bar0, engine_type - ENGINE_COPY0, chid);
            let bar1 = BAR1_PHYS.load(Ordering::Relaxed);
            if let Some((ip, it, up, ut)) = e {
                if ut == 0 && bar1 != 0 {
                    let io = unsafe {
                        crate::nt::MmMapIoSpaceEx(
                            bar1 + (up & !0xfff),
                            0x1000,
                            crate::nt::PAGE_READWRITE | crate::nt::PAGE_NOCACHE,
                        )
                    };
                    if !io.is_null() {
                        userd_io = io as usize + (up & 0xfff) as usize;
                    }
                }
                klog::record(b"HwRmOwn", ip | u64::from(it), up | u64::from(ut), u64::from(chid), userd_io as u64);
            } else {
                klog::record(b"HwRmOwn", u64::MAX, u64::MAX, u64::from(chid), 0);
            }
        }
        klog::record(
            b"HwSch",
            u64::from(s_stsg),
            u64::from(s_sch),
            u64::from(s_tok),
            u64::from(work_submit_token),
        );
        // Inspect what GSP-RM wrote into instance_dma (RAMFC + NV_RAMIN_PAGE_DIR_BASE at +0x200)
        // and check BAR1 mode register (NV_PBUS_BAR1_BLOCK = 0x1704).
        let inst_p = instance_dma.as_ptr().cast::<u32>();
        let i0 = unsafe { ptr::read_volatile(inst_p.add(0x48 / 4)) };
        let i1 = unsafe { ptr::read_volatile(inst_p.add(0x4c / 4)) };
        let pdb_lo = unsafe { ptr::read_volatile(inst_p.add(0x200 / 4)) };
        let pdb_hi = unsafe { ptr::read_volatile(inst_p.add(0x204 / 4)) };
        klog::record(
            b"HwInst",
            u64::from(i0),
            u64::from(i1),
            u64::from(pdb_lo),
            u64::from(pdb_hi),
        );
        klog::record(
            b"Bar1Blk",
            u64::from(bar0.read32(0x0000_1704)),
            u64::from(bar0.read32(0x0000_1714)),
            u64::from(unsafe { ptr::read_volatile(inst_p.add(0x00)) }),
            u64::from(unsafe { ptr::read_volatile(inst_p.add(0x50 / 4)) }),
        );

        let ch = &mut self.channels[ch_idx];
        ch.in_use = true;
        ch.ready = work_submit_token != 0
            && (matches!(r_tok, Ok(NvStatus::OK)) || matches!(r_tok, Ok(NvStatus(0x40))));
        ch.context_handle = context_handle;
        ch.node_ordinal = node_ordinal;
        ch.vaspace_idx = va_idx;
        ch.tsg_handle = tsg_h;
        ch.chan_handle = chan_h;
        ch.compute_handle = compute_h;
        ch.gr3d_handle = gr3d_h;
        ch.i2m_handle = i2m_h;
        ch.twod_handle = twod_h;
        ch.copy_handle = copy_h;
        ch.work_submit_token = work_submit_token;
        ch.cid = cid;
        ch.gp_put = 0;
        ch.gpfifo_va = gpfifo_va;
        ch.fence_pb_va = fence_pb_va;
        ch.sem_va = sem_va;
        ch.main_ctx_va = main_ctx_va;
        ch.patch_ctx_va = patch_ctx_va;
        ch.pb0_ring_base = 0;
        ch.num_siblings = num_siblings;
        ch.pending_sib_mask.store(0, Ordering::Release);
        ch.instance_dma = Some(instance_dma);
        ch.userd_dma = Some(userd_dma);
        ch.userd_io = userd_io;
        ch.mthdbuf_dma = Some(mthdbuf_dma);
        ch.err_notif_dma = Some(err_notif_dma);
        ch.gpfifo_dma = Some(gpfifo_dma);
        ch.fence_pb_dma = Some(fence_pb_dma);
        ch.sem_dma = Some(sem_dma);
        ch.main_ctx_dma = main_ctx_dma;
        ch.patch_ctx_dma = patch_ctx_dma;

        if ch.ready {
            // Pre-bind standard NVIDIA WDDM subchannels via SET_OBJECT (method 0x0000) in the
            // reserved init slot of fence_pb_dma (+0xF80, 128 B), then run the 0x55aa WFI self-test.
            // Windows nvcuda64.dll assumes subchannels are pre-bound by KMD:
            //   subch 0 = 3D (0xce97), subch 1 = COMPUTE (0xcec0), subch 2 = I2M (0xa140),
            //   subch 3 = 2D (0x902d), subch 4 = COPY (0xcab5).
            let mut init_gp = [0u64; 1];
            let mut init_cnt = 0usize;
            if let Some(ref mut fpb) = self.channels[ch_idx].fence_pb_dma {
                const INIT_OFF: usize = 0xF80;
                let p = unsafe { fpb.as_mut_ptr().add(INIT_OFF).cast::<u32>() };
                let mut nw = 0usize;
                let mut push_set_obj = |subch: u32, class_id: u32| {
                    let hdr = 0x2001_0000u32 | ((subch & 7) << 13);
                    unsafe {
                        ptr::write_volatile(p.add(nw), hdr);
                        ptr::write_volatile(p.add(nw + 1), class_id);
                    }
                    nw += 2;
                };
                if self.channels[ch_idx].gr3d_handle != 0 {
                    push_set_obj(0, class_3d());
                }
                if self.channels[ch_idx].compute_handle != 0 {
                    push_set_obj(1, class_compute());
                }
                if self.channels[ch_idx].i2m_handle != 0 {
                    push_set_obj(2, CLASS_KEPLER_INLINE_TO_MEMORY_B);
                }
                if self.channels[ch_idx].twod_handle != 0 {
                    push_set_obj(3, CLASS_FERMI_TWOD_A);
                }
                if self.channels[ch_idx].copy_handle != 0 {
                    push_set_obj(4, class_copy());
                }
                if nw > 0 {
                    fence(Ordering::SeqCst);
                    let init_va = self.channels[ch_idx].fence_pb_va + (INIT_OFF as u64);
                    if let Ok(gp) = GpEntry::encode(
                        HostFormat::Hopper { segment_base: 0 },
                        init_va,
                        (nw * 4) as u32,
                        false,
                    ) {
                        init_gp[0] = gp.0;
                        init_cnt = 1;
                    }
                }
            }
            flush_tlb_gb202(bar0);
            let (sv, gg, el) = unsafe {
                self.submit_and_wait(bar0, ch_idx, &init_gp[..init_cnt], 0x55aa, 100_000)
            };
            klog::record(
                b"HwSelf",
                sv,
                u64::from(gg),
                el,
                u64::from(self.channels[ch_idx].gp_put),
            );
            // Opt-in: a copy engine that does not answer leaves its channel stuck.
            if cfg!(feature = "engine-selftest") && is_ampere() && sv == 0x55aa {
                unsafe { self.engine_self_test(gsp, bar0, ch_idx, engine_type) };
            }
            gsp.drain_events_to_klog(bar0);
            // Reset sem_dma back to 0 so user fence_id=1 waits properly, and publish sem_cpu_va for async poller.
            if let Some(ref mut sem) = self.channels[ch_idx].sem_dma {
                let p = sem.as_mut_ptr();
                unsafe { ptr::write_volatile(p.cast::<u64>(), 0) };
                fence(Ordering::SeqCst);
                self.channels[ch_idx]
                    .submitted_fence
                    .store(0, Ordering::Release);
                self.channels[ch_idx]
                    .notified_fence
                    .store(0, Ordering::Release);
                self.channels[ch_idx]
                    .pending_sib_mask
                    .store(0, Ordering::Release);
                self.channels[ch_idx]
                    .hung_logged
                    .store(0, Ordering::Release);
                self.channels[ch_idx]
                    .sem_cpu_va
                    .store(p as u64, Ordering::Release);
            }
            if num_siblings > 0 {
                unsafe {
                    self.schedule_and_init_gr0_siblings(gsp, bar0, ch_idx, num_siblings);
                }
            }
            Some(ch_idx)
        } else {
            None
        }
    }

    /// GA10x: gives a channel group its two copy-engine fault method buffers (one per runqueue), as NVIDIA's
    /// kernel side does right after the group's alloc. `mem` outlives the group.
    #[inline(never)]
    fn promote_method_buffers(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        tsg: u32,
        mem: &DmaAllocation,
    ) {
        const BYTES: usize = 0x1_0000;
        let (c, sd) = (
            gsp.static_info.internal_client,
            gsp.static_info.internal_subdevice,
        );
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |v| v.0));
        let p = &mut self.rpc_buf;
        zero_slice(&mut p[..0x58]);
        let r_size = gsp.forward_rm_control_obj_live(
            bar0,
            c,
            sd,
            CTRL_CE_GET_METHOD_BUFFER_SIZE,
            &mut p[..4],
        );
        let size = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        let step = (size as usize + 0xfff) & !0xfff;
        if !matches!(r_size, Ok(NvStatus::OK)) || size == 0 || step * 2 > BYTES {
            klog::record(b"HwMthd", code(r_size), u64::from(size), u64::MAX, 0);
            return;
        }
        zero_slice(&mut p[..0x58]);
        for i in 0..2 {
            let o = 32 * i;
            let pa = mem.phys_addr() + (i * step) as u64;
            p[o..o + 8].copy_from_slice(&pa.to_le_bytes());
            p[o + 8..o + 16].copy_from_slice(&u64::from(size).to_le_bytes());
            p[o + 16..o + 24].copy_from_slice(&1u64.to_le_bytes());
            p[o + 24..o + 28].copy_from_slice(&ADDR_SYSMEM.to_le_bytes());
        }
        p[0x50..0x54].copy_from_slice(&2u32.to_le_bytes());
        let r = gsp.forward_rm_control_obj_live(
            bar0,
            c,
            tsg,
            CTRL_TSG_PROMOTE_METHOD_BUFFERS,
            &mut p[..0x58],
        );
        klog::record(
            b"HwMthd",
            code(r_size),
            u64::from(size),
            code(r),
            mem.phys_addr(),
        );
    }

    /// Logs the copy engines' shared registers, one logical engine's and the channel's instance block (0x200..0x2c0), eight words a line.
    #[inline(never)]
    fn log_ce_regs(&self, bar0: &mut MappedBar0, ch_idx: usize, lce: u32) {
        let line = |tag: &[u8], w: &dyn Fn(u32) -> u32| {
            let q = |i: u32| u64::from(w(i + 1)) << 32 | u64::from(w(i));
            klog::record(tag, q(0), q(2), q(4), q(6));
        };
        for r in 0..4u32 {
            line(b"CeTop", &|i| bar0.read32(0x0010_4000 + r * 0x20 + i * 4));
        }
        // dev_ce.ref (ga102): PCE2LCE_CONFIG(0..5) 0x104100, GRCE_CONFIG(0..1) 0x1041c0, then
        // PCE_PIPESTATUS(4), (5) at 0x105058 + 0xc0 i, LCE_STATUS / BIND_STATUS of LCE 0..4.
        line(b"CeMap", &|i| match i {
            0..=5 => bar0.read32(0x0010_4100 + i * 4),
            _ => bar0.read32(0x0010_41c0 + (i - 6) * 4),
        });
        line(b"CeMap2", &|i| match i {
            0 | 1 => bar0.read32(0x0010_5058 + (4 + i) * 0xc0),
            2..=6 => bar0.read32(0x0010_4404 + (i - 2) * 0x80),
            _ => bar0.read32(0x0010_4400 + lce * 0x80),
        });
        for r in 0..4u32 {
            line(b"CeLce", &|i| {
                bar0.read32(0x0010_4400 + lce * 0x80 + r * 0x20 + i * 4)
            });
        }
        if cfg!(feature = "engine-selftest") {
            // the instance block is in VRAM under this feature: 0x000..0x2ff through PRAMIN (`CeVin`)
            let (kb, ks) = (
                KMD_VRAM_BASE.load(Ordering::Relaxed),
                KMD_VRAM_SIZE.load(Ordering::Relaxed),
            );
            let pa = if kb != 0 && ks >= (ch_idx as u64 + 1) * 0x2000 && BAR1_PHYS.load(Ordering::Relaxed) != 0 {
                kb + ch_idx as u64 * 0x2000
            } else {
                0x2_0000_0000u64 + ch_idx as u64 * 0x1000
            };
            let mut w = [0u32; 0xc0];
            let old = bar0.read32(0x1700);
            bar0.write32(0x1700, (pa >> 16) as u32);
            let _ = bar0.read32(0x1700);
            for (i, v) in w.iter_mut().enumerate() {
                *v = bar0.read32(0x0070_0000 + (pa & 0xffff) as u32 + i as u32 * 4);
            }
            bar0.write32(0x1700, old);
            for r in 0..24u32 {
                line(b"CeVin", &|i| w[(r * 8 + i) as usize]);
            }
            // ENG_METHOD_BUFFER_ADDR (0x220/0x224): a BAR2 virtual address (dev_ram.ref)
            log_bar2_walk(bar0, u64::from(w[0x89]) << 32 | u64::from(w[0x88]));
            // Our instance block against GSP-RM's own channel on the same copy runlist (chid 0), both found
            // through the runlist entries: `InPair` (ours, GSP's, entries), then each 32-bit word of 0x000..0xfff
            // that differs (`InDif`: offset, ours, GSP's), at most 96 lines.
            let our_chid = self.channels[ch_idx].work_submit_token & 0xfff;
            let ours = find_rl_chan(bar0, lce, our_chid);
            let gsps = find_rl_chan(bar0, lce, 0);
            klog::record(
                b"InPair",
                ours.map_or(u64::MAX, |e| e.0 | u64::from(e.1)),
                gsps.map_or(u64::MAX, |e| e.0 | u64::from(e.1)),
                ours.map_or(u64::MAX, |e| e.2 | u64::from(e.3)),
                gsps.map_or(u64::MAX, |e| e.2 | u64::from(e.3)),
            );
            if let (Some(o), Some(g)) = (ours, gsps) {
                if o.1 == 0 && g.1 == 0 {
                    let (mut n, mut total) = (0u64, 0u64);
                    for off in (0..0x1000u64).step_by(8) {
                        let (a, b) = (vram_read64(bar0, o.0 + off), vram_read64(bar0, g.0 + off));
                        for h in 0..2u64 {
                            let (x, y) = ((a >> (32 * h)) as u32, (b >> (32 * h)) as u32);
                            if x != y {
                                total += 1;
                                if n < 96 {
                                    klog::record(b"InDif", off + 4 * h, u64::from(x), u64::from(y), 0);
                                    n += 1;
                                }
                            }
                        }
                    }
                    klog::record(b"InDifN", total, n, 0, 0);
                }
            }
        }
        if let Some(ref m) = self.channels[ch_idx].instance_dma {
            for r in 0..6u32 {
                line(b"CeInst", &|i| unsafe {
                    ptr::read_volatile(
                        m.as_ptr()
                            .add((0x200 + r * 0x20 + i * 4) as usize)
                            .cast::<u32>(),
                    )
                });
            }
        }
    }

    /// Copy engine bisect, each test its own submission (`HwCeCp` t), table `T`: VRAM to VRAM by physical address
    /// twice (filled and read back through PRAMIN, which goes through the L2), VRAM with FLUSH_ENABLE, system memory
    /// by physical address without and with FLUSH_ENABLE (all with a fence without RELEASE_WFI: does the host get
    /// past the launch?), then system memory by GPU virtual address with FLUSH_ENABLE and the normal fence. Each copy
    /// is polled for up to 500 ms. Logged per test: engine << 32 | t, dst words 0 and 3, fence value,
    /// GP_GET | copied << 32. If a fence never comes, the doorbell is rung again (`HwKick`) and the FIFO state is
    /// logged. Returns whether all copied.
    #[inline(never)]
    unsafe fn ce_copy_tests(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        engine_type: u32,
    ) -> bool {
        const PB_OFF: usize = 0xF80;
        const SRC: usize = 0x200;
        const CE_SEM: usize = 0x180;
        let vram = 0x2_0000_8000u64 + (ch_idx as u64) * 0x1000;
        let pramin = |bar0: &mut MappedBar0, o: u64, w: Option<u32>| -> u32 {
            let old = bar0.read32(0x1700);
            bar0.write32(0x1700, ((vram + o) >> 16) as u32);
            let _ = bar0.read32(0x1700);
            let at = 0x0070_0000 + ((vram + o) & 0xffff) as u32;
            if let Some(v) = w {
                bar0.write32(at, v);
            }
            let v = bar0.read32(at);
            bar0.write32(0x1700, old);
            v
        };
        let mut all = true;
        // (video memory, FLUSH_ENABLE, physical): VRAM twice, VRAM + flush, sysmem, sysmem + flush, then by VA + flush
        const T: [(bool, bool, bool); 6] = [
            (true, false, true),
            (true, false, true),
            (true, true, true),
            (false, false, true),
            (false, true, true),
            (false, true, false),
        ];
        for t in 0..T.len() as u32 {
            let (in_vram, flush_on, phys) = T[t as usize];
            let dst = 0x300 + 0x40 * t as usize;
            let ch = &mut self.channels[ch_idx];
            let (Some(pb), Some(sem)) = (ch.fence_pb_dma.as_mut(), ch.sem_dma.as_mut()) else {
                return false;
            };
            let base = if in_vram {
                vram
            } else if phys {
                sem.phys_addr()
            } else {
                ch.sem_va
            };
            let page = sem.as_mut_ptr();


            for k in 0..4u32 {
                let v = 0xc0de_0000 | (t << 8) | k;
                if in_vram {
                    pramin(bar0, SRC as u64 + 4 * u64::from(k), Some(v));
                    pramin(bar0, dst as u64 + 4 * u64::from(k), Some(0));
                } else {
                    unsafe {
                        ptr::write_volatile(page.add(SRC + 4 * k as usize).cast::<u32>(), v);
                        ptr::write_volatile(page.add(dst + 4 * k as usize).cast::<u32>(), 0);
                    }
                }
            }
            let (src_va, dst_va) = (base + SRC as u64, base + dst as u64);
            // 0x260/0x264: SRC/DST_PHYS_MODE (0 = local FB, 1 = coherent system memory); 0x400..0x40c: OFFSET_IN/OUT;
            // 0x418: LINE_LENGTH_IN; 0x300: LAUNCH_DMA = NON_PIPELINED | SRC/DST PITCH (| SRC/DST PHYSICAL).
            let target = if in_vram { 0 } else { 1 };
            // FLUSH_ENABLE (bit 2): without it the written lines can stay in the GPU L2 after the launch.
            let flush = if flush_on { 1 << 2 } else { 0 };
            let launch = 2 | flush | 1 << 3 | 1 << 7 | 1 << 8 | if phys { 1 << 12 | 1 << 13 } else { 0 };
            // CE's own semaphore (clc7b5 SET_SEMAPHORE_A/B/PAYLOAD 0x240..0x248, LAUNCH_DMA SEMAPHORE_TYPE 4:3 =
            // RELEASE_ONE_WORD), into the semaphore page at CE_SEM (by VA): set to 0 first, read in `HwCeSm`.
            let ce_sem = ch.sem_va + CE_SEM as u64;
            let ce_want = 0x5e5e_0000 | t;
            unsafe { ptr::write_volatile(page.add(CE_SEM).cast::<u32>(), 0) };
            let words = [
                0x2003_8090,
                (ce_sem >> 32) as u32,
                ce_sem as u32,
                ce_want,
                0x2002_8098,
                target,
                target,
                0x2004_8100,
                (src_va >> 32) as u32,
                src_va as u32,
                (dst_va >> 32) as u32,
                dst_va as u32,
                0x2001_8106,
                16,
                0x2001_80c0,
                launch,
            ];
            let pb_ptr = unsafe { pb.as_mut_ptr().add(PB_OFF).cast::<u32>() };
            for (k, &w) in words.iter().enumerate() {
                unsafe { ptr::write_volatile(pb_ptr.add(k), w) };
            }
            fence(Ordering::SeqCst);
            let Ok(gp) = GpEntry::encode(
                HostFormat::Hopper { segment_base: 0 },
                ch.fence_pb_va + PB_OFF as u64,
                (words.len() * 4) as u32,
                false,
            ) else {
                return false;
            };
            let fence_id = 0x55b0 + t;
            self.fence_no_wfi = phys;
            let (sv, gg, _) =
                unsafe { self.submit_and_wait(bar0, ch_idx, &[gp.0], fence_id, 100_000) };
            self.fence_no_wfi = false;
            // the copy may land after a fence that does not wait for the engine: give it 20 ms
            let start = now_us();
            let (mut d0, mut d3, mut ok) = (0u32, 0u32, false);
            while now_us().saturating_sub(start) < 500_000 {
                let rd = |bar0: &mut MappedBar0, o: usize| -> u32 {
                    if in_vram {
                        pramin(bar0, o as u64, None)
                    } else {
                        let Some(sem) = self.channels[ch_idx].sem_dma.as_ref() else {
                            return 0;
                        };
                        unsafe { ptr::read_volatile(sem.as_ptr().add(o).cast::<u32>()) }
                    }
                };
                d0 = rd(bar0, dst);
                d3 = rd(bar0, dst + 12);
                ok = (0..4).all(|k| rd(bar0, dst + 4 * k) == rd(bar0, SRC + 4 * k));
                if ok {
                    break;
                }
            }
            let ce_got = self.channels[ch_idx]
                .sem_dma
                .as_ref()
                .map_or(0, |m| unsafe { ptr::read_volatile(m.as_ptr().add(CE_SEM).cast::<u32>()) });
            klog::record(b"HwCeSm", u64::from(t), u64::from(ce_want), u64::from(ce_got), 0);
            klog::record(
                b"HwCeCp",
                u64::from(engine_type) << 32 | u64::from(t),
                u64::from(d0) | u64::from(d3) << 32,
                sv,
                u64::from(gg) | u64::from(ok) << 32,
            );
            all &= ok;
            if sv != u64::from(fence_id) {
                // Parked with the fence unexecuted: ring the doorbell again and wait 200 ms (`HwKick`: fence
                // before, after, channel RAM word of this channel, PBDMA-visible GP_GET). If this finishes the
                // fence, the "work pending" notification was lost, not the work.
                let tok = self.channels[ch_idx].work_submit_token;
                let rd_sem = |s: &Self| -> u64 {
                    s.channels[ch_idx]
                        .sem_dma
                        .as_ref()
                        .map_or(0, |m| unsafe { ptr::read_volatile(m.as_ptr().cast::<u64>()) })
                };
                let before = rd_sem(self);
                bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, tok);
                let start = now_us();
                let mut after = before;
                while after < u64::from(fence_id) && now_us().saturating_sub(start) < 200_000 {
                    sleep_100us();
                    after = rd_sem(self);
                }
                klog::record(b"HwKick", u64::from(tok), before, after, now_us().saturating_sub(start));
                log_fifo_state(bar0);
                return false;
            }
        }
        all
    }

    /// GA10x: work that reaches the engine itself (the `0x55aa` self-test only uses the host): a semaphore
    /// release by the copy engine (no flush, then with a flush), or by compute and 3D on a GR channel.
    /// Logs `HwEngT` (variant, value read back, fence, GP_GET) and stops at the first one that does not finish.
    #[inline(never)]
    /// engine-selftest probe: is GSP-RM's own channel on copy engine `lce` (chid 0) still working?
    /// `GspCe` (phase): USERD GP_GET << 32 | GP_PUT, RAMFC GP_GET << 32 | GP_PUT, channel RAM word, instance pa.
    /// Then GSP-RM allocates and frees 4 MiB of video memory (NV01_MEMORY_LOCAL_USER; freed memory is scrubbed
    /// with its copy channel), 100 ms pass and the state is logged again (phase + 1). `GspCeM`: alloc, free status.
    #[inline(never)]
    unsafe fn probe_gsp_ce(&mut self, gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0, lce: u32, phase: u64) {
        let Some((inst, _, userd, _)) = find_rl_chan(bar0, lce, 0) else {
            klog::record(b"GspCe", phase, 0, 0, 0);
            return;
        };
        let rl = {
            let rows = (bar0.read32(0x0002_24fc) >> 20).min(256);
            let (mut n, mut ty, mut ins, mut r, mut f) = (0u32, u32::MAX, 0u32, 0u32, 0u32);
            for i in 0..rows {
                let d = bar0.read32(0x0002_2800 + i * 4);
                if d == 0 && n == 0 {
                    continue;
                }
                match n {
                    0 => {
                        ty = (d >> 24) & 0x3f;
                        ins = (d >> 16) & 0xf;
                    }
                    2 => r = d & 0x00ff_fc00,
                    _ => {}
                }
                n += 1;
                if d & 0x8000_0000 != 0 {
                    continue;
                }
                if ty == 0x13 && ins == lce && r != 0 {
                    f = r;
                    break;
                }
                (n, ty, r) = (0, u32::MAX, 0);
            }
            f
        };
        let state = |bar0: &mut MappedBar0, ph: u64| {
            let u = vram_read64(bar0, userd + 0x88);
            let gp_put = vram_read64(bar0, inst) & 0xffff_ffff;
            let gp_get = vram_read64(bar0, inst + 0x10) >> 32;
            let chram = if rl != 0 {
                let base = bar0.read32(rl + 4) & !0xf;
                u64::from(bar0.read32(base))
            } else {
                0
            };
            klog::record(b"GspCe", ph, (u & 0xffff_ffff) << 32 | u >> 32, gp_get << 32 | gp_put, chram << 40 | inst);
        };
        state(bar0, phase);
        let (c, d) = (gsp.static_info.internal_client, gsp.static_info.internal_device);
        let h = self.alloc_rm_handle();
        zero_slice(&mut self.rpc_buf[..0x80]);
        // attr = LOCATION_VIDMEM (26:25 = 0) | PHYSICALITY_CONTIGUOUS (28:27 = 2); size 4 MiB.
        self.rpc_buf[0x18..0x1c].copy_from_slice(&(2u32 << 27).to_le_bytes());
        self.rpc_buf[0x40..0x48].copy_from_slice(&0x40_0000u64.to_le_bytes());
        let ra = gsp.forward_rm_alloc_live(bar0, c, d, h, 0x40, &mut self.rpc_buf[..0x80]);
        let sa = ra.map_or_else(|e| e.0, |v| v.0);
        let off = u64::from_le_bytes(self.rpc_buf[0x50..0x58].try_into().unwrap_or([0; 8]));
        let sf = if sa == 0 { gsp.forward_rm_free_live(bar0, c, d, h).map_or_else(|e| e.0, |v| v.0) } else { u32::MAX };
        klog::record(b"GspCeM", phase, u64::from(sa), u64::from(sf), off);
        let t0 = now_us();
        while now_us().saturating_sub(t0) < 100_000 {}
        state(bar0, phase + 1);
    }

    unsafe fn engine_self_test(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        engine_type: u32,
    ) {
        const PB_OFF: usize = 0xF80;
        const SEM_OFF: usize = 0x100;
        let gr = engine_type == ENGINE_GR0;
        klog::record(
            b"HwEngR",
            u64::from(engine_type),
            u64::from(bar0.read32(0x0010_0c10)),
            u64::from(bar0.read32(0x0010_0c40)),
            0,
        );
        let target = self.channels[ch_idx].sem_va + SEM_OFF as u64;
        if !gr {
            self.log_ce_regs(bar0, ch_idx, engine_type - ENGINE_COPY0);
            if CE_PROBE_GSP {
                unsafe { self.probe_gsp_ce(gsp, bar0, engine_type - ENGINE_COPY0, 0x10) };
            }
        }
        // Copy engine: the semaphore-only launches below come first (`HwEngT`), the copy bisect after them.
        // Engine gating forced off for the copy-engine tests: ENG_CLK 1:0 and BLK_CLK 3:2 = RUN (0) in the 11
        // gate-control words GA10x has (0x20200 + 4 i), restored when the tests end (`GtForce`: read back).
        let mut gate_saved = [0u32; 11];
        if !gr {
            log_gate_state(bar0, b"GtPre", true);
            for (i, v) in gate_saved.iter_mut().enumerate() {
                let o = 0x0002_0200 + i as u32 * 4;
                *v = bar0.read32(o);
                if *v != 0xbadf_5040 {
                    bar0.write32(o, *v & !0xf);
                }
            }
            log_gate_state(bar0, b"GtForce", false);
        }
        let restore = |bar0: &mut MappedBar0| {
            for (i, &v) in gate_saved.iter().enumerate() {
                if !gr && v != 0xbadf_5040 {
                    bar0.write32(0x0002_0200 + i as u32 * 4, v);
                }
            }
        };
        // (first header, control word): the report semaphore's D word on GR, LAUNCH_DMA on a copy engine.
        let tests: &[(u32, u32)] = if gr {
            &[(0x2004_26c0, 0x1000_0000), (0x2004_06c0, 0x1000_0000)]
        } else {
            &[
                (0x2003_8090, 0x08),
                (0x2003_8090, 0x0c),
                (0x2003_8090, 0x4c),
            ]
        };
        for (i, &(hdr, ctl)) in tests.iter().enumerate() {
            let want = 0x600d_0001 + i as u32;
            let mut words = [hdr, (target >> 32) as u32, target as u32, want, ctl, 0];
            let n = if gr {
                5
            } else {
                words[4] = 0x2001_80c0;
                words[5] = ctl;
                6
            };
            let ch = &mut self.channels[ch_idx];
            let (Some(pb), Some(sem)) = (ch.fence_pb_dma.as_mut(), ch.sem_dma.as_mut()) else {
                return;
            };
            // Each test its own 32-byte slot: the GPU can keep an earlier test's push buffer bytes cached.
            let pb_slot = PB_OFF + (i % 4) * 0x20;
            let pb_ptr = unsafe { pb.as_mut_ptr().add(pb_slot).cast::<u32>() };
            let sem_ptr = unsafe { sem.as_mut_ptr().add(SEM_OFF).cast::<u32>() };
            unsafe { ptr::write_volatile(sem_ptr, 0) };
            for (k, &w) in words[..n].iter().enumerate() {
                unsafe { ptr::write_volatile(pb_ptr.add(k), w) };
            }
            fence(Ordering::SeqCst);
            let pb_va = ch.fence_pb_va + pb_slot as u64;
            let Ok(gp) = GpEntry::encode(
                HostFormat::Hopper { segment_base: 0 },
                pb_va,
                (n * 4) as u32,
                false,
            ) else {
                return;
            };
            let fence_id = 0x55ab + i as u32;
            if !gr && CE_TEST_GAP_US != 0 {
                let t0 = now_us();
                while now_us().saturating_sub(t0) < CE_TEST_GAP_US {}
            }
            let (sv, gg, _) =
                unsafe { self.submit_and_wait(bar0, ch_idx, &[gp.0], fence_id, 100_000) };
            let got = unsafe { ptr::read_volatile(sem_ptr) };
            if !gr {
                // `HwEngL`: the semaphore again 1, 10 and 100 ms after the fence (does the copy engine write late?).
                let mut late = [0u64; 3];
                for (k, us) in [1_000u64, 10_000, 100_000].into_iter().enumerate() {
                    let t0 = now_us();
                    while now_us().saturating_sub(t0) < us {}
                    late[k] = u64::from(unsafe { ptr::read_volatile(sem_ptr) });
                }
                klog::record(b"HwEngL", i as u64, late[0], late[1], late[2]);
            }
            klog::record(
                b"HwEngT",
                u64::from(engine_type) << 32 | u64::from(ctl),
                u64::from(got),
                sv,
                u64::from(gg),
            );
            if sv != u64::from(fence_id) || got != want {
                if !gr {
                    log_gate_state(bar0, b"GtHung", false);
                    self.log_ce_regs(bar0, ch_idx, engine_type - ENGINE_COPY0);
                    if CE_PROBE_GSP {
                        unsafe { self.probe_gsp_ce(gsp, bar0, engine_type - ENGINE_COPY0, 0x20) };
                    }
                }
                // The copy engines GSP-RM has and what each can do (`CE_GET_ALL_CAPS`).
                zero_slice(&mut self.rpc_buf[..0x88]);
                let (c, sd) = (
                    gsp.static_info.internal_client,
                    gsp.static_info.internal_subdevice,
                );
                let r = gsp.forward_rm_control_obj_live(
                    bar0,
                    c,
                    sd,
                    0x2080_2a0a,
                    &mut self.rpc_buf[..0x88],
                );
                let q = |o: usize| u64::from_le_bytes(self.rpc_buf[o..o + 8].try_into().unwrap());
                klog::record(
                    b"HwCeCap",
                    r.map_or(u64::MAX, |v| u64::from(v.0)),
                    q(0),
                    q(8),
                    q(0x80),
                );
                // Physical copy engines behind COPY0..4 (`CE_GET_CE_PCE_MASK`).
                for e in ENGINE_COPY0..ENGINE_COPY0 + 5 {
                    self.rpc_buf[..4].copy_from_slice(&e.to_le_bytes());
                    zero_slice(&mut self.rpc_buf[4..8]);
                    let r = gsp.forward_rm_control_obj_live(
                        bar0,
                        c,
                        sd,
                        0x2080_2a02,
                        &mut self.rpc_buf[..8],
                    );
                    let m = u32::from_le_bytes(self.rpc_buf[4..8].try_into().unwrap());
                    klog::record(
                        b"HwPce",
                        u64::from(e),
                        r.map_or_else(|x| u64::from(x.0) | 1 << 32, |v| u64::from(v.0)),
                        u64::from(m),
                        0,
                    );
                }
                restore(bar0);
                return;
            }
        }
        if !gr && !unsafe { self.ce_copy_tests(bar0, ch_idx, engine_type) } {
            self.log_ce_regs(bar0, ch_idx, engine_type - ENGINE_COPY0);
            log_fifo_state(bar0);
            gsp.drain_events_to_klog(bar0);
        }
        restore(bar0);
    }

    /// Marks WDDM fence `fence` submitted and notified on the paging context's channel (paging buffers complete
    /// synchronously in SubmitCommandVirtual; the poller must not report them).
    pub fn paging_fence_done(&self, ctx_handle: u32, fence: u32) {
        if let Some(i) = self.find_channel(ctx_handle) {
            let ch = &self.channels[i];
            ch.submitted_fence.store(fence, Ordering::Release);
            ch.notified_fence.store(fence, Ordering::Release);
        }
    }

    /// Runs `len` bytes of a WDDM paging buffer at `va` (paging process address space) on the paging context's
    /// copy channel and waits up to 2 s for it (TLB invalidated first: the page tables were written by the CPU).
    /// Returns whether its fence came back. `PgRun`: context, va, len, fence | done << 63.
    #[inline(never)]
    pub unsafe fn run_paging(&mut self, bar0: &mut MappedBar0, ctx_handle: u32, va: u64, len: u32) -> bool {
        static PAGING_FENCE: AtomicU32 = AtomicU32::new(0x0100_0000);
        let Some(ch) = self.find_channel(ctx_handle) else {
            klog::record(b"PgNoCh", u64::from(ctx_handle), va, u64::from(len), 0);
            return false;
        };
        let Ok(gp) = GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, va, len, false) else {
            return false;
        };
        flush_tlb_gb202(bar0);
        let f = PAGING_FENCE.fetch_add(1, Ordering::AcqRel) + 1;
        let (sv, _, _) = unsafe { self.submit_and_wait(bar0, ch, &[gp.0], f, 2_000_000) };
        let done = sv >= u64::from(f);
        klog::record(b"PgRun", u64::from(ctx_handle), va, u64::from(len), u64::from(f) | u64::from(done) << 63);
        done
    }

    /// Finds the active `HwChannel` index for `context_handle`.
    /// Lists channels (primary or GR0 sibling) whose GPU-written completion semaphore is behind
    /// the last fence submitted to them: the work that is actually stuck on the GPU at TDR time.
    /// Fills `out` with `(context_handle, node_ordinal, vaspace_idx)` and returns how many.
    /// Must be called before anything overwrites the semaphores.
    pub fn collect_hung_channels(&self, out: &mut [(u32, u32, usize)]) -> usize {
        let lags = |sub: u32, sem_va: u64| -> bool {
            if sub == 0 || sem_va == 0 {
                return false;
            }
            let done = unsafe { ptr::read_volatile(sem_va as *const u32) };
            (sub.wrapping_sub(done) as i32) > 0
        };
        let mut n = 0usize;
        for ch in &self.channels {
            if n >= out.len() {
                break;
            }
            if !ch.in_use || !ch.ready {
                continue;
            }
            let mut hung = lags(
                ch.submitted_fence.load(Ordering::Acquire),
                ch.sem_cpu_va.load(Ordering::Acquire),
            );
            for sib in &ch.siblings {
                hung |= lags(
                    sib.submitted_fence.load(Ordering::Acquire),
                    sib.sem_cpu_va.load(Ordering::Acquire),
                );
            }
            if hung {
                out[n] = (ch.context_handle, ch.node_ordinal, ch.vaspace_idx);
                n += 1;
            }
        }
        n
    }

    /// Real recovery for one hung context: stop, evict and free its GSP-RM channel(s) (the same
    /// teardown as `DxgkDdiDestroyContext`: disable -> preempt/idle -> evict GR context -> free,
    /// mirroring the Linux driver's RC order), then build a fresh channel for the same WDDM
    /// context in the same address space so the context can keep submitting after the reset.
    /// Returns whether a new channel is ready.
    ///
    /// # Safety
    ///
    /// Must run at PASSIVE_LEVEL with the GSP lock held; `bar0` must map the live adapter, and
    /// `context_handle` / `va_idx` must name a context and address space of this executor.
    pub unsafe fn rebuild_channel(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        context_handle: u32,
        node_ordinal: u32,
        va_idx: usize,
    ) -> bool {
        unsafe { self.destroy_channel(Some(&mut *gsp), bar0, context_handle) };
        unsafe { self.ensure_channel_live(gsp, bar0, context_handle, node_ordinal, va_idx) }
            .is_some()
    }

    pub fn find_channel(&self, context_handle: u32) -> Option<usize> {
        for i in 0..MAX_HW_CHANNELS {
            if self.channels[i].in_use
                && self.channels[i].ready
                && self.channels[i].context_handle == context_handle
            {
                return Some(i);
            }
        }
        None
    }

    /// Enqueues pre-encoded 64-bit Blackwell GPFIFO entries onto channel `ch_idx`, appends a
    /// 64-bit WFI semaphore release + `NON_STALL_INTERRUPT`, rings BAR0 `0x00BB_0090`, and
    /// waits (up to `timeout_us`) for the RTX 5090 to write `fence_id` to `sem_dma`.
    #[inline(never)]
    pub unsafe fn submit_and_wait(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        entries: &[u64],
        fence_id: u32,
        timeout_us: u64,
    ) -> (u64, u32, u64) {
        let ch = &mut self.channels[ch_idx];
        let (Some(ref mut gpfifo), Some(ref mut fence_pb), Some(ref mut userd), Some(ref sem)) = (
            ch.gpfifo_dma.as_mut(),
            ch.fence_pb_dma.as_mut(),
            ch.userd_dma.as_mut(),
            ch.sem_dma.as_ref(),
        ) else {
            return (0, 0, 0);
        };

        let gp_ptr = gpfifo.as_mut_ptr().cast::<u64>();
        let mut put = ch.gp_put;
        for &e in entries {
            if e != 0 {
                unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), e) };
                put = (put + 1) & GPFIFO_MASK;
            }
        }

        // Write 8-dword KMD fence pushbuffer in rolling 64-byte slot inside fence_pb_dma:
        // [0] 0x2005_0017 = Increment(subch=0, method=0x5c SEM_ADDR_LO, count=5)
        // [1] sem_va_lo, [2] sem_va_hi, [3] fence_id, [4] 0, [5] 0x0110_0001 (RELEASE | WFI | 64BIT)
        // [6] 0x2001_0008 = Increment(subch=0, method=0x20 NON_STALL_INTERRUPT, count=1)
        // [7] 0
        // Use rolling 64-byte slots 0..61 (0x000..0xF80); +0xF80..0x1000 is reserved for init SET_OBJECT.
        let slot_off = ((fence_id % 62) as usize) * 64;
        let pb_ptr = unsafe { fence_pb.as_mut_ptr().add(slot_off).cast::<u32>() };
        unsafe {
            ptr::write_volatile(pb_ptr.add(0), 0x2005_0017);
            ptr::write_volatile(pb_ptr.add(1), ch.sem_va as u32);
            ptr::write_volatile(pb_ptr.add(2), (ch.sem_va >> 32) as u32);
            ptr::write_volatile(pb_ptr.add(3), fence_id);
            ptr::write_volatile(pb_ptr.add(4), 0);
            // SEM_EXECUTE: RELEASE, RELEASE_WFI (bit 20, left out under `fence_no_wfi`), 64-bit payload.
            ptr::write_volatile(
                pb_ptr.add(5),
                if self.fence_no_wfi { 0x0100_0001 } else { 0x0110_0001 },
            );
            ptr::write_volatile(pb_ptr.add(6), 0x2001_0008);
            ptr::write_volatile(pb_ptr.add(7), 0);
        }

        let pb_va = ch.fence_pb_va + (slot_off as u64);
        if let Ok(gp_fence) =
            GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 32, false)
        {
            unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), gp_fence.0) };
            put = (put + 1) & GPFIFO_MASK;
        }
        ch.gp_put = put;
        fence(Ordering::SeqCst);

        // Publish USERD.GPPut (+0x8c) and ring GB202 BAR0 doorbell (0x00BB_0090).
        unsafe {
            ptr::write_volatile(
                userd_base(ch.userd_io, userd.as_mut_ptr()).add(USERD_GP_PUT as usize).cast::<u32>(),
                put,
            );
        }
        fence(Ordering::SeqCst);
        bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, ch.work_submit_token);

        let start = now_us();
        let spin_dl = start.saturating_add(2_000);
        let dl = start.saturating_add(timeout_us);
        let sem_ptr = sem.as_ptr().cast::<u64>();
        let target = u64::from(fence_id);
        let mut cur_sem = unsafe { ptr::read_volatile(sem_ptr) };
        while cur_sem < target && now_us() < spin_dl {
            core::hint::spin_loop();
            cur_sem = unsafe { ptr::read_volatile(sem_ptr) };
        }
        while cur_sem < target && now_us() < dl {
            sleep_100us();
            cur_sem = unsafe { ptr::read_volatile(sem_ptr) };
        }
        let gp_get =
            unsafe { ptr::read_volatile(userd_base(ch.userd_io, userd.as_mut_ptr()).add(USERD_GP_GET as usize).cast::<u32>()) };
        let gp_put_rd =
            unsafe { ptr::read_volatile(userd_base(ch.userd_io, userd.as_mut_ptr()).add(USERD_GP_PUT as usize).cast::<u32>()) };
        let pb_get = unsafe { ptr::read_volatile(userd_base(ch.userd_io, userd.as_mut_ptr()).add(0x44).cast::<u32>()) };
        let elapsed = now_us().saturating_sub(start);
        if cur_sem < target {
            klog::record(
                b"HwTout",
                u64::from(gp_get),
                u64::from(gp_put_rd),
                u64::from(pb_get),
                u64::from(ch.node_ordinal),
            );
            if ch.node_ordinal == 1 && self.last_ce_pb_pa != 0 && !entries.is_empty() {
                let off = (entries[0] & 0xfff) as usize;
                let p = unsafe {
                    crate::nt::MmMapIoSpaceEx(self.last_ce_pb_pa, 0x1000, crate::nt::PAGE_READWRITE)
                };
                if !p.is_null() && off + 0x50 <= 0x1000 {
                    let u = unsafe { p.cast::<u8>().add(off).cast::<u32>() };
                    let mut k = 0usize;
                    while k < 20 {
                        let w0 = unsafe { ptr::read_volatile(u.add(k)) };
                        let w1 = unsafe { ptr::read_volatile(u.add(k + 1)) };
                        let w2 = unsafe { ptr::read_volatile(u.add(k + 2)) };
                        let w3 = unsafe { ptr::read_volatile(u.add(k + 3)) };
                        klog::record(
                            b"CePb",
                            u64::from(w0),
                            u64::from(w1),
                            u64::from(w2),
                            u64::from(w3),
                        );
                        k += 4;
                    }
                    unsafe { crate::nt::MmUnmapIoSpace(p, 0x1000) };
                }
            }
        }
        (cur_sem, gp_get, elapsed)
    }

    /// Non-blocking submission with short fast-path spin (`fast_spin_us`).
    /// Returns `true` if hardware already completed `fence_id` (caller notifies immediately),
    /// or `false` if left pending for the background completion poller thread (preventing
    /// `GR0` <-> `COPY0` cross-channel scheduler deadlocks on `dxgmms2`).
    #[inline(never)]
    pub unsafe fn submit_async(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        entries: &[u64],
        fence_id: u32,
        engine_ordinal: u32,
        fast_spin_us: u64,
    ) -> bool {
        unsafe {
            self.submit_async_ex(
                bar0,
                ch_idx,
                entries,
                fence_id,
                engine_ordinal,
                fast_spin_us,
                true,
            )
        }
    }

    #[inline(never)]
    pub unsafe fn submit_async_ex(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        entries: &[u64],
        fence_id: u32,
        engine_ordinal: u32,
        fast_spin_us: u64,
        allow_subctx: bool,
    ) -> bool {
        // Group GR0 entries by their 4 MiB subcontext pushbuffer ring (relative to subctx 0 ring base)
        // so wrapped/split multi-segment entries stay ordered on their own subcontext channel while
        // distinct subcontext rings (PB0..PB7) execute concurrently on sibling TSG channels.
        let use_subctx = allow_subctx
            && self.channels[ch_idx].node_ordinal == 0
            && self.channels[ch_idx].num_siblings > 0
            && !entries.is_empty();
        if use_subctx && self.channels[ch_idx].pb0_ring_base == 0 {
            // Subcontext 0 PB ring is 2 MiB-aligned (e.g. 0x2_0060_0000), followed by 4 MiB-strided
            // subcontexts 0..7 (0x2_0060_0000, 0x2_00a0_0000, ..., 0x2_0220_0000).
            let mut min_base = u64::MAX;
            for &e in entries {
                if e != 0 {
                    let va = e & 0x0000_00ff_ffe0_0000;
                    if va < min_base {
                        min_base = va;
                    }
                }
            }
            if min_base != u64::MAX {
                self.channels[ch_idx].pb0_ring_base = min_base;
            }
        }
        let ring_base = self.channels[ch_idx].pb0_ring_base;
        let num_sibs = self.channels[ch_idx].num_siblings as usize;
        self.channels[ch_idx]
            .last_gp_count
            .store(entries.len() as u32, Ordering::Release);
        self.channels[ch_idx].last_gp0.store(
            if !entries.is_empty() { entries[0] } else { 0 },
            Ordering::Release,
        );
        self.channels[ch_idx].last_gp1.store(
            if entries.len() > 1 { entries[1] } else { 0 },
            Ordering::Release,
        );
        self.channels[ch_idx].last_gp2.store(
            if entries.len() > 2 { entries[2] } else { 0 },
            Ordering::Release,
        );

        // 1. Enqueue all slot-0 (primary) entries + WFI semaphore release and ring primary doorbell.
        {
            let ch = &mut self.channels[ch_idx];
            let (Some(ref mut gpfifo), Some(ref mut fence_pb), Some(ref mut userd)) = (
                ch.gpfifo_dma.as_mut(),
                ch.fence_pb_dma.as_mut(),
                ch.userd_dma.as_mut(),
            ) else {
                return true;
            };
            let gp_ptr = gpfifo.as_mut_ptr().cast::<u64>();
            let mut put = ch.gp_put;
            for &e in entries {
                if e == 0 {
                    continue;
                }
                let is_primary = if use_subctx && ring_base != 0 {
                    let va = e & 0x0000_00ff_ffff_fffc;
                    let slot = (va.wrapping_sub(ring_base) >> 22) as usize;
                    slot == 0 || slot > num_sibs
                } else {
                    true
                };
                if is_primary {
                    unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), e) };
                    put = (put + 1) & GPFIFO_MASK;
                }
            }
            let slot_off = ((fence_id % 62) as usize) * 64;
            let pb_ptr = unsafe { fence_pb.as_mut_ptr().add(slot_off).cast::<u32>() };
            unsafe {
                ptr::write_volatile(pb_ptr.add(0), 0x2005_0017);
                ptr::write_volatile(pb_ptr.add(1), ch.sem_va as u32);
                ptr::write_volatile(pb_ptr.add(2), (ch.sem_va >> 32) as u32);
                ptr::write_volatile(pb_ptr.add(3), fence_id);
                ptr::write_volatile(pb_ptr.add(4), 0);
                ptr::write_volatile(pb_ptr.add(5), 0x0110_0001);
                ptr::write_volatile(pb_ptr.add(6), 0x2001_0008);
                ptr::write_volatile(pb_ptr.add(7), 0);
            }
            let pb_va = ch.fence_pb_va + (slot_off as u64);
            if let Ok(gp_fence) =
                GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 32, false)
            {
                unsafe {
                    ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), gp_fence.0)
                };
                put = (put + 1) & GPFIFO_MASK;
            }
            ch.gp_put = put;
            fence(Ordering::SeqCst);
            unsafe {
                ptr::write_volatile(
                    userd_base(ch.userd_io, userd.as_mut_ptr()).add(USERD_GP_PUT as usize).cast::<u32>(),
                    put,
                );
            }
            fence(Ordering::SeqCst);
            bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, ch.work_submit_token);
        }

        // 2. Enqueue sibling subcontext entries (slot 1..=num_sibs) onto their dedicated TSG sibling channels.
        if use_subctx && ring_base != 0 {
            let mut s = 0usize;
            while s < num_sibs {
                if self.channels[ch_idx].siblings[s].ready {
                    let mut bucket = [0u64; 8];
                    let mut bcnt = 0usize;
                    for &e in entries {
                        if e == 0 {
                            continue;
                        }
                        let va = e & 0x0000_00ff_ffff_fffc;
                        let slot = (va.wrapping_sub(ring_base) >> 22) as usize;
                        if slot == s + 1 && bcnt < bucket.len() {
                            bucket[bcnt] = e;
                            bcnt += 1;
                        }
                    }
                    if bcnt > 0 {
                        self.channels[ch_idx].siblings[s]
                            .submitted_fence
                            .store(fence_id, Ordering::Release);
                        unsafe {
                            self.ring_sibling_slice(bar0, ch_idx, s, &bucket[..bcnt], fence_id);
                        }
                    }
                }
                s += 1;
            }
        }

        let start = now_us();
        let spin_dl = start.saturating_add(fast_spin_us);
        let ch = &self.channels[ch_idx];
        let sem_va = ch.sem_cpu_va.load(Ordering::Acquire);
        if sem_va == 0 {
            return true;
        }
        let all_done = || -> bool {
            let cur0 = unsafe { ptr::read_volatile(sem_va as *const u64) } as u32;
            if cur0.wrapping_sub(fence_id) >= 0x8000_0000 {
                return false;
            }
            let mut s = 0usize;
            while s < num_sibs {
                let target_s = ch.siblings[s].submitted_fence.load(Ordering::Acquire);
                if target_s != 0 {
                    let sv = ch.siblings[s].sem_cpu_va.load(Ordering::Acquire);
                    if sv != 0 {
                        let cs = unsafe { ptr::read_volatile(sv as *const u64) } as u32;
                        if cs.wrapping_sub(target_s) >= 0x8000_0000 {
                            return false;
                        }
                    }
                }
                s += 1;
            }
            true
        };
        let mut done = all_done();
        while !done && now_us() < spin_dl {
            core::hint::spin_loop();
            done = all_done();
        }
        if done {
            ch.submitted_fence.store(fence_id, Ordering::Release);
            ch.notified_fence.store(fence_id, Ordering::Release);
            ch.stall_fence.store(0, Ordering::Release);
            ch.hung_logged.store(0, Ordering::Release);
            true
        } else {
            if ch
                .stall_fence
                .compare_exchange(0, fence_id, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                ch.stall_gp_count
                    .store(entries.len() as u32, Ordering::Release);
                ch.stall_gp0.store(
                    if !entries.is_empty() { entries[0] } else { 0 },
                    Ordering::Release,
                );
                ch.stall_gp1.store(
                    if entries.len() > 1 { entries[1] } else { 0 },
                    Ordering::Release,
                );
                ch.pending_since_us.store(start, Ordering::Release);
                ch.hung_logged.store(0, Ordering::Release);
            }
            ch.engine_ordinal.store(engine_ordinal, Ordering::Release);
            ch.submitted_fence.store(fence_id, Ordering::Release);
            false
        }
    }

    /// Destroys a single channel (frees GSP objects and DMA) when a WDDM context is destroyed.
    #[inline(never)]
    pub unsafe fn destroy_channel(
        &mut self,
        mut gsp: Option<&mut GspRuntimeSession>,
        bar0: &mut MappedBar0,
        context_handle: u32,
    ) {
        for i in 0..MAX_HW_CHANNELS {
            if self.channels[i].in_use && self.channels[i].context_handle == context_handle {
                // Disarm poller thread cleanly before freeing sem_dma / GSP channel state.
                self.channels[i].sem_cpu_va.store(0, Ordering::Release);
                self.channels[i]
                    .pending_sib_mask
                    .store(0, Ordering::Release);
                for sib in &mut self.channels[i].siblings {
                    sib.sem_cpu_va.store(0, Ordering::Release);
                }
                let ep = self.poller_epoch.load(Ordering::Acquire);
                let wait_dl = now_us().saturating_add(100_000);
                while self.poller_epoch.load(Ordering::Acquire).wrapping_sub(ep) < 2
                    && now_us() < wait_dl
                {
                    sleep_100us();
                }
                if let Some(g) = gsp.as_deref_mut() {
                    if g.ready {
                        g.drain_events_to_klog(bar0);
                        let client = g.static_info.internal_client;
                        let device = g.static_info.internal_device;
                        let subdev = g.static_info.internal_subdevice;
                        // 1. Preempt/idle/unbind sibling channels + primary channel cleanly!
                        for s in 0..GR0_SIBLING_COUNT {
                            let sh = self.channels[i].siblings[s].chan_handle;
                            if sh != 0 {
                                self.rpc_buf[0] = 0;
                                let _ = g.forward_rm_control_obj_live(
                                    bar0,
                                    client,
                                    sh,
                                    CTRL_CHAN_STOP_CHANNEL,
                                    &mut self.rpc_buf[..1],
                                );
                            }
                        }
                        if self.channels[i].chan_handle != 0 {
                            self.rpc_buf[0] = 0; // bImmediate = 0
                            let _ = g.forward_rm_control_obj_live(
                                bar0,
                                client,
                                self.channels[i].chan_handle,
                                CTRL_CHAN_STOP_CHANNEL,
                                &mut self.rpc_buf[..1],
                            );
                        }
                        // 2. Evict GR0 context buffers from FECS before freeing main_ctx_dma!
                        if (self.channels[i].node_ordinal == 0
                            || self.channels[i].node_ordinal == 3
                            || self.channels[i].node_ordinal == 4)
                            && self.channels[i].chan_handle != 0
                        {
                            zero_slice(&mut self.rpc_buf[..0x14]);
                            self.rpc_buf[0x00..0x04].copy_from_slice(&ENGINE_GR0.to_le_bytes());
                            self.rpc_buf[0x04..0x08].copy_from_slice(&client.to_le_bytes());
                            self.rpc_buf[0x0c..0x10].copy_from_slice(&client.to_le_bytes());
                            self.rpc_buf[0x10..0x14]
                                .copy_from_slice(&self.channels[i].chan_handle.to_le_bytes());
                            let _ = g.forward_rm_control_obj_live(
                                bar0,
                                client,
                                subdev,
                                CTRL_GPU_EVICT_CTX,
                                &mut self.rpc_buf[..0x14],
                            );
                        }
                        if self.channels[i].compute_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                self.channels[i].chan_handle,
                                self.channels[i].compute_handle,
                            );
                        }
                        if self.channels[i].gr3d_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                self.channels[i].chan_handle,
                                self.channels[i].gr3d_handle,
                            );
                        }
                        if self.channels[i].i2m_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                self.channels[i].chan_handle,
                                self.channels[i].i2m_handle,
                            );
                        }
                        if self.channels[i].twod_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                self.channels[i].chan_handle,
                                self.channels[i].twod_handle,
                            );
                        }
                        if self.channels[i].copy_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                self.channels[i].chan_handle,
                                self.channels[i].copy_handle,
                            );
                        }
                        if self.channels[i].chan_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                self.channels[i].tsg_handle,
                                self.channels[i].chan_handle,
                            );
                        }
                        for s in 0..GR0_SIBLING_COUNT {
                            let sh = self.channels[i].siblings[s].chan_handle;
                            if sh != 0 {
                                let c = self.channels[i].siblings[s].compute_handle;
                                let g3 = self.channels[i].siblings[s].gr3d_handle;
                                let g2 = self.channels[i].siblings[s].twod_handle;
                                if c != 0 {
                                    let _ = g.forward_rm_free_live(bar0, client, sh, c);
                                }
                                if g3 != 0 {
                                    let _ = g.forward_rm_free_live(bar0, client, sh, g3);
                                }
                                if g2 != 0 {
                                    let _ = g.forward_rm_free_live(bar0, client, sh, g2);
                                }
                                let _ = g.forward_rm_free_live(
                                    bar0,
                                    client,
                                    self.channels[i].tsg_handle,
                                    sh,
                                );
                            }
                        }
                        if self.channels[i].tsg_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                client,
                                device,
                                self.channels[i].tsg_handle,
                            );
                        }
                    }
                }
                self.channels[i].instance_dma.take();
                if self.channels[i].userd_io != 0 {
                    unsafe { crate::nt::MmUnmapIoSpace((self.channels[i].userd_io & !0xfff) as _, 0x1000) };
                    self.channels[i].userd_io = 0;
                }
                self.channels[i].userd_dma.take();
                self.channels[i].mthdbuf_dma.take();
                self.channels[i].err_notif_dma.take();
                self.channels[i].gpfifo_dma.take();
                self.channels[i].fence_pb_dma.take();
                self.channels[i].sem_dma.take();
                self.channels[i].main_ctx_dma.take();
                self.channels[i].patch_ctx_dma.take();
                self.channels[i].num_siblings = 0;
                for sib in &mut self.channels[i].siblings {
                    sib.ready = false;
                    sib.chan_handle = 0;
                    sib.compute_handle = 0;
                    sib.gr3d_handle = 0;
                    sib.twod_handle = 0;
                    sib.instance_dma.take();
                    sib.userd_dma.take();
                    sib.mthdbuf_dma.take();
                    sib.gpfifo_dma.take();
                    sib.fence_pb_dma.take();
                    sib.sem_dma.take();
                }
                let va_idx = self.channels[i].vaspace_idx;
                self.channels[i].in_use = false;
                self.channels[i].ready = false;
                self.channels[i].context_handle = 0;
                if va_idx < MAX_HW_VASPACES && self.vaspaces[va_idx].in_use {
                    let mut still_used = false;
                    for c in 0..MAX_HW_CHANNELS {
                        if self.channels[c].in_use && self.channels[c].vaspace_idx == va_idx {
                            still_used = true;
                            break;
                        }
                    }
                    if !still_used {
                        if let Some(g) = gsp.as_deref_mut() {
                            if g.ready && self.vaspaces[va_idx].gsp_vaspace_handle != 0 {
                                let _ = g.forward_rm_free_live(
                                    bar0,
                                    g.static_info.internal_client,
                                    g.static_info.internal_device,
                                    self.vaspaces[va_idx].gsp_vaspace_handle,
                                );
                            }
                        }
                        self.vaspaces[va_idx].gsp_vaspace_handle = 0;
                        self.vaspaces[va_idx].pd4_dma.take();
                        self.vaspaces[va_idx].pd3_dma.take();
                        self.vaspaces[va_idx].kmd_pd1_dma.take();
                        self.vaspaces[va_idx].kmd_pd0_dma.take();
                        self.vaspaces[va_idx].kmd_pt_dma.take();
                        for pt in &mut self.vaspaces[va_idx].kmd_gr_pts {
                            pt.take();
                        }
                        self.vaspaces[va_idx].global_gr_vas = [0; GR_GLOBAL_COUNT];
                        self.vaspaces[va_idx].next_gr_va = KMD_GR_VA_BASE;
                        self.vaspaces[va_idx].root_pd2_pa = 0;
                        self.vaspaces[va_idx].in_use = false;
                    }
                }
                break;
            }
        }
    }

    #[inline(never)]
    pub unsafe fn read_phys_u64(pa: u64, qidx: usize) -> u64 {
        if pa == 0 || (pa & 0xfff) != 0 {
            return 0;
        }
        let p = unsafe { crate::nt::MmMapIoSpaceEx(pa, 0x1000, crate::nt::PAGE_READWRITE) };
        if p.is_null() {
            return 0;
        }
        let v = unsafe { ptr::read_volatile(p.cast::<u64>().add(qidx)) };
        unsafe { crate::nt::MmUnmapIoSpace(p, 0x1000) };
        v
    }

    #[inline(never)]
    pub unsafe fn walk_va_to_pa(
        &self,
        ch_idx: usize,
        va: u64,
        bar1_pa: u64,
        bar1_size: u64,
    ) -> Option<(u64, u64)> {
        let va_i = self.channels[ch_idx].vaspace_idx;
        if va_i >= self.vaspaces.len() || !self.vaspaces[va_i].in_use {
            return None;
        }
        let host_pa = |pa: u64, ap: u64| -> Option<u64> {
            match ap {
                2 | 3 => Some(pa),
                1 if bar1_pa != 0 && pa < bar1_size => Some(bar1_pa + pa),
                _ => None,
            }
        };
        let pd2_pa = self.vaspaces[va_i].root_host_pa;
        if pd2_pa == 0 {
            return None;
        }
        let pd2_idx = ((va >> 38) & 0x1ff) as usize;
        let e2 = unsafe { Self::read_phys_u64(pd2_pa, pd2_idx) };
        let ap2 = (e2 >> 1) & 3;
        let pd1_pa = host_pa(entry_pa(e2, ap2), ap2)?;

        let pd1_idx = ((va >> 29) & 0x1ff) as usize;
        let e1 = unsafe { Self::read_phys_u64(pd1_pa, pd1_idx) };
        let ap1 = (e1 >> 1) & 3;
        let pd0_pa = host_pa(entry_pa(e1, ap1), ap1)?;

        let pd0_idx = ((va >> 21) & 0xff) as usize;
        let lo = unsafe { Self::read_phys_u64(pd0_pa, pd0_idx * 2) };
        let hi = unsafe { Self::read_phys_u64(pd0_pa, pd0_idx * 2 + 1) };
        if (lo & 1) != 0 {
            let ap = (lo >> 1) & 3;
            let pa = (pte_pa(lo, ap) & !0x1f_ffffu64) | (va & 0x1f_ffff);
            return Some((pa, ap));
        }
        let hi_ap = (hi >> 1) & 3;
        if hi_ap != 0 {
            if let Some(pt_pa) = host_pa(entry_pa(hi, hi_ap), hi_ap) {
                let pte_idx = ((va >> 12) & 0x1ff) as usize;
                let pte = unsafe { Self::read_phys_u64(pt_pa, pte_idx) };
                if (pte & 1) != 0 {
                    let ap = (pte >> 1) & 3;
                    let pa = pte_pa(pte, ap) | (va & 0xfff);
                    return Some((pa, ap));
                }
            }
        }
        let lo_ap = (lo >> 1) & 3;
        if lo_ap != 0 {
            if let Some(pt_pa) = host_pa(entry_pa(lo, lo_ap), lo_ap) {
                let pte_idx = ((va >> 16) & 0x1f) as usize;
                let pte = unsafe { Self::read_phys_u64(pt_pa, pte_idx) };
                if (pte & 1) != 0 {
                    let ap = (pte >> 1) & 3;
                    let pa = (pte_pa(pte, ap) & !0xffffu64) | (va & 0xffff);
                    return Some((pa, ap));
                }
            }
        }
        None
    }

    /// Logs the raw entries on the way to `va`: PD2/PD1, the dual PD0 entry, then the 4 KiB PTE.
    #[inline(never)]
    unsafe fn log_walk_raw(&self, ch_idx: usize, va: u64, bar1_pa: u64, bar1_size: u64) {
        let va_i = self.channels[ch_idx].vaspace_idx;
        if va_i >= self.vaspaces.len() {
            return;
        }
        let table = |e: u64| -> u64 {
            let ap = (e >> 1) & 3;
            match ap {
                2 | 3 => entry_pa(e, ap),
                1 if bar1_pa != 0 && entry_pa(e, ap) < bar1_size => bar1_pa + entry_pa(e, ap),
                _ => 0,
            }
        };
        let rd = |t: u64, i: u64| unsafe { Self::read_phys_u64(t, i as usize) };
        let e2 = rd(self.vaspaces[va_i].root_pd2_pa, (va >> 38) & 0x1ff);
        let e1 = rd(table(e2), (va >> 29) & 0x1ff);
        let pd0 = table(e1);
        let (lo, hi) = (
            rd(pd0, ((va >> 21) & 0xff) * 2),
            rd(pd0, ((va >> 21) & 0xff) * 2 + 1),
        );
        let pte = rd(table(hi), (va >> 12) & 0x1ff);
        klog::record(b"HgRaw0", va, e2, e1, 0);
        klog::record(b"HgRaw1", lo, hi, pte, 0);
    }

    /// Logs what a hung channel was given: its GP pointers, the page-table walk of the first GP entry and the
    /// first words of that pushbuffer (GA10x: also the MMU fault registers). PASSIVE_LEVEL.
    #[inline(never)]
    pub unsafe fn log_hang(
        &self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        bar1_pa: u64,
        bar1_size: u64,
    ) {
        let ch = &self.channels[ch_idx];
        if let Some(ref userd) = ch.userd_dma {
            let rd = |off: u64| unsafe {
                ptr::read_volatile(userd_base(ch.userd_io, userd.as_ptr() as *mut u8).add(off as usize).cast::<u32>())
            };
            klog::record(
                b"HgUserd",
                u64::from(rd(USERD_GP_GET)),
                u64::from(rd(USERD_GP_PUT)),
                u64::from(ch.gp_put),
                u64::from(ch.node_ordinal),
            );
        }
        let gp = ch.stall_gp0.load(Ordering::Acquire);
        let va = gp & 0x0000_00ff_ffff_fffc;
        if va == 0 {
            return;
        }
        let Some((pa, ap)) = (unsafe { self.walk_va_to_pa(ch_idx, va, bar1_pa, bar1_size) }) else {
            klog::record(b"HgWalk", va, u64::MAX, u64::MAX, 0);
            return;
        };
        klog::record(b"HgWalk", va, pa, ap, gp >> 42);
        let mut w = [0u32; 12];
        if ap >= 2 {
            let p = unsafe {
                crate::nt::MmMapIoSpaceEx(pa & !0xfffu64, 0x1000, crate::nt::PAGE_READWRITE)
            };
            if p.is_null() {
                return;
            }
            let base = unsafe { p.cast::<u8>().add((pa & 0xfff) as usize).cast::<u32>() };
            for (i, d) in w.iter_mut().enumerate() {
                if (pa & 0xfff) as usize + i * 4 < 0x1000 {
                    *d = unsafe { ptr::read_volatile(base.add(i)) };
                }
            }
            unsafe { crate::nt::MmUnmapIoSpace(p, 0x1000) };
        } else if ap == 0 && is_ampere() {
            // Video memory through the BAR0 window (`NV_PBUS_BAR0_WINDOW`, 64 KiB steps, at 0x70_0000).
            let old = bar0.read32(0x1700);
            bar0.write32(0x1700, (pa >> 16) as u32);
            let _ = bar0.read32(0x1700);
            for (i, d) in w.iter_mut().enumerate() {
                *d = bar0.read32(0x0070_0000 + (pa & 0xffff) as u32 + i as u32 * 4);
            }
            bar0.write32(0x1700, old);
        }
        // A copy pushbuffer that starts with SET_SEMAPHORE_A/B (method 0x240): walk its target too.
        if w[0] & 0x1fff_1fff == 0x0003_0090 {
            unsafe {
                self.log_walk_raw(
                    ch_idx,
                    (u64::from(w[1]) << 32) | u64::from(w[2]),
                    bar1_pa,
                    bar1_size,
                )
            };
        }
        if is_ampere() {
            log_fifo_state(bar0);
            // `NV_VIRTUAL_FUNCTION_PRIV_MMU_FAULT_{ADDR,INST,INFO,STATUS}` (read only).
            let mut f = [0u32; 6];
            for (i, d) in f.iter_mut().enumerate() {
                *d = bar0.read32(0x00b8_3080 + i as u32 * 4);
            }
            klog::record(
                b"HgFlt0",
                u64::from(f[0]),
                u64::from(f[1]),
                u64::from(f[2]),
                u64::from(f[3]),
            );
            klog::record(b"HgFlt1", u64::from(f[4]), u64::from(f[5]), 0, 0);
            // Fault buffers 0 (non-replayable) and 1 (replayable): GET, PUT.
            klog::record(
                b"HgFbuf",
                u64::from(bar0.read32(0x00b8_3008)),
                u64::from(bar0.read32(0x00b8_300c)),
                u64::from(bar0.read32(0x00b8_3028)),
                u64::from(bar0.read32(0x00b8_302c)),
            );
        }
        for (k, c) in w.chunks(4).enumerate() {
            let tag: &[u8] = [b"HgPb0", b"HgPb1", b"HgPb2"][k];
            klog::record(
                tag,
                u64::from(c[0]),
                u64::from(c[1]),
                u64::from(c[2]),
                u64::from(c[3]),
            );
        }
    }

    /// Reads up to 256 pre-encoded 64-bit Blackwell GPFIFO entries from GPU VA `gp_va`
    /// into `self.d3d_gp_scratch`. Must be called at PASSIVE_LEVEL.
    #[inline(never)]
    pub unsafe fn read_d3d_gpfifo(
        &mut self,
        ch_idx: usize,
        gp_va: u64,
        count: u32,
        bar1_pa: u64,
        bar1_size: u64,
    ) -> usize {
        if gp_va == 0 || count == 0 {
            return 0;
        }
        let max_n = (count as usize).min(self.d3d_gp_scratch.len());
        let mut out_n = 0usize;
        let mut cur_va_page = u64::MAX;
        let mut cur_map: *mut u8 = ptr::null_mut();

        let mut i = 0usize;
        while i < max_n {
            let va = gp_va.wrapping_add((i as u64) * 8);
            let va_page = va & !0xfffu64;
            if va_page != cur_va_page {
                if !cur_map.is_null() {
                    unsafe { crate::nt::MmUnmapIoSpace(cur_map.cast(), 0x1000) };
                    cur_map = ptr::null_mut();
                }
                cur_va_page = va_page;
                if let Some((pa, ap)) =
                    unsafe { self.walk_va_to_pa(ch_idx, va_page, bar1_pa, bar1_size) }
                {
                    let hpa = match ap {
                        2 | 3 => pa & !0xfffu64,
                        0 | 1 if bar1_pa != 0 && pa < bar1_size => (bar1_pa + pa) & !0xfffu64,
                        _ => 0,
                    };
                    if hpa != 0 {
                        cur_map = unsafe {
                            crate::nt::MmMapIoSpaceEx(hpa, 0x1000, crate::nt::PAGE_READWRITE)
                                .cast::<u8>()
                        };
                    }
                }
            }
            if !cur_map.is_null() {
                let qidx = ((va & 0xfff) as usize) / 8;
                let entry = unsafe { ptr::read_volatile(cur_map.cast::<u64>().add(qidx)) };
                if entry != 0 {
                    self.d3d_gp_scratch[out_n] = entry;
                    out_n += 1;
                }
            }
            i += 1;
        }
        if !cur_map.is_null() {
            unsafe { crate::nt::MmUnmapIoSpace(cur_map.cast(), 0x1000) };
        }
        out_n
    }

    /// Reads D3D12 GPFIFO entries from GPU memory and submits them in-order to the channel.
    /// Must be called at PASSIVE_LEVEL.
    #[inline(never)]
    /// Diagnostic: host PA of the semaphore a node-2 D3D submission releases (0 = none pending).
    pub fn take_d3d_sem_check() -> u64 {
        D3D_SEM_CHECK.swap(0, Ordering::AcqRel)
    }

    pub unsafe fn submit_d3d_async(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        gp_va: u64,
        gp_count: u32,
        sub_gp_va: u64,
        sub_gp_count: u32,
        extra_gp: u64,
        fence_id: u32,
        engine_ordinal: u32,
        bar1_pa: u64,
        bar1_size: u64,
    ) -> bool {
        let mut sub_entries = [0u64; 8];
        let mut sub_n = 0usize;
        if sub_gp_count > 0 && sub_gp_va != 0 && self.channels[ch_idx].siblings[0].ready {
            let rn = unsafe {
                self.read_d3d_gpfifo(ch_idx, sub_gp_va, sub_gp_count.min(8), bar1_pa, bar1_size)
            };
            let mut k = 0usize;
            while k < rn && k < 8 {
                sub_entries[k] = self.d3d_gp_scratch[k];
                k += 1;
            }
            sub_n = k;
        }
        let mut n = unsafe { self.read_d3d_gpfifo(ch_idx, gp_va, gp_count, bar1_pa, bar1_size) };
        // `D3dNoGp`: part of the GPFIFO list could not be read, so that work is lost (context, fence, list VA,
        // wanted << 32 | read).
        if (n as u32) < gp_count {
            let want = u64::from(gp_count) << 32 | n as u64;
            klog::record(b"D3dNoGp", u64::from(self.channels[ch_idx].context_handle), u64::from(fence_id), gp_va, want);
        }
        // GA10x copy/compute queues: the submission's epilogue entry (fence releases) runs after the main list.
        if extra_gp != 0 && n > 0 && n < self.d3d_gp_scratch.len() {
            self.d3d_gp_scratch[n] = extra_gp;
            n += 1;
        }
        {
            // `D3dRd`: node << 32 | fence, GPFIFO VA, count << 32 | entries read, PA/aperture of the VA page.
            static D3DRD_LOGGED: AtomicU32 = AtomicU32::new(0);
            if D3DRD_LOGGED.fetch_add(1, Ordering::Relaxed) < 64 {
                let pa = unsafe { self.walk_va_to_pa(ch_idx, gp_va & !0xfff, bar1_pa, bar1_size) }
                    .map(|(pa, ap)| pa | u64::from(ap) << 60)
                    .unwrap_or(u64::MAX);
                klog::record(
                    b"D3dRd",
                    u64::from(self.channels[ch_idx].node_ordinal) << 32 | u64::from(fence_id),
                    gp_va,
                    u64::from(gp_count) << 32 | n as u64,
                    pa,
                );
                // `D3dPb` (node 2 = D3D12 copy queue): first 32 dwords of each pushbuffer segment
                // (entry decoded as VA[31:2] | VA[39:32] << 32, length dwords at bit 42).
                if self.channels[ch_idx].node_ordinal == 2 {
                    for k in 0..n.min(4) {
                        let e = self.d3d_gp_scratch[k];
                        let va = (e & 0xffff_fffc) | ((e >> 32) & 0xff) << 32;
                        let len_dw = (e >> 42) & 0x1f_ffff;
                        klog::record(b"D3dGp", e, va, len_dw, k as u64);
                        let Some((pa, ap)) =
                            (unsafe { self.walk_va_to_pa(ch_idx, va & !0xfff, bar1_pa, bar1_size) })
                        else {
                            continue;
                        };
                        let hpa = match ap {
                            2 | 3 => pa & !0xfff,
                            0 | 1 if bar1_pa != 0 && pa < bar1_size => (bar1_pa + pa) & !0xfff,
                            _ => 0,
                        };
                        if hpa == 0 || (va & 0xfff) + 128 > 0x1000 {
                            continue;
                        }
                        let m = unsafe { crate::nt::MmMapIoSpaceEx(hpa, 0x1000, crate::nt::PAGE_READWRITE) }
                            .cast::<u8>();
                        if m.is_null() {
                            continue;
                        }
                        let q = unsafe { m.add((va & 0xfff) as usize) }.cast::<u64>();
                        for r in 0..4usize {
                            let rd = |i: usize| unsafe { ptr::read_volatile(q.add(r * 4 + i)) };
                            klog::record(b"D3dPb", rd(0), rd(1), rd(2), rd(3));
                        }
                        // First CE semaphore release (0x20048090 = 4 x SET_SEMAPHORE_A.. on subch 4):
                        // remember its host PA so the poller can check the GPU wrote it (`D3dSemV`).
                        let dw = q.cast::<u32>();
                        let mut i = 0usize;
                        while i + 3 < len_dw.min(32) as usize {
                            if unsafe { ptr::read_volatile(dw.add(i)) } == 0x2004_8090 {
                                let sva = u64::from(unsafe { ptr::read_volatile(dw.add(i + 1)) }) << 32
                                    | u64::from(unsafe { ptr::read_volatile(dw.add(i + 2)) });
                                let want = unsafe { ptr::read_volatile(dw.add(i + 3)) };
                                let w = unsafe { self.walk_va_to_pa(ch_idx, sva & !0xfff, bar1_pa, bar1_size) };
                                let spa = match w {
                                    Some((pa, 2 | 3)) => (pa & !0xfff) | (sva & 0xfff),
                                    Some((pa, 0 | 1)) if bar1_pa != 0 && pa < bar1_size => {
                                        ((bar1_pa + pa) & !0xfff) | (sva & 0xfff)
                                    }
                                    _ => 0,
                                };
                                klog::record(
                                    b"D3dSem",
                                    sva,
                                    w.map(|(pa, ap)| pa | u64::from(ap) << 60).unwrap_or(u64::MAX),
                                    u64::from(want),
                                    spa,
                                );
                                D3D_SEM_CHECK.store(spa, Ordering::Release);
                                break;
                            }
                            i += 1;
                        }
                        unsafe { crate::nt::MmUnmapIoSpace(m.cast(), 0x1000) };
                    }
                }
            }
        }
        if (((self.channels[ch_idx].node_ordinal == 3 || self.channels[ch_idx].node_ordinal == 4) && n >= 1)
            || (self.channels[ch_idx].node_ordinal == 0 && n >= 4))
            && n < 255
        {
            if let Some(ref mut fpb) = self.channels[ch_idx].fence_pb_dma {
                let slot_off = 63usize * 64;
                let pb = unsafe { fpb.as_mut_ptr().add(slot_off).cast::<u32>() };
                // Compute (subch 1) SET_SHADER_LOCAL_MEMORY_NON_THROTTLED; 3D (subch 0) local memory.
                const PRO: [u32; 8] = [0x2003_20b9, 0, 0x0040_0000, 170, 0x2003_01e6, 0, 0x1000_0000, 0x0000_0200];
                for (i, w) in PRO.iter().enumerate() {
                    unsafe { core::ptr::write_volatile(pb.add(i), *w) };
                }
                let pb_va = self.channels[ch_idx].fence_pb_va + (slot_off as u64);
                // Node 4 (D3D12 compute queue) has no 3D on subch 0: only the compute part.
                let pro_len = if self.channels[ch_idx].node_ordinal == 4 { 16 } else { 32 };
                if let Ok(gp_fix) =
                    GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, pro_len, false)
                {
                    // Node 0: after the UMD's 3 state entries. Copy/compute queues: first (their last entry is the epilogue).
                    let ins = if n >= 4 && self.channels[ch_idx].node_ordinal == 0 { 3 } else { 0 };
                    let mut idx = n;
                    while idx > ins {
                        self.d3d_gp_scratch[idx] = self.d3d_gp_scratch[idx - 1];
                        idx -= 1;
                    }
                    self.d3d_gp_scratch[ins] = gp_fix.0;
                    n += 1;
                }
            }
        }
        if n > 0 || sub_n > 0 {
            flush_tlb_gb202(bar0);
        }
        let in_flight = self.channels[ch_idx]
            .submitted_fence
            .load(Ordering::Acquire)
            > self.channels[ch_idx].notified_fence.load(Ordering::Acquire);
        if n == 0 && sub_n == 0 && !in_flight {
            return true;
        }
        if sub_n > 0 && self.channels[ch_idx].siblings[0].ready {
            self.channels[ch_idx].siblings[0]
                .submitted_fence
                .store(fence_id, Ordering::Release);
            unsafe {
                self.ring_sibling_slice(bar0, ch_idx, 0, &sub_entries[..sub_n], fence_id);
            }
        }
        let ptr = self.d3d_gp_scratch.as_ptr();
        let entries = unsafe { core::slice::from_raw_parts(ptr, n) };
        unsafe { self.submit_async_ex(bar0, ch_idx, entries, fence_id, engine_ordinal, 0, false) }
    }

    /// Tears down all live channels & VASpaces and frees the `HwExecManager` pool block.
    #[inline(never)]
    pub unsafe fn teardown_and_free(
        ptr: *mut Self,
        mut gsp: Option<&mut GspRuntimeSession>,
        bar0: &mut MappedBar0,
    ) {
        if ptr.is_null() {
            return;
        }
        {
            let mgr = unsafe { &mut *ptr };
            for i in 0..MAX_HW_CHANNELS {
                if mgr.channels[i].in_use {
                    let h = mgr.channels[i].context_handle;
                    unsafe { mgr.destroy_channel(gsp.as_deref_mut(), bar0, h) };
                }
            }
            for i in 0..MAX_HW_VASPACES {
                if mgr.vaspaces[i].in_use {
                    if let Some(g) = gsp.as_deref_mut() {
                        if g.ready && mgr.vaspaces[i].gsp_vaspace_handle != 0 {
                            let _ = g.forward_rm_free_live(
                                bar0,
                                g.static_info.internal_client,
                                g.static_info.internal_device,
                                mgr.vaspaces[i].gsp_vaspace_handle,
                            );
                        }
                    }
                    mgr.vaspaces[i].pd4_dma.take();
                    mgr.vaspaces[i].pd3_dma.take();
                    mgr.vaspaces[i].kmd_pd1_dma.take();
                    mgr.vaspaces[i].kmd_pd0_dma.take();
                    mgr.vaspaces[i].kmd_pt_dma.take();
                    for pt in &mut mgr.vaspaces[i].kmd_gr_pts {
                        pt.take();
                    }
                    mgr.vaspaces[i].in_use = false;
                }
            }
            for b in &mut mgr.gr_global.bufs {
                b.take();
            }
            mgr.gr_global.queried = false;
            mgr.gr_global.initialized = false;
            mgr.gr_global.golden_tried = false;
            mgr.gr_global.golden_done = false;
        }
        unsafe { ExFreePoolWithTag(ptr.cast(), NVWIN_POOL_TAG) };
    }
}
