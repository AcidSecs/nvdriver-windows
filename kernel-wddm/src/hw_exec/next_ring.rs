//! Gives a hardware queue a larger ring while it runs. See `nv_win_core::channels::next_ring`.
//!
//! GSP-RM changes the ring and the USERD of the channel when a method of the program comes to it, so the kernel cannot see when that
//! is. It only knows that it has happened once the card has read an entry of the new ring.

use super::*;
use nv_win_core::channels::hw_queue::RingChange;
use nv_win_core::channels::next_ring::{RingRequest, Update, CTRL_DEFER, CTRL_REMOVE};
use nv_win_core::gpu::gsp_rpc::func;
use nv_win_core::gpu::system_memory;

/// There is none.
const NONE: u32 = 0;
/// The program has its token, and the address is not known yet.
const MADE: u32 = 1;
/// GSP-RM waits for the method.
const KNOWN: u32 = 2;
/// Jobs go into it, and it is that of the queue now.
const USED: u32 = 3;

/// The ring that comes after that of the queue. Zero-valid.
///
/// The owner of `gsp_lock` changes it, except for the step from [`KNOWN`] to [`USED`], which belongs to a job.
#[derive(Default)]
pub struct NextRing {
    state: AtomicU32,
    token: u32,
    entries: u32,
    ring: u64,
    /// The new USERD, and the old one when the ring is [`USED`].
    userd: Option<DmaAllocation>,
    /// The memory object of the new USERD, and that of the USERD before it. 0: none.
    memory: u32,
    old_memory: u32,
}

impl NextRing {
    /// The channel is gone.
    pub(super) fn close(&mut self, gsp: Option<&mut GspRuntimeSession>, bar0: &mut MappedBar0) {
        let old = core::mem::take(self);
        if let Some(gsp) = gsp {
            free_memory(gsp, bar0, old.memory);
            free_memory(gsp, bar0, old.old_memory);
        }
    }
}

fn free_memory(gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0, memory: u32) {
    if memory != 0 {
        let (client, device) = (
            gsp.static_info.internal_client,
            gsp.static_info.internal_device,
        );
        let _ = gsp.forward_rm_free_live(bar0, client, device, memory);
    }
}

impl SiblingChannel {
    /// Whether GSP-RM knows the ring of `change` as the next one of the queue.
    pub(super) fn can_change_ring(&self, change: &RingChange) -> bool {
        let next = &self.next;
        next.state.load(Ordering::Acquire) == KNOWN
            && next.token == change.token
            && next.ring == change.ring
            && change.put < next.entries
    }

    /// The queue goes on in the ring of `change`, for which [`Self::can_change_ring`] is true. The card has all the work in the old
    /// one, and may not have come to it yet. Up to DISPATCH_LEVEL.
    pub(super) fn change_ring(&mut self, change: &RingChange) {
        let next = &mut self.next;
        core::mem::swap(&mut self.userd_dma, &mut next.userd);
        self.queue.forget_page();
        self.queue.entries = next.entries;
        self.gpfifo_va = next.ring;
        self.gp_put = 0;
        next.state.store(USED, Ordering::Release);
        // `HwRing`: channel, address and entries of the ring that takes the jobs from now on, entries in it so far.
        klog::record(
            b"HwRing",
            u64::from(self.chan_handle),
            next.ring,
            u64::from(next.entries),
            u64::from(change.put),
        );
    }

    /// Whether the card has read an entry of the ring that the queue has now.
    fn has_read(&self) -> bool {
        self.userd_dma.as_ref().is_some_and(|userd| {
            let get = userd.as_ptr().cast::<u8>();
            // SAFETY: the page of the USERD lives as long as `userd`, and GP_GET is in it.
            unsafe { ptr::read_volatile(get.add(USERD_GP_GET as usize).cast::<u32>()) != 0 }
        })
    }
}

