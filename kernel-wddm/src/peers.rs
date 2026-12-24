//! The other images of this driver. To user mode all NVIDIA adapters belong to one driver: a client that is made on one
//! adapter is used on all of them, and nvidia-smi asks one adapter about the others. An image knows its own adapter only,
//! so it asks the images of the others, through their control devices.
//!
//! There is more than one image when cards need separate driver files (the one for GA10x keeps its state per image). With a single image nothing here changes
//! an answer.

use crate::admin;
use crate::dxgk::{DxgkArgEscape, GspLockGuard, WddmAdapterContext};
use crate::klog;
use crate::nt::{
    DeviceObject, ExAllocatePool2, ExFreePoolWithTag, FileObject, IoBuildDeviceIoControlRequest,
    IoGetDeviceObjectPointer, IoStatusBlock, IofCallDriver, KEvent, KeGetCurrentIrql,
    KeInitializeEvent, KeWaitForSingleObject, NtStatusRaw, ObfDereferenceObject,
    RtlInitUnicodeString, UnicodeString, NVWIN_POOL_TAG, POOL_FLAG_NON_PAGED,
};
use crate::pci::bus::inventory::{adapters_before, is_this_driver};
use crate::process_exit::current_process;
use core::ptr::{from_mut, null, null_mut, NonNull};
use core::sync::atomic::{AtomicU32, Ordering};
use nv_win_abi::NtStatus;
use nv_win_core::rmapi::{gpu_list, stock_answers, Caller, RmServer};

/// A question from one image to another. Sent as `IRP_MJ_INTERNAL_DEVICE_CONTROL`, which user mode cannot do.
pub const IOCTL_PEER: u32 = 0x08de_00f8;

const MAGIC: u32 = u32::from_le_bytes(*b"NVPR");
/// Eight words in front of the escape packet: magic, question, its two arguments, 1 when answered, `NTSTATUS`, two results.
const HEADER: usize = 0x20;

/// Which GPU is yours? Results: its RM id and its slot.
const WHO: u32 = 1;
/// Do you know this client?
const CLIENT: u32 = 2;
/// Run the packet if it is about an object of yours (client, object).
const RUN_OBJECT: u32 = 3;
/// Run the packet if it is about your GPU (its RM id); the client in it is valid.
const RUN_GPU: u32 = 4;

/// Most cards in one PC this looks at.
const MAX_GPUS: usize = 8;

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

fn set_word(b: &mut [u8], at: usize, v: u32) {
    if let Some(w) = b.get_mut(at..at + 4) {
        w.copy_from_slice(&v.to_le_bytes());
    }
}

/// Zeroed nonpaged memory.
struct Buffer {
    at: NonNull<u8>,
    len: usize,
}

impl Buffer {
    fn new(len: usize) -> Option<Self> {
        let p = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, len, NVWIN_POOL_TAG) };
        NonNull::new(p.cast()).map(|at| Self { at, len })
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.at.as_ptr(), self.len) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { ExFreePoolWithTag(self.at.as_ptr().cast(), NVWIN_POOL_TAG) };
    }
}

/// The control device of another image, open: that image stays loaded.
struct Peer {
    file: *mut FileObject,
    device: *mut DeviceObject,
}

impl Drop for Peer {
    fn drop(&mut self) {
        unsafe { ObfDereferenceObject(self.file.cast()) };
    }
}

struct Answer {
    status: NtStatusRaw,
    results: [u32; 2],
}

impl Peer {
    fn open(name: usize) -> Option<Self> {
        if name == admin::name_index() {
            return None;
        }
        let mut text = UnicodeString::empty();
        let (mut file, mut device) = (null_mut(), null_mut());
        let status = unsafe {
            RtlInitUnicodeString(&mut text, admin::NAMES[name].0.as_ptr());
            IoGetDeviceObjectPointer(&text, 0x80, &mut file, &mut device)
        };
        if status < 0 || file.is_null() || device.is_null() {
            return None;
        }
        let peer = Self { file, device };
        // NVIDIA's own driver has a control device of the same name.
        unsafe { is_this_driver((*device).driver_object) }.then_some(peer)
    }

