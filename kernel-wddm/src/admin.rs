//! `\Device\NvAdminDevice` / `\DosDevices\NvAdminDevice` control device and
//! `DriverObject->MajorFunction` hook-and-chain IRP dispatcher.
//!
//! REA `[A]`: `621.47` `nvlddmkm.sys` (`0x1461f05bd..0x1461f0a15`, `0x141996c70`, `0x141997ed0`):
//! - Creates `\Device\NvAdminDevice` (`DeviceType = 0x90DE`) and `\DosDevices\NvAdminDevice`.
//! - Saves `dxgkrnl`'s 28 `MajorFunction` pointers after `DxgkInitialize` and installs a
//!   multiplexer that inspects `DeviceObject->DeviceType` (`+0x48`):
//!   - `0x90DE` -> handles `IRP_MJ_CREATE`, `IRP_MJ_CLOSE`, and `IRP_MJ_DEVICE_CONTROL(0x08DE0008)`.
//!   - All other devices -> chains directly to `dxgkrnl`'s saved `MajorFunction[mj]`.

use crate::dxgk::WddmAdapterContext;
use crate::klog::{self, IOCTL_NV_ADMIN_CLEAR_KLOG, IOCTL_NV_ADMIN_READ_KLOG};
use crate::nt::{
    copy_from_user, copy_to_user, DeviceObject, DriverDispatchFn, DriverObject, ExAllocatePool2,
    ExFreePoolWithTag, IoCreateDevice, IoCreateSymbolicLink, IoDeleteDevice, IoDeleteSymbolicLink,
    IofCompleteRequest, Irp, NtStatusRaw, RtlInitUnicodeString, UnicodeString,
    DO_DEVICE_INITIALIZING, IO_NO_INCREMENT, IRP_MJ_CLOSE, IRP_MJ_COUNT, IRP_MJ_CREATE,
    IRP_MJ_DEVICE_CONTROL, IRP_MJ_INTERNAL_DEVICE_CONTROL, NVWIN_POOL_TAG, POOL_FLAG_NON_PAGED,
};
use crate::process_exit;
use crate::sync::SpinLock;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use nv_win_abi::wddm::{
    esc_id, NvAdminIoctlHeader, NvlEscapeHeader, IOCTL_NV_ADMIN_ENUM_ADAPTERS,
    IOCTL_NV_ADMIN_ESCAPE, NVL_ESC_HEADER_BYTES, NVL_ESC_STATUS_SUCCESS,
};
use nv_win_abi::{NtStatus, NvStatus, RmControl, Wire};
use nv_win_core::gpu::MAX_CARDS;
use nv_win_core::rmapi::{rm_class, Caller, RmServer};

/// Verified `DeviceType` passed to `IoCreateDeviceSecure` in `nvlddmkm.sys` (`0x141996a55`).
pub const NV_ADMIN_DEVICE_TYPE: u32 = 0x90DE;
pub const FILE_DEVICE_SECURE_OPEN: u32 = 0x0000_0100;

/// The control device of a card. Each card has one, also when several of them share this driver file: like this, the cards
/// find each other in one way only (`peers.rs`).
struct Door {
    device: AtomicPtr<DeviceObject>,
    /// Answers while the card does not run.
    server: AtomicPtr<RmServer>,
    /// The card, while it runs.
    card: AtomicPtr<WddmAdapterContext>,
}

/// Door number `i` has name number `i` of [`NAMES`], and that is also the number of its card (`GpuAdapter::card`).
static DOORS: [Door; MAX_CARDS] = [const {
    Door {
        device: AtomicPtr::new(null_mut()),
        server: AtomicPtr::new(null_mut()),
        card: AtomicPtr::new(null_mut()),
    }
}; MAX_CARDS];

static ADMIN_DRIVER_OBJ: AtomicPtr<DriverObject> = AtomicPtr::new(null_mut());
/// Guards the servers of all doors.
static ADMIN_LOCK: SpinLock = SpinLock::uninit();
static SAVED_DXGK_MAJOR: [AtomicUsize; IRP_MJ_COUNT] =
    [const { AtomicUsize::new(0) }; IRP_MJ_COUNT];

/// The driver object of this image. Null before `hook_major_functions`.
pub fn driver_object() -> *mut DriverObject {
    ADMIN_DRIVER_OBJ.load(Ordering::Acquire)
}

/// The card has started: from now on it answers at its control device itself.
///
/// # Safety
/// `ctx` lives, and `card_stops` runs before it goes.
pub unsafe fn card_runs(ctx: *mut WddmAdapterContext) {
    process_exit::add_adapter(ctx);
    let door = &DOORS[usize::from(unsafe { (*ctx).adapter.card }) % MAX_CARDS];
    door.card.store(ctx, Ordering::Release);
}

/// The card stops (`StopDevice` and `RemoveDevice`).
pub fn card_stops(ctx: *mut WddmAdapterContext) {
    process_exit::remove_adapter(ctx);
    for door in &DOORS {
        let _ = door
            .card
            .compare_exchange(ctx, null_mut(), Ordering::AcqRel, Ordering::Acquire);
    }
}

/// `text` as a UTF-16 string that ends with a NUL.
pub(crate) const fn utf16z<const N: usize>(text: &[u8]) -> [u16; N] {
    let mut out = [0u16; N];
    let mut i = 0;
    while i < text.len() {
        out[i] = text[i] as u16;
        i += 1;
    }
    assert!(i < N);
    out
}

