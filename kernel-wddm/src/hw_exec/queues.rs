//! Channels for hardware queues, in the group of their context. The ring of most belongs to a program, which writes its jobs into
//! it. Queues that Windows makes for itself have a ring of the driver. See `nv_win_core::channels::hw_queue`.

use super::*;
use nv_win_core::channels::hw_queue::{self, Kick, ListCopy, QueueRequest};
use nv_win_core::channels::EncodeError;

/// The context share of a subcontext: `FERMI_CONTEXT_SHARE_A`, and its flags (`NV_CTXSHARE_ALLOCATION_FLAGS_SUBCONTEXT_*`).
const CLASS_CONTEXT_SHARE: u32 = 0x9067;
const SUBCONTEXT_SYNC: u32 = 0;
const SUBCONTEXT_ASYNC: u32 = 1;
/// `NVOS04_FLAGS_GROUP_CHANNEL_RUNQUEUE_ONE`: compute channels are fed by GR's second runqueue.
const SECOND_RUNQUEUE: u32 = 1 << 4;
/// Where the init methods of a channel are in its fence pushbuffer.
const INIT_AT: usize = 0xf80;
/// `NV50_DEFERRED_API_CLASS`.
const CLASS_DEFERRED_API: u32 = 0x5080;
/// `NV0080_CTRL_CMD_FIFO_GET_LATENCY_BUFFER_SIZE`: how many ring entries, and how many commands, the host reads ahead.
const CTRL_FIFO_GET_LATENCY_BUFFER_SIZE: u32 = 0x0080_170e;
/// Behind a ring that has a place of its own: the commands that copy a list into it, for each slot of the fence pushbuffer, then
/// an empty word and the word the host waits on. See [`ListCopy`].
const LISTS_BYTES: usize = 0x4000;
const LIST_BYTES: usize = 0x100;
const EMPTY_WORD: usize = 0x3f80;
const LIST_SEMAPHORE: usize = 0x3fc0;
const _: () = assert!(FENCE_SLOTS as usize * LIST_BYTES <= EMPTY_WORD);
const _: () = assert!(ListCopy::WORDS * 4 <= LIST_BYTES);

/// How far the queues are, for the poller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moves {
    /// A job has not ended.
    pub open: bool,
    /// A progress fence has another value than last time.
    pub moved: bool,
    /// One of either is for CUDA.
    pub cuda: bool,
}

pub use super::members::MOST_QUEUES as MOST;
/// Entries in a ring of the driver that lies in the window of the context. Larger ones have a place of their own
/// ([`HwExecManager::place_ring`]).
const OWN_ENTRIES: u32 = QueueRequest::KERNEL_ENTRIES;
/// What a queue has in the window of its context: a ring of the driver, and the page with its init methods and fences.
const QUEUE_STRIDE: u64 = OWN_ENTRIES as u64 * 8 + 0x1000;
const _: () = assert!(MOST as u64 * QUEUE_STRIDE <= KMD_SIB_CH_STRIDE);

/// Zero-valid: the channel is none of a hardware queue.
#[derive(Clone, Copy, Debug, Default)]
pub struct UserRing {
    pub(super) entries: u32,
    /// What the program calls the channel. See [`QueueName::channel`].
    name: u32,
    /// The number that the program gives the subcontext, and the object of GSP-RM behind it.
    subcontext: u8,
    pub(super) software: u32,
    share: u32,
    /// So many words of init methods wait for the first job.
    init_words: u32,
    /// Entries of the kernel since the last job of the program, see [`hw_queue::FREE_ENTRIES`].
    kernel_entries: u32,
    /// Entries that the host reads ahead. 0: the queue takes no list in memory, see [`HwExecManager::run_in_memory`].
    ahead: u32,
    /// What Windows calls the queue, 0: not known.
    os: usize,
    page: RingPage,
    progress: Progress,
}

/// The page of a program's ring that the CPU used last.
#[derive(Clone, Copy, Debug)]
struct RingPage {
    va: u64,
    address: u64,
    cpu: *mut u8,
}

impl Default for RingPage {
    fn default() -> Self {
        Self {
            va: 0,
            address: 0,
            cpu: ptr::null_mut(),
        }
    }
}

impl UserRing {
    /// Up to DISPATCH_LEVEL.
    pub fn forget_page(&mut self) {
        let RingPage { cpu, .. } = core::mem::take(&mut self.page);
        if !cpu.is_null() {
            unsafe { crate::nt::MmUnmapIoSpace(cpu.cast(), 0x1000) };
        }
    }
}

/// The progress fence of a queue as the CPU sees it, and its value when the last job has ended.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub fence: *const u64,
    pub value: u64,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            fence: ptr::null(),
            value: 0,
        }
    }
}

/// Whether Windows knows that the jobs of a context with hardware queues are lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Word {
    /// They are not.
    #[default]
    None,
    /// The channels are stopped, and Windows has to hear it with this error of GSP-RM.
    Owed(u32),
    Sent(u32),
}

/// What Windows hears about a lost job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LostJob {
    pub node: u32,
    /// The queue as Windows calls it, and the first value of its progress fence that does not come.
    pub queue: usize,
    pub fence: u64,
    /// The error of GSP-RM, 0 when it reported none.
    pub code: u32,
}

impl Progress {
    fn is_open(&self) -> bool {
        !self.fence.is_null() && unsafe { ptr::read_volatile(self.fence) } < self.value
    }
}

impl HwChannel {
    /// A job in one of its hardware queues has not ended.
    pub fn has_open_queues(&self) -> bool {
        // Without the channel its fences may be gone too.
        self.in_use
            && self.ready
            && self.queues
            && self
                .siblings
                .iter()
                .any(|s| s.ready && s.queue.progress.is_open())
    }
}

/// What a queue is called before it has a channel: Windows makes the queues of a context first and gives it page tables with the
/// first job.
#[derive(Clone, Copy, Debug)]
pub struct QueueName(u32);

impl QueueName {
    /// The channel for GSP-RM.
    pub const fn handle(self) -> u32 {
        self.0
    }

    /// The channel in the jobs of the program, which only repeats what the driver told it.
    pub const fn channel(self) -> u32 {
        self.0 & 0xffff
    }
}

/// A DMA buffer of the kernel.
pub struct KernelJob {
    pub commands: u64,
    pub bytes: u32,
    /// Where the program wants to have it in its ring, see [`hw_queue::place_of_copy`].
    pub put: Option<u32>,
}

/// Where a queue has its channel.
#[derive(Clone, Copy, Debug)]
pub struct QueuePlace {
    channel: usize,
    member: usize,
    handle: u32,
}

impl HwExecManager {
    pub fn name_queue(&mut self) -> QueueName {
        QueueName(self.alloc_rm_handle())
    }

