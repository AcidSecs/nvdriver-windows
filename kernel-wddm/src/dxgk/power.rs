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
use nv_win_core::rmapi::virtualization::Device;

/// `DISPLAY_ADAPTER_HW_ID`: the card itself, not one of its outputs.
const CARD: u32 = u32::MAX;
/// `PowerDeviceD0` and `PowerDeviceD3` of `DEVICE_POWER_STATE`.
const D0: u32 = 1;
const D3: u32 = 4;

#[derive(Default)]
pub struct Sleep {
    asleep: bool,
    /// The root of the context that moves memory for Windows.
    pub(super) paging: Option<ContextRoot>,
    /// How much video memory GSP-RM had for itself and for Windows.
    memory: u64,
    /// The part of BAR1 through which Windows reaches the video memory.
    aperture: Option<segments::HostAperture>,
    /// Of the manager of the channels, from `DxgkDdiStartDevice`.
    physical: crate::dma::physical::Callbacks,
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
pub(super) unsafe fn set(ptr: *mut WddmAdapterContext, uid: u32, state: u32) -> bool {
    match (uid, state) {
        (CARD, D3) => unsafe { fall_asleep(ptr) },
        (CARD, D0) => return unsafe { wake_up(ptr) },
        _ => {}
    }
    true
}

unsafe fn fall_asleep(ptr: *mut WddmAdapterContext) {
    let ctx = unsafe { &mut *ptr };
    let Some(gsp) = unsafe { ctx.gsp_session.as_ref() }.filter(|gsp| gsp.ready) else {
        return;
    };
    let began = crate::nt::qpc_us();
    ctx.sleep.asleep = true;
    ctx.sleep.memory = gsp.static_info.fb_length;
    ctx.sleep.aperture = ctx.bar1.host_aperture();
    if let Some(hw) = unsafe { ctx.hw_exec.as_mut() } {
        ctx.sleep.physical = core::mem::take(&mut hw.physical);
    }
    unsafe { ctx.start_guard.passed() };
    ctx.access.unbind();
    clear_active_adapter_ctx(ptr);
    let lost = unsafe { lose_channels(ctx) };
    let status = unsafe { stop_hardware(ptr) };
    // `Asleep`: channels of programs that are gone, time in us, whether everything could be freed.
    let took = crate::nt::qpc_us().saturating_sub(began);
    klog::record(b"Asleep", lost, took, status as u32 as u64, 0);
    unsafe { klog::flush_to_file() };
}

unsafe fn wake_up(ptr: *mut WddmAdapterContext) -> bool {
    let ctx = unsafe { &mut *ptr };
    if !core::mem::take(&mut ctx.sleep.asleep) {
        return true;
    }
    let began = crate::nt::qpc_us();
    let back = is_back(&ctx.bar0_map);
    // With it, but without GSP-RM, every job is lost instead of refused. An old one could not be freed and stays where it is.
    ctx.hw_exec = unsafe { HwExecManager::alloc_uninit() };
    let physical = core::mem::take(&mut ctx.sleep.physical);
    let mut ready = false;
    if let Some(hw) = unsafe { ctx.hw_exec.as_mut() } {
        hw.bar1 = &raw mut ctx.bar1;
        hw.bar1_mutex = &raw const ctx.bar1_mutex;
        hw.fb_cpu = (ctx.bar1_pa, ctx.bar1_size);
        hw.physical = physical;
        ready = back && unsafe { start_again(ctx) } && unsafe { open_paging(ptr) };
    }
    let worker = unsafe { start_hw_completion_poller(ctx) };
    if ready {
        unsafe { listen(ptr) };
    }
    ctx.access.bind();
    set_active_adapter_ctx(ptr);
    // `Awake`: whether the card answers, whether GSP-RM runs, time in us, status of the poller.
    let took = crate::nt::qpc_us().saturating_sub(began);
    klog::record(
        b"Awake",
        u64::from(back),
        u64::from(ready),
        took,
        worker as u32 as u64,
    );
    ready && worker >= 0
}

/// GSP-RM once more, on a card that Windows knows already.
#[inline(never)]
unsafe fn start_again(ctx: &mut WddmAdapterContext) -> bool {
    let (Some(identity), Some(boot)) = (ctx.adapter.identity, ctx.adapter.boot_probe) else {
        return false;
    };
    let platform = cpu_sample::platform();
    let device = Device::probe(boot, platform, &ctx.bar0_map, |offset| {
        ctx.pci_bus.as_ref()?.config_word(offset)
    });
    let (Ok(device), Some(gsp)) = (device, unsafe { ctx.gsp_session.as_mut() }) else {
        return false;
    };
    let board = boot_board(ctx, platform, device);
    let [bar0, bar1, bar2] = [0, 1, 2].map(|i| ctx.resources.memory(i));
    let started =
        unsafe { gsp.try_start_live(&mut ctx.bar0_map, identity, bar0, bar1, bar2, &board) };
    if let Err(status) = started {
        klog::record(b"GspFail", u64::from(status.0), 0, 0, 0);
        gsp.release_inactive();
        return false;
    }
    let same = gsp.static_info.fb_length == ctx.sleep.memory;
    if same {
        let _ = unsafe { learn_card(ctx, identity) };
    }
    if !same || ctx.bar1.host_aperture() != ctx.sleep.aperture {
        // Windows would write over memory of GSP-RM, or into nothing.
        ctx.bar1.stop(&mut ctx.bar0_map);
        unsafe { (*ctx.gsp_session).stop_live(&mut ctx.bar0_map) };
        return false;
    }
    true
}

/// A new channel for the context that moves memory for Windows. Without it programs would find other data than they had left,
/// so GSP-RM ends again when there is none.
unsafe fn open_paging(ptr: *mut WddmAdapterContext) -> bool {
    let Some(root) = (unsafe { (*ptr).sleep.paging }) else {
        return true;
    };
    let retired = {
        let _gsp = GspLockGuard::acquire(unsafe { &(*ptr).gsp_lock });
        let _exec = GspLockGuard::acquire(unsafe { &(*ptr).exec_lock });
        unsafe { open_context(ptr, &root) }
    };
    drop(retired);
    let ctx = unsafe { &mut *ptr };
    let open = unsafe { (*ctx.hw_exec).has_channel(root.context) };
    if !open {
        unsafe { (*ctx.gsp_session).stop_live(&mut ctx.bar0_map) };
    }
    open
}

/// Marks the contexts of programs that have a channel, and returns how many there are.
unsafe fn lose_channels(ctx: &mut WddmAdapterContext) -> u64 {
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return 0;
    };
    let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
    let mut lost = 0;
    for ch in hw.channels.iter() {
        if !ch.in_use || ch.context_handle == 0 {
            continue;
        }
        let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
        ctx.wddm_state.withdraw_context_root(ch.context_handle);
        if ch.node_ordinal != nv_win_core::wddm_state::PAGING_NODE {
            leave_unopened(&mut ctx.unopened, ContextRoot::lost(ch.context_handle));
            lost += 1;
        }
    }
    lost
}

/// Waits until the card answers and its own firmware has set it up.
#[inline(never)]
fn is_back(bar0: &MappedBar0) -> bool {
    let interval: i64 = -100_000; // 10 ms
    for _ in 0..600 {
        if nv_win_core::gpu::fsp::boot_complete(bar0) {
            return true;
        }
        unsafe { crate::nt::KeDelayExecutionThread(0, 0, &interval) };
    }
    false
}