/// Names of the control devices and their links, in the order they are tried: another image of this driver may hold the first ones.
/// A device never has NVIDIA's name, see `neighbour.rs`.
pub(crate) static NAMES: [([u16; 28], [u16; 32]); MAX_CARDS] = [
    (
        utf16z(br"\Device\NvDriverAdmin0"),
        utf16z(br"\DosDevices\NvAdminDeviceDiag0"),
    ),
    (
        utf16z(br"\Device\NvDriverAdmin1"),
        utf16z(br"\DosDevices\NvAdminDeviceDiag"),
    ),
    (
        utf16z(br"\Device\NvDriverAdmin2"),
        utf16z(br"\DosDevices\NvAdminDeviceDiag2"),
    ),
    (
        utf16z(br"\Device\NvDriverAdmin3"),
        utf16z(br"\DosDevices\NvAdminDeviceDiag3"),
    ),
];

/// A question of another card, see `peers.rs`.
unsafe fn handle_peer(door: &Door, irp: *mut Irp) -> NtStatusRaw {
    let (stack, buf) = unsafe { ((*irp).current_stack_location, (*irp).system_buffer) };
    let (code, len) = unsafe {
        (
            (*stack).io_control_code,
            (*stack)
                .input_buffer_length
                .min((*stack).output_buffer_length) as usize,
        )
    };
    if code != crate::peers::IOCTL_PEER || buf.is_null() {
        return unsafe { complete_irp(irp, NtStatus::INVALID_DEVICE_REQUEST, 0) };
    }
    let status = unsafe {
        crate::peers::serve(
            door.card.load(Ordering::Acquire),
            core::slice::from_raw_parts_mut(buf.cast::<u8>(), len),
        )
    };
    let given = if status.is_success() { len } else { 0 };
    unsafe { complete_irp(irp, status, given) }
}

unsafe fn complete_irp(irp: *mut Irp, status: NtStatus, info: usize) -> NtStatusRaw {
    unsafe {
        (*irp).io_status.status = status.raw();
        (*irp).io_status.information = info;
        IofCompleteRequest(irp, IO_NO_INCREMENT);
    }
    status.raw()
}