impl HwExecManager {
    fn sibling_of_ring(&self, token: u32) -> Option<(usize, usize)> {
        let channels = self.channels.iter().enumerate();
        channels.filter(|(_, ch)| ch.in_use).find_map(|(i, ch)| {
            let with = |s: &SiblingChannel| {
                s.next.state.load(Ordering::Acquire) != NONE && s.next.token == token
            };
            Some((i, ch.siblings.iter().position(with)?))
        })
    }

    /// Gets a queue of `process` ready for the ring that the program is about to allocate. The token for it, 0 when there is no
    /// such queue or GSP-RM refuses. PASSIVE_LEVEL, for the owner of `gsp_lock`.
    #[inline(never)]
    pub fn make_ring(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        process: u64,
        request: &RingRequest,
    ) -> u32 {
        let token = self.try_make_ring(gsp, bar0, process, request);
        // `HwRingNew`: the queue as the program calls it, entries, token (0: none).
        klog::record(
            b"HwRingNew",
            request.queue,
            u64::from(request.entries),
            u64::from(token.unwrap_or(0)),
            process,
        );
        token.unwrap_or(0)
    }

    fn try_make_ring(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        process: u64,
        request: &RingRequest,
    ) -> Option<u32> {
        let queue = |s: &SiblingChannel| {
            s.ready
                && s.gpfifo_dma.is_none()
                && s.queue.entries != 0
                && u64::from(s.chan_handle) == request.queue
        };
        let channels = self.channels.iter().enumerate();
        let (channel, member) = channels
            .filter(|(_, ch)| ch.in_use && ch.queues && ch.process == process)
            .find_map(|(i, ch)| Some((i, ch.siblings.iter().position(queue)?)))?;
        let sib = &mut self.channels[channel].siblings[member];
        match sib.next.state.load(Ordering::Acquire) {
            NONE => {}
            // Until then the card may still use the old USERD.
            USED if sib.has_read() => {
                let next = &mut sib.next;
                free_memory(gsp, bar0, core::mem::take(&mut next.old_memory));
                next.userd = None;
                next.old_memory = core::mem::take(&mut next.memory);
                next.state.store(NONE, Ordering::Release);
            }
            _ => return None,
        }
        // Not cached: the card reads GP_PUT of a USERD that a channel got later without a look into the caches of the processor.
        // It would miss the doorbell, and go on only after a reset.
        // SAFETY: PASSIVE_LEVEL, as the caller promises.
        let userd = unsafe { DmaAllocation::alloc_uncached(0x1000, DEFAULT_DMA_MAX_PHYS) }?;
        let (token, memory) = (self.alloc_rm_handle(), self.alloc_rm_handle());
        let shown = gsp.show_memory(memory, userd.phys_addr());
        if shown != Ok(NvStatus::OK) {
            // `HwRingMem`: status of GSP-RM.
            let status = shown.unwrap_or_else(|e| e).0;
            klog::record(b"HwRingMem", u64::from(status), 0, 0, 0);
            return None;
        }
        let next = &mut self.channels[channel].siblings[member].next;
        next.token = token;
        next.entries = request.entries;
        next.ring = 0;
        next.userd = Some(userd);
        next.memory = memory;
        next.state.store(MADE, Ordering::Release);
        Some(token)
    }

    /// The ring with `token` has the address `ring` for the card. PASSIVE_LEVEL, for the owner of `gsp_lock`.
    #[inline(never)]
    pub fn place_next_ring(
        &mut self,
        gsp: &mut GspRuntimeSession,
        bar0: &mut MappedBar0,
        token: u32,
        ring: u64,
    ) {
        let Some((channel, member)) = self.sibling_of_ring(token) else {
            return;
        };
        let sib = &mut self.channels[channel].siblings[member];
        if sib.next.state.load(Ordering::Acquire) != MADE {
            return;
        }
        let client = gsp.static_info.internal_client;
        let Some((params, _)) = self.rpc_buf.split_first_chunk_mut() else {
            return;
        };
        zero_slice(params);
        Update {
            token,
            client,
            channel: sib.chan_handle,
            userd: sib.next.memory,
            entries: sib.next.entries,
            ring,
        }
        .write(params);
        let object = sib.queue.software;
        let status = gsp.forward_rm_control_obj_live(bar0, client, object, CTRL_DEFER, params);
        if status == Ok(NvStatus::OK) {
            sib.next.ring = ring;
            sib.next.state.store(KNOWN, Ordering::Release);
        }
        // `HwRingAt`: channel, token, address, status of GSP-RM.
        klog::record(
            b"HwRingAt",
            u64::from(sib.chan_handle),
            u64::from(token),
            ring,
            u64::from(status.unwrap_or_else(|e| e).0),
        );
    }

