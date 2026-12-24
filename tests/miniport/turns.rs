//! Programs with long jobs share the nodes for CUDA: the entry points of the driver, its completion poller and its threads, with
//! a model of the scheduler of Windows on one side and of the card on the other, in any order.
//!
//! The model of `dxgmms2` has the checks that end in bug check 0x119. The card executes what the driver has written into the
//! rings and pushbuffers. Both notice a job that runs twice or not at all, and a program that runs while Windows has no work of
//! it in the hands of the driver.
use super::*;
use crate::gsp_session::GspRuntimeSession;
use crate::host;
use crate::hw_exec::{HwChannel, HwExecManager, GPFIFO_ENTRIES, STOP_DONE};
use core::ptr::{from_mut, null_mut};
use nv_win_core::channels::{GpEntry, HostFormat};
use nv_win_core::fifo::USERD_GP_PUT;
use nv_win_core::rmapi::cuda;
use std::alloc::{alloc_zeroed, Layout};
use std::boxed::Box;
use std::collections::{BTreeSet, VecDeque};
use std::vec::Vec;

const JOBS: u64 = 0x40_0000_0000;
const PUSHBUFFERS: u64 = 0x1_0000_0000;
const SEMAPHORES: u64 = 0x2_0000_0000;
const PUSHBUFFER_BYTES: usize = 0x1_0000;

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

struct Packet {
    job: usize,
    again: bool,
    /// It goes through the queue of the card, and not at once into the ring of its channel.
    queued: bool,
    /// Windows knows the packet by the address of this.
    private: Box<[u8; 0x40]>,
}

impl Packet {
    fn new(job: usize, queued: bool) -> Self {
        let mut private = Box::new([0; 0x40]);
        let entry = GpEntry::encode(
            HostFormat::Hopper { segment_base: 0 },
            JOBS + job as u64 * 0x1000,
            64,
            false,
        )
        .unwrap();
        if queued {
            private[..16].copy_from_slice(present::MARK.map(u32::to_le_bytes).as_flattened());
        } else {
            private[..4].copy_from_slice(&nv_win_abi::wddm::NVL_ESC_SIGNATURE.to_le_bytes());
            private[0x0c..0x10].copy_from_slice(&0x30u32.to_le_bytes());
            private[0x30..0x38].copy_from_slice(&entry.0.to_le_bytes());
        }
        Self {
            job,
            again: false,
            queued,
            private,
        }
    }
}

struct Program {
    node: usize,
    context: Box<WddmContextWrapper>,
    packets: VecDeque<Packet>,
    /// So many packets at the front are in the hands of the driver.
    sent: usize,
    lost: bool,
    // Its channel on the card.
    get: u32,
    job: usize,
    left: usize,
    stands: bool,
    dead: bool,
}

enum InHand {
    Job(usize, usize, u32),
    Preemption(u32),
}

/// One node in the scheduler of Windows.
struct Node {
    ordinal: u32,
    hands: VecDeque<InHand>,
    sent: u32,
    completed: u32,
    asked: u32,
    open: bool,
}

struct World {
    ctx: *mut WddmAdapterContext,
    dice: Dice,
    nodes: Vec<Node>,
    programs: Vec<Program>,
    cap: usize,
    /// How long each job runs.
    times: Vec<usize>,
    failing: BTreeSet<usize>,
    ran: BTreeSet<usize>,
    done: BTreeSet<usize>,
    refuses: bool,
    trouble: bool,
    step: usize,
    nested: bool,
    taken_back: usize,
    came_again: usize,
    refused: usize,
}

fn behind(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

fn pushbuffer(i: usize) -> u64 {
    PUSHBUFFERS + i as u64 * 0x10_0000
}

/// Channel number `i` of the driver.
unsafe fn channel(ctx: *mut WddmAdapterContext, i: usize) -> &'static mut HwChannel {
    unsafe { &mut (*(*ctx).hw_exec).channels[i] }
}

impl World {
    fn completed(&mut self, n: usize, fence: u32, failed: bool) {
        let node = &mut self.nodes[n];
        assert!(
            !behind(node.completed, fence) && !behind(fence, node.sent),
            "bug check 0x119: node {n}: {fence:#x} is not in {:#x}..{:#x}",
            node.completed,
            node.sent
        );
        while node.completed != fence {
            let Some(InHand::Job(i, job, number)) = node.hands.pop_front() else {
                panic!("bug check 0x119: node {n}: nothing has fence {fence:#x}");
            };
            node.completed = number;
            let program = &mut self.programs[i];
            assert_eq!(program.packets.pop_front().unwrap().job, job);
            program.sent -= 1;
            assert!(self.done.insert(job));
            program.lost |= failed && number == fence;
            // Behind a failed job everything of its program counts as done.
            assert!(
                self.ran.contains(&job) || program.lost,
                "job {job} is reported and has not ended"
            );
        }
    }

