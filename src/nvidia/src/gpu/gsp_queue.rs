//! R620 V2 page queues. The two parties exchange wrapping u32 counters.
//! Only the address of a page is reduced modulo the descriptor capacity.
//! Stock 621.01, 14095bca0 / 14095bed0 and 14095c110 / 14095c1a0.

use super::gsp_rpc::{
    cmdq_head_reg, msgq_head_reg, MCTP_MAGIC_SEEN, MSG_ELEM_HDR_620_NO_ENC, MSG_ELEM_MAX_BYTES,
    MSG_PAGE_BYTES, NV_PGSP_CMDQ_TAIL_0, NV_PGSP_MSGQ_TAIL_0,
};
use super::MmioAccess;
use core::sync::atomic::{fence, Ordering};
use nv_win_abi::NvStatus;

/// One single-producer/single-consumer queue endpoint. Synchronization between
/// different callers of the same endpoint belongs to its owner.
pub trait QueuePort {
    fn peer(&self) -> u32;
    fn publish(&mut self, position: u32);
}

pub struct Registers<'a, T> {
    io: Option<&'a mut T>,
    peer: u32,
    local: u32,
}

impl<'a, T: MmioAccess> Registers<'a, T> {
    /// A command can be staged before boot. There is then no peer and its
    /// final head will be published explicitly when the device is ready.
    pub fn commands(io: Option<&'a mut T>, id: u32) -> Result<Self, NvStatus> {
        let local = cmdq_head_reg(id).ok_or(NvStatus::INVALID_ARGUMENT)?;
        Ok(Self {
            io,
            peer: NV_PGSP_CMDQ_TAIL_0 + id * 8,
            local,
        })
    }

    pub fn messages(io: &'a mut T, id: u32) -> Result<Self, NvStatus> {
        let peer = msgq_head_reg(id).ok_or(NvStatus::INVALID_ARGUMENT)?;
        Ok(Self {
            io: Some(io),
            peer,
            local: NV_PGSP_MSGQ_TAIL_0 + id * 8,
        })
    }
}

impl<T: MmioAccess> QueuePort for Registers<'_, T> {
    fn peer(&self) -> u32 {
        self.io.as_deref().map_or(0, |io| io.read32(self.peer))
    }
    fn publish(&mut self, position: u32) {
        if let Some(io) = self.io.as_deref_mut() {
            io.write32(self.local, position);
        }
    }
}

pub type CommandCursor = PageCursor<true>;
pub type MessageCursor = PageCursor<false>;

/// Capacity zero is the detached state. The budget can be recovered exactly
/// from the local position and the last validated peer, even at u32 wrap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageCursor<const TX: bool> {
    capacity: u32,
    local: u32,
    peer: u32,
}

impl<const TX: bool> PageCursor<TX> {
    pub const fn new(capacity: u32) -> Self {
        Self {
            capacity,
            local: 0,
            peer: 0,
        }
    }

    pub const fn from_counters(capacity: u32, local: u32, peer: u32) -> Option<Self> {
        let cursor = Self {
            capacity,
            local,
            peer,
        };
        if cursor.occupied(peer) <= capacity {
            Some(cursor)
        } else {
            None
        }
    }

    pub const fn position(&self) -> u32 {
        self.local
    }
    pub const fn cached_peer(&self) -> u32 {
        self.peer
    }
    pub const fn capacity(&self) -> u32 {
        self.capacity
    }

    const fn occupied(&self, peer: u32) -> u32 {
        if TX {
            self.local.wrapping_sub(peer)
        } else {
            peer.wrapping_sub(self.local)
        }
    }

    pub const fn available(&self) -> u32 {
        let used = self.occupied(self.peer);
        if TX {
            self.capacity - used
        } else {
            used
        }
    }

    /// Read ordering must precede any DMA loads that become eligible here.
    pub fn refresh(&mut self, raw: u32) {
        fence(Ordering::SeqCst);
        if self.occupied(raw) <= self.capacity {
            self.peer = raw;
        } else if raw == 0 && self.occupied(self.peer) == self.capacity {
            self.peer = self.local;
        }
    }

    pub fn slot(&mut self, index: u32, port: &impl QueuePort) -> Option<u32> {
        if self.capacity == 0 {
            return None;
        }
        if index >= self.available() {
            self.refresh(port.peer());
            if index >= self.available() {
                return None;
            }
        }
        Some(self.local.wrapping_add(index) % self.capacity)
    }

    /// A zero-count publication is valid for a connected endpoint.
    pub fn advance(&mut self, count: u32, port: &mut impl QueuePort) -> bool {
        if self.capacity == 0 {
            return false;
        }
        if count > self.available() {
            self.refresh(port.peer());
            if count > self.available() {
                return false;
            }
        }
        self.local = self.local.wrapping_add(count);
        fence(Ordering::SeqCst);
        port.publish(self.local);
        true
    }
}

/// DMA access remains in the miniport. Offline tests use slices.
pub trait ReceivePages {
    fn copy_page(&self, slot: u32, page: &mut [u8]) -> Result<(), NvStatus>;
    fn mark_seen(&mut self, slot: u32) -> Result<(), NvStatus>;
}

