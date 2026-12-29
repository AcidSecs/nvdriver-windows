//! Allocations: what Windows is told about them, what NVIDIA's libraries read back, the kinds of their pages, and how much
//! video memory they take. The decisions are those of `nv_win_core::allocation`.

use super::*;
use core::sync::atomic::AtomicBool;
pub(super) use nv_win_core::allocation::kinds::Memory;
use nv_win_core::allocation::{
    self as model, describe::Description, kinds::PteKinds, pool::PoolPages, Private, PRIVATE_BYTES,
};
use nv_win_core::channels::next_ring::RingRequest;
use nv_win_core::present::Shape;

/// NonPagedPool record behind the `hAllocation` of `DxgkDdiCreateAllocation`.
#[repr(C)]
struct Allocation {
    magic: u32,
    /// The card may keep system memory of it in its L2 cache.
    l2: bool,
    kinds: PteKinds,
    pages: PoolPages,
    /// It counts as video memory in use.
    resident: AtomicBool,
    size: u64,
    /// It is the next ring of a hardware queue: its token. 0: it is none.
    ring: u32,
    /// The surface, if NVIDIA's libraries or Windows itself have said what it is.
    surface: Option<(Description, Shape)>,
}

const MAGIC: u32 = u32::from_le_bytes(*b"NvAl");

/// `DXGKARGCB_GETHANDLEDATA`: a `D3DKMT_HANDLE`, its type and flags.
#[repr(C)]
struct Ask {
    handle: u32,
    kind: u32,
    flags: u32,
}

/// `DXGKARGCB_RELEASE_HANDLE_DATA`.
#[repr(C)]
struct Release {
    cookie: Pvoid,
    kind: u32,
}

/// `DXGK_HANDLE_ALLOCATION`.
const ALLOCATION: u32 = 1;

/// `DxgkCbAcquireHandleData` and `DxgkCbReleaseHandleData`, at the end of `DXGKRNL_INTERFACE` since WDDM 2.1: they tell which
/// allocation a `D3DKMT_HANDLE` stands for.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct Handles {
    acquire: Option<unsafe extern "system" fn(*const Ask, *mut Pvoid) -> Pvoid>,
    release: Option<unsafe extern "system" fn(Release)>,
}

impl Handles {
    const AT: usize = 0x120;

    /// # Safety
    /// `interface` as `DxgkDdiStartDevice` gets it.
    pub(super) unsafe fn load(interface: *const DxgkInterface) -> Self {
        let (size, version) = unsafe { ((*interface).size, (*interface).version) };
        if version < 0x5010 || (size as usize) < Self::AT + size_of::<Self>() {
            return Self::default();
        }
        unsafe {
            interface
                .cast::<u8>()
                .add(Self::AT)
                .cast::<Self>()
                .read_unaligned()
        }
    }

    /// The `hAllocation` of `DxgkDdiCreateAllocation`, or null.
    unsafe fn allocation(&self, handle: u32) -> Pvoid {
        let (Some(acquire), Some(release)) = (self.acquire, self.release) else {
            return null();
        };
        let ask = Ask {
            handle,
            kind: ALLOCATION,
            flags: 0,
        };
        let mut cookie = null();
        let found = unsafe { acquire(&ask, &mut cookie) };
        if !found.is_null() {
            // Windows keeps the allocation as long as somebody has it open.
            unsafe {
                release(Release {
                    cookie,
                    kind: ALLOCATION,
                })
            };
        }
        found
    }
}

/// What an allocation asks for.
struct Wanted {
    size: u64,
    alignment: u64,
    kinds: PteKinds,
    /// A view for the processor, with its caches on, of memory that the program brings.
    host: bool,
    cached: bool,
    l2: bool,
    existing: bool,
    /// Selector bits: 1 video memory, 6ah system memory.
    read: u8,
    write: u8,
    preferred: u8,
    priority: u32,
    surface: Option<(Description, Shape)>,
}

/// The private data of NVIDIA's libraries. Anything else is not for `model`.
unsafe fn private<'a>(data: Pvoid, size: u32) -> Option<&'a mut Private> {
    (!data.is_null() && size as usize == PRIVATE_BYTES)
        .then(|| unsafe { &mut *data.cast::<Private>() })
}

