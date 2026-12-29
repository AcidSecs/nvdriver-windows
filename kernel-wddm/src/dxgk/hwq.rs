//! Hardware-accelerated GPU scheduling: the queues of programs are channels of the card, and Windows does not hand over their jobs
//! one by one. See `nv_win_core::channels::hw_queue` and [`crate::hw_exec::queues`].
//!
//! Only on cards that are [`wanted`], and when Windows has the feature on. Otherwise no node takes hardware queues, and nothing calls
//! what is below. A sleep keeps the channels. When the card has to start anew after one, a queue refuses its jobs: it gets no new
//! channel.

use super::*;
use crate::hw_exec::queues::{KernelJob, LostJob, Moves, Progress, QueueName, QueuePlace};
use core::ptr::null_mut;
use nv_win_core::channels::hw_queue::{self, Job, QueueAnswer, QueueRequest};
use nv_win_core::rmapi::hw_nodes;

/// Whether the 3D node takes hardware queues when Windows has the feature on. Ampere and Ada have the same code but were not tried.
pub(super) fn wanted(family: ArchFamily) -> bool {
    family == ArchFamily::Turing
}

/// `DXGK_CREATECONTEXTFLAGS.HwQueueSupported`.
pub(super) const CONTEXT_TAKES_QUEUES: u32 = 0x10;
/// `DXGK_INTERRUPT_HWQUEUE_PROGRESS`: some queue of a node has got further. Windows looks at the progress fences itself.
const INTERRUPT_PROGRESS: u32 = 11;

/// `DXGKARG_CREATEHWQUEUE`.
#[repr(C)]
pub struct DxgkArgCreateHwQueue {
    pub queue: Pvoid,
    pub flags: u32,
    pub private_data_size: u32,
    pub private_data: Pvoid,
    pub progress_fence: u32,
    pub progress_fence_cpu: *const u64,
    pub progress_fence_gpu: u64,
}

/// `DXGKARG_SUBMITCOMMANDTOHWQUEUE`.
#[repr(C)]
pub struct DxgkArgSubmitCommandToHwQueue {
    pub queue: Pvoid,
    pub progress_fence_id: u64,
    pub commands: u64,
    pub commands_size: u32,
    pub private_data_size: u32,
    pub private_data: Pvoid,
    pub flags: u32,
    pub progress_fence_gpu: u64,
    pub progress_fence_cpu: *const u64,
}

const _: () = {
    assert!(offset_of!(DxgkArgCreateHwQueue, private_data) == 0x10);
    assert!(offset_of!(DxgkArgCreateHwQueue, progress_fence_cpu) == 0x20);
    assert!(size_of::<DxgkArgCreateHwQueue>() == 0x30);
    assert!(offset_of!(DxgkArgSubmitCommandToHwQueue, private_data_size) == 0x1c);
    assert!(offset_of!(DxgkArgSubmitCommandToHwQueue, flags) == 0x28);
    assert!(size_of::<DxgkArgSubmitCommandToHwQueue>() == 0x40);
};

/// `DXGKARGCB_NOTIFY_INTERRUPT_DATA.HwQueuePageFaulted`: also for errors that are no page fault.
#[repr(C)]
struct DxgkHwQueuePageFaulted {
    interrupt_type: u32,
    _pad: u32,
    fence: u64,
    address: u64,
    primitive: u64,
    /// `DXGKARG_CREATEHWQUEUE.hHwQueue` as Windows gave it.
    queue: usize,
    node: u32,
    engine: u32,
    stage: u32,
    bind_table_entry: u32,
    /// None: `fence` and `queue` are right, and the engine needs no reset, as GSP-RM has taken the channel off it.
    flags: u32,
    page_table_level: u32,
    /// Bit 0: the rest is a number of the driver.
    error: u32,
    _tail: [u32; 3],
}

const _: () = {
    assert!(offset_of!(DxgkHwQueuePageFaulted, queue) == 0x20);
    assert!(offset_of!(DxgkHwQueuePageFaulted, flags) == 0x38);
    assert!(size_of::<DxgkHwQueuePageFaulted>() == size_of::<DxgkArgCbNotifyInterruptData>());
};