/// Marshals `NVOS54_PARAMETERS` (`RM_CONTROL = 0x05000024`) over `\\.\NvAdminDevice` at
/// `PASSIVE_LEVEL`, safely copying user-mode `params` in/out via `MmCopyVirtualMemory` outside
/// any spinlock so `nvml.dll` / `nvidia-smi` controls execute without IRQL or SEH hazards.
#[inline(never)]
unsafe fn handle_admin_rm_control_nvos54(
    door: &Door,
    ctx_ptr: *mut WddmAdapterContext,
    buf: &mut [u8],
) -> Result<usize, NvStatus> {
    let prefix = NvAdminIoctlHeader::decode(&buf[..NvAdminIoctlHeader::SIZE])
        .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
    let esc_len = prefix.escape_size as usize;
    let total = NvAdminIoctlHeader::SIZE
        .checked_add(esc_len)
        .ok_or(NvStatus::INVALID_ARGUMENT)?;
    if esc_len < NVL_ESC_HEADER_BYTES + RmControl::SIZE || total > buf.len() {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let hdr = NvlEscapeHeader::decode(
        &buf[NvAdminIoctlHeader::SIZE..NvAdminIoctlHeader::SIZE + NVL_ESC_HEADER_BYTES],
    )
    .map_err(|_| NvStatus::INVALID_ARGUMENT)?;
    if !hdr.is_valid_signature() {
        return Err(NvStatus::INVALID_ARGUMENT);
    }
    let payload_off = NvAdminIoctlHeader::SIZE + NVL_ESC_HEADER_BYTES;
    let mut req = RmControl::decode(&buf[payload_off..payload_off + RmControl::SIZE])
        .map_err(|_| NvStatus::INVALID_ARGUMENT)?;

    let psize = req.params_size as usize;
    if psize > 130_000 {
        klog::record(
            b"AdmBig",
            u64::from(req.cmd),
            psize as u64,
            u64::from(req.h_object),
            0,
        );
        req.status = NvStatus::INVALID_ARGUMENT.0;
        let _ = req.encode(&mut buf[payload_off..payload_off + RmControl::SIZE]);
        buf[NvAdminIoctlHeader::SIZE + 0x2c..NvAdminIoctlHeader::SIZE + 0x30]
            .copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
        return Ok(total);
    }

    let bounce_raw = if psize > 0 && req.params != 0 {
        let p = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, psize, NVWIN_POOL_TAG) };
        if p.is_null() {
            req.status = NvStatus::INSUFFICIENT_RESOURCES.0;
            let _ = req.encode(&mut buf[payload_off..payload_off + RmControl::SIZE]);
            buf[NvAdminIoctlHeader::SIZE + 0x2c..NvAdminIoctlHeader::SIZE + 0x30]
                .copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
            return Ok(total);
        }
        let slice = unsafe { core::slice::from_raw_parts_mut(p.cast::<u8>(), psize) };
        if !unsafe { copy_from_user(req.params, slice) } {
            unsafe { ExFreePoolWithTag(p, NVWIN_POOL_TAG) };
            req.status = NvStatus::INVALID_ARGUMENT.0;
            let _ = req.encode(&mut buf[payload_off..payload_off + RmControl::SIZE]);
            buf[NvAdminIoctlHeader::SIZE + 0x2c..NvAdminIoctlHeader::SIZE + 0x30]
                .copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
            return Ok(total);
        }
        p
    } else {
        core::ptr::null_mut()
    };

    // Marshal pointer-bearing `NV2080_CTRL_CMD_BUS_GET_INFO` (`0x2080_1802`, 16B:
    // `+0x00 busInfoListSize`, `+0x08 NvP64 busInfoList`) into fixed 404-byte (`0x194` B)
    // `NV2080_CTRL_BUS_GET_INFO_V2_PARAMS` (`0x2080_1823`, max 50 entries) at PASSIVE_LEVEL.
    let mut bus_info_user_ptr: u64 = 0;
    let mut bus_info_count: usize = 0;
    let mut bus_v2_raw: *mut core::ffi::c_void = core::ptr::null_mut();
    let mut bus_v2_len: usize = 0;
    // Handle pointer-bearing `NV2080_CTRL_CMD_GR_GET_INFO` (`0x2080_1201`, 32B:
    // `+0x00 grInfoListSize`, `+0x08 NvP64 grInfoList`) at PASSIVE_LEVEL.
    if req.cmd == 0x2080_1201 && !bounce_raw.is_null() && psize >= 16 {
        let bslice = unsafe { core::slice::from_raw_parts(bounce_raw.cast::<u8>(), psize) };
        let cnt = u32::from_le_bytes(bslice[0x00..0x04].try_into().unwrap()) as usize;
        let ptr = u64::from_le_bytes(bslice[0x08..0x10].try_into().unwrap());
        let identity = if !ctx_ptr.is_null() {
            unsafe { (*ctx_ptr).adapter.identity }
        } else {
            None
        };
        let mut st_gr = NvStatus::INVALID_ARGUMENT;
        if cnt > 0 && cnt <= 64 && ptr != 0 {
            let bytes = cnt * 8;
            let ep = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, bytes, NVWIN_POOL_TAG) };
            if !ep.is_null() {
                let eslice = unsafe { core::slice::from_raw_parts_mut(ep.cast::<u8>(), bytes) };
                if unsafe { copy_from_user(ptr, eslice) } {
                    nv_win_core::rmapi::fill_gr_info_entries(identity, eslice);
                    if unsafe { copy_to_user(ptr, eslice) } {
                        st_gr = NvStatus::OK;
                    }
                }
                unsafe { ExFreePoolWithTag(ep, NVWIN_POOL_TAG) };
            }
        }
        unsafe { ExFreePoolWithTag(bounce_raw, NVWIN_POOL_TAG) };
        req.status = st_gr.0;
        let _ = req.encode(&mut buf[NVL_ESC_HEADER_BYTES..NVL_ESC_HEADER_BYTES + 0x20]);
        buf[0x2c..0x30].copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
        return Ok(hdr.size as usize);
    }
    if req.cmd == 0x2080_1802 && !bounce_raw.is_null() && psize >= 16 {
        let bslice = unsafe { core::slice::from_raw_parts(bounce_raw.cast::<u8>(), psize) };
        let cnt = u32::from_le_bytes(bslice[0x00..0x04].try_into().unwrap()) as usize;
        let ptr = u64::from_le_bytes(bslice[0x08..0x10].try_into().unwrap());
        if cnt > 0 && cnt <= 52 && ptr != 0 {
            // Verified in `621.01` `nvlddmkm.sys` (`0x14015eaf7`): `NV2080_CTRL_BUS_GET_INFO_V2_PARAMS`
            // is 0x1a4 = 420 bytes (4B listSize + 52 * 8B entries).
            const BUS_GET_INFO_V2_SIZE: usize = 4 + 52 * 8; // 420 bytes (0x1a4)
            let vp = unsafe {
                ExAllocatePool2(POOL_FLAG_NON_PAGED, BUS_GET_INFO_V2_SIZE, NVWIN_POOL_TAG)
            };
            if !vp.is_null() {
                let vslice = unsafe {
                    core::slice::from_raw_parts_mut(vp.cast::<u8>(), BUS_GET_INFO_V2_SIZE)
                };
                vslice.fill(0);
                vslice[0..4].copy_from_slice(&(cnt as u32).to_le_bytes());
                if unsafe { copy_from_user(ptr, &mut vslice[4..4 + cnt * 8]) } {
                    bus_info_user_ptr = ptr;
                    bus_info_count = cnt;
                    bus_v2_raw = vp;
                    bus_v2_len = BUS_GET_INFO_V2_SIZE;
                } else {
                    unsafe { ExFreePoolWithTag(vp, NVWIN_POOL_TAG) };
                }
            }
        }
    }

    let mut dummy = [0u8; 0];
    let params_slice: &mut [u8] = if !bounce_raw.is_null() {
        unsafe { core::slice::from_raw_parts_mut(bounce_raw.cast::<u8>(), psize) }
    } else {
        &mut dummy
    };

    let active_identity = if !ctx_ptr.is_null() {
        unsafe { (*ctx_ptr).adapter.identity }
    } else {
        None
    };

    let rm_st = if !ctx_ptr.is_null() {
        let ctx = unsafe { &mut *ctx_ptr };
        let identity = ctx.adapter.identity;
        // PASSIVE_LEVEL only: GSP RPCs must not run under `state_lock` (DISPATCH_LEVEL).
        let _gsp_guard = crate::dxgk::GspLockGuard::acquire(&ctx.gsp_lock);
        if !bus_v2_raw.is_null() {
            let vslice =
                unsafe { core::slice::from_raw_parts_mut(bus_v2_raw.cast::<u8>(), bus_v2_len) };
            let gsp_res = if !ctx.gsp_session.is_null() {
                let gsp = unsafe { &mut *ctx.gsp_session };
                if gsp.ready {
                    gsp.forward_rm_control_live(&mut ctx.bar0_map, 0x2080_1823, vslice)
                        .ok()
                } else {
                    None
                }
            } else {
                None
            };
            let s = gsp_res.unwrap_or_else(|| {
                ctx.rm_server.dispatch_control_params(
                    identity,
                    req.h_client,
                    req.h_object,
                    0x2080_1823,
                    vslice,
                )
            });
            if s == NvStatus::OK {
                nv_win_core::rmapi::controls::finish_bus_info(
                    identity,
                    vslice,
                    ctx.rm_server.gpu_id(),
                    ctx.rm_server.complete_link(crate::pci::link(&ctx.bar0_map)),
                );
            }
            s
        } else {
            // When live RTX 5090 GSP-RM is online, prefer live silicon GSP-RM for all flat
            // `NV0080`/`NV2080` telemetry & hardware controls while preserving CPU-local controls
            // (`0x2080_0406` timer correlation, `0x2080_0142` GPU ID, `0x2080_014a` RUSD probe)
            // and explicit `nvdriver` unlock controls (`0x0080_0289` virtualization mode).
            let keep_local_first = matches!(req.cmd, 0x2080_0406 | 0x0080_0289 | 0x2080_0142);
            let can_gsp = !keep_local_first
                && !ctx.gsp_session.is_null()
                && matches!(req.cmd >> 16, 0x0080 | 0x2080)
                && nv_win_core::gpu::gsp_pointer_controls::forwards_flat(
                    nv_win_core::gpu::gsp_rpc::GspAbiVersion::R620,
                    req.cmd,
                );
            if can_gsp {
                let gsp = unsafe { &mut *ctx.gsp_session };
                if gsp.ready {
                    match gsp.forward_rm_control_live(&mut ctx.bar0_map, req.cmd, params_slice) {
                        Ok(gsp_st) => {
                            if req.cmd == 0x2080_1823 && gsp_st == NvStatus::OK {
                                nv_win_core::rmapi::controls::finish_bus_info(
                                    identity,
                                    params_slice,
                                    ctx.rm_server.gpu_id(),
                                    ctx.rm_server.complete_link(crate::pci::link(&ctx.bar0_map)),
                                );
                            }
                            if req.cmd == 0x2080_1303 && gsp_st == NvStatus::OK {
                                let kib = (ctx.rm_server.vram_total_override() >> 10) as u32;
                                nv_win_core::rmapi::info_tables::finish_memory(params_slice, kib);
                            }
                            gsp_st
                        }
                        Err(_) => ctx.rm_server.dispatch_control_params(
                            identity,
                            req.h_client,
                            req.h_object,
                            req.cmd,
                            params_slice,
                        ),
                    }
                } else {
                    ctx.rm_server.dispatch_control_params(
                        identity,
                        req.h_client,
                        req.h_object,
                        req.cmd,
                        params_slice,
                    )
                }
            } else {
                ctx.rm_server.dispatch_control_params(
                    identity,
                    req.h_client,
                    req.h_object,
                    req.cmd,
                    params_slice,
                )
            }
        }
    } else {
        let srv_ptr = door.server.load(Ordering::Acquire);
        if srv_ptr.is_null() {
            NvStatus::INVALID_CLIENT
        } else {
            let srv = unsafe { &mut *srv_ptr };
            let _guard = unsafe { ADMIN_LOCK.lock_raise_to_dpc() };
            srv.dispatch_control_params(None, req.h_client, req.h_object, req.cmd, params_slice)
        }
    };

    if !bus_v2_raw.is_null() {
        if rm_st == NvStatus::OK && bus_info_user_ptr != 0 && bus_info_count > 0 {
            let vslice =
                unsafe { core::slice::from_raw_parts(bus_v2_raw.cast::<u8>(), bus_v2_len) };
            let copy_bytes = bus_info_count * 8;
            let _ = unsafe { copy_to_user(bus_info_user_ptr, &vslice[4..4 + copy_bytes]) };
        }
        unsafe { ExFreePoolWithTag(bus_v2_raw, NVWIN_POOL_TAG) };
    }

    if !bounce_raw.is_null() {
        if rm_st == NvStatus::OK {
            let slice = unsafe { core::slice::from_raw_parts(bounce_raw.cast::<u8>(), psize) };
            // Populate nested user-mode output string buffers for pointer-bearing NV0000 controls
            // at PASSIVE_LEVEL (safely via `MmCopyVirtualMemory`).
            if req.cmd == 0x0000_0101 && psize >= 0x20 {
                let p_drv = u64::from_le_bytes(slice[0x08..0x10].try_into().unwrap());
                let p_ver = u64::from_le_bytes(slice[0x10..0x18].try_into().unwrap());
                let p_tit = u64::from_le_bytes(slice[0x18..0x20].try_into().unwrap());
                if p_drv != 0 {
                    let _ = unsafe { copy_to_user(p_drv, b"621.47\0") };
                }
                if p_ver != 0 {
                    let _ = unsafe { copy_to_user(p_ver, b"r620_97-3\0") };
                }
                if p_tit != 0 {
                    let _ = unsafe { copy_to_user(p_tit, b"nvdriver-windows\0") };
                }
            } else if req.cmd == 0x0000_0202 && psize >= 0x28 {
                let p_name = u64::from_le_bytes(slice[0x10..0x18].try_into().unwrap());
                if p_name != 0 {
                    let name = nv_win_core::rmapi::controls::chip_name(active_identity);
                    // With the 0 at its end.
                    let used = name.iter().position(|&b| b == 0).map_or(0, |n| n + 1);
                    let _ = unsafe { copy_to_user(p_name, &name[..used]) };
                }
            } else if req.cmd == 0x2080_1002 && psize >= 16 {
                // NV2080_CTRL_CMD_CLK_GET_INFO: +0x00 flags, +0x04 listSize, +0x08 NvP64 list
                // Each NV2080_CTRL_CLK_INFO entry is 28 bytes (+0x04 domain, +0x08 actualFreq, +0x0c targetFreq).
                let cnt = u32::from_le_bytes(slice[0x04..0x08].try_into().unwrap()) as usize;
                let uptr = u64::from_le_bytes(slice[0x08..0x10].try_into().unwrap());
                let (gpc_khz, mclk_khz) = match active_identity.map(|id| id.arch_family) {
                    Some(nv_win_core::gpu::chip_arch::ArchFamily::Turing) => {
                        (1_815_000u32, 7_750_000u32)
                    }
                    Some(nv_win_core::gpu::chip_arch::ArchFamily::Ampere) => {
                        (1_700_000u32, 9_750_000u32)
                    }
                    Some(nv_win_core::gpu::chip_arch::ArchFamily::Ada) => {
                        (2_520_000u32, 10_501_000u32)
                    }
                    Some(nv_win_core::gpu::chip_arch::ArchFamily::Hopper) => {
                        (1_980_000u32, 2_619_000u32)
                    }
                    Some(nv_win_core::gpu::chip_arch::ArchFamily::Volta) => {
                        (1_530_000u32, 877_000u32)
                    }
                    _ => (2_407_000u32, 14_000_000u32),
                };
                if cnt > 0 && cnt <= 32 && uptr != 0 {
                    let mut entry = [0u8; 28];
                    for i in 0..cnt {
                        let ea = uptr.wrapping_add((i * 28) as u64);
                        if unsafe { copy_from_user(ea, &mut entry) } {
                            let dom = u32::from_le_bytes(entry[0x04..0x08].try_into().unwrap());
                            let freq_khz: u32 = match dom {
                                0x0000_0020 | 0x0000_0040 => mclk_khz,
                                0x0000_0001 | 0x0000_0080 | 0x0001_0000 => gpc_khz,
                                _ => 1_500_000,
                            };
                            entry[0x08..0x0c].copy_from_slice(&freq_khz.to_le_bytes());
                            entry[0x0c..0x10].copy_from_slice(&freq_khz.to_le_bytes());
                            let _ = unsafe { copy_to_user(ea, &entry) };
                        }
                    }
                }
            }
            let _ = unsafe { copy_to_user(req.params, slice) };
        }
        unsafe { ExFreePoolWithTag(bounce_raw, NVWIN_POOL_TAG) };
    }

    req.status = rm_st.0;
    let _ = req.encode(&mut buf[payload_off..payload_off + RmControl::SIZE]);
    buf[NvAdminIoctlHeader::SIZE + 0x2c..NvAdminIoctlHeader::SIZE + 0x30]
        .copy_from_slice(&NVL_ESC_STATUS_SUCCESS.to_le_bytes());
    Ok(total)
}