unsafe fn wanted(info: &DxgkAllocationInfo, memory: &Memory) -> Wanted {
    let data = unsafe { private(info.p_private_driver_data, info.private_driver_data_size) };
    let mut wanted = Wanted {
        size: 0x1000,
        alignment: 0x1000,
        kinds: PteKinds::PLAIN,
        host: false,
        cached: false,
        l2: false,
        existing: false,
        read: 1,
        write: 1,
        preferred: 1,
        priority: 0x7800_0000, // D3DDDI_ALLOCATIONPRIORITY_NORMAL
        surface: None,
    };
    let Some(p) = data else {
        return wanted;
    };
    let word = |p: &Private, at: usize| u32::from_le_bytes(p[at..at + 4].try_into().unwrap());
    let error = match model::answer(p, memory) {
        Ok(d) => {
            let a = &d.input.access;
            return Wanted {
                size: d.pages.size,
                alignment: d.pages.alignment,
                kinds: d.kinds,
                host: a.host,
                cached: a.cached,
                // The answer has it at the place of B+1ec: 1 in bits 2 and 3 is yes, 2 is no.
                l2: word(p, 0x10a) & 0xc == 4,
                existing: a.existing,
                read: a.selectors.read,
                write: a.selectors.write,
                preferred: a.selectors.preferred,
                priority: d.input.priority,
                surface: Some((d.description, d.shape)),
            };
        }
        Err(e) => e,
    };
    // A request that the stock driver would refuse, or one that this driver does not understand yet: the biggest size in it,
    // and memory as its selectors say.
    let selectors = word(p, 0x72) as u8;
    let chunk = u64::from_le_bytes(p[0x116..0x11e].try_into().unwrap());
    let bytes = chunk.max(u64::from(word(p, 0x30).max(word(p, 0x112))));
    wanted.size = bytes.clamp(1, 1 << 46).next_multiple_of(0x1000);
    if selectors & 1 == 0 {
        (wanted.read, wanted.write, wanted.preferred) = (2, 2, 2);
        (wanted.host, wanted.cached) = (true, true);
        wanted.existing = p[0x13] & 1 != 0;
    }
    klog::record(
        b"AllocBad",
        error.0 as u32 as u64,
        u64::from_le_bytes(p[0x10..0x18].try_into().unwrap()),
        u64::from(word(p, 0x11e)) << 32 | u64::from(word(p, 0x20)),
        u64::from(selectors) << 56 | bytes,
    );
    wanted
}

/// Writes the memory, the pages and the access into what Windows reads.
fn publish(info: &mut DxgkAllocationInfo, w: &Wanted, cross_adapter: bool, rest: bool) {
    const APERTURE: u32 = 0b10;
    info.alignment = w.alignment as u32;
    info.size = w.size as usize;
    info.pitch_aligned_size = 0;
    info.hinted_bank = 0;
    info.eviction_segment_set = 0;
    info.physical_adapter_index = 0;
    info.allocation_priority = w.priority;
    // Segment 3 (`rest`) is the video memory past the BAR1 window, which the processor cannot reach.
    let (preferred, read, write, flags) = if cross_adapter {
        // System memory, 64 KiB alignment and size granularity.
        info.alignment = 0x1_0000;
        info.size = w.size.next_multiple_of(0x1_0000) as usize;
        (2, APERTURE, APERTURE, 0x0100_0005) // CrossAdapter (bit 24) | Cached | CpuVisible
    } else if w.read & 1 == 0 {
        // Segment 2 = coherent system memory aperture (VidMm makes it the implicit system memory segment 0 under
        // GpuMmuSupported). Cached | CpuVisible, and ExistingSysMem for memory that the program brings (`pSystemMem`).
        // Without CpuVisible Windows refuses `D3DKMTLock2` for it, which NVENC calls when it works for Direct3D.
        let flags = if w.existing { 0x15 } else { 0x05 };
        (2, APERTURE, APERTURE, flags)
    } else if w.host && !w.cached {
        // The program may ask for a view: the BAR1 window. Segment 2 as well: dxgkrnl fails D3DKMTLock2
        // (STATUS_INVALID_PARAMETER) on allocations that can only live in segment 1.
        let preferred = if w.preferred & 1 != 0 { 1 } else { 2 };
        (preferred, 0b11, 0b11, 0x1)
    } else {
        // No view. Windows refuses to share video memory that is CpuVisible.
        let local = if rest { 0b101 } else { 0b001 };
        let set = |selectors: u8| local | if selectors & 0x6a != 0 { APERTURE } else { 0 };
        let preferred = match (w.preferred & 1 != 0, rest) {
            (false, _) => 2,
            (true, true) => 3,
            (true, false) => 1,
        };
        (preferred, set(w.read), set(w.write), 0)
    };
    info.preferred_segment = preferred;
    info.supported_read_segment_set = read;
    info.supported_write_segment_set = write;
    info.flags = flags;
}