    /// PASSIVE_LEVEL, and none of our locks held: the other image takes its own ones and may be asking us.
    fn ask(&self, question: u32, a: u32, b: u32, packet: &mut [u8]) -> Option<Answer> {
        let mut buf = Buffer::new(HEADER + packet.len())?;
        let bytes = buf.bytes();
        for (i, v) in [MAGIC, question, a, b].into_iter().enumerate() {
            set_word(bytes, i * 4, v);
        }
        bytes[HEADER..].copy_from_slice(packet);
        let at = bytes.as_mut_ptr().cast();
        let len = bytes.len() as u32;
        let mut event = KEvent::zeroed();
        let mut done = IoStatusBlock::default();
        let irp = unsafe {
            KeInitializeEvent(&mut event, 0, 0);
            IoBuildDeviceIoControlRequest(
                IOCTL_PEER,
                self.device,
                at,
                len,
                at,
                len,
                1,
                &mut event,
                &mut done,
            )
        };
        if irp.is_null() {
            return None;
        }
        let mut status = unsafe { IofCallDriver(self.device, irp) };
        if status == NtStatus::PENDING.raw() {
            unsafe { KeWaitForSingleObject(from_mut(&mut event).cast(), 0, 0, 0, null()) };
            status = done.status;
        }
        let bytes = buf.bytes();
        // `Peer`, the first 96: question << 32 | answered, arguments, both states, command of the packet.
        static LOGGED: AtomicU32 = AtomicU32::new(0);
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 96 {
            klog::record(
                b"Peer",
                u64::from(question) << 32 | u64::from(word(bytes, 0x10)),
                u64::from(a) << 32 | u64::from(b),
                u64::from(status as u32) << 32 | u64::from(word(bytes, 0x14)),
                u64::from(word(packet, 0x38)),
            );
        }
        if status < 0 || word(bytes, 0x10) != 1 {
            return None;
        }
        packet.copy_from_slice(&bytes[HEADER..]);
        Some(Answer {
            status: word(bytes, 0x14) as NtStatusRaw,
            results: [word(bytes, 0x18), word(bytes, 0x1c)],
        })
    }
}

fn peers() -> impl Iterator<Item = Peer> {
    (0..admin::NAMES.len()).filter_map(Peer::open)
}

/// The adapter's place in the user-mode table of all NVIDIA adapters.
unsafe fn slot(ctx: &WddmAdapterContext) -> u32 {
    unsafe { adapters_before(ctx.pci_snapshot.bus) }
}

/// The GPUs of all images in slot order: RM id and slot. The number of them.
unsafe fn all_gpus(ctx: &WddmAdapterContext, list: &mut [(u32, u32); MAX_GPUS]) -> usize {
    list[0] = (ctx.rm_server.gpu_id(), unsafe { slot(ctx) });
    let mut n = 1;
    for peer in peers() {
        if let Some(a) = peer.ask(WHO, 0, 0, &mut [])
            && n < MAX_GPUS
        {
            list[n] = (a.results[0], a.results[1]);
            n += 1;
        }
    }
    list[..n].sort_unstable_by_key(|g| g.1);
    n
}

/// The clients and objects of this image, under the lock of the escape path. PASSIVE_LEVEL.
fn with_server<R>(ctx: &mut WddmAdapterContext, ask: impl FnOnce(&mut RmServer) -> R) -> R {
    let _gsp = GspLockGuard::acquire(&ctx.gsp_lock);
    ask(&mut ctx.rm_server)
}

/// Makes a client of another image known here. It belongs to the process that asks, and goes when that one ends.
fn adopt(ctx: &mut WddmAdapterContext, client: u32, caller: Caller) {
    with_server(ctx, |s| s.with_caller(caller, |s| s.adopt_client(client)));
}

/// The process behind the question of another image. A virtual machine asks in a thread of Windows (process 4): its client
/// belongs to nobody here and goes when its place is needed.
fn asker() -> Caller {
    match current_process() {
        4 => Caller::NOBODY,
        pid => Caller::process(pid),
    }
}

/// Answers another image. `buf` is the system buffer of its request.
///
/// # Safety
/// PASSIVE_LEVEL. `ctx` is null or the started adapter of this image.
pub unsafe fn serve(ctx: *mut WddmAdapterContext, buf: &mut [u8]) -> NtStatus {
    let Some(ctx) = (unsafe { ctx.as_mut() }) else {
        return NtStatus::NO_SUCH_DEVICE;
    };
    if buf.len() < HEADER || word(buf, 0) != MAGIC {
        return NtStatus::INVALID_PARAMETER;
    }
    let (head, packet) = buf.split_at_mut(HEADER);
    let (a, b) = (word(head, 8), word(head, 12));
    let known = |ctx: &mut WddmAdapterContext| {
        with_server(ctx, |s| s.knows_client(a) && s.knows_object(a, b))
    };
    let mut status = NtStatus::SUCCESS.raw();
    let answered = match word(head, 4) {
        WHO => {
            set_word(head, 0x18, ctx.rm_server.gpu_id());
            set_word(head, 0x1c, unsafe { slot(ctx) });
            true
        }
        CLIENT => with_server(ctx, |s| s.knows_client(a)),
        RUN_OBJECT if known(ctx) => {
            status = unsafe { run(ctx, packet) };
            true
        }
        RUN_GPU if a == ctx.rm_server.gpu_id() => {
            if word(packet, 0x10) != stock_answers::GPU_KIND {
                adopt(ctx, word(packet, 0x30), asker());
            }
            status = unsafe { run(ctx, packet) };
            unsafe { after(ctx, packet) };
            true
        }
        _ => false,
    };
    set_word(head, 0x10, u32::from(answered));
    set_word(head, 0x14, status as u32);
    NtStatus::SUCCESS
}