unsafe fn handle_admin_device_control(door: &Door, irp: *mut Irp) -> NtStatusRaw {
    let stack = unsafe { (*irp).current_stack_location };
    if stack.is_null() {
        return unsafe { complete_irp(irp, NtStatus::INVALID_PARAMETER, 0) };
    }
    let ioctl = unsafe { (*stack).io_control_code };
    let in_len = unsafe { (*stack).input_buffer_length } as usize;
    let out_len = unsafe { (*stack).output_buffer_length } as usize;
    // Enforce METHOD_BUFFERED (low 2 bits == 0) matching nvlddmkm.sys 0x141997f28.
    let supported_ioctl = ioctl == IOCTL_NV_ADMIN_ESCAPE
        || ioctl == IOCTL_NV_ADMIN_ENUM_ADAPTERS
        || ioctl == IOCTL_NV_ADMIN_READ_KLOG
        || ioctl == IOCTL_NV_ADMIN_CLEAR_KLOG;
    if (ioctl & 0x3) != 0 || !supported_ioctl {
        klog::record(b"AdmUn", u64::from(ioctl), in_len as u64, out_len as u64, 0);
        return unsafe { complete_irp(irp, NtStatus::INVALID_DEVICE_REQUEST, 0) };
    }

    let sys_buf = unsafe { (*irp).system_buffer };
    if ioctl == IOCTL_NV_ADMIN_CLEAR_KLOG {
        klog::clear();
        return unsafe { complete_irp(irp, NtStatus::SUCCESS, 0) };
    }
    if ioctl == IOCTL_NV_ADMIN_READ_KLOG {
        if sys_buf.is_null() || out_len == 0 {
            return unsafe { complete_irp(irp, NtStatus::INVALID_PARAMETER, 0) };
        }
        let out = unsafe { core::slice::from_raw_parts_mut(sys_buf.cast::<u8>(), out_len) };
        if let Some(ctx) = unsafe { door.card.load(Ordering::Acquire).as_ref() } {
            crate::dxgk::log_status_summary(ctx);
        }
        let written = klog::read_into(out);
        return unsafe { complete_irp(irp, NtStatus::SUCCESS, written) };
    }
    let buf_len = in_len.min(out_len);
    if sys_buf.is_null() || buf_len == 0 {
        klog::record(
            b"AdmBad",
            u64::from(ioctl),
            in_len as u64,
            out_len as u64,
            0,
        );
        return unsafe { complete_irp(irp, NtStatus::INVALID_PARAMETER, 0) };
    }

    let buf = unsafe { core::slice::from_raw_parts_mut(sys_buf.cast::<u8>(), buf_len) };
    let ctx_ptr = door.card.load(Ordering::Acquire);
    let (esc_id, esc_sub) = if ioctl == IOCTL_NV_ADMIN_ESCAPE && buf.len() >= 0x3c {
        // NvAdminIoctlHeader is 12 bytes (0x00..0x0c); NvlEscapeHeader starts at +0x0c:
        // +0x0c: sig, +0x10: ver, +0x14: size, +0x18: client_sig, +0x1c: escape_id, +0x3c: payload
        let eid = u32::from_le_bytes(buf[0x1c..0x20].try_into().unwrap());
        let sub = match eid {
            0x0500_002b | 0x0500_0024 if buf.len() >= 0x48 => {
                u32::from_le_bytes(buf[0x44..0x48].try_into().unwrap())
            }
            0x0500_0003 | 0x0500_0021 | 0x0500_002a if buf.len() >= 0x4c => {
                u32::from_le_bytes(buf[0x48..0x4c].try_into().unwrap())
            }
            _ => u32::from_le_bytes(buf[0x0c..0x10].try_into().unwrap()),
        };
        (eid, sub)
    } else {
        (0, 0)
    };
    if ioctl == IOCTL_NV_ADMIN_ESCAPE && !ctx_ptr.is_null() {
        let packet = &mut buf[NvAdminIoctlHeader::SIZE.min(buf_len)..];
        let caller = Caller::process(process_exit::current_process());
        if let Some(status) = unsafe { crate::peers::before(&mut *ctx_ptr, packet, caller) } {
            return unsafe { complete_irp(irp, NtStatus(status), buf_len) };
        }
    }
    let res = if ioctl == IOCTL_NV_ADMIN_ESCAPE && esc_id == esc_id::RM_CONTROL {
        unsafe { handle_admin_rm_control_nvos54(door, ctx_ptr, buf) }
    } else if !ctx_ptr.is_null() {
        let ctx = unsafe { &mut *ctx_ptr };
        let identity = ctx.adapter.identity;
        // PASSIVE_LEVEL only: GSP RPCs must not run under `state_lock` (DISPATCH_LEVEL).
        let _gsp_guard = crate::dxgk::GspLockGuard::acquire(&ctx.gsp_lock);
        if ioctl == IOCTL_NV_ADMIN_ENUM_ADAPTERS {
            ctx.rm_server.dispatch_admin_enum_adapters(buf)
        } else {
            ctx.rm_server
                .with_caller(Caller::process(process_exit::current_process()), |s| {
                    s.dispatch_admin_ioctl(identity, buf)
                })
        }
    } else {
        let srv_ptr = door.server.load(Ordering::Acquire);
        if srv_ptr.is_null() {
            return unsafe { complete_irp(irp, NtStatus::NO_SUCH_DEVICE, 0) };
        }
        let srv = unsafe { &mut *srv_ptr };
        let _guard = unsafe { ADMIN_LOCK.lock_raise_to_dpc() };
        if ioctl == IOCTL_NV_ADMIN_ENUM_ADAPTERS {
            srv.dispatch_admin_enum_adapters(buf)
        } else {
            srv.with_caller(Caller::process(process_exit::current_process()), |s| {
                s.dispatch_admin_ioctl(None, buf)
            })
        }
    };

    if ioctl == IOCTL_NV_ADMIN_ENUM_ADAPTERS && res.is_ok() && !ctx_ptr.is_null() {
        unsafe { crate::peers::after_enumeration(&*ctx_ptr, buf) };
    }

    // For pointer-based root client allocation (`0x05000003` / `0x05000021`), write the allocated
    // `h_client` into `*pAllocParms` back at PASSIVE_LEVEL so `nvml.dll` / `nvcuda64.dll` receive it.
    if res.is_ok()
        && ioctl == IOCTL_NV_ADMIN_ESCAPE
        && (esc_id == esc_id::RM_ALLOC_NVOS21 || esc_id == esc_id::RM_ALLOC_WITH_RIGHTS)
        && buf.len() >= 0x5c
    {
        let class_id = u32::from_le_bytes(buf[0x48..0x4c].try_into().unwrap());
        let h_new = u32::from_le_bytes(buf[0x44..0x48].try_into().unwrap());
        let p_alloc = u64::from_le_bytes(buf[0x4c..0x54].try_into().unwrap());
        if matches!(
            class_id,
            rm_class::NV01_ROOT | rm_class::NV01_ROOT_NON_PRIV | rm_class::NV01_ROOT_CLIENT
        ) && h_new != 0
            && p_alloc != 0
        {
            let _ = unsafe { copy_to_user(p_alloc, &h_new.to_le_bytes()) };
        }
    }

    if let Err(nv_err) = res {
        klog::record(
            b"AdmErr",
            u64::from(ioctl),
            u64::from(esc_id),
            u64::from(esc_sub),
            u64::from(nv_err.0),
        );
    }

    match res {
        Ok(written) => unsafe { complete_irp(irp, NtStatus::SUCCESS, written) },
        Err(nv_err) => unsafe { complete_irp(irp, NtStatus::from_nv_status(nv_err), 0) },
    }
}