/// Calls `f` with what the hardware queues need, under `gsp_lock`. `None`: the card does not run. At PASSIVE_LEVEL.
fn with_queues<T>(
    ctx: &WddmAdapterContext,
    f: impl FnOnce(&mut HwExecManager, &mut GspRuntimeSession, &mut MappedBar0) -> T,
) -> Option<T> {
    let _owner = GspLockGuard::acquire(&ctx.gsp_lock);
    let ctx = (&raw const *ctx).cast_mut();
    // SAFETY: the owner of `gsp_lock` alone changes the queues and talks to GSP-RM, and the adapter outlives its allocations.
    unsafe {
        let (hw, gsp) = ((*ctx).hw_exec.as_mut()?, (*ctx).gsp_session.as_mut()?);
        Some(f(hw, gsp, &mut *(&raw mut (*ctx).bar0_map)))
    }
}

/// The token of the allocation when a hardware queue wants to go on in it, else 0. The program reads it from its private data.
///
/// # Safety
/// `info` as `dxgkrnl` gives it, at PASSIVE_LEVEL and without `gsp_lock`.
unsafe fn make_ring(ctx: &WddmAdapterContext, info: &DxgkAllocationInfo) -> u32 {
    // SAFETY: the pointer and the size are a pair of Windows.
    let data = unsafe { private(info.p_private_driver_data, info.private_driver_data_size) };
    let Some((p, request)) = data.and_then(|p| RingRequest::read(p).map(|r| (p, r))) else {
        return 0;
    };
    let process = crate::process_exit::current_process();
    let token = with_queues(ctx, |hw, gsp, bar0| {
        hw.make_ring(gsp, bar0, process, &request)
    });
    let token = token.unwrap_or(0);
    RingRequest::answer(p, token);
    token
}

/// The page tables of a program have `address` for the byte `offset` of an allocation now.
///
/// # Safety
/// As for [`page_kind`], at PASSIVE_LEVEL and without `gsp_lock`.
pub(super) unsafe fn mapped(ctx: &WddmAdapterContext, h: Pvoid, address: u64, offset: u64) {
    // SAFETY: `h` is null or an allocation that lives, as the caller promises.
    if let Some(ring) = unsafe { get(h) }.map(|a| a.ring).filter(|&r| r != 0) {
        let start = address.wrapping_sub(offset);
        with_queues(ctx, |hw, gsp, bar0| {
            hw.place_next_ring(gsp, bar0, ring, start)
        });
    }
}

/// `DxgkDdiCreateAllocation`.
///
/// # Safety
/// `arg` as `dxgkrnl` gives it, at PASSIVE_LEVEL.
pub(super) unsafe fn create(
    ctx: &WddmAdapterContext,
    arg: &mut DxgkArgCreateAllocation,
) -> Result<(), NtStatus> {
    static NUMBER: AtomicU32 = AtomicU32::new(1);
    let count = arg.num_allocations as usize;
    let infos = unsafe { core::slice::from_raw_parts_mut(arg.p_allocation_info, count) };
    for i in 0..count {
        let info = &mut infos[i];
        let w = unsafe { wanted(info, &ctx.surface_memory) };
        let raw = unsafe {
            ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Allocation>(), NVWIN_POOL_TAG)
        };
        if raw.is_null() {
            for info in &mut infos[..i] {
                unsafe { release(ctx, core::mem::replace(&mut info.h_allocation, null())) };
            }
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        }
        publish(info, &w, arg.flags & 0x04 != 0, ctx.segments.has_rest());
        // SAFETY: `info` is one of the list of Windows, and this call holds no lock.
        let ring = unsafe { make_ring(ctx, info) };
        unsafe {
            raw.cast::<Allocation>().write(Allocation {
                magic: MAGIC,
                l2: w.l2,
                kinds: w.kinds,
                pages: PoolPages::default(),
                resident: AtomicBool::new(false),
                size: info.size as u64,
                ring,
                surface: w.surface,
            });
        }
        info.h_allocation = raw;
        note(info, &w);
    }
    // Bit 0: the allocations make a resource, whose handle Windows wants to have.
    if arg.flags & 1 != 0 && arg.h_resource.is_null() {
        let number = NUMBER.fetch_add(1, Ordering::Relaxed) & 0xffff;
        arg.h_resource = (0x5245_0000usize | number as usize) as Pvoid;
    }
    Ok(())
}

