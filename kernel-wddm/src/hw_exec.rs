//! Live RTX 5090 (`GB202` / R620) hardware execution engine:
//! - Per-process Blackwell `GMMU_FMT_VERSION_3` 6-level wrapper (`PD4 -> PD3 -> WDDM PD2`)
//!   with private KMD 40-bit sub-window at `0x0000_00ff_ffe0_0000` (`PD2[3] -> KMD_PD1[511] -> KMD_PD0[255] -> KMD_PT_4K`).
//! - Live GSP-RM `FERMI_VASPACE_A` (`0x90f1`, externally owned) + `NV0080_CTRL_CMD_DMA_SET_PAGE_DIRECTORY` (`0x0080_1813`).
//! - Per-context live GSP-RM `KEPLER_CHANNEL_GROUP_A` (`0xa06c`) + `BLACKWELL_CHANNEL_GPFIFO_B` (`0xca6f`)
//!   + `BLACKWELL_COMPUTE_B` (`0xcec0`) / `BLACKWELL_B` (`0xce97`) / `BLACKWELL_DMA_COPY_B` (`0xcab5`).
//! - Hardware GPFIFO ring submission + 64-bit WFI semaphore release + BAR0 `0x00BB_0090` doorbell.
//!
//! Allocated exclusively in NonPagedPool to maintain `largest_stack <= 1024` and `simd_instructions == 0`.

mod members;
mod next_ring;
mod own_vram;
pub(crate) mod queues;
pub(crate) mod spare;

use crate::dma::{DmaAllocation, DEFAULT_DMA_MAX_PHYS};
use crate::gsp_session::GspRuntimeSession;
use crate::klog;
use crate::nt::{
    ExAllocatePool2, ExFreePoolWithTag, KeDelayExecutionThread, NVWIN_POOL_TAG, POOL_FLAG_NON_PAGED,
};
use crate::pci::MappedBar0;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use nv_win_abi::NvStatus;
use nv_win_core::channels::{
    ChannelAnswer, ChannelWish, GpEntry, HostFormat, JobInMemory, JobLists, MemoryList, RingUse,
    JOB_LISTS,
};
use nv_win_core::fifo::{NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, USERD_GP_GET, USERD_GP_PUT};
use nv_win_core::gpu::channel_errors::ChannelErrors;
use nv_win_core::gpu::chip_arch::ArchFamily;
use nv_win_core::gpu::submit_fence::{fence_after, needs_new_start};
use nv_win_core::gpu::MmioAccess;
use nv_win_core::mmu::{
    encode_dual_pde0_v2, encode_dual_pde0_v3, encode_page_v2, encode_pde_v2, encode_pde_v3,
    encode_pte, encode_pte_v2_with_kind, encode_pte_v3_with_kind, Aperture, Architecture,
    Protection, Pte, TagLines, K4, M2, V2_PDE_INVALID, V3_PDE_INVALID,
};
use nv_win_core::rmapi::video::{has_lists, is_graphics};
pub use own_vram::{OwnMemory, OwnVram, Saved};

/// One for each program.
pub const MAX_HW_VASPACES: usize = 128;
/// Channel slots over all processes. A context without a slot gets no channel and its work is lost (`HwNoSlot`).
/// Vulkan programs take one per queue: ffmpeg opens every queue of the board, 60 contexts in all. A CUDA program takes three.
pub const MAX_HW_CHANNELS: usize = 4 * MAX_HW_VASPACES;
/// A bit for every channel.
pub type ChannelMask = [u64; MAX_HW_CHANNELS / 64];
/// Channels in one address space (`HwChannel::win`): 16 have their addresses in the KMD window below, the others in
/// the 256 MiB before it ([`KMD_EXT_VA_BASE`]).
const KMD_CH_WINDOWS: usize = KMD_CH_BASE_WINDOWS + KMD_EXT_WINDOWS;
const KMD_CH_BASE_WINDOWS: usize = 16;
const KMD_EXT_WINDOWS: usize = 48;
/// `PD2[3] -> PD1[510]`, built when an address space gets its 17th channel. One block of system memory holds the PD0
/// page and the 128 page tables behind it. 48 windows of context buffers (4 MiB), then of sibling channels (1 MiB),
/// then of rings and semaphores (128 KiB).
const KMD_EXT_VA_BASE: u64 = 0x0000_00ff_c000_0000;
const KMD_EXT_PD1_INDEX: usize = 510;
const KMD_EXT_TABLES: usize = 128;
const KMD_EXT_VA_END: u64 = KMD_EXT_VA_BASE + (KMD_EXT_TABLES as u64) * 0x20_0000;
const KMD_EXT_SIB_VA_BASE: u64 = KMD_EXT_VA_BASE + (KMD_EXT_WINDOWS as u64) * KMD_CH_GR_STRIDE;
const KMD_EXT_CH_VA_BASE: u64 = KMD_EXT_SIB_VA_BASE + (KMD_EXT_WINDOWS as u64) * KMD_SIB_CH_STRIDE;
const _: () =
    assert!(KMD_EXT_CH_VA_BASE + (KMD_EXT_WINDOWS as u64) * KMD_CH_STRIDE <= KMD_EXT_RINGS_VA_BASE);
/// The last 10 MiB before [`KMD_EXT_VA_END`]: the large rings of all hardware queues in an address space.
const KMD_EXT_RINGS_VA_BASE: u64 = KMD_EXT_VA_END - 0xa0_0000;

/// Addresses of a channel window.
struct WindowVas {
    /// GPFIFO ring, fence pushbuffer, semaphore.
    channel: u64,
    /// `MAIN` and `PATCH`, or the context of a video engine.
    context: u64,
    /// First sibling channel.
    siblings: u64,
}

const fn window_vas(win: usize) -> WindowVas {
    let (channel, context, siblings, n) = if win < KMD_CH_BASE_WINDOWS {
        (KMD_VA_BASE, KMD_CH_GR_VA_BASE, KMD_SIB_VA_BASE, win)
    } else {
        (
            KMD_EXT_CH_VA_BASE,
            KMD_EXT_VA_BASE,
            KMD_EXT_SIB_VA_BASE,
            win - KMD_CH_BASE_WINDOWS,
        )
    };
    WindowVas {
        channel: channel + n as u64 * KMD_CH_STRIDE,
        context: context + n as u64 * KMD_CH_GR_STRIDE,
        siblings: siblings + n as u64 * KMD_SIB_CH_STRIDE,
    }
}

/// Private 2 MiB KMD GPU VA window inside 40-bit GPFIFO segment (`PD2[3] -> PD1[511] -> PD0[255]`).
/// Covers `512` x `4 KiB` pages: 16 windows (`HwChannel::win`) x 32 pages (`0x2_0000` B per channel).
pub const KMD_VA_BASE: u64 = 0x0000_00ff_ffe0_0000;
/// Private 510 MiB KMD GR context buffer GPU VA window (`PD2[3] -> PD1[511] -> PD0[0..255]`):
/// - `0x0000_00ff_e000_0000..0x0000_00ff_f800_0000` (384 MiB): GPU-global GR context buffers from below, and from above the
///   buffers for stopped compute shaders ([`PREEMPT_VA_END`]). On an RTX 4090 the first ones end at 98 MiB, and each of the
///   others takes 32 MiB.
/// - `0x0000_00ff_f800_0000..0x0000_00ff_fc00_0000` (64 MiB): 16 x 4 MiB fixed per-channel `MAIN` + `PATCH`
pub const KMD_GR_VA_BASE: u64 = 0x0000_00ff_e000_0000;
const _: () = assert!(KMD_EXT_VA_END <= KMD_GR_VA_BASE);
const KMD_CH_GR_VA_BASE: u64 = 0x0000_00ff_f800_0000;
const KMD_CH_GR_STRIDE: u64 = 0x0040_0000; // 4 MiB per channel (>= 0x377000 + 0x9000)
/// GPFIFO ring, fence pushbuffer and semaphore of a channel.
const KMD_CH_STRIDE: u64 = 0x0002_0000;
/// `0x0000_00ff_fc00_0000..0x0000_00ff_fd00_0000` (16 MiB): 16 channels x 7 siblings x 128 KiB
const KMD_SIB_VA_BASE: u64 = 0x0000_00ff_fc00_0000;
const KMD_SIB_CH_STRIDE: u64 = 0x0010_0000; // 1 MiB per HwChannel (up to 8 x 128 KiB)
const _: () = {
    use nv_win_core::mmu::{RAY_TRACING_PAGE, RAY_TRACING_PAGE_BYTES};
    let siblings_end = KMD_SIB_VA_BASE + KMD_CH_BASE_WINDOWS as u64 * KMD_SIB_CH_STRIDE;
    assert!(RAY_TRACING_PAGE >= siblings_end);
    let program = nv_win_core::gdi::PROGRAM_VA;
    assert!(program >= RAY_TRACING_PAGE + RAY_TRACING_PAGE_BYTES as u64);
    assert!(program + nv_win_core::gdi::BYTES as u64 <= KMD_VA_BASE);
};
const KMD_SIB_SLOT_STRIDE: u64 = 0x0002_0000; // 128 KiB per sibling channel
/// Seven for the lists of a job.
const GR0_SIBLING_COUNT: usize = JOB_LISTS - 1;
const _: () = assert!(GR0_SIBLING_COUNT as u64 * KMD_SIB_SLOT_STRIDE <= KMD_SIB_CH_STRIDE);
const SIB_GPFIFO_RING_BYTES: usize = 0x8000; // 32 KiB = 4,096 GPFIFO entries per sibling
const SIB_GPFIFO_ENTRIES: u32 = (SIB_GPFIFO_RING_BYTES / 8) as u32;
const SIB_GPFIFO_MASK: u32 = SIB_GPFIFO_ENTRIES - 1;
const KMD_GR_PT_SLOTS: usize = 255;
const KMD_PD2_INDEX: usize = (nv_win_core::mmu::DRIVER_WINDOW.start >> 38) as usize;
const _: () = assert!(KMD_EXT_VA_BASE >> 38 == KMD_PD2_INDEX as u64);
const KMD_PD1_INDEX: usize = 511;
const KMD_PD0_INDEX: usize = 255;

/// Number of GPU-wide global GR context buffers managed for `PROMOTE_CTX`; the last two (`FECS_EVENT`,
/// `PRIV_ACCESS_MAP`) are promoted on GA10x only and have size 0 on `GB202`.
const GR_GLOBAL_COUNT: usize = 9;
/// `PROMOTE_CTX` buffer IDs of the global buffers: BUNDLE_CB, PAGEPOOL, ATTRIBUTE_CB, RTV_CB, GFXP_POOL,
/// GFXP_CTRL_BLK, UNRESTRICTED_PRIV_ACCESS_MAP, FECS_EVENT, PRIV_ACCESS_MAP.
/// PRIVILEGE_KERNEL channels on PF map bufferId = 11 (UNRESTRICTED_PRIV_ACCESS_MAP), NOT 10.
const GR_GLOBAL_IDS: [u16; GR_GLOBAL_COUNT] = [3, 4, 5, 6, 7, 8, 11, 9, 10];
/// The first ones are for the work of the shader stages.
const GR_GLOBAL_RENDER: usize = 4;
/// Their slots in `engineContextBuffersInfo` (`0x2080_0a32`).
const GR_GLOBAL_SLOTS: [usize; GR_GLOBAL_COUNT] =
    [0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x18, 0x17, 0x18];
/// The ones `PROMOTE_CTX` initializes, once per GPU.
const GR_GLOBAL_INIT_ONCE: [bool; GR_GLOBAL_COUNT] =
    [false, false, false, false, false, true, true, true, true];
/// Index of `PRIV_ACCESS_MAP` (id 10): initialized but never mapped for a privileged channel (`bNonmapped`).
const GR_GLOBAL_NONMAPPED: usize = 8;
/// The range of a kernel-managed VA space that GSP-RM maps in itself (`SPLIT_VAS_SERVER_RM_MANAGED_VA_START` / `_SIZE`).
const SPLIT_VAS_START: u64 = 0x1_0000_0000;
const SPLIT_VAS_SIZE: u64 = 0x2000_0000;
/// `NV90F1_CTRL_CMD_VASPACE_COPY_SERVER_RESERVED_PDES`.
const CTRL_VASPACE_COPY_SERVER_RESERVED_PDES: u32 = 0x90f1_0106;
/// The slot of the buffer for compute shaders that are stopped in the middle (`COMPUTE_PREEMPT`): 256 KiB per SM on GA10x and AD10x.
const COMPUTE_PREEMPT_SLOT: usize = 0x0a;
/// End of their addresses. The first one is right below it, and the global context buffers come from the other side
/// (`HwVaSpace::next_gr_va`).
const PREEMPT_VA_END: u64 = KMD_CH_GR_VA_BASE;
/// `NV_LITTER_NUM_SUBCTX` on Blackwell `GB202`: 64 x 4 KiB per-VEID subcontext headers appended to `MAIN`.
const GB202_SUBCTX_HEADER_BYTES: usize = 64 * 0x1000;

/// Per-channel GPFIFO ring size: `64 KiB` (`8,192` x `8 B` entries = `16` x `4 KiB` pages).
const GPFIFO_RING_BYTES: usize = 0x1_0000;
pub(crate) const GPFIFO_ENTRIES: u32 = (GPFIFO_RING_BYTES / 8) as u32;
const GPFIFO_MASK: u32 = GPFIFO_ENTRIES - 1;
/// What the driver adds to a job: the entry that reports its end.
const JOB_ENDS: u32 = 1;
/// Places of a ring that the entries in the lists of a job leave free: for [`JOB_ENDS`], for up to 32 entries that release the
/// fences of a queue, and one that is never given away.
const PLACES_LEFT: u32 = 0x100;

/// What the libraries of games hear about the channel of a context on this node. No job may be longer than the ring it goes to.
pub fn channel_answer(node_ordinal: u32) -> ChannelAnswer {
    // The jobs of a graphics queue on node 3 have a second list, for the compute child.
    let child = is_ampere() && node_ordinal == 3;
    let places = if child {
        SIB_GPFIFO_ENTRIES
    } else {
        GPFIFO_ENTRIES
    };
    ChannelAnswer {
        entries: places - PLACES_LEFT,
    }
}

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
const CTRL_GPU_GET_CONSTRUCTED_FALCON_INFO: u32 = 0x2080_01b0;
const CTRL_GR_CTXSW_ZCULL_BIND: u32 = 0x2080_1207;
/// `NV2080_CTRL_CMD_GR_CTXSW_PREEMPTION_BIND` (0x70 B) as 621.47 passes it on to GSP-RM (`1403cfe80`).
const CTRL_INTERNAL_GR_CTXSW_PREEMPTION_BIND: u32 = 0x2080_0a09;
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
/// `HwChannel::stopping`: nobody wants the channel to stop; GSP-RM has been asked, once; it is off its engine for good.
pub const STOP_NONE: u32 = 0;
pub const STOP_ASKED: u32 = 1;
pub const STOP_DONE: u32 = 2;
const CTRL_CHAN_GET_WORK_SUBMIT_TOKEN: u32 = 0xc36f_0108;

/// Blackwell `GB202` PF VREG MMU TLB invalidate & L2 sysmem invalidate BAR0 offsets (`gb100/dev_vm.h`).
const BAR0_MMU_INVALIDATE: u32 = 0x00b8_30b0;
const BAR0_L2_SYSMEM_INVALIDATE: u32 = 0x00b8_0f10;
const BAR0_L2_SYSMEM_INVALIDATE_COMPLETED: u32 = 0x00b8_0f14;

/// The flush before a job. GA10x and AD10x need one only after a change. Without this every job began with an empty
/// TLB, and a small one took 30 us longer.
pub fn flush_before_job(bar0: &mut MappedBar0) {
    if !is_ampere() || bar0.has_changed_pages() {
        flush_tlb_gb202(bar0);
    }
}