impl DxgkHwQueuePageFaulted {
    const TYPE: u32 = 12;

    fn new(job: &LostJob) -> Self {
        Self {
            interrupt_type: Self::TYPE,
            _pad: 0,
            fence: job.fence,
            address: 0,
            primitive: u64::MAX,
            queue: job.queue,
            node: job.node,
            engine: 0,
            stage: 0,
            bind_table_entry: u32::MAX,
            flags: 0,
            page_table_level: 0,
            error: job.code << 1 | 1,
            _tail: [0; 3],
        }
    }
}

/// Handed to Windows as `hHwQueue`.
pub(super) struct Queue {
    adapter: *mut WddmAdapterContext,
    context: *mut WddmContextWrapper,
    name: QueueName,
    /// What Windows calls it.
    os: usize,
    /// `None`: Windows made it for itself.
    request: Option<QueueRequest>,
    /// Its channel, once the context has page tables. Changes under `gsp_lock`, and never while Windows submits to it.
    place: Option<QueuePlace>,
}

/// The queues of a context. No more of them have a channel in its group.
pub(super) type Queues = [*mut Queue; crate::hw_exec::queues::MOST];

/// Asks Windows whether hardware scheduling is on (`DxgkCbIsFeatureEnabled`, feature 0). Windows 11 refuses the adapter when a node
/// takes hardware queues without this question.
///
/// # Safety
/// `interface` as `DxgkDdiStartDevice` gets it, at PASSIVE_LEVEL.
pub(super) unsafe fn is_enabled(interface: *const DxgkInterface) -> bool {
    /// `DXGKARGCB_ISFEATUREENABLED`.
    #[repr(C)]
    struct Args {
        device: Handle,
        feature: u32,
        enabled: u8,
    }
    type Ask = unsafe extern "system" fn(*mut Args) -> NtStatusRaw;
    const AT: usize = 0x1d0;
    let size = unsafe { (*interface).size } as usize;
    if size < AT + size_of::<Ask>() {
        return false;
    }
    let ask = unsafe {
        interface
            .cast::<u8>()
            .add(AT)
            .cast::<Option<Ask>>()
            .read_unaligned()
    };
    let Some(ask) = ask else { return false };
    let mut args = Args {
        device: unsafe { (*interface).device_handle },
        feature: 0,
        enabled: 0,
    };
    let status = unsafe { ask(&raw mut args) };
    klog::record(
        b"HwSched",
        u64::from(status as u32),
        u64::from(args.enabled),
        0,
        0,
    );
    status == NtStatus::SUCCESS.raw() && args.enabled != 0
}

/// Tells Windows about the hardware queues of a node, at DIRQL. False: not now.
///
/// Not while the engine stands after a reset: Windows stops with bug check 0x119 (first parameter 10h) for that.
///
/// # Safety
/// `ctx` is a started adapter. Other code may hold references to it, so only the two fields are looked at. `data` is what
/// Windows expects for its type.
unsafe fn tell(ctx: *const WddmAdapterContext, data: *const DxgkArgCbNotifyInterruptData) -> bool {
    let (stands, interface) = unsafe {
        (
            &*core::ptr::addr_of!((*ctx).hw_engine_stands),
            &*core::ptr::addr_of!((*ctx).dxgk_interface),
        )
    };
    if stands.load(Ordering::Acquire) {
        return false;
    }
    let Some(notify) = interface.dxgk_cb_notify_interrupt else {
        return false;
    };
    unsafe { notify(interface.device_handle, data) };
    if let Some(queue_dpc) = interface.dxgk_cb_queue_dpc {
        let _ = unsafe { queue_dpc(interface.device_handle) };
    }
    true
}