/// Who has a control device open: file object and process.
static OPEN: [(AtomicUsize, AtomicU64); 32] =
    [const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 32];

fn note_open(file: usize, major: u8) {
    let (from, to) = if major == IRP_MJ_CREATE {
        (0, file)
    } else {
        (file, 0)
    };
    for (place, process) in &OPEN {
        if place
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            process.store(crate::process_exit::current_process(), Ordering::Release);
            return;
        }
    }
}

/// Writes the programs that have a control device open into the log (`AdmOpen`). Windows cannot unload this driver file before
/// they are gone, and until then the card does not start with it again (`STATUS_DRIVER_FAILED_PRIOR_UNLOAD`).
pub fn log_open() {
    for (place, process) in &OPEN {
        if place.load(Ordering::Acquire) != 0 {
            let process = process.load(Ordering::Acquire);
            klog::record(b"AdmOpen", process, 0, 0, 0);
        }
    }
}

/// Multiplexer matching `nvlddmkm.sys` `0x141996c70`: intercepts `0x90DE` (`NvAdminDevice`)
/// IRPs and forwards all WDDM device IRPs directly to `dxgkrnl`'s saved `MajorFunction[mj]`.
unsafe extern "system" fn nvwin_major_dispatch(
    device_object: *mut DeviceObject,
    irp: *mut Irp,
) -> NtStatusRaw {
    if device_object.is_null() || irp.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let stack = unsafe { (*irp).current_stack_location };
    if stack.is_null() {
        return unsafe { complete_irp(irp, NtStatus::INVALID_PARAMETER, 0) };
    }
    let mj = unsafe { (*stack).major_function } as usize;
    let dev_type = unsafe { (*device_object).device_type };

    if dev_type == NV_ADMIN_DEVICE_TYPE {
        let door = DOORS
            .iter()
            .find(|door| door.device.load(Ordering::Acquire) == device_object);
        return match (mj as u8, door) {
            (IRP_MJ_CREATE | IRP_MJ_CLOSE, _) => {
                note_open(unsafe { (*stack).file_object } as usize, mj as u8);
                unsafe { complete_irp(irp, NtStatus::SUCCESS, 0) }
            }
            (IRP_MJ_DEVICE_CONTROL, Some(door)) => unsafe {
                handle_admin_device_control(door, irp)
            },
            (IRP_MJ_INTERNAL_DEVICE_CONTROL, Some(door)) => unsafe { handle_peer(door, irp) },
            // The card of this device has gone, and somebody still has it open.
            (IRP_MJ_DEVICE_CONTROL | IRP_MJ_INTERNAL_DEVICE_CONTROL, None) => unsafe {
                complete_irp(irp, NtStatus::NO_SUCH_DEVICE, 0)
            },
            _ => unsafe { complete_irp(irp, NtStatus::INVALID_DEVICE_REQUEST, 0) },
        };
    }

    if mj < IRP_MJ_COUNT {
        let saved = SAVED_DXGK_MAJOR[mj].load(Ordering::Acquire);
        if saved != 0 {
            let orig: DriverDispatchFn = unsafe { core::mem::transmute(saved) };
            return unsafe { orig(device_object, irp) };
        }
    }
    unsafe { complete_irp(irp, NtStatus::INVALID_DEVICE_REQUEST, 0) }
}