unsafe fn run(ctx: &mut WddmAdapterContext, packet: &mut [u8]) -> NtStatusRaw {
    let escape = DxgkArgEscape {
        private_driver_data: packet.as_mut_ptr().cast(),
        private_driver_data_size: packet.len() as u32,
        ..unsafe { core::mem::zeroed() }
    };
    unsafe { crate::dxgk::run_escape(from_mut(ctx).cast(), &escape) }
}

const RM_FREE: u32 = 0x0500_000c;
const RM_CONTROL: u32 = 0x0500_0024;
/// The parameters follow the packet: client +30, object +34, command +38, size +3c, status +40, parameters +44.
const RM_CONTROL_INLINE: u32 = 0x0500_002b;
const PARAMS: usize = 0x44;

const GET_ATTACHED_IDS: u32 = 0x201;
const GET_ID_INFO: u32 = 0x202;
const GET_INIT_STATUS: u32 = 0x203;
const GET_ACTIVE_DEVICE_IDS: u32 = 0x204;
const GET_ID_INFO_V2: u32 = 0x205;
const GET_PROBED_IDS: u32 = 0x214;
const ATTACH_IDS: u32 = 0x215;
const DETACH_IDS: u32 = 0x216;
const GET_PCI_INFO: u32 = 0x21b;
const GET_UUID_FROM_GPU_ID: u32 = 0x275;
const GET_DRAIN_AND_RESET: u32 = 0x279;
const ASYNC_ATTACH_ID: u32 = 0x289;
const WAIT_ATTACH_ID: u32 = 0x290;

/// Before this image looks at an escape: what only the other images can answer is answered by them, and a client of theirs
/// becomes known here. `Some`: the packet is done.
///
/// # Safety
/// PASSIVE_LEVEL with none of our locks held.
pub unsafe fn before(
    ctx: &mut WddmAdapterContext,
    buf: &mut [u8],
    caller: Caller,
) -> Option<NtStatusRaw> {
    let escape = word(buf, 0x10);
    let client = word(buf, 0x30);
    if escape == stock_answers::GPU_KIND {
        // The first word is the GPU it is about.
        if client == ctx.rm_server.gpu_id() || unsafe { KeGetCurrentIrql() } != 0 {
            return None;
        }
        return peers().find_map(|p| p.ask(RUN_GPU, client, 0, buf).map(|a| a.status));
    }
    if word(buf, 0) != u32::from_le_bytes(*b"ADVN")
        || buf.len() < 0x40
        || escape >> 8 != 0x0500_0000 >> 8
        || (client == 0 && (escape != RM_CONTROL_INLINE || word(buf, 0x34) != 0))
    {
        return None;
    }
    if unsafe { KeGetCurrentIrql() } != 0 {
        return None;
    }
    let object = match escape {
        RM_CONTROL | RM_CONTROL_INLINE => word(buf, 0x34),
        RM_FREE => word(buf, 0x38),
        _ => client,
    };
    let (client_known, object_known) = with_server(ctx, |s| {
        (s.knows_client(client), s.knows_object(client, object))
    });
    // Client 0 is the driver's own one, which every image has.
    if !client_known && client != 0 {
        if !peers().any(|p| p.ask(CLIENT, client, 0, &mut []).is_some()) {
            return None;
        }
        adopt(ctx, client, caller);
    }
    if object != client && !object_known {
        return peers().find_map(|p| p.ask(RUN_OBJECT, client, object, buf).map(|a| a.status));
    }
    if escape == RM_FREE && object == client {
        // The client goes everywhere. Each image answers for itself.
        if let Some(mut copy) = Buffer::new(buf.len()) {
            for peer in peers() {
                copy.bytes().copy_from_slice(buf);
                let _ = peer.ask(RUN_OBJECT, client, client, copy.bytes());
            }
        }
        return None;
    }
    if escape != RM_CONTROL_INLINE || object != client || buf.len() < PARAMS + 4 {
        return None;
    }
    let own = ctx.rm_server.gpu_id();
    match word(buf, 0x38) {
        GET_ID_INFO | GET_ID_INFO_V2 | GET_INIT_STATUS | GET_PCI_INFO | GET_UUID_FROM_GPU_ID
        | GET_DRAIN_AND_RESET | ASYNC_ATTACH_ID | WAIT_ATTACH_ID => {
            let gpu = word(buf, PARAMS);
            if gpu == own {
                return None;
            }
            peers().find_map(|p| p.ask(RUN_GPU, gpu, 0, buf).map(|a| a.status))
        }
        ATTACH_IDS | DETACH_IDS if buf.len() >= PARAMS + 128 => {
            let mut list = [(0, 0); MAX_GPUS];
            let n = unsafe { all_gpus(ctx, &mut list) };
            let mut foreign = false;
            for i in 0..32 {
                let gpu = word(buf, PARAMS + i * 4);
                if gpu == u32::MAX {
                    break;
                }
                if !list[..n].iter().any(|g| g.0 == gpu) {
                    return None;
                }
                foreign |= gpu != own;
            }
            if !foreign {
                return None;
            }
            // Every GPU is attached from its start on. The word after the list names one that failed.
            set_word(buf, PARAMS + 128, u32::MAX);
            set_word(buf, 0x40, 0);
            set_word(buf, 0x2c, 1);
            Some(NtStatus::SUCCESS.raw())
        }
        _ => None,
    }
}