/// [`tell`] from a thread.
#[inline(never)]
unsafe fn tell_sync(ctx: &WddmAdapterContext, data: *const DxgkArgCbNotifyInterruptData) -> bool {
    struct Call {
        ctx: *const WddmAdapterContext,
        data: *const DxgkArgCbNotifyInterruptData,
        told: bool,
    }
    unsafe extern "system" fn at_dirql(call: Pvoid) -> u8 {
        let call = unsafe { &mut *call.cast::<Call>() };
        call.told = unsafe { tell(call.ctx, call.data) };
        1
    }
    let mut call = Call {
        ctx,
        data,
        told: false,
    };
    if let Some(synchronize) = ctx.dxgk_interface.dxgk_cb_synchronize_execution {
        let (device, mut done) = (ctx.dxgk_interface.device_handle, 0);
        let context = (&raw mut call).cast();
        let _ = unsafe { synchronize(device, at_dirql, context, 0, &mut done) };
    }
    call.told
}

const fn progress_of(node: u32) -> DxgkArgCbNotifyInterruptData {
    DxgkArgCbNotifyInterruptData {
        interrupt_type: INTERRUPT_PROGRESS,
        _pad0: 0,
        submission_fence_id: node, // +0x08 NodeOrdinal
        node_ordinal: 0,           // +0x0c EngineOrdinal
        engine_ordinal: 0,
        _pad1: 0,
        payload_tail: [0; 7],
    }
}

/// One for each node that takes hardware queues. An interrupt does not say which node it is from.
static PROGRESS: [DxgkArgCbNotifyInterruptData; hw_nodes::NODES.len()] = [
    progress_of(hw_nodes::NODES[0].0),
    progress_of(hw_nodes::NODES[1].0),
];

/// The interrupt routine found something: tells Windows. At DIRQL.
///
/// # Safety
/// As [`tell`].
pub(super) unsafe fn progress(ctx: *const WddmAdapterContext) {
    for node in &PROGRESS {
        unsafe { tell(ctx, node) };
    }
}

/// Tells Windows about every context whose jobs are lost. It gives up the programs then, with what waits in their queues. The
/// caller owns `gsp_lock`, so the queues stay.
#[inline(never)]
unsafe fn tell_of_lost_jobs(ctx: &mut WddmAdapterContext) {
    let mut from = 0;
    while let Some((channel, job)) =
        unsafe { ctx.hw_exec.as_ref() }.and_then(|hw| hw.word_owed(from))
    {
        from = channel + 1;
        let fault = DxgkHwQueuePageFaulted::new(&job);
        let told = unsafe { tell_sync(ctx, (&raw const fault).cast()) };
        if let (true, Some(hw)) = (told, unsafe { ctx.hw_exec.as_mut() }) {
            hw.word_sent(channel);
        }
        // `HwLost`: the fence that does not come, error of GSP-RM, whether Windows has heard it.
        klog::record(
            b"HwLost",
            job.fence,
            u64::from(job.code),
            u64::from(told),
            0,
        );
    }
}

/// Reads what GSP-RM reports, as jobs in hardware queues stand still. A queue that it has shut never goes on.
#[inline(never)]
pub(super) unsafe fn look_for_lost_jobs(ctx: &mut WddmAdapterContext) {
    let lock: *const _ = &ctx.gsp_lock;
    let Some(_owner) = GspLockGuard::try_acquire(unsafe { &*lock }) else {
        return;
    };
    let (hw, gsp) = unsafe { (ctx.hw_exec.as_mut(), ctx.gsp_session.as_mut()) };
    if let (Some(hw), Some(gsp)) = (hw, gsp) {
        gsp.drain_events_to_klog(&mut ctx.bar0_map);
        hw.end_broken(gsp, &mut ctx.bar0_map);
        unsafe { tell_of_lost_jobs(ctx) };
    }
}

/// The poller's look at the queues: tells Windows when one has got further, whether or not an interrupt came for it. True when
/// there is work in one.
pub(super) unsafe fn poll(ctx: &WddmAdapterContext) -> Moves {
    let mut all = Moves::default();
    if ctx.hw_engine_stands.load(Ordering::Acquire) {
        (all.open, all.moved) = (true, true); // `resume_engine` makes up for it.
        return all;
    }
    let Some(hw) = (unsafe { ctx.hw_exec.as_ref() }) else {
        return all;
    };
    all = hw.look_at_queues();
    if all.moved {
        for node in &PROGRESS {
            unsafe { tell_sync(ctx, node) };
        }
    }
    all
}

