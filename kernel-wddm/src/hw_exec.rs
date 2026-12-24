//! Live RTX 5090 (`GB202` / R620) hardware execution engine:
//! - Per-process Blackwell `GMMU_FMT_VERSION_3` 6-level wrapper (`PD4 -> PD3 -> WDDM PD2`)
//!   with a private 512 MiB window at `0x0000_00ff_e000_0000` (`PD2[3] -> PD1[511] -> PD0[0..256]`).
//! - Live GSP-RM `FERMI_VASPACE_A` (`0x90f1`, externally owned) + `NV0080_CTRL_CMD_DMA_SET_PAGE_DIRECTORY` (`0x0080_1813`).
//! - Per-context live GSP-RM `KEPLER_CHANNEL_GROUP_A` (`0xa06c`) + `BLACKWELL_CHANNEL_GPFIFO_B` (`0xca6f`)
//!   + `BLACKWELL_COMPUTE_B` (`0xcec0`) / `BLACKWELL_B` (`0xce97`) / `BLACKWELL_DMA_COPY_B` (`0xcab5`).
//! - Hardware GPFIFO ring submission + 64-bit WFI semaphore release + BAR0 `0x00BB_0090` doorbell.
//!
//! Allocated exclusively in NonPagedPool to maintain `largest_stack <= 1024` and `simd_instructions == 0`.

pub mod indices;
pub mod primary;
mod private;
#[cfg(test)]
#[path = "../../tests/miniport/progress.rs"]
mod progress_tests;
mod release;
pub(crate) mod spare;

use crate::dma::{DmaAllocation, DEFAULT_DMA_MAX_PHYS};
use crate::gsp_session::{AllocReceipt, GspRuntimeSession};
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
use nv_win_core::gpu::channel_errors::{ChannelErrors, Fault};
use nv_win_core::gpu::gsp_rpc::GspStaticConfigInfo;
use nv_win_core::gpu::MmioAccess;
use nv_win_core::mmu::{encode_dual_pde0_v3, encode_pde_v3, Aperture, K4, V3_PDE_INVALID};
use nv_win_core::own_memory::OwnMemory;
use nv_win_core::paging::completion::Directories;
use nv_win_core::scheduler::publication::{Cache, Source};
use nv_win_core::wddm_state::{
    descriptor_route, gp_completion_offset, gp_fits, gp_progress, gp_slot_retired, gp_sync_offset,
    gr_page_entry, gr_vram_page_entry, kernel_channel_flags, split_gp_prefix, user_channel_flags,
    GpRoute, GpSync, GrBacking, GrBufferSpec, GrObjects, GrPartners, GrPromotion, GrRole,
    CTRL_INTERNAL_GR_CTXSW_ZCULL_BIND, GP_CHANNELS, GP_LANES, GP_PRODUCER, GP_RECORDS,
    GR_GLOBAL_COUNT,
};
use private::Span;

/// One for each program.
pub const MAX_HW_VASPACES: usize = 128;
const _: () = assert!(MAX_HW_VASPACES <= Directories::BITS as usize);
/// Channels of all address spaces together. ffmpeg opens every Vulkan queue
/// of the board, 60 channels in one program. A CUDA program has six.
pub const MAX_HW_CHANNELS: usize = 6 * MAX_HW_VASPACES;
/// Channels of one address space: each has its own place in the private GPU
/// address windows below.
pub const MAX_VA_CHANNELS: usize = 64;
pub const SLOT_RECORD_BYTES: usize = 24;
pub const VA_RECORD_BYTES: usize = 8;
/// Largest reply of `HwExecManager::slot_report`.
pub const SLOT_REPORT_MAX: usize =
    16 + MAX_HW_CHANNELS * SLOT_RECORD_BYTES + MAX_HW_VASPACES * VA_RECORD_BYTES;

/// Private 512 MiB KMD GPU VA window inside 40-bit GPFIFO segment (`PD2[3] -> PD1[511] -> PD0[0..256]`):
/// - `0x0000_00ff_e000_0000..0x0000_00ff_e400_0000` (64 MiB): GPU-global GR context buffers
/// - `0x0000_00ff_e400_0000..0x0000_00ff_f400_0000` (256 MiB): 64 x 4 MiB fixed per-channel `MAIN` + `PATCH`
/// - `0x0000_00ff_f400_0000..0x0000_00ff_f800_0000` (64 MiB): 512 pooled 128 KiB auxiliary channel ranges
/// - `0x0000_00ff_f800_0000..0x0000_00ff_f900_0000` (16 MiB): 64 x 256 KiB primary GP slots
/// - `0x0000_00ff_f900_0000..0x0000_00ff_f901_0000` (64 KiB): dedicated per-VASpace UMD provider scratch (`+0xD90`)
/// - `0x0000_00ff_f920_0000..0x0000_00ff_ff80_0000` (102 MiB): per-channel GR ZCull context-switch images
/// - `0x0000_00ff_ff80_0000..0x0000_0100_0000_0000` (8 MiB): 64 x 128 KiB private fence and semaphore slots
pub const KMD_VA_BASE: u64 = 0x0000_00ff_ff80_0000;
const KMD_WINDOW_END: u64 = 0x0000_0100_0000_0000;
pub const KMD_GR_VA_BASE: u64 = 0x0000_00ff_e000_0000;
const KMD_CH_GR_VA_BASE: u64 = 0x0000_00ff_e400_0000;
const KMD_CH_GR_STRIDE: u64 = 0x0040_0000; // 4 MiB per channel (>= 0x377000 + 0x9000)
const KMD_SIB_VA_BASE: u64 = 0x0000_00ff_f400_0000;
const KMD_SIB_SLOT_STRIDE: u64 = 0x0002_0000;
const KMD_PRIM_GP_VA_BASE: u64 = 0x0000_00ff_f800_0000;
pub const KMD_UMD_PROVIDER_VA_BASE: u64 = nv_win_core::mmu::RAY_TRACING_PAGE;
const KMD_UMD_PROVIDER_BYTES: usize = 0x1_0000;
/// Per-channel ZCull context-switch images. The stride follows the image
/// size reported by the firmware (`zcull_slot`). These are context pages
/// like `MAIN` and `PATCH`, so `Span` gives them the context encoding.
const KMD_ZCULL_VA_BASE: u64 = 0x0000_00ff_f920_0000;
const KMD_ZCULL_VA_END: u64 = KMD_VA_BASE;
const _: () = assert!(
    KMD_ZCULL_VA_BASE >= KMD_UMD_PROVIDER_VA_BASE + KMD_UMD_PROVIDER_BYTES as u64
        && KMD_ZCULL_VA_BASE & 0x1f_ffff == 0
        && KMD_ZCULL_VA_END > KMD_ZCULL_VA_BASE
);
/// The places in the video memory that the driver keeps for itself (`Division`): first the directories and tables of BAR1, then
/// `rest` for the buffers of the graphics engine and the images of contexts. The self-test of BAR1 may write over the first
/// two pages of `rest`, before any channel exists.
pub struct OwnPlaces {
    pub tables: u64,
    pub rest: u64,
    pub end: u64,
}

impl OwnPlaces {
    pub fn of(info: &GspStaticConfigInfo, bar1_bytes: u64) -> Self {
        let own = info.division();
        // Not known: the place on a board with 32 GiB.
        let (tables, end) = match own.own {
            0 => (30 << 30, info.fb_length),
            tables => (tables, own.firmware),
        };
        let bytes = crate::bar1::Bar1::table_bytes(tables, bar1_bytes).unwrap_or(0);
        let rest = (tables + bytes).next_multiple_of(1 << 16);
        Self { tables, rest, end }
    }
}
// These helpers take a checked channel index. Use the allocation
// geometry again when publishing the channel's tracking address.
fn primary_gp_base(slot: usize) -> u64 {
    KMD_PRIM_GP_VA_BASE + (slot * GPFIFO_RING_BYTES) as u64
}
fn private_pb_base(slot: usize) -> u64 {
    KMD_VA_BASE + (slot as u64) * 0x2_0000
}

const GR0_SIBLING_COUNT: usize = GP_PRODUCER + 1;
const AUX_VA_COUNT: usize =
    ((KMD_PRIM_GP_VA_BASE - KMD_SIB_VA_BASE) / KMD_SIB_SLOT_STRIDE) as usize;
const _: () = assert!(AUX_VA_COUNT == 512 && KMD_SIB_SLOT_STRIDE >= 0x19000);
const SIB_GPFIFO_RING_BYTES: usize = 0x8000; // 32 KiB = 4,096 GPFIFO entries per sibling
const SIB_GPFIFO_ENTRIES: u32 = (SIB_GPFIFO_RING_BYTES / 8) as u32;
const fn sibling_capacity(index: usize) -> u32 {
    if index == GP_PRODUCER {
        0x400
    } else {
        SIB_GPFIFO_ENTRIES
    }
}
const KMD_GR_PD0_START: usize = 0;
const KMD_GR_PT_SLOTS: usize = 256;
pub(crate) const KMD_PD2_INDEX: usize = (KMD_GR_VA_BASE >> 38) as usize;
const _: () = assert!(KMD_PD2_INDEX as u64 == nv_win_core::mmu::DRIVER_WINDOW.start >> 38);
const KMD_PD1_INDEX: usize = 511;

/// `NV_LITTER_NUM_SUBCTX` on Blackwell `GB202`: 64 x 4 KiB per-VEID subcontext headers appended to `MAIN`.
const GB202_SUBCTX_HEADER_BYTES: usize = 64 * 0x1000;

/// Per-channel GPFIFO ring size: `256 KiB` (`32,768` x `8 B` entries = `64` x `4 KiB` pages).
const GPFIFO_RING_BYTES: usize = 0x4_0000;
pub(crate) const GPFIFO_ENTRIES: u32 = (GPFIFO_RING_BYTES / 8) as u32;
const GPFIFO_MASK: u32 = GPFIFO_ENTRIES - 1;

/// RM class IDs verified against `NVIDIA/open-gpu-kernel-modules` `621.73.03` for `GB202` (RTX 5090).
const CLASS_FERMI_VASPACE_A: u32 = 0x90f1;
const CLASS_KEPLER_CHANNEL_GROUP_A: u32 = 0xa06c;

/// `Trial\Timeslice` at device start; 0 when absent.
pub static TIMESLICE_TRIAL: AtomicU32 = AtomicU32::new(0);
/// `Trial\Hang` at device start; 1 admits `IOCTL_NV_ADMIN_FORCE_HANG`.
pub static HANG_TRIAL: AtomicU32 = AtomicU32::new(0);
/// Fault injection: scheduler node + 1 whose next submission is withheld
/// from the GPU; 0 when not armed. Set by `IOCTL_NV_ADMIN_FORCE_HANG`.
pub static HANG_ARMED: AtomicU32 = AtomicU32::new(0);

/// Fault injection: process id whose next `DxgkDdiSetRootPageTable` is
/// dropped; 0 when not armed. Set by `IOCTL_NV_ADMIN_FORCE_NO_ROOT`.
pub static ROOT_DROP_ARMED: AtomicU32 = AtomicU32::new(0);

/// Fault injection for work that is accepted and cannot be dispatched.
/// True when this root bind of process `pid` must be dropped: the context
/// gets no channel and is not marked, so its first submission is accepted
/// and the deferred dispatch finds no channel for it.
#[inline(never)]
pub fn trial_drop_root(pid: u32) -> bool {
    pid != 0
        && ROOT_DROP_ARMED
            .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
}

/// Fault injection for the timeout reset. True when the doorbell of this
/// channel must not be rung: the channel was muted before, or a forced
/// hang is armed for its node and this submission consumes it. The work
/// stays in the GPFIFO with GP_PUT ahead of GP_GET, as a channel that the
/// GPU never fetches. klog `TrialHang` (node, channel, GP_PUT).
#[inline(never)]
fn trial_mute(muted: &AtomicU32, node: u32, channel: u32, put: u32) -> bool {
    if muted.load(Ordering::Relaxed) != 0 {
        return true;
    }
    if HANG_ARMED
        .compare_exchange(node + 1, 0, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return false;
    }
    muted.store(1, Ordering::Relaxed);
    klog::record(
        b"TrialHang",
        u64::from(node),
        u64::from(channel),
        u64::from(put),
        0,
    );
    true
}
const CLASS_BLACKWELL_CHANNEL_GPFIFO_B: u32 = 0xca6f;
const CLASS_BLACKWELL_COMPUTE_B: u32 = 0xcec0;
const CLASS_BLACKWELL_B: u32 = 0xce97;
const CLASS_BLACKWELL_DMA_COPY_B: u32 = 0xcab5;
const CLASS_BLACKWELL_INLINE_TO_MEMORY: u32 = 0xcd40;
const CLASS_FERMI_TWOD_A: u32 = 0x902d;
const CTRL_GPU_GET_CONSTRUCTED_FALCON_INFO: u32 = 0x2080_01b0;
/// Count and 64 rows of five words.
const FALCON_INFO_BYTES: usize = 4 + 0x40 * 0x14;

/// RM control commands verified against `621.73.03` / `620.85.02`.
const CTRL_DMA_SET_PAGE_DIRECTORY: u32 = 0x0080_1813;
const CTRL_STATIC_KGR_GET_CTX_BUFS: u32 = 0x2080_0a32;
const CTRL_GPU_PROMOTE_CTX: u32 = 0x2080_012b;
/// `NV2080_CTRL_CMD_GR_CTXSW_PREEMPTION_BIND` (0x70 B) as 621.47 passes it on to GSP-RM (`1403cfe80`).
const CTRL_INTERNAL_GR_CTXSW_PREEMPTION_BIND: u32 = 0x2080_0a09;
const CTRL_GPU_EVICT_CTX: u32 = 0x2080_012c;
const CTRL_CHAN_STOP_CHANNEL: u32 = 0xa06f_0112;
/// `HwChannel::stopping`: nobody wants the channel to stop; GSP-RM has been asked, once; it is off its engine for good.
pub const STOP_NONE: u32 = 0;
pub const STOP_ASKED: u32 = 1;
pub const STOP_DONE: u32 = 2;
const CTRL_CHAN_GET_WORK_SUBMIT_TOKEN: u32 = 0xc36f_0108;

/// Blackwell `GB202` PF VREG MMU TLB invalidate & L2 sysmem invalidate BAR0 offsets (`gb100/dev_vm.h`).
const BAR0_UFLUSH_FB_FLUSH: u32 = 0x0007_0000;
const BAR0_MMU_INVALIDATE: u32 = 0x00b8_30b0;
const BAR0_L2_SYSMEM_INVALIDATE: u32 = 0x00b8_0f10;
const BAR0_L2_SYSMEM_INVALIDATE_COMPLETED: u32 = 0x00b8_0f14;

// ---- Bring-up diagnostic: FIFO device info (runlist / channel RAM register bases) ----
// Source of the layout: NVIDIA open-gpu-kernel-modules ctrl2080fifo.h
// (NV2080_CTRL_CMD_FIFO_GET_DEVICE_INFO_TABLE) and engine_info.h (ENGINE_INFO_TYPE order).
const DIAG_FIFO_SLOTS: usize = 32;
static DIAG_FIFO_DONE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static DIAG_FIFO_BUF_BUSY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static mut DIAG_FIFO_BUF: [u8; 12 + 32 * 108] = [0; 12 + 32 * 108];
const DIAG_ZERO: AtomicU32 = AtomicU32::new(0);
const DIAG_NONE: AtomicU32 = AtomicU32::new(u32::MAX);
static DIAG_RL_ID: [AtomicU32; DIAG_FIFO_SLOTS] = [DIAG_NONE; DIAG_FIFO_SLOTS];
static DIAG_RL_BASE: [AtomicU32; DIAG_FIFO_SLOTS] = [DIAG_ZERO; DIAG_FIFO_SLOTS];
static DIAG_CHRAM_A: [AtomicU32; DIAG_FIFO_SLOTS] = [DIAG_ZERO; DIAG_FIFO_SLOTS];
static DIAG_CHRAM_B: [AtomicU32; DIAG_FIFO_SLOTS] = [DIAG_ZERO; DIAG_FIFO_SLOTS];

/// Ask GSP-RM once for the FIFO device info table, log it, and remember the
/// register bases per runlist so the stall logger can read channel state.
#[inline(never)]
pub fn diag_fifo_table(gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0) {
    if DIAG_FIFO_DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    if DIAG_FIFO_BUF_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let client = gsp.static_info.internal_client;
    let subdevice = gsp.internal_subdevice;
    // The number of engineData words differs between RM branches. Try each.
    for words in [18usize, 17, 16] {
        let entry = (words + 5) * 4 + 16;
        let total = 12 + 32 * entry;
        let buf = unsafe {
            core::slice::from_raw_parts_mut(
                core::ptr::addr_of_mut!(DIAG_FIFO_BUF).cast::<u8>(),
                total,
            )
        };
        buf.fill(0);
        let result = gsp.forward_rm_control_obj_live(bar0, client, subdevice, 0x2080_1112, buf);
        let status = match result {
            Ok(s) => s.0,
            Err(e) => 0x8000_0000 | e.0,
        };
        let rd =
            |off: usize| u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
        let count = rd(4).min(32) as usize;
        klog::record(
            b"FifoT",
            words as u64,
            u64::from(status),
            count as u64,
            u64::from(buf[8]),
        );
        if status != 0 {
            continue;
        }
        let mut i = 0usize;
        while i < count {
            let e = 12 + i * entry;
            let w = |k: usize| rd(e + k * 4);
            klog::record(
                b"FifoE",
                u64::from(w(2)) | (u64::from(w(3)) << 16) | ((i as u64) << 24),
                u64::from(w(11)),
                u64::from(w(14)),
                u64::from(w(15)),
            );
            if i < DIAG_FIFO_SLOTS {
                DIAG_RL_BASE[i].store(w(11), Ordering::Release);
                DIAG_CHRAM_A[i].store(w(14), Ordering::Release);
                DIAG_CHRAM_B[i].store(w(15), Ordering::Release);
                DIAG_RL_ID[i].store(w(3), Ordering::Release);
            }
            // Full raw row for graphics (RM_ENGINE_TYPE_GR0 = 1).
            if w(2) == 1 {
                let mut k = 0usize;
                while k < words + 5 {
                    let g = |j: usize| {
                        if k + j < words + 5 {
                            u64::from(w(k + j))
                        } else {
                            0
                        }
                    };
                    klog::record(b"FifoG", g(0), g(1), g(2), g(3));
                    k += 4;
                }
            }
            i += 1;
        }
        break;
    }
    DIAG_FIFO_BUF_BUSY.store(false, Ordering::Release);
}

/// Bring-up diagnostic: one CHRAM read for the channel named by `token`.
pub fn diag_chram_point(bar0: &mut impl MmioAccess, token: u32, stage: u32, extra: u32) {
    let runlist = (token >> 16) & 0x7f;
    let chid = token & 0xfff;
    let mut i = 0usize;
    while i < DIAG_FIFO_SLOTS {
        if DIAG_RL_ID[i].load(Ordering::Acquire) == runlist {
            let ca = DIAG_CHRAM_A[i].load(Ordering::Acquire);
            if ca >= 0x1000 && ca < 0x0100_0000 && ca & 3 == 0 {
                klog::record(
                    b"HwChP",
                    u64::from(bar0.read32(ca + chid * 4)),
                    u64::from(stage),
                    u64::from(token),
                    u64::from(extra),
                );
            }
            return;
        }
        i += 1;
    }
}

/// Bring-up diagnostic: dump the non-zero rows of the first `words` 32-bit
/// words of a channel instance block (RAMFC lives at offset 0).
///
/// # Safety
/// `inst` must point to at least `words * 4` readable bytes.
pub unsafe fn diag_ramfc(inst: *const u8, words: usize, stage: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let p = inst.cast::<u32>();
    let mut row = 0usize;
    while row * 4 + 3 < words {
        let w = unsafe {
            [
                ptr::read_volatile(p.add(row * 4)),
                ptr::read_volatile(p.add(row * 4 + 1)),
                ptr::read_volatile(p.add(row * 4 + 2)),
                ptr::read_volatile(p.add(row * 4 + 3)),
            ]
        };
        if w != [0, 0, 0, 0] {
            let off = row * 16;
            let tag = [
                b'F',
                b'c',
                stage,
                b'_',
                HEX[(off >> 8) & 0xf],
                HEX[(off >> 4) & 0xf],
                HEX[off & 0xf],
            ];
            klog::record(
                &tag,
                u64::from(w[0]),
                u64::from(w[1]),
                u64::from(w[2]),
                u64::from(w[3]),
            );
        }
        row += 1;
    }
}

