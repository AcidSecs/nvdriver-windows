//! 621.01 single-member paging queue. The channel owns the GP and PB
//! views. Its VA-space owner supplies a registered alias for the shared
//! scheduler allocation and a different alias for the padding target.
//! These are not interchangeable with a channel's private fence page.
use super::{
    DmaAllocation, HwChannel, MappedBar0, MmioAccess, Ordering,
    NV_VIRTUAL_FUNCTION_DOORBELL_BAR0 as BELL, USERD_GP_GET, USERD_GP_PUT,
};
use core::ptr::{self, NonNull};
use nv_win_core::{
    scheduler::{
        copy::primary::{Binding, Device, Failure, Producer, Request},
        push::Writer,
        ring::{Controller, Event, Get},
        semaphore::Layout,
        TRACKING_LIMIT,
    },
    wddm_state::PAGING_NODE,
};

/// Both mappings must already be live. The adapter's scheduler table
/// remains pinned independently of channel-local GP, USERD and PB.
pub struct Registration {
    pub binding: Binding,
    pub layout: Layout,
    pub cpu: NonNull<u8>,
    pub bytes: usize,
    pub pad_bytes: usize,
    pub rows: u32,
    pub channel_flags: u32,
}

/// Starting with an existing queue requires a quiescent publication
/// boundary and the exact next PB offset. Never infer these from a bell
/// or a completion value.
pub enum Start {
    Cold,
    Published { put: u32, cursor: u32, free: u32 },
}

// The manager is zero initialized in nonpaged storage. An explicit zero
// tag is required. Keep the producer inline so issuing and retrying work
// never requires a pool allocation.
#[repr(u8)]
#[allow(clippy::large_enum_variant)]
pub(super) enum Queue {
    Empty = 0,
    Registered(Registered) = 1,
}

pub(super) struct Registered {
    producer: Producer,
    layout: Layout,
    receipt: NonNull<u32>,
    header: usize,
    owner: (u32, u32, u32),
    gp_bytes: usize,
    pb_bytes: usize,
}