/// Refuses a call for a queue. `HwQueBad`: which check, and three values of it.
fn refuse(check: u64, a: u64, b: u64, c: u64) -> NtStatusRaw {
    klog::record(b"HwQueBad", check, a, b, c);
    NtStatus::INVALID_PARAMETER.raw()
}

/// The channel comes with [`open_waiting`] when the context has none yet.
pub(super) unsafe extern "system" fn create(
    context: Pvoid,
    args: *mut DxgkArgCreateHwQueue,
) -> NtStatusRaw {
    if context.is_null() || args.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let context = context.cast::<WddmContextWrapper>();
    let (adapter, wish, handle) =
        unsafe { ((*context).adapter, (*context).wish, (*context).handle) };
    let in_flight = hw_nodes::in_flight(unsafe { (*context).node_ordinal });
    let arg = unsafe { &mut *args };
    let Some(in_flight) = in_flight.filter(|_| !adapter.is_null() && wish.queue_group != 0) else {
        return refuse(1, u64::from(handle), u64::from(arg.flags), 0);
    };
    // Queues that Windows makes for itself bring no data.
    let size = arg.private_data_size as usize;
    let data = if arg.private_data.is_null() || size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts_mut(arg.private_data.cast::<u8>(), size) })
    };
    let request = data
        .as_deref()
        .and_then(|d| QueueRequest::read(d, in_flight));
    if data.is_some() && request.is_none() {
        // Not the addresses: which kind of queue the program asks for.
        let word = |at: usize| {
            let bytes = data.as_deref().and_then(|d| d.get(at..at + 4));
            bytes.map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        let kind = u64::from(word(0x10)) << 32 | u64::from(word(0x20));
        return refuse(2, u64::from(handle), size as u64, kind);
    }
    let raw = unsafe { ExAllocatePool2(POOL_FLAG_NON_PAGED, size_of::<Queue>(), NVWIN_POOL_TAG) };
    if raw.is_null() {
        return NtStatus::INSUFFICIENT_RESOURCES.raw();
    }
    let queue = raw.cast::<Queue>();
    let made = {
        let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
        unsafe { add(adapter, context, queue, arg.queue as usize, request) }
    };
    let Some(name) = made else {
        unsafe { ExFreePoolWithTag(raw, NVWIN_POOL_TAG) };
        return NtStatus::INSUFFICIENT_RESOURCES.raw();
    };
    if let (Some(data), Some(request)) = (data, request) {
        QueueAnswer {
            queue: name.handle(),
            group: wish.queue_group,
            channel: name.channel(),
            entries: request.entries,
            in_flight,
        }
        .write(data);
    }
    arg.queue = raw;
    NtStatus::SUCCESS.raw()
}

/// Makes `queue` one of `context`. The caller owns `gsp_lock`.
unsafe fn add(
    adapter: *mut WddmAdapterContext,
    context: *mut WddmContextWrapper,
    queue: *mut Queue,
    os: usize,
    request: Option<QueueRequest>,
) -> Option<QueueName> {
    let (ctx, cw) = unsafe { (&mut *adapter, &mut *context) };
    let hw = unsafe { ctx.hw_exec.as_mut() }?;
    let Some(slot) = cw.queues.iter().position(|q| q.is_null()) else {
        refuse(3, u64::from(cw.handle), 0, 0);
        return None;
    };
    let name = hw.name_queue();
    let has_channel = hw.has_channel(cw.handle);
    unsafe {
        queue.write(Queue {
            adapter,
            context,
            name,
            os,
            request,
            place: None,
        });
    }
    cw.queues[slot] = queue;
    if has_channel && !unsafe { open(ctx, cw.handle, &mut *queue) } {
        cw.queues[slot] = null_mut();
        return None;
    }
    Some(name)
}