    /// The subcontext for channels of the group `tsg`: the one with the graphics, or another one for compute. 0 when GSP-RM
    /// refuses.
    ///
    /// Either all channels of a group name one, or none does.
    pub(super) fn alloc_context_share(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        tsg: u32,
        vaspace: u32,
        compute: bool,
    ) -> u32 {
        let client = gsp.static_info.internal_client;
        let share = self.alloc_rm_handle();
        let flags = if compute {
            SUBCONTEXT_ASYNC
        } else {
            SUBCONTEXT_SYNC
        };
        // NV_CTXSHARE_ALLOCATION_PARAMETERS: address space, flags, the number of the subcontext (answer), reserved.
        let params = &mut self.rpc_buf[..0x10];
        zero_slice(params);
        params[..4].copy_from_slice(&vaspace.to_le_bytes());
        params[4..8].copy_from_slice(&flags.to_le_bytes());
        let status =
            gsp.forward_rm_alloc_live(bar0, client, tsg, share, CLASS_CONTEXT_SHARE, params);
        // `CtxShare`: group, share, status of GSP-RM, its number << 32 | flags.
        klog::record(
            b"CtxShare",
            u64::from(tsg),
            u64::from(share),
            u64::from(status.unwrap_or_else(|e| e).0),
            u64::from(params[8]) << 32 | u64::from(flags),
        );
        if status == Ok(NvStatus::OK) {
            share
        } else {
            0
        }
    }

    /// An object of `class` on the channel `chan`, 0 when GSP-RM refuses.
    #[inline(never)]
    fn alloc_object(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        chan: u32,
        class: u32,
        params: &mut [u8],
    ) -> u32 {
        let client = gsp.static_info.internal_client;
        let object = self.alloc_rm_handle();
        match gsp.forward_rm_alloc_live(bar0, client, chan, object, class, params) {
            Ok(NvStatus::OK) => object,
            _ => 0,
        }
    }

    /// Makes the channel of the hardware queue `name` in the group of `context`, with the ring of the program in `request` or one
    /// of the driver. `None`: nothing of it is left.
    ///
    /// # Safety
    /// The caller owns the GSP session.
    #[inline(never)]
    pub unsafe fn open_queue(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        context: u32,
        name: QueueName,
        request: Option<&QueueRequest>,
    ) -> Option<QueuePlace> {
        let channel = self.find_channel(context)?;
        let ch = &self.channels[channel];
        if !ch.queues {
            return None;
        }
        let graphics = ch.engine_type == ENGINE_GR0;
        let member = ch.siblings.iter().position(|s| s.chan_handle == 0)?;
        let group = ch.tsg_handle;
        // Only the graphics engine has subcontexts.
        let subcontext = request.map_or(0, |r| if graphics { r.subcontext } else { 0 });
        let compute = subcontext != 0;
        let known = ch
            .siblings
            .iter()
            .find(|s| s.chan_handle != 0 && s.queue.subcontext == subcontext)
            .map(|s| s.queue.share);
        let vaspace = self.vaspaces[ch.vaspace_idx].gsp_vaspace_handle;
        let share = match (compute, known) {
            (false, _) => ch.share,
            (true, Some(share)) => share,
            (true, None) => self.alloc_context_share(gsp, bar0, group, vaspace, true),
        };
        if share == 0 && graphics {
            return None;
        }
        self.channels[channel].siblings[member].queue = UserRing {
            entries: request.map_or(OWN_ENTRIES, |r| r.entries),
            name: name.channel(),
            software: 0,
            subcontext,
            share,
            init_words: 0,
            kernel_entries: 0,
            ahead: 0,
            os: 0,
            page: RingPage::default(),
            progress: Progress::default(),
        };
        let token = unsafe { self.start_queue(gsp, bar0, channel, member, name, request) };
        let handle = self.channels[channel].siblings[member].chan_handle;
        let place = QueuePlace {
            channel,
            member,
            handle,
        };
        // `HwQueue`: context << 32 | member << 8 | subcontext, its channel, token (0: none), its ring (of the driver: how many
        // entries).
        klog::record(
            b"HwQueue",
            u64::from(context) << 32 | (member as u64) << 8 | u64::from(subcontext),
            u64::from(handle),
            u64::from(token.unwrap_or(0)),
            request.map_or(0, |r| r.ring.max(r.entries.into())),
        );
        if token.is_none() {
            self.close_queue(gsp, bar0, place);
            return None;
        }
        Some(place)
    }