    fn preempted(&mut self, n: usize, request: u32, last: u32) {
        assert!(self.nodes[n].open && self.nodes[n].asked == request);
        assert_eq!(
            self.nodes[n].completed, last,
            "bug check 0x119: node {n}: the last one"
        );
        loop {
            match self.nodes[n].hands.pop_front().expect("the request") {
                InHand::Preemption(number) => {
                    assert_eq!(number, request);
                    break;
                }
                InHand::Job(i, job, _) => {
                    let program = &mut self.programs[i];
                    let packet = program.packets.iter_mut().find(|p| p.job == job);
                    packet.unwrap().again = true;
                    program.sent -= 1;
                    self.taken_back += 1;
                }
            }
        }
        assert!(self.nodes[n].hands.is_empty());
        self.nodes[n].open = false;
    }

    fn works_for(&self, i: usize) -> bool {
        let of_it = |h: &InHand| matches!(h, InHand::Job(j, _, _) if *j == i);
        self.nodes[self.programs[i].node].hands.iter().any(of_it)
    }

    /// The card for a moment.
    fn work(&mut self) {
        for i in 0..self.programs.len() {
            unsafe { self.work_for(i) };
        }
    }

    unsafe fn work_for(&mut self, i: usize) {
        if self.programs[i].stands || self.programs[i].dead {
            return;
        }
        let ch = unsafe { channel(self.ctx, i) };
        loop {
            let (left, job) = (self.programs[i].left, self.programs[i].job);
            if left != 0 {
                assert!(
                    self.works_for(i),
                    "program {i} runs, and Windows does not know it"
                );
                self.programs[i].left -= 1;
                if left == 1 && self.failing.contains(&job) {
                    self.programs[i].dead = true;
                    // What the messages of GSP-RM do.
                    ch.stopping.store(STOP_DONE, Ordering::Release);
                } else if left == 1 {
                    assert!(self.ran.insert(job), "job {job} ran twice");
                }
                return;
            }
            let word = |memory: &crate::dma::DmaAllocation, at: usize| unsafe {
                memory.as_ptr().add(at).cast::<u32>().read_volatile()
            };
            let put = word(ch.userd_dma.as_ref().unwrap(), USERD_GP_PUT as usize);
            let get = self.programs[i].get;
            if get == put {
                return;
            }
            self.programs[i].get = (get + 1) % GPFIFO_ENTRIES;
            let ring = ch.gpfifo_dma.as_ref().unwrap();
            let entry = u64::from(word(ring, get as usize * 8))
                | u64::from(word(ring, get as usize * 8 + 4)) << 32;
            let (va, words) = (entry & 0xff_ffff_fffc, (entry >> 42) as usize & 0x1f_ffff);
            if va >= JOBS {
                let job = ((va - JOBS) / 0x1000) as usize;
                self.programs[i].job = job;
                self.programs[i].left = self.times[job];
                continue;
            }
            let mut at = (va - pushbuffer(i)) as usize;
            let end = at + words * 4;
            while at < end {
                let pb = ch.fence_pb_dma.as_mut().unwrap();
                match word(pb, at) {
                    0x2005_0017 => {
                        let [low, high, payload, execute] =
                            [4, 8, 12, 20].map(|n| word(pb, at + n));
                        let to = u64::from(low) | u64::from(high) << 32;
                        assert_eq!(execute & 7, 1);
                        assert_eq!(to, SEMAPHORES + i as u64 * 0x10_0000);
                        let semaphore = ch.sem_dma.as_mut().unwrap().as_mut_ptr();
                        unsafe { semaphore.cast::<u32>().write_volatile(payload) };
                        at += 24;
                    }
                    0x2001_0008 => at += 8,
                    other => panic!("the card does not know {other:#x} at {at:#x}"),
                }
            }
        }
    }
}

fn world(handle: Handle) -> &'static mut World {
    unsafe { &mut *handle.cast::<World>() }
}

unsafe extern "system" fn at_interrupt(
    _: Handle,
    callback: unsafe extern "system" fn(Pvoid) -> u8,
    data: Pvoid,
    _message: u32,
    returned: *mut u8,
) -> NtStatusRaw {
    unsafe { *returned = callback(data) };
    NtStatus::SUCCESS.raw()
}