/// Hooks `DriverObject->MajorFunction` after `DxgkInitialize` (matching `0x1461f05bd..0x1461f0a15`)
/// and saves `driver_object` so `\Device\NvAdminDevice` can be created in `DxgkDdiAddDevice` and
/// deleted in `DxgkDdiRemoveDevice` for clean zero-reboot driver unloads.
pub unsafe fn hook_major_functions(driver_object: *mut DriverObject) -> NtStatus {
    if driver_object.is_null() {
        return NtStatus::INVALID_PARAMETER;
    }
    unsafe { ADMIN_LOCK.init() };
    ADMIN_DRIVER_OBJ.store(driver_object, Ordering::Release);

    // Save dxgkrnl's MajorFunction pointers and install our DeviceType multiplexer.
    let major_table = unsafe { &mut (*driver_object).major_function };
    for (i, slot) in major_table.iter_mut().enumerate() {
        let orig = slot.map_or(0usize, |f| f as usize);
        SAVED_DXGK_MAJOR[i].store(orig, Ordering::Release);
        *slot = Some(nvwin_major_dispatch);
    }
    NtStatus::SUCCESS
}

/// Makes the control device of a new card, with the next free one of [`NAMES`], and an [`RmServer`] that answers there until
/// the card runs. The number of the name is the number of the card.
///
/// # Safety
/// PASSIVE_LEVEL, and `close_door` has to run when the card goes.
pub unsafe fn open_door() -> Result<u8, NtStatus> {
    let listening = unsafe { process_exit::register() };
    if !listening.is_success() {
        klog::record(b"ProcExit", u64::from(listening.raw() as u32), 0, 0, 0);
    }
    let driver_object = driver_object();
    if driver_object.is_null() {
        return Err(NtStatus::INVALID_PARAMETER);
    }

    let srv_raw =
        unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<RmServer>(), NVWIN_POOL_TAG) };
    if srv_raw.is_null() {
        return Err(NtStatus::INSUFFICIENT_RESOURCES);
    }
    let srv_ptr = srv_raw.cast::<RmServer>();
    unsafe {
        core::ptr::write_bytes(srv_ptr, 0, 1);
        (*srv_ptr).init_zeroed();
    }

    let mut dev_name = UnicodeString::empty();
    let mut link_name = UnicodeString::empty();
    let mut dev_obj: *mut DeviceObject = null_mut();
    let mut st = NtStatus::UNSUCCESSFUL.raw();
    let mut name = 0;
    while name < NAMES.len() {
        dev_obj = null_mut();
        st = unsafe {
            RtlInitUnicodeString(&mut dev_name, NAMES[name].0.as_ptr());
            RtlInitUnicodeString(&mut link_name, NAMES[name].1.as_ptr());
            IoCreateDevice(
                driver_object,
                0,
                &dev_name,
                NV_ADMIN_DEVICE_TYPE,
                FILE_DEVICE_SECURE_OPEN,
                0,
                &mut dev_obj,
            )
        };
        if st >= 0 && !dev_obj.is_null() {
            break;
        }
        name += 1;
    }
    if name == NAMES.len() {
        unsafe { ExFreePoolWithTag(srv_raw, NVWIN_POOL_TAG) };
        return Err(NtStatus(st));
    }

    let link_st = unsafe { IoCreateSymbolicLink(&link_name, &dev_name) };
    if link_st < 0 {
        unsafe {
            IoDeleteDevice(dev_obj);
            ExFreePoolWithTag(srv_raw, NVWIN_POOL_TAG);
        }
        return Err(NtStatus(link_st));
    }
    unsafe { crate::neighbour::enter(name) };

    let door = &DOORS[name];
    door.server.store(srv_ptr, Ordering::Release);
    door.device.store(dev_obj, Ordering::Release);
    // Devices created outside `DriverEntry` (inside `DxgkDdiAddDevice`) MUST clear
    // `DO_DEVICE_INITIALIZING` (`0x80`) or `CreateFileW(\\.\NvAdminDevice)` fails with
    // `STATUS_NO_SUCH_DEVICE` (`ERROR_NO_SUCH_DEVICE = 433`).
    unsafe {
        (*dev_obj).flags &= !DO_DEVICE_INITIALIZING;
    }
    Ok(name as u8)
}

