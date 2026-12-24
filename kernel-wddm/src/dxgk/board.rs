//! What Windows is told about the board (`DxgkDdiQueryAdapterInfo` with GPUVERSION, NODEPERFDATA, ADAPTERPERFDATA and its
//! caps): the version of its BIOS, its clocks, its power and its fan. GSP-RM knows all of it.

use super::*;
use nv_win_core::gpu::board_info as info;
use nv_win_core::rmapi::board::{Board as Facts, QUESTIONS};
use nv_win_core::rmapi::{AdapterPerfData, NodePerfData};

/// All zeros is the start: nothing is known. The owner of `gsp_lock` writes it.
#[derive(Clone, Copy)]
pub(super) struct Board {
    pub(super) bios: [u8; 5],
    /// Graphics, memory and video.
    max_khz: [u32; 3],
    limit_mw: u32,
    pub(super) fan_max_rpm: u32,
    power_mw: u32,
    fan_rpm: u32,
    read_us: u64,
}

/// The power is a call of 96 KiB to GSP-RM. Once a second is what the programs that show it ask for.
const FRESH_US: u64 = 1_000_000;

/// One question with a buffer from the pool.
fn ask<T>(
    gsp: &mut GspRuntimeSession,
    bar: &mut MappedBar0,
    (cmd, size): (u32, usize),
    request: fn(&mut [u8]),
    decode: impl FnOnce(&[u8]) -> Option<T>,
) -> Option<T> {
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size, NVWIN_POOL_TAG) };
    if raw.is_null() {
        return None;
    }
    // ExAllocatePool2 zeroes the buffer.
    let p = unsafe { core::slice::from_raw_parts_mut(raw.cast::<u8>(), size) };
    request(p);
    let answer = match gsp.forward_rm_control_live(bar, cmd, p) {
        Ok(nv_win_abi::NvStatus::OK) => decode(p),
        _ => None,
    };
    unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
    answer
}

/// What stays the same until the next start. PASSIVE_LEVEL, StartDevice owns the session.
#[inline(never)]
pub(super) fn learn(
    board: &mut Board,
    facts: &mut Facts,
    gsp: &mut GspRuntimeSession,
    bar: &mut MappedBar0,
) {
    facts.forget();
    let mut answered = 0u64;
    for (i, question) in QUESTIONS.iter().enumerate() {
        let learn = |reply: &[u8]| {
            (question.learn)(facts, reply);
            Some(1u64 << i)
        };
        answered |= ask(
            gsp,
            bar,
            (question.cmd, question.bytes),
            question.ask,
            learn,
        )
        .unwrap_or(0);
    }
    let known = facts.settle();
    // Which questions have an answer (bit 31: enough of them), clusters, processors, KiB of memory.
    klog::record(
        b"BoardInf",
        answered | u64::from(known) << 31,
        u64::from(facts.clusters()),
        u64::from(facts.graphics(8)),
        u64::from(facts.memory_kib()),
    );
    board.max_khz = facts.clocks().highest;
    let bios = (info::CMD_BIOS_INFO, info::BIOS_INFO_SIZE);
    board.bios = ask(gsp, bar, bios, info::bios_request, info::bios_version).unwrap_or_default();
    let limit = (info::CMD_POWER_LIMIT, info::POWER_LIMIT_SIZE);
    board.limit_mw = ask(gsp, bar, limit, |p| p[0] = 1, info::power_limit_mw).unwrap_or(0);
    let fan = (info::CMD_FAN_INFO, info::FAN_INFO_SIZE);
    board.fan_max_rpm = ask(gsp, bar, fan, info::fan_info_request, info::fan_max_rpm).unwrap_or(0);
    // `Board`: BIOS revision, highest graphics and memory clock in kHz, power limit in mW.
    klog::record(
        b"Board",
        board.bios.iter().fold(0, |n, b| n << 8 | u64::from(*b)),
        u64::from(board.max_khz[0]),
        u64::from(board.max_khz[1]),
        u64::from(board.limit_mw),
    );
}

/// The name Windows shows for the BIOS, `None` when GSP-RM did not say.
pub(super) fn bios(ctx: &WddmAdapterContext) -> Option<[u8; 14]> {
    (ctx.board.bios != [0; 5]).then(|| info::format_bios(ctx.board.bios))
}

/// The clock of the engines behind `node`: those for video have their own.
///
/// # Safety
/// As `clocks_now`.
pub(super) unsafe fn node(ctx: *mut WddmAdapterContext, node: u32) -> NodePerfData {
    let domain = if nv_win_core::rmapi::video_node(node).is_some() {
        2
    } else {
        0
    };
    let now = unsafe { clocks_now(ctx) }.unwrap_or_default();
    NodePerfData {
        current_khz: now[domain],
        max_khz: unsafe { (*ctx).board.max_khz }[domain],
        ..Default::default()
    }
}

/// Memory clock, fan, power and temperature. Without the session, because somebody has it for long, the last answer.
///
/// # Safety
/// As `clocks_now`.
pub(super) unsafe fn adapter(ctx: *mut WddmAdapterContext) -> AdapterPerfData {
    const THERMAL_SIZE: usize = 0xcfc;
    let clocks = unsafe { clocks_now(ctx) }.unwrap_or_default();
    let ctx = unsafe { &mut *ctx };
    let mut temperature = 0;
    {
        let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
        if let Some(gsp) = unsafe { ctx.gsp_session.as_mut() } {
            let bar = &mut ctx.bar0_map;
            let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, THERMAL_SIZE, NVWIN_POOL_TAG) };
            if !raw.is_null() {
                let scratch = unsafe { core::slice::from_raw_parts_mut(raw.cast(), THERMAL_SIZE) };
                temperature = unsafe { gsp.query_live_temp_deci_c(bar, scratch) }.unwrap_or(0);
                unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
            }
            let now = crate::nt::qpc_us();
            if ctx.board.read_us == 0 || now.saturating_sub(ctx.board.read_us) >= FRESH_US {
                let power = (info::CMD_POWER_STATUS, info::POWER_STATUS_SIZE);
                let fan = (info::CMD_FAN_STATUS, info::FAN_STATUS_SIZE);
                ctx.board.power_mw =
                    ask(gsp, bar, power, info::power_status_request, info::power_mw).unwrap_or(0);
                ctx.board.fan_rpm =
                    ask(gsp, bar, fan, info::fan_status_request, info::fan_rpm).unwrap_or(0);
                ctx.board.read_us = now;
            }
        }
    }
    AdapterPerfData {
        memory_khz: clocks[1],
        memory_max_khz: ctx.board.max_khz[1],
        fan_rpm: ctx.board.fan_rpm,
        power_deci_pct: info::power_permille(ctx.board.power_mw, ctx.board.limit_mw),
        temp_deci_c: temperature,
    }
}