unsafe extern "system" fn notified(handle: Handle, args: *const DxgkArgCbNotifyInterruptData) {
    let (p, w) = (unsafe { &*args }, world(handle));
    let find = |ordinal: u32| w.nodes.iter().position(|n| n.ordinal == ordinal).unwrap();
    match p.interrupt_type {
        1 => {
            let n = find(p.node_ordinal);
            w.completed(n, p.submission_fence_id, false);
        }
        2 => {
            let n = find(p.engine_ordinal);
            w.preempted(n, p.submission_fence_id, p.node_ordinal);
        }
        INTERRUPT_DMA_PAGE_FAULTED => {
            let n = find(p.payload_tail[3] as u32);
            w.completed(n, p.submission_fence_id, true);
        }
        other => panic!("interrupt type {other}"),
    }
}

unsafe extern "system" fn dpc(_: Handle) -> u8 {
    1
}

/// `VidSchiSubmitQueueCommand`: nothing goes to a node while a request for it is open.
unsafe fn submit(w: *mut World, n: usize) {
    let (ctx, arg) = {
        let w = unsafe { &mut *w };
        if w.nodes[n].open || w.nodes[n].hands.len() >= w.cap {
            return;
        }
        let count = w.programs.len();
        let first = w.dice.below(count);
        let ready = |p: &Program| p.node == n && !p.lost && p.sent < p.packets.len();
        let mut order = (0..count).map(|k| (first + k) % count);
        let Some(i) = order.find(|&i| ready(&w.programs[i])) else {
            return;
        };
        let node = &mut w.nodes[n];
        let program = &mut w.programs[i];
        let packet = &mut program.packets[program.sent];
        program.sent += 1;
        node.sent = node.sent.wrapping_add(1);
        node.hands.push_back(InHand::Job(i, packet.job, node.sent));
        w.came_again += usize::from(packet.again);
        let mut arg: DxgkArgSubmitCommandVirtual = unsafe { core::mem::zeroed() };
        arg.h_context = from_mut(&mut *program.context).cast();
        arg.node_ordinal = node.ordinal;
        arg.submission_fence_id = node.sent;
        arg.flags = if packet.again { RESUBMISSION } else { 0 };
        arg.dma_buffer_private_data = packet.private.as_mut_ptr().cast();
        arg.dma_buffer_private_data_size = 0x40;
        arg.dma_buffer_umd_private_data_size = 0x40;
        if packet.queued {
            arg.dma_buffer_virtual_address = JOBS + packet.job as u64 * 0x1000;
            arg.dma_buffer_size = 64;
        }
        (w.ctx, arg)
    };
    let status = unsafe { dxgk_ddi_submit_command_virtual(ctx.cast(), &arg) };
    assert_eq!(status, 0);
}

/// `VidSchiSubmitPreemptionCommand`: another program has waited long enough.
unsafe fn ask(w: *mut World, n: usize) {
    let (ctx, args) = {
        let w = unsafe { &mut *w };
        let node = &mut w.nodes[n];
        if node.open || node.hands.is_empty() {
            return;
        }
        node.open = true;
        node.asked = node.asked.wrapping_add(1);
        node.hands.push_back(InHand::Preemption(node.asked));
        let args = DxgkArgPreemptCommand {
            preemption_fence_id: node.asked,
            node_ordinal: node.ordinal,
            engine_ordinal: 0,
            flags: 0,
        };
        (w.ctx, args)
    };
    assert_eq!(unsafe { dxgk_ddi_preempt_command(ctx.cast(), &args) }, 0);
}

/// Something happens on another processor.
unsafe fn one_step(w: *mut World) {
    let (count, busy) = unsafe { ((*w).programs.len(), (*w).step < 2500) };
    let (what, n) = unsafe { ((*w).dice.below(7), (*w).dice.below(3)) };
    match what {
        0 if busy && unsafe { (*w).dice.one_in(4) } => {
            let w = unsafe { &mut *w };
            let i = w.dice.below(count);
            if !w.programs[i].lost {
                let job = w.times.len();
                w.times.push([1, 3, 30, 200][w.dice.below(4)]);
                let queued = w.dice.one_in(3);
                w.programs[i].packets.push_back(Packet::new(job, queued));
                if w.trouble && w.dice.one_in(12) {
                    w.failing.insert(job);
                }
            }
        }
        1 if unsafe { (*w).dice.one_in(3) } => unsafe { ask(w, n) },
        2 | 3 => unsafe { submit(w, n) },
        // A thread of its own waits for the session with GSP-RM.
        4 if unsafe { GspLockGuard::try_acquire(&(*(*w).ctx).gsp_lock).is_some() } => {
            host::run_thread();
        }
        _ => {}
    }
    unsafe { (*w).work() };
}

