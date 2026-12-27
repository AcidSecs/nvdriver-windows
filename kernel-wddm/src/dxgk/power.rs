//! Sleep. Before Windows takes the power from the card it has stopped all work and moved the memory of the card to the
//! system. The card comes back as from a cold start. So GSP-RM ends when the card goes to D3 and starts again at D0. Its
//! files can be read both times: the device of `dxgkrnl` is `DO_POWER_PAGABLE`, so the disk goes to sleep after the card and
//! is awake before it.
//!
//! GSP-RM can also keep all it has in the memory of the system and go on with it (`ga10x/gsp/sleep.rs`). Then the channels are
//! still there, and programs do not notice the sleep. That is tried first. The rest is for when it fails, and for hibernation,
//! which NVIDIA's driver asks of GSP-RM in another way.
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
/// `PowerActionHibernate` to `PowerActionShutdownOff` of `POWER_ACTION`.
const PC_GOES_OFF: core::ops::RangeInclusive<u32> = 3..=6;
/// `NV_PGC6_AON_SECURE_SCRATCH_GROUP_05_0_GFW_BOOT` and the mask that tells whether it can be read: the card has set up its
/// memory (`gpuWaitForGfwBootComplete_TU102`).
const GFW_BOOT: u32 = 0x0011_8234;
const GFW_BOOT_MASK: u32 = 0x0011_8128;
const GFW_BOOT_DONE: u32 = 0xff;

/// The client in GSP-RM for one sleep, its device and subdevice, and the memory that GSP-RM saves its own into. GSP-RM takes
/// no memory below its internal client (`NV_ERR_NOT_SUPPORTED`).
const CLIENT: u32 = 0xc1e0_51ee;
const DEVICE: u32 = 0xcaf0_5100;
const SUBDEVICE: u32 = 0xcaf0_5101;
const MEMORY: u32 = 0xcaf0_5102;

