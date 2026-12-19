//! Local type-2 descriptors for contiguous, preallocated framebuffer
//! memory. Only scalar state lives in the pool record. The reservation
//! is owned separately. The empty per-GPU override list uses the inline
//! address slot. No process or kernel pointers are serialized.
use super::{put, wide, word, Reservation, NO_MEMORY};
use nv_win_abi::NvStatus;

const BYTES: usize = 0x190;
const ADDRESS: usize = 0x188;
const PAGE: u64 = 4096;

fn set(data: &mut [u8], offset: usize, v: u64) {
    data[offset..offset + 8].copy_from_slice(&v.to_le_bytes());
}

/// 1401BF090, type 2, inline storage, one address and flags 20000h.
pub struct Storage<B>(B);

impl<B: AsRef<[u8]> + AsMut<[u8]>> Storage<B> {
    pub fn new(size: u64, pool: impl FnOnce(usize) -> Option<B>) -> Result<Self, NvStatus> {
        if size == 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut storage = pool(BYTES).ok_or(NO_MEMORY)?;
        let data = storage.as_mut();
        if data.len() != BYTES {
            return Err(NO_MEMORY);
        }
        data.fill(0);
        set(data, 8, 0x20600);
        set(data, 0x20, 1);
        set(data, 0x30, size);
        set(data, 0x38, size);
        put(data, 0x68, 2);
        for index in [0x6c, 0x70, 0x74, 0x8c, 0x90] {
            put(data, index, 1);
        }
        put(data, 0x11c, 24);
        put(data, 0x178, PAGE as u32);
        put(data, 0x17c, u32::MAX);
        Ok(Self(storage))
    }

    pub(super) fn bind<R: AsRef<[u8]> + AsMut<[u8]>>(
        reservation: &Reservation<R>,
        size: u64,
        kind: u32,
        properties: u32,
        pool: impl FnOnce(usize) -> Option<B>,
    ) -> Result<Self, NvStatus> {
        if !reservation.contiguous() || size > reservation.extent() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut descriptor = Self::new(size, pool)?;
        descriptor.populate(
            u64::from_le_bytes(reservation.addresses()[0]),
            kind,
            properties,
        );
        Ok(descriptor)
    }

    // The ordinary attachment and descriptor have separate final releases.
    pub(super) fn prepare_attachment(&mut self) {
        put(self.0.as_mut(), 0x6c, 0);
    }
    pub(super) fn detach(&mut self) {
        put(self.0.as_mut(), 0x90, 0);
    }
    pub(super) fn retire(&mut self) {
        put(self.0.as_mut(), 0x8c, 0);
    }

    /// Read-only comparison of the scalar representation. The owner,
    /// heap and embedded list methods have no address fields in Rust.
    pub fn scalars(&self) -> &[u8] {
        self.0.as_ref()
    }

    /// 1401C2610, 14064E6AE and 1401BFFB0. The first physical page
    /// includes any byte displacement at the beginning of the extent.
    pub fn populate(&mut self, address: u64, kind: u32, properties: u32) {
        let b = self.0.as_mut();
        let size = wide(b, 0x30);
        let offset = address & (PAGE - 1);
        let span = size.wrapping_add(offset).wrapping_add(PAGE - 1) & !(PAGE - 1);
        set(b, 8, 0x20602);
        put(b, 0x84, if kind == 6 { 0x100 } else { kind });
        put(b, 0x94, properties);
        set(b, 0x18, span >> 12);
        set(b, 0x38, span);
        put(b, 0x60, offset as u32);
        set(b, ADDRESS, address - offset);
    }

    /// 1401C0D30, selector one, no per-GPU overrides. The shift is
    /// explicitly 32 bits. The owner must validate the requested extent.
    pub fn address(&self, index: u32) -> u64 {
        wide(self.scalars(), ADDRESS).wrapping_add(u64::from(index << 12))
    }

    pub fn set_granularity(&mut self, bytes: u64) {
        set(self.0.as_mut(), 0x10, bytes);
    }

    /// 1406E5120, type 2 with both selectors one.
    pub fn select_granularity(&mut self, diagnostic: impl FnOnce(u32)) -> NvStatus {
        match wide(self.scalars(), 0x10) {
            0 => self.set_granularity(PAGE),
            PAGE => {}
            _ => {
                diagnostic(0x5f2);
                return NvStatus::INVALID_ARGUMENT;
            }
        }
        NvStatus::OK
    }
}

/// Keep the physical reference until the descriptor is no longer in use.
/// The caller must quiesce mappings before returning the reservation.
#[must_use]
pub struct Contiguous<D, B> {
    descriptor: Storage<D>,
    reservation: Reservation<B>,
}

impl<D: AsRef<[u8]> + AsMut<[u8]>, B: AsRef<[u8]> + AsMut<[u8]>> Contiguous<D, B> {
    /// Caller supplies the adjusted D+80, D+4C and D+04. Failure returns
    /// the intact reservation so the caller can unwind under its heap lock.
    pub fn bind(
        reservation: Reservation<B>,
        size: u64,
        kind: u32,
        properties: u32,
        pool: impl FnOnce(usize) -> Option<D>,
    ) -> Result<Self, (NvStatus, Reservation<B>)> {
        let descriptor = match Storage::bind(&reservation, size, kind, properties, pool) {
            Ok(d) => d,
            Err(e) => return Err((e, reservation)),
        };
        Ok(Self {
            descriptor,
            reservation,
        })
    }
    pub fn select_granularity(&mut self, diagnostic: impl FnOnce(u32)) -> NvStatus {
        self.descriptor.select_granularity(diagnostic)
    }
    pub fn size(&self) -> u64 {
        wide(self.descriptor.scalars(), 0x30)
    }
    pub fn pages(&self) -> u64 {
        wide(self.descriptor.scalars(), 0x18)
    }
    pub fn kind(&self) -> u32 {
        word(self.descriptor.scalars(), 0x84)
    }
    pub fn page_address(&self, page: u32) -> Option<u64> {
        (u64::from(page) < self.pages()).then(|| self.descriptor.address(page))
    }
    /// Unattached or already detached single-reference case only.
    pub fn into_reservation(mut self) -> Reservation<B> {
        self.descriptor.retire();
        drop(self.descriptor);
        self.reservation
    }
}