/// The other processors go on wherever the driver asks for the time, holds no spin lock, or sleeps.
fn time_passes(w: usize) {
    let w = w as *mut World;
    if core::mem::replace(unsafe { &mut (*w).nested }, true) {
        return;
    }
    if unsafe { (*w).dice.one_in(2) } {
        host::pass_time([20, 100, 400][unsafe { (*w).dice.below(3) }]);
        // Now and then the processor of the poller has other things to do for long.
        let most = [4, 60][usize::from(unsafe { (*w).dice.one_in(16) })];
        for _ in 0..unsafe { (*w).dice.below(most) } {
            unsafe { one_step(w) };
        }
        let w = unsafe { &mut *w };
        w.step += 1;
        for program in w.programs.iter_mut().filter(|p| p.lost) {
            // Windows drops what a lost program still had.
            let keep = program.sent;
            program.packets.truncate(keep);
        }
        let all_done = w.programs.iter().all(|p| p.packets.is_empty());
        if w.step >= 2500 && all_done && host::threads() == 0 {
            unsafe { (*w.ctx).poller_stop.store(1, Ordering::Release) };
        }
        assert!(w.step < 60_000, "a job never ended");
    }
    unsafe { (*w).nested = false };
}

/// Others go on while GSP-RM works for a thread, and before the thread has noted the answer.
unsafe fn meanwhile(w: *mut World) {
    for _ in 0..unsafe { (*w).dice.below(6) } {
        let (what, n) = unsafe { ((*w).dice.below(4), (*w).dice.below(3)) };
        match what {
            0 => unsafe { submit(w, n) },
            1 => unsafe { ask(w, n) },
            _ => unsafe { (*w).work() },
        }
    }
}

/// GSP-RM takes a group off the card or lets it go on.
fn switched(w: usize, context: u32, run: bool) -> bool {
    let w = w as *mut World;
    unsafe { meanwhile(w) };
    let refused = {
        let w = unsafe { &mut *w };
        let refused = !run && w.refuses && w.dice.one_in(4);
        w.refused += usize::from(refused);
        let mut programs = w.programs.iter_mut();
        let program = programs.find(|p| p.context.handle == context).unwrap();
        // Also one that it could not take off may stand until it is told to run.
        program.stands = !run;
        refused
    };
    unsafe { meanwhile(w) };
    !refused
}