fn null() -> Pvoid {
    core::ptr::null_mut()
}

/// `AllocI` (the first 256, and 128 of 16 MiB and more): library << 32 | selectors, page kinds << 32 | flags, size,
/// alignment << 32 | segments (preferred, read).
fn note(info: &DxgkAllocationInfo, w: &Wanted) {
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    static BIG: AtomicU32 = AtomicU32::new(0);
    if LOGGED.fetch_add(1, Ordering::Relaxed) < 256
        || (w.size >= 0x100_0000 && BIG.fetch_add(1, Ordering::Relaxed) < 128)
    {
        let library = if info.p_private_driver_data.is_null() || info.private_driver_data_size < 16
        {
            0
        } else {
            unsafe {
                info.p_private_driver_data
                    .cast::<u8>()
                    .add(0x0c)
                    .cast::<u32>()
                    .read_unaligned()
            }
        };
        let [a, b, c] = w.kinds.kinds.map(u64::from);
        klog::record(
            b"AllocI",
            u64::from(library) << 32
                | u64::from(w.read) << 16
                | u64::from(w.write) << 8
                | u64::from(w.preferred),
            (a << 16 | b << 8 | c | u64::from(w.kinds.pool) << 24) << 32 | u64::from(info.flags),
            w.size,
            w.alignment << 32
                | u64::from(info.preferred_segment) << 8
                | u64::from(info.supported_read_segment_set),
        );
    }
}

/// `DxgkDdiDestroyAllocation`, for one of them.
///
/// # Safety
/// `h` is null or comes from `create`, and is not used again.
pub(super) unsafe fn release(ctx: &WddmAdapterContext, h: Pvoid) {
    // SAFETY: `h` is null or an allocation that lives, as the caller promises.
    let Some(&Allocation { ring, .. }) = (unsafe { get(h) }) else {
        return;
    };
    if ring != 0 {
        with_queues(ctx, |hw, gsp, bar0| hw.drop_ring(gsp, bar0, ring));
    }
    unsafe {
        moved(&ctx.resident, h, 0, false);
        (*h.cast::<Allocation>()).magic = 0;
        ExFreePoolWithTag(h, NVWIN_POOL_TAG);
    }
}

unsafe fn get<'a>(h: Pvoid) -> Option<&'a Allocation> {
    if h.is_null() {
        return None;
    }
    Some(unsafe { &*h.cast::<Allocation>() }).filter(|a| a.magic == MAGIC)
}

/// `DxgkDdiOpenAllocation`. Its buffers, not those of the creation, are what the library gets back.
///
/// # Safety
/// `arg` as `dxgkrnl` gives it, at PASSIVE_LEVEL.
pub(super) unsafe fn open(handles: &Handles, memory: &Memory, arg: &DxgkArgOpenAllocation) {
    if arg.num_allocations == 0 || arg.p_open_allocation.is_null() {
        return;
    }
    let list = unsafe {
        core::slice::from_raw_parts_mut(arg.p_open_allocation, arg.num_allocations as usize)
    };
    for item in list {
        let found = unsafe { handles.allocation(item.h_allocation) };
        item.h_device_specific_allocation = if found.is_null() {
            (0x4F50_0000_0000usize | item.h_allocation as usize) as Pvoid
        } else {
            found
        };
        // Bit 0: the program that makes it. Whoever opens it later gets the answer that is there.
        if arg.flags & 1 == 0 {
            continue;
        }
        if let Some(p) =
            unsafe { private(item.p_private_driver_data, item.private_driver_data_size) }
        {
            if model::answer(p, memory).is_err() {
                publish_cuda_allocation(p, crate::hw_exec::is_ampere());
            }
            // SAFETY: `found` is null or an allocation that Windows is opening.
            if let Some(ring) = unsafe { get(found) }.map(|a| a.ring).filter(|&r| r != 0) {
                RingRequest::answer(p, ring);
            }
        }
    }
}