/// Exact R620.85.02 Blackwell `GB202` synchronous MMU TLB flush (`ACK_GLOBALLY | SYS_MEMBAR | ALL_PDB | ALL_VA`)
/// + GPU L2 sysmem cache invalidation so newly updated PTEs/PDEs and user-mode pushbuffers are immediately coherent.
#[inline(never)]
pub fn flush_tlb_gb202(bar0: &mut MappedBar0) {
    bar0.begin_flush();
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

/// Bit 31: the cards of this driver file are of the GA10x kind. Below it: how many of them there are.
static KIND: AtomicU32 = AtomicU32::new(0);
const GA10X_KIND: u32 = 1 << 31;

/// Before a card starts. Cards of the GA10x kind (`ga10x`: TU10x, TU11x, GA10x and AD10x) have GMMU Ver2 page tables, classes and a TLB
/// invalidate of their own. The others are Blackwell GB202. One driver file runs several cards of one kind: false for a card of
/// the other kind than those that run already.
pub fn join_cards(ga10x: bool) -> bool {
    let bit = if ga10x { GA10X_KIND } else { 0 };
    KIND.try_update(Ordering::AcqRel, Ordering::Acquire, |kind| {
        let cards = kind & !GA10X_KIND;
        (cards == 0 || kind & GA10X_KIND == bit).then_some(bit | (cards + 1))
    })
    .is_ok()
}

/// After `join_cards`, when the card has stopped.
pub fn leave_cards() {
    KIND.fetch_sub(1, Ordering::AcqRel);
}

/// The cards of this driver file took the GA10x start path. True on Turing and AD10x as well.
#[inline]
pub fn is_ampere() -> bool {
    KIND.load(Ordering::Relaxed) & GA10X_KIND != 0
}

/// Lets the directory entry (PD0) at `entry` point to a table of 4 KiB pages in system memory.
unsafe fn write_table_entry(entry: *mut u64, table: u64) -> Option<()> {
    let system = Aperture::SystemCoherent;
    let [lo, hi] = mmu_dual_pde0(None, Some((table, system, is_ampere()))).ok()?;
    unsafe {
        ptr::write_volatile(entry, lo);
        ptr::write_volatile(entry.add(1), hi);
    }
    Some(())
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

/// The entry of a page of 4 KiB, 64 KiB or 2 MiB for a program, with the kind of what lies there. Blackwell knows only one
/// kind without compression.
pub fn mmu_page(
    p: Pte,
    page: u64,
    kind: u8,
    lines: TagLines,
) -> Result<u64, nv_win_core::mmu::Error> {
    if is_ampere() {
        encode_page_v2(p, page, kind, lines)
    } else {
        encode_pte_v3_with_kind(p, 6)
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

/// The entry for a `DXGK_PTE` that maps nothing: `invalid`, or on Ver2 the one that reads as zero if the flags ask for it
/// (only Ver2 reports `ZeroInPteSupported`).
#[inline]
pub fn mmu_unmapped(flags: u64, invalid: u64) -> u64 {
    if is_ampere() {
        nv_win_core::mmu::wddm_unmapped_v2(flags)
    } else {
        invalid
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

/// GA10x: logs host state for a hang, register layout from nouveau `ga100` (`top`, `fifo`): for GR and each copy
/// engine in the device info (0x22800), its runlist's engine status (`HgEng`: type << 8 | instance, runlist base,
/// ENGINE_STATUS +0x200 + 0x40 e, +0x224 + 0x40 e, runlist interrupts +0x100); then each PBDMA that has an
/// interrupt or is busy (`HgPbd`: id, INTR_0 0x40108, INTR_1 0x40148, CHID 0x40120 << 32 | STATUS 0x4015c).
#[inline(never)]
pub fn log_fifo_state(bar0: &mut MappedBar0) {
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
                let (blo, bhi, sub) = (
                    bar0.read32(rl + 0x80),
                    bar0.read32(rl + 0x84),
                    bar0.read32(rl + 0x88),
                );
                let base = u64::from(bhi & 0xff) << 32 | u64::from(blo & 0xffff_f000);
                klog::record(
                    b"HgRlB",
                    u64::from(ty << 8 | inst),
                    u64::from(blo),
                    u64::from(bhi),
                    u64::from(sub),
                );
                if blo & 3 == 0 && base != 0 {
                    for k in 0..u64::from(sub & 0xffff).min(8) {
                        let lo = vram_read64(bar0, base + k * 16);
                        let hi = vram_read64(bar0, base + k * 16 + 8);
                        klog::record(
                            b"HgRlE",
                            u64::from(ty << 8 | inst) << 32 | k,
                            lo,
                            hi,
                            base + k * 16,
                        );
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
        let (i0, i1, st) = (
            bar0.read32(b + 0x108),
            bar0.read32(b + 0x148),
            bar0.read32(b + 0x15c),
        );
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
                klog::record(
                    b"HgPbR",
                    u64::from(o),
                    w(0) << 32 | w(1),
                    w(2) << 32 | w(3),
                    w(4) << 32 | w(5),
                );
            }
        }
    }
}

/// GA10x (not GA100) classes: upstream nvdriver `chip_arch.rs` `PrimaryClasses` (Ampere, impl != 0).
const CLASS_AMPERE_CHANNEL_GPFIFO_A: u32 = 0xc56f;
const CLASS_AMPERE_COMPUTE_B: u32 = 0xc7c0;
const CLASS_AMPERE_B: u32 = 0xc797;
const CLASS_AMPERE_DMA_COPY_B: u32 = 0xc7b5;
/// AD10x: own 3D and compute classes, Ampere's channel and copy classes (stock 621.47 class list of an AD107).
const CLASS_ADA_COMPUTE_A: u32 = 0xc9c0;
const CLASS_ADA_A: u32 = 0xc997;
/// TU10x and TU11x (upstream nvdriver `chip_arch.rs` `PrimaryClasses`).
const CLASS_TURING_CHANNEL_GPFIFO_A: u32 = 0xc46f;
const CLASS_TURING_COMPUTE_A: u32 = 0xc5c0;
const CLASS_TURING_A: u32 = 0xc597;
const CLASS_TURING_DMA_COPY_A: u32 = 0xc5b5;

/// The classes of a card.
#[derive(Clone, Copy)]
struct Classes {
    channel: u32,
    compute: u32,
    graphics: u32,
    copy: u32,
}

const BLACKWELL_CLASSES: Classes = Classes {
    channel: CLASS_BLACKWELL_CHANNEL_GPFIFO_B,
    compute: CLASS_BLACKWELL_COMPUTE_B,
    graphics: CLASS_BLACKWELL_B,
    copy: CLASS_BLACKWELL_DMA_COPY_B,
};
const AMPERE_CLASSES: Classes = Classes {
    channel: CLASS_AMPERE_CHANNEL_GPFIFO_A,
    compute: CLASS_AMPERE_COMPUTE_B,
    graphics: CLASS_AMPERE_B,
    copy: CLASS_AMPERE_DMA_COPY_B,
};
/// TU10x and TU11x: the other rules of GA10x hold for them, too.
const TURING_CLASSES: Classes = Classes {
    channel: CLASS_TURING_CHANNEL_GPFIFO_A,
    compute: CLASS_TURING_COMPUTE_A,
    graphics: CLASS_TURING_A,
    copy: CLASS_TURING_DMA_COPY_A,
};
/// AD10x: only the 3D and compute classes differ from GA10x.
const ADA_CLASSES: Classes = Classes {
    compute: CLASS_ADA_COMPUTE_A,
    graphics: CLASS_ADA_A,
    ..AMPERE_CLASSES
};

/// What the channels of a card share with the rest of its driver. It belongs to the adapter: it is there before the first channel
/// and goes after the last one. Zero-valid.
pub struct Shared {
    /// Wakes the completion poller of the card.
    pub(crate) wake: crate::dxgk::Wake,
    /// Channels GSP-RM has shut down. Only as fresh as the last event drain.
    pub(crate) errors: ChannelErrors,
    pub(crate) own: OwnMemory,
    /// So many managers there were. Each has its own object numbers, as a hardware queue may outlive the manager of its channel.
    managers: AtomicU32,
}

/// The TLB invalidate of TU10x to AD10x: `TRIGGER | ACK_GLOBALLY | SYS_MEMBAR | ALL_PDB | ALL_VA`, which 621.47 writes to
/// `NV_VIRTUAL_FUNCTION_PRIV_MMU_INVALIDATE` (1403ad171). Without an acknowledgement the trigger bit goes away while engines
/// still use the old pages. No GB202 L2 sysmem step.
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
    bar0.write32(BAR0_MMU_INVALIDATE, 0x8000_00c3);
    wait(bar0);
    fence(Ordering::SeqCst);
}

/// Engine types (`NV2080_ENGINE_TYPE_*`, `621.73.03`).
const ENGINE_GR0: u32 = 1;
const ENGINE_COPY0: u32 = 9;
/// The second of the two copy engines that share GR's runlist (GA10x), used by runqueue 1.
const ENGINE_COPY1: u32 = 0x0a;
/// `NV2080_CTRL_CMD_CE_UPDATE_CLASS_DB`: a bit for each copy engine that nothing is behind.
const CTRL_CE_UPDATE_CLASS_DB: u32 = 0x2080_2a06;
/// `NV2080_CTRL_CMD_GPU_GET_ENGINES_V2`: how many engines, then their types.
const CTRL_GPU_GET_ENGINES_V2: u32 = 0x2080_0170;
const GET_ENGINES_MAX: usize = 84;
/// `NVOS04_FLAGS_GROUP_CHANNEL_RUNQUEUE_ONE | NVOS04_FLAGS_GROUP_CHANNEL_THREAD_ONE`: a compute channel in the group's
/// ASYNC subcontext, fed by GR's second runqueue. The stock driver gives a group's compute child these flags.
const COMPUTE_CHILD_FLAGS: u32 = 1 << 28 | 1 << 4;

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
    /// Lazy 4 KiB page tables for `PD0[0..255]` (`KMD_GR_VA_BASE`).
    pub kmd_gr_pts: [Option<DmaAllocation>; KMD_GR_PT_SLOTS],
    /// PD0 page and page tables of the windows from the 17th on.
    pub kmd_ext_dma: Option<DmaAllocation>,
    /// The memory at `RAY_TRACING_PAGE`.
    pub ray_tracing_dma: Option<DmaAllocation>,
    /// See [`HwExecManager::map_gdi`].
    pub gdi_dma: Option<DmaAllocation>,
    /// Mapped GPU VAs for the 8 GPU-global GR context buffers inside this VASpace.
    pub global_gr_vas: [u64; GR_GLOBAL_COUNT],
    /// Next free 64 KiB-aligned GPU VA inside `KMD_GR_VA_BASE..KMD_VA_BASE`.
    pub next_gr_va: u64,
}

impl HwVaSpace {
    /// Gives back the driver's own page tables and pages. GSP-RM must not know the address space any more.
    fn release(&mut self) {
        for page in [
            &mut self.pd4_dma,
            &mut self.pd3_dma,
            &mut self.kmd_pd1_dma,
            &mut self.kmd_pd0_dma,
            &mut self.kmd_pt_dma,
            &mut self.kmd_ext_dma,
            &mut self.ray_tracing_dma,
            &mut self.gdi_dma,
        ]
        .into_iter()
        .chain(&mut self.kmd_gr_pts)
        {
            page.take();
        }
        self.global_gr_vas = [0; GR_GLOBAL_COUNT];
        self.next_gr_va = KMD_GR_VA_BASE;
        self.root_pd2_pa = 0;
        self.in_use = false;
    }
}

/// GPU-wide global GR context buffer descriptors & DMA allocations (`GB202` `bClientRmAllocatedCtxBuffer`).
pub struct GrGlobalCtx {
    pub queried: bool,
    pub initialized: bool,
    pub main_size: usize,
    /// Bytes of the per-subcontext headers at the end of `main_size`.
    pub header_bytes: usize,
    pub patch_size: usize,
    /// Bytes for the compute shaders of a context that are stopped in the middle, 0 when `MAIN` has room for them.
    pub compute_preempt: usize,
    pub sizes: [usize; GR_GLOBAL_COUNT],
    pub bufs: [Option<ContextBuffer>; GR_GLOBAL_COUNT],
    /// Status of the last `PROMOTE_CTX`.
    pub promote_status: u32,
    /// GA10x golden context: an attempt was made / GSP-RM captured the image.
    pub golden_tried: bool,
    pub golden_done: bool,
    /// The channel of [`HwExecManager::start_gr_scrubber`], for as long as GSP-RM runs.
    gr_scrubber: Option<InternalChannel>,
}

/// The RM objects of a graphics channel of the driver's own.
#[derive(Clone, Copy)]
struct InternalObjects {
    client: u32,
    device: u32,
    vaspace: u32,
    channel: u32,
    group: u32,
    graphics: u32,
}

/// [`InternalObjects`] and the memory behind them.
struct InternalChannel {
    objects: InternalObjects,
    va_idx: usize,
    /// GSP-RM may have the channel.
    owned: bool,
    _tables: Option<[DmaAllocation; 2]>,
    _pages: [DmaAllocation; 2],
    _instance: ContextBuffer,
    _context: (Option<ContextBuffer>, Option<ContextBuffer>),
}

/// `KGRAPHICS_SCRUBBER_HANDLE_*`: GSP-RM looks the channel up by this handle. The client is upstream nvdriver's
/// (`kernel_client::GR_SCRUBBER`).
const GR_SCRUBBER: InternalObjects = InternalObjects {
    client: 0xc1e0_f004,
    device: 0xcaf0_0000,
    vaspace: 0xdada_0042,
    channel: 0xdada_0045,
    group: 0xcaf0_0002,
    graphics: 0xdada_0046,
};
const GR_SCRUBBER_SUBDEVICE: u32 = 0xcaf0_0001;
/// `NV0080_CTRL_CMD_INTERNAL_KGR_INIT_BUG4208224_WAR` { bTeardown }.
const CTRL_KGR_INIT_BUG4208224_WAR: u32 = 0x0080_2046;

/// The last fence that a channel has written into its semaphore.
fn last_fence(semaphore: Option<&DmaAllocation>) -> u32 {
    semaphore.map_or(0, |s| unsafe {
        ptr::read_volatile(s.as_ptr().cast::<u32>())
    })
}

/// Gives the semaphore of a channel without open jobs the fence before `next`, when what stands there would look like the end of
/// that job. `last` is the fence of its last job, 0 when it had none.
fn start_fences(semaphore: &AtomicU64, last: u32, next: u32) -> bool {
    let va = semaphore.load(Ordering::Acquire);
    let anew = va != 0 && needs_new_start(last, next);
    if anew {
        unsafe { ptr::write_volatile(va as *mut u64, u64::from(next.wrapping_sub(1))) };
        fence(Ordering::SeqCst);
    }
    anew
}

/// Slots of 64 bytes in a channel's fence pushbuffer. The rest of the page (from 0xF80) holds its init methods.
const FENCE_SLOTS: u32 = 62;
/// What [`write_fence`] fills of a slot, and which word of it has the fence.
const FENCE_BYTES: u32 = 32;
const FENCE_VALUE_WORD: usize = 3;

/// Writes the methods that report a job done into the next slot of a fence pushbuffer: `fence` into the channel's
/// semaphore, then the host's NON_STALL_INTERRUPT. Returns the offset of the slot.
///
/// The slots go round per channel. Fence ids count the jobs of all contexts of a node: a slot chosen by fence id could
/// still belong to a waiting job, which then reported the fence of the later one.
///
/// A video engine writes the semaphore itself, with a method that runs after the EXECUTE before it. It gets its next job
/// while one is still running, and between the two it looks idle to the host, so a host release that waits for idle came
/// one job too early (RTX 4060: the encoder's status for a picture was read before the picture was finished).
unsafe fn write_fence(
    pushbuffer: &mut DmaAllocation,
    slot: &mut u32,
    sem_va: u64,
    fence_id: u32,
    video: bool,
) -> usize {
    let offset = (*slot % FENCE_SLOTS) as usize * 64;
    *slot = (*slot + 1) % FENCE_SLOTS;
    let (hi, lo) = ((sem_va >> 32) as u32, sem_va as u32);
    let words = if video {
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
    let at = unsafe { pushbuffer.as_mut_ptr().add(offset).cast::<u32>() };
    for (i, word) in words.into_iter().enumerate() {
        unsafe { ptr::write_volatile(at.add(i), word) };
    }
    offset
}

/// Whether the rings of a group have room for a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Room {
    Now,
    /// When the host has read more of what stands in them.
    Later,
    /// The job is longer than a ring.
    Never,
}

/// Which channel of its group runs an entry of a job.
#[derive(Clone, Copy)]
pub enum Lists<'a> {
    /// The channel of the context runs all of them.
    Own,
    /// The job says it (`JobLists::counts`).
    Named(&'a [u8; JOB_LISTS]),
    /// The pushbuffer says it: each channel has a ring of 4 MiB, one behind the other (old data of the CUDA library).
    ByRing,
}

/// Sibling hardware channel (`subctx 1..7`) inside a `GR0` TSG for concurrent multi-PB execution.
pub struct SiblingChannel {
    pub ready: bool,
    pub chan_handle: u32,
    pub compute_handle: u32,
    pub gr3d_handle: u32,
    pub twod_handle: u32,
    pub copy_handle: u32,
    pub work_submit_token: u32,
    pub gp_put: u32,
    pub ring: RingUse,
    /// Slot of the next job in the fence pushbuffer, see [`write_fence`].
    pub fence_slot: u32,
    pub gpfifo_va: u64,
    pub fence_pb_va: u64,
    pub sem_va: u64,
    /// The ring of a hardware queue instead of its own.
    pub queue: queues::UserRing,
    pub next: next_ring::NextRing,
    /// The value of its progress fence when the poller last looked.
    pub queue_seen: AtomicU64,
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
    /// The program its context belongs to. 0: nobody.
    pub process: u64,
    /// `STOP_NONE`, `STOP_ASKED` or `STOP_DONE`: see `dxgk::ended`.
    pub stopping: AtomicU32,
    /// A `taken_back::Place`: where the program is while others have its node. See `dxgk::switch`.
    pub place: AtomicU32,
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
    /// `NV2080_ENGINE_TYPE` the channel was made for.
    pub engine_type: u32,
    pub cid: u32,
    pub gp_put: u32,
    pub ring: RingUse,
    /// Slot of the next job in the fence pushbuffer, see [`write_fence`].
    pub fence_slot: u32,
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
    pub main_ctx_dma: Option<ContextBuffer>,
    pub patch_ctx_dma: Option<ContextBuffer>,
    /// Where stopped compute shaders are kept, and its address for the card.
    pub preempt_dma: Option<ContextBuffer>,
    pub preempt_va: u64,
    pub wish: ChannelWish,
    /// Its group takes hardware queues.
    pub queues: bool,
    /// The context share of its subcontext when that is a group on the graphics engine, else 0.
    pub share: u32,
    /// What Windows knows about lost jobs in its hardware queues.
    pub word: queues::Word,
    /// See [`HwExecManager::stands_still`].
    pub stood_at: u64,
    /// Its group belongs to another context, see [`ChannelWish::joins`].
    pub guest: bool,
    pub num_siblings: u8,
    pub siblings: members::Members,
}

impl SiblingChannel {
    /// Its next job reports `fence_id` when it ends.
    fn expect(&self, fence_id: u32) {
        let last = self.submitted_fence.load(Ordering::Acquire);
        if last == 0 || last_fence(self.sem_dma.as_ref()) == last {
            start_fences(&self.sem_cpu_va, last, fence_id);
        }
        self.submitted_fence.store(fence_id, Ordering::Release);
    }
}

impl HwChannel {
    /// A job of this channel has not been seen to end.
    pub fn has_open_jobs(&self) -> bool {
        fence_after(
            self.submitted_fence.load(Ordering::Acquire),
            self.notified_fence.load(Ordering::Acquire),
        )
    }

    /// Its next job reports `fence_id` when it ends.
    fn expect(&self, fence_id: u32) {
        let last = self.submitted_fence.load(Ordering::Acquire);
        if !self.has_open_jobs() && start_fences(&self.sem_cpu_va, last, fence_id) {
            let before = fence_id.wrapping_sub(1);
            self.notified_fence.store(before, Ordering::Release);
            self.submitted_fence.store(before, Ordering::Release);
        }
    }

    /// Takes the whole group off its engine, whether its job has ended or not. When the job does not let go, GSP-RM resets
    /// the engine, which takes seconds. True: nothing of it runs any more.
    ///
    /// The caller owns the GSP session.
    pub(crate) fn stop_now(&self, gsp: &mut GspRuntimeSession, bar: &mut MappedBar0) -> bool {
        let client = gsp.static_info.internal_client;
        core::iter::once(self.chan_handle)
            .chain(self.siblings.iter().map(|s| s.chan_handle))
            .filter(|&member| member != 0)
            .all(|member| {
                let immediate = &mut [1];
                let cmd = CTRL_CHAN_STOP_CHANNEL;
                gsp.forward_rm_control_obj_live(bar, client, member, cmd, immediate)
                    == Ok(nv_win_abi::NvStatus::OK)
            })
    }

    /// Takes the whole group off the card, wherever it is, or lets it go on there. The caller owns the GSP session.
    #[inline(never)]
    pub(crate) fn switch(
        &self,
        gsp: &mut GspRuntimeSession,
        bar: &mut MappedBar0,
        run: bool,
    ) -> bool {
        #[cfg(test)]
        if let Some(answer) = crate::host::switched(self.context_handle, run) {
            return answer;
        }
        let client = gsp.static_info.internal_client;
        let subdevice = gsp.static_info.internal_subdevice;
        let others = self.siblings.iter().map(|s| s.chan_handle);
        let members = core::iter::once(self.chan_handle).chain(others);
        if run {
            // Windows may have moved its memory meanwhile.
            flush_before_job(bar);
        }
        if !run_or_stop(gsp, bar, client, subdevice, members, run) {
            return false;
        }
        if run {
            // The host does not look at a channel that is off when somebody rings for it.
            let others = self.siblings.iter().filter(|s| s.ready);
            for token in core::iter::once(self.work_submit_token)
                .chain(others.map(|s| s.work_submit_token))
                .filter(|&token| token != 0)
            {
                bar.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, token);
            }
        }
        true
    }

    /// Something has been put into one of its rings. A group that is off the card has to come back for it: the completion
    /// poller sees to that.
    pub(crate) fn wake_when_off(&self, wake: &crate::dxgk::Wake) {
        if self.place.load(Ordering::Acquire) != 0 {
            wake.wake();
        }
    }

    /// Both are in one channel group.
    fn is_with(&self, other: &Self) -> bool {
        self.in_use && other.in_use && self.tsg_handle != 0 && self.tsg_handle == other.tsg_handle
    }

    /// The error GSP-RM ended this channel with, or another one of its group: they go together. `all` are the channels of the
    /// card.
    pub fn failure(
        &self,
        all: &[Self],
        errors: &ChannelErrors,
    ) -> Option<nv_win_core::gpu::submit_fence::Fault> {
        if self.stopping.load(Ordering::Acquire) == STOP_DONE {
            return Some(Default::default());
        }
        self.own_failure(errors).or_else(|| {
            all.iter()
                .filter(|c| c.is_with(self))
                .find_map(|c| c.own_failure(errors))
        })
    }

    fn own_failure(&self, errors: &ChannelErrors) -> Option<nv_win_core::gpu::submit_fence::Fault> {
        errors
            .find(self.engine_type, self.work_submit_token)
            .or_else(|| {
                self.siblings
                    .iter()
                    .filter(|s| s.ready)
                    .find_map(|s| errors.find(self.engine_type, s.work_submit_token))
            })
    }
}

/// A context buffer of an engine. Those that the graphics engine works with all the time belong into VRAM: from system
/// memory a change of the context took 100 us, and what one shader stage gives to the next went over PCI Express.
pub enum ContextBuffer {
    System(DmaAllocation),
    Video(OwnVram),
}

impl ContextBuffer {
    /// Zeroed, in VRAM as long as there is some. PASSIVE_LEVEL.
    unsafe fn alloc(memory: &OwnMemory, size: usize) -> Option<Self> {
        if let Some(own) = OwnVram::alloc(memory, size) {
            return Some(Self::Video(own));
        }
        unsafe { DmaAllocation::alloc_coherent(size, DEFAULT_DMA_MAX_PHYS) }.map(Self::System)
    }

    fn address(&self) -> u64 {
        match self {
            Self::System(dma) => dma.phys_addr(),
            Self::Video(own) => own.address(),
        }
    }

    fn size(&self) -> usize {
        match self {
            Self::System(dma) => dma.size(),
            Self::Video(own) => own.bytes(),
        }
    }

    /// `physAttr` of `PROMOTE_CTX`: VRAM (0), or APERTURE_COH_SYS (1) | GPU_CACHEABLE_NO (1 << 2).
    fn attributes(&self) -> u32 {
        match self {
            Self::System(_) => 5,
            Self::Video(_) => 0,
        }
    }

    fn is_video(&self) -> bool {
        matches!(self, Self::Video(_))
    }
}

/// Adapter-wide NonPagedPool manager for live Blackwell VASpaces and hardware channels.
pub struct HwExecManager {
    pub next_rm_handle: u32,
    /// An address space for the next program.
    pub(crate) spare: spare::Spare,
    pub last_ce_pb_pa: u64,
    pub poller_epoch: AtomicU64,
    pub gr_global: GrGlobalCtx,
    pub vaspaces: [HwVaSpace; MAX_HW_VASPACES],
    pub channels: [HwChannel; MAX_HW_CHANNELS],
    /// So many of them were in use at some time, see [`Self::slots`].
    peak: AtomicU32,
    /// Off-stack scratch buffer for GSP-RM alloc/control payloads (largest: `0xfc0` B KGR_GET_INFO).
    pub rpc_buf: [u8; 0x1000],
    /// The last [`Self::ensure_channel_live`] built a channel that did not finish its self-test: it must be
    /// destroyed, never used.
    pub self_test_failed: bool,
    /// The board, for the video engine behind a node ordinal.
    pub identity: Option<nv_win_core::gpu::ProbedIdentity>,
    /// The copy engines of nodes 1 and 2, see [`Self::copy_engine`]. 0 = not chosen yet.
    pub copy_engines: [u32; 2],
    shared: *const Shared,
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

/// Takes all `channels` off the card with one question to GSP-RM, or with `run` lets them go on.
#[inline(never)]
fn run_or_stop(
    gsp: &mut GspRuntimeSession,
    bar0: &mut MappedBar0,
    client: u32,
    subdevice: u32,
    channels: impl Iterator<Item = u32>,
    run: bool,
) -> bool {
    use nv_win_core::rmapi::stop_channels::{write, BYTES, CONTROL};
    let mut question = [0; BYTES];
    write(client, channels, run, &mut question).is_some()
        && gsp.forward_rm_control_obj_live(bar0, client, subdevice, CONTROL, &mut question)
            == Ok(NvStatus::OK)
}

/// [`write_mem_desc`] of a part of `memory`, which may be in VRAM.
fn write_mem_desc_of(buf: &mut [u8], off: usize, memory: &ContextBuffer, at: u64, size: u64) {
    /// `ADDR_FBMEM` and `NV_MEMORY_UNCACHED`.
    const VIDEO: [u32; 2] = [2, 1];
    write_mem_desc(buf, off, memory.address() + at, size);
    if memory.is_video() {
        buf[off + 16..off + 20].copy_from_slice(&VIDEO[0].to_le_bytes());
        buf[off + 20..off + 24].copy_from_slice(&VIDEO[1].to_le_bytes());
    }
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
fn now_us() -> u64 {
    crate::nt::qpc_us()
}

/// Longest wait for a new GA10x channel's self-test. A busy GPU can keep it waiting for its first turn.
const SELF_TEST_MAX_US: u64 = 2_000_000;
/// Hardware channel id in a GA10x work submit token (the runlist id is above it).
const GA10X_TOKEN_CHID_MASK: u32 = 0xfff;

/// A page of the driver's own VRAM.
fn own_page(address: u64) -> Pte {
    Pte {
        address,
        aperture: Aperture::Video,
        protection: Protection::ReadWriteAtomic,
        cached: true,
        access_counters_disabled: false,
    }
}

/// The table entry for 4 KiB of a context buffer, in the driver's own VRAM or in system memory.
fn context_page(address: u64, video: bool) -> Option<u64> {
    if video {
        return encode_pte(Architecture::Ampere, own_page(address), K4).ok();
    }
    let page = Pte {
        address,
        aperture: Aperture::SystemCoherent,
        protection: Protection::ReadWriteAtomic,
        cached: !is_ampere(),
        access_counters_disabled: true,
    };
    mmu_pte_kind(page, 6).ok()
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
    ///
    /// # Safety
    /// `shared` outlives it.
    pub unsafe fn alloc_uninit(shared: *const Shared) -> *mut Self {
        let raw =
            unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Self>(), NVWIN_POOL_TAG) };
        if raw.is_null() {
            return ptr::null_mut();
        }
        let p = raw.cast::<Self>();
        unsafe {
            ptr::write_bytes(p, 0, 1);
            let before = (*shared).managers.fetch_add(1, Ordering::Relaxed);
            (*p).next_rm_handle = 0x7700_0001 + (before % 8) * 0x10_0000;
            (*p).shared = shared;
            ptr::write(ptr::addr_of_mut!((*p).identity), None);
            ptr::write(ptr::addr_of_mut!((*p).gr_global.gr_scrubber), None);
        }
        p
    }

    fn shared(&self) -> &'static Shared {
        // SAFETY: it outlives the manager, whose functions use it for a moment only.
        unsafe { &*self.shared }
    }

    fn family(&self) -> Option<ArchFamily> {
        self.identity.map(|id| id.arch_family)
    }

    fn classes(&self) -> Classes {
        match self.family() {
            Some(ArchFamily::Turing) => TURING_CLASSES,
            Some(ArchFamily::Ada) => ADA_CLASSES,
            _ if is_ampere() => AMPERE_CLASSES,
            _ => BLACKWELL_CLASSES,
        }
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
        if unsafe { self.map_ray_tracing_page(idx) }.is_none() {
            self.vaspaces[idx].release();
            return None;
        }
        Some(idx)
    }

    /// An address space of its own gets memory of its own: programs can write there.
    #[inline(never)]
    unsafe fn map_ray_tracing_page(&mut self, va_idx: usize) -> Option<()> {
        use nv_win_core::mmu::{RAY_TRACING_PAGE, RAY_TRACING_PAGE_BYTES};
        let memory =
            unsafe { DmaAllocation::alloc_coherent(RAY_TRACING_PAGE_BYTES, DEFAULT_DMA_MAX_PHYS)? };
        let base = memory.phys_addr();
        self.vaspaces[va_idx].ray_tracing_dma = Some(memory);
        unsafe { self.map_gr_va_at(va_idx, RAY_TRACING_PAGE, base, RAY_TRACING_PAGE_BYTES)? };
        if is_ampere() {
            // As memory, this page would swallow the work that ray tracing starts from shaders, without any error.
            let slot = ((RAY_TRACING_PAGE >> 21) & 0xff) as usize;
            let first = ((RAY_TRACING_PAGE >> 12) & 0x1ff) as usize;
            let table = self.vaspaces[va_idx].kmd_gr_pts[slot].as_mut()?;
            // SAFETY: `map_gr_va_at` made this table of 512 entries, and `first` is below 512.
            unsafe {
                let entry = table.as_mut_ptr().cast::<u64>().add(first);
                ptr::write_volatile(entry, nv_win_core::mmu::V2_LAUNCH_PAGE);
            }
            fence(Ordering::SeqCst);
        }
        Some(())
    }

    /// What the channels for the drawing of Windows need in their address space: the shader, and the pages for their descriptors. Each
    /// address space has its own, since the programs in it can write there. The caller flushes the TLB.
    #[inline(never)]
    unsafe fn map_gdi(&mut self, va_idx: usize) -> Option<()> {
        use nv_win_core::gdi::{program::PROGRAM, BYTES, PROGRAM_VA};
        if self.vaspaces[va_idx].gdi_dma.is_some() {
            return Some(());
        }
        let mut memory = unsafe { DmaAllocation::alloc_coherent(BYTES, DEFAULT_DMA_MAX_PHYS)? };
        // SAFETY: the allocation is new, and the program is not longer than it (`gdi::BYTES`).
        unsafe {
            let to = memory.as_mut_ptr().cast::<u32>();
            ptr::copy_nonoverlapping(PROGRAM.as_ptr(), to, PROGRAM.len());
        }
        fence(Ordering::SeqCst);
        unsafe { self.map_gr_va_at(va_idx, PROGRAM_VA, memory.phys_addr(), BYTES)? };
        self.vaspaces[va_idx].gdi_dma = Some(memory);
        Some(())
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
        if gpu_va < KMD_EXT_VA_END {
            let _ = unsafe { self.map_ext_pages(va_idx, gpu_va, phys_base, num_pages, false) };
            return;
        }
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

    /// The directory entry (PD0, two words) of the 2 MiB at `va`, for the windows from the 17th on together with the
    /// address of its table of 4 KiB pages. Builds these tables the first time.
    #[inline(never)]
    unsafe fn ext_entry(&mut self, va_idx: usize, va: u64) -> Option<(*mut u64, u64)> {
        let index = (va.checked_sub(KMD_EXT_VA_BASE)? / M2) as usize;
        if index >= KMD_EXT_TABLES {
            return None;
        }
        let va = &mut self.vaspaces[va_idx];
        if va.kmd_ext_dma.is_none() {
            let bytes = 0x1000 * (1 + KMD_EXT_TABLES);
            let mut ext = unsafe { DmaAllocation::alloc_coherent(bytes, DEFAULT_DMA_MAX_PHYS)? };
            let base = ext.phys_addr();
            let entries = ext.as_mut_ptr().cast::<u64>();
            for i in 0..bytes / 8 {
                unsafe { ptr::write_volatile(entries.add(i), mmu_pde_invalid()) };
            }
            for i in 0..KMD_EXT_TABLES {
                let table = base + 0x1000 * (1 + i as u64);
                unsafe { write_table_entry(entries.add(i * 2), table)? };
            }
            fence(Ordering::SeqCst);
            let pde = mmu_pde(base, Aperture::SystemCoherent, is_ampere()).ok()?;
            let pd1 = va.kmd_pd1_dma.as_mut()?;
            unsafe {
                ptr::write_volatile(pd1.as_mut_ptr().cast::<u64>().add(KMD_EXT_PD1_INDEX), pde);
            }
            va.kmd_ext_dma = Some(ext);
            klog::record(b"HwExtVa", va_idx as u64, base, 0, 0);
        }
        let ext = va.kmd_ext_dma.as_mut()?;
        let table = ext.phys_addr() + 0x1000 * (1 + index as u64);
        Some((
            unsafe { ext.as_mut_ptr().cast::<u64>().add(index * 2) },
            table,
        ))
    }

    /// Maps 4 KiB pages at an address of the windows from the 17th on.
    #[inline(never)]
    unsafe fn map_ext_pages(
        &mut self,
        va_idx: usize,
        va_start: u64,
        phys_base: u64,
        pages: usize,
        video: bool,
    ) -> Option<u64> {
        let end = va_start.checked_add(pages as u64 * K4)?;
        if va_start < KMD_EXT_VA_BASE || end > KMD_EXT_VA_END {
            return None;
        }
        for i in va_start / M2..end.div_ceil(M2) {
            // A large page may have been here (`map_large`).
            let (entry, table) = unsafe { self.ext_entry(va_idx, i * M2)? };
            unsafe { write_table_entry(entry, table)? };
        }
        let ext = self.vaspaces[va_idx].kmd_ext_dma.as_mut()?;
        let first = 512 + ((va_start - KMD_EXT_VA_BASE) >> 12) as usize;
        for i in 0..pages {
            let pte = context_page(phys_base + i as u64 * K4, video)?;
            unsafe { ptr::write_volatile(ext.as_mut_ptr().cast::<u64>().add(first + i), pte) };
        }
        fence(Ordering::SeqCst);
        Some(va_start)
    }

    /// Maps `size` bytes (4 KiB multiple) of contiguous SysMem at `phys_base` to explicit `va_start`
    /// inside `vaspaces[va_idx]`'s KMD GR context window (`PD0[0..255]`).
    unsafe fn map_gr_va_at(
        &mut self,
        va_idx: usize,
        va_start: u64,
        phys_base: u64,
        size: usize,
    ) -> Option<u64> {
        unsafe { self.map_small(va_idx, va_start, phys_base, size, false) }
    }

    /// Maps a part of the driver's own VRAM into the window of the graphics context buffers. The caller flushes the TLB.
    unsafe fn map_own(
        &mut self,
        va_idx: usize,
        va_start: u64,
        address: u64,
        size: usize,
    ) -> Option<u64> {
        if (va_start | address | size as u64).is_multiple_of(M2) {
            unsafe { self.map_large(va_idx, va_start, address, size) }
        } else {
            unsafe { self.map_small(va_idx, va_start, address, size, true) }
        }
    }

    #[inline(never)]
    unsafe fn map_small(
        &mut self,
        va_idx: usize,
        va_start: u64,
        phys_base: u64,
        size: usize,
        video: bool,
    ) -> Option<u64> {
        let aligned = (size + 0xfff) & !0xfff;
        let pages = aligned / 0x1000;
        if va_start < KMD_EXT_VA_END {
            return unsafe { self.map_ext_pages(va_idx, va_start, phys_base, pages, video) };
        }
        if va_start < KMD_GR_VA_BASE || va_start.checked_add(aligned as u64)? > KMD_VA_BASE {
            return None;
        }
        let mut p = 0usize;
        while p < pages {
            let cur_va = va_start + (p as u64) * K4;
            let slot = ((cur_va >> 21) & 0xff) as usize;
            if slot >= KMD_GR_PT_SLOTS {
                return None;
            }
            if self.vaspaces[va_idx].kmd_gr_pts[slot].is_none() {
                let pt = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
                self.vaspaces[va_idx].kmd_gr_pts[slot] = Some(pt);
            }
            if p == 0 || cur_va % M2 == 0 {
                // The first time, and when a large page was here (`map_large`).
                let table = self.vaspaces[va_idx].kmd_gr_pts[slot].as_ref()?.phys_addr();
                let pd0 = self.vaspaces[va_idx].kmd_pd0_dma.as_mut()?;
                unsafe { write_table_entry(pd0.as_mut_ptr().cast::<u64>().add(slot * 2), table)? };
            }
            let pt_idx = ((cur_va >> 12) & 0x1ff) as usize;
            if let Some(ref mut pt) = self.vaspaces[va_idx].kmd_gr_pts[slot] {
                if let Some(pte) = context_page(phys_base + (p as u64) * K4, video) {
                    unsafe { ptr::write_volatile(pt.as_mut_ptr().cast::<u64>().add(pt_idx), pte) };
                }
            }
            p += 1;
        }
        fence(Ordering::SeqCst);
        Some(va_start)
    }

    /// [`Self::map_own`] with pages of 2 MiB.
    #[inline(never)]
    unsafe fn map_large(
        &mut self,
        va_idx: usize,
        va_start: u64,
        address: u64,
        size: usize,
    ) -> Option<u64> {
        for i in 0..size as u64 / M2 {
            let va = va_start + i * M2;
            let entry = if va < KMD_EXT_VA_END {
                unsafe { self.ext_entry(va_idx, va)?.0 }
            } else {
                let index = ((va >> 21) & 0xff) as usize;
                if va < KMD_GR_VA_BASE || va >= KMD_VA_BASE {
                    return None;
                }
                let pd0 = self.vaspaces[va_idx].kmd_pd0_dma.as_mut()?;
                unsafe { pd0.as_mut_ptr().cast::<u64>().add(index * 2) }
            };
            let pte = encode_pte(Architecture::Ampere, own_page(address + i * M2), M2).ok()?;
            unsafe {
                ptr::write_volatile(entry, pte);
                ptr::write_volatile(entry.add(1), 0);
            }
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
        video: bool,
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
        let mapped = if video {
            unsafe { self.map_own(va_idx, va_start, phys_base, aligned)? }
        } else {
            unsafe { self.map_gr_va_at(va_idx, va_start, phys_base, aligned)? }
        };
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
        self.gr_global.compute_preempt = Some(rd_sz(&self.rpc_buf, COMPUTE_PREEMPT_SLOT))
            .filter(|&n| n < 1 << 28)
            .unwrap_or(0);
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
        self.gr_global.header_bytes = header_bytes;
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
            // SAFETY: nothing is allocated yet. The memory of the manager starts zeroed, and that is not `None`.
            unsafe { ptr::write(&raw mut self.gr_global.bufs[g], None) };
            if gsz[g] > 0 {
                let buffer = if g < GR_GLOBAL_RENDER {
                    unsafe { ContextBuffer::alloc(&self.shared().own, gsz[g]) }
                } else {
                    unsafe { DmaAllocation::alloc_coherent(gsz[g], DEFAULT_DMA_MAX_PHYS) }
                        .map(ContextBuffer::System)
                };
                if buffer.is_none() {
                    klog::record(b"GrOom", g as u64, gsz[g] as u64, 0, 0);
                }
                self.gr_global.bufs[g] = buffer;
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
        let client = gsp.static_info.internal_client;
        let objects = InternalObjects {
            client,
            device: gsp.static_info.internal_device,
            vaspace: self.alloc_rm_handle(),
            channel: self.alloc_rm_handle(),
            group: self.alloc_rm_handle(),
            graphics: self.alloc_rm_handle(),
        };
        let (done, made) = unsafe { self.internal_gr_channel(gsp, bar0, objects) };
        self.gr_global.golden_done = done;
        gsp.drain_events_to_klog(bar0);
        if let Some(made) = made {
            unsafe { self.free_internal_gr_channel(gsp, bar0, made) };
        }
        if done {
            unsafe { self.start_gr_scrubber(gsp, bar0) };
        }
        done
    }

    /// NVIDIA's workaround for its bug 4208224 (`kgraphicsInitializeBug4208224WAR_TU102`, as in upstream nvdriver
    /// `gr_scrubber_start`) after the golden context, on TU102, TU104 and TU106 only: a second graphics channel with a
    /// 3D object that never gets work and stays, and a control that tells GSP-RM. Without it FECS raises an interrupt
    /// at each context load and waits for GSP-RM. A failure is logged and leaves that delay.
    #[inline(never)]
    unsafe fn start_gr_scrubber(&mut self, gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0) {
        let needed = self
            .identity
            .is_some_and(|id| matches!(id.boot_id.chip_id, 0x162 | 0x164 | 0x166));
        if !needed || self.gr_global.gr_scrubber.is_some() {
            return;
        }
        let o = GR_SCRUBBER;
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        // The 3D object needs the subdevice, although nothing here names it.
        let (client, mut last) = gsp.open_client(bar0, o.client, o.device, GR_SCRUBBER_SUBDEVICE);
        let (mut ready, mut made) = (false, None);
        if matches!(last, Ok(NvStatus::OK)) {
            (ready, made) = unsafe { self.internal_gr_channel(gsp, bar0, o) };
        }
        if ready {
            last = gsp.forward_rm_control_obj_live(
                bar0,
                o.client,
                o.device,
                CTRL_KGR_INIT_BUG4208224_WAR,
                &mut [0],
            );
            ready = matches!(last, Ok(NvStatus::OK));
        }
        klog::record(b"GrScrub", u64::from(ready), code(client), code(last), 0);
        if ready {
            self.gr_global.gr_scrubber = made;
            return;
        }
        if let Some(made) = made {
            unsafe { self.free_internal_gr_channel(gsp, bar0, made) };
        }
        if !matches!(client, Ok(s) if s != NvStatus::OK) {
            let _ = gsp.forward_rm_free_live(bar0, o.client, 0, o.client);
        }
    }

    /// `kgraphicsTeardownBug4208224State_TU102`, before GSP-RM goes.
    #[inline(never)]
    unsafe fn stop_gr_scrubber(
        &mut self,
        gsp: Option<&mut GspRuntimeSession>,
        bar0: &mut MappedBar0,
    ) {
        let Some(made) = self.gr_global.gr_scrubber.take() else {
            return;
        };
        // Without a running GSP-RM nobody uses the memory any more, and it goes with `made`.
        let Some(gsp) = gsp.filter(|gsp| gsp.ready) else {
            return;
        };
        let o = made.objects;
        let stopped = gsp.forward_rm_control_obj_live(
            bar0,
            o.client,
            o.device,
            CTRL_KGR_INIT_BUG4208224_WAR,
            &mut [1],
        );
        unsafe { self.free_internal_gr_channel(gsp, bar0, made) };
        let freed = gsp.forward_rm_free_live(bar0, o.client, 0, o.client);
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        klog::record(b"GrScrubE", code(stopped), code(freed), 0, 0);
    }

    /// A privileged graphics channel of the driver's own, outside any TSG, with all context buffers and a 3D object.
    /// Returns whether all of it was made, and what there is to free.
    #[inline(never)]
    unsafe fn internal_gr_channel(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        objects: InternalObjects,
    ) -> (bool, Option<InternalChannel>) {
        let classes = self.classes();
        // The instance block, then USERD.
        let (Some(mut pd2), Some(inst), Some(mthd)) = (
            unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) },
            unsafe { ContextBuffer::alloc(&self.shared().own, 0x2000) },
            unsafe { DmaAllocation::alloc_coherent(0x1_0000, DEFAULT_DMA_MAX_PHYS) },
        ) else {
            klog::record(b"GoldOom", 0, 0, 0, 0);
            return (false, None);
        };
        fill_invalid_pdes_4k(&mut pd2, false);
        let pd2_pa = pd2.phys_addr();
        let space = if self.family() == Some(ArchFamily::Turing) {
            unsafe { self.golden_vaspace(gsp, bar0, objects, &mut pd2) }
        } else {
            unsafe { self.bind_vaspace_live(gsp, bar0, pd2_pa, Aperture::SystemCoherent, pd2_pa) }
                .map(|idx| (idx, None, true))
        };
        let Some((va_idx, tables, ready)) = space else {
            klog::record(b"GoldVas", 0, 0, 0, 0);
            return (false, None);
        };
        unsafe { self.patch_wddm_pd2(pd2_pa, pd2_pa, Aperture::SystemCoherent, pd2.as_mut_ptr()) };
        let vas_h = self.vaspaces[va_idx].gsp_vaspace_handle;
        let objects = InternalObjects {
            vaspace: vas_h,
            ..objects
        };
        let InternalObjects {
            client,
            device,
            channel: chan_h,
            group: group_h,
            ..
        } = objects;

        // The channel as NVIDIA's: under the device, no GPFIFO, 0x20 entries, PRIVILEGED, engine GR0.
        zero_slice(&mut self.rpc_buf[..0x178]);
        self.rpc_buf[0x10..0x14].copy_from_slice(&0x20u32.to_le_bytes());
        self.rpc_buf[0x14..0x18].copy_from_slice(&0x20u32.to_le_bytes()); // PRIVILEGED_CHANNEL
        self.rpc_buf[0x1c..0x20].copy_from_slice(&vas_h.to_le_bytes());
        self.rpc_buf[0x88..0x8c].copy_from_slice(&ENGINE_GR0.to_le_bytes());
        write_mem_desc_of(&mut self.rpc_buf, 0x98, &inst, 0, 0x1000);
        write_mem_desc_of(&mut self.rpc_buf, 0xb0, &inst, 0x1000, 0x200);
        write_mem_desc_of(&mut self.rpc_buf, 0xc8, &inst, 0, 0x200);
        write_mem_desc(&mut self.rpc_buf, 0xe0, mthd.phys_addr(), 0x1_0000);
        self.rpc_buf[0xf8..0xfc].copy_from_slice(&group_h.to_le_bytes()); // hPhysChannelGroup
        self.rpc_buf[0xfc..0x100].copy_from_slice(&0x16u32.to_le_bytes());
        let r_ch = if ready {
            gsp.forward_rm_alloc_live(
                bar0,
                client,
                device,
                chan_h,
                classes.channel,
                &mut self.rpc_buf[..0x178],
            )
        } else {
            Ok(NvStatus::INVALID_DATA)
        };
        let cid = u32::from_le_bytes(self.rpc_buf[0x8c..0x90].try_into().unwrap());
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        klog::record(
            b"GoldCh",
            code(r_ch),
            u64::from(cid),
            u64::from(vas_h),
            inst.address(),
        );

        let mut bufs = (None, None, 0u64, 0u64);
        // A transport error leaves open whether GSP-RM has the channel; only a refusal says it has not.
        let owned = !matches!(r_ch, Ok(s) if s != NvStatus::OK);
        let mut done = false;
        if matches!(r_ch, Ok(NvStatus::OK)) {
            bufs = unsafe {
                self.promote_gr_channel_ctx(
                    gsp,
                    bar0,
                    va_idx,
                    KMD_CH_BASE_WINDOWS - 1,
                    client,
                    chan_h,
                    None,
                )
            };
            if bufs.2 != 0 && self.gr_global.promote_status == 0 {
                let r_3d = gsp.forward_rm_alloc_live(
                    bar0,
                    client,
                    chan_h,
                    objects.graphics,
                    classes.graphics,
                    &mut [],
                );
                klog::record(
                    b"Gold3D",
                    code(r_3d),
                    u64::from(classes.graphics),
                    bufs.2,
                    bufs.3,
                );
                done = matches!(r_3d, Ok(NvStatus::OK));
            }
        }
        let made = InternalChannel {
            objects,
            va_idx,
            owned,
            _tables: tables,
            _pages: [pd2, mthd],
            _instance: inst,
            _context: (bufs.0, bufs.1),
        };
        (done, Some(made))
    }

    /// Frees an [`Self::internal_gr_channel`] and its VA space, first in GSP-RM.
    #[inline(never)]
    unsafe fn free_internal_gr_channel(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        made: InternalChannel,
    ) {
        let o = made.objects;
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        let r_free = if made.owned {
            gsp.forward_rm_free_live(bar0, o.client, o.device, o.channel)
        } else {
            Ok(NvStatus::OK)
        };
        klog::record(b"GoldFree", code(r_free), u64::from(made.owned), 0, 0);
        let r_vas = if matches!(r_free, Ok(NvStatus::OK)) {
            gsp.forward_rm_free_live(bar0, o.client, o.device, o.vaspace)
        } else {
            Err(NvStatus::INVALID_DATA)
        };
        if matches!(r_vas, Ok(NvStatus::OK)) {
            let va = &mut self.vaspaces[made.va_idx];
            va.gsp_vaspace_handle = 0;
            va.pd_bound = false;
            va.release();
            flush_tlb_gb202(bar0);
        } else {
            // GSP-RM may still use all of it: keep the memory (leaked) rather than free it under the GPU.
            klog::record(b"GoldHeld", code(r_vas), 0, 0, 0);
            core::mem::forget(made);
        }
    }

    /// The address space of the golden context on Turing: a kernel-managed one, as NVIDIA's kernel side has there and
    /// upstream nvdriver (`vas_kernel_side`). GSP-RM refuses `PROMOTE_CTX` in one whose directory the client sets. The
    /// page tables are the driver's, but a range in them is GSP-RM's own. `pd2` is its empty PD2.
    ///
    /// Returns the slot, the tables of that range, and whether GSP-RM took them.
    #[inline(never)]
    unsafe fn golden_vaspace(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        objects: InternalObjects,
        pd2: &mut DmaAllocation,
    ) -> Option<(usize, Option<[DmaAllocation; 2]>, bool)> {
        const LEVELS: usize = 4;
        /// `GMMU_APERTURE_SYS_COH`.
        const APERTURE_SYS_COH: u32 = 4;
        let sys = Aperture::SystemCoherent;
        let pd2_pa = pd2.phys_addr();
        let mut pd1 = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        let mut pd0 = unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS)? };
        fill_invalid_pdes_4k(&mut pd1, false);
        fill_invalid_pdes_4k(&mut pd0, true);
        let pde3 = mmu_pde(pd2_pa, sys, true).ok()?;
        let pde2 = mmu_pde(pd1.phys_addr(), sys, true).ok()?;
        let pde1 = mmu_pde(pd0.phys_addr(), sys, true).ok()?;
        let idx = unsafe { self.get_or_create_vaspace(pd2_pa)? };
        let Some(pd3) = self.vaspaces[idx].pd3_dma.as_mut() else {
            self.vaspaces[idx].release();
            return None;
        };
        let pd3_pa = pd3.phys_addr();
        let index = |shift: u32| (SPLIT_VAS_START >> shift & 0x1ff) as usize;
        // SAFETY: each index is inside a page of 512 entries.
        unsafe {
            ptr::write_volatile(pd1.as_mut_ptr().cast::<u64>().add(index(29)), pde1);
            ptr::write_volatile(pd2.as_mut_ptr().cast::<u64>().add(index(38)), pde2);
            ptr::write_volatile(pd3.as_mut_ptr().cast::<u64>(), pde3);
        }
        fence(Ordering::SeqCst);
        // GSP-RM writes the root into the instance block as non-coherent memory, whatever aperture it gets here. The GPU
        // then reads the root past the caches, and the entry above must be in memory: with a stale one the first
        // bundle of the golden context stops the graphics engine (INJECTED_BUNDLE_ERROR). The levels below the root are
        // read as their entries say, coherent.
        pd3.write_back();

        let InternalObjects {
            client,
            device,
            vaspace: va_h,
            ..
        } = objects;
        let is_ok = |r: &Result<NvStatus, NvStatus>| matches!(r, Ok(NvStatus::OK));
        let code = |r: Result<NvStatus, NvStatus>| u64::from(r.map_or_else(|e| e.0, |s| s.0));
        zero_slice(&mut self.rpc_buf[..spare::PARAMS]);
        let mut result = gsp.forward_rm_alloc_live(
            bar0,
            client,
            device,
            va_h,
            CLASS_FERMI_VASPACE_A,
            &mut self.rpc_buf[..spare::PARAMS],
        );
        if is_ok(&result) {
            // Page size, first and last address of the range, number of levels, then address, size, aperture and
            // shift of each level from the root.
            let levels: [(u64, u64, u32); LEVELS] = [
                (pd3_pa, 0x20, 47),
                (pd2_pa, 0x1000, 38),
                (pd1.phys_addr(), 0x1000, 29),
                (pd0.phys_addr(), 0x1000, 21),
            ];
            let b = &mut self.rpc_buf[..0xb8];
            zero_slice(b);
            b[0x08..0x10].copy_from_slice(&0x20_0000u64.to_le_bytes());
            b[0x10..0x18].copy_from_slice(&SPLIT_VAS_START.to_le_bytes());
            b[0x18..0x20].copy_from_slice(&(SPLIT_VAS_START + SPLIT_VAS_SIZE - 1).to_le_bytes());
            b[0x20..0x24].copy_from_slice(&(LEVELS as u32).to_le_bytes());
            for (i, (address, size, shift)) in levels.into_iter().enumerate() {
                let l = 0x28 + 24 * i;
                b[l..l + 8].copy_from_slice(&address.to_le_bytes());
                b[l + 8..l + 16].copy_from_slice(&size.to_le_bytes());
                b[l + 16..l + 20].copy_from_slice(&APERTURE_SYS_COH.to_le_bytes());
                b[l + 20..l + 24].copy_from_slice(&shift.to_le_bytes());
            }
            result = gsp.forward_rm_control_obj_live(
                bar0,
                client,
                va_h,
                CTRL_VASPACE_COPY_SERVER_RESERVED_PDES,
                &mut self.rpc_buf[..0xb8],
            );
        }
        klog::record(
            b"GoldVa",
            code(result),
            u64::from(va_h),
            pd3_pa,
            pd0.phys_addr(),
        );
        self.vaspaces[idx].gsp_vaspace_handle = va_h;
        self.vaspaces[idx].pd_bound = true;
        Some((idx, Some([pd1, pd0]), is_ok(&result)))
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
        chan_client: u32,
        chan_h: u32,
        instance_dma: Option<&DmaAllocation>,
    ) -> (Option<ContextBuffer>, Option<ContextBuffer>, u64, u64) {
        if !unsafe { self.ensure_gr_global_ctx(gsp, bar0) } {
            return (None, None, 0, 0);
        }
        let (main_size, patch_size) = (self.gr_global.main_size, self.gr_global.patch_size);
        // MAIN and PATCH share their pages of VRAM. In system memory each has its own buffer.
        let patch_off = ((main_size as u64) + 0xffff) & !0xffff;
        let own = OwnVram::alloc(&self.shared().own, patch_off as usize + patch_size)
            .filter(|own| own.bytes() as u64 <= KMD_CH_GR_STRIDE);
        let system = |size: usize| {
            unsafe { DmaAllocation::alloc_coherent(size, DEFAULT_DMA_MAX_PHYS) }
                .map(ContextBuffer::System)
        };
        let (main_dma, patch_dma) = match own {
            Some(own) => (Some(ContextBuffer::Video(own)), None),
            None if patch_size > 0 => (system(main_size), system(patch_size)),
            None => (system(main_size), None),
        };
        let Some(main_dma) = main_dma else {
            klog::record(b"GrOom", 0xfe, main_size as u64, 0, 0);
            return (None, None, 0, 0);
        };
        let video = main_dma.is_video();

        // Ensure GPU-global GR buffers are mapped into `va_idx` (once per VASpace).
        let mut g = 0usize;
        while g < GR_GLOBAL_COUNT {
            if g != GR_GLOBAL_NONMAPPED && self.vaspaces[va_idx].global_gr_vas[g] == 0 {
                if let Some((pa, sz, video)) = self.gr_global.bufs[g]
                    .as_ref()
                    .map(|d| (d.address(), d.size(), d.is_video()))
                {
                    if let Some(va) = unsafe { self.alloc_and_map_gr_va(va_idx, pa, sz, video) } {
                        self.vaspaces[va_idx].global_gr_vas[g] = va;
                    }
                }
            }
            g += 1;
        }
        // Map per-channel MAIN + PATCH into fixed non-leaking 4 MiB slot for window `win`.
        let ch_gr_base = window_vas(win).context;
        let main_pa = main_dma.address();
        let mapped = if video {
            unsafe { self.map_own(va_idx, ch_gr_base, main_pa, main_dma.size()) }
        } else {
            unsafe { self.map_gr_va_at(va_idx, ch_gr_base, main_pa, main_size) }
        };
        let Some(main_va) = mapped else {
            return (Some(main_dma), patch_dma, 0, 0);
        };
        let patch = if video && patch_size > 0 {
            Some((main_pa + patch_off, main_va + patch_off))
        } else {
            patch_dma.as_ref().and_then(|d| {
                let va = ch_gr_base + patch_off;
                let va = unsafe { self.map_gr_va_at(va_idx, va, d.address(), d.size())? };
                Some((d.address(), va))
            })
        };

        // Synchronous GB202 TLB + L2 flush so GSP/FECS sees the newly mapped GR context buffer PTEs.
        flush_tlb_gb202(bar0);

        // Build NV2080_CTRL_GPU_PROMOTE_CTX_PARAMS (0x230 B).
        let client = gsp.static_info.internal_client;
        let subdev = gsp.static_info.internal_subdevice;
        zero_slice(&mut self.rpc_buf[..0x230]);
        self.rpc_buf[0x00..0x04].copy_from_slice(&ENGINE_GR0.to_le_bytes());
        self.rpc_buf[0x0c..0x10].copy_from_slice(&chan_client.to_le_bytes());
        self.rpc_buf[0x10..0x14].copy_from_slice(&chan_h.to_le_bytes());

        let mut count = 0usize;
        let push_entry = |buf: &mut [u8],
                          idx: &mut usize,
                          (pa, attributes): (u64, u32),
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
                buf[base + 24..base + 28].copy_from_slice(&attributes.to_le_bytes());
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
            (main_pa, main_dma.attributes()),
            main_va,
            main_size as u64,
            0,
            true,
        );
        if let Some((patch_pa, patch_va)) = patch {
            push_entry(
                &mut self.rpc_buf,
                &mut count,
                (patch_pa, main_dma.attributes()),
                patch_va,
                patch_size as u64,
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
                    (gd.address(), gd.attributes()),
                    gva,
                    self.gr_global.sizes[gi] as u64,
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
        let [wfi_lo, wfi_hi] = [0x210, 0x214].map(|at| {
            instance_dma.map_or(0, |dma| unsafe {
                ptr::read_volatile(dma.as_ptr().cast::<u32>().add(at / 4))
            })
        });
        // `GrProm`: status, buffers, address in the instance block, MAIN's physical address with bit 0 = VRAM.
        klog::record(
            b"GrProm",
            u64::from(st),
            count as u64,
            u64::from(wfi_hi) << 32 | u64::from(wfi_lo),
            main_pa | u64::from(video),
        );
        let patch_va = patch.map_or(0, |(_, va)| va);
        (Some(main_dma), patch_dma, main_va, patch_va)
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
    /// `own_subcontext`: the channel is the first of its subcontext, whose context header GSP-RM has yet to fill, so
    /// the addresses go to it in any case.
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
        own_subcontext: bool,
    ) {
        let inst_p = instance_dma.as_ptr().cast::<u32>();
        let wfi_lo = unsafe { ptr::read_volatile(inst_p.add(0x210 / 4)) };
        let wfi_hi = unsafe { ptr::read_volatile(inst_p.add(0x214 / 4)) };
        if main_va == 0 || (!own_subcontext && (wfi_lo != 0 || wfi_hi != 0)) {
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
        let res = gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdev,
            CTRL_GPU_PROMOTE_CTX,
            &mut self.rpc_buf[..0x230],
        );
        if own_subcontext {
            klog::record(
                b"GrPromC",
                u64::from(res.map_or_else(|e| e.0, |v| v.0)),
                count as u64,
                u64::from(wfi_hi) << 32 | u64::from(wfi_lo),
                u64::from(unsafe { ptr::read_volatile(inst_p.add(0x214 / 4)) }) << 32
                    | u64::from(unsafe { ptr::read_volatile(inst_p.add(0x210 / 4)) }),
            );
        }
    }

    /// The first 0xc0 bytes of the context image and of the headers of subcontexts 0 and 1, as they are in the
    /// context buffer: `CtxH` place << 32 | offset, then six words.
    #[inline(never)]
    fn log_context_headers(&self, main: &DmaAllocation) {
        let headers = self.gr_global.header_bytes;
        let Some(first) = main.size().checked_sub(headers) else {
            return;
        };
        for (place, base) in [(0u64, 0usize), (1, first), (2, first + 0x1000)] {
            if base + 0x100 > main.size() || (place != 0 && headers < 0x2000) {
                break;
            }
            let p = unsafe { main.as_ptr().cast::<u8>().add(base).cast::<u32>() };
            let word = |i: usize| u64::from(unsafe { ptr::read_volatile(p.add(i)) });
            let pair = |i: usize| word(i + 1) << 32 | word(i);
            for i in (0..0x40).step_by(6) {
                if (i..i + 6).any(|k| k < 0x40 && word(k) != 0) {
                    klog::record(
                        b"CtxH",
                        place << 32 | (i * 4) as u64,
                        pair(i),
                        pair(i + 2),
                        pair(i + 4),
                    );
                }
            }
        }
    }

    /// The copy engine of node 1 or 2. GA10x and AD10x have two copy engines on the runlist of the graphics engine:
    /// a copy there waits until the shader work of other contexts is off the engine, and that work waits for the copy.
    /// So the nodes get the first two engines with a runlist of their own, as in the stock driver.
    #[inline(never)]
    fn copy_engine(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        node_ordinal: u32,
    ) -> u32 {
        if !is_ampere() {
            return ENGINE_COPY0;
        }
        if self.copy_engines[0] == 0 {
            let word = |buf: &[u8], i: usize| {
                u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap())
            };
            // Copy engines that GSP-RM lists although nothing is behind them.
            zero_slice(&mut self.rpc_buf[..4]);
            let _ =
                gsp.forward_rm_control_live(bar0, CTRL_CE_UPDATE_CLASS_DB, &mut self.rpc_buf[..4]);
            let empty = word(&self.rpc_buf, 0);
            let list = 4 + 4 * GET_ENGINES_MAX;
            zero_slice(&mut self.rpc_buf[..list]);
            let _ = gsp.forward_rm_control_live(
                bar0,
                CTRL_GPU_GET_ENGINES_V2,
                &mut self.rpc_buf[..list],
            );
            let mut found = [ENGINE_COPY0; 2];
            let mut n = 0usize;
            for i in 0..(word(&self.rpc_buf, 0) as usize).min(GET_ENGINES_MAX) {
                let engine = word(&self.rpc_buf, 1 + i);
                let own_runlist = engine > ENGINE_COPY1 && engine < ENGINE_COPY0 + 10;
                if own_runlist && empty >> (engine - ENGINE_COPY0) & 1 == 0 && n < 2 {
                    found[n..].fill(engine);
                    n += 1;
                }
            }
            self.copy_engines = found;
            klog::record(
                b"CopyEng",
                u64::from(found[0]),
                u64::from(found[1]),
                u64::from(empty),
                u64::from(word(&self.rpc_buf, 0)),
            );
        }
        self.copy_engines[usize::from(node_ordinal == 2)]
    }

    /// The compute object of the channel `chan_h`, 0 when GSP-RM refuses.
    fn alloc_compute_object(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        chan_h: u32,
    ) -> u32 {
        let (client, class) = (gsp.static_info.internal_client, self.classes().compute);
        let object = self.alloc_rm_handle();
        let params = &mut self.rpc_buf[..0x10];
        zero_slice(params);
        params[0x00..0x04].copy_from_slice(&2u32.to_le_bytes()); // version
        params[0x08..0x0c].copy_from_slice(&16u32.to_le_bytes());
        match gsp.forward_rm_alloc_live(bar0, client, chan_h, object, class, params) {
            Ok(NvStatus::OK) => object,
            _ => 0,
        }
    }

    /// The copy object of a compute child, 0 when GSP-RM refuses. The stock driver's child has the copy class of its runqueue's
    /// copy engine, and no graphics.
    fn alloc_child_copy_object(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        chan_h: u32,
    ) -> u32 {
        let (client, class) = (gsp.static_info.internal_client, self.classes().copy);
        let object = self.alloc_rm_handle();
        let params = &mut self.rpc_buf[..0x08];
        params[0x00..0x04].copy_from_slice(&1u32.to_le_bytes()); // version
        params[0x04..0x08].copy_from_slice(&ENGINE_COPY1.to_le_bytes());
        match gsp.forward_rm_alloc_live(bar0, client, chan_h, object, class, params) {
            Ok(NvStatus::OK) => object,
            _ => 0,
        }
    }

    /// Writes `NV_CHANNEL_ALLOC_PARAMS` for a channel with this ring (address, entries). `memory`: its instance block, USERD page
    /// and method buffer.
    #[inline(never)]
    fn describe_channel(
        &mut self,
        ring: (u64, u32),
        flags: u32,
        share: u32,
        engine: u32,
        memory: [&DmaAllocation; 3],
    ) {
        let [instance, userd, methods] = memory.map(DmaAllocation::phys_addr);
        let params = &mut self.rpc_buf[..0x178];
        zero_slice(params);
        params[0x08..0x10].copy_from_slice(&ring.0.to_le_bytes());
        // Physical memory descriptors for GSP-RM client mode, and internalFlags = PRIVILEGE_KERNEL(2) |
        // ERROR_NOTIFIER_NONE(1<<2) | ECC_NONE(1<<4) = 0x16.
        for (at, value) in [
            (0x10, ring.1),
            (0x14, flags),
            (0x18, share),
            (0x88, engine),
            (0xfc, 0x16),
        ] {
            params[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        write_mem_desc(params, 0x98, instance, 0x1000);
        write_mem_desc(params, 0xb0, userd, 0x200);
        write_mem_desc(params, 0xc8, instance, 0x200);
        write_mem_desc(params, 0xe0, methods, 0x1_0000);
    }

    /// Makes the other `GR0` channels of the group `tsg_h`, before `CTRL_TSG_GPFIFO_SCHEDULE`: as many as the context wants
    /// (`others`), and the one for the second list of a compute queue.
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
        node_ordinal: u32,
        others: u8,
    ) -> u8 {
        let classes = self.classes();
        let client = gsp.static_info.internal_client;
        let mut created = 0u8;
        let mut s = 0usize;
        // Node 3 runs a second list next to the main one, with macro code of its own: Vulkan loads other compute
        // macros there. In the main channel's subcontext those overwrite the main channel's.
        let compute_child = is_ampere() && node_ordinal == 3;
        let wanted = match node_ordinal {
            _ if compute_child => 1,
            // A compute queue has one list per job.
            4 if is_ampere() => 0,
            _ => GR0_SIBLING_COUNT.min(usize::from(others)),
        };
        while s < wanted {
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
            let base_va =
                window_vas(self.channels[ch_idx].win).siblings + (s as u64) * KMD_SIB_SLOT_STRIDE;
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
            let ring = (gp_va, SIB_GPFIFO_ENTRIES);
            let flags = if compute_child {
                COMPUTE_CHILD_FLAGS
            } else {
                0
            };
            self.describe_channel(ring, flags, 0, ENGINE_GR0, [&inst, &userd, &mthd]);
            let r_ch = gsp.forward_rm_alloc_live(
                bar0,
                client,
                tsg_h,
                chan_h,
                classes.channel,
                &mut self.rpc_buf[..0x178],
            );
            if !matches!(r_ch, Ok(NvStatus::OK)) {
                break;
            }
            if compute_child {
                // As for the main channel, before the first object. Without it a group whose lists ran next to those
                // of other groups stopped with a fault during a context switch (RC type 44) at 0x20000: where FECS
                // looks up register 0x419ea8 (/ 32 = 0x20cf5) when it has no address of the register access map.
                unsafe {
                    self.promote_gr_sibling_ctx(
                        gsp, bar0, va_idx, chan_h, main_va, patch_va, &inst, true,
                    );
                }
            }
            let mut g3d_h = 0u32;
            let mut g2d_h = 0u32;
            let cmp_h = self.alloc_compute_object(gsp, bar0, chan_h);
            let mut ce_h = 0u32;
            if compute_child {
                ce_h = self.alloc_child_copy_object(gsp, bar0, chan_h);
                klog::record(
                    b"HwChild",
                    u64::from(chan_h),
                    u64::from(cmp_h),
                    u64::from(ce_h),
                    u64::from(tsg_h),
                );
            } else {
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
                        classes.graphics,
                        &mut self.rpc_buf[..0x10]
                    ),
                    Ok(NvStatus::OK)
                ) {
                    g3d_h = h_3d;
                }
                let h_2d = self.alloc_rm_handle();
                if matches!(
                    gsp.forward_rm_alloc_live(
                        bar0,
                        client,
                        chan_h,
                        h_2d,
                        CLASS_FERMI_TWOD_A,
                        &mut []
                    ),
                    Ok(NvStatus::OK)
                ) {
                    g2d_h = h_2d;
                }
            }
            unsafe {
                self.promote_gr_sibling_ctx(
                    gsp, bar0, va_idx, chan_h, main_va, patch_va, &inst, false,
                );
            }
            let sib = &mut self.channels[ch_idx].siblings[s];
            sib.ready = false;
            sib.chan_handle = chan_h;
            sib.compute_handle = cmp_h;
            sib.gr3d_handle = g3d_h;
            sib.twod_handle = g2d_h;
            sib.copy_handle = ce_h;
            sib.work_submit_token = 0;
            sib.gp_put = 0;
            sib.ring = RingUse::default();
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
        let classes = self.classes();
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
            self.shared().errors.clear(ENGINE_GR0, tok);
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
                        push_set_obj(0, classes.graphics);
                    }
                    if sib.compute_handle != 0 {
                        push_set_obj(1, classes.compute);
                    }
                    if sib.twod_handle != 0 {
                        push_set_obj(3, CLASS_FERMI_TWOD_A);
                    }
                    if sib.copy_handle != 0 {
                        push_set_obj(4, classes.copy);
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
                    let sib = &mut self.channels[ch_idx].siblings[s];
                    sib.ring = RingUse::empty(sib.gp_put);
                    sib.sem_cpu_va.store(p as u64, Ordering::Release);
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

    /// Enqueues a slice of GPFIFO entries + WFI `SEM_RELEASE(fence_id)` on `siblings[s]` and rings doorbell. `staged`: how many
    /// entries of the job [`Self::stage_list`] has put into the ring already.
    #[inline(never)]
    unsafe fn ring_sibling_slice(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        s: usize,
        staged: u32,
        entries: impl Iterator<Item = u64>,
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
        let mut put = (sib.gp_put + staged) & SIB_GPFIFO_MASK;
        for entry in entries.filter(|&entry| entry != 0) {
            unsafe { ptr::write_volatile(gp_ptr.add((put & SIB_GPFIFO_MASK) as usize), entry) };
            put = (put + 1) & SIB_GPFIFO_MASK;
        }
        let slot_off =
            unsafe { write_fence(fence_pb, &mut sib.fence_slot, sib.sem_va, fence_id, false) };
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
        sib.ring
            .add(last_fence(sib.sem_dma.as_ref()), fence_id, put);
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
        unsafe { self.ring_sibling_slice(bar0, ch_idx, s, 0, [entry].into_iter(), fence_id) };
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
        let own = self.gr_global.gr_scrubber.as_ref().map(|made| made.va_idx);
        for v in 0..MAX_HW_VASPACES {
            if !self.vaspaces[v].in_use
                || self.vaspaces[v].root_pd2_pa == root_pd2_pa
                || own == Some(v)
            {
                continue;
            }
            let mut has_ch = false;
            for ch in self.slots() {
                if ch.in_use && ch.vaspace_idx == v {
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
                self.vaspaces[v].release();
            }
        }
        let idx = unsafe { self.get_or_create_vaspace(root_pd2_pa)? };
        // Always refresh PD3[0] -> WDDM's root PD2
        if let Some(ref mut pd3) = self.vaspaces[idx].pd3_dma {
            if let Ok(pde3) = mmu_pde(
                root_pd2_pa,
                root_ap,
                is_ampere() && !matches!(root_ap, Aperture::Video),
            ) {
                unsafe { ptr::write_volatile(pd3.as_mut_ptr().cast::<u64>(), pde3) };
                fence(Ordering::SeqCst);
            }
        }
        self.vaspaces[idx].root_ap = root_ap;
        self.vaspaces[idx].root_host_pa = root_host_pa;

        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;

        // 1. Allocate externally owned FERMI_VASPACE_A (0x90f1) if not yet allocated: the one made ahead, if there is one.
        if self.vaspaces[idx].gsp_vaspace_handle == 0 {
            self.vaspaces[idx].gsp_vaspace_handle = self.spare.take(client, device).unwrap_or(0);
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

    /// Lets the engine stop the compute shaders of the group `tsg_h` at any instruction (compute instruction level preemption),
    /// as 621.47 does for the streams of CUDA. Without it, a shader that runs for a second keeps the jobs of all other programs
    /// off the engine for that second, and an ended program goes only when its shader is over or the engine is reset.
    ///
    /// The buffer for the stopped shaders goes to `channels[ch_idx]` and stays as long as the group. When there is no memory for
    /// it, or GSP-RM refuses, the channel works as before.
    #[inline(never)]
    unsafe fn make_interruptible(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        ch_idx: usize,
        tsg_h: u32,
    ) {
        const MODE_INSTRUCTION: u32 = 2;
        let bytes = self.gr_global.compute_preempt;
        let mut va = 0;
        if bytes != 0 {
            let Some(place) = (unsafe { self.map_preempt_buffer(va_idx, ch_idx, bytes) }) else {
                klog::record(b"CtxCilp", u64::from(tsg_h), !0, bytes as u64, 0);
                return;
            };
            flush_tlb_gb202(bar0);
            va = place;
        }
        let (client, subdevice) = (
            gsp.static_info.internal_client,
            gsp.static_info.internal_subdevice,
        );
        let params = &mut self.rpc_buf[..0x70];
        zero_slice(params);
        params[0x00..0x04].copy_from_slice(&1u32.to_le_bytes()); // FLAGS_CILP_SET
        params[0x04..0x08].copy_from_slice(&client.to_le_bytes());
        params[0x08..0x0c].copy_from_slice(&tsg_h.to_le_bytes());
        params[0x10..0x18].copy_from_slice(&va.to_le_bytes()); // vMemPtrs[MAIN]
        params[0x5c..0x60].copy_from_slice(&MODE_INSTRUCTION.to_le_bytes());
        let cmd = CTRL_INTERNAL_GR_CTXSW_PREEMPTION_BIND;
        let status = gsp.forward_rm_control_obj_live(bar0, client, subdevice, cmd, params);
        // `CtxCilp`: group, status of GSP-RM (all ones: no memory), bytes of the buffer, its address.
        klog::record(
            b"CtxCilp",
            u64::from(tsg_h),
            u64::from(status.map_or_else(|e| e.0, |s| s.0)),
            bytes as u64,
            va,
        );
    }

    /// Gives `channels[ch_idx]` memory for its stopped compute shaders, at the first free address of this address space. The caller
    /// flushes the TLB.
    #[inline(never)]
    unsafe fn map_preempt_buffer(
        &mut self,
        va_idx: usize,
        ch_idx: usize,
        bytes: usize,
    ) -> Option<u64> {
        let place = (bytes as u64).next_multiple_of(M2);
        let low = self.vaspaces[va_idx].next_gr_va;
        let va = (1..)
            .map(|n| PREEMPT_VA_END - n * place)
            .take_while(|&va| va >= low)
            .find(|&va| {
                let mut taken = self.slots().iter();
                !taken.any(|c| c.in_use && c.vaspace_idx == va_idx && c.preempt_va == va)
            })?;
        let buffer = unsafe { ContextBuffer::alloc(&self.shared().own, bytes) }?;
        let (address, size) = (buffer.address(), buffer.size());
        let mapped = if buffer.is_video() {
            unsafe { self.map_own(va_idx, va, address, size) }
        } else {
            unsafe { self.map_gr_va_at(va_idx, va, address, size) }
        };
        let ch = &mut self.channels[ch_idx];
        ch.preempt_dma = Some(buffer);
        ch.preempt_va = mapped?;
        mapped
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
        wish: ChannelWish,
    ) -> Option<usize> {
        let classes = self.classes();
        self.self_test_failed = false;
        if !gsp.ready || context_handle == 0 || va_idx >= MAX_HW_VASPACES {
            return None;
        }
        for i in 0..self.slots().len() {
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
            let used = slot.map_or(0, |i| i as u32 + 1);
            if slot.is_none() {
                klog::record(
                    b"HwNoSlot",
                    u64::from(context_handle),
                    u64::from(node_ordinal),
                    va_idx as u64,
                    0,
                );
            } else if self.peak.fetch_max(used, Ordering::AcqRel) < used {
                klog::record(
                    b"HwSlots",
                    u64::from(used),
                    u64::from(context_handle),
                    u64::from(node_ordinal),
                    va_idx as u64,
                );
            }
        }
        let ch_idx = slot?;
        // Lowest window no other channel of this address space uses.
        let win = (0..KMD_CH_WINDOWS).find(|w| {
            !self
                .slots()
                .iter()
                .any(|c| c.in_use && c.vaspace_idx == va_idx && c.win == *w)
        });
        let Some(win) = win else {
            klog::record(
                b"HwNoWin",
                u64::from(context_handle),
                u64::from(node_ordinal),
                va_idx as u64,
                0,
            );
            return None;
        };
        self.channels[ch_idx].win = win;
        self.channels[ch_idx].preempt_dma = None;
        self.channels[ch_idx].preempt_va = 0;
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

        if wish.gdi != 0 {
            unsafe { self.map_gdi(va_idx)? };
        }

        let ch_va_base = window_vas(win).channel;
        let gpfifo_va = ch_va_base;
        let fence_pb_va = ch_va_base + 0x1_0000;
        let sem_va = ch_va_base + 0x1_1000;

        self.map_kmd_pages(va_idx, gpfifo_va, gpfifo_dma.phys_addr(), 16);
        self.map_kmd_pages(va_idx, fence_pb_va, fence_pb_dma.phys_addr(), 1);
        self.map_kmd_pages(va_idx, sem_va, sem_dma.phys_addr(), 1);
        let rpd2 = self.vaspaces[va_idx].root_host_pa;
        if rpd2 != 0 {
            if let Some(ref kmd_pd1) = self.vaspaces[va_idx].kmd_pd1_dma {
                if let Ok(pde) = mmu_pde(kmd_pd1.phys_addr(), Aperture::SystemCoherent, is_ampere())
                {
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
        let video = nv_win_core::rmapi::video::engine(self.identity, node_ordinal);
        let engine_type = match video {
            Some(engine) => engine.id,
            None if copy_node => self.copy_engine(gsp, bar0, node_ordinal),
            None => ENGINE_GR0,
        };

        // The group of another context, and the context buffers of its first channel (see `ChannelWish::joins`).
        let host = (is_ampere() && node_ordinal == 4 && wish.joins != 0)
            .then(|| self.group_of(va_idx, wish.joins))
            .flatten();
        let guest = host.is_some();

        // 1. Allocate TSG (KEPLER_CHANNEL_GROUP_A 0xa06c, 0x20 B).
        let tsg_h = match host {
            Some((group, ..)) => group,
            None if wish.queue_group != 0 => wish.queue_group,
            None => self.alloc_rm_handle(),
        };
        let res_tsg = if guest {
            Ok(NvStatus::OK)
        } else {
            zero_slice(&mut self.rpc_buf[..0x20]);
            self.rpc_buf[0x08..0x0c].copy_from_slice(&va_h.to_le_bytes());
            self.rpc_buf[0x0c..0x10].copy_from_slice(&engine_type.to_le_bytes());
            gsp.forward_rm_alloc_live(
                bar0,
                client,
                device,
                tsg_h,
                CLASS_KEPLER_CHANNEL_GROUP_A,
                &mut self.rpc_buf[..0x20],
            )
        };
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
        if is_ampere() && !guest {
            self.promote_method_buffers(gsp, bar0, tsg_h, &mthdbuf_dma);
        }

        // 2. Allocate Channel (BLACKWELL_CHANNEL_GPFIFO_B 0xca6f, 0x178 B) under TSG.
        let chan_h = self.alloc_rm_handle();
        let mut queues = wish.queue_group != 0 && self.channels[ch_idx].siblings.grow();
        let mut share = 0;
        if queues && engine_type == ENGINE_GR0 {
            share = self.alloc_context_share(gsp, bar0, tsg_h, va_h, false);
            queues = share != 0;
        }
        self.describe_channel(
            (gpfifo_va, GPFIFO_ENTRIES),
            if guest { COMPUTE_CHILD_FLAGS } else { 0 },
            share,
            engine_type,
            [&instance_dma, &userd_dma, &mthdbuf_dma],
        );

        let res_ch = gsp.forward_rm_alloc_live(
            bar0,
            client,
            tsg_h,
            chan_h,
            classes.channel,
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
            if !guest {
                let _ = gsp.forward_rm_free_live(bar0, client, device, tsg_h);
            }
            return None;
        }

        // 3. Allocate engine class objects on the channel.
        let mut compute_h = 0u32;
        let mut gr3d_h = 0u32;
        let mut i2m_h = 0u32;
        let mut twod_h = 0u32;
        let mut copy_h = 0u32;
        let mut main_ctx_dma: Option<ContextBuffer> = None;
        let mut patch_ctx_dma: Option<ContextBuffer> = None;
        let mut main_ctx_va: u64 = 0;
        let mut patch_ctx_va: u64 = 0;
        let mut num_siblings: u8 = 0;
        if let Some((_, main_va, patch_va)) = host {
            // As for the compute child of node 3 (`alloc_gr0_siblings`).
            unsafe {
                self.promote_gr_sibling_ctx(
                    gsp,
                    bar0,
                    va_idx,
                    chan_h,
                    main_va,
                    patch_va,
                    &instance_dma,
                    true,
                );
            }
            compute_h = self.alloc_compute_object(gsp, bar0, chan_h);
            copy_h = self.alloc_child_copy_object(gsp, bar0, chan_h);
            klog::record(
                b"HwChild",
                u64::from(chan_h),
                u64::from(compute_h),
                u64::from(copy_h),
                u64::from(tsg_h),
            );
        } else if is_graphics(node_ordinal) {
            // GA10x: the context buffers go to GSP-RM before the first GR object (upstream `gr_object_alloc`).
            if is_ampere() {
                let (m_dma, p_dma, m_va, p_va) = unsafe {
                    self.promote_gr_channel_ctx(
                        gsp,
                        bar0,
                        va_idx,
                        win,
                        client,
                        chan_h,
                        Some(&instance_dma),
                    )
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
                classes.compute,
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
                classes.graphics,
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
                    classes.copy,
                    &mut self.rpc_buf[..0x08],
                );
                let s_ce = match r_ce {
                    Ok(s) => s.0,
                    Err(e) => e.0,
                };
                klog::record(
                    b"HwN3Ce",
                    u64::from(chan_h),
                    u64::from(h_ce),
                    u64::from(s_ce),
                    0,
                );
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
                    self.promote_gr_channel_ctx(
                        gsp,
                        bar0,
                        va_idx,
                        win,
                        client,
                        chan_h,
                        Some(&instance_dma),
                    )
                };
                main_ctx_dma = m_dma;
                patch_ctx_dma = p_dma;
                main_ctx_va = m_va;
                patch_ctx_va = p_va;
            }
            // The other channels of the group, before CTRL_TSG_GPFIFO_SCHEDULE.
            num_siblings = unsafe {
                self.alloc_gr0_siblings(
                    gsp,
                    bar0,
                    va_idx,
                    ch_idx,
                    tsg_h,
                    main_ctx_va,
                    patch_ctx_va,
                    node_ordinal,
                    wish.others,
                )
            };
            if wish.interruptible {
                unsafe { self.make_interruptible(gsp, bar0, va_idx, ch_idx, tsg_h) };
            }
            if is_ampere() && node_ordinal == 3 {
                if let Some(ContextBuffer::System(main)) = main_ctx_dma.as_ref() {
                    self.log_context_headers(main);
                }
            }
        } else if let Some(engine) = video {
            let (dma, object) =
                unsafe { self.start_video_engine(gsp, bar0, va_idx, win, chan_h, engine) };
            main_ctx_dma = dma.map(ContextBuffer::System);
            let Some(object) = object else {
                // The group goes first: the engine may still know the context buffer, which this function frees.
                let _ = gsp.forward_rm_free_live(bar0, client, tsg_h, chan_h);
                let _ = gsp.forward_rm_free_live(bar0, client, device, tsg_h);
                return None;
            };
            copy_h = object;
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
                classes.copy,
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
        let r_stsg = if guest {
            Ok(NvStatus::OK) // it runs already
        } else {
            gsp.forward_rm_control_obj_live(
                bar0,
                client,
                tsg_h,
                CTRL_TSG_GPFIFO_SCHEDULE,
                &mut self.rpc_buf[..3],
            )
        };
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
        ch.process = 0;
        ch.stopping.store(STOP_NONE, Ordering::Release);
        ch.place.store(0, Ordering::Release);
        ch.node_ordinal = node_ordinal;
        ch.engine_type = engine_type;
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
        ch.ring = RingUse::default();
        ch.gpfifo_va = gpfifo_va;
        ch.fence_pb_va = fence_pb_va;
        ch.sem_va = sem_va;
        ch.main_ctx_va = main_ctx_va;
        ch.patch_ctx_va = patch_ctx_va;
        ch.pb0_ring_base = 0;
        ch.wish = wish;
        ch.guest = guest;
        ch.num_siblings = num_siblings;
        ch.queues = queues;
        ch.share = share;
        ch.word = Default::default();
        ch.stood_at = 0;
        ch.pending_sib_mask.store(0, Ordering::Release);
        ch.instance_dma = Some(instance_dma);
        ch.userd_dma = Some(userd_dma);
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
                    push_set_obj(0, classes.graphics);
                }
                if self.channels[ch_idx].compute_handle != 0 {
                    push_set_obj(1, classes.compute);
                }
                if self.channels[ch_idx].i2m_handle != 0 {
                    push_set_obj(2, CLASS_KEPLER_INLINE_TO_MEMORY_B);
                }
                if self.channels[ch_idx].twod_handle != 0 {
                    push_set_obj(3, CLASS_FERMI_TWOD_A);
                }
                if self.channels[ch_idx].copy_handle != 0 {
                    // Video streams address their engine through the same subchannel.
                    push_set_obj(4, video.map_or(classes.copy, |engine| engine.class));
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
            self.shared().errors.clear(engine_type, work_submit_token);
            let (mut sv, gg, mut el) = unsafe {
                self.submit_and_wait(bar0, ch_idx, &init_gp[..init_cnt], 0x55aa, 100_000)
            };
            if sv != 0x55aa && is_ampere() {
                (sv, el) = self.wait_slow_self_test(gsp, bar0, ch_idx, el);
            }
            klog::record(
                b"HwSelf",
                sv,
                u64::from(gg),
                el,
                u64::from(self.channels[ch_idx].gp_put),
            );
            if sv != 0x55aa {
                self.self_test_failed = true;
                self.log_window_state(va_idx);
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

    /// Context buffer, engine object and address binding of a video channel, in the order of `kflcnAllocContext` and
    /// `nvGpuOpsBindChannelResources` (open-gpu-kernel-modules). Returns the buffer, which has to outlive the channel,
    /// and the engine object if all steps passed. `HwVid`: engine, step, status, channel.
    #[inline(never)]
    unsafe fn start_video_engine(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        va_idx: usize,
        win: usize,
        chan_h: u32,
        engine: nv_win_core::rmapi::video::VideoEngine,
    ) -> (Option<DmaAllocation>, Option<u32>) {
        use nv_win_core::rmapi::video::{falcon_context, falcon_promotion, FALCON_INFO_BYTES};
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
        let code = |r: Result<NvStatus, NvStatus>| r.map_or_else(|e| 0x8000_0000 | e.0, |s| s.0);
        zero_slice(&mut self.rpc_buf[..FALCON_INFO_BYTES]);
        let st = code(gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdevice,
            CTRL_GPU_GET_CONSTRUCTED_FALCON_INFO,
            &mut self.rpc_buf[..FALCON_INFO_BYTES],
        ));
        let bytes =
            falcon_context(&self.rpc_buf[..FALCON_INFO_BYTES], engine.falcon).unwrap_or(0) as usize;
        klog::record(
            b"HwVidCx",
            u64::from(engine.falcon),
            bytes as u64,
            u64::from(u32::from_le_bytes(self.rpc_buf[..4].try_into().unwrap())),
            u64::from(st),
        );
        if st != 0 || bytes == 0 || bytes as u64 > KMD_CH_GR_STRIDE {
            return (None, None);
        }
        let Some(dma) = (unsafe {
            DmaAllocation::alloc_coherent(bytes.next_multiple_of(0x1000), DEFAULT_DMA_MAX_PHYS)
        }) else {
            return (None, None);
        };
        let va = window_vas(win).context;
        if unsafe { self.map_gr_va_at(va_idx, va, dma.phys_addr(), dma.size()) }.is_none() {
            return (Some(dma), None);
        }
        flush_tlb_gb202(bar0);

        let pages = Some((dma.phys_addr(), dma.size() as u64));
        let Some(packet) =
            falcon_promotion(&mut self.rpc_buf, engine.id, client, chan_h, pages, None)
        else {
            return (Some(dma), None);
        };
        let st = code(gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdevice,
            CTRL_GPU_PROMOTE_CTX,
            packet,
        ));
        log(1, st);
        if st != 0 {
            return (Some(dma), None);
        }

        let object = self.alloc_rm_handle();
        // NV_NVENC/BSP/OFA_ALLOCATION_PARAMETERS: size, prohibitMultipleInstances, engineInstance.
        zero_slice(&mut self.rpc_buf[..12]);
        self.rpc_buf[..4].copy_from_slice(&12u32.to_le_bytes());
        self.rpc_buf[8..12].copy_from_slice(&engine.instance.to_le_bytes());
        let st = code(gsp.forward_rm_alloc_live(
            bar0,
            client,
            chan_h,
            object,
            engine.class,
            &mut self.rpc_buf[..12],
        ));
        log(2, st);
        if st != 0 {
            return (Some(dma), None);
        }

        let Some(packet) =
            falcon_promotion(&mut self.rpc_buf, engine.id, client, chan_h, None, Some(va))
        else {
            return (Some(dma), None);
        };
        let st = code(gsp.forward_rm_control_obj_live(
            bar0,
            client,
            subdevice,
            CTRL_GPU_PROMOTE_CTX,
            packet,
        ));
        log(3, st);
        (Some(dma), (st == 0).then_some(object))
    }

    /// GA10x: a new channel that has not finished its self-test yet may only be waiting for its turn on a busy
    /// GPU (measured: up to 138 ms with six processes running). Waits on, up to
    /// [`SELF_TEST_MAX_US`] in all, unless GSP-RM reports that it shut the channel down. Returns the semaphore
    /// and the time taken; `HwSlow`: that, the time, the channel id, and whether GSP-RM reported an error.
    #[inline(never)]
    fn wait_slow_self_test(
        &self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        waited_us: u64,
    ) -> (u64, u64) {
        let ch = &self.channels[ch_idx];
        let chid = ch.work_submit_token & GA10X_TOKEN_CHID_MASK;
        let start = now_us();
        let (mut sv, mut el, mut dead) = (0, waited_us, false);
        if let Some(ref sem) = ch.sem_dma {
            let p = sem.as_ptr().cast::<u64>();
            loop {
                // The semaphore first: a channel that finished is good whatever came in since.
                sv = unsafe { ptr::read_volatile(p) };
                el = waited_us + now_us().saturating_sub(start);
                if sv == 0x55aa || dead || el >= SELF_TEST_MAX_US {
                    break;
                }
                gsp.drain_events_to_klog(bar0);
                dead = ch.failure(self.slots(), &self.shared().errors).is_some();
                if !dead {
                    sleep_100us();
                }
            }
        }
        klog::record(b"HwSlow", sv, el, u64::from(chid), u64::from(dead));
        (sv, el)
    }

    /// After a failed channel self-test, `HwWinBad`: the KMD window's entry read back from the process's root
    /// page table, the entry that should be there, the root's GPU address and its CPU physical address.
    #[inline(never)]
    fn log_window_state(&self, va_idx: usize) {
        let va = &self.vaspaces[va_idx];
        let want = va
            .kmd_pd1_dma
            .as_ref()
            .and_then(|d| mmu_pde(d.phys_addr(), Aperture::SystemCoherent, is_ampere()).ok())
            .unwrap_or(0);
        let mut got = u64::MAX;
        if va.root_host_pa != 0 {
            let p = unsafe {
                crate::nt::MmMapIoSpaceEx(va.root_host_pa, 0x1000, crate::nt::PAGE_READWRITE)
            };
            if !p.is_null() {
                got = unsafe { ptr::read_volatile(p.cast::<u64>().add(KMD_PD2_INDEX)) };
                unsafe { crate::nt::MmUnmapIoSpace(p, 0x1000) };
            }
        }
        klog::record(b"HwWinBad", got, want, va.root_pd2_pa, va.root_host_pa);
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
    pub unsafe fn run_paging(
        &mut self,
        bar0: &mut MappedBar0,
        ctx_handle: u32,
        va: u64,
        len: u32,
    ) -> bool {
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
        klog::record(
            b"PgRun",
            u64::from(ctx_handle),
            va,
            u64::from(len),
            u64::from(f) | u64::from(done) << 63,
        );
        done
    }

    /// A bit for each channel (primary or GR0 sibling) whose GPU-written completion semaphore is behind
    /// the last fence submitted to it: the work that is actually stuck on the GPU at TDR time.
    /// Must be called before anything overwrites the semaphores.
    pub fn hung_channels(&self) -> ChannelMask {
        let lags = |sub: u32, sem_va: u64| -> bool {
            if sub == 0 || sem_va == 0 {
                return false;
            }
            let done = unsafe { ptr::read_volatile(sem_va as *const u32) };
            (sub.wrapping_sub(done) as i32) > 0
        };
        let mut mask = [0u64; MAX_HW_CHANNELS / 64];
        for (i, ch) in self.slots().iter().enumerate() {
            if !ch.in_use || !ch.ready {
                continue;
            }
            let mut hung = lags(
                ch.submitted_fence.load(Ordering::Acquire),
                ch.sem_cpu_va.load(Ordering::Acquire),
            );
            for sib in ch.siblings.iter() {
                hung |= lags(
                    sib.submitted_fence.load(Ordering::Acquire),
                    sib.sem_cpu_va.load(Ordering::Acquire),
                );
            }
            if hung {
                mask[i / 64] |= 1 << (i % 64);
            }
        }
        mask
    }

    /// The group of the context with the number `id` in this address space, and where the context buffers of its first channel are.
    fn group_of(&self, va_idx: usize, id: u32) -> Option<(u32, u64, u64)> {
        self.slots()
            .iter()
            .find(|c| {
                c.in_use
                    && c.ready
                    && !c.guest
                    && c.vaspace_idx == va_idx
                    && c.engine_type == ENGINE_GR0
                    && c.main_ctx_va != 0
                    && c.wish.id == id
            })
            .map(|c| (c.tsg_handle, c.main_ctx_va, c.patch_ctx_va))
    }

    /// A channel of another context in `group`.
    fn guest_of(&self, group: u32) -> Option<usize> {
        self.slots()
            .iter()
            .position(|c| c.in_use && c.guest && c.tsg_handle == group)
    }

    /// Real recovery for one hung context: stop, evict and free its GSP-RM channel(s) (the same
    /// teardown as `DxgkDdiDestroyContext`: disable -> preempt/idle -> evict GR context -> free,
    /// mirroring the Linux driver's RC order), then build a fresh channel for the same WDDM
    /// context in the same address space so the context can keep submitting after the reset.
    /// The card stops a whole channel group, so all contexts with a channel in it get a fresh one.
    /// `rebuilt` hears about each of them: context, node, whether a new channel is ready.
    ///
    /// # Safety
    ///
    /// Must run at PASSIVE_LEVEL with the GSP lock held; `bar0` must map the live adapter, and
    /// `context_handle` / `va_idx` must name a context and address space of this executor.
    pub unsafe fn rebuild_group(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        context_handle: u32,
        va_idx: usize,
        rebuilt: &mut dyn FnMut(u32, u32, bool),
    ) {
        /// The library has 4 bits for the place in a group.
        const MEMBERS: usize = 16;
        let mut members = [(0u32, 0u32, ChannelWish::default()); MEMBERS];
        let mut count = 0;
        let own = |c: &&HwChannel| c.in_use && c.context_handle == context_handle;
        let Some(own) = self.slots().iter().find(own) else {
            return;
        };
        // The one with the group first.
        for with_group in [true, false] {
            for c in self.slots().iter().filter(|c| c.guest != with_group) {
                let member = c.is_with(own) || c.context_handle == own.context_handle;
                if !member || !c.in_use || count == MEMBERS {
                    continue;
                }
                members[count] = (c.context_handle, c.node_ordinal, c.wish);
                count += 1;
                // As for the job of an ended program: the job goes off its engine first, whether it wants to or not. The stop
                // in `destroy_channel` waits for its end.
                let began = now_us();
                let stopped = c.stop_now(gsp, bar0);
                // `TdrStop`: context, whether GSP-RM has stopped it, time in us.
                klog::record(
                    b"TdrStop",
                    u64::from(c.context_handle),
                    u64::from(stopped),
                    now_us().saturating_sub(began),
                    0,
                );
            }
        }
        let members = &members[..count];
        let place = self.vaspaces.get(va_idx).filter(|v| v.in_use);
        let place = place.map(|v| (v.root_pd2_pa, v.root_ap, v.root_host_pa));
        for (context, ..) in members.iter().rev() {
            unsafe { self.destroy_channel(Some(&mut *gsp), bar0, *context) };
        }
        for &(context, node, wish) in members {
            // Destroying an address space's last channel frees the address space too: bind it again.
            let va_idx = place.and_then(|(root, ap, host)| unsafe {
                self.bind_vaspace_live(gsp, bar0, root, ap, host)
            });
            let made = va_idx.and_then(|va_idx| unsafe {
                self.ensure_channel_live(gsp, bar0, context, node, va_idx, wish)
            });
            rebuilt(context, node, made.is_some() && !self.self_test_failed);
        }
    }

    /// The slots that may have a channel: the ones behind them were never in use.
    #[cfg(test)]
    pub fn test_channels(&mut self, count: u32) {
        self.peak.store(count, Ordering::Release);
    }

    pub fn slots(&self) -> &[HwChannel] {
        &self.channels[..self.peak.load(Ordering::Acquire) as usize]
    }

    /// There is a channel for this context, working or not.
    pub fn has_channel(&self, context_handle: u32) -> bool {
        self.slots()
            .iter()
            .any(|c| c.in_use && c.context_handle == context_handle)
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

        let slot_off =
            unsafe { write_fence(fence_pb, &mut ch.fence_slot, ch.sem_va, fence_id, false) };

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
        let gp_get = unsafe {
            ptr::read_volatile(userd.as_mut_ptr().add(USERD_GP_GET as usize).cast::<u32>())
        };
        let gp_put_rd = unsafe {
            ptr::read_volatile(userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>())
        };
        let pb_get = unsafe { ptr::read_volatile(userd.as_mut_ptr().add(0x44).cast::<u32>()) };
        let elapsed = now_us().saturating_sub(start);
        if cur_sem >= target {
            ch.ring = RingUse::empty(put);
        }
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
    /// `counts`: how many entries each channel of the group gets, all 0 when the job does not say it.
    #[inline(never)]
    pub unsafe fn submit_async(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        entries: &[u64],
        counts: &[u8; JOB_LISTS],
        fence_id: u32,
        engine_ordinal: u32,
        fast_spin_us: u64,
    ) -> bool {
        let lists = if *counts == [0; JOB_LISTS] {
            Lists::ByRing
        } else {
            Lists::Named(counts)
        };
        unsafe {
            self.submit_async_ex(
                bar0,
                ch_idx,
                0,
                entries,
                fence_id,
                engine_ordinal,
                fast_spin_us,
                lists,
            )
        }
    }

    /// `staged`: how many entries of the job [`Self::stage_list`] has put into the ring of the channel already. `entries` come
    /// behind them.
    #[inline(never)]
    pub unsafe fn submit_async_ex(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        staged: u32,
        entries: &[u64],
        fence_id: u32,
        engine_ordinal: u32,
        fast_spin_us: u64,
        lists: Lists,
    ) -> bool {
        // The channels of a group run at the same time, and a job can use several of them. One of them may wait for what another
        // one does, so each entry has to go to the channel that it is meant for.
        let use_subctx =
            has_lists(self.channels[ch_idx].node_ordinal) && self.channels[ch_idx].num_siblings > 0;
        let by_ring = matches!(lists, Lists::ByRing) && use_subctx && !entries.is_empty();
        if by_ring && self.channels[ch_idx].pb0_ring_base == 0 {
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
        let ring_base = if by_ring {
            self.channels[ch_idx].pb0_ring_base
        } else {
            0
        };
        let num_sibs = self.channels[ch_idx].num_siblings as usize;
        let mut ready = 0u32;
        for (s, sibling) in self.channels[ch_idx].siblings.iter().enumerate() {
            ready |= u32::from(use_subctx && s < num_sibs && sibling.ready) << s;
        }
        if let Lists::Named(counts) = &lists {
            let missing = |n: &usize| counts[*n] != 0 && (ready >> (n - 1)) & 1 == 0;
            let missing = (1..JOB_LISTS).filter(missing).count();
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if missing != 0 && LOGGED.fetch_add(1, Ordering::Relaxed) < 8 {
                // `ListMiss`: a job names lists for channels that are not there: context, node, how many, channels.
                klog::record(
                    b"ListMiss",
                    u64::from(self.channels[ch_idx].context_handle),
                    u64::from(self.channels[ch_idx].node_ordinal),
                    missing as u64,
                    num_sibs as u64,
                );
            }
        }
        // 0 is the channel of the context, n its sibling n - 1. What is for a channel that is not there runs on that of the context.
        let channel_of = move |index: usize, entry: u64| -> usize {
            let n = match lists {
                Lists::Named(counts) => JobLists::list_of(counts, index),
                Lists::ByRing if ring_base != 0 => {
                    ((entry & 0x0000_00ff_ffff_fffc).wrapping_sub(ring_base) >> 22) as usize
                }
                _ => 0,
            };
            if (1..=GR0_SIBLING_COUNT).contains(&n) && (ready >> (n - 1)) & 1 != 0 {
                n
            } else {
                0
            }
        };
        {
            let ch = &self.channels[ch_idx];
            let entry = |n: u32| match (&ch.gpfifo_dma, n.checked_sub(staged)) {
                (_, Some(n)) => entries.get(n as usize).copied().unwrap_or(0),
                (Some(ring), None) => unsafe {
                    let ring = ring.as_ptr().cast::<u64>();
                    ptr::read_volatile(ring.add((ch.gp_put.wrapping_add(n) & GPFIFO_MASK) as usize))
                },
                (None, None) => 0,
            };
            ch.last_gp_count
                .store(staged + entries.len() as u32, Ordering::Release);
            ch.last_gp0.store(entry(0), Ordering::Release);
            ch.last_gp1.store(entry(1), Ordering::Release);
            ch.last_gp2.store(entry(2), Ordering::Release);
        }

        self.channels[ch_idx].expect(fence_id);

        // 1. Enqueue all slot-0 (primary) entries + WFI semaphore release and ring primary doorbell.
        let node = self.channels[ch_idx].node_ordinal;
        let video = nv_win_core::rmapi::video::engine(self.identity, node).is_some();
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
            let mut put = (ch.gp_put + staged) & GPFIFO_MASK;
            for (i, &e) in entries.iter().enumerate() {
                if e != 0 && channel_of(i, e) == 0 {
                    unsafe { ptr::write_volatile(gp_ptr.add((put & GPFIFO_MASK) as usize), e) };
                    put = (put + 1) & GPFIFO_MASK;
                }
            }
            let slot_off =
                unsafe { write_fence(fence_pb, &mut ch.fence_slot, ch.sem_va, fence_id, video) };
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
            ch.ring.add(last_fence(ch.sem_dma.as_ref()), fence_id, put);
            fence(Ordering::SeqCst);
            unsafe {
                ptr::write_volatile(
                    userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>(),
                    put,
                );
            }
            fence(Ordering::SeqCst);
            bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, ch.work_submit_token);
        }

        // 2. Enqueue the entries of the siblings and ring their doorbells.
        for s in 0..num_sibs.min(GR0_SIBLING_COUNT) {
            let of_sibling = entries
                .iter()
                .enumerate()
                .filter(|&(i, &e)| e != 0 && channel_of(i, e) == s + 1)
                .map(|(_, &e)| e);
            if ready >> s & 1 != 0 && of_sibling.clone().next().is_some() {
                self.channels[ch_idx].siblings[s].expect(fence_id);
                unsafe { self.ring_sibling_slice(bar0, ch_idx, s, 0, of_sibling, fence_id) };
            }
        }

        let start = now_us();
        let spin_dl = start.saturating_add(fast_spin_us);
        let ch = &self.channels[ch_idx];
        ch.wake_when_off(&self.shared().wake);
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

    /// Waits until the completion poller has gone around twice: after that it no longer looks at a channel that has stopped showing
    /// its semaphore. It is woken for each round, because it sleeps for a millisecond when nothing runs, and a program that ends
    /// closes ten channels.
    fn poller_twice_around(&self) {
        let first = self.poller_epoch.load(Ordering::Acquire);
        let start = now_us();
        let mut woken = 0;
        loop {
            let rounds = self
                .poller_epoch
                .load(Ordering::Acquire)
                .wrapping_sub(first);
            let waited = now_us().saturating_sub(start);
            if rounds >= 2 || waited > 100_000 {
                return;
            }
            if woken <= rounds {
                woken = rounds + 1;
                self.shared().wake.wake();
            }
            if waited < 200 {
                core::hint::spin_loop();
            } else {
                sleep_100us();
            }
        }
    }

    /// Frees the objects of a group, its channels and then the group, when GSP-RM did not take them in one step.
    #[inline(never)]
    fn free_group_step_by_step(
        &mut self,
        g: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        i: usize,
    ) {
        let client = g.static_info.internal_client;
        let device = g.static_info.internal_device;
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
        for s in 0..self.channels[i].siblings.len() {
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
                let ce = self.channels[i].siblings[s].copy_handle;
                if ce != 0 {
                    let _ = g.forward_rm_free_live(bar0, client, sh, ce);
                }
                let _ = g.forward_rm_free_live(bar0, client, self.channels[i].tsg_handle, sh);
            }
        }
        if self.channels[i].tsg_handle != 0 {
            let _ = g.forward_rm_free_live(bar0, client, device, self.channels[i].tsg_handle);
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
        for i in 0..self.slots().len() {
            if self.channels[i].in_use && self.channels[i].context_handle == context_handle {
                let (group, guest) = (self.channels[i].tsg_handle, self.channels[i].guest);
                // The channels of other contexts in its group go with it.
                while let Some(other) = (!guest).then(|| self.guest_of(group)).flatten() {
                    let other = self.channels[other].context_handle;
                    unsafe { self.destroy_channel(gsp.as_deref_mut(), bar0, other) };
                }
                let began = now_us();
                let mut in_one_step = false;
                // The poller gives it no job any more. After a reset the context lives on, and one may still wait for it.
                self.channels[i].ready = false;
                // Disarm poller thread cleanly before freeing sem_dma / GSP channel state.
                self.channels[i].sem_cpu_va.store(0, Ordering::Release);
                self.channels[i]
                    .pending_sib_mask
                    .store(0, Ordering::Release);
                for sib in self.channels[i].siblings.iter_mut() {
                    sib.sem_cpu_va.store(0, Ordering::Release);
                }
                self.poller_twice_around();
                if let Some(g) = gsp.as_deref_mut() {
                    if g.ready {
                        g.drain_events_to_klog(bar0);
                        let client = g.static_info.internal_client;
                        let device = g.static_info.internal_device;
                        let subdev = g.static_info.internal_subdevice;
                        // 1. Preempt/idle/unbind sibling channels + primary channel cleanly!
                        let main = self.channels[i].chan_handle;
                        let others = self.channels[i].siblings.iter().map(|s| s.chan_handle);
                        let others = others.filter(|&channel| channel != 0);
                        // One in the group of another context goes alone: the others there go on.
                        let together = (guest || others.clone().next().is_some())
                            && run_or_stop(
                                g,
                                bar0,
                                client,
                                subdev,
                                core::iter::once(main).chain(others.clone()),
                                false,
                            );
                        if !together {
                            for channel in others.chain([main]).filter(|&channel| channel != 0) {
                                // bImmediate = 0
                                let _ = g.forward_rm_control_obj_live(
                                    bar0,
                                    client,
                                    channel,
                                    CTRL_CHAN_STOP_CHANNEL,
                                    &mut [0],
                                );
                            }
                        }
                        // 2. Evict GR0 context buffers from FECS before freeing main_ctx_dma!
                        if !guest
                            && is_graphics(self.channels[i].node_ordinal)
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
                        // 3. The group goes with all its channels and their objects: GSP-RM frees what is below an object first.
                        let (parent, object) = if guest {
                            (group, main)
                        } else {
                            (device, group)
                        };
                        in_one_step = g.forward_rm_free_live(bar0, client, parent, object)
                            == Ok(NvStatus::OK);
                        if !in_one_step && !guest {
                            self.free_group_step_by_step(g, bar0, i);
                        }
                    }
                }
                self.channels[i].instance_dma.take();
                self.channels[i].userd_dma.take();
                self.channels[i].mthdbuf_dma.take();
                self.channels[i].err_notif_dma.take();
                self.channels[i].gpfifo_dma.take();
                self.channels[i].fence_pb_dma.take();
                self.channels[i].sem_dma.take();
                self.channels[i].main_ctx_dma.take();
                self.channels[i].patch_ctx_dma.take();
                self.channels[i].preempt_dma.take();
                self.channels[i].preempt_va = 0;
                self.channels[i].num_siblings = 0;
                self.channels[i].queues = false;
                self.channels[i].share = 0;
                self.channels[i].word = Default::default();
                self.channels[i].guest = false;
                for sib in self.channels[i].siblings.iter_mut() {
                    sib.ready = false;
                    sib.chan_handle = 0;
                    sib.compute_handle = 0;
                    sib.gr3d_handle = 0;
                    sib.twod_handle = 0;
                    sib.copy_handle = 0;
                    sib.queue.forget_page();
                    sib.queue = Default::default();
                    sib.instance_dma.take();
                    sib.userd_dma.take();
                    sib.mthdbuf_dma.take();
                    sib.gpfifo_dma.take();
                    sib.fence_pb_dma.take();
                    sib.sem_dma.take();
                    sib.next.close(gsp.as_deref_mut(), bar0);
                }
                let va_idx = self.channels[i].vaspace_idx;
                self.channels[i].in_use = false;
                self.channels[i].ready = false;
                self.channels[i].context_handle = 0;
                if va_idx < MAX_HW_VASPACES && self.vaspaces[va_idx].in_use {
                    let mut still_used = false;
                    for ch in self.slots() {
                        if ch.in_use && ch.vaspace_idx == va_idx {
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
                        self.vaspaces[va_idx].release();
                    }
                }
                // `Closed`: context, node, whether the group went in one step, time in us.
                klog::record(
                    b"Closed",
                    u64::from(context_handle),
                    u64::from(self.channels[i].node_ordinal),
                    u64::from(in_one_step),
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
                ptr::read_volatile(userd.as_ptr().add(off as usize).cast::<u32>())
            };
            klog::record(
                b"HgUserd",
                u64::from(rd(USERD_GP_GET)),
                u64::from(rd(USERD_GP_PUT)),
                u64::from(ch.gp_put),
                u64::from(ch.node_ordinal),
            );
        }
        if is_ampere() && ch.node_ordinal == 3 {
            if let Some(ContextBuffer::System(main)) = ch.main_ctx_dma.as_ref() {
                self.log_context_headers(main);
            }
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
            // Turing has another device info table.
            if self.family() != Some(ArchFamily::Turing) {
                log_fifo_state(bar0);
            }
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

    /// The channel of the group that runs list `list` of a job: number 0 is that of the context, `n` is sibling `n - 1`. The one of
    /// the context runs what is for a channel that is not there.
    fn channel_of_list(&self, ch_idx: usize, list: usize) -> usize {
        let ch = &self.channels[ch_idx];
        let there = (1..=usize::from(ch.num_siblings)).contains(&list)
            && ch.siblings.get(list - 1).is_some_and(|s| s.ready);
        if there {
            list
        } else {
            0
        }
    }

    /// Whether the rings of a group have room for a job with `counts[n]` entries for channel `n` of it.
    #[inline(never)]
    pub fn room_for(&mut self, ch_idx: usize, counts: &[u32; JOB_LISTS]) -> Room {
        let mut need = [JOB_ENDS; JOB_LISTS];
        for (list, &count) in counts.iter().enumerate() {
            let need = &mut need[self.channel_of_list(ch_idx, list)];
            *need = need.saturating_add(count);
        }
        let ch = &mut self.channels[ch_idx];
        let mut room = Room::Now;
        for (n, need) in need.into_iter().enumerate() {
            let (free, places) = if n == 0 {
                let done = last_fence(ch.sem_dma.as_ref());
                (
                    ch.ring.free(done, ch.gp_put, GPFIFO_ENTRIES),
                    GPFIFO_ENTRIES,
                )
            } else if need != JOB_ENDS {
                let sib = &mut ch.siblings[n - 1];
                let done = last_fence(sib.sem_dma.as_ref());
                (
                    sib.ring.free(done, sib.gp_put, SIB_GPFIFO_ENTRIES),
                    SIB_GPFIFO_ENTRIES,
                )
            } else {
                continue;
            };
            if need >= places {
                return Room::Never;
            }
            if need > free {
                room = Room::Later;
            }
        }
        room
    }

    /// Copies a list out of GPU memory into the ring of channel `to` of a group, `behind` places behind the last entry that the
    /// host knows. It does not know the new ones either before PUT moves. Returns how many places they take, or `None` with a
    /// `ListVoid` in the klog if a page of the list is not there.
    ///
    /// # Safety
    /// PASSIVE_LEVEL, and nobody else hands jobs to this group meanwhile. The ring has room ([`Self::room_for`]).
    #[inline(never)]
    unsafe fn stage_list(
        &mut self,
        ch_idx: usize,
        to: usize,
        behind: u32,
        list: MemoryList,
        bar1_pa: u64,
        bar1_size: u64,
    ) -> Option<u32> {
        let old_host = is_ampere();
        let mut n = 0;
        let mut va = list.address;
        let end = va.saturating_add(u64::from(list.count) * 8);
        while va < end {
            let page = va & !0xfff;
            let next = end.min(page + 0x1000);
            let place = unsafe { self.walk_va_to_pa(ch_idx, page, bar1_pa, bar1_size) };
            let hpa = match place {
                Some((pa, 2 | 3)) => pa & !0xfff,
                Some((pa, 0 | 1)) if bar1_pa != 0 && pa < bar1_size => (bar1_pa + pa) & !0xfff,
                _ => 0,
            };
            let map = if hpa != 0 && va & 7 == 0 {
                unsafe { crate::nt::MmMapIoSpaceEx(hpa, 0x1000, crate::nt::PAGE_READWRITE) }
            } else {
                ptr::null_mut()
            };
            let ch = &mut self.channels[ch_idx];
            let context = ch.context_handle;
            let (ring, put, mask) = if to == 0 {
                (ch.gpfifo_dma.as_mut(), ch.gp_put, GPFIFO_MASK)
            } else {
                let sib = &mut ch.siblings[to - 1];
                (sib.gpfifo_dma.as_mut(), sib.gp_put, SIB_GPFIFO_MASK)
            };
            let (Some(ring), false) = (ring, map.is_null()) else {
                klog::record(
                    b"ListVoid",
                    u64::from(context),
                    va,
                    u64::from(list.count),
                    place.map_or(u64::MAX, |(pa, aperture)| pa | aperture),
                );
                return None;
            };
            let ring = ring.as_mut_ptr().cast::<u64>();
            while va < next {
                let from = unsafe { map.cast::<u64>().add((va & 0xfff) as usize / 8) };
                let entry = GpEntry(unsafe { ptr::read_volatile(from) });
                if entry != GpEntry::NOP && !(old_host && entry.sets_segment_base()) {
                    let at = put.wrapping_add(behind + n) & mask;
                    unsafe { ptr::write_volatile(ring.add(at as usize), entry.0) };
                    n += 1;
                }
                va += 8;
            }
            unsafe { crate::nt::MmUnmapIoSpace(map, 0x1000) };
        }
        Some(n)
    }

    /// Hands a job to its group whose entries stand in memory of the GPU. `ends` come behind the list of the context. `None`: the
    /// job is lost, for its lists cannot be read or are longer than a ring. `Some(true)`: it has ended.
    ///
    /// # Safety
    /// As for [`Self::stage_list`]. [`Self::room_for`] has said that the job does not have to wait.
    #[inline(never)]
    pub unsafe fn submit_d3d_async(
        &mut self,
        bar0: &mut MappedBar0,
        ch_idx: usize,
        job: &JobInMemory,
        ends: &[u64],
        fence_id: u32,
        engine_ordinal: u32,
        bar1_pa: u64,
        bar1_size: u64,
    ) -> Option<bool> {
        let mut staged = [0u32; JOB_LISTS];
        for (n, &list) in job.lists.iter().enumerate() {
            if list.count != 0 {
                let to = self.channel_of_list(ch_idx, n);
                let behind = staged[to];
                staged[to] +=
                    unsafe { self.stage_list(ch_idx, to, behind, list, bar1_pa, bar1_size)? };
            }
        }
        if staged != [0; JOB_LISTS] || !ends.is_empty() {
            flush_before_job(bar0);
        } else {
            if !self.channels[ch_idx].has_open_jobs() {
                return Some(true);
            }
        }
        for (s, &count) in staged[1..].iter().enumerate() {
            if count != 0 {
                self.channels[ch_idx].siblings[s].expect(fence_id);
                let none = core::iter::empty();
                unsafe { self.ring_sibling_slice(bar0, ch_idx, s, count, none, fence_id) };
            }
        }
        Some(unsafe {
            self.submit_async_ex(
                bar0,
                ch_idx,
                staged[0],
                ends,
                fence_id,
                engine_ordinal,
                0,
                Lists::Own,
            )
        })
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
            for i in 0..mgr.slots().len() {
                if mgr.channels[i].in_use {
                    let h = mgr.channels[i].context_handle;
                    unsafe { mgr.destroy_channel(gsp.as_deref_mut(), bar0, h) };
                }
            }
            unsafe { mgr.stop_gr_scrubber(gsp.as_deref_mut(), bar0) };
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
                    mgr.vaspaces[i].release();
                }
            }
            if let Some(gsp) = gsp.filter(|gsp| gsp.ready) {
                mgr.spare.free(gsp, bar0);
            }
            for ch in &mut mgr.channels {
                ch.siblings.free();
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