/// Gives a queue its channel. The caller owns `gsp_lock`, at PASSIVE_LEVEL.
unsafe fn open(ctx: &mut WddmAdapterContext, context: u32, queue: &mut Queue) -> bool {
    let (hw, gsp) = unsafe { (ctx.hw_exec.as_mut(), ctx.gsp_session.as_mut()) };
    let (Some(hw), Some(gsp)) = (hw, gsp) else {
        return false;
    };
    let request = queue.request.as_ref();
    queue.place = unsafe { hw.open_queue(gsp, &mut ctx.bar0_map, context, queue.name, request) };
    if let Some(place) = queue.place {
        hw.call_queue(place, queue.os);
    }
    queue.place.is_some()
}

/// `context` has page tables and a channel now: so have its queues. Windows gives it the tables with the first job.
///
/// # Safety
/// The caller owns `gsp_lock`, at PASSIVE_LEVEL.
pub(super) unsafe fn open_waiting(
    ctx: &mut WddmAdapterContext,
    context: *const WddmContextWrapper,
) {
    let cw = unsafe { &*context };
    for &queue in &cw.queues {
        if let Some(queue) = unsafe { queue.as_mut() } {
            if queue.place.is_none() {
                unsafe { open(ctx, cw.handle, queue) };
            }
        }
    }
}

pub(super) unsafe extern "system" fn destroy(queue: Pvoid) -> NtStatusRaw {
    if queue.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let raw = queue.cast::<Queue>();
    let adapter = unsafe { (*raw).adapter };
    {
        let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
        let ctx = unsafe { &mut *adapter };
        let Queue { context, place, .. } = unsafe { raw.read() };
        for slot in unsafe { &mut (*context).queues } {
            if *slot == raw {
                *slot = null_mut();
            }
        }
        let hw = unsafe { ctx.hw_exec.as_mut() };
        let gsp = unsafe { ctx.gsp_session.as_mut() };
        if let (Some(place), Some(hw), Some(gsp)) = (place, hw, gsp) {
            hw.close_queue(gsp, &mut ctx.bar0_map, place);
        }
    }
    unsafe { ExFreePoolWithTag(queue, NVWIN_POOL_TAG) };
    NtStatus::SUCCESS.raw()
}

/// At DISPATCH_LEVEL, so it does without `gsp_lock`: it changes nothing but the put index of a channel, and Windows destroys no
/// queue that it submits to.
pub(super) unsafe extern "system" fn submit(
    adapter: Pvoid,
    args: *const DxgkArgSubmitCommandToHwQueue,
) -> NtStatusRaw {
    if adapter.is_null() || args.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let (ctx, arg) = unsafe { (&mut *adapter.cast::<WddmAdapterContext>(), &*args) };
    let Some(queue) = (unsafe { arg.queue.cast::<Queue>().as_ref() }) else {
        return NtStatus::INVALID_PARAMETER.raw();
    };
    let progress = Progress {
        fence: arg.progress_fence_cpu,
        value: arg.progress_fence_id,
    };
    let bar1 = (ctx.bar1_pa, ctx.bar1_size);
    let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
    let (Some(place), Some(hw)) = (queue.place, unsafe { ctx.hw_exec.as_mut() }) else {
        return refused(queue, arg);
    };
    let mark = unsafe { present::read_mark(arg.private_data, arg.private_data_size) };
    if queue.request.is_none() || mark.is_some() {
        // The job of Windows is the DMA buffer itself: `present.rs`, with the end that `end_job` wrote.
        crate::hw_exec::flush_before_job(&mut ctx.bar0_map);
        let job = KernelJob {
            commands: arg.commands,
            bytes: arg.commands_size,
            put: mark.flatten(),
        };
        return if unsafe { hw.run_own(&mut ctx.bar0_map, place, &job, progress, bar1) } {
            NtStatus::SUCCESS.raw()
        } else {
            refused(queue, arg)
        };
    }
    if arg.private_data.is_null() {
        return refused(queue, arg);
    }
    let size = arg.private_data_size as usize;
    let data = unsafe { core::slice::from_raw_parts(arg.private_data.cast::<u8>(), size) };
    // All the rings of a job begin, or none.
    let job = match Job::read(data) {
        Some(Job::Started(job)) if hw.can_kick(place, job.kicks()) => job,
        Some(job @ (Job::Listed(_) | Job::InMemory { .. })) => {
            let bar0 = &mut ctx.bar0_map;
            crate::hw_exec::flush_before_job(bar0);
            let fence = arg.progress_fence_gpu;
            let runs = match job {
                Job::Listed(list) => unsafe {
                    hw.run_listed(bar0, place, list, fence, progress, bar1)
                },
                Job::InMemory { list, count } => unsafe {
                    hw.run_in_memory(bar0, place, (list, count), fence, progress, bar1)
                },
                Job::Started(_) => false,
            };
            return if runs {
                NtStatus::SUCCESS.raw()
            } else {
                refused(queue, arg)
            };
        }
        _ => return refused(queue, arg),
    };
    crate::hw_exec::flush_before_job(&mut ctx.bar0_map);
    hw.expect_progress(place, progress);
    for (i, kick) in job.kicks().enumerate() {
        unsafe { hw.kick(&mut ctx.bar0_map, place, &kick, i != 0, bar1) };
    }
    NtStatus::SUCCESS.raw()
}