/// `DxgkDdiDescribeAllocation`. Windows asks before it takes a surface to another card or into a window.
///
/// # Safety
/// As `page_kind`.
pub(super) unsafe fn describe(arg: &mut DxgkArgDescribeAllocation) {
    let surface = unsafe { get(arg.h_allocation) }.and_then(|a| a.surface);
    let Some((d, _)) = surface else {
        (arg.width, arg.height, arg.format) = (1, 1, 21); // D3DDDIFMT_A8R8G8B8
        return;
    };
    (arg.width, arg.height, arg.format) = (d.width, d.height, d.format);
    (arg.multisample_method, arg.refresh_rate) = (d.multisample, d.refresh);
}

/// How the surface behind an `hDeviceSpecificAllocation` is in memory.
///
/// # Safety
/// As `page_kind`.
pub(super) unsafe fn shape(h: Pvoid) -> Option<Shape> {
    unsafe { get(h) }?.surface.map(|(_, shape)| shape)
}

/// `DxgkDdiGetStandardAllocationDriverData`: the private data of a surface that Windows itself makes.
///
/// # Safety
/// `arg` as `dxgkrnl` gives it, at PASSIVE_LEVEL.
pub(super) unsafe fn standard(arg: &mut DxgkArgGetStandardAllocationDriverData) -> NtStatus {
    use nv_win_core::allocation::standard;
    let Some(words) = standard::input_words(arg.kind) else {
        return NtStatus::INVALID_PARAMETER;
    };
    // Without a buffer it is only the question how big it has to be. There are no private data of a resource.
    arg.resource_size = 0;
    if arg.allocation_data.is_null() {
        arg.allocation_size = PRIVATE_BYTES as u32;
        return NtStatus::SUCCESS;
    }
    if (arg.allocation_size as usize) < PRIVATE_BYTES {
        arg.allocation_size = PRIVATE_BYTES as u32;
        return NtStatus::BUFFER_TOO_SMALL;
    }
    if arg.adapter != 0 || arg.request.is_null() {
        return NtStatus::INVALID_PARAMETER;
    }
    let p = unsafe { &mut *arg.allocation_data.cast::<Private>() };
    let request = unsafe { core::slice::from_raw_parts_mut(arg.request.cast::<u32>(), words) };
    standard::initialize(p);
    let status = standard::generate(p, arg.kind, request);
    klog::record(
        b"StdAlloc",
        u64::from(arg.kind) << 32 | u64::from(status.0 as u32),
        u64::from(request[0]) << 32 | u64::from(request[1]),
        u64::from(request[2]) << 32 | u64::from(request.get(3).copied().unwrap_or(0)),
        u64::from(request.get(5).copied().unwrap_or(0)),
    );
    status
}

/// The kind of pages of the allocation that a paging call is about: `pages` from [`PoolPages::of_entry`]. `windows`: it is a mapping
/// in which Windows moves memory, and not one of a program.
///
/// # Safety
/// `h` is null or an allocation that lives, as in the calls of VidMm.
pub(super) unsafe fn page_kind(
    h: Pvoid,
    windows: bool,
    pages: (usize, usize),
    protection: u64,
    local: bool,
) -> u8 {
    let Some(a) = (unsafe { get(h) }) else {
        return PteKinds::PLAIN.of_mapping(protection, local);
    };
    if windows {
        return a.kinds.for_windows(local);
    }
    a.kinds
        .of_pages(&a.pages, pages.0, pages.1, protection, local)
}

/// 621.47 1419a816b: whether the card may keep system memory of this allocation in its L2 cache. The library decides it, and
/// the mappings in which Windows moves memory never do.
///
/// # Safety
/// As for [`page_kind`].
pub(super) unsafe fn l2_cached(h: Pvoid, windows: bool) -> bool {
    !windows && unsafe { get(h) }.is_some_and(|a| a.l2)
}

/// VidMm brings an allocation into video memory or takes it away. Only the call for its first byte counts. `resident`: the bytes
/// in the video memory of the card.
///
/// # Safety
/// As `page_kind`.
pub(super) unsafe fn moved(resident: &AtomicU64, h: Pvoid, offset: u64, in_video_memory: bool) {
    let Some(a) = (unsafe { get(h) }) else {
        return;
    };
    if offset != 0 || a.resident.swap(in_video_memory, Ordering::AcqRel) == in_video_memory {
        return;
    }
    if in_video_memory {
        resident.fetch_add(a.size, Ordering::Relaxed);
    } else {
        resident.fetch_sub(a.size, Ordering::Relaxed);
    }
}