impl HwChannel {
    pub(crate) fn primary_bound(&self) -> bool {
        matches!(self.primary, Queue::Registered(_))
    }
    fn identity(&self) -> (u32, u32, u32) {
        (self.rm_client, self.chan_handle, self.context_handle)
    }
    fn primary_owner(&self) -> bool {
        self.in_use
            && self.node_ordinal == PAGING_NODE
            && self.engine_ordinal.load(Ordering::Acquire) == 0
            && self.num_siblings == 0
            && self.chan_handle != 0
            && self.rm_client != 0
            && self.context_handle != 0
            && self.work_submit_token != 0
            && self.gpfifo_va != 0
            && self.gpfifo_va & 7 == 0
            && self.sem_cpu_va.load(Ordering::Acquire) == 0
    }
    /// Bind once under exclusive channel ownership before worker access.
    /// # Safety
    /// The caller owns a live GPU registration of the specified GP capacity,
    /// header, USERD, initialized padding and scheduler mappings. The CPU
    /// address covers the supplied extent of the same scheduler allocation
    /// as registered_base, and stays live until after disarm. No other
    /// producer can write this channel or race the initial cursor snapshot.
    #[inline(never)]
    pub unsafe fn bind_primary(&mut self, reg: Registration, start: Start) -> Result<(), Failure> {
        let b = reg.binding;
        let c = b.channel;
        if self.primary_bound() || !self.primary_owner() {
            return Err(Failure::Ownership);
        }
        if b.engine.role != 0x1d
            || !b.engine.preferred
            || reg.channel_flags & 4 == 0
            || c.flags & 0x62 != 0x60
            || reg.rows <= 2
            || c.reserved_count == 0
        {
            return Err(Failure::Unsupported);
        }
        let header = reg.rows as usize * 32;
        let gp_bytes = b.capacity as usize * 8;
        let pb_bytes = header + (b.usable as usize + 64) * 4;
        // At most 28 words for a group and 120 for the wrap decision.
        // One lane is the sole producer, and a slot remains charged
        // through retirement. Even a full retained lane cannot lap PB.
        if b.usable < 28 * TRACKING_LIMIT + 120
            || b.pb_base
                != self
                    .fence_pb_va
                    .checked_add(header as u64)
                    .ok_or(Failure::Mapping)?
            || c.tracking_base != Some(self.fence_pb_va)
            || self.fence_pb_va == 0
            || self.fence_pb_va.checked_add(pb_bytes as u64).is_none()
            || self.gpfifo_va.checked_add(gp_bytes as u64).is_none()
            || reg.bytes > isize::MAX as usize
            || reg.cpu.as_ptr().addr() & 3 != 0
            || c.mapped_bytes > reg.bytes as u64
            || reg.layout.capacity_bytes() as u64 > c.mapped_bytes
            || c.registered_base == 0
            || c.registered_base & 3 != 0
            || c.registered_base.checked_add(c.mapped_bytes).is_none()
            || c.reserved_target == 0
            || c.reserved_target & 3 != 0
            || reg.pad_bytes < 0x2000
            || c.reserved_target.checked_add(0x2000).is_none()
        {
            return Err(Failure::Mapping);
        }
        let offsets = reg
            .layout
            .offsets(c.node, c.member, c.member, c.mapped_bytes)
            .ok_or(Failure::Mapping)?;
        let (put, free, cursor) = match start {
            Start::Cold => (0, 0, 0),
            Start::Published { put, cursor, free } => (put, free, cursor),
        };
        if put != self.gp_put {
            return Err(Failure::Ownership);
        }
        let producer = Producer::new(b, put, free, cursor)?;
        let mut storage = Storage::new(
            &mut self.gpfifo_dma,
            &mut self.fence_pb_dma,
            &mut self.userd_dma,
            gp_bytes,
            pb_bytes,
            header,
        )?;
        if matches!(start, Start::Cold) {
            // 140e30674 sets exactly the tracking DWORD at raw +40.
            storage.tracking_init();
        }
        let receipt = unsafe { reg.cpu.add(offsets.completion as usize).cast::<u32>() };
        self.primary = Queue::Registered(Registered {
            producer,
            layout: reg.layout,
            receipt,
            header,
            owner: self.identity(),
            gp_bytes,
            pb_bytes,
        });
        Ok(())
    }

    pub(crate) fn primary_receipt(&self) -> Option<u32> {
        let Queue::Registered(q) = &self.primary else {
            return None;
        };
        if !self.ready || !self.primary_owner() || self.identity() != q.owner {
            return None;
        }
        // 140e2597a reads only descriptor 508. The other rows have
        // different writers and are not evidence of CE completion.
        let value = unsafe { q.receipt.as_ptr().read_volatile() };
        load_fence();
        Some(value)
    }

    #[inline(never)]
    pub(crate) fn issue_primary(
        &mut self,
        bar: &mut MappedBar0,
        request: Request<'_>,
        begin: impl FnOnce() -> bool,
    ) -> Result<(), Failure> {
        let owner = self.identity();
        if !self.ready || !self.primary_owner() || !bar.contains32(BELL) {
            return Err(Failure::Ownership);
        }
        let Queue::Registered(q) = &mut self.primary else {
            return Err(Failure::Ownership);
        };
        if owner != q.owner || self.gp_put != q.producer.position().published {
            return Err(Failure::Ownership);
        }
        let storage = Storage::new(
            &mut self.gpfifo_dma,
            &mut self.fence_pb_dma,
            &mut self.userd_dma,
            q.gp_bytes,
            q.pb_bytes,
            q.header,
        )?;
        let mut io = Io {
            storage,
            bar,
            token: &self.work_submit_token,
        };
        let result = q.producer.submit(&q.layout, request, &mut io, begin);
        // A prefix can already have been published on a credit stall.
        self.gp_put = q.producer.position().published;
        result.map(|_| ())
    }
}