/// `DxgkDdiPresentToHwQueue`: the copy of a window, in a DMA buffer.
///
/// # Safety
/// `queue` is null or comes from [`create`] and lives, `args` as for `DxgkDdiPresent`. At PASSIVE_LEVEL.
pub(super) unsafe fn present(queue: Pvoid, args: Pvoid) -> NtStatusRaw {
    /// STATUS_ILLEGAL_INSTRUCTION, as 621.47 has it.
    const BAD_DATA: NtStatusRaw = 0xc000_001d_u32 as i32;
    let Some(queue) = (unsafe { queue.cast::<Queue>().as_ref() }) else {
        return NtStatus::INVALID_PARAMETER.raw();
    };
    // `DXGKARG_PRESENT`: PrivateDriverDataSize and pPrivateDriverData.
    let field = |at: usize| unsafe { args.cast::<u8>().add(at) };
    let size = unsafe { field(0x98).cast::<u32>().read_unaligned() };
    let data = unsafe { field(0xa0).cast::<*const u8>().read_unaligned() };
    let data = if data.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(data, size as usize) }
    };
    let place = hw_queue::place_of_copy(data);
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if LOGGED.fetch_add(1, Ordering::Relaxed) < 16 {
        // `HwPres`: channel, flags << 32 | size of the data, the place (all ones: refused, bit 32: none).
        let flags = unsafe { field(0x6c).cast::<u32>().read_unaligned() };
        klog::record(
            b"HwPres",
            u64::from(queue.name.handle()),
            u64::from(flags) << 32 | u64::from(size),
            place.map_or(u64::MAX, |p| p.map_or(1 << 32, u64::from)),
            0,
        );
    }
    match place {
        Ok(place) => unsafe { present::present(queue.context.cast(), args, place) },
        Err(hw_queue::BadData) => BAD_DATA,
    }
}

/// STATUS_GRAPHICS_INSUFFICIENT_DMA_BUFFER: Windows calls again with an empty buffer.
const NO_ROOM: NtStatusRaw = 0xc01e_0001_u32 as i32;

