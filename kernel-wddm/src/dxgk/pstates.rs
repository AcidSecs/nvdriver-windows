//! The clocks of every P-state for `NvAPI_GPU_GetPstates20` and `NvAPI_GPU_GetPstatesInfoEx`, see [`pstates`].

use super::*;
use nv_win_core::rmapi::pstates;

/// The controls of [`pstates`]. False: something else is asked.
///
/// # Safety
/// `DxgkDdiEscape` at PASSIVE_LEVEL, in the process whose memory has the lists.
pub(super) unsafe fn answer(ctx: &mut WddmAdapterContext, packet: &mut [u8]) -> bool {
    const PARAMS: usize = 0x44;
    let word = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap());
    if packet.len() <= PARAMS || word(0x10) != 0x0500_002b {
        return false;
    }
    let cmd = word(0x38);
    if !pstates::known(cmd, packet.len() - PARAMS) {
        return false;
    }
    // Too long for the stack. `ExAllocatePool2` fills it with zeros.
    const BYTES: usize = pstates::RANGES_BYTES;
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, BYTES, NVWIN_POOL_TAG) };
    if raw.is_null() {
        return false;
    }
    let ranges = unsafe { core::slice::from_raw_parts_mut(raw.cast::<u8>(), BYTES) };
    let status = if unsafe { ask(ctx, ranges) } {
        unsafe { fill(cmd, &mut packet[PARAMS..], ranges) }
    } else {
        NvStatus::NOT_SUPPORTED
    };
    unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
    packet[0x40..0x44].copy_from_slice(&status.0.to_le_bytes());
    packet[0x2c..0x30].copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
    true
}

/// What GSP-RM knows about the P-states.
#[inline(never)]
unsafe fn ask(ctx: &mut WddmAdapterContext, ranges: &mut [u8]) -> bool {
    let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
    let session = unsafe { ctx.gsp_session.as_mut() }.filter(|session| session.ready);
    session.is_some_and(|session| {
        let answer = session.forward_rm_control_live(&mut ctx.bar0_map, pstates::RANGES, ranges);
        answer == Ok(NvStatus::OK)
    })
}

/// Writes the answer into the parameters and into the lists of the program.
#[inline(never)]
unsafe fn fill(cmd: u32, params: &mut [u8], ranges: &[u8]) -> NvStatus {
    if cmd == pstates::INFO {
        return pstates::info(params, ranges);
    }
    let one = cmd == pstates::STATE_CLOCKS;
    let lists = if one {
        2
    } else {
        pstates::asked(params).map_or(0, |(states, _)| states)
    };
    if lists == 0 {
        return NvStatus::INVALID_ARGUMENT;
    }
    for n in 0..lists {
        let list = if one {
            pstates::state_list(params, n)
        } else {
            pstates::list(params, n)
        };
        let Some(list) = list else {
            return NvStatus::INVALID_ARGUMENT;
        };
        let mut clocks = [0u8; pstates::MOST];
        let clocks = &mut clocks[..list.bytes];
        let mut status = pointer_status(unsafe { copy_from_user(list.address, clocks) });
        if status == NvStatus::OK {
            status = if one {
                pstates::state_clocks(params, n, clocks, ranges)
            } else {
                pstates::clocks(params, n, clocks, ranges)
            };
        }
        if status == NvStatus::OK {
            status = pointer_status(unsafe { copy_to_user(list.address, clocks) });
        }
        if status != NvStatus::OK {
            return status;
        }
    }
    NvStatus::OK
}