/// Stall-time dump for one channel, by its work submit token.
/// NV_CHRAM_CHANNEL bits (gb202 dev_runlist.h): 1 ENABLE, 2 NEXT, 3 BUSY, 4 PBDMA_FAULTED,
/// 5 ENG_FAULTED, 6 ON_PBDMA, 7 ON_ENG, 8 PENDING, 9 CTX_RELOAD, 10 PBDMA_BUSY, 11 ENG_BUSY,
/// 12 ACQUIRE_FAIL. NV_RUNLIST_PREEMPT is at runlist base + 0x014.
#[inline(never)]
pub fn diag_fifo_stall(bar0: &mut impl MmioAccess, token: u32) {
    let runlist = (token >> 16) & 0x7f;
    let chid = token & 0xfff;
    let plausible = |v: u32| v >= 0x1000 && v < 0x0100_0000 && v & 3 == 0;
    let mut i = 0usize;
    while i < DIAG_FIFO_SLOTS {
        if DIAG_RL_ID[i].load(Ordering::Acquire) == runlist {
            let rl = DIAG_RL_BASE[i].load(Ordering::Acquire);
            let ca = DIAG_CHRAM_A[i].load(Ordering::Acquire);
            let cb = DIAG_CHRAM_B[i].load(Ordering::Acquire);
            let va = if plausible(ca) {
                bar0.read32(ca + chid * 4)
            } else {
                0xdead_0000
            };
            let vb = if plausible(cb) {
                bar0.read32(cb + chid * 4)
            } else {
                0xdead_0000
            };
            klog::record(
                b"HwChram",
                u64::from(va),
                u64::from(vb),
                u64::from(ca),
                u64::from(cb),
            );
            if plausible(rl) {
                let mut off = 0u32;
                while off < 0x40 {
                    klog::record(
                        b"HwRl",
                        u64::from(bar0.read32(rl + off)),
                        u64::from(bar0.read32(rl + off + 4)),
                        u64::from(bar0.read32(rl + off + 8)),
                        u64::from(bar0.read32(rl + off + 12)),
                    );
                    off += 0x10;
                }
                klog::record(
                    b"HwRlI",
                    u64::from(bar0.read32(rl + 0x100)),
                    u64::from(bar0.read32(rl + 0x104)),
                    u64::from(bar0.read32(rl + 0x108)),
                    u64::from(rl),
                );
            }
            return;
        }
        i += 1;
    }
    klog::record(
        b"HwChram",
        0xdead_ffff,
        u64::from(runlist),
        u64::from(chid),
        0,
    );
}

/// Invalidates SysMem lines in the GB202 L2 cache without nuking the MMU TLB
/// when no page tables have changed since the last full `flush_tlb_gb202`.
#[inline(never)]
pub fn flush_l2_sysmem_gb202(bar0: &mut impl MmioAccess) {
    fence(Ordering::SeqCst);
    let wait = nv_win_core::mmu::progress::Progress::new(bar0.read32(BAR0_L2_SYSMEM_INVALIDATE));
    for _ in 0..50_000 {
        if !wait.pending(bar0.read32(BAR0_L2_SYSMEM_INVALIDATE_COMPLETED)) {
            break;
        }
        core::hint::spin_loop();
    }
    fence(Ordering::SeqCst);
}

/// Flushes full MMU TLB + L2 SysMem when page tables of the card changed since the last flush,
/// otherwise only invalidates L2 SysMem lines for CPU-written SysMem pushbuffers.
#[inline(never)]
pub fn flush_for_submit_gb202(bar0: &mut MappedBar0) {
    if bar0.has_changed_pages() {
        flush_pages(bar0);
    } else {
        flush_l2_sysmem_gb202(bar0);
    }
}

/// One invalidate at a time: the trigger write and its busy poll are one
/// handshake on a single register. The host aperture DDIs run it under
/// `bar1_mutex` only, the submit and channel paths under the GSP owner, so
/// without this lock a second trigger can land while the first is pending
/// and its caller then reads the first one's completion as its own.
static TLB_LOCK: crate::sync::SpinLock = crate::sync::SpinLock::uninit();
/// Diagnostic: a caller that found another invalidate in flight.
static TLB_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static TLB_OVERLAPS: AtomicU32 = AtomicU32::new(0);

/// The flush after a change to a page table, a private KMD mapping or a VASpace root. The next job of the
/// card then needs none of its own, see [`flush_for_submit_gb202`]. IRQL <= DISPATCH_LEVEL.
#[inline(never)]
pub fn flush_pages(bar0: &mut MappedBar0) {
    bar0.begin_flush();
    flush_tlb_gb202(bar0);
}

/// Delegated GB202 flush sequence: a full `ALL_PDB | ALL_VA` MMU TLB invalidation. The poll bounds limit
/// CPU work. Returning from this function does not certify hardware retirement. IRQL <= DISPATCH_LEVEL.
#[inline(never)]
pub fn flush_tlb_gb202(bar0: &mut impl MmioAccess) {
    if TLB_BUSY.load(Ordering::Acquire) {
        let n = TLB_OVERLAPS.fetch_add(1, Ordering::Relaxed);
        if n < 8 {
            crate::klog::record(b"TlbOverlap", u64::from(n), 0, 0, 0);
        }
    }
    // SAFETY: a zeroed KSPIN_LOCK is an initialized one; IRQL <= DISPATCH_LEVEL.
    let _serial = unsafe { TLB_LOCK.lock_raise_to_dpc() };
    TLB_BUSY.store(true, Ordering::Release);
    flush_tlb_gb202_locked(bar0);
    TLB_BUSY.store(false, Ordering::Release);
}

#[inline(never)]
fn flush_tlb_gb202_locked(bar0: &mut impl MmioAccess) {
    fence(Ordering::SeqCst);
    // Drain posted BAR1 PCIe writes into FB/L2 (NV_UFLUSH_FB_FLUSH = 0x0007_0000).
    bar0.write32(BAR0_UFLUSH_FB_FLUSH, 1);
    let mut fb_spins = 0u32;
    while (bar0.read32(BAR0_UFLUSH_FB_FLUSH) & 0x3) != 0 && fb_spins < 50_000 {
        core::hint::spin_loop();
        fb_spins += 1;
    }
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
    // This path still has a local spin bound. It has no RM deadline
    // or device-state provider. Share only the verified read predicate.
    let wait = nv_win_core::mmu::progress::Progress::new(bar0.read32(BAR0_L2_SYSMEM_INVALIDATE));
    for _ in 0..50_000 {
        if !wait.pending(bar0.read32(BAR0_L2_SYSMEM_INVALIDATE_COMPLETED)) {
            break;
        }
        core::hint::spin_loop();
    }
    fence(Ordering::SeqCst);
}

/// Engine types (`NV2080_ENGINE_TYPE_*`, `621.73.03`).
const ENGINE_GR0: u32 = 1;

/// `NV_ADDRESS_SPACE` / `NV_MEMORY_*` (`621.73.03`).
const ADDR_SYSMEM: u32 = 1;
const NV_MEMORY_CACHED: u32 = 0;

/// Per-WDDM-process hardware VASpace wrapping WDDM's 47-bit `PD2` under `PD4[0] -> PD3[0]`.
pub struct HwVaSpace {
    paging: primary::Source,
    paging_backing: primary::Backing,
    paging_aliases_mapped: bool,
    pub in_use: bool,
    pub root_pd2_pa: u64,
    pub root_ap: Aperture,
    pub gsp_vaspace_handle: u32,
    rm_client: u32,
    rm_device: u32,
    uncertain_owner: bool,
    pub pd_bound: bool,
    pub pd4_dma: Option<DmaAllocation>,
    pub pd3_dma: Option<DmaAllocation>,
    pub kmd_pd1_dma: Option<DmaAllocation>,
    pub kmd_pd0_dma: Option<DmaAllocation>,
    pub kmd_pt_dma: Option<DmaAllocation>,
    /// Dedicated 64 KiB UMD provider scratch backing mapped at `KMD_UMD_PROVIDER_VA_BASE`.
    pub umd_provider_dma: Option<DmaAllocation>,
    // Fixed private aliases remain reserved for the directory lifetime.
    private: [Option<private::Reservation>; MAX_VA_CHANNELS],
    auxiliary: [u64; AUX_VA_COUNT / 64],
    /// Lazy 4 KiB leaf tables covering the private 512 MiB window.
    pub kmd_gr_pts: [Option<DmaAllocation>; KMD_GR_PT_SLOTS],
    /// Mapped GPU VAs for the 8 GPU-global GR context buffers inside this VASpace.
    pub global_gr_vas: [u64; GR_GLOBAL_COUNT],
    /// Next free 64 KiB-aligned GPU VA inside `KMD_GR_VA_BASE..KMD_VA_BASE`.
    pub next_gr_va: u64,
}

impl HwVaSpace {
    // An RM allocation can outlive its Windows root. Retain the original
    // owner for FREE, but never use a detached or unbound slot for work.
    fn attached(&self) -> bool {
        self.owned_by(self.rm_client, self.rm_device)
            && self.pd_bound
            && self.root_pd2_pa != 0
            && self.root_pd2_pa & 4095 == 0
            && self.root_ap == Aperture::SystemCoherent
    }
}

/// What a context wants of its channel.
#[derive(Clone, Copy)]
pub struct ChannelWish {
    /// Other channels of its group, by bit, and whether they are compute children.
    pub members: u32,
    pub children: bool,
    /// Its compute shaders may be stopped in the middle.
    pub interruptible: bool,
}

/// GPU-wide global GR context buffer descriptors & DMA allocations (`GB202` `bClientRmAllocatedCtxBuffer`).
pub struct GrGlobalCtx {
    pub queried: bool,
    pub initialized: u16,
    pub main_size: usize,
    pub patch_size: usize,
    /// The firmware refused a `MAIN` image described as video memory.
    /// Later channels keep `MAIN` in system pages.
    pub main_fb_refused: bool,
    /// Per-context ZCull context-switch image. Size zero means the
    /// firmware reports none and no channel binds one.
    pub zcull: GrBufferSpec,
    /// Bytes for the compute shaders of a context that are stopped in the middle (`COMPUTE_PREEMPT`). 0 on the RTX PRO 4000: `MAIN` has
    /// room for them.
    pub compute_preempt: usize,
    pub specs: [GrBufferSpec; GR_GLOBAL_COUNT],
    pub bufs: [Option<DmaAllocation>; GR_GLOBAL_COUNT],
    pub vram_pa: [u64; GR_GLOBAL_COUNT],
}

impl GrGlobalCtx {
    fn backing(&self, index: usize) -> Option<(u64, u64)> {
        let spec = self.specs[index];
        if self.vram_pa[index] != 0 {
            return Some((self.vram_pa[index], spec.size as u64));
        }
        let d = self.bufs[index].as_ref()?;
        Some((
            spec.aligned_base(d.phys_addr(), d.size())?,
            spec.size as u64,
        ))
    }

    fn is_vram(&self, index: usize) -> bool {
        self.vram_pa[index] != 0
    }

    fn ready(&self) -> bool {
        self.main_size > 0
            && self
                .specs
                .iter()
                .enumerate()
                .all(|(i, s)| s.size == 0 || self.backing(i).is_some())
    }
}

/// Atomic 32-bit fence slot with an explicit validity bit (bit 32).
/// Neither `0` nor any other 32-bit fence ID is reserved for the idle or
/// unobserved state. When `FENCE_VALID == 0`, the low 32 bits may hold a
/// seeded baseline (`first_fence - 1`) for wrap-safe modular deltas before
/// the first GPU observation arrives.
pub const FENCE_VALID: u64 = 1 << 32;

#[repr(transparent)]
pub struct FenceSlot(AtomicU64);

impl FenceSlot {
    #[inline]
    pub fn clear(&self) {
        self.0.store(0, Ordering::Release);
    }

    #[inline]
    pub fn store(&self, fence: u32, order: Ordering) {
        self.0.store(FENCE_VALID | u64::from(fence), order);
    }

    #[inline]
    pub fn seed_unobserved(&self, baseline: u32) {
        self.0.store(u64::from(baseline), Ordering::Release);
    }

    #[inline]
    pub fn load(&self, order: Ordering) -> Option<u32> {
        let raw = self.0.load(order);
        (raw & FENCE_VALID != 0).then_some(raw as u32)
    }

    #[inline]
    pub fn load_raw(&self, order: Ordering) -> u64 {
        self.0.load(order)
    }

    #[inline]
    pub fn store_raw(&self, raw: u64, order: Ordering) {
        self.0.store(raw, order);
    }