struct Storage<'a> {
    gp: &'a mut DmaAllocation,
    pb: &'a mut DmaAllocation,
    userd: &'a mut DmaAllocation,
    header: usize,
}

impl<'a> Storage<'a> {
    fn new(
        gp: &'a mut Option<DmaAllocation>,
        pb: &'a mut Option<DmaAllocation>,
        userd: &'a mut Option<DmaAllocation>,
        gp_bytes: usize,
        pb_bytes: usize,
        header: usize,
    ) -> Result<Self, Failure> {
        let gp = gp.as_mut().ok_or(Failure::Mapping)?;
        let pb = pb.as_mut().ok_or(Failure::Mapping)?;
        let userd = userd.as_mut().ok_or(Failure::Mapping)?;
        if gp.size() < gp_bytes
            || pb.size() < pb_bytes
            || userd.size() < USERD_GP_PUT as usize + 4
            || gp.as_ptr().addr() & 7 != 0
            || pb.as_ptr().addr() & 3 != 0
            || userd.as_ptr().addr() & 3 != 0
        {
            return Err(Failure::Mapping);
        }
        Ok(Self {
            gp,
            pb,
            userd,
            header,
        })
    }
    fn tracking_init(&mut self) {
        unsafe {
            self.pb
                .as_mut_ptr()
                .add(0x40)
                .cast::<u32>()
                .write_volatile(u32::MAX);
        }
    }
}
struct Io<'a> {
    storage: Storage<'a>,
    bar: &'a mut MappedBar0,
    token: &'a u32,
}

#[inline]
fn load_fence() {
    unsafe {
        core::arch::asm!("lfence", options(nostack, preserves_flags));
    }
}

impl Controller for Io<'_> {
    fn sample(&mut self, g: Get) -> u32 {
        let s = &self.storage;
        unsafe {
            match g {
                Get::Tracking => s.pb.as_ptr().add(0x40),
                Get::Userd => s.userd.as_ptr().add(USERD_GP_GET as usize),
            }
            .cast::<u32>()
            .read_volatile()
        }
    }
    fn issue(&mut self, ev: Event) {
        let s = &mut self.storage;
        match ev {
            Event::Slot(i, entry) => {
                // Ring guarantees a slot below the bound GP capacity.
                assert!((i as usize) < s.gp.size() / 8);
                unsafe {
                    s.gp.as_mut_ptr()
                        .cast::<u64>()
                        .add(i as usize)
                        .write_volatile(entry.0);
                }
            }
            Event::Fence => unsafe {
                core::arch::asm!("sfence", options(nostack, preserves_flags));
            },
            Event::Put(p) => unsafe {
                s.userd
                    .as_mut_ptr()
                    .add(USERD_GP_PUT as usize)
                    .cast::<u32>()
                    .write_volatile(p);
            },
            Event::ReadBack => unsafe {
                let _ = s
                    .userd
                    .as_ptr()
                    .add(USERD_GP_PUT as usize)
                    .cast::<u32>()
                    .read_volatile();
            },
            Event::Doorbell => self
                .bar
                .write32(BELL, unsafe { ptr::read_volatile(self.token) }),
            Event::Sample(_) => unreachable!(),
        }
    }
}
impl Writer for Io<'_> {
    fn write(&mut self, offset: u32, words: &[u32]) {
        let s = &mut self.storage;
        let at = s.header + 4 * offset as usize;
        assert!(at <= s.pb.size() && words.len() <= (s.pb.size() - at) / 4);
        let p = unsafe { s.pb.as_mut_ptr().add(at).cast::<u32>() };
        for (i, w) in words.iter().enumerate() {
            unsafe {
                p.add(i).write_volatile(*w);
            }
        }
    }
}
impl Device for Io<'_> {
    fn descriptor(&mut self, entry: &u64) -> u64 {
        let value = unsafe { ptr::read_volatile(entry) };
        load_fence();
        value
    }
}

#[cfg(test)]
impl HwChannel {
    pub(crate) fn test_client(&mut self, client: u32) {
        self.rm_client = client;
    }
}
