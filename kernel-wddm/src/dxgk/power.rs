//! Sleep. Before Windows takes the power from the card it has stopped all work and moved the memory of the card to the
//! system. The card comes back as from a cold start. So GSP-RM ends when the card goes to D3 and starts again at D0. Its
//! files can be read both times: the device of `dxgkrnl` is `DO_POWER_PAGABLE`, so the disk goes to sleep after the card and
//! is awake before it.
//!
//! The page tables are in the memory of the system and outlive the sleep, so Windows does not make them anew and does not
//! set the roots again (`PurgePageTables` of `dxgmms2`). Its own context, which moves the memory back, gets a new channel
//! here. The channels of the programs are gone: a program that had one loses its device with its next job, as after a reset
//! of the card, and makes a new one.

use super::*;

/// `DISPLAY_ADAPTER_HW_ID`: the card itself, not one of its outputs.
const CARD: u32 = u32::MAX;
/// `PowerDeviceD0` and `PowerDeviceD3` of `DEVICE_POWER_STATE`.
const D0: u32 = 1;
const D3: u32 = 4;
/// `NV_PGC6_AON_SECURE_SCRATCH_GROUP_05_0_GFW_BOOT` and the mask that tells whether it can be read: the card has set up its
/// memory (`gpuWaitForGfwBootComplete_TU102`).
const GFW_BOOT: u32 = 0x0011_8234;
const GFW_BOOT_MASK: u32 = 0x0011_8128;
const GFW_BOOT_DONE: u32 = 0xff;

#[derive(Default)]
pub struct Sleep {
    asleep: bool,
    /// Start and end of the video memory as Windows knows them.
    segment: (u64, u64),
    /// The root of the context that moves memory for Windows.
    pub(super) paging: Option<opening::Root>,
}

impl Sleep {
    /// A context is gone.
    pub(super) fn forget(&mut self, context: u32) {
        if self.paging.is_some_and(|root| root.context == context) {
            self.paging = None;
        }
    }
}

/// `DxgkDdiSetPowerState`: true when the card is as Windows wants it.
///
/// # Safety
/// As in that call: PASSIVE_LEVEL, and Windows calls nothing else meanwhile.
pub(super) unsafe fn set(ctx: &mut WddmAdapterContext, uid: u32, state: u32) -> bool {
    match (uid, state) {
        (CARD, D3) => unsafe { fall_asleep(ctx) },
        (CARD, D0) => return unsafe { wake_up(ctx) },
        _ => {}
    }
    true
}

unsafe fn fall_asleep(ctx: &mut WddmAdapterContext) {
    let up = unsafe { ctx.gsp_session.as_ref() }.is_some_and(|gsp| gsp.ga10x.is_up());
    if !up {
        return;
    }
    let began = crate::nt::qpc_us();
    ctx.sleep.asleep = true;
    ctx.sleep.segment = unsafe { video_segment(ctx) };
    card_stops(ctx);
    let lost = unsafe { lose_channels(ctx) };
    unsafe { stop_hardware(ctx) };
    // Windows has taken back the long kernels of CUDA and sends them again when the card is awake. Nobody has them any more.
    ctx.nodes.lose_all();
    // `Asleep`: channels of programs that are gone, time in us.
    let took = crate::nt::qpc_us().saturating_sub(began);
    klog::record(b"Asleep", lost, took, 0, 0);
    unsafe { klog::flush_to_file() };
}

unsafe fn wake_up(ctx: &mut WddmAdapterContext) -> bool {
    if !core::mem::take(&mut ctx.sleep.asleep) {
        return true;
    }
    let began = crate::nt::qpc_us();
    let back = is_back(ctx);
    // With it, but without GSP-RM, every job is lost instead of done.
    ctx.hw_exec = unsafe { HwExecManager::alloc_uninit(&raw const ctx.shared) };
    let gsp = unsafe { ctx.gsp_session.as_mut() };
    let mut ready = false;
    if let (true, false, Some(gsp), Some(identity)) =
        (back, ctx.hw_exec.is_null(), gsp, ctx.adapter.identity)
    {
        unsafe { start_ga10x(ctx, gsp, identity) };
        // Elsewhere Windows would write over memory of GSP-RM.
        let same = unsafe { video_segment(ctx) } == ctx.sleep.segment;
        ready = gsp.ready && same && unsafe { open_paging(ctx) };
        if gsp.ready && !ready {
            unsafe { gsp.stop_live(&mut ctx.bar0_map) };
        }
    }
    unsafe { card_runs(ctx) };
    unsafe { start_hw_completion_poller(ctx) };
    // `Awake`: whether the card answers, whether GSP-RM runs, time in us.
    let took = crate::nt::qpc_us().saturating_sub(began);
    klog::record(b"Awake", u64::from(back), u64::from(ready), took, 0);
    ready
}

/// A new channel for the context that moves memory for Windows. Without it programs would find other data than they had left.
unsafe fn open_paging(ctx: &mut WddmAdapterContext) -> bool {
    let ptr: *mut WddmAdapterContext = ctx;
    let _owner = GspLockGuard::acquire(unsafe { &(*ptr).gsp_lock });
    let ctx = unsafe { &mut *ptr };
    match ctx.sleep.paging {
        Some(root) => unsafe { open_context(ctx, &root) },
        None => true,
    }
}

/// Marks the contexts of programs that have a channel, and returns how many there are.
unsafe fn lose_channels(ctx: &mut WddmAdapterContext) -> u64 {
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return 0;
    };
    let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
    let paging = ctx.paging_ctx.load(Ordering::Relaxed);
    let mut lost = 0;
    for ch in hw.channels.iter().filter(|ch| ch.in_use) {
        if ch.context_handle != 0 && ch.context_handle != paging {
            let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
            ctx.roots.lose(ch.context_handle);
            lost += 1;
        }
    }
    lost
}

/// Waits until the card answers and has set up its memory.
#[inline(never)]
fn is_back(ctx: &WddmAdapterContext) -> bool {
    let configuration = log_pci_cfg(b"WakeCfg", ctx);
    ensure_memory_decode(ctx, configuration);
    let interval: i64 = -100_000; // 10 ms
    for _ in 0..500 {
        let bar0 = &ctx.bar0_map;
        if bar0.read32(NV_PMC_BOOT_0) != u32::MAX
            && bar0.read32(GFW_BOOT_MASK) & 1 != 0
            && bar0.read32(GFW_BOOT) & 0xff == GFW_BOOT_DONE
        {
            return true;
        }
        unsafe { KeDelayExecutionThread(0, 0, &interval) };
    }
    false
}