    /// The allocation of the ring with `token` goes away. PASSIVE_LEVEL, for the owner of `gsp_lock`.
    #[inline(never)]
    pub fn drop_ring(&mut self, gsp: &mut GspRuntimeSession, bar0: &mut MappedBar0, token: u32) {
        let Some((channel, member)) = self.sibling_of_ring(token) else {
            return;
        };
        let sib = &mut self.channels[channel].siblings[member];
        let unused = match sib.next.state.load(Ordering::Acquire) {
            MADE => true,
            // GSP-RM forgets it with the method. Then the channel has the new USERD, which stays until the queue ends.
            KNOWN => {
                let (client, object) = (gsp.static_info.internal_client, sib.queue.software);
                let mut params = token.to_le_bytes();
                gsp.forward_rm_control_obj_live(bar0, client, object, CTRL_REMOVE, &mut params)
                    == Ok(NvStatus::OK)
            }
            _ => false,
        };
        if unused {
            let next = &mut sib.next;
            next.state.store(NONE, Ordering::Release);
            free_memory(gsp, bar0, core::mem::take(&mut next.memory));
            next.userd = None;
        }
    }
}

impl GspRuntimeSession {
    /// Makes `memory` the object of one page of system memory at `address`.
    fn show_memory(&mut self, memory: u32, address: u64) -> Result<NvStatus, NvStatus> {
        let mut message = [0; 0x48];
        debug_assert_eq!(system_memory::message_bytes(1), Some(message.len()));
        let info = &self.static_info;
        let object = (info.internal_client, info.internal_device, memory);
        system_memory::write(&mut message, object, |_| address);
        self.forward_raw_live(func::ALLOC_MEMORY, &message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_with_the_token_takes_the_queue_to_its_next_ring() {
        let page = || unsafe { DmaAllocation::alloc_coherent(0x1000, DEFAULT_DMA_MAX_PHYS) };
        let shared = std::boxed::Box::new(unsafe { core::mem::zeroed() });
        let hw = unsafe { &mut *HwExecManager::alloc_uninit(&raw const *shared) };
        let sib = &mut hw.channels[0].siblings[0];
        sib.queue.entries = 0x2000;
        sib.gpfifo_va = 0x1000;
        sib.gp_put = 0x1fff;
        (sib.userd_dma, sib.next.userd) = (page(), page());
        let userds = |s: &SiblingChannel| {
            [&s.userd_dma, &s.next.userd].map(|u| u.as_ref().unwrap().as_ptr() as usize)
        };
        let [old, new] = userds(sib);
        (sib.next.token, sib.next.entries, sib.next.ring) = (7, 0x1_0000, 0x9000);
        let change = |token, ring| RingChange {
            token,
            ring,
            put: 3,
        };
        // GSP-RM does not know it yet.
        sib.next.state.store(MADE, Ordering::Release);
        assert!(!sib.can_change_ring(&change(7, 0x9000)));
        sib.next.state.store(KNOWN, Ordering::Release);
        assert!(!sib.can_change_ring(&change(8, 0x9000)));
        assert!(!sib.can_change_ring(&change(7, 0x8000)));
        assert!(sib.can_change_ring(&change(7, 0x9000)));
        sib.change_ring(&change(7, 0x9000));
        assert_eq!((sib.gpfifo_va, sib.queue.entries), (0x9000, 0x1_0000));
        assert_eq!(userds(sib), [new, old]);
        // Once is enough.
        assert!(!sib.can_change_ring(&change(7, 0x9000)));
        assert!(!sib.has_read());
    }
}
