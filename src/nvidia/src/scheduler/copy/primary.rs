//! The ordinary type-zero paging producer. The pending record in the
//! adapter FIFO owns its descriptor slice for the entire operation.
//! The provider owns the mapped PB, GP, USERD and semaphore storage.
use super::{Body, Channel, Dispatch, Engine, GpEntry, Layout, Messages, Ring, RingError};
use crate::scheduler::push::{Buffer, Writer};

/// 140e57e31..e88 reserves 78h DWORDs for the zero-inline-size case.
/// The final 64 words are outside the normal PB reservation limit.
const RESERVE: u32 = 0x78;
// Maximum encoded length on this branch, independent of PB credit.
// Three six-word methods, two two-word methods, one six-word release.
const WORDS: usize = 3 * 6 + 4 + 6;

#[derive(Clone, Copy)]
pub struct Binding {
    pub engine: Engine,
    pub channel: Channel,
    pub capacity: u32,
    pub pb_base: u64,
    pub usable: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub published: u32,
    pub staged: u32,
    pub cursor: u32,
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    /// Adapter FIFO identity. Different from both scheduler sequence
    /// and OS fence. Callers preserve this and the input across Pending.
    pub ticket: u32,
    pub sequence: u32,
    pub descriptors: &'a [u64],
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Failure {
    Mapping,
    Unsupported,
    Ownership,
    Ring(RingError),
}

impl From<RingError> for Failure {
    fn from(x: RingError) -> Self {
        Self::Ring(x)
    }
}

enum Phase {
    Prefix,
    Work,
    Suffix,
}

struct Pending {
    ticket: u32,
    sequence: u32,
    len: usize,
    phase: Phase,
    message: Messages,
    body: Body,
}

/// Load one already-qualified work descriptor, including the load barrier
/// before staging its GP slot (140e37dc7, 140e3804e).
pub trait Device: Writer {
    fn descriptor(&mut self, entry: &u64) -> u64;
}

pub struct Producer {
    binding: Binding,
    pb: Buffer,
    ring: Ring,
    words: [u32; WORDS],
    pending: Option<Pending>,
}

impl Producer {
    /// Only the verified, untracked, single-member branch is admitted.
    /// The channel owner validates both extents and initializes its
    /// available GP count before binding this producer.
    #[inline(never)]
    pub fn new(b: Binding, put: u32, free: u32, cursor: u32) -> Result<Self, Failure> {
        if !b.engine.ordinary_copy()
            || b.engine.tracked()
            || b.engine.bits & (1 << 61) != 0
            || b.channel.flags & 2 != 0
            || b.engine.flags & 0x10000 == 0
            || b.channel.member != 0
        {
            return Err(Failure::Unsupported);
        }
        let minimum = b
            .channel
            .reserved_count
            .checked_add(4)
            .ok_or(Failure::Mapping)?;
        if b.capacity < minimum || b.usable < 3 * RESERVE - 64 {
            return Err(Failure::Mapping);
        }
        Ok(Self {
            binding: b,
            pb: Buffer::new(b.pb_base, b.usable, cursor, cursor, 0)?,
            ring: Ring::new(b.channel.flags, b.capacity, put, put, free, true)?,
            words: [0; WORDS],
            pending: None,
        })
    }
    /// 140e4c840 precedes the first service submission. Only the
    /// exclusive channel owner may consume the initial ring position.
    pub fn start(
        &mut self,
        program: &mut super::super::bind::Program,
        io: &mut impl Writer,
    ) -> Result<(), Failure> {
        if self.busy() || self.ring.published() != 0 {
            return Err(Failure::Ownership);
        }
        program.issue(&mut self.pb, &mut self.ring, io)?;
        Ok(())
    }

    pub fn position(&self) -> Position {
        Position {
            published: self.ring.published(),
            staged: self.ring.staged(),
            cursor: self.pb.cursor(),
        }
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Return the two exclusive GP boundaries around the executable
    /// descriptors. A successful issue has not yet retired on the GPU.
    /// On a credit stall retry with the same pinned request. begin()
    /// claims its scheduler record once, before any writes or PUT.
    #[inline(never)]
    pub fn submit(
        &mut self,
        layout: &Layout,
        r: Request<'_>,
        io: &mut impl Device,
        begin: impl FnOnce() -> bool,
    ) -> Result<(u32, u32), Failure> {
        let b = &self.binding;
        if let Some(p) = self.pending.as_ref() {
            if p.ticket != r.ticket || p.sequence != r.sequence || p.len != r.descriptors.len() {
                return Err(Failure::Ownership);
            }
        } else {
            if r.descriptors.is_empty()
                || r.descriptors.len() > crate::paging::DESCRIPTORS
                || r.descriptors.len() as u32 > b.capacity - b.channel.reserved_count - 4
            {
                return Err(Failure::Unsupported);
            }
            let message = b
                .channel
                .encode(
                    b.engine,
                    layout,
                    Dispatch {
                        sequence: r.sequence,
                        private_count: None,
                        preamble_enabled: false,
                        counter: None,
                        padding: 0,
                    },
                    &mut self.words,
                )
                .map_err(|_| Failure::Mapping)?;
            if !begin() {
                return Err(Failure::Ownership);
            }
            let prefix = message.prefix as usize;
            self.pending = Some(Pending {
                ticket: r.ticket,
                sequence: r.sequence,
                len: r.descriptors.len(),
                phase: Phase::Prefix,
                message,
                body: Body::new(),
            });
            self.pb
                .append(&mut self.ring, io, RESERVE, &self.words[..prefix])?;
        }
        let p = self.pending.as_mut().ok_or(Failure::Ownership)?;
        // 140e4ba20 publishes the prefix first. The control and
        // reservation are then staged independently of work length.
        if matches!(p.phase, Phase::Prefix) {
            self.pb.flush(&mut self.ring, io)?;
            p.phase = Phase::Work;
        }
        if matches!(p.phase, Phase::Work) {
            p.body
                .transfer(&p.message, &mut self.ring, io, false, |dev, i| {
                    r.descriptors.get(i).map(|d| GpEntry(dev.descriptor(d)))
                })?;
            // 140e548dd..54ac3 emits the CE release after work.
            let (n, m) = p.message.lengths();
            self.pb.append(
                &mut self.ring,
                io,
                m,
                &self.words[n as usize..(n + m) as usize],
            )?;
            p.phase = Phase::Suffix;
        }
        self.pb.flush(&mut self.ring, io)?;
        let span = p.body.bounds();
        self.pending = None;
        Ok(span)
    }
}