/// `DxgkDdiSignalMonitoredFence` for a hardware queue: ends the job in a DMA buffer of the kernel.
pub(super) fn end_job(arg: &mut DxgkArgSignalMonitoredFence) -> NtStatusRaw {
    /// `DXGK_KERNEL_SUBMISSION_TYPE`: `RenderGdi` and `PresentBlt`.
    const DRAWS: core::ops::RangeInclusive<u32> = 1..=2;
    let at = arg.p_dma_buffer as usize;
    if !DRAWS.contains(&arg.kernel_submission_type) || at == 0 || at & 3 != 0 {
        return refuse(4, u64::from(arg.kernel_submission_type), at as u64, 0);
    }
    if arg.dma_size < hw_queue::LEAST_ROOM {
        return NO_ROOM;
    }
    // Nothing was drawn: a job that only ends (`14191aeb8`).
    let mark = arg.p_dma_buffer_private_data.cast::<[u32; 4]>();
    let room = arg.dma_buffer_private_data_size as usize >= size_of_val(&present::MARK);
    if at & 0xfff == 0 && !mark.is_null() && room {
        unsafe { mark.write_unaligned(present::MARK) };
        arg.p_dma_buffer_private_data = unsafe { mark.add(1) }.cast();
    }
    let mut words = [0; hw_queue::END_WORDS];
    let (fence, value) = (arg.monitored_fence_gpu_va, arg.monitored_fence_value);
    let count = hw_queue::end_of_job(fence, value, at, &mut words);
    let to = arg.p_dma_buffer.cast::<u32>();
    for (i, word) in words[..count].iter().enumerate() {
        unsafe { to.add(i).write_volatile(*word) };
    }
    arg.p_dma_buffer = unsafe { to.add(count) }.cast();
    arg.dma_size -= count as u32 * 4;
    NtStatus::SUCCESS.raw()
}

/// `HwQueRef`: a job that no ring of the queue can take. Its channel (bit 32: it has none, bit 33: Windows made the queue), fence,
/// size of its data and number of entries in it << 32, size of its commands and flags in its data << 32.
fn refused(queue: &Queue, arg: &DxgkArgSubmitCommandToHwQueue) -> NtStatusRaw {
    let word = |at: usize| {
        if arg.private_data.is_null() || (arg.private_data_size as usize) < at + 4 {
            return 0;
        }
        let word = unsafe { arg.private_data.cast::<u8>().add(at).cast::<u32>() };
        u64::from(unsafe { word.read_unaligned() })
    };
    klog::record(
        b"HwQueRef",
        u64::from(queue.name.handle())
            | u64::from(queue.place.is_none()) << 32
            | u64::from(queue.request.is_none()) << 33,
        arg.progress_fence_id,
        word(0x14) << 32 | u64::from(arg.private_data_size),
        word(0x178) << 32 | u64::from(arg.commands_size),
    );
    // `HwQueJob`: what its data says of the ring: end and number of entries, address, end in another ring, channel.
    klog::record(
        b"HwQueJob",
        word(0x90) << 32 | word(0x78),
        word(0x80) << 32 | word(0x7c),
        word(0x88) << 32 | word(0x84),
        word(0x8c),
    );
    NtStatus::INVALID_PARAMETER.raw()
}

/// `DXGKARG_SUSPENDCONTEXT`: on return nothing of the context runs, so nobody waits for the fence in it.
#[repr(C)]
pub struct DxgkArgSuspendContext {
    pub context: Pvoid,
    pub fence: u64,
}

pub(super) unsafe extern "system" fn suspend(
    _adapter: Pvoid,
    args: *const DxgkArgSuspendContext,
) -> NtStatusRaw {
    unsafe { switch(args.cast(), false) }
}

pub(super) unsafe extern "system" fn resume(_adapter: Pvoid, args: *const Pvoid) -> NtStatusRaw {
    unsafe { switch(args, true) }
}