    #[inline]
    pub fn compare_exchange_raw(
        &self,
        current: u64,
        new: u64,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u64, u64> {
        self.0.compare_exchange(current, new, success, failure)
    }

    #[inline]
    pub fn clear_if(&self, fence: u32) {
        let _ = self.0.compare_exchange(
            FENCE_VALID | u64::from(fence),
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

/// Sibling hardware channel (`subctx 1..7`) inside a `GR0` TSG for concurrent multi-PB execution.
pub struct SiblingChannel {
    pub ready: bool,
    pub chan_handle: u32,
    pub compute_handle: u32,
    pub gr3d_handle: u32,
    pub twod_handle: u32,
    pub i2m_handle: u32,
    pub i2m_class: u32,
    pub grce_handle: u32,
    pub work_submit_token: u32,
    pub gp_put: u32,
    pub gpfifo_va: u64,
    pub fence_pb_va: u64,
    pub sem_va: u64,
    pub submitted_fence: FenceSlot,
    pub sem_cpu_va: AtomicU64,
    pub instance_dma: Option<DmaAllocation>,
    pub userd_dma: Option<DmaAllocation>,
    pub mthdbuf_dma: Option<DmaAllocation>,
    pub gpfifo_dma: Option<DmaAllocation>,
    pub fence_pb_dma: Option<DmaAllocation>,
    pub sem_dma: Option<DmaAllocation>,
}

impl SiblingChannel {
    /// Arm a sibling target fence before ringing its doorbell. When the
    /// sibling has no pending target, seed its semaphore to `fence_id - 1`
    /// so a stale zero can never falsely satisfy a wrapped or high-half fence.
    pub fn arm_fence(&self, fence_id: u32) {
        if self.submitted_fence.load(Ordering::Acquire).is_none() {
            let va = self.sem_cpu_va.load(Ordering::Acquire);
            if va != 0 {
                unsafe { ptr::write_volatile(va as *mut u64, u64::from(fence_id.wrapping_sub(1))) };
                fence(Ordering::SeqCst);
            }
        }
        self.submitted_fence.store(fence_id, Ordering::Release);
    }
}

/// Per-WDDM-context live GSP-RM Blackwell hardware channel.
pub struct HwChannel {
    primary: primary::Queue,
    owner: release::Owner,
    software_handle: u32,
    pub in_use: bool,
    pub ready: bool,
    pub context_handle: u32,
    pub node_ordinal: u32,
    /// The program its context belongs to. 0: nobody.
    pub process: u64,
    /// `STOP_NONE`, `STOP_ASKED` or `STOP_DONE`: see `dxgk::ended`.
    pub stopping: AtomicU32,
    /// A `taken_back::Place`: where the program is while others have its node. See `dxgk::switch`.
    pub place: AtomicU32,
    /// A job of it can be stopped at any instruction.
    pub interruptible: bool,
    pub vaspace_idx: usize,
    /// Slot of the channel in its address space: it fixes the channel's
    /// private addresses and indexes `HwVaSpace::private`.
    pub va_slot: usize,
    /// Submissions the channel has taken (`IOCTL_NV_ADMIN_CHANNELS`).
    pub submissions: AtomicU32,
    pub tsg_handle: u32,
    pub(crate) rm_client: u32,
    pub chan_handle: u32,
    pub compute_handle: u32,
    pub gr3d_handle: u32,
    pub i2m_handle: u32,
    pub twod_handle: u32,
    pub copy_handle: u32,
    pub work_submit_token: u32,
    /// `NV2080_ENGINE_TYPE` the channel was made for.
    pub engine_type: u32,
    /// CA6F reply +8C. This value is separate from the host Device
    /// channel list and must never be used as a completion signal.
    pub class_output: u32,
    pub gp_put: u32,
    /// Which of the `GP_RECORDS` places in the pushbuffers of the group the next job gets for its end, see
    /// [`Self::next_record`].
    pub record: u32,
    pub gpfifo_va: u64,
    pub fence_pb_va: u64,
    pub sem_va: u64,
    pub main_ctx_va: u64,
    pub patch_ctx_va: u64,
    /// Where the driver's own video memory has the images of this context. 0: not there.
    pub main_fb: u64,
    pub zcull_fb: u64,
    /// Mapped ZCull image. Zero while no image is mapped.
    pub zcull_ctx_va: u64,
    /// The firmware accepted the separate-buffer bind for `zcull_ctx_va`.
    pub zcull_bound: bool,
    pub pb0_ring_base: u64,
    pub last_gp_count: AtomicU32,
    pub last_gp0: AtomicU64,
    pub last_gp1: AtomicU64,
    pub last_gp2: AtomicU64,
    pub stall_fence: AtomicU32,
    pub stall_gp_count: AtomicU32,
    pub stall_gp0: AtomicU64,
    pub stall_gp1: AtomicU64,
    pub submitted_fence: FenceSlot,
    pub notified_fence: FenceSlot,
    pub pending_sib_mask: AtomicU32,
    pub engine_ordinal: AtomicU32,
    pub sem_cpu_va: AtomicU64,
    pub pending_since_us: AtomicU64,
    pub hung_logged: AtomicU32,
    /// Forced hang (`Trial\Hang`): the doorbell of this channel is withheld.
    pub trial_muted: AtomicU32,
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
}

/// Adapter-wide NonPagedPool manager for live Blackwell VASpaces and hardware channels.
pub struct HwExecManager {
    pub indices: indices::Indices,
    pub(crate) physical: crate::dma::physical::Callbacks,
    paging_provider: primary::Provider,
    gr_partners: GrPartners,
    pub next_rm_handle: u32,
    /// An address space for the next program.
    pub(crate) spare: spare::Spare,
    last_producer: [Cache; GP_LANES],
    pub gr_global: GrGlobalCtx,
    /// Without the tables of BAR1. The first graphics context sets it up.
    pub(crate) own: OwnMemory,
    pub vaspaces: [HwVaSpace; MAX_HW_VASPACES],
    pub channels: [HwChannel; MAX_HW_CHANNELS],
    /// So many of them were in use at some time, see [`Self::slots`].
    peak: AtomicU32,
    /// Off-stack scratch buffer for GSP-RM alloc/control payloads (`0x700` B >= `0x680` KGR_GET_CTX_BUFS).
    pub rpc_buf: [u8; 0x700],
    last_copy_failure: u64,
    /// The adapter's BAR1 address space and the mutex that serializes
    /// it. Null until `DxgkDdiStartDevice` has bound it; video memory is
    /// then reached through its driver window.
    pub bar1: *mut crate::bar1::Bar1,
    pub bar1_mutex: *const crate::sync::DispatchMutex,
    /// CPU physical base and length of BAR1. While the address space is
    /// not bound, video memory is reached at its own offset, as builds
    /// up to 20.0.16.2520 did.
    pub fb_cpu: (u64, u64),
    /// A bit for each channel with a live `sem_cpu_va`, so `scan_channel_fences`
    /// only touches active channel cache lines instead of streaming all of them.
    pub active_channel_mask: [AtomicU64; MAX_HW_CHANNELS / 64],
}

#[inline(never)]
fn fill_invalid_pdes_4k(dma: &mut DmaAllocation, dual: bool) {
    let ptr = dma.as_mut_ptr().cast::<u64>();
    let count = dma.size() / 8;
    let mut i = 0usize;
    while i < count {
        unsafe { ptr::write_volatile(ptr.add(i), V3_PDE_INVALID) };
        i += 1;
    }
    let _ = dual;
}

/// Outcome of checking an ordinary channel group before staging/issuing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Readiness {
    Ready,
    /// Transient ring-space, in-flight slot, or channel-setup backpressure.
    Busy,
    /// Permanent per-submission defect that cannot clear by retrying.
    Rejected,
}

/// GB202 has no legacy USERD GET. Queue slot two is a GPU-written
/// progress marker (621.01 0x140e30097, 0x140e59525, 0x140e38b91).
/// In addition to ring space, require retirement of the command storage.
#[inline(never)]
unsafe fn ring_readiness(
    pb: &Option<DmaAllocation>,
    base: u64,
    sem: &Option<DmaAllocation>,
    id: u32,
    cap: u32,
    put: u32,
    required: u32,
) -> Readiness {
    if required >= cap {
        return Readiness::Rejected;
    }
    let (Some(pb), Some(sem)) = (pb, sem) else {
        return Readiness::Busy;
    };
    let off = gp_completion_offset(id);
    if base == 0
        || pb.size() < off + 96
        || sem.size() < 4
        || GpEntry::encode(
            HostFormat::Hopper { segment_base: 0 },
            base + off as u64,
            56,
            false,
        )
        .is_err()
        || GpEntry::encode(
            HostFormat::Hopper { segment_base: 0 },
            base + gp_sync_offset(id) as u64,
            24,
            false,
        )
        .is_err()
    {
        return Readiness::Busy;
    }
    let get = unsafe { ptr::read_volatile(pb.as_ptr().add(0x40).cast::<u32>()) };
    let assigned = unsafe { ptr::read_volatile(pb.as_ptr().add(off + 36).cast::<u32>()) };
    let completed = unsafe { ptr::read_volatile(sem.as_ptr().cast::<u32>()) };
    let ok = gp_fits(cap, put, get, required) && gp_slot_retired(assigned, completed);
    if !ok {
        static LAST: AtomicU32 = AtomicU32::new(0);
        if LAST.swap(id, Ordering::Relaxed) != id {
            klog::record(
                b"GpSpace",
                u64::from(required),
                u64::from(cap),
                u64::from(put),
                u64::from(get),
            );
            klog::record(
                b"GpBusy",
                u64::from(id),
                u64::from(assigned),
                u64::from(completed),
                base,
            );
        }
        return Readiness::Busy;
    }
    Readiness::Ready
}

/// Methods that report a job done: `fence_id` into the channel's semaphore, then the host's
/// NON_STALL_INTERRUPT.
///
/// A video engine writes the semaphore itself, with a method that runs after the EXECUTE before
/// it. It gets its next job while one is still running, and between the two it looks idle to the
/// host, so a host release that waits for idle comes one job too early. Seen on the RTX 4060: the
/// encoder's status for a picture was read before the picture was finished.
unsafe fn write_completion(at: *mut u32, sem_va: u64, fence_id: u32, node: u32) {
    let (hi, lo) = ((sem_va >> 32) as u32, sem_va as u32);
    let words = if nv_win_core::rmapi::video_node(node).is_some() {
        // Subchannel 4: SEMAPHORE_A..C (0x240), SEMAPHORE_D (0x304) = release of 32 bits.
        [
            0x2003_8090,
            hi,
            lo,
            fence_id,
            0x2001_80c1,
            0,
            0x2001_0008,
            0,
        ]
    } else {
        // SEM_ADDR_LO..SEM_EXECUTE = release of 64 bits (bit 24) once the engine is idle (bit 20).
        [
            0x2005_0017,
            lo,
            hi,
            fence_id,
            0,
            0x0110_0001,
            0x2001_0008,
            0,
        ]
    };
    for (i, word) in words.into_iter().enumerate() {
        unsafe { ptr::write_volatile(at.add(i), word) };
    }
}

#[inline(never)]
unsafe fn progress_before_completion(
    pb: &mut DmaAllocation,
    offset: usize,
    base: u64,
    put: u32,
) -> *mut u32 {
    let dst = unsafe { pb.as_mut_ptr().add(offset).cast::<u32>() };
    for (i, v) in gp_progress(base, put).into_iter().enumerate() {
        unsafe { ptr::write_volatile(dst.add(i), v) };
    }
    unsafe { dst.add(6) }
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

#[inline]
pub(crate) fn now_us() -> u64 {
    unsafe { KeQueryUnbiasedInterruptTime() / 10 }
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

impl HwChannel {
    /// Takes the whole group off its engine, whether its job has ended or not. When the job does not let go, GSP-RM resets
    /// the engine, which takes seconds. True: nothing of it runs any more.
    ///
    /// The caller owns the GSP session.
    pub(crate) fn stop_now(&self, gsp: &mut GspRuntimeSession, bar: &mut MappedBar0) -> bool {
        const LIMIT_US: u64 = 10_000_000;
        core::iter::once(self.chan_handle)
            .chain(self.siblings.iter().map(|s| s.chan_handle))
            .filter(|&member| member != 0)
            .all(|member| {
                let immediate = &mut [1];
                let cmd = CTRL_CHAN_STOP_CHANNEL;
                gsp.forward_rm_control_for(bar, self.rm_client, member, cmd, immediate, LIMIT_US)
                    == Ok(NvStatus::OK)
            })
    }

    /// The error GSP-RM ended this channel with, or one of its siblings: they are one channel group and go together.
    pub fn failure(&self, errors: &ChannelErrors) -> Option<Fault> {
        errors
            .find(self.engine_type, self.work_submit_token)
            .or_else(|| {
                self.siblings
                    .iter()
                    .filter(|s| s.ready)
                    .find_map(|s| errors.find(ENGINE_GR0, s.work_submit_token))
            })
    }

    /// Publishes the fences of a dead channel from the CPU, so that the driver does not wait for them any more. `sub`
    /// is the last one of the channel itself. The work was not executed: see `Tracking::fail_context`.
    pub fn release_dead(&self, sub: u32) {
        for sib in &self.siblings {
            let (va, target) = (
                sib.sem_cpu_va.load(Ordering::Acquire),
                sib.submitted_fence.load(Ordering::Acquire),
            );
            if let (true, Some(target)) = (va != 0, target) {
                unsafe { ptr::write_volatile(va as *mut u64, u64::from(target)) };
            }
        }
        let va = self.sem_cpu_va.load(Ordering::Acquire);
        if va != 0 {
            unsafe { ptr::write_volatile(va as *mut u64, u64::from(sub)) };
        }
        fence(Ordering::SeqCst);
    }

    /// The place of a new job. The places go round for each channel. The fence numbers count the jobs of all programs on a
    /// node: a place that belongs to a number could still be that of a long job of this channel, and the new one had to wait
    /// for it, with everything that came behind it for any node.
    fn next_record(&mut self) -> u32 {
        let record = self.record;
        self.record = (record + 1) % GP_RECORDS as u32;
        record
    }

    /// Seed the channel semaphore and unobserved baseline when transitioning
    /// from idle (first submission or after a >= 2^31 fence jump) so a stale
    /// zero in `sem_dma` can never falsely satisfy a wrapped or high-half fence.
    pub fn prepare_fence(&self, fence_id: u32) {
        let sub = self.submitted_fence.load(Ordering::Acquire);
        let not = self.notified_fence.load(Ordering::Acquire);
        let needs_seed = match (sub, not) {
            (None, None) => true,
            (Some(s), Some(n)) if s == n => fence_id.wrapping_sub(n) >= 0x8000_0000,
            _ => false,
        };
        if needs_seed {
            let baseline = fence_id.wrapping_sub(1);
            let va = self.sem_cpu_va.load(Ordering::Acquire);
            if va != 0 {
                unsafe { ptr::write_volatile(va as *mut u64, u64::from(baseline)) };
                fence(Ordering::SeqCst);
            }
            self.notified_fence.seed_unobserved(baseline);
        }
    }
    fn producer(&self, indexed: bool) -> Source {
        Source {
            has_clients: self.rm_client != 0,
            client: self.rm_client,
            channel: if indexed {
                self.siblings[GP_PRODUCER].chan_handle
            } else {
                self.chan_handle
            },
        }
    }
}

impl HwExecManager {
    /// Called once under the channel lifetime guard and submission lock.
    /// Only the historical IDs survive. The owner is never dereferenced.
    pub(crate) fn publish_channel(
        &mut self,
        lane: usize,
        index: usize,
        indexed: bool,
        owner: usize,
        context: u32,
    ) {
        let source = self.channels[index].producer(indexed);
        self.last_producer[lane].publish(owner, context, source, |_| {
            klog::record(
                b"PubClient",
                lane as u64,
                u64::from(context),
                u64::from(source.channel),
                0,
            );
        });
    }

    #[cfg(test)]
    pub(crate) fn cached_pair(&self, lane: usize) -> Cache {
        self.last_producer[lane]
    }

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
            (*p).indices.initialize();
        }
        p
    }

    #[inline]
    pub(crate) fn alloc_rm_handle(&mut self) -> u32 {
        let h = self.next_rm_handle;
        self.next_rm_handle = self.next_rm_handle.wrapping_add(1);
        if self.next_rm_handle < 0x7700_0001 {
            self.next_rm_handle = 0x7700_0001;
        }
        h
    }

    /// Finds or allocates a `HwVaSpace` keyed by WDDM's root `PD2` physical address.
    #[inline(never)]
    unsafe fn get_or_create_vaspace(&mut self, root_pd2_pa: u64) -> Option<usize> {
        if root_pd2_pa == 0 || root_pd2_pa & 0xfff != 0 {
            return None;
        }
        for i in 0..MAX_HW_VASPACES {
            if self.vaspaces[i].in_use && self.vaspaces[i].root_pd2_pa == root_pd2_pa {
                return Some(i);
            }
        }
        let mut slot = None;
        for i in 0..MAX_HW_VASPACES {
            if !self.vaspaces[i].in_use
                && matches!(self.vaspaces[i].paging_backing, primary::Backing::Empty)
            {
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
        let umd_provider =
            unsafe { DmaAllocation::alloc_coherent(KMD_UMD_PROVIDER_BYTES, DEFAULT_DMA_MAX_PHYS)? };
        let umd_span = Span::dma(KMD_UMD_PROVIDER_VA_BASE, &umd_provider)?;

        fill_invalid_pdes_4k(&mut pd4, false);
        fill_invalid_pdes_4k(&mut pd3, false);
        fill_invalid_pdes_4k(&mut kmd_pd1, false);
        fill_invalid_pdes_4k(&mut kmd_pd0, true);

        let pde4 = encode_pde_v3(pd3.phys_addr(), Aperture::SystemCoherent, true).ok()?;
        let pde1 = encode_pde_v3(kmd_pd0.phys_addr(), Aperture::SystemCoherent, true).ok()?;
        unsafe {
            ptr::write_volatile(pd4.as_mut_ptr().cast::<u64>(), pde4);
            ptr::write_volatile(kmd_pd1.as_mut_ptr().cast::<u64>().add(KMD_PD1_INDEX), pde1);
        }
        // PD0[0..256] page tables are lazily wired by the mapping helpers.
        fence(Ordering::SeqCst);

        let va = &mut self.vaspaces[idx];
        va.root_pd2_pa = root_pd2_pa;
        va.root_ap = Aperture::SystemCoherent;
        va.record_directory(0, 0, 0);
        va.pd_bound = false;
        va.pd4_dma = Some(pd4);
        va.pd3_dma = Some(pd3);
        va.kmd_pd1_dma = Some(kmd_pd1);
        va.kmd_pd0_dma = Some(kmd_pd0);
        va.kmd_pt_dma = Some(kmd_pt);
        va.umd_provider_dma = Some(umd_provider);
        va.next_gr_va = KMD_GR_VA_BASE;
        if unsafe { va.map_private(&[umd_span]) }.is_none() {
            va.pd4_dma.take();
            va.pd3_dma.take();
            va.kmd_pd1_dma.take();
            va.kmd_pd0_dma.take();
            va.kmd_pt_dma.take();
            va.umd_provider_dma.take();
            for pt in &mut va.kmd_gr_pts {
                pt.take();
            }
            va.root_pd2_pa = 0;
            return None;
        }
        va.in_use = true;
        Some(idx)
    }

    /// The live allocator has a single owner (SetRoot under gsp_lock).
    /// The paging callback receives only this encoded value, never DMA.
    pub fn private_pde(&self, idx: usize) -> Option<u64> {
        let va = self.vaspaces.get(idx)?;
        if !va.attached() {
            return None;
        }
        encode_pde_v3(
            va.kmd_pd1_dma.as_ref()?.phys_addr(),
            Aperture::SystemCoherent,
            true,
        )
        .ok()
    }

    /// Validate the entire ADL before exposing any mapping. A primary
    /// slot is 256 KiB aligned within one 2 MiB leaf table. The
    /// registered physical owner determines the queue leaf attributes.
    #[inline(never)]
    unsafe fn map_paging_queue(
        &mut self,
        va_idx: usize,
        channel: usize,
        start: u64,
        size: usize,
    ) -> Option<()> {
        if channel >= MAX_VA_CHANNELS
            || start != primary_gp_base(channel)
            || size == 0
            || !size.is_multiple_of(4096)
            || size > GPFIFO_RING_BYTES
            || start.checked_add(size as u64)? > KMD_WINDOW_END
        {
            return None;
        }
        let va = self.vaspaces.get_mut(va_idx)?;
        let primary::Backing::Owned {
            slot,
            dma,
            page_kind,
        } = &mut va.paging_backing
        else {
            return None;
        };
        if slot.is_some() || dma.size() != size {
            return None;
        }
        let pd_index = ((start >> 21) & 0xff) as usize;
        let table = va
            .kmd_gr_pts
            .get_mut(pd_index.checked_sub(KMD_GR_PD0_START)?)?;
        let first = ((start >> 12) & 0x1ff) as usize;
        let count = size / 4096;
        if first + count > 512 {
            return None;
        }
        let mut entries = [0u64; GPFIFO_RING_BYTES / 4096];
        for (p, entry) in entries[..count].iter_mut().enumerate() {
            *entry = page_kind.page_entry(dma.page(p)?)?;
        }
        let pd0 = va.kmd_pd0_dma.as_mut()?;
        private::check_parent(pd0, pd_index, table.as_ref())?;
        let mut fresh = None;
        let mut publish = None;
        if table.is_none() {
            let page = unsafe { DmaAllocation::alloc_coherent(4096, DEFAULT_DMA_MAX_PHYS)? };
            let words = encode_dual_pde0_v3(
                None,
                Some((page.phys_addr(), Aperture::SystemCoherent, true)),
            )
            .ok()?;
            publish = Some((
                unsafe { pd0.as_mut_ptr().cast::<u64>().add(pd_index * 2) },
                words,
            ));
            fresh = Some(page);
        }
        let page = table.as_mut().or(fresh.as_mut())?;
        if page.size() < 4096 {
            return None;
        }
        let dest = unsafe { page.as_mut_ptr().cast::<u64>().add(first) };
        for p in 0..count {
            if unsafe { dest.add(p).read_volatile() } != 0 {
                return None;
            }
        }
        // No further fallible operation. Keep the VA and backing
        // reserved through any later channel creation failure.
        *slot = Some(channel);
        for (i, &pte) in entries[..count].iter().enumerate() {
            unsafe { dest.add(i).write_volatile(pte) };
        }
        fence(Ordering::SeqCst);
        if let Some((dst, [lo, hi])) = publish {
            *table = fresh;
            unsafe {
                dst.write_volatile(lo);
                dst.add(1).write_volatile(hi);
            }
            fence(Ordering::SeqCst);
        }
        Some(())
    }

    #[inline(never)]
    unsafe fn alloc_and_map_gr_va(
        &mut self,
        va_idx: usize,
        phys_base: u64,
        size: usize,
        alignment: usize,
        is_vram: bool,
    ) -> Option<u64> {
        let aligned = size.checked_add(0xfff)? & !0xfff;
        let mask = alignment.max(65536) as u64 - 1;
        let va_start = self.vaspaces[va_idx].next_gr_va.checked_add(mask)? & !mask;
        if va_start.checked_add(aligned as u64)? > KMD_CH_GR_VA_BASE {
            return None;
        }
        let span = if is_vram {
            Span::vram(va_start, phys_base, aligned)?
        } else {
            Span::new(va_start, phys_base, aligned)?
        };
        unsafe { self.vaspaces[va_idx].map_private(&[span])? };
        self.vaspaces[va_idx].next_gr_va = va_start + aligned as u64;
        Some(va_start)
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
            return self.gr_global.ready();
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
        self.gr_global.compute_preempt = rd_sz(&self.rpc_buf, 0x0a);
        // 0x1403dfdca..0x1403dfe4f supplies one 0xd0-byte record
        // per engine. 0x1407738f2 reads both words of property 0x17.
        for (i, spec) in self.gr_global.specs.iter_mut().enumerate() {
            let Some(value) = GrBufferSpec::global(&self.rpc_buf[..0xd0], i) else {
                return false;
            };
            *spec = value;
        }
        // 621.47 141923d20 sizes each context's ZCull image from the same
        // engine-context table (adapter +3B40h). A malformed pair leaves
        // ZCull unbound and does not fail graphics bring-up.
        // Sizes of the five graphics preemption buffers, engine-context ids
        // 0Bh..0Fh of the same table (621.47 141976020 keeps them at
        // adapter +39DCh..+3A00h). Logged only; nothing uses them yet.
        for id in 0x0b..=0x0f_usize {
            let word = |o: usize| {
                let at = id * 8 + o;
                self.rpc_buf
                    .get(at..)
                    .and_then(|tail| tail.first_chunk::<4>())
                    .map_or(0, |w| u64::from(u32::from_le_bytes(*w)))
            };
            klog::record(b"GfxpBuf", id as u64, word(0), word(4), 0);
        }
        self.gr_global.zcull = GrBufferSpec::zcull(&self.rpc_buf[..0xd0]).unwrap_or(GrBufferSpec {
            size: 0,
            alignment: 0,
        });
        klog::record(
            b"GrZcBuf",
            self.gr_global.zcull.size as u64,
            self.gr_global.zcull.alignment as u64,
            u64::from(u32::from_le_bytes(
                self.rpc_buf[0x40..0x44].try_into().unwrap(),
            )),
            u64::from(u32::from_le_bytes(
                self.rpc_buf[0x44..0x48].try_into().unwrap(),
            )),
        );
        let specs = &mut self.gr_global.specs;
        // GFXP control storage accompanies the preemption pool.
        if specs[4].size == 0 {
            specs[5].size = 0;
        }
        self.gr_global.main_size = if main_raw > 0 {
            ((main_raw + 0xfff) & !0xfff) + GB202_SUBCTX_HEADER_BYTES
        } else {
            0
        };
        self.gr_global.patch_size = if patch_raw > 0 {
            (patch_raw + 0xfff) & !0xfff
        } else {
            0
        };
        klog::record(
            b"GrBuf",
            self.gr_global.main_size as u64,
            self.gr_global.patch_size as u64,
            specs[6].size as u64,
            specs[6].alignment as u64,
        );
        // The buffers that only the GPU uses (indices 0..5 = IDs 3..7: BUNDLE_CB, PAGEPOOL, ATTRIBUTE_CB, RTV_CB, GFXP_POOL)
        // are in the driver's own video memory. The images of the contexts share the rest of it.
        let own = OwnPlaces::of(&gsp.static_info, self.fb_cpu.1);
        self.own.set(own.rest, own.end);
        klog::record_u64x2(b"GrVram", own.rest, own.end);
        let specs = self.gr_global.specs;
        for (i, spec) in specs.iter().enumerate() {
            if spec.size == 0 {
                continue;
            }
            if i < 5 {
                let alignment = spec.alignment.max(65536) as u64;
                if let Some(base) = self.own.take(spec.size as u64, alignment) {
                    self.gr_global.vram_pa[i] = base;
                    continue;
                }
            }
            let Some(len) = spec.allocation_size() else {
                return false;
            };
            let Some(dma) = (unsafe { DmaAllocation::alloc_coherent(len, DEFAULT_DMA_MAX_PHYS) })
            else {
                klog::record(b"GrOom", i as u64, len as u64, 0, 0);
                return false;
            };
            self.gr_global.bufs[i] = Some(dma);
        }
        self.gr_global.queried = true;
        self.gr_global.ready()
    }

    /// Allocates per-channel `MAIN` & `PATCH` GR context buffers, maps all GR context buffers into
    /// `va_idx`, and promotes the channel via `NV2080_CTRL_CMD_GPU_PROMOTE_CTX` (`0x2080_012b`).
    ///
    /// `MAIN` is described to the firmware as a physical range with its
    /// memory type (`GrBacking`). 621.47 itself passes the mapped address
    /// and size of its video-memory allocation (1419a5837..1419a5857, no
    /// entries), for which the firmware builds a virtual-address descriptor
    /// (13691b2..13691c4). That form is not used here: what else the
    /// firmware needs before it (context field `+660h` in 19a3b40) is not
    /// derived.
    #[inline(never)]
    unsafe fn promote_gr_channel_ctx(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        ch_idx: usize,
        chan_h: u32,
    ) -> Option<(Option<DmaAllocation>, Option<DmaAllocation>, u64, u64, bool)> {
        if !unsafe { self.ensure_gr_global_ctx(gsp, bar0) } {
            return None;
        }
        // 621.47 keeps `MAIN` in local video memory (141923bb0). A channel
        // without a usable slot keeps the system pages of earlier builds.
        let main_len = self.gr_global.main_size;
        let main_fb = unsafe { self.main_fb_slot(bar0, ch_idx) };
        let main_dma = match main_fb {
            Some(_) => None,
            None => Some(unsafe { DmaAllocation::alloc_coherent(main_len, DEFAULT_DMA_MAX_PHYS)? }),
        };
        let main_span_len = main_dma.as_ref().map_or(main_len, DmaAllocation::size);
        let patch_dma = if self.gr_global.patch_size > 0 {
            Some(unsafe {
                DmaAllocation::alloc_coherent(self.gr_global.patch_size, DEFAULT_DMA_MAX_PHYS)?
            })
        } else {
            None
        };
        let patch_off = ((main_span_len as u64) + 0xffff) & !0xffff;
        if patch_off.checked_add(self.gr_global.patch_size as u64)? > KMD_CH_GR_STRIDE {
            return None;
        }

        // Ensure GPU-global GR buffers are mapped into `va_idx` (once per VASpace).
        let mut g = 0usize;
        while g < GR_GLOBAL_COUNT {
            if self.vaspaces[va_idx].global_gr_vas[g] == 0 {
                if let Some((pa, sz)) = self.gr_global.backing(g) {
                    let alignment = self.gr_global.specs[g].alignment;
                    let is_vram = self.gr_global.is_vram(g);
                    self.vaspaces[va_idx].global_gr_vas[g] = unsafe {
                        self.alloc_and_map_gr_va(va_idx, pa, sz as usize, alignment, is_vram)?
                    };
                }
            }
            g += 1;
        }
        // No explicit context share. Legacy groups select the full
        // candidate set even when compute is created first (621.01
        // 0x1405b39e5). PM is absent. Initialize shared pages once.
        let init = |d: &DmaAllocation| (d.phys_addr(), d.size() as u64);
        let mut packet = GrPromotion::new(
            &mut self.rpc_buf,
            0,
            gsp.static_info.internal_client,
            chan_h,
        )?;
        match (main_fb, &main_dma) {
            (Some(pa), _) => {
                packet.add_backed(0, Some((pa, main_len as u64)), None, GrBacking::Video)?
            }
            (None, dma) => packet.add(0, dma.as_ref().map(init), None)?,
        }
        packet.add(2, patch_dma.as_ref().map(init), None)?;
        let globals = &self.gr_global;
        let pending = packet.initialize_globals(globals.initialized, |i| globals.backing(i))?;
        let main_va = KMD_CH_GR_VA_BASE + self.channels[ch_idx].va_slot as u64 * KMD_CH_GR_STRIDE;
        let main = match (main_fb, &main_dma) {
            (Some(pa), _) => Span::vram(main_va, pa, main_len)?,
            (None, dma) => Span::dma(main_va, dma.as_ref()?)?,
        };
        let va = &mut self.vaspaces[va_idx];
        let patch_va = if let Some(dma) = &patch_dma {
            let start = main_va + patch_off;
            unsafe { va.map_private(&[main, Span::dma(start, dma)?])? };
            start
        } else {
            unsafe { va.map_private(&[main])? };
            0
        };
        // No fallible return after publishing MAIN or PATCH. The caller
        // retains both even when the promotion control fails.
        flush_pages(bar0);
        let ok = Self::send_promotion(gsp, bar0, packet, chan_h, 0).is_some();
        if ok {
            self.gr_global.initialized = pending;
        } else if main_fb.is_some() {
            // This channel fails as before. The next one does not ask for
            // video memory again.
            self.gr_global.main_fb_refused = true;
        }
        klog::record(
            if main_fb.is_some() {
                b"GrMainFb"
            } else {
                b"GrMainSys"
            },
            u64::from(chan_h),
            main_va,
            main_fb.unwrap_or(0),
            main_len as u64,
        );
        Some((main_dma, patch_dma, main_va, patch_va, ok))
    }

    /// A place in the video memory for the `MAIN` image of channel `ch_idx`. `None` leaves the image in system pages: no
    /// BAR1, no room, an image larger than the stride, or an earlier refusal by the firmware.
    #[inline(never)]
    unsafe fn main_fb_slot(&mut self, bar0: &mut MappedBar0, ch_idx: usize) -> Option<u64> {
        let len = self.gr_global.main_size;
        if self.gr_global.main_fb_refused || len & 0xfff != 0 || len as u64 > KMD_CH_GR_STRIDE {
            return None;
        }
        let pa = unsafe { self.own_image(bar0, len, 1 << 16)? };
        self.channels[ch_idx].main_fb = pa;
        Some(pa)
    }

    /// `len` zeroed bytes of the driver's own video memory.
    unsafe fn own_image(
        &mut self,
        bar0: &mut MappedBar0,
        len: usize,
        alignment: usize,
    ) -> Option<u64> {
        let pa = self.own.take(len as u64, alignment as u64)?;
        if unsafe { self.zero_fb(bar0, pa, len) } {
            return Some(pa);
        }
        self.own.give_back(pa, len as u64);
        None
    }

    /// Whether BAR1 still is the flat image of video memory the firmware
    /// left, read under `bar1_mutex`. `bound` changes only under that
    /// mutex (StartDevice sets it, StopDevice clears it). A caller above
    /// PASSIVE_LEVEL cannot take the mutex and gets `false`: it then does
    /// not touch video memory through BAR1 at all.
    unsafe fn bar1_flat(&self) -> bool {
        if self.bar1.is_null() || self.bar1_mutex.is_null() {
            return false;
        }
        let Some(_guard) =
            (unsafe { crate::sync::DispatchMutex::acquire_resident(self.bar1_mutex) })
        else {
            return false;
        };
        // SAFETY: resident while this manager exists; read under the mutex.
        !unsafe { (*self.bar1).bound() }
    }

    /// Run `f` on a CPU mapping of video memory `[fb, fb + len)` made
    /// through the BAR1 driver window. `None` when BAR1 is not bound, the
    /// caller is above PASSIVE_LEVEL or the range does not fit. The flag
    /// beside the result says that BAR1 was not bound to this driver's
    /// tables (read under `bar1_mutex`) and the flat image was used.
    #[inline(never)]
    unsafe fn with_fb_flat<R>(
        &self,
        bar0: &mut impl MmioAccess,
        fb: u64,
        len: usize,
        f: impl FnOnce(*mut u8) -> R,
    ) -> Option<(R, bool)> {
        if self.bar1.is_null() || self.bar1_mutex.is_null() {
            return None;
        }
        static MISSES: AtomicU32 = AtomicU32::new(0);
        let miss = |why: u64| {
            if MISSES.fetch_add(1, Ordering::Relaxed) < 16 {
                klog::record(b"FbWinErr", why, fb, len as u64, 0);
            }
        };
        let Some(_guard) =
            (unsafe { crate::sync::DispatchMutex::acquire_resident(self.bar1_mutex) })
        else {
            miss(1);
            return None;
        };
        // SAFETY: the adapter keeps both objects resident while this
        // manager exists, and the mutex is the only way to the window.
        let bar1 = unsafe { &mut *self.bar1 };
        let flat = !bar1.bound();
        let cpu = if flat {
            let (base, size) = self.fb_cpu;
            if base == 0 || fb.checked_add(len as u64).is_none_or(|end| end > size) {
                miss(3);
                return None;
            }
            base + fb
        } else {
            let Some(cpu) = bar1.open_window(bar0, fb, len) else {
                miss(2 | (u64::from(bar1.usable()) << 8));
                return None;
            };
            flush_tlb_gb202(bar0);
            cpu
        };
        // Written in bursts. One word at a time took 33 ms for the image of one graphics context.
        let view = |protect| unsafe { crate::nt::MmMapIoSpaceEx(cpu, len, protect) };
        let mut map = view(crate::nt::PAGE_READWRITE | crate::nt::PAGE_WRITECOMBINE);
        if map.is_null() {
            map = view(crate::nt::PAGE_READWRITE);
        }
        let result = if map.is_null() {
            None
        } else {
            let r = f(map.cast());
            fence(Ordering::SeqCst);
            unsafe { crate::nt::MmUnmapIoSpace(map, len) };
            Some(r)
        };
        if !flat {
            bar1.close_window(bar0);
        }
        result.map(|r| (r, flat))
    }

    /// [`Self::with_fb_flat`] without the flag.
    unsafe fn with_fb<R>(
        &self,
        bar0: &mut impl MmioAccess,
        fb: u64,
        len: usize,
        f: impl FnOnce(*mut u8) -> R,
    ) -> Option<R> {
        unsafe { self.with_fb_flat(bar0, fb, len, f) }.map(|(r, _)| r)
    }

    /// Zero `len` bytes of video memory at framebuffer offset `pa` through
    /// BAR1. False when BAR1 is not bound or does not reach the range.
    #[inline(never)]
    unsafe fn zero_fb(&self, bar0: &mut impl MmioAccess, pa: u64, len: usize) -> bool {
        if len == 0 || len & 7 != 0 {
            return false;
        }
        let back = unsafe {
            self.with_fb_flat(bar0, pa, len, |map| {
                let words = map.cast::<u64>();
                let mut i = 0usize;
                while i < len / 8 {
                    ptr::write_volatile(words.add(i), 0);
                    i += 1;
                }
                fence(Ordering::SeqCst);
                ptr::read_volatile(words)
            })
        };
        // An unbacked BAR1 page reads back a bus pattern, not zero.
        let value = back.map(|(v, _)| v);
        if value != Some(0) {
            klog::record(b"FbZeroBad", pa, len as u64, value.unwrap_or(u64::MAX), 0);
        }
        // Builds up to 20.0.16.2520 did not read back; an unbound BAR1
        // keeps their result.
        matches!(back, Some((v, flat)) if v == 0 || flat)
    }

    // 621.01 0x1405b3d83..0x1405b3db3 tests the control result before
    // committing any initialization state. Suppress empty requests.
    #[inline(never)]
    fn send_promotion(
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        packet: GrPromotion<'_>,
        channel: u32,
        phase: u32,
    ) -> Option<()> {
        let Some(buf) = packet.finish() else {
            return Some(());
        };
        let count = buf[0x28];
        let result = gsp.forward_rm_control_obj_live(
            bar0,
            gsp.static_info.internal_client,
            gsp.static_info.internal_subdevice,
            CTRL_GPU_PROMOTE_CTX,
            buf,
        );
        let ok = matches!(result, Ok(NvStatus::OK));
        let status = match result {
            Ok(v) | Err(v) => v.0,
        };
        klog::record(
            if ok { b"GrCtxOk" } else { b"GrCtxErr" },
            u64::from(channel),
            u64::from(phase),
            u64::from(count),
            u64::from(status),
        );
        ok.then_some(())
    }

    /// 621.47 141923d20 gives each virtual graphics context a ZCull
    /// context-switch image of the size the firmware reports (adapter
    /// `+3B40h`), maps it into that context's address space and has
    /// 14198d2d0 -> 14198d0e0 bind it with
    /// `NV2080_CTRL_CMD_GR_CTXSW_ZCULL_BIND` in separate-buffer mode. Host RM
    /// forwards those 18h bytes to the firmware as `0x2080_0a04` (1403cff40).
    /// Without the bind the firmware keeps its default ZCull mode.
    ///
    /// The image is zeroed local video memory, as the stock record's
    /// segment selectors ask (621.47 builds the record with 1/1/1:
    /// 141923f39 record `+24h`, copied to private `+72h/+76h/+7Ah` at
    /// 419249b5). A system-memory image measured 8% slower in
    /// Steel Nomad than no bind at all. Every failure leaves the channel
    /// usable with ZCull unbound.
    #[inline(never)]
    unsafe fn bind_gr_zcull(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        ch_idx: usize,
        chan_h: u32,
    ) {
        let spec = self.gr_global.zcull;
        if spec.size == 0 || self.channels[ch_idx].zcull_ctx_va != 0 {
            return;
        }
        let fail = |step: u64| {
            klog::record(
                b"GrZcSkip",
                u64::from(chan_h),
                step,
                spec.size as u64,
                ch_idx as u64,
            );
        };
        let slot = self.channels[ch_idx].va_slot;
        let va =
            nv_win_core::wddm_state::zcull_slot(KMD_ZCULL_VA_BASE, KMD_ZCULL_VA_END, spec, slot);
        let Some(va) = va else {
            return fail(1);
        };
        // The image starts zeroed, as the system pages of the first
        // implementation did. What 621.47 leaves in a fresh image is not
        // derived.
        let Some(pa) = (unsafe { self.own_image(bar0, spec.size, spec.alignment) }) else {
            return fail(2);
        };
        self.channels[ch_idx].zcull_fb = pa;
        let Some(span) = Span::vram(va, pa, spec.size) else {
            return fail(4);
        };
        if unsafe { self.vaspaces[va_idx].map_private(&[span]) }.is_none() {
            return fail(5);
        }
        self.channels[ch_idx].zcull_ctx_va = va;
        flush_pages(bar0);
        let client = gsp.static_info.internal_client;
        let mut params = nv_win_core::wddm_state::zcull_bind_params(client, chan_h, va);
        let result = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            gsp.static_info.internal_subdevice,
            CTRL_INTERNAL_GR_CTXSW_ZCULL_BIND,
            &mut params,
        );
        let ok = matches!(result, Ok(NvStatus::OK));
        self.channels[ch_idx].zcull_bound = ok;
        klog::record(
            if ok { b"GrZcOk" } else { b"GrZcErr" },
            u64::from(chan_h),
            va,
            pa,
            u64::from(result.unwrap_or_else(|e| e).0),
        );
    }

    /// Lets the engine stop the compute shaders of the group `tsg_h` at any instruction (compute instruction level preemption),
    /// as 621.47 does for the streams of CUDA (140e74250). Without it a program that is ended in the middle of a long shader goes
    /// only when GSP-RM has reset the engine. When GSP-RM refuses, the channel works as before.
    #[inline(never)]
    fn make_interruptible(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        tsg_h: u32,
    ) -> bool {
        const FLAGS_CILP_SET: u32 = 1;
        const MODE_INSTRUCTION: u32 = 2;
        let bytes = self.gr_global.compute_preempt;
        let status = if bytes == 0 {
            let client = gsp.static_info.internal_client;
            let mut params = [0u8; 0x70];
            params[0x00..0x04].copy_from_slice(&FLAGS_CILP_SET.to_le_bytes());
            params[0x04..0x08].copy_from_slice(&client.to_le_bytes());
            params[0x08..0x0c].copy_from_slice(&tsg_h.to_le_bytes());
            params[0x5c..0x60].copy_from_slice(&MODE_INSTRUCTION.to_le_bytes());
            let result = gsp.forward_rm_control_obj_live(
                bar0,
                client,
                gsp.static_info.internal_subdevice,
                CTRL_INTERNAL_GR_CTXSW_PREEMPTION_BIND,
                &mut params,
            );
            result.unwrap_or_else(|e| e).0
        } else {
            // This GPU keeps them in a buffer of its own, and nobody has made one.
            u32::MAX
        };
        // `CtxCilp`: group, status of GSP-RM (all ones: not asked), bytes that a buffer would need.
        klog::record(
            b"CtxCilp",
            u64::from(tsg_h),
            u64::from(status),
            bytes as u64,
            0,
        );
        status == 0
    }

    /// The KMD owns these mappings. Bind the channel after creating
    /// its objects, before scheduling. No physical page is reinitialized.
    #[inline(never)]
    fn bind_gr_channel(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        channel: u32,
        main_va: u64,
        patch_va: u64,
    ) -> Option<()> {
        let mut packet = GrPromotion::new(
            &mut self.rpc_buf,
            0,
            gsp.static_info.internal_client,
            channel,
        )?;
        packet.add(0, None, Some(main_va))?;
        packet.add(
            2,
            None,
            (self.gr_global.patch_size != 0).then_some(patch_va),
        )?;
        let mappings = &self.vaspaces[va_idx].global_gr_vas;
        if self
            .gr_global
            .specs
            .iter()
            .zip(mappings)
            .any(|(s, va)| (s.size != 0) != (*va != 0))
        {
            return None;
        }
        packet.bind_globals(self.gr_global.initialized, mappings)?;
        Self::send_promotion(gsp, bar0, packet, channel, 2)
    }

    /// Context buffer, engine object and address binding of a video channel, in the order
    /// of `kflcnAllocContext` and `nvGpuOpsBindChannelResources` (open-gpu-kernel-modules
    /// 620.85.02). Everything created here stays reachable from the channel, so a partial
    /// start is torn down with it.
    #[inline(never)]
    unsafe fn start_video_engine(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        ch_idx: usize,
        chan_h: u32,
        engine: nv_win_core::rmapi::VideoEngine,
    ) -> Option<()> {
        use nv_win_core::wddm_state::{falcon_context, falcon_promotion};
        let client = gsp.static_info.internal_client;
        let subdevice = gsp.static_info.internal_subdevice;
        let log = |step: u64, status: u32| {
            klog::record(
                b"HwVid",
                u64::from(engine.id) | (u64::from(engine.class) << 16),
                step,
                u64::from(status),
                u64::from(chan_h),
            );
        };
        let code = |r: Result<NvStatus, NvStatus>| match r {
            Ok(s) => s.0,
            Err(e) => 0x8000_0000 | e.0,
        };
        let reply = &mut self.rpc_buf[..FALCON_INFO_BYTES];
        zero_slice(reply);
        let st = code(gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdevice,
            CTRL_GPU_GET_CONSTRUCTED_FALCON_INFO,
            reply,
        ));
        let row = falcon_context(reply, engine.falcon_descriptor());
        let (bytes, spaces) = row.unwrap_or((0, 0));
        klog::record(
            b"HwVidCx",
            u64::from(engine.falcon_descriptor()),
            u64::from(bytes),
            u64::from(spaces),
            u64::from(st),
        );
        if st != 0 || bytes == 0 || u64::from(bytes) > KMD_CH_GR_STRIDE {
            return None;
        }
        let pages = (bytes as usize).next_multiple_of(0x1000);
        let dma = unsafe { DmaAllocation::alloc_coherent(pages, DEFAULT_DMA_MAX_PHYS)? };
        let va = KMD_CH_GR_VA_BASE + self.channels[ch_idx].va_slot as u64 * KMD_CH_GR_STRIDE;
        let phys = dma.phys_addr();
        unsafe { self.vaspaces[va_idx].map_private(&[Span::falcon_context(va, &dma)?])? };
        let ch = &mut self.channels[ch_idx];
        ch.main_ctx_dma = Some(dma);
        ch.main_ctx_va = va;
        flush_pages(bar0);

        let packet = falcon_promotion(
            &mut self.rpc_buf,
            engine.id,
            client,
            chan_h,
            Some((phys, pages as u64)),
            None,
        )?;
        let st = code(gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdevice,
            CTRL_GPU_PROMOTE_CTX,
            packet,
        ));
        log(1, st);
        if st != 0 {
            return None;
        }

        let object = self.alloc_rm_handle();
        // NV_NVENC/NVDEC/OFA_ALLOCATION_PARAMETERS: size, prohibitMultipleInstances,
        // engineInstance.
        zero_slice(&mut self.rpc_buf[..12]);
        self.rpc_buf[..4].copy_from_slice(&12u32.to_le_bytes());
        self.rpc_buf[8..12].copy_from_slice(&engine.instance.to_le_bytes());
        let receipt = gsp.forward_rm_alloc_live(
            bar0,
            client,
            chan_h,
            object,
            engine.class,
            &mut self.rpc_buf[..12],
        );
        log(2, receipt.status().0);
        let ch = &mut self.channels[ch_idx];
        match receipt {
            AllocReceipt::Accepted => ch.copy_handle = object,
            AllocReceipt::Absent(_) => return None,
            _ => {
                ch.copy_handle = object;
                ch.owner = release::Owner::Unresolved;
                return None;
            }
        }

        let packet =
            falcon_promotion(&mut self.rpc_buf, engine.id, client, chan_h, None, Some(va))?;
        let st = code(gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdevice,
            CTRL_GPU_PROMOTE_CTX,
            packet,
        ));
        log(3, st);
        (st == 0).then_some(())
    }

    /// Resolve both runqueues once per live adapter under the GSP lock.
    #[inline(never)]
    fn gr_objects(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        chan_h: u32,
        role: GrRole,
        ch_idx: usize,
        objects: &mut GrObjects,
    ) -> Option<()> {
        let client = gsp.static_info.internal_client;
        if self.gr_partners.primary == 0 {
            if let Some(inventory) = gsp
                .r620_engines
                .as_ref()
                .filter(|inv| inv.associations_queried())
            {
                self.gr_partners = inventory.gr_partners()?;
            } else {
                let subdev = gsp.static_info.internal_subdevice;
                self.gr_partners = GrPartners::discover(&mut self.rpc_buf, |cmd, p| {
                    // Reuse the same ordered class inventory as KMT and RM.
                    if cmd == nv_win_core::rmapi::controls::cmd::NV2080_CTRL_CMD_GPU_GET_ENGINES_V2
                    {
                        if let Some(inv) = &gsp.r620_engines {
                            return inv.write(p) == NvStatus::OK;
                        }
                    }
                    let result = gsp.forward_rm_control_obj_live(bar0, client, subdev, cmd, p);
                    if !matches!(result, Ok(NvStatus::OK)) {
                        klog::record(
                            b"GrQuery",
                            u64::from(cmd),
                            p.len() as u64,
                            u64::from(result.unwrap_or_else(|e| e).0),
                            0,
                        );
                        return false;
                    }
                    true
                })?;
            }
        }
        objects.allocate(role, self.gr_partners, |class, engine, slot| {
            let h = self.alloc_rm_handle();
            // Flat R620 class parameters used by this GSP interface, as
            // verified by successful GB202 RM allocations before binding.
            zero_slice(&mut self.rpc_buf[..16]);
            let len = match class {
                CLASS_BLACKWELL_DMA_COPY_B => {
                    self.rpc_buf[..4].copy_from_slice(&1u32.to_le_bytes());
                    self.rpc_buf[4..8].copy_from_slice(&engine.to_le_bytes());
                    8
                }
                CLASS_FERMI_TWOD_A => 0,
                CLASS_BLACKWELL_COMPUTE_B
                | CLASS_BLACKWELL_B
                | CLASS_BLACKWELL_INLINE_TO_MEMORY => {
                    self.rpc_buf[..4].copy_from_slice(&2u32.to_le_bytes());
                    self.rpc_buf[8..12].copy_from_slice(&16u32.to_le_bytes());
                    16
                }
                _ => return None,
            };
            let result =
                gsp.forward_rm_alloc_live(bar0, client, chan_h, h, class, &mut self.rpc_buf[..len]);
            if !matches!(result, AllocReceipt::Absent(_)) {
                *slot = h;
            }
            if result == AllocReceipt::Accepted {
                Some(())
            } else {
                if matches!(result, AllocReceipt::Unresolved(_)) {
                    self.channels[ch_idx].owner = release::Owner::Unresolved;
                }
                klog::record(
                    b"GrObjErr",
                    u64::from(chan_h),
                    u64::from(class),
                    u64::from(engine),
                    u64::from(result.status().0),
                );
                None
            }
        })
    }

    /// Allocates the auxiliary `GR0` channels inside `tsg_h` before scheduling the group.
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
        mut members: u32,
        children: bool,
    ) -> u8 {
        let client = gsp.static_info.internal_client;
        let mut created = 0u8;
        // 0x141983625 allocates the producer before attached child
        // channels. Bits 1..31 retain sparse logical descriptor numbers.
        while members != 0 {
            let bit = members.trailing_zeros() as usize;
            members &= members - 1;
            let s = if bit == 0 { GP_PRODUCER } else { bit - 1 };
            let (Some(inst), Some(userd), Some(mthd), Some(gp), Some(fpb), Some(sem)) = (
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
                unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS) },
                unsafe {
                    DmaAllocation::alloc_coherent(SIB_GPFIFO_RING_BYTES, DEFAULT_DMA_MAX_PHYS)
                },
                unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS) },
                unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
            ) else {
                break;
            };
            let Some((slot, base_va)) = self.vaspaces[va_idx].next_auxiliary() else {
                break;
            };
            let gp_va = base_va;
            let fpb_va = base_va + 0x8000;
            let sem_va = base_va + 0x1_8000;
            let (Some(a), Some(b), Some(c)) = (
                Span::dma(gp_va, &gp),
                Span::dma(fpb_va, &fpb),
                Span::dma(sem_va, &sem),
            ) else {
                break;
            };
            let va = &mut self.vaspaces[va_idx];
            if unsafe { va.map_private(&[a, b, c]) }.is_none() {
                break;
            }
            va.auxiliary[slot / 64] |= 1u64 << (slot % 64);
            let chan_h = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x178]);
            self.rpc_buf[0x08..0x10].copy_from_slice(&gp_va.to_le_bytes());
            self.rpc_buf[0x10..0x14].copy_from_slice(&sibling_capacity(s).to_le_bytes());
            // Standalone descriptors enter 0x141981ad0 directly at
            // 0x141983c06. Only the 0x141983820 constructor supplies
            // the role bits tested by 0x1419820bf.
            let role = if bit == 0 {
                GrRole::Producer
            } else if children {
                GrRole::Child
            } else {
                GrRole::Graphics
            };
            self.rpc_buf[0x88..0x8c].copy_from_slice(&ENGINE_GR0.to_le_bytes());
            write_mem_desc(&mut self.rpc_buf, 0x98, inst.phys_addr(), 0x1000);
            write_mem_desc(&mut self.rpc_buf, 0xb0, userd.phys_addr(), 0x200);
            write_mem_desc(&mut self.rpc_buf, 0xc8, inst.phys_addr(), 0x200);
            write_mem_desc(&mut self.rpc_buf, 0xe0, mthd.phys_addr(), 0x1_0000);
            let (flags, internal) = user_channel_flags(if children { 0x1000_0010 } else { 0 });
            self.rpc_buf[0x14..0x18].copy_from_slice(&flags.to_le_bytes());
            self.rpc_buf[0xfc..0x100].copy_from_slice(&internal.to_le_bytes());
            let r_ch = gsp.forward_rm_alloc_live(
                bar0,
                client,
                tsg_h,
                chan_h,
                CLASS_BLACKWELL_CHANNEL_GPFIFO_B,
                &mut self.rpc_buf[..0x178],
            );
            // Rejection still leaves the private aliases published.
            let sib = &mut self.channels[ch_idx].siblings[s];
            sib.gpfifo_va = gp_va;
            sib.gpfifo_dma = Some(gp);
            sib.fence_pb_dma = Some(fpb);
            sib.sem_dma = Some(sem);
            if matches!(r_ch, AllocReceipt::Absent(_)) {
                break;
            }
            if matches!(r_ch, AllocReceipt::Unresolved(_)) {
                self.channels[ch_idx].owner = release::Owner::Unresolved;
            }
            let sib = &mut self.channels[ch_idx].siblings[s];
            sib.ready = false;
            sib.chan_handle = chan_h;
            sib.work_submit_token = 0;
            sib.gp_put = 0;
            sib.fence_pb_va = fpb_va;
            sib.sem_va = sem_va;
            sib.submitted_fence.clear();
            sib.sem_cpu_va.store(0, Ordering::Release);
            sib.instance_dma = Some(inst);
            sib.userd_dma = Some(userd);
            sib.mthdbuf_dma = Some(mthd);
            if let Some(fpb) = &mut sib.fence_pb_dma {
                unsafe { ptr::write_volatile(fpb.as_mut_ptr().add(0x40).cast::<u32>(), u32::MAX) };
            }
            if r_ch != AllocReceipt::Accepted {
                break;
            }
            // Shared backing is already initialized by the TSG owner.
            flush_pages(bar0);
            let mut objects = GrObjects::default();
            let built = self.gr_objects(gsp, bar0, chan_h, role, ch_idx, &mut objects);
            let sib = &mut self.channels[ch_idx].siblings[s];
            sib.compute_handle = objects.compute;
            sib.gr3d_handle = objects.threed;
            sib.twod_handle = objects.twod;
            sib.i2m_handle = objects.inline;
            sib.i2m_class = if objects.inline != 0 {
                CLASS_BLACKWELL_INLINE_TO_MEMORY
            } else {
                0
            };
            sib.grce_handle = objects.copy;
            if built.is_none()
                || self
                    .bind_gr_channel(gsp, bar0, va_idx, chan_h, main_va, patch_va)
                    .is_none()
            {
                break;
            }
            // 14198220a invokes 14197fa50 inside the constructor. Do
            // not visit the next member on failure. Storage order is
            // independent of construction order (producer lives last).
            let Some(token) = Self::submit_token(gsp, bar0, ENGINE_GR0, chan_h) else {
                break;
            };
            self.channels[ch_idx].siblings[s].work_submit_token = token;
            created += 1;
        }
        flush_pages(bar0);
        created
    }

    /// C36F0108 is mandatory for this capability-43 path (14197fc49).
    /// Keep transport failure distinct from a status returned by RM.
    #[inline(never)]
    fn submit_token(
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        engine: u32,
        channel: u32,
    ) -> Option<u32> {
        let mut bytes = [0u8; 4];
        let result = gsp.forward_rm_control_obj_live(
            bar0,
            gsp.static_info.internal_client,
            channel,
            CTRL_CHAN_GET_WORK_SUBMIT_TOKEN,
            &mut bytes,
        );
        let token = u32::from_le_bytes(bytes);
        if !matches!(result, Ok(NvStatus::OK)) || token == 0 {
            return None;
        }
        // The id may have belonged to a channel that failed. Reports on that one came before this reply.
        gsp.channel_errors.clear(engine, token);
        Some(token)
    }

    /// One enable for the current shared group. For the compact copy
    /// path 1418a7629..7687 sets F12 and 141982310 selects the command.
    /// Ordinary graphics also has a late enable at 141983c62, including
    /// when the additional channel list is empty.
    #[inline(never)]
    fn enable_group(
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        channel: u32,
        group: u32,
        node: u32,
    ) -> bool {
        let Some((descriptor, options)) = nv_win_core::rmapi::schedule_descriptor(node) else {
            return false;
        };
        let schedule = nv_win_core::scheduler::schedule::Schedule {
            channel,
            group,
            flags: 1 << 12,
            descriptor,
            options,
        };
        let client = gsp.static_info.internal_client;
        let status = schedule.issue(|obj, cmd, p| {
            let r = gsp.forward_rm_control_obj_live(bar0, client, obj, cmd, p);
            klog::record(
                b"HwEn",
                u64::from(obj),
                u64::from(cmd),
                u64::from(p[0]) | (u64::from(p[1]) << 8) | (u64::from(p[2]) << 16),
                match r {
                    Ok(s) => u64::from(s.0),
                    Err(e) => u64::from(0x8000_0000 | e.0),
                },
            );
            r
        });
        if status.is_none() {
            klog::record(
                b"HwEn",
                u64::from(group),
                0,
                u64::from(descriptor),
                0xffff_ffff,
            );
        }
        // This provider submits to firmware directly. A failed or absent
        // enable is no evidence of runnable hardware. Retain ownership.
        matches!(status, Some(Ok(NvStatus::OK)))
    }

    /// Initialize members only after the parent group is enabled.
    #[inline(never)]
    unsafe fn init_gr0_siblings(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        num_siblings: u8,
    ) -> bool {
        let mut ok_cnt = 0u32;
        let mut s = 0usize;
        while s < GR0_SIBLING_COUNT {
            let sib = &mut self.channels[ch_idx].siblings[s];
            if sib.chan_handle == 0 {
                s += 1;
                continue;
            }
            sib.ready = sib.work_submit_token != 0;
            if sib.ready {
                let mut init_gp = 0u64;
                if let Some(ref mut fpb) = sib.fence_pb_dma {
                    const INIT_OFF: usize = 0xFF00;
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
                        push_set_obj(0, CLASS_BLACKWELL_B);
                    }
                    if sib.compute_handle != 0 {
                        push_set_obj(1, CLASS_BLACKWELL_COMPUTE_B);
                    }
                    if sib.i2m_handle != 0 && sib.i2m_class != 0 {
                        push_set_obj(2, sib.i2m_class);
                    }
                    if sib.twod_handle != 0 {
                        push_set_obj(3, CLASS_FERMI_TWOD_A);
                    }
                    if sib.grce_handle != 0 {
                        push_set_obj(4, CLASS_BLACKWELL_DMA_COPY_B);
                    }
                    if sib.compute_handle != 0 {
                        // Exact stock nvlddmkm.sys 0x140e59341: NVCDC0_SET_NOTIFY_A (subch 1, method 0x0104, count=2)
                        let notify_va = sib.sem_va.wrapping_add(0x200);
                        unsafe {
                            ptr::write_volatile(p.add(nw), 0x2002_2041);
                            ptr::write_volatile(p.add(nw + 1), (notify_va >> 32) as u32);
                            ptr::write_volatile(p.add(nw + 2), notify_va as u32);
                        }
                        nw += 3;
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
                if let Some(ref mut sem) = self.channels[ch_idx].siblings[s].sem_dma {
                    let p = sem.as_mut_ptr().cast::<u64>();
                    unsafe { ptr::write_volatile(p, 0) };
                    fence(Ordering::SeqCst);
                    self.channels[ch_idx].siblings[s]
                        .sem_cpu_va
                        .store(p as u64, Ordering::Release);
                }
                if init_gp != 0 {
                    let sib = &mut self.channels[ch_idx].siblings[s];
                    if let (Some(ref mut gpfifo), Some(ref mut userd)) =
                        (sib.gpfifo_dma.as_mut(), sib.userd_dma.as_mut())
                    {
                        let gp_ptr = gpfifo.as_mut_ptr().cast::<u64>();
                        let put = sib.gp_put;
                        unsafe {
                            ptr::write_volatile(
                                gp_ptr.add((put & (sibling_capacity(s) - 1)) as usize),
                                init_gp,
                            );
                        }
                        let new_put = (put + 1) & (sibling_capacity(s) - 1);
                        sib.gp_put = new_put;
                        fence(Ordering::SeqCst);
                        unsafe {
                            ptr::write_volatile(
                                userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                                new_put,
                            );
                        }
                        fence(Ordering::SeqCst);
                        bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, sib.work_submit_token);
                        ok_cnt += 1;
                    }
                }
            }
            s += 1;
        }
        ok_cnt == u32::from(num_siblings)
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
        record: u32,
        tsg_sync: Option<GpSync>,
        staged: u32,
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
        if let Some(gate) = tsg_sync {
            let acq_off = gp_sync_offset(record);
            let acq_ptr = unsafe { fence_pb.as_mut_ptr().add(acq_off).cast::<u32>() };
            for (i, v) in gate.words(true).into_iter().enumerate() {
                unsafe { ptr::write_volatile(acq_ptr.add(i), v) };
            }
            let acq_va = sib.fence_pb_va + (acq_off as u64);
            if let Ok(gp_acq) =
                GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, acq_va, 24, false)
            {
                unsafe {
                    ptr::write_volatile(
                        gp_ptr.add((put & (sibling_capacity(s) - 1)) as usize),
                        gp_acq.0,
                    )
                };
                put = (put + 1) & (sibling_capacity(s) - 1);
            }
        }
        put = (put + staged) & (sibling_capacity(s) - 1);
        for &entry in entries {
            if entry != 0 {
                unsafe {
                    ptr::write_volatile(
                        gp_ptr.add((put & (sibling_capacity(s) - 1)) as usize),
                        entry,
                    )
                };
                put = (put + 1) & (sibling_capacity(s) - 1);
            }
        }
        let slot_off = gp_completion_offset(record);
        let pb_ptr =
            unsafe { progress_before_completion(fence_pb, slot_off, sib.fence_pb_va, put) };
        unsafe {
            ptr::write_volatile(pb_ptr.add(0), 0x2005_0017);
            ptr::write_volatile(pb_ptr.add(1), sib.sem_va as u32);
            ptr::write_volatile(pb_ptr.add(2), (sib.sem_va >> 32) as u32);
            ptr::write_volatile(pb_ptr.add(3), fence_id);
            ptr::write_volatile(pb_ptr.add(4), 0);
            // 32-bit RELEASE | WFI so sibling work completes before fence signals
            ptr::write_volatile(pb_ptr.add(5), 0x0010_0001);
            // NON_STALL_INTERRUPT: the sibling may be the last one of its job to finish.
            ptr::write_volatile(pb_ptr.add(6), 0x2001_0008);
            ptr::write_volatile(pb_ptr.add(7), 0);
        }
        let pb_va = sib.fence_pb_va + (slot_off as u64);
        if let Ok(gp_fence) =
            GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 56, false)
        {
            unsafe {
                ptr::write_volatile(
                    gp_ptr.add((put & (sibling_capacity(s) - 1)) as usize),
                    gp_fence.0,
                )
            };
            put = (put + 1) & (sibling_capacity(s) - 1);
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
    #[allow(dead_code)]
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
        let record = self.channels[ch_idx].next_record();
        unsafe { self.ring_sibling_slice(bar0, ch_idx, s, slice, fence_id, record, None, 0) };
    }

    /// Read the scheduled channel under gsp_lock. Slot identity and
    /// backing must both match. An 1813 response alone is insufficient.
    #[inline(never)]
    pub fn installed_directory(
        &self,
        index: usize,
    ) -> Option<nv_win_core::wddm_state::directory::Installed> {
        let ch = self.channels.get(index)?;
        let va = self.vaspaces.get(ch.vaspace_idx)?;
        if !ch.in_use
            || !ch.ready
            || ch.work_submit_token == 0
            || !va.attached()
            || !ch.tracking_backed(va, ch.va_slot)
        {
            return None;
        }
        let instance = ch.instance_dma.as_ref()?;
        if instance.size() < 0x208 {
            return None;
        }
        // The live, coherent instance is page aligned. Sample both
        // halves of RAMIN.PAGE_DIR_BASE as a single aligned field.
        let pdb = unsafe { ptr::read_volatile(instance.as_ptr().add(0x200).cast::<u64>()) };
        nv_win_core::wddm_state::directory::Installed::coherent(
            va.root_pd2_pa,
            ch.vaspace_idx,
            va.pd4_dma.as_ref()?.phys_addr(),
            pdb,
            ch.fence_pb_va,
        )
    }

    /// Called under gsp_lock after withdrawing the channel from the
    /// producer. No new references can appear on a detached VA space.
    /// The next bind reaps slots that finish asynchronously.
    #[inline(never)]
    pub(crate) fn reclaim_directory(
        &mut self,
        slot: usize,
        retained: Directories,
        gsp: Option<&mut GspRuntimeSession>,
        bar0: &mut MappedBar0,
    ) {
        let Some(va) = self.vaspaces.get_mut(slot) else {
            return;
        };
        if !va.in_use
            || self
                .channels
                .iter()
                .any(|ch| ch.in_use && ch.vaspace_idx == slot)
        {
            return;
        }
        // A pending ALLOC still owns the key. It cannot be replaced or
        // released until the original registration has a known outcome.
        if va.uncertain_owner {
            return;
        }
        // PD2 can be recycled by Windows before an older CE invalidate
        // retires. Detach this key even if RM is temporarily unavailable.
        va.root_pd2_pa = 0;
        if retained & (1 << slot) != 0 {
            return;
        }
        if !va.release_directory(gsp, bar0) {
            return;
        }
        va.pd_bound = false;
        va.pd4_dma.take();
        va.pd3_dma.take();
        va.kmd_pd1_dma.take();
        va.kmd_pd0_dma.take();
        va.kmd_pt_dma.take();
        va.umd_provider_dma.take();
        for pt in &mut va.kmd_gr_pts {
            pt.take();
        }
        // The released directory no longer contains any private leaves.
        for slot in &mut va.private {
            slot.take();
        }
        va.auxiliary.fill(0);
        va.paging_backing.retire();
        va.paging = primary::Source::Absent;
        va.paging_aliases_mapped = false;
        va.global_gr_vas = [0; GR_GLOBAL_COUNT];
        va.next_gr_va = KMD_GR_VA_BASE;
        va.in_use = false;
    }

    /// Ensures the `HwVaSpace` has a live GSP-RM `FERMI_VASPACE_A` bound to `PD4 -> PD3 -> root_pd2_pa`.
    #[inline(never)]
    pub unsafe fn bind_vaspace_live(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        root_pd2_pa: u64,
        retained: Directories,
        root_ap: Aperture,
    ) -> Option<usize> {
        // A new 90F1 must have the same client and Device required by
        // owned_by on reuse and FREE. Check before reclaiming any slot.
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        if !gsp.ready || client == 0 || device == 0 || root_ap != Aperture::SystemCoherent {
            return None;
        }
        for v in 0..MAX_HW_VASPACES {
            self.reclaim_directory(v, retained, Some(gsp), bar0);
        }
        let idx = unsafe { self.get_or_create_vaspace(root_pd2_pa)? };
        let va = &self.vaspaces[idx];
        if va.gsp_vaspace_handle != 0 && !va.owned_by(client, device) {
            return None;
        }
        let pde3 = encode_pde_v3(root_pd2_pa, root_ap, true).ok()?;
        let pd3 = self.vaspaces[idx].pd3_dma.as_mut()?;
        unsafe { ptr::write_volatile(pd3.as_mut_ptr().cast::<u64>(), pde3) };
        fence(Ordering::SeqCst);

        // 1. Allocate externally owned FERMI_VASPACE_A (0x90f1) if not yet allocated: the one made ahead, if there is one.
        if self.vaspaces[idx].gsp_vaspace_handle == 0
            && let Some(va_h) = self.spare.take(client, device)
        {
            self.vaspaces[idx].record_directory(client, device, va_h);
        }
        if self.vaspaces[idx].gsp_vaspace_handle == 0 {
            let va_h = self.alloc_rm_handle();
            spare::fill(&mut self.rpc_buf[..spare::PARAMS]);
            let res = gsp.forward_rm_alloc_live(
                bar0,
                client,
                device,
                va_h,
                CLASS_FERMI_VASPACE_A,
                &mut self.rpc_buf[..spare::PARAMS],
            );
            let st_raw = res.status().0;
            klog::record(
                b"HwVaAl",
                u64::from(va_h),
                u64::from(st_raw),
                root_pd2_pa,
                root_pd2_pa >> 32,
            );
            if matches!(res, AllocReceipt::Absent(_)) {
                return None;
            }
            let va = &mut self.vaspaces[idx];
            va.record_directory(client, device, va_h);
            if matches!(res, AllocReceipt::Unresolved(_)) {
                va.uncertain_owner = true;
                return None;
            }
        }

        // 2. Bind PD4 PA via NV0080_CTRL_CMD_DMA_SET_PAGE_DIRECTORY (0x0080_1813).
        if !self.vaspaces[idx].pd_bound {
            let pd4_pa = self.vaspaces[idx].pd4_dma.as_ref()?.phys_addr();
            let va_h = self.vaspaces[idx].gsp_vaspace_handle;
            zero_slice(&mut self.rpc_buf[..0x20]);
            // +0x00 physAddress = pd4_pa
            self.rpc_buf[0x00..0x08].copy_from_slice(&pd4_pa.to_le_bytes());
            // +0x08 numEntries = 2 (Ver3 PD4)
            self.rpc_buf[0x08..0x0c].copy_from_slice(&2u32.to_le_bytes());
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
            } else {
                return None;
            }
        }
        Some(idx)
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
        ChannelWish {
            members,
            children,
            interruptible,
        }: ChannelWish,
    ) -> Option<usize> {
        if !gsp.ready || context_handle == 0 || va_idx >= MAX_HW_VASPACES {
            return None;
        }
        // 14197f14b, 140e4a44b and 14197fbc3 consume the same
        // descriptor engine. Resolve it before allocating or mapping DMA.
        let route = nv_win_core::rmapi::channel_engine(node_ordinal, gsp.r620_engines.as_ref())?;
        let engine_type = route.id();
        let va = &self.vaspaces[va_idx];
        if !va.attached() {
            return None;
        }
        for (i, ch) in self.slots().iter().enumerate() {
            if ch.in_use && ch.context_handle == context_handle {
                let registered = matches!(ch.owner, release::Owner::Registered { .. });
                return (ch.ready
                    && ch.vaspace_idx == va_idx
                    && ch.node_ordinal == node_ordinal
                    && ch.matches_session(va, gsp)
                    && (!registered || members == 0))
                    .then_some(i);
            }
        }
        let va_h = va.gsp_vaspace_handle;
        if !va.owned_by(
            gsp.static_info.internal_client,
            gsp.static_info.internal_device,
        ) {
            return None;
        }
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        let service = if node_ordinal == nv_win_core::wddm_state::PAGING_NODE
            && !matches!(va.paging, primary::Source::Absent)
        {
            // Dedicated service, single physical member. Never let another
            // producer race the same semaphore or reuse an old creation.
            if members != 0
                || va.paging_backing.slot().is_some()
                || self
                    .channels
                    .iter()
                    .any(|c| c.in_use && c.node_ordinal == node_ordinal)
                || !matches!(route, nv_win_core::rmapi::ChannelEngine::Copy(_))
            {
                return None;
            }
            Some(va.paging.get(client, va_h)?.geometry()?)
        } else {
            None
        };
        let Some(ch_idx) = self.channels.iter().position(|c| !c.in_use) else {
            // `HwNoSlot`: context, node. It gets no channel, and its work is lost.
            klog::record(
                b"HwNoSlot",
                u64::from(context_handle),
                u64::from(node_ordinal),
                0,
                0,
            );
            return None;
        };
        self.peak.fetch_max(ch_idx as u32 + 1, Ordering::AcqRel);
        let slot = (0..MAX_VA_CHANNELS)
            .find(|&i| va.private[i].is_none() && va.paging_backing.slot() != Some(i))?;

        let instance_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let userd_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let mthdbuf_dma = unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS)? };
        let err_notif_dma = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let ch_va_base = private_pb_base(slot);
        // Fixed VA slot stride. The GP capacity and the mapped extent
        // are separate properties, determined before the allocation RPC.
        let gpfifo_va = primary_gp_base(slot);
        let (gpfifo_dma, fence_pb_dma, sem_dma, fence_pb_va, sem_va, entries) = if let Some(g) =
            service
        {
            unsafe { self.map_paging_queue(va_idx, slot, gpfifo_va, g.allocation as usize)? };
            (
                None,
                None,
                None,
                gpfifo_va + u64::from(g.tracking),
                0,
                g.entries,
            )
        } else {
            let gp =
                unsafe { DmaAllocation::alloc_coherent(GPFIFO_RING_BYTES, DEFAULT_DMA_MAX_PHYS)? };
            let pb = unsafe { DmaAllocation::alloc_coherent(0x1_f000, DEFAULT_DMA_MAX_PHYS)? };
            let sem = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
            let sem_va = ch_va_base + 0x1_f000;
            let reservation = private::Reservation::new()?;
            let va = &mut self.vaspaces[va_idx];
            unsafe {
                va.map_private(&[
                    Span::dma(gpfifo_va, &gp)?,
                    Span::dma(ch_va_base, &pb)?,
                    Span::dma(sem_va, &sem)?,
                ])?;
            }
            va.private[slot] = Some(reservation);
            (
                Some(gp),
                Some(pb),
                Some(sem),
                ch_va_base,
                sem_va,
                GPFIFO_ENTRIES,
            )
        };
        // Install ownership before the first ALLOC. Until there is a
        // confirmed reply, neither scheduling nor destruction is allowed.
        let ch = &mut self.channels[ch_idx];
        ch.in_use = true;
        ch.va_slot = slot;
        ch.owner = release::Owner::Unresolved;
        ch.ready = false;
        ch.process = 0;
        ch.stopping.store(STOP_NONE, Ordering::Release);
        ch.place.store(0, Ordering::Release);
        ch.interruptible = false;
        ch.trial_muted.store(0, Ordering::Relaxed);
        ch.submissions.store(0, Ordering::Relaxed);
        ch.context_handle = context_handle;
        ch.node_ordinal = node_ordinal;
        ch.engine_type = engine_type;
        ch.vaspace_idx = va_idx;
        ch.rm_client = client;
        ch.gp_put = 0;
        ch.record = 0;
        ch.gpfifo_va = gpfifo_va;
        ch.fence_pb_va = fence_pb_va;
        ch.sem_va = sem_va;
        ch.pb0_ring_base = 0;
        ch.pending_sib_mask.store(0, Ordering::Release);
        ch.instance_dma = Some(instance_dma);
        ch.userd_dma = Some(userd_dma);
        ch.mthdbuf_dma = Some(mthdbuf_dma);
        ch.err_notif_dma = Some(err_notif_dma);
        ch.gpfifo_dma = gpfifo_dma;
        ch.fence_pb_dma = fence_pb_dma;
        ch.sem_dma = sem_dma;
        if let Some(ref mut pb) = ch.fence_pb_dma {
            unsafe { ptr::write_volatile(pb.as_mut_ptr().add(0x40).cast::<u32>(), u32::MAX) };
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
        let st_tsg = res_tsg.status().0;
        klog::record(
            b"HwTsg",
            u64::from(context_handle),
            u64::from(engine_type),
            u64::from(tsg_h),
            u64::from(st_tsg),
        );
        let ch = &mut self.channels[ch_idx];
        if matches!(res_tsg, AllocReceipt::Absent(_)) {
            unsafe { self.give_back_slot(bar0, ch_idx) };
            return None;
        }
        ch.tsg_handle = tsg_h;
        if res_tsg != AllocReceipt::Accepted {
            return None;
        }

        // 2. Allocate Channel (BLACKWELL_CHANNEL_GPFIFO_B 0xca6f, 0x178 B) under TSG.
        let chan_h = self.alloc_rm_handle();
        zero_slice(&mut self.rpc_buf[..0x178]);
        self.rpc_buf[0x08..0x10].copy_from_slice(&gpfifo_va.to_le_bytes());
        self.rpc_buf[0x10..0x14].copy_from_slice(&entries.to_le_bytes());
        self.rpc_buf[0x88..0x8c].copy_from_slice(&engine_type.to_le_bytes());
        let ch = &self.channels[ch_idx];
        let instance_dma = ch.instance_dma.as_ref()?;
        let userd_dma = ch.userd_dma.as_ref()?;
        let mthdbuf_dma = ch.mthdbuf_dma.as_ref()?;
        // Physical memory descriptors for GSP-RM client mode
        write_mem_desc(&mut self.rpc_buf, 0x98, instance_dma.phys_addr(), 0x1000);
        write_mem_desc(&mut self.rpc_buf, 0xb0, userd_dma.phys_addr(), 0x200);
        write_mem_desc(&mut self.rpc_buf, 0xc8, instance_dma.phys_addr(), 0x200);
        write_mem_desc(&mut self.rpc_buf, 0xe0, mthdbuf_dma.phys_addr(), 0x1_0000);
        let (flags, internal) = if node_ordinal == nv_win_core::wddm_state::PAGING_NODE {
            kernel_channel_flags(0)
        } else {
            user_channel_flags(0)
        };
        self.rpc_buf[0x14..0x18].copy_from_slice(&flags.to_le_bytes());
        self.rpc_buf[0xfc..0x100].copy_from_slice(&internal.to_le_bytes());

        let res_ch = gsp.forward_rm_alloc_live(
            bar0,
            client,
            tsg_h,
            chan_h,
            CLASS_BLACKWELL_CHANNEL_GPFIFO_B,
            &mut self.rpc_buf[..0x178],
        );
        let st_ch = res_ch.status().0;
        let class_output = u32::from_le_bytes(self.rpc_buf[0x8c..0x90].try_into().unwrap());
        klog::record(
            b"HwCh",
            u64::from(context_handle),
            u64::from(chan_h),
            u64::from(class_output),
            u64::from(st_ch),
        );
        let ch = &mut self.channels[ch_idx];
        if matches!(res_ch, AllocReceipt::Absent(_)) {
            if ch.rollback_start(gsp, bar0) {
                unsafe { self.give_back_slot(bar0, ch_idx) };
            }
            return None;
        }
        ch.chan_handle = chan_h;
        if res_ch != AllocReceipt::Accepted {
            return None;
        }
        ch.class_output = class_output;
        ch.owner = if service.is_some() {
            release::Owner::Registered { device }
        } else {
            release::Owner::Ordinary {
                device,
                subdevice: gsp.static_info.internal_subdevice,
            }
        };

        // 3. Allocate engine class objects on the channel.
        let primary_token;
        let mut objects = primary::StartObjects::NEW;
        let mut num_siblings: u8 = 0;
        if route == nv_win_core::rmapi::ChannelEngine::Graphics {
            // The parent of each graphics object is the channel, one
            // level below its TSG (621.01 0x1405b3d26..0x1405b3d36).
            let (main, patch, main_ctx_va, patch_ctx_va, promoted) =
                unsafe { self.promote_gr_channel_ctx(gsp, bar0, va_idx, ch_idx, chan_h)? };
            let ch = &mut self.channels[ch_idx];
            ch.main_ctx_dma = main;
            ch.patch_ctx_dma = patch;
            ch.main_ctx_va = main_ctx_va;
            ch.patch_ctx_va = patch_ctx_va;
            if !promoted {
                return None;
            }
            let mut gr = GrObjects::default();
            let built = self.gr_objects(gsp, bar0, chan_h, GrRole::Graphics, ch_idx, &mut gr);
            let ch = &mut self.channels[ch_idx];
            ch.compute_handle = gr.compute;
            ch.gr3d_handle = gr.threed;
            ch.i2m_handle = gr.inline;
            ch.twod_handle = gr.twod;
            ch.copy_handle = gr.copy;
            built?;
            self.bind_gr_channel(gsp, bar0, va_idx, chan_h, main_ctx_va, patch_ctx_va)?;
            if interruptible {
                // A program of CUDA, which draws nothing.
                let interruptible = self.make_interruptible(gsp, bar0, tsg_h);
                self.channels[ch_idx].interruptible = interruptible;
            } else {
                unsafe { self.bind_gr_zcull(gsp, bar0, va_idx, ch_idx, chan_h) };
            }
            // 140e0f091..af: complete primary setup before v168.
            primary_token = Self::submit_token(gsp, bar0, engine_type, chan_h);
            if primary_token.is_some() && members != 0 {
                num_siblings = unsafe {
                    self.alloc_gr0_siblings(
                        gsp,
                        bar0,
                        va_idx,
                        ch_idx,
                        tsg_h,
                        main_ctx_va,
                        patch_ctx_va,
                        members,
                        children,
                    )
                };
            }
        } else if let nv_win_core::rmapi::ChannelEngine::Video(engine) = route {
            unsafe { self.start_video_engine(gsp, bar0, va_idx, ch_idx, chan_h, engine)? };
            primary_token = Self::submit_token(gsp, bar0, engine_type, chan_h);
        } else if service.is_some() && !self.vaspaces[va_idx].paging.software(chan_h, &mut objects)
        {
            // Preserve the channel and any created child for reverse teardown.
            self.channels[ch_idx].software_handle = objects.software;
            return None;
        } else {
            let h_ce = self.alloc_rm_handle();
            zero_slice(&mut self.rpc_buf[..0x08]);
            // NVB0B5_ALLOCATION_PARAMETERS: version 1 and the descriptor engine
            self.rpc_buf[0x00..0x04].copy_from_slice(&1u32.to_le_bytes());
            self.rpc_buf[0x04..0x08].copy_from_slice(&engine_type.to_le_bytes());
            let r_ce = gsp.forward_rm_alloc_live(
                bar0,
                client,
                chan_h,
                h_ce,
                CLASS_BLACKWELL_DMA_COPY_B,
                &mut self.rpc_buf[..0x08],
            );
            let ch = &mut self.channels[ch_idx];
            ch.software_handle = objects.software;
            if r_ce != AllocReceipt::Accepted {
                klog::record(
                    b"GrObjErr",
                    u64::from(chan_h),
                    u64::from(CLASS_BLACKWELL_DMA_COPY_B),
                    u64::from(engine_type),
                    u64::from(r_ce.status().0),
                );
                if matches!(r_ce, AllocReceipt::Unresolved(_)) {
                    ch.copy_handle = h_ce;
                    ch.owner = release::Owner::Unresolved;
                } else if self.vaspaces[va_idx].paging.rollback(chan_h, &mut objects) {
                    ch.software_handle = 0;
                    if ch.rollback_start(gsp, bar0) {
                        unsafe { self.give_back_slot(bar0, ch_idx) };
                    }
                }
                return None;
            }
            ch.copy_handle = h_ce;
            primary_token = if service.is_none()
                || self.vaspaces[va_idx]
                    .paging
                    .copy(chan_h, h_ce, &mut objects)
            {
                Self::submit_token(gsp, bar0, engine_type, chan_h)
            } else {
                None
            };
        }

        // A partial construction must never schedule. Keep the owner
        // reachable for teardown while RM could still hold references.
        let complete = route != nv_win_core::rmapi::ChannelEngine::Graphics
            || u32::from(num_siblings) == members.count_ones();
        let ch = &mut self.channels[ch_idx];
        ch.ready = false;
        ch.work_submit_token = primary_token.unwrap_or(0);
        klog::record(
            b"HwTok",
            u64::from(ch.work_submit_token),
            gpfifo_va & 0xffff_ffff,
            gpfifo_va >> 32,
            u64::from(engine_type),
        );
        ch.num_siblings = num_siblings;
        // `HwIntr`: engine type, channel token, and NV_RAMFC_INTR_NOTIFY_CTRL (word 19 from GB100 on) as GSP-RM filled
        // it: the vector of the channel's NON_STALL_INTERRUPT.
        if let Some(instance) = ch.instance_dma.as_ref() {
            let word = unsafe { ptr::read_volatile(instance.as_ptr().cast::<u32>().add(19)) };
            klog::record(
                b"HwIntr",
                u64::from(engine_type),
                u64::from(ch.work_submit_token),
                u64::from(word),
                0,
            );
        }
        diag_fifo_table(gsp, bar0);

        // 14197F960 calls E30480 before 1982310. Resolve the registered
        // views and seed tracking before the group can start. The cold
        // producer stays owned but unavailable if direct enable fails.
        let provisioned = primary_token.is_some() && complete;
        if provisioned && service.is_some() {
            let va = &self.vaspaces[va_idx];
            let view = va.paging.get(client, va_h)?;
            unsafe { view.attach(ch, va.paging_backing.get()?).ok()? };
        }
        if engine_type == 1 {
            diag_chram_point(bar0, ch.work_submit_token, 0, 0);
        }
        let enabled = provisioned && Self::enable_group(gsp, bar0, chan_h, tsg_h, node_ordinal);
        if engine_type == 1 {
            diag_chram_point(bar0, ch.work_submit_token, 1, 0);
        }
        // Measurement switch of build 2531, see `rmapi::trial_timeslice`.
        if enabled {
            let switch = TIMESLICE_TRIAL.load(Ordering::Relaxed);
            if let Some(us) = nv_win_core::rmapi::trial_timeslice(node_ordinal, switch) {
                let mut value = us.to_le_bytes();
                let client = gsp.static_info.internal_client;
                let status =
                    gsp.forward_rm_control_obj_live(bar0, client, tsg_h, 0xa06c_0103, &mut value);
                let code = match status {
                    Ok(s) => u64::from(s.0),
                    Err(e) => (1 << 63) | u64::from(e.0),
                };
                crate::klog::record(b"TsSet", u64::from(node_ordinal), us, code, 0);
            }
        }
        if service.is_some() {
            if !enabled {
                return None;
            }
            flush_pages(bar0);
            ch.start_service(bar0, engine_type, objects).ok()?;
            ch.ready = true;
            gsp.drain_events_to_klog(bar0);
            return Some(ch_idx);
        }
        ch.ready = enabled;
        if ch.ready {
            // Pre-bind standard NVIDIA WDDM subchannels via SET_OBJECT (method 0x0000) in the
            // reserved init slot of fence_pb_dma (+0xF80, 128 B), then run the 0x55aa WFI self-test.
            // Windows nvcuda64.dll assumes subchannels are pre-bound by KMD:
            //   subch 0 = 3D (0xce97), subch 1 = COMPUTE (0xcec0), subch 2 = I2M (0xa140),
            //   subch 3 = 2D (0x902d), subch 4 = COPY (0xcab5).
            let mut init_gp = [0u64; 1];
            let mut init_cnt = 0usize;
            if let Some(ref mut fpb) = self.channels[ch_idx].fence_pb_dma {
                const INIT_OFF: usize = 0x1_E800;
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
                    push_set_obj(0, CLASS_BLACKWELL_B);
                }
                if self.channels[ch_idx].compute_handle != 0 {
                    push_set_obj(1, CLASS_BLACKWELL_COMPUTE_B);
                }
                if self.channels[ch_idx].i2m_handle != 0 {
                    push_set_obj(2, CLASS_BLACKWELL_INLINE_TO_MEMORY);
                }
                if self.channels[ch_idx].twod_handle != 0 {
                    push_set_obj(3, CLASS_FERMI_TWOD_A);
                }
                if self.channels[ch_idx].copy_handle != 0 {
                    // Video streams address their engine through the same subchannel.
                    push_set_obj(
                        4,
                        match route {
                            nv_win_core::rmapi::ChannelEngine::Video(engine) => engine.class,
                            _ => CLASS_BLACKWELL_DMA_COPY_B,
                        },
                    );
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
            flush_pages(bar0);
            // Initialize sem_dma = 0 BEFORE ringing init_gp (SET_OBJECT) so hardware FIFO order
            // binds all subchannels before user fence_id=1 without any 0x55aa sentinel race or
            // 100ms blocking spin inside SubmitCommandVirtual.
            if let Some(ref mut sem) = self.channels[ch_idx].sem_dma {
                let p = sem.as_mut_ptr();
                unsafe { ptr::write_volatile(p.cast::<u64>(), 0) };
                fence(Ordering::SeqCst);
                self.channels[ch_idx].submitted_fence.clear();
                self.channels[ch_idx].notified_fence.clear();
                self.channels[ch_idx]
                    .pending_sib_mask
                    .store(0, Ordering::Release);
                self.channels[ch_idx]
                    .hung_logged
                    .store(0, Ordering::Release);
                self.channels[ch_idx]
                    .sem_cpu_va
                    .store(p as u64, Ordering::Release);
                self.active_channel_mask[ch_idx / 64]
                    .fetch_or(1u64 << (ch_idx % 64), Ordering::Release);
            }
            if init_cnt > 0 {
                let ch = &mut self.channels[ch_idx];
                if let (Some(ref mut gpfifo), Some(ref mut userd)) =
                    (ch.gpfifo_dma.as_mut(), ch.userd_dma.as_mut())
                {
                    let gp_ptr = gpfifo.as_mut_ptr().cast::<u64>();
                    let mut put = ch.gp_put;
                    for &e in &init_gp[..init_cnt] {
                        unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), e) };
                        put = (put + 1) & GPFIFO_MASK;
                    }
                    ch.gp_put = put;
                    fence(Ordering::SeqCst);
                    unsafe {
                        ptr::write_volatile(
                            userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                            put,
                        );
                    }
                    fence(Ordering::SeqCst);
                    let diag = engine_type == 1;
                    if diag {
                        diag_chram_point(bar0, ch.work_submit_token, 2, put);
                    }
                    bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, ch.work_submit_token);
                    if diag {
                        let rd = |u: &DmaAllocation| unsafe {
                            ptr::read_volatile(u.as_ptr().add(USERD_GP_GET as usize).cast::<u32>())
                        };
                        diag_chram_point(bar0, ch.work_submit_token, 3, rd(userd));
                    }
                }
            }
            gsp.drain_events_to_klog(bar0);
            if num_siblings > 0 && !unsafe { self.init_gr0_siblings(bar0, ch_idx, num_siblings) } {
                // Keep channel backing pinned until the context teardown.
                self.channels[ch_idx].ready = false;
                return None;
            }
            Some(ch_idx)
        } else {
            None
        }
    }

    /// Finds the active `HwChannel` index for `context_handle`.
    /// There is a channel for this context, working or not.
    pub fn has_channel(&self, context_handle: u32) -> bool {
        self.slots()
            .iter()
            .any(|c| c.in_use && c.context_handle == context_handle)
    }

    /// The slots that may have a channel: the ones behind them were never in use.
    pub fn slots(&self) -> &[HwChannel] {
        // The tests put their channels into the slots themselves.
        let peak = if cfg!(test) {
            MAX_HW_CHANNELS
        } else {
            self.peak.load(Ordering::Acquire) as usize
        };
        &self.channels[..peak]
    }

    /// Channel slots in use, for `IOCTL_NV_ADMIN_CHANNELS`. Little endian:
    /// - `u32` version (1), `u32` slots of the adapter, `u32` slots in
    ///   use, `u32` address spaces in use;
    /// - per slot in use, `SLOT_RECORD_BYTES`: `u32` slot, `u32` context,
    ///   `u32` creating process, `u32` submissions taken, `u8` node,
    ///   `u8` address space, `u8` slot in it, `u8` 1 when its `MAIN` image
    ///   is in video memory, `u8` ready, `u8` sibling channels, `u16` zero;
    /// - per address space in use, `VA_RECORD_BYTES`: `u8` index, `u8`
    ///   live channels, `u8` reserved private slots, `u8` zero, `u32`
    ///   RM handle.
    ///
    /// `None` when `out` cannot hold the report. The caller holds
    /// `exec_lock`, as every writer of the table does.
    pub fn slot_report(&self, out: &mut [u8]) -> Option<usize> {
        let live = self.channels.iter().filter(|c| c.in_use).count();
        let spaces = self.vaspaces.iter().filter(|v| v.in_use).count();
        let total = 16 + live * SLOT_RECORD_BYTES + spaces * VA_RECORD_BYTES;
        let out = out.get_mut(..total)?;
        let (head, body) = out.split_at_mut(16);
        for (dst, value) in
            head.chunks_exact_mut(4)
                .zip([1u32, MAX_HW_CHANNELS as u32, live as u32, spaces as u32])
        {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        let (slots, vas) = body.split_at_mut(live * SLOT_RECORD_BYTES);
        let in_use = self.channels.iter().enumerate().filter(|(_, c)| c.in_use);
        for (dst, (i, c)) in slots.chunks_exact_mut(SLOT_RECORD_BYTES).zip(in_use) {
            let words = [
                i as u32,
                c.context_handle,
                c.process as u32,
                c.submissions.load(Ordering::Relaxed),
            ];
            for (d, w) in dst.chunks_exact_mut(4).zip(words) {
                d.copy_from_slice(&w.to_le_bytes());
            }
            dst[16..].copy_from_slice(&[
                c.node_ordinal as u8,
                c.vaspace_idx as u8,
                c.va_slot as u8,
                u8::from(c.main_fb != 0),
                u8::from(c.ready),
                c.num_siblings,
                0,
                0,
            ]);
        }
        let in_use = self.vaspaces.iter().enumerate().filter(|(_, v)| v.in_use);
        for (dst, (i, v)) in vas.chunks_exact_mut(VA_RECORD_BYTES).zip(in_use) {
            let channels = self
                .channels
                .iter()
                .filter(|c| c.in_use && c.vaspace_idx == i)
                .count();
            let reserved = v.private.iter().filter(|p| p.is_some()).count();
            dst[..4].copy_from_slice(&[i as u8, channels.min(255) as u8, reserved as u8, 0]);
            dst[4..].copy_from_slice(&v.gsp_vaspace_handle.to_le_bytes());
        }
        Some(total)
    }

    /// Indices of the channels with a live semaphore, for the fence scan.
    /// Without any active bit every slot is visited.
    pub fn active_channels(&self) -> impl Iterator<Item = usize> + '_ {
        let any = self
            .active_channel_mask
            .iter()
            .any(|w| w.load(Ordering::Acquire) != 0);
        self.active_channel_mask
            .iter()
            .enumerate()
            .flat_map(move |(word, bits)| {
                let mut rem = if any {
                    bits.load(Ordering::Acquire)
                } else {
                    u64::MAX
                };
                core::iter::from_fn(move || {
                    if rem == 0 {
                        return None;
                    }
                    let bit = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    Some(word * 64 + bit)
                })
            })
    }

    #[inline(never)]
    pub fn find_channel(&self, context_handle: u32) -> Option<usize> {
        self.slots()
            .iter()
            .position(|c| c.in_use && c.ready && c.context_handle == context_handle)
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
        if self.channels[ch_idx].primary_bound() {
            return (0, 0, 0);
        }
        let record = self.channels[ch_idx].next_record();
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

        // GP progress release, OS fence release and non-stall interrupt.
        let slot_off = gp_completion_offset(record);
        let pb_ptr = unsafe { progress_before_completion(fence_pb, slot_off, ch.fence_pb_va, put) };
        unsafe {
            ptr::write_volatile(pb_ptr.add(0), 0x2005_0017);
            ptr::write_volatile(pb_ptr.add(1), ch.sem_va as u32);
            ptr::write_volatile(pb_ptr.add(2), (ch.sem_va >> 32) as u32);
            ptr::write_volatile(pb_ptr.add(3), fence_id);
            ptr::write_volatile(pb_ptr.add(4), 0);
            // Exact stock 32-bit RELEASE | WFI so sibling work completes before fence signals
            ptr::write_volatile(pb_ptr.add(5), 0x0010_0001);
            ptr::write_volatile(pb_ptr.add(6), 0x2001_0008);
            ptr::write_volatile(pb_ptr.add(7), 0);
        }

        let pb_va = ch.fence_pb_va + (slot_off as u64);
        if let Ok(gp_fence) =
            GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 56, false)
        {
            unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), gp_fence.0) };
            put = (put + 1) & GPFIFO_MASK;
        }
        ch.gp_put = put;
        fence(Ordering::SeqCst);

        // Publish USERD.GPPut (+0x8c) and ring GB202 BAR0 doorbell (0x00BB_0090).
        unsafe {
            ptr::write_volatile(
                userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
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
            unsafe { ptr::read_volatile(userd.as_ptr().add(USERD_GP_GET as usize).cast::<u32>()) };
        let gp_put_rd =
            unsafe { ptr::read_volatile(userd.as_ptr().add(USERD_GP_PUT as usize).cast::<u32>()) };
        let pb_get = unsafe { ptr::read_volatile(userd.as_ptr().add(0x44).cast::<u32>()) };
        let elapsed = now_us().saturating_sub(start);
        if cur_sem < target {
            klog::record(
                b"HwTout",
                u64::from(gp_get),
                u64::from(gp_put_rd),
                u64::from(pb_get),
                u64::from(ch.node_ordinal),
            );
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
        let record = self.channels[ch_idx].next_record();
        unsafe {
            self.submit_async_ex(
                bar0,
                ch_idx,
                entries,
                fence_id,
                record,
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
        record: u32,
        engine_ordinal: u32,
        fast_spin_us: u64,
        allow_subctx: bool,
    ) -> bool {
        if self.channels[ch_idx].primary_bound() {
            return false;
        }
        // Group GR0 entries by their 4 MiB subcontext pushbuffer ring (relative to subctx 0 ring base)
        // so wrapped/split multi-segment entries stay ordered on their own subcontext channel while
        // distinct subcontext rings (PB0..PB7) execute concurrently on sibling TSG channels.
        let use_subctx = allow_subctx
            && nv_win_core::rmapi::has_lists(self.channels[ch_idx].node_ordinal)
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
        let num_sibs = (self.channels[ch_idx].num_siblings as usize).min(GP_PRODUCER);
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
        self.channels[ch_idx].prepare_fence(fence_id);
        {
            let ch = &mut self.channels[ch_idx];
            let (Some(ref mut gpfifo), Some(ref mut fence_pb), Some(ref mut userd)) = (
                ch.gpfifo_dma.as_mut(),
                ch.fence_pb_dma.as_mut(),
                ch.userd_dma.as_mut(),
            ) else {
                return false;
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
            let slot_off = gp_completion_offset(record);
            let pb_ptr =
                unsafe { progress_before_completion(fence_pb, slot_off, ch.fence_pb_va, put) };
            unsafe { write_completion(pb_ptr, ch.sem_va, fence_id, ch.node_ordinal) };
            let pb_va = ch.fence_pb_va + (slot_off as u64);
            if let Ok(gp_fence) =
                GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 56, false)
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
                    userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                    put,
                );
            }
            fence(Ordering::SeqCst);
            if !trial_mute(&ch.trial_muted, ch.node_ordinal, ch.chan_handle, put) {
                bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, ch.work_submit_token);
            }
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
                        self.channels[ch_idx].siblings[s].arm_fence(fence_id);
                        unsafe {
                            self.ring_sibling_slice(
                                bar0,
                                ch_idx,
                                s,
                                &bucket[..bcnt],
                                fence_id,
                                record,
                                None,
                                0,
                            );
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
            return false;
        }
        let all_done = || -> bool {
            let cur0 = unsafe { ptr::read_volatile(sem_va as *const u64) } as u32;
            if cur0.wrapping_sub(fence_id) >= 0x8000_0000 {
                return false;
            }
            let mut s = 0usize;
            while s < ch.siblings.len() {
                if let Some(target_s) = ch.siblings[s].submitted_fence.load(Ordering::Acquire) {
                    let sv = ch.siblings[s].sem_cpu_va.load(Ordering::Acquire);
                    if sv == 0 {
                        return false;
                    } else {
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
            for sib in &ch.siblings {
                if let Some(target_s) = sib.submitted_fence.load(Ordering::Acquire) {
                    let sv = sib.sem_cpu_va.load(Ordering::Acquire);
                    if sv != 0 {
                        let cs = unsafe { ptr::read_volatile(sv as *const u64) } as u32;
                        if cs.wrapping_sub(target_s) < 0x8000_0000 {
                            sib.submitted_fence.clear_if(target_s);
                        }
                    }
                }
            }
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

    /// Nothing of channel `i` is left on the card: its private addresses and the
    /// memory behind them are free again. While they stayed reserved until the
    /// whole address space went, a program that keeps one context open could
    /// open 64 others in all its life.
    ///
    /// # Safety
    /// PASSIVE_LEVEL, under the owner guard. GSP-RM has confirmed every FREE.
    #[inline(never)]
    unsafe fn give_back_slot(&mut self, bar0: &mut MappedBar0, i: usize) {
        let ch = &mut self.channels[i];
        let sizes = [self.gr_global.main_size, self.gr_global.zcull.size];
        for (image, bytes) in [&mut ch.main_fb, &mut ch.zcull_fb].into_iter().zip(sizes) {
            if *image != 0 {
                self.own.give_back(core::mem::take(image), bytes as u64);
            }
        }
        let slot = ch.va_slot;
        let storage = self
            .vaspaces
            .get_mut(ch.vaspace_idx)
            .and_then(|va| Some((va.private.get_mut(slot)?.take()?, va)));
        let Some((mut storage, va)) = storage else {
            // A registered queue belongs to its address space.
            ch.retire_storage(None);
            return;
        };
        va.unmap_private(primary_gp_base(slot), GPFIFO_RING_BYTES);
        va.unmap_private(private_pb_base(slot), 0x2_0000);
        let context = KMD_CH_GR_VA_BASE + slot as u64 * KMD_CH_GR_STRIDE;
        va.unmap_private(context, KMD_CH_GR_STRIDE as usize);
        if ch.zcull_ctx_va != 0 {
            va.unmap_private(ch.zcull_ctx_va, self.gr_global.zcull.size);
        }
        for sib in &ch.siblings {
            va.free_auxiliary(sib.gpfifo_va);
        }
        flush_pages(bar0);
        ch.retire_storage(Some(&mut storage));
    }

    /// Withdraw a channel, then release children before their dependent DMA.
    ///
    /// # Safety
    /// Hold the same owner guard as the completion scan, or have exclusive
    /// access after joining the worker. No CPU reader may retain an address.
    #[inline(never)]
    pub unsafe fn destroy_channel(
        &mut self,
        mut gsp: Option<&mut GspRuntimeSession>,
        bar0: &mut MappedBar0,
        retained: Directories,
        context_handle: u32,
    ) {
        for i in 0..self.slots().len() {
            if self.channels[i].in_use && self.channels[i].context_handle == context_handle {
                let began = now_us();
                let node = self.channels[i].node_ordinal;
                // The caller has already withdrawn this context's outstanding
                // records. Close lookup before any destructive operation.
                self.channels[i].ready = false;
                self.channels[i].primary = primary::Queue::Empty;
                // Disarm poller thread cleanly before freeing sem_dma / GSP channel state.
                self.active_channel_mask[i / 64].fetch_and(!(1u64 << (i % 64)), Ordering::Release);
                self.channels[i].sem_cpu_va.store(0, Ordering::Release);
                self.channels[i].submitted_fence.clear();
                self.channels[i].notified_fence.clear();
                self.channels[i].stall_fence.store(0, Ordering::Release);
                self.channels[i].hung_logged.store(0, Ordering::Release);
                self.channels[i]
                    .pending_sib_mask
                    .store(0, Ordering::Release);
                for sib in &mut self.channels[i].siblings {
                    sib.sem_cpu_va.store(0, Ordering::Release);
                    sib.submitted_fence.clear();
                }
                // 140E007D5 withdraws the owner under synchronization.
                // The poller cannot outlive the guard. A failed RM release
                // retains all dependent DMA and the directory association.
                let vi = self.channels[i].vaspace_idx;
                let Some(va) = self.vaspaces.get_mut(vi) else {
                    return;
                };
                let gone = self.channels[i].release_objects(va, gsp.as_deref_mut(), bar0);
                if gone {
                    unsafe { self.give_back_slot(bar0, i) };
                    self.reclaim_directory(vi, retained, gsp.as_deref_mut(), bar0);
                }
                // `Closed`: context, node, whether GSP-RM has let go of it, time in us.
                klog::record(
                    b"Closed",
                    u64::from(context_handle),
                    u64::from(node),
                    u64::from(gone),
                    now_us().saturating_sub(began),
                );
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

    /// Bring-up diagnostic: dump the pushbuffer named by a stalled GP entry.
    #[inline(never)]
    pub unsafe fn diag_dump_pb(&self, ch_idx: usize, gp: u64, bar1_pa: u64, bar1_size: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let lo = gp as u32;
        let hi = (gp >> 32) as u32;
        let va = u64::from(lo & !3) | (u64::from(hi & 0xff) << 32);
        let words = ((hi >> 10) & 0x1f_ffff) as usize;
        let walked = unsafe { self.walk_va_to_pa(ch_idx, va & !4095) };
        let (pa, ap) = match walked {
            Ok(v) => v,
            Err(e) => {
                klog::record(
                    b"HwPbW",
                    0xdead_0000 | u64::from(e),
                    0,
                    va & 0xffff_ffff,
                    va >> 32,
                );
                return;
            }
        };
        klog::record(b"HwPbW", pa & 0xffff_ffff, pa >> 32, ap, words as u64);
        let hpa = match ap {
            2 | 3 => pa,
            1 if bar1_pa != 0 && pa < bar1_size => bar1_pa + pa,
            _ => return,
        };
        if hpa == 0 {
            return;
        }
        let p = unsafe { crate::nt::MmMapIoSpaceEx(hpa, 0x1000, crate::nt::PAGE_READWRITE) };
        if p.is_null() {
            return;
        }
        let base = (va & 0xfff) as usize / 4;
        let limit = core::cmp::min(words, 1024 - base).min(272);
        let q = p.cast::<u32>();
        let mut sem_va = 0u64;
        let mut row = 0usize;
        while row * 4 < limit {
            let mut w = [0u32; 4];
            let mut k = 0usize;
            while k < 4 && row * 4 + k < limit {
                w[k] = unsafe { ptr::read_volatile(q.add(base + row * 4 + k)) };
                k += 1;
            }
            let mut k2 = 0usize;
            while k2 < 3 {
                if sem_va == 0 && (w[k2] & 0xffff_1fff) == 0x2005_0017 {
                    sem_va = u64::from(w[k2 + 1]);
                }
                k2 += 1;
            }
            if false && w != [0, 0, 0, 0] && !(w[0] == 0x2001_2092 && w[2] == 0x2001_2092) {
                let off = row * 16;
                let tag = [
                    b'P',
                    b'b',
                    b'_',
                    HEX[(off >> 8) & 0xf],
                    HEX[(off >> 4) & 0xf],
                    HEX[off & 0xf],
                ];
                klog::record(
                    &tag,
                    u64::from(w[0]),
                    u64::from(w[1]),
                    u64::from(w[2]),
                    u64::from(w[3]),
                );
            }
            row += 1;
        }
        unsafe { crate::nt::MmUnmapIoSpace(p, 0x1000) };
        if sem_va >= 0x40 {
            // First semaphore the stream waits on: show the 8 slots around it.
            let first = sem_va - 0x40;
            match unsafe { self.walk_va_to_pa(ch_idx, first & !4095) } {
                Ok((spa, sap)) => {
                    klog::record(b"HwSemW", spa & 0xffff_ffff, spa >> 32, sap, first);
                    let shpa = match sap {
                        2 | 3 => spa,
                        1 if bar1_pa != 0 && spa < bar1_size => bar1_pa + spa,
                        _ => 0,
                    };
                    let so = (first & 0xfff) as usize;
                    if shpa != 0 && so + 8 * 0x40 <= 0x1000 {
                        let sp = unsafe {
                            crate::nt::MmMapIoSpaceEx(shpa, 0x1000, crate::nt::PAGE_READWRITE)
                        };
                        if !sp.is_null() {
                            let rd = |i: usize| unsafe {
                                u64::from(ptr::read_volatile(
                                    sp.cast::<u8>().add(so + i * 0x40).cast::<u32>(),
                                ))
                            };
                            klog::record(b"HwSemV", rd(0), rd(1), rd(2), rd(3));
                            klog::record(b"HwSemV", rd(4), rd(5), rd(6), rd(7));
                            unsafe { crate::nt::MmUnmapIoSpace(sp, 0x1000) };
                        }
                    }
                }
                Err(e) => klog::record(b"HwSemW", 0xdead_0000 | u64::from(e), 0, 0, first),
            }
        }
        // Sibling channels of this group: CHRAM, token, GP_PUT, own semaphore.
        let mut si = 0usize;
        while si < GR0_SIBLING_COUNT {
            let sib = &self.channels[ch_idx].siblings[si];
            if sib.chan_handle != 0 {
                let cur = {
                    let v = sib.sem_cpu_va.load(Ordering::Acquire);
                    if v != 0 {
                        (unsafe { ptr::read_volatile(v as *const u64) }) as u32
                    } else {
                        0xdead_dead
                    }
                };
                klog::record(
                    b"HwSib",
                    si as u64 | (u64::from(sib.ready) << 8),
                    u64::from(sib.work_submit_token),
                    u64::from(sib.gp_put),
                    u64::from(cur),
                );
            }
            si += 1;
        }
    }

    #[inline(never)]
    pub unsafe fn walk_va_to_pa(&self, ch_idx: usize, va: u64) -> Result<(u64, u64), u32> {
        let va_i = self.channels[ch_idx].vaspace_idx;
        if va_i >= self.vaspaces.len() || !self.vaspaces[va_i].in_use {
            return Err(2);
        }
        // Page tables in video memory are not walked: BAR1 is no flat
        // image of it.
        // Read once, under `bar1_mutex`.
        let unbound = unsafe { self.bar1_flat() };
        let host_pa = |pa: u64, ap: u64| -> Option<u64> {
            static VIDEO: AtomicU32 = AtomicU32::new(0);
            if ap == 1 && VIDEO.fetch_add(1, Ordering::Relaxed) < 8 {
                klog::record(b"PtVideo", va, pa, 0, 0);
            }
            let (base, size) = self.fb_cpu;
            match ap {
                2 | 3 => Some(pa),
                1 if unbound && base != 0 && pa < size => Some(base + pa),
                _ => None,
            }
        };
        let pd2_pa = self.vaspaces[va_i].root_pd2_pa;
        if pd2_pa == 0 {
            return Err(2);
        }
        let pd2_idx = ((va >> 38) & 0x1ff) as usize;
        let e2 = unsafe { Self::read_phys_u64(pd2_pa, pd2_idx) };
        let ap2 = (e2 >> 1) & 3;
        let pd1_pa = host_pa(e2 & 0x000f_ffff_ffff_f000, ap2).ok_or(3u32)?;

        let pd1_idx = ((va >> 29) & 0x1ff) as usize;
        let e1 = unsafe { Self::read_phys_u64(pd1_pa, pd1_idx) };
        let ap1 = (e1 >> 1) & 3;
        let pd0_pa = host_pa(e1 & 0x000f_ffff_ffff_f000, ap1).ok_or(4u32)?;

        let pd0_idx = ((va >> 21) & 0xff) as usize;
        let lo = unsafe { Self::read_phys_u64(pd0_pa, pd0_idx * 2) };
        let hi = unsafe { Self::read_phys_u64(pd0_pa, pd0_idx * 2 + 1) };
        if (lo & 1) != 0 {
            let ap = (lo >> 1) & 3;
            let pa = (lo & 0x000f_ffff_ffe0_0000) | (va & 0x1f_ffff);
            return Ok((pa, ap));
        }
        let hi_ap = (hi >> 1) & 3;
        if hi_ap != 0 {
            if let Some(pt_pa) = host_pa(hi & 0x000f_ffff_ffff_f000, hi_ap) {
                let pte_idx = ((va >> 12) & 0x1ff) as usize;
                let pte = unsafe { Self::read_phys_u64(pt_pa, pte_idx) };
                if (pte & 1) != 0 {
                    let ap = (pte >> 1) & 3;
                    let pa = (pte & 0x000f_ffff_ffff_f000) | (va & 0xfff);
                    return Ok((pa, ap));
                }
            }
        }
        let lo_ap = (lo >> 1) & 3;
        if lo_ap != 0 {
            if let Some(pt_pa) = host_pa(lo & 0x000f_ffff_ffff_f000, lo_ap) {
                let pte_idx = ((va >> 16) & 0x1f) as usize;
                let pte = unsafe { Self::read_phys_u64(pt_pa, pte_idx) };
                if (pte & 1) != 0 {
                    let ap = (pte >> 1) & 3;
                    let pa = (pte & 0x000f_ffff_ffff_0000) | (va & 0xffff);
                    return Ok((pa, ap));
                }
            }
        }
        Err(if hi_ap == 0 && lo_ap == 0 { 5 } else { 6 })
    }

    /// Stage GPU-resident lists in the reserved, unpublished region.
    /// There are no fallible GPU reads in the publication phase.
    #[inline(never)]
    unsafe fn stage_group(
        &mut self,
        id: usize,
        base: u64,
        main: u32,
        counts: &[u32],
        offsets: &[u32; GP_CHANNELS],
        setup: u32,
        wait: bool,
        fence_id: u32,
        bar0: &mut impl MmioAccess,
    ) -> Option<u64> {
        let mut first = 0;
        let result = nv_win_core::wddm_state::stage_gp_pages(base, main, counts, offsets, |page| {
            let (pa, ap) = unsafe { self.walk_va_to_pa(id, page.va & !4095) }?;
            if !matches!(ap, 1..=3) || (ap != 1 && pa == 0) {
                return Err(7);
            }
            let ch = &mut self.channels[id];
            let (gp, start, cap) = match page.route {
                GpRoute::Main => (&mut ch.gpfifo_dma, ch.gp_put + setup, GPFIFO_ENTRIES),
                GpRoute::Auxiliary(i) => {
                    let sib = &mut ch.siblings[i];
                    (&mut sib.gpfifo_dma, sib.gp_put, sibling_capacity(i))
                }
            };
            let ring = gp.as_mut().ok_or(8u32)?;
            if ring.size() < cap as usize * 8 {
                return Err(8);
            }
            let ptr = ring.as_mut_ptr().cast::<u64>();
            let pos = start + u32::from(wait) + page.dst;
            let mut copy = |map: *mut u8| {
                let src = unsafe { map.cast::<u64>().add(((page.va & 4095) / 8) as usize) };
                for k in 0..page.count {
                    let word = unsafe { ptr::read_volatile(src.add(k as usize)) };
                    if page.route == GpRoute::Main && page.dst == 0 && k == 0 {
                        first = word;
                    }
                    unsafe { ptr::write_volatile(ptr.add(((pos + k) & (cap - 1)) as usize), word) };
                }
            };
            if ap == 1 {
                // The list is in video memory: read it through the BAR1
                // driver window.
                static SEEN: core::sync::atomic::AtomicBool =
                    core::sync::atomic::AtomicBool::new(false);
                if !SEEN.swap(true, Ordering::Relaxed) {
                    klog::record(b"D3dGpVideo", page.va, pa, 0, 0);
                }
                return unsafe { self.with_fb(bar0, pa & !4095, 4096, copy) }.ok_or(9);
            }
            let map = unsafe { crate::nt::MmMapIoSpaceEx(pa, 4096, crate::nt::PAGE_READWRITE) };
            if map.is_null() {
                return Err(9);
            }
            copy(map.cast());
            unsafe { crate::nt::MmUnmapIoSpace(map, 4096) };
            Ok(())
        });
        if let Err((page, why)) = result {
            let ch = &self.channels[id];
            let key = (u64::from(ch.context_handle) << 32) | u64::from(fence_id);
            if key != self.last_copy_failure {
                self.last_copy_failure = key;
                let slot = match page.route {
                    GpRoute::Main => 0,
                    GpRoute::Auxiliary(i) => i + 1,
                };
                let va = &self.vaspaces[ch.vaspace_idx];
                klog::record(
                    b"D3dMiss",
                    u64::from(ch.context_handle),
                    u64::from(fence_id),
                    (slot as u64) << 16 | u64::from(why),
                    u64::from(page.count),
                );
                klog::record(
                    b"D3dRoot",
                    u64::from(va.gsp_vaspace_handle),
                    ch.vaspace_idx as u64,
                    va.root_pd2_pa,
                    va.root_pd2_pa >> 32,
                );
                klog::record(
                    b"D3dPage",
                    page.va,
                    page.va >> 32,
                    u64::from(page.dst),
                    u64::from(main),
                );
            }
            return None;
        }
        Some(first)
    }

    /// Reserve all participating rings before advancing any PUT. The
    /// single consumer can retry the unchanged head if space is unavailable.
    #[inline(never)]
    /// Distinguishes transient ring/channel backpressure (`Busy`) from
    /// permanent per-submission defects (`Rejected`, such as oversize
    /// counts or an unconstructed sibling stream).
    pub unsafe fn group_readiness(
        &self,
        id: usize,
        main: u32,
        pre: usize,
        indexed: bool,
        counts: &[u32],
    ) -> Readiness {
        let ch = &self.channels[id];
        if ch.primary_bound() || counts.len() > GP_CHANNELS {
            return Readiness::Rejected;
        }
        if !ch.ready
            || ch.sem_cpu_va.load(Ordering::Acquire) == 0
            || ch.gpfifo_dma.is_none()
            || ch.userd_dma.is_none()
            || ch.work_submit_token == 0
            || ch.rm_client == 0
            || ch.chan_handle == 0
        {
            return Readiness::Busy;
        }
        let base = counts.first().copied().unwrap_or_default();
        let Some(required) = main
            .checked_add(base)
            .and_then(|n| n.checked_add(if indexed { 3 } else { pre as u32 + 1 }))
        else {
            return Readiness::Rejected;
        };
        let main_state = unsafe {
            ring_readiness(
                &ch.fence_pb_dma,
                ch.fence_pb_va,
                &ch.sem_dma,
                ch.record,
                GPFIFO_ENTRIES,
                ch.gp_put,
                required,
            )
        };
        if main_state != Readiness::Ready {
            return main_state;
        }
        for (i, sib) in ch.siblings.iter().enumerate() {
            let n = if indexed && i == GP_PRODUCER {
                pre as u32
            } else {
                counts.get(i + 1).copied().unwrap_or_default()
            };
            if n == 0 && !(indexed && i == GP_PRODUCER) {
                continue;
            }
            if !sib.ready
                || sib.sem_cpu_va.load(Ordering::Acquire) == 0
                || sib.chan_handle == 0
                || sib.work_submit_token == 0
                || sib.userd_dma.is_none()
                || sib.gpfifo_dma.is_none()
            {
                return Readiness::Rejected;
            }
            let sib_state = unsafe {
                ring_readiness(
                    &sib.fence_pb_dma,
                    sib.fence_pb_va,
                    &sib.sem_dma,
                    ch.record,
                    sibling_capacity(i),
                    sib.gp_put,
                    n.saturating_add(2),
                )
            };
            if sib_state != Readiness::Ready {
                return sib_state;
            }
        }
        Readiness::Ready
    }

    /// Every auxiliary stream the table uses has a live channel behind it.
    pub fn members_present(&self, id: usize, counts: &[u32]) -> bool {
        let siblings = &self.channels[id].siblings;
        counts.iter().enumerate().skip(1).all(|(slot, &n)| {
            n == 0
                || siblings
                    .get(slot - 1)
                    .is_some_and(|s| s.ready && s.chan_handle != 0)
        })
    }

    pub unsafe fn group_ready(
        &self,
        id: usize,
        main: u32,
        pre: usize,
        indexed: bool,
        counts: &[u32],
    ) -> bool {
        matches!(
            unsafe { self.group_readiness(id, main, pre, indexed, counts) },
            Readiness::Ready
        )
    }

    /// Publish a host semaphore method on the selected ring. A consumer
    /// can wait on +0x20 without waiting for the UMD completion list.
    #[inline(never)]
    unsafe fn publish_group_sync(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        sync: GpSync,
        record: u32,
        wait: bool,
    ) {
        let ch = &mut self.channels[ch_idx];
        let (pb, va, gp, put, userd, token, mask) = if wait {
            (
                &mut ch.fence_pb_dma,
                ch.fence_pb_va,
                &mut ch.gpfifo_dma,
                &mut ch.gp_put,
                &mut ch.userd_dma,
                ch.work_submit_token,
                GPFIFO_MASK,
            )
        } else {
            let p = &mut ch.siblings[GP_PRODUCER];
            (
                &mut p.fence_pb_dma,
                p.fence_pb_va,
                &mut p.gpfifo_dma,
                &mut p.gp_put,
                &mut p.userd_dma,
                p.work_submit_token,
                sibling_capacity(GP_PRODUCER) - 1,
            )
        };
        let (Some(pb), Some(gp), Some(userd)) = (pb, gp, userd) else {
            return;
        };
        let off = gp_sync_offset(record);
        let Ok(word) = GpEntry::encode(
            HostFormat::Hopper { segment_base: 0 },
            va + off as u64,
            24,
            false,
        ) else {
            return;
        };
        let dst = unsafe { pb.as_mut_ptr().add(off).cast::<u32>() };
        for (i, v) in sync.words(wait).into_iter().enumerate() {
            unsafe { ptr::write_volatile(dst.add(i), v) };
        }
        unsafe {
            ptr::write_volatile(
                gp.as_mut_ptr().cast::<u64>().add((*put & mask) as usize),
                word.0,
            )
        };
        *put = (*put + 1) & mask;
        fence(Ordering::SeqCst);
        unsafe {
            ptr::write_volatile(
                userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                *put,
            )
        };
        fence(Ordering::SeqCst);
        bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, token);
    }

    /// Reads D3D12 GPFIFO entries from GPU memory and submits them in-order to the channel.
    /// Must be called at PASSIVE_LEVEL.
    #[inline(never)]
    pub unsafe fn submit_d3d_async(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        gp_va: u64,
        gp_count: u32,
        sub_n: usize,
        sub_counts: &[u32; GP_CHANNELS],
        sub_offsets: &[u32; GP_CHANNELS],
        pre_gp: &[u64],
        indexed: bool,
        sequence: u32,
        lane: usize,
        fence_id: u32,
        engine_ordinal: u32,
        begin_issue: impl FnOnce() -> bool,
    ) -> Option<bool> {
        if self.channels[ch_idx].primary_bound() {
            return None;
        }
        let (prefix, setup) = split_gp_prefix(pre_gp, indexed);
        // Resident list of an owner with children: the loose entries wait for the
        // children and come after the owner's own list.
        let (setup, tail) = if gp_va != 0 && !indexed && sub_n > 0 && gp_count != 0 {
            (&[][..], setup)
        } else {
            (setup, &[][..])
        };
        // GB203 bring-up (build 2526): standalone inline auxiliaries. No resident
        // list (gp_va == 0), not indexed, and a split table: sub_counts[0] main
        // entries first, then sub_counts[s] entries for auxiliary channel s - 1.
        let inline_aux = gp_va == 0 && !indexed && sub_n > 0;
        let (setup, aux_all) = if inline_aux {
            setup.split_at((sub_counts[0] as usize).min(setup.len()))
        } else {
            (setup, &[][..])
        };
        let aux_lim = if inline_aux {
            sub_n.min(GP_CHANNELS)
        } else {
            0
        };
        let sub_n = if inline_aux { 0 } else { sub_n };
        let lim = sub_n.min(GP_CHANNELS);
        {
            static D3D_SUB_LOGS: AtomicU32 = AtomicU32::new(0);
            if D3D_SUB_LOGS.fetch_add(1, Ordering::AcqRel) < 6 {
                let pack = |from: usize| {
                    let mut v = 0u64;
                    let mut k = 0usize;
                    while k < 4 {
                        v |= u64::from(sub_counts[from + k].min(0xff)) << (k * 8);
                        k += 1;
                    }
                    v
                };
                klog::record(
                    b"D3dSub",
                    u64::from(gp_count) | ((ch_idx as u64) << 16) | ((pre_gp.len() as u64) << 24),
                    (sub_n as u64) | (u64::from(indexed) << 8) | ((lane as u64) << 16),
                    pack(0),
                    pack(4),
                );
            }
        }
        let ch = &self.channels[ch_idx];
        let sync = if indexed {
            GpSync::producer(
                ch.siblings[GP_PRODUCER].fence_pb_va,
                sequence,
                self.last_producer[lane].identity(),
                ch.producer(true).identity(),
            )
        } else {
            None
        };
        let acquire = sync.filter(|s| s.acquire);
        // No descriptor can ever alias the completion producer. The
        // scheduler's prefix is still queued here, independent of main.
        let has_main = gp_count != 0 || (lim > 0 && sub_counts[0] != 0) || !setup.is_empty();
        if has_main || lim > 0 {
            flush_for_submit_gb202(bar0);
        }
        // GPFIFO entries include legitimate all-zero CA6F NOPs. Copy
        // the exact range once, into reserved slots beyond visible PUT.
        let staged_main = unsafe {
            self.stage_group(
                ch_idx,
                gp_va,
                gp_count,
                &sub_counts[..lim],
                sub_offsets,
                setup.len() as u32,
                acquire.is_some(),
                fence_id,
                bar0,
            )?
        };
        // Staging can still fail or request a retry. From this point
        // forward the scheduler must retain issue ownership.
        if !begin_issue() {
            return None;
        }
        let record = self.channels[ch_idx].next_record();
        if let Some(gate) = sync {
            self.channels[ch_idx].siblings[GP_PRODUCER].arm_fence(fence_id);
            unsafe { self.publish_group_sync(bar0, ch_idx, gate, record, false) };
        }
        let mut any_sib_rang = sync.is_some();
        for s in 1..lim {
            let Some(GpRoute::Auxiliary(sib_idx)) = descriptor_route(s) else {
                continue;
            };
            let sc = sub_counts[s];
            if sc > 0 {
                any_sib_rang = true;
                self.channels[ch_idx].siblings[sib_idx].arm_fence(fence_id);
                unsafe {
                    self.ring_sibling_slice(
                        bar0,
                        ch_idx,
                        sib_idx,
                        &[],
                        fence_id,
                        record,
                        acquire,
                        sc,
                    )
                };
            }
        }
        {
            let mut rest = aux_all;
            for s in 1..aux_lim {
                let n = (sub_counts[s] as usize).min(rest.len());
                let (mine, tail) = rest.split_at(n);
                rest = tail;
                if n > 0 {
                    any_sib_rang = true;
                    self.channels[ch_idx].siblings[s - 1].arm_fence(fence_id);
                    unsafe {
                        self.ring_sibling_slice(
                            bar0,
                            ch_idx,
                            s - 1,
                            mine,
                            fence_id,
                            record,
                            None,
                            0,
                        )
                    };
                }
            }
        }
        if let Some(gate) = acquire {
            if has_main {
                unsafe { self.publish_group_sync(bar0, ch_idx, gate, record, true) };
            }
        }

        if (gp_va != 0 && has_main) || !setup.is_empty() || any_sib_rang {
            self.channels[ch_idx].prepare_fence(fence_id);
        }
        let prev_notified = self.channels[ch_idx]
            .notified_fence
            .load_raw(Ordering::Acquire);
        // In the owner, descriptor zero resolves to the base channel
        // (0x14198345e). Its range precedes the main range. Never fold
        // the producer into either one, regardless of list size.
        let prim_done = if gp_va != 0 && has_main {
            let gp_ptr = match self.channels[ch_idx].gpfifo_dma.as_mut() {
                Some(g) => g.as_mut_ptr().cast::<u64>(),
                None => return Some(false),
            };
            let mut put = self.channels[ch_idx].gp_put;
            let mut first_gp = 0;
            let mut total_n = 0usize;
            for &entry in setup {
                if first_gp == 0 {
                    first_gp = entry;
                }
                unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), entry) };
                put = (put + 1) & GPFIFO_MASK;
                total_n += 1;
            }
            let n = gp_count + sub_counts[..lim].first().copied().unwrap_or_default();
            if total_n == 0 {
                first_gp = staged_main;
            }
            total_n += n as usize;
            put = (put + n) & GPFIFO_MASK;
            for &entry in tail {
                unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), entry) };
                put = (put + 1) & GPFIFO_MASK;
                total_n += 1;
            }
            {
                let ch = &mut self.channels[ch_idx];
                ch.last_gp_count.store(total_n as u32, Ordering::Release);
                ch.last_gp0.store(first_gp, Ordering::Release);
                let (Some(ref mut fence_pb), Some(ref mut userd)) =
                    (ch.fence_pb_dma.as_mut(), ch.userd_dma.as_mut())
                else {
                    return Some(false);
                };
                let slot_off = gp_completion_offset(record);
                let pb_ptr =
                    unsafe { progress_before_completion(fence_pb, slot_off, ch.fence_pb_va, put) };
                unsafe { write_completion(pb_ptr, ch.sem_va, fence_id, ch.node_ordinal) };
                let pb_va = ch.fence_pb_va + (slot_off as u64);
                if let Ok(gp_fence) =
                    GpEntry::encode(HostFormat::Hopper { segment_base: 0 }, pb_va, 56, false)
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
                        userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                        put,
                    );
                }
                fence(Ordering::SeqCst);
                if !trial_mute(&ch.trial_muted, ch.node_ordinal, ch.chan_handle, put) {
                    bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, ch.work_submit_token);
                }
                if ch
                    .stall_fence
                    .compare_exchange(0, fence_id, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    ch.stall_gp_count.store(total_n as u32, Ordering::Release);
                    ch.stall_gp0.store(first_gp, Ordering::Release);
                    ch.pending_since_us.store(now_us(), Ordering::Release);
                    ch.hung_logged.store(0, Ordering::Release);
                }
                ch.engine_ordinal.store(engine_ordinal, Ordering::Release);
                ch.submitted_fence.store(fence_id, Ordering::Release);
                false
            }
        } else {
            let ch = &self.channels[ch_idx];
            if setup.is_empty()
                && !any_sib_rang
                && ch.submitted_fence.load(Ordering::Acquire)
                    == ch.notified_fence.load(Ordering::Acquire)
            {
                return Some(true);
            }
            unsafe {
                self.submit_async_ex(
                    bar0,
                    ch_idx,
                    setup,
                    fence_id,
                    record,
                    engine_ordinal,
                    0,
                    false,
                )
            }
        };
        // The producer's waits depend on both preceding streams. Publish
        // its UMD list at final commit, then track its own WFI completion.
        if sync.is_some() {
            unsafe {
                self.ring_sibling_slice(
                    bar0,
                    ch_idx,
                    GP_PRODUCER,
                    prefix,
                    fence_id,
                    record,
                    None,
                    0,
                )
            };
        }
        if any_sib_rang && prim_done {
            self.channels[ch_idx]
                .notified_fence
                .store_raw(prev_notified, Ordering::Release);
        }
        Some(prim_done && !any_sib_rang)
    }

    /// Tears down live channels and VA spaces, then frees the manager.
    ///
    /// # Safety
    /// PASSIVE_LEVEL only. The manager must be exclusive, with all
    /// asynchronous access stopped and dxgkrnl callbacks still live.
    #[inline(never)]
    #[must_use]
    pub unsafe fn teardown_and_free(
        ptr: *mut Self,
        mut gsp: Option<&mut GspRuntimeSession>,
        bar0: &mut MappedBar0,
    ) -> bool {
        if ptr.is_null() {
            return true;
        }
        let mgr = unsafe { &mut *ptr };
        for i in 0..mgr.slots().len() {
            if mgr.channels[i].in_use {
                let h = mgr.channels[i].context_handle;
                unsafe { mgr.destroy_channel(gsp.as_deref_mut(), bar0, Directories::MAX, h) };
            }
        }
        // Forced software retirement (1418B23D6) does not establish
        // that the last hardware user has gone. Preserve the tree.
        if mgr.channels.iter().any(|ch| ch.in_use) {
            return false;
        }
        for i in 0..MAX_HW_VASPACES {
            mgr.reclaim_directory(i, 0, gsp.as_deref_mut(), bar0);
        }
        if mgr.vaspaces.iter().any(|va| va.in_use) {
            return false;
        }
        if let Some(gsp) = gsp {
            mgr.spare.free(gsp, bar0);
        }
        // Includes detached ADL/MDL owners and adapter-wide GR storage.
        // Their destructors run at PASSIVE_LEVEL, outside the GSP lock.
        unsafe {
            ptr::drop_in_place(ptr);
            ExFreePoolWithTag(ptr.cast(), NVWIN_POOL_TAG);
        }
        true
    }
}