    /// How many ring entries the host reads ahead on `engine`, 0 when that is not known.
    fn entries_ahead(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        engine: u32,
    ) -> u32 {
        let client = gsp.static_info.internal_client;
        let device = gsp.static_info.internal_device;
        let mut params = [0; 12];
        params[..4].copy_from_slice(&engine.to_le_bytes());
        let control = CTRL_FIFO_GET_LATENCY_BUFFER_SIZE;
        let status = gsp.forward_rm_control_obj_live(bar0, client, device, control, &mut params);
        let word = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| params[at + i]));
        // `HwAhead`: engine, status, entries, commands.
        klog::record(
            b"HwAhead",
            u64::from(engine),
            u64::from(status.unwrap_or_else(|e| e).0),
            u64::from(word(4)),
            u64::from(word(8)),
        );
        match status {
            Ok(NvStatus::OK) => word(4),
            _ => 0,
        }
    }

    /// A free place for `bytes`, a ring and [`LISTS_BYTES`], in the address space.
    fn place_ring(&self, va_idx: usize, bytes: u64) -> Option<u64> {
        let taken = |start: u64| {
            let channels = self.channels.iter();
            channels
                .filter(|ch| ch.in_use && ch.vaspace_idx == va_idx)
                .flat_map(|ch| ch.siblings.iter())
                .filter(|s| s.gpfifo_dma.is_some())
                .any(|s| {
                    let end = s.gpfifo_va + u64::from(s.queue.entries) * 8 + LISTS_BYTES as u64;
                    s.gpfifo_va < start + bytes && start < end
                })
        };
        (KMD_EXT_RINGS_VA_BASE..KMD_EXT_VA_END)
            .step_by(bytes as usize)
            .find(|&start| start + bytes <= KMD_EXT_VA_END && !taken(start))
    }

    /// The channel, its objects and its token. What it has made is in the sibling, also after a failure.
    #[inline(never)]
    unsafe fn start_queue(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        channel: usize,
        member: usize,
        name: QueueName,
        request: Option<&QueueRequest>,
    ) -> Option<u32> {
        let ch = &self.channels[channel];
        let (group, engine, va_idx, main_va, patch_va) = (
            ch.tsg_handle,
            ch.engine_type,
            ch.vaspace_idx,
            ch.main_ctx_va,
            ch.patch_ctx_va,
        );
        let share = ch.siblings[member].queue.share;
        let on_graphics = engine == ENGINE_GR0;
        let compute = ch.siblings[member].queue.subcontext != 0;
        let entries = ch.siblings[member].queue.entries;
        let classes = self.classes();
        let client = gsp.static_info.internal_client;
        let page = |bytes| unsafe { DmaAllocation::alloc_coherent(bytes, DEFAULT_DMA_MAX_PHYS) };
        let (instance, userd, methods) = (page(0x1000)?, page(0x1000)?, page(0x1_0000)?);
        let init = page(0x1000)?;
        let window = window_vas(self.channels[channel].win).siblings + member as u64 * QUEUE_STRIDE;
        let init_va = window + OWN_ENTRIES as u64 * 8;
        unsafe { self.map_gr_va_at(va_idx, init_va, init.phys_addr(), 0x1000) }?;
        let mut own_ring = None;
        let mut ring_va = request.map_or(0, |r| r.ring);
        if ring_va == 0 {
            let mut bytes = entries as usize * 8;
            ring_va = window;
            if entries > OWN_ENTRIES {
                bytes += LISTS_BYTES;
                ring_va = self.place_ring(va_idx, bytes as u64)?;
                let ahead = self.entries_ahead(gsp, bar0, engine);
                self.channels[channel].siblings[member].queue.ahead = ahead;
            }
            let ring = page(bytes)?;
            unsafe { self.map_gr_va_at(va_idx, ring_va, ring.phys_addr(), bytes) }?;
            own_ring = Some(ring);
        }

        let handle = name.handle();
        let flags = if compute { SECOND_RUNQUEUE } else { 0 };
        let ring = (ring_va, entries);
        self.describe_channel(ring, flags, share, engine, [&instance, &userd, &methods]);
        let params = &mut self.rpc_buf[..0x178];
        let status =
            gsp.forward_rm_alloc_live(bar0, client, group, handle, classes.channel, params);
        if status != Ok(NvStatus::OK) {
            klog::record(
                b"HwQueNo",
                u64::from(group),
                u64::from(share),
                u64::from(status.unwrap_or_else(|e| e).0),
                ring_va,
            );
            return None;
        }
        self.channels[channel].siblings[member].chan_handle = handle;
        if compute {
            unsafe {
                self.promote_gr_sibling_ctx(
                    gsp, bar0, va_idx, handle, main_va, patch_va, &instance, true,
                );
            }
        }
        let engine_params = || {
            let mut params = [0; 0x10];
            params[0] = 2; // version
            params[8] = 16;
            params
        };
        let copy_params = |engine: u32| {
            let mut params = [0; 8];
            params[0] = 1; // version
            params[4..].copy_from_slice(&engine.to_le_bytes());
            params
        };
        // The user mode driver binds this software class to subchannel 5 in its first job. Without an object of it GSP-RM ends the
        // channel with error 32 there. The stock driver makes it before the others too, without parameters.
        let software = self.alloc_object(gsp, bar0, handle, CLASS_DEFERRED_API, &mut []);
        // The classes of the subchannels 0 to 4, as the user mode driver uses them.
        let mut bound = [0; 5];
        let mut bind = |subchannel: usize, class: u32, params: &mut [u8]| {
            let object = self.alloc_object(gsp, bar0, handle, class, params);
            if object != 0 {
                bound[subchannel] = class;
            }
            object
        };
        let (mut compute_object, mut graphics, mut plane) = (0, 0, 0);
        let copy_engine = match (on_graphics, compute) {
            (false, _) => engine,
            (true, true) => ENGINE_COPY1,
            (true, false) => ENGINE_COPY0,
        };
        if on_graphics {
            compute_object = bind(1, classes.compute, &mut engine_params());
        }
        if on_graphics && !compute {
            graphics = bind(0, classes.graphics, &mut engine_params());
            bind(2, CLASS_KEPLER_INLINE_TO_MEMORY_B, &mut []);
            plane = bind(3, CLASS_FERMI_TWOD_A, &mut []);
        }
        let copy = bind(4, classes.copy, &mut copy_params(copy_engine));
        if on_graphics {
            unsafe {
                self.promote_gr_sibling_ctx(
                    gsp, bar0, va_idx, handle, main_va, patch_va, &instance, false,
                );
            }
        }
        flush_tlb_gb202(bar0);

        self.rpc_buf[..3].copy_from_slice(&[1, 0, 0]);
        let params = &mut self.rpc_buf[..3];
        let control = CTRL_CHAN_GPFIFO_SCHEDULE;
        let scheduled = gsp.forward_rm_control_obj_live(bar0, client, handle, control, params);
        let mut token = [0; 4];
        let control = CTRL_CHAN_GET_WORK_SUBMIT_TOKEN;
        let asked = gsp.forward_rm_control_obj_live(bar0, client, handle, control, &mut token);
        let token = u32::from_le_bytes(token);
        // `HwQueSw`: channel, its software object (0: refused).
        klog::record(b"HwQueSw", u64::from(handle), u64::from(software), 0, 0);
        // `HwQueObj`: channel, compute << 32 | 3D, copy << 32 | 2D, both statuses.
        let status = |r: Result<NvStatus, NvStatus>| u64::from(r.unwrap_or_else(|e| e).0);
        klog::record(
            b"HwQueObj",
            u64::from(handle),
            u64::from(compute_object) << 32 | u64::from(graphics),
            u64::from(copy) << 32 | u64::from(plane),
            status(scheduled) << 32 | status(asked),
        );
        let mut init_words = unsafe { write_objects(&init, &bound) };
        let mut put = 0;
        if let Some(ring) = own_ring.as_mut() {
            // The first entry of a ring of the driver, for the first job to come along with.
            if let Ok(entry) = init_entry(init_va, core::mem::take(&mut init_words)) {
                unsafe { ptr::write_volatile(ring.as_mut_ptr().cast::<u64>(), entry.0) };
                put = 1;
            }
        }
        let works = if on_graphics { compute_object } else { copy };
        let good = scheduled == Ok(NvStatus::OK) && token != 0 && works != 0 && software != 0;
        self.shared().errors.clear(engine, token);
        let sib = &mut self.channels[channel].siblings[member];
        sib.compute_handle = compute_object;
        sib.gr3d_handle = graphics;
        sib.twod_handle = plane;
        sib.copy_handle = copy;
        sib.work_submit_token = token;
        sib.gp_put = put;
        sib.gpfifo_va = ring_va;
        sib.fence_pb_va = init_va;
        sib.sem_va = 0;
        sib.queue.init_words = init_words;
        sib.queue.software = software;
        sib.submitted_fence.store(0, Ordering::Release);
        sib.sem_cpu_va.store(0, Ordering::Release);
        sib.instance_dma = Some(instance);
        sib.userd_dma = Some(userd);
        sib.mthdbuf_dma = Some(methods);
        sib.fence_pb_dma = Some(init);
        sib.gpfifo_dma = own_ring;
        sib.ready = good;
        good.then_some(token)
    }

    /// Ends the channel of a hardware queue. Its job has ended, or is lost now.
    #[inline(never)]
    pub fn close_queue(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        place: QueuePlace,
    ) {
        let QueuePlace {
            channel,
            member,
            handle,
        } = place;
        let ch = &mut self.channels[channel];
        if !ch.in_use || ch.siblings[member].chan_handle != handle {
            return; // It went with its context.
        }
        let group = ch.tsg_handle;
        ch.siblings[member].ready = false;
        // Windows takes the progress fence away after this, and the poller reads it.
        self.poller_twice_around();
        let ch = &mut self.channels[channel];
        let sib = &mut ch.siblings[member];
        sib.queue.forget_page();
        let UserRing {
            subcontext, share, ..
        } = core::mem::take(&mut sib.queue);
        sib.chan_handle = 0;
        sib.work_submit_token = 0;
        let shared = ch
            .siblings
            .iter()
            .any(|s| s.chan_handle != 0 && s.queue.share == share);
        let client = gsp.static_info.internal_client;
        if handle != 0 {
            let control = CTRL_CHAN_STOP_CHANNEL;
            let _ = gsp.forward_rm_control_obj_live(bar0, client, handle, control, &mut [0]);
            let _ = gsp.forward_rm_free_live(bar0, client, group, handle);
        }
        if subcontext != 0 && !shared {
            let _ = gsp.forward_rm_free_live(bar0, client, group, share);
        }
        let sib = &mut self.channels[channel].siblings[member];
        sib.instance_dma.take();
        sib.userd_dma.take();
        sib.mthdbuf_dma.take();
        sib.fence_pb_dma.take();
        sib.gpfifo_dma.take();
        sib.next.close(Some(gsp), bar0);
    }

    /// Looks at the progress fences of all queues. For the poller only.
    pub fn look_at_queues(&self) -> Moves {
        let mut all = Moves::default();
        for ch in self
            .slots()
            .iter()
            .filter(|ch| ch.in_use && ch.ready && ch.queues)
        {
            for sib in ch.siblings.iter().filter(|s| s.ready) {
                let progress = sib.queue.progress;
                if progress.fence.is_null() {
                    continue;
                }
                let now = unsafe { ptr::read_volatile(progress.fence) };
                let open = now < progress.value;
                let moved = sib.queue_seen.swap(now, Ordering::AcqRel) != now;
                all.open |= open;
                all.moved |= moved;
                all.cuda |= (open || moved) && ch.wish.interruptible;
            }
        }
        all
    }

    /// `HwStuck` for each queue of a context with an open job: channel << 32 | subcontext, get << 32 | put, its fence and what
    /// it waits for.
    pub fn note_stuck(&self, channel: usize) {
        for sib in self.channels[channel].siblings.iter().filter(|s| s.ready) {
            let progress = sib.queue.progress;
            let Some(userd) = sib.userd_dma.as_ref() else {
                continue;
            };
            if !progress.is_open() {
                continue;
            }
            let get = unsafe {
                ptr::read_volatile(userd.as_ptr().add(USERD_GP_GET as usize).cast::<u32>())
            };
            klog::record(
                b"HwStuck",
                u64::from(sib.chan_handle) << 32 | u64::from(sib.queue.subcontext),
                u64::from(get) << 32 | u64::from(sib.gp_put),
                unsafe { ptr::read_volatile(progress.fence) },
                progress.value,
            );
        }
    }

    /// Windows calls the queue at `place` `os`.
    pub fn call_queue(&mut self, place: QueuePlace, os: usize) {
        self.channels[place.channel].siblings[place.member].queue.os = os;
    }

    /// No queue of this context gets another job, and Windows has to hear it.
    pub fn end_queues(&mut self, channel: usize, code: u32) {
        let ch = &mut self.channels[channel];
        for sib in ch.siblings.iter_mut() {
            sib.ready = false;
        }
        ch.word = Word::Owed(code);
    }

    /// Whether the queues of this context stand where they stood when this was last asked.
    pub fn stands_still(&mut self, channel: usize) -> bool {
        let ch = &mut self.channels[channel];
        let queues = ch.siblings.iter().map(|s| s.queue.progress);
        let sum = queues
            .filter(|p| !p.fence.is_null())
            .map(|p| unsafe { ptr::read_volatile(p.fence) })
            .fold(1, u64::wrapping_add);
        core::mem::replace(&mut ch.stood_at, sum) == sum
    }

    /// Stops the contexts with hardware queues that GSP-RM has shut a channel of. The rest of such a group does not run either.
    #[inline(never)]
    pub fn end_broken(&mut self, gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0) {
        for i in 0..self.channels.len() {
            let ch = &self.channels[i];
            if !ch.in_use || !ch.queues || ch.word != Word::None {
                continue;
            }
            let Some(fault) = ch.failure(self.slots(), &self.shared().errors) else {
                continue;
            };
            let stopped = ch.stop_now(gsp, bar0);
            // `HwBroken`: context, error of GSP-RM, whether its channels are off.
            klog::record(
                b"HwBroken",
                u64::from(ch.context_handle),
                u64::from(fault.code),
                u64::from(stopped),
                0,
            );
            self.end_queues(i, fault.code);
        }
    }

    /// The next context from `from` on that Windows has to hear of, and one of its queues.
    pub fn word_owed(&self, from: usize) -> Option<(usize, LostJob)> {
        let owed = |ch: &HwChannel| {
            let Word::Owed(code) = ch.word else {
                return None;
            };
            let known = || ch.siblings.iter().filter(|s| s.queue.os != 0);
            let sib = known()
                .find(|s| s.queue.progress.is_open())
                .or_else(|| known().next())?;
            let Progress { fence, .. } = sib.queue.progress;
            let now = if fence.is_null() {
                0
            } else {
                unsafe { ptr::read_volatile(fence) }
            };
            ch.in_use.then_some(LostJob {
                node: ch.node_ordinal,
                queue: sib.queue.os,
                // Windows sets the fence of a queue that it gives up to the last value there is.
                fence: now.saturating_add(1),
                code,
            })
        };
        let slots = self.slots().iter().enumerate().skip(from);
        slots.into_iter().find_map(|(i, ch)| Some((i, owed(ch)?)))
    }

    /// Windows has heard it.
    pub fn word_sent(&mut self, channel: usize) {
        if let Word::Owed(code) = self.channels[channel].word {
            self.channels[channel].word = Word::Sent(code);
        }
    }

    /// Windows does not listen while it resets an engine. So it hears everything again that it has not acted on yet.
    pub fn word_again(&mut self) {
        for ch in &mut self.channels {
            if let Word::Sent(code) = ch.word {
                ch.word = Word::Owed(code);
            }
        }
    }

    /// The next job of the queue at `place` ends with `progress`.
    pub fn expect_progress(&mut self, place: QueuePlace, progress: Progress) {
        self.channels[place.channel].siblings[place.member]
            .queue
            .progress = progress;
    }

    /// The channel in the group of `place` that `kick` is for: that of the queue itself, or the one that a `linked` job names.
    fn kicked(&self, place: QueuePlace, kick: &Kick, linked: bool) -> Option<usize> {
        let ch = self.channels.get(place.channel)?;
        let own = ch.siblings.get(place.member)?;
        if !ch.in_use || !ch.ready || own.chan_handle != place.handle {
            return None;
        }
        let member = if linked {
            ch.siblings
                .iter()
                .position(|s| s.queue.entries != 0 && s.queue.name == kick.channel)?
        } else {
            place.member
        };
        let sib = &ch.siblings[member];
        let good = sib.ready
            && sib.gpfifo_dma.is_none()
            && kick.first(sib.queue.entries).is_some()
            && kick.next.is_none_or(|next| sib.can_change_ring(&next));
        good.then_some(member)
    }

    /// All the channels exist that `kicks` are for.
    pub fn can_kick(&self, place: QueuePlace, kicks: impl Iterator<Item = Kick>) -> bool {
        kicks
            .enumerate()
            .all(|(i, kick)| self.kicked(place, &kick, i != 0).is_some())
    }

    /// Lets the card begin a job that the program has put into one of its rings. `bar1`: address and size of the window into
    /// video memory.
    ///
    /// # Safety
    /// [`Self::can_kick`], and nobody closes the queue meanwhile. Up to DISPATCH_LEVEL.
    pub unsafe fn kick(
        &mut self,
        bar0: &mut MappedBar0,
        place: QueuePlace,
        kick: &Kick,
        linked: bool,
        bar1: (u64, u64),
    ) {
        let Some(member) = self.kicked(place, kick, linked) else {
            return;
        };
        let sib = &self.channels[place.channel].siblings[member];
        let (init, at) = (sib.queue.init_words, sib.gp_put);
        let Some(first) = kick.first(sib.queue.entries) else {
            return;
        };
        // The program leaves empty entries for the kernel before its own.
        if init != 0 && first != at {
            unsafe { self.begin_queue(place.channel, member, at, bar1) };
        }
        // Free entries follow the job. 621.47 counts on after a linked job.
        self.channels[place.channel].siblings[member]
            .queue
            .kernel_entries = 0;
        self.ring_doorbell(bar0, place.channel, member, kick.put);
        if let Some(next) = &kick.next {
            self.channels[place.channel].siblings[member].change_ring(next);
            self.ring_doorbell(bar0, place.channel, member, next.put);
        }
    }

    fn ring_doorbell(&mut self, bar0: &mut MappedBar0, channel: usize, member: usize, put: u32) {
        let sib = &mut self.channels[channel].siblings[member];
        let Some(userd) = sib.userd_dma.as_mut() else {
            return;
        };
        sib.gp_put = put;
        fence(Ordering::SeqCst);
        unsafe {
            let at = userd.as_mut_ptr().add(USERD_GP_PUT as usize).cast::<u32>();
            ptr::write_volatile(at, put);
        }
        fence(Ordering::SeqCst);
        bar0.write32(NV_VIRTUAL_FUNCTION_DOORBELL_BAR0, sib.work_submit_token);
    }

    /// Lets the card run a job that the kernel wrote. False when its queue has no channel or no room.
    ///
    /// # Safety
    /// Nobody closes the queue meanwhile. Up to DISPATCH_LEVEL.
    pub unsafe fn run_own(
        &mut self,
        bar0: &mut MappedBar0,
        place: QueuePlace,
        job: &KernelJob,
        progress: Progress,
        bar1: (u64, u64),
    ) -> bool {
        let Ok(entry) = GpEntry::encode(HostFormat::Turing, job.commands, job.bytes, false) else {
            return false;
        };
        let entries = core::iter::once(entry);
        unsafe { self.run_entries(bar0, place, entries, job.put, progress, bar1) }
    }

    /// Lets the card run the entries of a program (`list`, see [`hw_queue::Job::Listed`]) and report their end into the progress
    /// fence, which the card finds at `fence`. False when the queue has no channel or no room.
    ///
    /// # Safety
    /// As [`Self::run_own`].
    pub unsafe fn run_listed(
        &mut self,
        bar0: &mut MappedBar0,
        place: QueuePlace,
        list: &[u8],
        fence: u64,
        progress: Progress,
        bar1: (u64, u64),
    ) -> bool {
        let Some((_, end)) = (unsafe { self.end_entry(place, fence, progress) }) else {
            return false;
        };
        let entries = hw_queue::listed(list).chain([end]);
        unsafe { self.run_entries(bar0, place, entries, None, progress, bar1) }
    }

    /// The same for `count` entries at `list`, an address in the program's memory.
    ///
    /// # Safety
    /// As for [`Self::run_listed`].
    pub unsafe fn run_in_memory(
        &mut self,
        bar0: &mut MappedBar0,
        place: QueuePlace,
        (list, count): (u64, u32),
        fence: u64,
        progress: Progress,
        bar1: (u64, u64),
    ) -> bool {
        let sib = &self.channels[place.channel].siblings[place.member];
        let (entries, ahead, ring) = (sib.queue.entries, sib.queue.ahead, sib.gpfifo_va);
        let put = sib.gp_put;
        let needs = ListCopy::needs(count, ahead);
        if ahead == 0 || sib.gpfifo_dma.is_none() || needs.is_none_or(|n| n >= entries) {
            return false;
        }
        let Some((slot, end)) = (unsafe { self.end_entry(place, fence, progress) }) else {
            return false;
        };
        let lists = entries as usize * 8;
        let lists_va = ring + lists as u64;
        let copy = ListCopy {
            list,
            count,
            ring,
            entries,
            at: (put + 2 + ahead) % entries,
            semaphore: lists_va + LIST_SEMAPHORE as u64,
            value: progress.value as u32,
        };
        let mut words = [0; ListCopy::WORDS];
        let n = copy.write(&mut words);
        let at = slot * LIST_BYTES;
        let sib = &mut self.channels[place.channel].siblings[place.member];
        let Some(memory) = sib.gpfifo_dma.as_mut() else {
            return false;
        };
        for (i, &word) in words[..n].iter().enumerate() {
            unsafe {
                let to = memory.as_mut_ptr().cast::<u8>().add(lists + at);
                ptr::write_volatile(to.cast::<u32>().add(i), word);
            }
        }
        let entry = |va, bytes| GpEntry::encode(HostFormat::Turing, va, bytes, false);
        let (Ok(copy), Ok(empty)) = (
            entry(lists_va + at as u64, n as u32 * 4),
            entry(lists_va + EMPTY_WORD as u64, 4),
        ) else {
            return false;
        };
        // The card writes the list over the last `count` empty ones.
        let empty = core::iter::repeat_n(empty, (ahead + count) as usize);
        let entries = [copy, ListCopy::WAIT].into_iter().chain(empty);
        unsafe { self.run_entries(bar0, place, entries.chain([end]), None, progress, bar1) }
    }

    /// Writes the commands that report the end of a job of the kernel: their slot and the ring entry for them.
    unsafe fn end_entry(
        &mut self,
        place: QueuePlace,
        fence: u64,
        progress: Progress,
    ) -> Option<(usize, GpEntry)> {
        let sib = &mut self.channels[place.channel].siblings[place.member];
        let value = u32::try_from(progress.value).ok()?;
        let pushbuffer = sib.fence_pb_dma.as_mut()?;
        if sib.chan_handle != place.handle || fence == 0 || progress.fence.is_null() {
            return None;
        }
        // The words of a job that the card has not come to yet stay.
        let slot = (sib.fence_slot % FENCE_SLOTS) as usize;
        let last = unsafe {
            let words = pushbuffer.as_ptr().add(slot * 64).cast::<u32>();
            u64::from(ptr::read_volatile(words.add(FENCE_VALUE_WORD)))
        };
        if last > unsafe { ptr::read_volatile(progress.fence) } {
            return None;
        }
        let at = unsafe { write_fence(pushbuffer, &mut sib.fence_slot, fence, value, false) };
        let va = sib.fence_pb_va + at as u64;
        let end = GpEntry::encode(HostFormat::Turing, va, FENCE_BYTES, false).ok()?;
        Some((slot, end))
    }

    /// Puts entries into the ring at `place` behind the last ones, or at `program` when the program is ahead.
    unsafe fn run_entries(
        &mut self,
        bar0: &mut MappedBar0,
        place: QueuePlace,
        job: impl Iterator<Item = GpEntry> + Clone,
        program: Option<u32>,
        progress: Progress,
        bar1: (u64, u64),
    ) -> bool {
        let ch = &self.channels[place.channel];
        let sib = &ch.siblings[place.member];
        if !ch.in_use || !ch.ready || !sib.ready || sib.chan_handle != place.handle {
            return false;
        }
        let entries = sib.queue.entries;
        let (Some(userd), Some(mut put)) = (
            sib.userd_dma.as_ref(),
            hw_queue::next_entry(sib.gp_put, program, entries),
        ) else {
            return false;
        };
        let get =
            unsafe { ptr::read_volatile(userd.as_ptr().add(USERD_GP_GET as usize).cast::<u32>()) };
        // And one entry for the init methods before the first job.
        let init = sib.queue.init_words;
        let needs = job.clone().count() as u32 + u32::from(init != 0);
        if get.wrapping_sub(put).wrapping_sub(1) % entries < needs {
            return false;
        }
        // Behind the free entries is the next job of the program, which it may have written already.
        let since = if program == Some(put) {
            0
        } else {
            sib.queue.kernel_entries
        };
        if sib.gpfifo_dma.is_none() && since + needs > hw_queue::FREE_ENTRIES {
            return false;
        }
        let init = (init != 0).then(|| init_entry(sib.fence_pb_va, init));
        let (channel, member) = (place.channel, place.member);
        let own = self.channels[channel].siblings[member]
            .gpfifo_dma
            .as_mut()
            .map(|ring| ring.as_mut_ptr().cast::<u64>());
        for entry in init.and_then(Result::ok).into_iter().chain(job) {
            match own {
                // SAFETY: `put` stays below `entries`, the size of the ring.
                Some(ring) => unsafe { ring.add(put as usize).write_volatile(entry.0) },
                None => {
                    if unsafe { self.put_entry(channel, member, put, entry, false, bar1) }.is_none()
                    {
                        return false;
                    }
                }
            }
            put = if put + 1 == entries { 0 } else { put + 1 };
        }
        let queue = &mut self.channels[channel].siblings[member].queue;
        queue.init_words = 0;
        queue.kernel_entries = since + needs;
        queue.progress = progress;
        self.ring_doorbell(bar0, channel, member, put);
        true
    }

    /// The slot `at` of a program's ring: its address, and the slot for the CPU. `None` when the CPU cannot reach it.
    unsafe fn ring_slot(
        &mut self,
        channel: usize,
        member: usize,
        at: u32,
        bar1: (u64, u64),
    ) -> Option<(u64, *mut u64)> {
        let sib = &mut self.channels[channel].siblings[member];
        let va = sib.gpfifo_va + u64::from(at) * 8;
        let (page, offset) = (va & !0xfff, va & 0xfff);
        let mut seen = sib.queue.page;
        if seen.cpu.is_null() || seen.va != page {
            let (address, aperture) = unsafe { self.walk_va_to_pa(channel, page, bar1.0, bar1.1) }?;
            let address = host_address(address, aperture, bar1)?;
            let cpu =
                unsafe { crate::nt::MmMapIoSpaceEx(address, 0x1000, crate::nt::PAGE_READWRITE) };
            if cpu.is_null() {
                return None;
            }
            seen = RingPage {
                va: page,
                address,
                cpu: cpu.cast(),
            };
            let queue = &mut self.channels[channel].siblings[member].queue;
            queue.forget_page();
            queue.page = seen;
        }
        let slot = unsafe { seen.cpu.add(offset as usize).cast() };
        Some((seen.address + offset, slot))
    }

    /// Writes `entry` into the slot `at` of a program's ring, `if_free` only over an empty one. `None` when the CPU cannot reach it, else
    /// where it is and what was there (0 without `if_free`). [`Self::ring_doorbell`] waits until the card can see it: one wait for
    /// all the entries of a job.
    unsafe fn put_entry(
        &mut self,
        channel: usize,
        member: usize,
        at: u32,
        entry: GpEntry,
        if_free: bool,
        bar1: (u64, u64),
    ) -> Option<(u64, u64)> {
        let (address, slot) = unsafe { self.ring_slot(channel, member, at, bar1) }?;
        let was = if if_free {
            unsafe { ptr::read_volatile(slot) }
        } else {
            0
        };
        if was == 0 {
            unsafe { ptr::write_volatile(slot, entry.0) };
        }
        Some((address, was))
    }

    /// Windows may move the memory of this context now, the rings of its programs too.
    pub fn forget_rings(&mut self, channel: usize) {
        for sib in self.channels[channel].siblings.iter_mut() {
            sib.queue.forget_page();
        }
    }

    /// Puts the init methods of a queue into the first of the entries that its first job leaves free for the kernel.
    #[inline(never)]
    unsafe fn begin_queue(&mut self, channel: usize, member: usize, at: u32, bar1: (u64, u64)) {
        let sib = &mut self.channels[channel].siblings[member];
        let words = core::mem::take(&mut sib.queue.init_words);
        let (va, init) = (sib.gpfifo_va + u64::from(at) * 8, sib.fence_pb_va);
        let written = match init_entry(init, words) {
            Ok(entry) => unsafe { self.put_entry(channel, member, at, entry, true, bar1) },
            Err(_) => None,
        };
        let (place, was) = written.unwrap_or((0, u64::MAX));
        // `HwQueIni`: channel, address of the ring entry for the card and for the CPU (0: none), what was there (0: free).
        klog::record(
            b"HwQueIni",
            u64::from(self.channels[channel].siblings[member].chan_handle),
            va,
            place,
            was,
        );
    }
}