fn round(ctx: &mut WddmAdapterContext, round: u64) -> [usize; 4] {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15 ^ ((round + 1) * 0x1_0001));
    ctx.hw_exec = unsafe { HwExecManager::alloc_uninit(&raw const ctx.shared) };
    ctx.gsp_session = unsafe { GspRuntimeSession::alloc_uninit() };
    assert!(!ctx.hw_exec.is_null() && !ctx.gsp_session.is_null());
    ctx.poller_thread = core::ptr::dangling_mut::<u64>().cast();
    let adapter = from_mut(ctx);
    let start = [0u32, 0x7fff_fff0, 0xffff_ffe0][dice.below(3)];
    let node = |ordinal| Node {
        ordinal,
        hands: VecDeque::new(),
        sent: start,
        completed: start,
        asked: 0,
        open: false,
    };
    // Two nodes for CUDA and the one for graphics, whose programs cannot be stopped.
    let nodes = Vec::from([node(cuda::FIRST), node(cuda::FIRST + 1), node(0)]);
    let count = 2 + dice.below(5);
    let mut programs = Vec::new();
    unsafe { (*ctx.hw_exec).test_channels(count as u32) };
    for i in 0..count {
        let n = [0, 0, 0, 1, 2][dice.below(5)];
        let mut context: Box<WddmContextWrapper> = unsafe { Box::new(core::mem::zeroed()) };
        context.adapter = adapter;
        context.handle = 0xc000_0001 + i as u32;
        context.node_ordinal = nodes[n].ordinal;
        let memory = |bytes| unsafe {
            crate::dma::DmaAllocation::alloc_coherent(bytes, crate::dma::DEFAULT_DMA_MAX_PHYS)
        };
        let ch = unsafe { &mut (*ctx.hw_exec).channels[i] };
        ch.in_use = true;
        ch.ready = true;
        ch.preempt_va = u64::from(n != 2);
        ch.context_handle = context.handle;
        ch.node_ordinal = context.node_ordinal;
        ch.chan_handle = 0x71 + i as u32;
        ch.work_submit_token = 0x100 + i as u32;
        ch.gpfifo_va = 0x3_0000_0000 + i as u64 * 0x10_0000;
        ch.fence_pb_va = pushbuffer(i);
        ch.sem_va = SEMAPHORES + i as u64 * 0x10_0000;
        ch.gpfifo_dma = memory(GPFIFO_ENTRIES as usize * 8);
        ch.fence_pb_dma = memory(PUSHBUFFER_BYTES);
        ch.sem_dma = memory(0x1000);
        ch.userd_dma = memory(0x1000);
        let sem = ch.sem_dma.as_ref().unwrap().as_ptr() as u64;
        ch.sem_cpu_va.store(sem, Ordering::Release);
        programs.push(Program {
            node: n,
            context,
            packets: VecDeque::new(),
            sent: 0,
            lost: false,
            get: 0,
            job: 0,
            left: 0,
            stands: false,
            dead: false,
        });
    }
    for n in &nodes {
        ctx.nodes.submitted[n.ordinal as usize].store(start, Ordering::Release);
        ctx.nodes.notified[n.ordinal as usize].store(start, Ordering::Release);
    }
    let cap = [1, 2, 3, 16][dice.below(4)];
    let refuses = dice.one_in(6);
    let trouble = dice.one_in(4);
    let mut w = Box::new(World {
        ctx: adapter,
        dice,
        nodes,
        programs,
        cap,
        times: Vec::new(),
        failing: BTreeSet::new(),
        ran: BTreeSet::new(),
        done: BTreeSet::new(),
        refuses,
        trouble,
        step: 0,
        nested: false,
        taken_back: 0,
        came_again: 0,
        refused: 0,
    });
    let w: *mut World = &mut *w;
    ctx.dxgk_interface.device_handle = w.cast();
    ctx.dxgk_interface.dxgk_cb_synchronize_execution = Some(at_interrupt);
    ctx.dxgk_interface.dxgk_cb_notify_interrupt = Some(notified);
    ctx.dxgk_interface.dxgk_cb_queue_dpc = Some(dpc);
    host::keep_threads(true);
    host::on_switch(Some((switched, w as usize)));
    host::on_time(Some((time_passes, w as usize)));
    unsafe { hw_completion_poller(adapter.cast()) };
    host::on_time(None);
    host::on_switch(None);
    host::keep_threads(false);
    let w = unsafe { &mut *w };
    let counts = [w.done.len(), w.taken_back, w.came_again, w.refused];
    for i in 0..count {
        let ch = unsafe { channel(w.ctx, i) };
        ch.gpfifo_dma = None;
        ch.fence_pb_dma = None;
        ch.sem_dma = None;
        ch.userd_dma = None;
    }
    unsafe {
        ExFreePoolWithTag(ctx.hw_exec.cast(), NVWIN_POOL_TAG);
        ExFreePoolWithTag(ctx.gsp_session.cast(), NVWIN_POOL_TAG);
    }
    ctx.hw_exec = null_mut();
    ctx.gsp_session = null_mut();
    counts
}

/// An adapter as `DxgkDdiAddDevice` makes it, without a card.
fn with_adapter(f: impl FnOnce(&mut WddmAdapterContext) + Send) {
    let run = move || {
        let layout = Layout::new::<WddmAdapterContext>();
        let ctx = unsafe { alloc_zeroed(layout) }.cast::<WddmAdapterContext>();
        assert!(!ctx.is_null());
        unsafe {
            (&raw mut (*ctx).dxgk_interface).write(DxgkInterface::empty());
            (&raw mut (*ctx).state_lock).write(SpinLock::uninit());
            (&raw mut (*ctx).bar0_map).write(MappedBar0::unmapped());
            (&raw mut (*ctx).adapter).write(GpuAdapter::new_added());
            let c = &mut *ctx;
            c.state_lock.init();
            c.rm_server.init_zeroed();
            c.wddm_state.init_zeroed();
            c.display.init_zeroed();
            c.surface_memory = allocation::Memory::new(None);
            f(c);
            std::alloc::dealloc(ctx.cast(), layout);
        }
    };
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(32 * 1024 * 1024);
        thread.spawn_scoped(scope, run).unwrap();
    });
}

#[test]
fn long_programs_take_turns_without_a_mistake() {
    let mut all = [0; 4];
    assert!(crate::hw_exec::join_cards(true));
    for n in 0..300 {
        with_adapter(|ctx| {
            let counts = round(ctx, n);
            (0..4).for_each(|i| all[i] += counts[i]);
        });
    }
    crate::hw_exec::leave_cards();
    std::println!("jobs, taken back, came again, refused: {all:?}");
    // All of it did happen, and often.
    assert!(all[0] > 30_000 && all[1] > 5_000 && all[2] > 5_000 && all[3] > 100);
}