#[derive(Default)]
pub struct Sleep {
    asleep: bool,
    /// Start and end of the video memory as Windows knows them.
    segment: (u64, u64),
    /// The root of the context that moves memory for Windows.
    pub(super) paging: Option<opening::Root>,
    /// The video memory of the driver, when GSP-RM keeps what it has.
    kept: Option<crate::hw_exec::Saved>,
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
pub(super) unsafe fn set(ctx: &mut WddmAdapterContext, uid: u32, state: u32, action: u32) -> bool {
    match (uid, state) {
        (CARD, D3) => unsafe { fall_asleep(ctx, !PC_GOES_OFF.contains(&action)) },
        (CARD, D0) => return unsafe { wake_up(ctx) },
        _ => {}
    }
    true
}

/// `may_keep`: the memory of the system stays as it is meanwhile.
unsafe fn fall_asleep(ctx: &mut WddmAdapterContext, may_keep: bool) {
    let up = unsafe { ctx.gsp_session.as_ref() }.is_some_and(|gsp| gsp.ga10x.is_up());
    if !up {
        return;
    }
    let began = crate::nt::qpc_us();
    ctx.sleep.asleep = true;
    ctx.sleep.segment = unsafe { video_segment(ctx) };
    card_stops(ctx);
    unsafe { ctx.interrupts.disable(&mut ctx.bar0_map) };
    unsafe { stop_hw_completion_poller(ctx) };
    ended::finish(ctx);
    vidpn::close(ctx);
    ctx.sleep.kept = if may_keep { keep(ctx) } else { None };
    let lost = match ctx.sleep.kept {
        Some(_) => 0,
        None => unsafe { lose_all(ctx) },
    };
    // `Asleep`: channels of programs that are gone, time in us, bytes of the driver's video memory that are kept.
    let took = crate::nt::qpc_us().saturating_sub(began);
    let bytes = ctx.sleep.kept.as_ref().map_or(0, |kept| kept.size());
    klog::record(b"Asleep", lost, took, bytes, 0);
    unsafe { klog::flush_to_file() };
}

/// Everything on the card is gone. Returns how many channels of programs there were.
unsafe fn lose_all(ctx: &mut WddmAdapterContext) -> u64 {
    let lost = unsafe { lose_channels(ctx) };
    unsafe { stop_hardware(ctx) };
    // Windows has taken back the long kernels of CUDA and sends them again when the card is awake. Nobody has them any more.
    ctx.nodes.lose_all();
    lost
}

/// `NV2080_CTRL_CMD_INTERNAL_FIFO_TOGGLE_ACTIVE_CHANNEL_SCHEDULING`: takes the channels off the engines, or lets them run again.
fn stop_channels(gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0, stop: bool) -> bool {
    const TOGGLE: u32 = 0x2080_0ac3;
    let status = gsp.forward_rm_control_live(bar0, TOGGLE, &mut [u8::from(stop)]);
    let ok = matches!(status, Ok(NvStatus::OK));
    if !ok {
        klog::record(b"SlpStop", u64::from(stop), status_code(status), 0, 0);
    }
    ok
}

fn status_code(status: Result<NvStatus, NvStatus>) -> u64 {
    match status {
        Ok(status) => u64::from(status.0),
        Err(error) => u64::from(error.0) | 1 << 32,
    }
}

/// GSP-RM ends, but all it has goes to the memory of the system. `None`: it was not possible, and the card must start anew.
#[inline(never)]
fn keep(ctx: &mut WddmAdapterContext) -> Option<crate::hw_exec::Saved> {
    /// `NV2080_CTRL_CMD_INTERNAL_FBSR_INIT`
    const SAVE_INIT: u32 = 0x2080_0ac2;
    let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
    let gsp = unsafe { ctx.gsp_session.as_mut() }.filter(|gsp| gsp.ready)?;
    let bar0 = &mut ctx.bar0_map;
    gsp.ga10x.stop_monitor();
    if !stop_channels(gsp, bar0, true) {
        return None;
    }
    let saved = ctx.shared.own.save();
    let (_, client) = gsp.open_client(bar0, CLIENT, DEVICE, SUBDEVICE);
    let prepared = gsp.ga10x.gsp()?.prepare_sleep((CLIENT, DEVICE, MEMORY));
    let (Some(saved), Ok(NvStatus::OK), &Ok(wpr2)) = (saved, client, &prepared) else {
        let error = prepared.err().unwrap_or(0) as u64;
        klog::record(b"SlpMem", error, status_code(client), 0, 0);
        return None;
    };
    let mut params = [0u8; 24];
    params[..4].copy_from_slice(&CLIENT.to_le_bytes());
    params[4..8].copy_from_slice(&MEMORY.to_le_bytes());
    params[16..].copy_from_slice(&wpr2.to_le_bytes());
    let status = gsp.forward_rm_control_live(bar0, SAVE_INIT, &mut params);
    if !matches!(status, Ok(NvStatus::OK)) {
        klog::record(b"SlpInit", status_code(status), 0, 0, 0);
        return None;
    }
    gsp.ready = false;
    gsp.ga10x.gsp()?.fall_asleep().then_some(saved)
}

/// GSP-RM goes on with what [`keep`] has kept.
#[inline(never)]
fn go_on(ctx: &mut WddmAdapterContext, saved: &crate::hw_exec::Saved) -> bool {
    let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
    let Some(gsp) = (unsafe { ctx.gsp_session.as_mut() }) else {
        return false;
    };
    let woken = gsp.ga10x.gsp().map(|gsp| gsp.wake_up());
    if woken != Some(Ok(())) {
        return false;
    }
    gsp.ready = true;
    let (bar0, bar1) = (&mut ctx.bar0_map, ctx.adapter.bar1);
    let own = &ctx.shared.own;
    unsafe { ga10x_bar1_physical(own, bar0, bar1.physical_address, bar1.size, own.end()) };
    if !own.restore(saved) || !stop_channels(gsp, bar0, false) {
        return false;
    }
    let freed = gsp.forward_rm_free_live(bar0, CLIENT, 0, CLIENT);
    if matches!(freed, Ok(NvStatus::OK)) {
        if let Some(gsp) = gsp.ga10x.gsp() {
            gsp.free_kept();
        }
    } else {
        // GSP-RM still knows the memory, so it stays until the next sleep or the end.
        klog::record(b"SlpFree", status_code(freed), 0, 0, 0);
    }
    unsafe { gsp.ga10x.start_monitor(bar0) };
    true
}

unsafe fn wake_up(ctx: &mut WddmAdapterContext) -> bool {
    if !core::mem::take(&mut ctx.sleep.asleep) {
        return true;
    }
    let began = crate::nt::qpc_us();
    let back = is_back(ctx);
    let kept = ctx.sleep.kept.take();
    let same = kept.as_ref().is_some_and(|kept| back && go_on(ctx, kept));
    if kept.is_some() && !same {
        unsafe { lose_all(ctx) };
    }
    drop(kept);
    let ready = same || unsafe { start_anew(ctx, back) };
    if ready {
        vidpn::open(ctx);
    }
    unsafe { card_runs(ctx) };
    unsafe { start_hw_completion_poller(ctx) };
    // `Awake`: whether the card answers, whether GSP-RM runs, time in us, whether programs still have their channels.
    let took = crate::nt::qpc_us().saturating_sub(began);
    klog::record(
        b"Awake",
        u64::from(back),
        u64::from(ready),
        took,
        u64::from(same),
    );
    ready
}

/// Starts GSP-RM as when Windows starts.
unsafe fn start_anew(ctx: &mut WddmAdapterContext, back: bool) -> bool {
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
        if ready {
            unsafe { cuda_limit::start_over(ctx) };
        }
    }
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