/// `address` as the CPU sees it. Aperture 1 is video memory.
fn host_address(address: u64, aperture: u64, bar1: (u64, u64)) -> Option<u64> {
    match aperture {
        2 | 3 => Some(address),
        1 if bar1.0 != 0 && address < bar1.1 => Some(bar1.0 + address),
        _ => None,
    }
}

/// The ring entry for the init methods in the page at `init`.
fn init_entry(init: u64, words: u32) -> Result<GpEntry, EncodeError> {
    let format = HostFormat::Hopper { segment_base: 0 };
    GpEntry::encode(format, init + INIT_AT as u64, words * 4, false)
}

/// `SET_OBJECT` for each subchannel that has a class. How many words that takes.
unsafe fn write_objects(page: &DmaAllocation, classes: &[u32; 5]) -> u32 {
    let at = unsafe {
        page.as_ptr()
            .cast_mut()
            .cast::<u8>()
            .add(INIT_AT)
            .cast::<u32>()
    };
    let mut words = 0;
    for (subchannel, &class) in classes.iter().enumerate() {
        if class == 0 {
            continue;
        }
        let method = 0x2001_0000 | (subchannel as u32) << 13;
        for word in [method, class] {
            unsafe { ptr::write_volatile(at.add(words), word) };
            words += 1;
        }
    }
    fence(Ordering::SeqCst);
    words as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::boxed::Box;

    const PLACE: QueuePlace = QueuePlace {
        channel: 0,
        member: 2,
        handle: 0x7700_0009,
    };

    /// A context with one queue that has a ring of the driver, as `start_queue` leaves it.
    fn with_queue(f: impl FnOnce(&mut HwExecManager)) {
        let shared = Box::new(unsafe { core::mem::zeroed() });
        let hw = unsafe { &mut *HwExecManager::alloc_uninit(&raw const *shared) };
        let page = || unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) };
        hw.peak.store(1, Ordering::Release);
        let ch = &mut hw.channels[PLACE.channel];
        (ch.in_use, ch.ready, ch.queues) = (true, true, true);
        let sib = &mut ch.siblings[PLACE.member];
        sib.ready = true;
        sib.chan_handle = PLACE.handle;
        sib.gp_put = 1;
        sib.queue.entries = OWN_ENTRIES;
        (sib.userd_dma, sib.fence_pb_dma) = (page(), page());
        let bytes = OWN_ENTRIES as usize * 8;
        sib.gpfifo_dma = unsafe { DmaAllocation::alloc_coherent(bytes, DEFAULT_DMA_MAX_PHYS) };
        f(hw);
    }

    fn run(hw: &mut HwExecManager, commands: u64, put: Option<u32>, progress: Progress) -> bool {
        let job = KernelJob {
            commands,
            bytes: 0x40,
            put,
        };
        unsafe { hw.run_own(&mut MappedBar0::unmapped(), PLACE, &job, progress, (0, 0)) }
    }

    fn word(memory: &Option<DmaAllocation>, at: usize) -> *mut u32 {
        let start = memory.as_ref().unwrap().as_ptr().cast_mut().cast::<u8>();
        unsafe { start.add(at).cast() }
    }

    #[test]
    fn a_job_of_the_kernel_goes_behind_the_last_one() {
        with_queue(|hw| {
            let mut fence = 0u64;
            let progress = Progress {
                fence: &raw mut fence,
                value: 1,
            };
            assert!(!hw.channels[0].has_open_queues());
            assert!(run(hw, 0x12_3456_7000, None, progress));
            assert!(hw.channels[0].has_open_queues());
            hw.channels[0].wish.interruptible = true;
            let look = |open, moved| {
                let cuda = open || moved;
                assert_eq!(hw.look_at_queues(), Moves { open, moved, cuda });
            };
            look(true, false);
            unsafe { progress.fence.cast_mut().write_volatile(1) };
            look(false, true);
            look(false, false);
            let sib = &hw.channels[0].siblings[PLACE.member];
            let entry = unsafe { word(&sib.gpfifo_dma, 8).cast::<u64>().read() };
            assert_eq!(entry, 0x3456_7000 | (0x12 | 0x10 << 10) << 32);
            assert_eq!(
                unsafe { word(&sib.userd_dma, USERD_GP_PUT as usize).read() },
                2
            );
            // The program is ahead.
            let slot = |hw: &HwExecManager, at: usize| {
                let sib = &hw.channels[0].siblings[PLACE.member];
                word(&sib.gpfifo_dma, at * 8).cast::<u64>()
            };
            for at in 0..0x40 {
                unsafe { slot(hw, at).write(7) };
            }
            assert!(run(hw, 0x2000, Some(0x20), progress));
            // What was there from the last time around does not run again.
            let left = [1, 2, 0x1f, 0x20, 0x21].map(|at| unsafe { slot(hw, at).read() } as u32);
            assert_eq!(left, [7, 7, 7, 0x2000, 7]);
            assert_eq!(hw.channels[0].siblings[PLACE.member].gp_put, 0x21);
            assert!(!run(hw, 0x2000, Some(OWN_ENTRIES), progress));
        });
    }

    #[test]
    fn the_init_methods_come_with_the_first_job() {
        with_queue(|hw| {
            let sib = &mut hw.channels[0].siblings[PLACE.member];
            sib.queue.init_words = 4;
            sib.fence_pb_va = 0x5000;
            assert!(run(hw, 0x2000, None, Progress::default()));
            assert!(run(hw, 0x3000, None, Progress::default()));
            let sib = &hw.channels[0].siblings[PLACE.member];
            let ring = word(&sib.gpfifo_dma, 0).cast::<u64>();
            let entries = [1, 2, 3, 4].map(|i| unsafe { ring.add(i).read() } as u32);
            assert_eq!(entries, [0x5000 + INIT_AT as u32, 0x2000, 0x3000, 0]);
        });
    }

    #[test]
    fn the_kernel_reports_the_end_of_listed_entries() {
        with_queue(|hw| {
            hw.channels[0].siblings[PLACE.member].fence_pb_va = 0x5000;
            let mut fence = 0u64;
            let list = [0x2801_0023_2080u64, 0x2801_0024_2080].map(u64::to_le_bytes);
            let mut run = |list: &[u8], value| {
                let progress = Progress {
                    fence: &raw mut fence,
                    value,
                };
                let bar0 = &mut MappedBar0::unmapped();
                unsafe { hw.run_listed(bar0, PLACE, list, 0x12_3456_7890, progress, (0, 0)) }
            };
            assert!(run(&[], 1));
            assert!(run(list.as_flattened(), 2));
            // Every slot holds the end of a job that waits.
            for value in 3..=u64::from(FENCE_SLOTS) {
                assert!(run(&[], value));
            }
            assert!(!run(&[], 100));
            assert!(!run(&[], 1 << 32));
            let sib = &hw.channels[0].siblings[PLACE.member];
            let ring = word(&sib.gpfifo_dma, 0).cast::<u64>();
            let entries = [1, 2, 3, 4].map(|i| unsafe { ring.add(i).read() } as u32);
            assert_eq!(entries, [0x5000, 0x0023_2080, 0x0024_2080, 0x5040]);
            let end = word(&sib.fence_pb_dma, 0x40);
            let end = [1, 2, 3].map(|i| unsafe { end.add(i).read() });
            assert_eq!(end, [0x3456_7890, 0x12, 2]);
        });
    }

    #[test]
    fn large_rings_do_not_share_their_addresses() {
        with_queue(|hw| {
            let first = KMD_EXT_RINGS_VA_BASE;
            let sib = &mut hw.channels[0].siblings[PLACE.member];
            (sib.queue.entries, sib.gpfifo_va) = (0x1_0000, first);
            assert_eq!(hw.place_ring(0, 0x8_4000), Some(first + 0x8_4000));
            assert_eq!(hw.place_ring(0, 0x20_4000), Some(first + 0x20_4000));
            // Another address space.
            assert_eq!(hw.place_ring(1, 0x8_0000), Some(first));
            // The ring of a program is not in the way.
            hw.channels[0].siblings[PLACE.member].gpfifo_dma = None;
            assert_eq!(hw.place_ring(0, 0x8_0000), Some(first));
            assert_eq!(hw.place_ring(0, 0x100_0000), None);
        });
    }

    #[test]
    fn the_card_copies_a_list_in_memory_into_the_ring() {
        with_queue(|hw| {
            let fence = 0u64;
            let ring = u64::from(OWN_ENTRIES) * 8;
            let bytes = ring as usize + LISTS_BYTES;
            let sib = &mut hw.channels[0].siblings[PLACE.member];
            sib.gpfifo_dma = unsafe { DmaAllocation::alloc_coherent(bytes, DEFAULT_DMA_MAX_PHYS) };
            (sib.fence_pb_va, sib.gpfifo_va, sib.gp_put) = (0x5000, 0x10_0000, OWN_ENTRIES - 6);
            let run = |hw: &mut HwExecManager, count| {
                let progress = Progress {
                    fence: &raw const fence,
                    value: 1,
                };
                let bar0 = &mut MappedBar0::unmapped();
                let list = (0x8002_0000, count);
                unsafe { hw.run_in_memory(bar0, PLACE, list, 0x7000, progress, (0, 0)) }
            };
            assert!(!run(hw, 2), "how far the host reads ahead is not known");
            hw.channels[0].siblings[PLACE.member].queue.ahead = 3;
            assert!(!run(hw, OWN_ENTRIES));
            assert!(!run(hw, u32::MAX));
            let userd = &hw.channels[0].siblings[PLACE.member].userd_dma;
            unsafe { word(userd, USERD_GP_GET as usize).write(OWN_ENTRIES - 6) };
            assert!(run(hw, 2));
            let sib = &hw.channels[0].siblings[PLACE.member];
            assert_eq!(sib.gp_put, 2);
            let slot = |at: u32| {
                let slot = word(&sib.gpfifo_dma, at as usize * 8).cast::<u64>();
                unsafe { slot.read() }
            };
            let lists = 0x10_0000 + ring;
            let empty = lists + EMPTY_WORD as u64;
            let first = [6, 5, 4, 3].map(|i| slot(OWN_ENTRIES - i));
            assert_eq!(first[0] as u32, lists as u32);
            assert_eq!(first[1], 1 << 63);
            assert_eq!([first[2], first[3]].map(|e| e as u32), [empty as u32; 2]);
            assert_eq!(slot(1) as u32, 0x5000);
            let copy = word(&sib.gpfifo_dma, ring as usize);
            // One entry before the end of the ring, the other at its start.
            let at = |i| unsafe { copy.add(i).read() };
            assert_eq!([at(13), at(22)], [1, 1]);
            assert_eq!(at(18), 0x10_0000 + (OWN_ENTRIES - 1) * 8);
            assert_eq!(at(27), 0x10_0000);
        });
    }

    #[test]
    fn a_full_ring_takes_no_job() {
        with_queue(|hw| {
            // The host has read up to entry 0, so the last one stays empty.
            let runs = (0..OWN_ENTRIES)
                .take_while(|_| run(hw, 0x2000, None, Progress::default()))
                .count();
            assert_eq!(runs as u32, OWN_ENTRIES - 2);
            let userd = &hw.channels[0].siblings[PLACE.member].userd_dma;
            unsafe { word(userd, USERD_GP_GET as usize).write(1) };
            assert!(run(hw, 0x2000, None, Progress::default()));
            assert!(!run(hw, 0x2000, None, Progress::default()));
        });
    }

    #[test]
    fn jobs_of_the_kernel_stay_in_the_free_entries_of_a_program() {
        with_queue(|hw| {
            let sib = &mut hw.channels[0].siblings[PLACE.member];
            let mut ring = sib.gpfifo_dma.take().unwrap();
            sib.gpfifo_va = 0x1000;
            sib.queue.page = RingPage {
                va: 0x1000,
                address: 0,
                cpu: ring.as_mut_ptr().cast(),
            };
            let none = Progress::default();
            let free = hw_queue::FREE_ENTRIES;
            assert!((0..free).all(|_| run(hw, 0x2000, None, none)));
            assert!(!run(hw, 0x2000, None, none));
            // The program is ahead, so there are free ones again. It is not ahead with the same place later.
            assert!(run(hw, 0x2000, Some(0x40), none));
            assert!((1..free).all(|_| run(hw, 0x2000, Some(0x40), none)));
            assert!(!run(hw, 0x2000, Some(0x40), none));
            let kick = Kick {
                put: 0x60,
                channel: 0,
                count: 2,
                ..Kick::default()
            };
            let bar0 = &mut MappedBar0::unmapped();
            unsafe { hw.kick(bar0, PLACE, &kick, false, (0, 0)) };
            assert!(run(hw, 0x2000, None, none));
            assert_eq!(hw.channels[0].siblings[PLACE.member].gp_put, 0x61);
            hw.channels[0].siblings[PLACE.member].queue.page = RingPage::default();
        });
    }

    #[test]
    fn a_new_manager_does_not_know_the_queues_of_the_last_one() {
        let shared = Box::new(unsafe { core::mem::zeroed() });
        let names = [(); 2]
            .map(|()| unsafe { (*HwExecManager::alloc_uninit(&raw const *shared)).name_queue() });
        assert_ne!(names[0].handle(), names[1].handle());
    }

    #[test]
    fn a_context_with_queues_has_more_members() {
        with_queue(|hw| {
            hw.end_queues(PLACE.channel, 0);
            let members = &mut hw.channels[1].siblings;
            assert_eq!(members.len(), GR0_SIBLING_COUNT);
            assert!(members.grow() && members.grow());
            members[MOST - 1].chan_handle = 5;
            assert_eq!(members.iter().filter(|s| s.chan_handle != 0).count(), 1);
            members.free();
            assert_eq!(members.len(), GR0_SIBLING_COUNT);
        });
    }

    #[test]
    fn a_closed_queue_takes_no_job() {
        with_queue(|hw| {
            hw.end_queues(PLACE.channel, 0);
            assert!(!run(hw, 0x2000, None, Progress::default()));
        });
    }

    #[test]
    fn windows_hears_once_of_lost_jobs_and_again_after_a_reset() {
        with_queue(|hw| {
            let mut fence = 4u64;
            let progress = Progress {
                fence: &raw mut fence,
                value: 6,
            };
            assert!(run(hw, 0x2000, None, progress));
            hw.call_queue(PLACE, 0x1230);
            assert_eq!(hw.word_owed(0), None);
            hw.channels[PLACE.channel].node_ordinal = 1;
            hw.end_queues(PLACE.channel, 32);
            let job = LostJob {
                node: 1,
                queue: 0x1230,
                fence: 5,
                code: 32,
            };
            assert_eq!(hw.word_owed(0), Some((PLACE.channel, job)));
            assert_eq!(hw.word_owed(PLACE.channel + 1), None);
            hw.word_sent(PLACE.channel);
            assert_eq!(hw.word_owed(0), None);
            hw.word_again();
            assert_eq!(hw.word_owed(0), Some((PLACE.channel, job)));
            fence = u64::MAX;
            let job = LostJob { fence, ..job };
            assert_eq!(hw.word_owed(0), Some((PLACE.channel, job)));
        });
    }

    #[test]
    fn a_context_stands_still_when_no_fence_has_moved_since_the_last_look() {
        with_queue(|hw| {
            let mut fence = 0u64;
            let progress = Progress {
                fence: &raw mut fence,
                value: 2,
            };
            assert!(run(hw, 0x2000, None, progress));
            assert!(!hw.stands_still(PLACE.channel));
            assert!(hw.stands_still(PLACE.channel));
            unsafe { progress.fence.cast_mut().write_volatile(1) };
            assert!(!hw.stands_still(PLACE.channel));
        });
    }
}
