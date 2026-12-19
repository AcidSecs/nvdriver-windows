//! Submit through the initialized controller. Buffer and ring cursors are
//! exclusive to this producer. PUT records publication only.
use super::State;
use crate::scheduler::{
    bind::Program,
    push::{Buffer, Writer},
    ring::{Controller, Event, Get, Ring, RingError},
};

/// The mapping owner supplies synchronous volatile accesses to its
/// pinned views, including the token and the member-specific window.
/// `fence` orders the preceding stores before subsequent publication.
pub trait Access {
    fn read(&mut self, address: u64) -> u32;
    fn write(&mut self, address: u64, value: u32);
    fn descriptor(&mut self, address: u64, value: u64);
    fn fence(&mut self);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Idle,
    Layout,
    Ring(RingError),
}

struct Active {
    buffer: Buffer,
    ring: Ring,
    program: Program,
}

#[must_use]
pub struct Producer {
    state: State,
    active: Option<Active>,
}

impl Producer {
    pub fn new(state: State) -> Self {
        Self {
            state,
            active: None,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn pending(&self) -> bool {
        self.active.is_some()
    }

    /// The owner must pin the complete GP, PB, tracking and USERD
    /// extents. Validate the corresponding address arithmetic before
    /// issuing any operation, including the first method store.
    #[inline(never)]
    pub fn begin(&mut self, program: Program) -> Result<(), Error> {
        if self.pending() {
            return Err(Error::Busy);
        }
        let s = &self.state;
        let usable = s.words.checked_sub(64).ok_or(Error::Layout)?;
        let extent = 4 * u64::from(usable);
        if s.pb_cpu == 0
            || s.pb_cpu & 3 != 0
            || s.pb_cpu.checked_add(extent) != Some(s.threshold)
            || s.gp_cpu == 0
            || s.gp_cpu & 7 != 0
            || s.gp_cpu.checked_add(8 * u64::from(s.capacity)).is_none()
            || s.userd == 0
            || s.userd & 3 != 0
            || s.userd.checked_add(0x90).is_none()
            || s.capacity < 2
            || (s.flags & 0x20 != 0
                && s.doorbell != 0
                && (s.token == 0 || s.token & 3 != 0 || s.doorbell & 3 != 0))
        {
            return Err(Error::Layout);
        }
        if s.flags & 0x40 != 0 {
            tracking(s).ok_or(Error::Layout)?;
        }
        let offset = |pointer: u64| {
            if pointer < s.pb_cpu || pointer > s.threshold || pointer & 3 != 0 {
                return Err(Error::Layout);
            }
            Ok(((pointer - s.pb_cpu) / 4) as u32)
        };
        let buffer = Buffer::new(
            s.pb_gpu,
            usable,
            offset(s.cursor)?,
            offset(s.start)?,
            s.remaining,
        )
        .map_err(Error::Ring)?;
        let ring = Ring::new(
            s.flags,
            s.capacity,
            s.put,
            s.published,
            s.free,
            s.doorbell != 0,
        )
        .map_err(Error::Ring)?;
        self.active = Some(Active {
            buffer,
            ring,
            program,
        });
        Ok(())
    }

    /// On Pending, retry this call with the same pinned views. The
    /// current program retains the wrap, flush and reservation phases.
    /// No command is reissued while waiting for a free GP entry.
    #[inline(never)]
    pub fn issue(&mut self, io: &mut impl Access) -> Result<(), Error> {
        let active = self.active.as_mut().ok_or(Error::Idle)?;
        let s = &mut self.state;
        let track = if s.flags & 0x40 != 0 {
            tracking(s).ok_or(Error::Layout)?
        } else {
            0
        };
        let buffer = &mut active.buffer;
        let ring = &mut active.ring;
        let result = active.program.issue(
            buffer,
            ring,
            &mut Mapped {
                state: s,
                io,
                track,
            },
        );
        s.cursor = s.pb_cpu + 4 * u64::from(buffer.cursor());
        s.start = s.pb_cpu + 4 * u64::from(buffer.pending());
        s.remaining = buffer.credit();
        s.put = ring.staged();
        s.published = ring.published();
        s.free = ring.free();
        if let Some(get) = ring.sampled() {
            s.get = get;
        }
        result.map_err(Error::Ring)?;
        self.active = None;
        Ok(())
    }
}

fn tracking(s: &State) -> Option<u64> {
    if s.tracking == 0 || s.rows <= 2 {
        return None;
    }
    let start = s.pb_cpu.checked_sub(u64::from(s.rows) * 32)?;
    (start != 0).then_some(start + 64)
}

struct Mapped<'a, I> {
    state: &'a State,
    io: &'a mut I,
    track: u64,
}
impl<I: Access> Controller for Mapped<'_, I> {
    fn sample(&mut self, source: Get) -> u32 {
        self.io.read(match source {
            Get::Userd => self.state.userd + 0x88,
            Get::Tracking => self.track,
        })
    }
    fn issue(&mut self, event: Event) {
        let s = self.state;
        match event {
            Event::Fence => self.io.fence(),
            Event::Slot(index, entry) => {
                self.io.descriptor(s.gp_cpu + 8 * u64::from(index), entry.0)
            }
            Event::Put(value) => self.io.write(s.userd + 0x8c, value),
            Event::ReadBack => {
                self.io.read(s.userd + 0x8c);
            }
            Event::Doorbell => {
                let token = self.io.read(s.token);
                self.io.write(s.doorbell, token);
            }
            Event::Sample(source) => {
                self.sample(source);
            }
        }
    }
}
impl<I: Access> Writer for Mapped<'_, I> {
    fn write(&mut self, offset: u32, words: &[u32]) {
        let start = self.state.pb_cpu + 4 * u64::from(offset);
        for (i, &value) in words.iter().enumerate() {
            self.io.write(start + 4 * i as u64, value);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::scheduler::bind::{Bindings, Channel};
    use std::vec::Vec;

    #[derive(Default)]
    struct Bus {
        get: u32,
        ops: Vec<(u64, u64)>,
    }
    impl Access for Bus {
        fn read(&mut self, address: u64) -> u32 {
            let value = match address {
                0x8040 => self.get,
                0x208c => 1,
                0x1000 => 19,
                _ => panic!(),
            };
            self.ops.push((address, u64::from(value)));
            value
        }
        fn write(&mut self, a: u64, v: u32) {
            self.ops.push((a, u64::from(v)));
        }
        fn descriptor(&mut self, a: u64, v: u64) {
            self.ops.push((a, v));
        }
        fn fence(&mut self) {
            self.ops.push((0, 0));
        }
    }
    fn initial() -> State {
        State {
            flags: 0x170,
            rows: 4,
            userd: 0x2000,
            doorbell: 0x3090,
            token: 0x1000,
            words: 256,
            pb_cpu: 0x8080,
            pb_gpu: 0x750060080,
            threshold: 0x8380,
            cursor: 0x8080,
            start: 0x8080,
            capacity: 32,
            gp_cpu: 0x4000,
            tracking: 0x750060000,
            ..State::default()
        }
    }
    fn program() -> Program {
        Channel {
            role: 0x1d,
            descriptor_flags: 0x1020e,
            engine: 13,
            flags: 0x1826,
            skip_compute_bind: false,
        }
        .prepare(
            2,
            Bindings {
                copy: Some(0xcab5),
                software: Some(1),
                ..Default::default()
            },
            None,
        )
        .unwrap()
    }
    #[test]
    fn stalled_publication_preserves_cursor_and_resumes_without_reissuing() {
        let mut p = Producer::new(initial());
        let mut bus = Bus {
            get: 1,
            ..Default::default()
        };
        p.begin(program()).unwrap();
        assert_eq!(p.issue(&mut bus), Err(Error::Ring(RingError::Pending)));
        assert_eq!(
            (
                p.state().cursor,
                p.state().start,
                p.state().get,
                p.state().free
            ),
            (0x8090, 0x8080, 1, 1)
        );
        assert_eq!(p.begin(program()), Err(Error::Busy));
        bus.get = u32::MAX;
        p.issue(&mut bus).unwrap();
        assert_eq!(p.issue(&mut bus), Err(Error::Idle));
        assert_eq!(
            bus.ops,
            [
                (0x8080, 0x20018000),
                (0x8084, 0xcab5),
                (0x8088, 0x2001a000),
                (0x808c, 1),
                (0, 0),
                (0x8040, 1),
                (0x8040, 1),
                (0x8040, u64::from(u32::MAX)),
                (0x4000, 0x1007_5006_0080),
                (0, 0),
                (0x208c, 1),
                (0x208c, 1),
                (0x1000, 19),
                (0x3090, 19),
            ]
        );
        let s = p.state();
        assert_eq!(
            (s.published, s.put, s.free, s.get, s.start),
            (1, 1, 31, 0, s.cursor)
        );
    }

    #[test]
    fn missing_credit_storage_and_invalid_mapping_cannot_begin() {
        for s in [
            State {
                rows: 2,
                ..initial()
            },
            State {
                threshold: 0x8384,
                ..initial()
            },
            State {
                gp_cpu: u64::MAX - 7,
                ..initial()
            },
            State {
                token: 0,
                ..initial()
            },
            State {
                start: 0x807c,
                ..initial()
            },
        ] {
            let mut p = Producer::new(s);
            assert_eq!(p.begin(program()), Err(Error::Layout));
            assert!(!p.pending());
        }
    }
}