impl ReceivePages for [u8] {
    fn copy_page(&self, slot: u32, page: &mut [u8]) -> Result<(), NvStatus> {
        let src = self
            .as_chunks::<MSG_PAGE_BYTES>()
            .0
            .get(slot as usize)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        if page.len() != MSG_PAGE_BYTES {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        page.copy_from_slice(src);
        Ok(())
    }
    fn mark_seen(&mut self, slot: u32) -> Result<(), NvStatus> {
        let dst = self
            .as_chunks_mut::<MSG_PAGE_BYTES>()
            .0
            .get_mut(slot as usize)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        dst[..4].copy_from_slice(&MCTP_MAGIC_SEEN.to_le_bytes());
        Ok(())
    }
}

pub const NO_MESSAGE: NvStatus = NvStatus(0x10006);

/// Gather a plaintext frame before any RPC/GMCAPI interpretation (140647c60).
/// The returned length excludes any unused portion of the last DMA page.
/// The subtype output also changes on stale messages, even if a later lookup
/// finds no fresh data. Local backing errors never release a page.
#[inline(never)]
pub fn receive_plaintext(
    cursor: &mut MessageCursor,
    port: &mut impl QueuePort,
    pages: &mut (impl ReceivePages + ?Sized),
    scratch: &mut [u8],
    subtype: &mut u8,
) -> Result<usize, NvStatus> {
    let mut attempts = 3;
    let mut skips = 16;
    let (count, result) = loop {
        let Some(first) = cursor.slot(0, port) else {
            return Err(NO_MESSAGE);
        };
        let page = scratch
            .get_mut(..MSG_PAGE_BYTES)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        pages.copy_page(first, page)?;
        let length = u32::from_le_bytes([page[4], page[5], page[6], page[7]]) as usize;
        let mut count = 1;
        let status = if !(MSG_ELEM_HDR_620_NO_ENC..=MSG_ELEM_MAX_BYTES).contains(&length) {
            NvStatus(0x3a)
        } else {
            count = length.div_ceil(MSG_PAGE_BYTES) as u32;
            let mut copied = 1;
            while copied < count {
                let Some(slot) = cursor.slot(copied, port) else {
                    break;
                };
                let start = copied as usize * MSG_PAGE_BYTES;
                let dst = scratch
                    .get_mut(start..start + MSG_PAGE_BYTES)
                    .ok_or(NvStatus::INVALID_ARGUMENT)?;
                pages.copy_page(slot, dst)?;
                copied += 1;
            }
            if copied < count {
                NvStatus(0x55)
            } else if let Ok((kind, stale)) = super::gsp_rpc::transport_type(scratch) {
                *subtype = kind;
                if !stale {
                    pages.mark_seen(first)?;
                    fence(Ordering::SeqCst);
                    break (count, Ok(length));
                }
                if skips == 0 {
                    break (count, Err(NvStatus::INVALID_DATA));
                }
                skips -= 1;
                if !cursor.advance(count, port) {
                    break (count, Err(NvStatus(0xffff)));
                }
                continue;
            } else {
                NvStatus::INVALID_DATA
            }
        };
        attempts -= 1;
        if attempts == 0 {
            break (count, Err(status));
        }
    };
    if !cursor.advance(count, port) {
        return Err(NvStatus(0xffff));
    }
    result
}

/// A transport timer starts afresh for every command page (1406480e2).
/// The offline nonblocking adapter stops at the first miss.
pub trait PageWait {
    fn start(&mut self, previous_failure: bool);
    fn retry(&mut self) -> bool;
}

pub struct NoWait;
impl PageWait for NoWait {
    fn start(&mut self, _: bool) {}
    fn retry(&mut self) -> bool {
        false
    }
}

pub trait CommandPages {
    /// Copy the staged bytes, zeroing any unused tail of the final page.
    fn write_page(&mut self, slot: u32, bytes: &[u8]) -> Result<(), NvStatus>;
}

impl CommandPages for [u8] {
    fn write_page(&mut self, slot: u32, bytes: &[u8]) -> Result<(), NvStatus> {
        let page = self
            .as_chunks_mut::<MSG_PAGE_BYTES>()
            .0
            .get_mut(slot as usize)
            .ok_or(NvStatus::INVALID_ARGUMENT)?;
        if bytes.len() > page.len() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        page[..bytes.len()].copy_from_slice(bytes);
        page[bytes.len()..].fill(0);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandQueue {
    cursor: CommandCursor,
    failures: u32,
}

impl CommandQueue {
    pub const fn new(capacity: u32) -> Self {
        Self {
            cursor: CommandCursor::new(capacity),
            failures: 0,
        }
    }
    pub const fn cursor(&self) -> &CommandCursor {
        &self.cursor
    }
    pub const fn failures(&self) -> u32 {
        self.failures
    }

    /// Copying a prefix does not grant ownership to the peer. A failed batch
    /// leaves the head unchanged and the next operation can reuse the slots.
    pub fn send(
        &mut self,
        port: &mut impl QueuePort,
        pages: &mut (impl CommandPages + ?Sized),
        frame: &[u8],
        wait: &mut impl PageWait,
    ) -> Result<(), NvStatus> {
        if !(MSG_ELEM_HDR_620_NO_ENC..=MSG_ELEM_MAX_BYTES).contains(&frame.len()) {
            return Err(NvStatus(0x3a));
        }
        let count = frame.len().div_ceil(MSG_PAGE_BYTES) as u32;
        if count > self.cursor.capacity() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        for (index, bytes) in frame.chunks(MSG_PAGE_BYTES).enumerate() {
            wait.start(self.failures != 0);
            let slot = loop {
                if let Some(slot) = self.cursor.slot(index as u32, port) {
                    break slot;
                }
                if !wait.retry() {
                    self.failures = self.failures.wrapping_add(1);
                    return Err(NvStatus(3));
                }
            };
            self.failures = 0;
            pages.write_page(slot, bytes)?;
        }
        fence(Ordering::SeqCst);
        if !self.cursor.advance(count, port) {
            return Err(NvStatus(0x40));
        }
        Ok(())
    }
}
