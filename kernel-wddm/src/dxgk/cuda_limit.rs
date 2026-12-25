//! What CUDA programs want about the clocks goes to GSP-RM, see [`nv_win_core::rmapi::cuda_limit`].

use super::*;
use nv_win_core::rmapi::cuda_limit::{self, Wishes};

/// Answers an escape that is about the limit. False: it is about something else, or does not come through a device, so that
/// nobody would notice the end of the program.
///
/// # Safety
/// `DxgkDdiEscape` at PASSIVE_LEVEL.
pub(super) unsafe fn answer(
    ctx: *mut WddmAdapterContext,
    escape: &DxgkArgEscape,
    packet: &mut [u8],
) -> bool {
    let Some(on) = cuda_limit::wish(packet) else {
        return false;
    };
    let Some(device) = (unsafe { escape.h_device.cast::<WddmDeviceWrapper>().as_ref() }) else {
        return false;
    };
    let status = unsafe {
        let _gsp = GspLockGuard::acquire(&(*ctx).gsp_lock);
        match (*ctx).cuda_limit.ask(&device.cuda_limit, on) {
            NvStatus::OK => tell(ctx),
            refused => refused,
        }
    };
    packet[0x40..0x44].copy_from_slice(&status.0.to_le_bytes());
    packet[0x2c..0x30].copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
    true
}

/// A device goes away, and `wishes` with it.
///
/// # Safety
/// PASSIVE_LEVEL. The caller owns `gsp_lock`.
pub(super) unsafe fn device_gone(ctx: *mut WddmAdapterContext, wishes: &Wishes) {
    unsafe {
        (*ctx).cuda_limit.device_gone(wishes);
        tell(ctx);
    }
}

/// GSP-RM has started again and knows nothing of the limit, but programs from before may still want it.
///
/// # Safety
/// PASSIVE_LEVEL, without `gsp_lock`.
pub(super) unsafe fn start_over(ctx: *mut WddmAdapterContext) {
    unsafe {
        let _gsp = GspLockGuard::acquire(&(*ctx).gsp_lock);
        (*ctx).cuda_limit.told(false);
        tell(ctx);
    }
}

/// # Safety
/// PASSIVE_LEVEL. The caller owns `gsp_lock`.
unsafe fn tell(ctx: *mut WddmAdapterContext) -> NvStatus {
    let ctx = unsafe { &mut *ctx };
    let Some(on) = ctx.cuda_limit.news() else {
        return NvStatus::OK;
    };
    let Some(gsp) = (unsafe { ctx.gsp_session.as_mut() }).filter(|gsp| gsp.ready) else {
        return NvStatus::OK;
    };
    let status = gsp
        .forward_rm_control_live(&mut ctx.bar0_map, cuda_limit::CMD, &mut [u8::from(on)])
        .unwrap_or_else(|e| e);
    if status == NvStatus::OK {
        ctx.cuda_limit.told(on);
    } else {
        klog::record(b"CudaLimit", u64::from(on), u64::from(status.0), 0, 0);
    }
    status
}