/// Frees the clients that process `pid` has left in the servers used while a card does not run.
pub(crate) fn release_process_clients(pid: u64) {
    // A server is freed under this lock.
    let _guard = unsafe { ADMIN_LOCK.lock_raise_to_dpc() };
    for door in &DOORS {
        if let Some(srv) = unsafe { door.server.load(Ordering::Acquire).as_mut() } {
            srv.release_process_clients(pid);
        }
    }
}

/// Takes the control device of card number `card` away, its link and its server. With the last one the driver stops listening
/// to Windows, which then can unload the `.sys` cleanly without reboot.
///
/// # Safety
/// PASSIVE_LEVEL, with none of our locks held. The card has stopped.
pub unsafe fn close_door(card: u8) {
    let place = usize::from(card) % MAX_CARDS;
    let other =
        (0..MAX_CARDS).find(|&i| i != place && !DOORS[i].device.load(Ordering::Acquire).is_null());
    if other.is_none() {
        unsafe { process_exit::unregister() };
    }
    // Another card of this file takes over the link with NVIDIA's name.
    if unsafe { crate::neighbour::leave(place) } {
        if let Some(other) = other {
            unsafe { crate::neighbour::enter(other) };
        }
    }
    let door = &DOORS[place];
    let dev_obj = door.device.swap(null_mut(), Ordering::AcqRel);
    if !dev_obj.is_null() {
        let mut link_name = UnicodeString::empty();
        unsafe {
            RtlInitUnicodeString(&mut link_name, NAMES[place].1.as_ptr());
            IoDeleteSymbolicLink(&link_name);
            IoDeleteDevice(dev_obj);
        }
    }
    let srv_ptr = {
        let _guard = unsafe { ADMIN_LOCK.lock_raise_to_dpc() };
        door.server.swap(null_mut(), Ordering::AcqRel)
    };
    if !srv_ptr.is_null() {
        unsafe { ExFreePoolWithTag(srv_ptr.cast(), NVWIN_POOL_TAG) };
    }
}

/// Before the image unloads: whatever is still there goes.
///
/// # Safety
/// As [`close_door`].
pub unsafe fn close_all_doors() {
    for (card, door) in DOORS.iter().enumerate() {
        if !door.device.load(Ordering::Acquire).is_null() {
            unsafe { close_door(card as u8) };
        }
    }
    unsafe { process_exit::unregister() };
}