/// After this image answered an escape: lists of GPUs get those of the other images, and our own GPU its slot.
///
/// # Safety
/// As [`before`].
pub unsafe fn after(ctx: &mut WddmAdapterContext, buf: &mut [u8]) {
    if unsafe { KeGetCurrentIrql() } != 0 {
        return;
    }
    let write: Option<fn(&mut [u8], _)> = match (word(buf, 0x10), buf.len()) {
        (gpu_list::ID, size) if size == 0x30 + gpu_list::BYTES => Some(gpu_list::write),
        (gpu_list::LOGICAL_ID, size) if size == 0x30 + gpu_list::LOGICAL_BYTES => {
            Some(gpu_list::write_logical)
        }
        (gpu_list::GROUP_ID, size) if size == 0x30 + gpu_list::GROUP_BYTES => {
            Some(gpu_list::write_group)
        }
        (gpu_list::MEMBERS_ID, size) if size == 0x30 + gpu_list::MEMBERS_BYTES => {
            Some(gpu_list::write_members)
        }
        _ => None,
    };
    if let Some(write) = write {
        let mut list = [(0, 0); MAX_GPUS];
        let n = unsafe { all_gpus(ctx, &mut list) };
        write(&mut buf[0x30..], list[..n].iter().map(|g| g.0));
        return;
    }
    if word(buf, 0x10) != RM_CONTROL_INLINE
        || word(buf, 0x34) != word(buf, 0x30)
        || word(buf, 0x40) != 0
    {
        return;
    }
    let command = word(buf, 0x38);
    let Some(params) = buf.get_mut(PARAMS..) else {
        return;
    };
    match command {
        GET_ATTACHED_IDS | GET_PROBED_IDS => {
            let mut list = [(0, 0); MAX_GPUS];
            let n = unsafe { all_gpus(ctx, &mut list) };
            for (i, gpu) in list[..n].iter().enumerate() {
                set_word(params, i * 4, gpu.0);
            }
        }
        GET_ACTIVE_DEVICE_IDS => {
            let mut list = [(0, 0); MAX_GPUS];
            let n = unsafe { all_gpus(ctx, &mut list) };
            let mask = list[..n].iter().fold(0, |m, g| m | 1 << (g.1 & 31));
            set_word(params, 0, mask);
        }
        GET_ID_INFO | GET_ID_INFO_V2 if word(params, 0) == ctx.rm_server.gpu_id() => {
            // The device and the GPU instance are the slot.
            let slot = unsafe { slot(ctx) };
            set_word(params, 8, slot);
            set_word(
                params,
                if command == GET_ID_INFO { 0x20 } else { 0x18 },
                slot,
            );
        }
        _ => {}
    }
}

/// The list of adapters the control device gives (`IOCTL_NV_ADMIN_ENUM_ADAPTERS`): mode, count, 32 RM ids. Mode 2 asks
/// for cards without display driver, and there are none.
///
/// # Safety
/// As [`before`].
pub unsafe fn after_enumeration(ctx: &WddmAdapterContext, buf: &mut [u8]) {
    if buf.len() < 0x88 || word(buf, 0) == 2 || unsafe { KeGetCurrentIrql() } != 0 {
        return;
    }
    let mut list = [(0, 0); MAX_GPUS];
    let n = unsafe { all_gpus(ctx, &mut list) };
    set_word(buf, 4, n as u32);
    for (i, gpu) in list[..n].iter().enumerate() {
        set_word(buf, 8 + i * 4, gpu.0);
    }
}