/// Takes the context `*args` off the card, or lets it go on.
unsafe fn switch(args: *const Pvoid, run: bool) -> NtStatusRaw {
    let context = match unsafe { args.as_ref() } {
        Some(context) if !context.is_null() => context.cast::<WddmContextWrapper>(),
        _ => return NtStatus::INVALID_PARAMETER.raw(),
    };
    let cw = unsafe { &*context };
    let ctx = unsafe { &mut *cw.adapter };
    let began = crate::nt::qpc_us();
    let _owner = GspLockGuard::acquire(unsafe { &(*cw.adapter).gsp_lock });
    let (hw, gsp) = unsafe { (ctx.hw_exec.as_mut(), ctx.gsp_session.as_mut()) };
    let mut done = true; // without a channel there is nothing to stop
    if let (Some(hw), Some(gsp)) = (hw, gsp) {
        if let Some(i) = hw.find_channel(cw.handle) {
            done = hw.channels[i].switch(gsp, &mut ctx.bar0_map, run);
            if !done && !run {
                // It must not run on: Windows is about to move its memory.
                done = hw.channels[i].stop_now(gsp, &mut ctx.bar0_map);
            }
            let _guard = unsafe { ctx.state_lock.lock_raise_to_dpc() };
            hw.forget_rings(i);
        }
    }
    // `HwSwitch`: context, 1 = goes on, whether that worked, time in us.
    klog::record(
        b"HwSwitch",
        u64::from(cw.handle),
        u64::from(run),
        u64::from(done),
        crate::nt::qpc_us().saturating_sub(began),
    );
    if done {
        NtStatus::SUCCESS.raw()
    } else {
        NtStatus::UNSUCCESSFUL.raw()
    }
}

/// `DXGKARG_RESETHWENGINE` and `DXGKARG_RESUMEHWENGINE`.
#[repr(C)]
pub struct DxgkArgHwEngine {
    pub node: u32,
    pub engine: u32,
}

/// A job took too long. Contexts that let go of the engine go on, unless they stand where they stood at the last reset. The others
/// end here.
pub(super) unsafe extern "system" fn reset_engine(
    adapter: Pvoid,
    args: *mut DxgkArgHwEngine,
) -> NtStatusRaw {
    if adapter.is_null() || args.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let adapter = adapter.cast::<WddmAdapterContext>();
    let ctx = unsafe { &mut *adapter };
    let node = unsafe { (*args).node };
    ctx.hw_engine_stands.store(true, Ordering::Release);
    let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
    let (hw, gsp) = unsafe { (ctx.hw_exec.as_mut(), ctx.gsp_session.as_mut()) };
    let (mut looked_at, mut ended) = (0, 0);
    if let (Some(hw), Some(gsp)) = (hw, gsp) {
        gsp.drain_events_to_klog(&mut ctx.bar0_map);
        hw.word_again();
        hw.end_broken(gsp, &mut ctx.bar0_map);
        for i in 0..hw.channels.len() {
            let ch = &hw.channels[i];
            if !ch.in_use || ch.node_ordinal != node || !ch.has_open_queues() {
                continue;
            }
            looked_at += 1;
            hw.note_stuck(i);
            let stands = hw.stands_still(i);
            let ch = &hw.channels[i];
            let lets_go = ch.switch(gsp, &mut ctx.bar0_map, false);
            if lets_go && !stands && ch.switch(gsp, &mut ctx.bar0_map, true) {
                continue;
            }
            let stopped = ch.stop_now(gsp, &mut ctx.bar0_map);
            ended += 1;
            klog::record(
                b"HwEnded",
                u64::from(ch.context_handle),
                u64::from(lets_go),
                u64::from(stopped),
                u64::from(stands),
            );
            hw.end_queues(i, 0);
        }
    }
    klog::record(b"RstHwEng", u64::from(node), looked_at, ended, 0);
    unsafe { klog::flush_to_file() };
    NtStatus::SUCCESS.raw()
}

/// The reset leaves the engine running. Windows takes interrupts for it again.
pub(super) unsafe extern "system" fn resume_engine(
    adapter: Pvoid,
    _args: *mut DxgkArgHwEngine,
) -> NtStatusRaw {
    if adapter.is_null() {
        return NtStatus::INVALID_PARAMETER.raw();
    }
    let adapter = adapter.cast::<WddmAdapterContext>();
    let ctx = unsafe { &mut *adapter };
    ctx.hw_engine_stands.store(false, Ordering::Release);
    let _owner = GspLockGuard::acquire(unsafe { &(*adapter).gsp_lock });
    unsafe {
        for node in &PROGRESS {
            tell_sync(ctx, node);
        }
        tell_of_lost_jobs(ctx);
    }
    NtStatus::SUCCESS.raw()
}
