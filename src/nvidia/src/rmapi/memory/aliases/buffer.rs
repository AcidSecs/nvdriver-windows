//! 1419801A0 / 141980710. The owner retains the scheduler aliases across
//! channels. The channel buffer reserves its own slot in that owner.
use super::{
    duplicate_packet, free_packet, mapping, transition, Adapter, Channel, Failure, Handles,
    NvStatus, Outputs, Owner, Result, Services,
};

const FIRST: u32 = 0xff00_8000;

/// One bitmap per process, serialized with its private RM namespace.
/// 14191EA93 initializes four bytes and a 32-position RTL_BITMAP.
#[must_use]
pub struct Directory {
    pub aliases: Owner,
    occupied: u32,
}

impl Directory {
    pub fn new(aliases: Owner) -> Self {
        Self {
            aliases,
            occupied: 0,
        }
    }
    /// Restore with the complete existing bitmap under exclusive access.
    pub fn resume(aliases: Owner, occupied: u32) -> Self {
        Self { aliases, occupied }
    }
    pub fn occupied(&self) -> u32 {
        self.occupied
    }
    fn reserve(&mut self) -> Option<u32> {
        let index = self.occupied.trailing_ones();
        if index >= 32 {
            return None;
        }
        self.occupied |= 1 << index;
        Some(index)
    }
}

#[derive(Clone, Copy)]
pub struct Source {
    pub channel: Handles,
    pub dma: u32,
    pub handle: u32,
    pub flags: u32,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    pub views: Channel,
    pub alias: u32,
    pub gpu: u64,
    pub cpu: u64,
    pub ring_gpu: u64,
    pub ring_cpu: u64,
}

/// The four comparisons are against this channel's identity, in the
/// current adapter member. The first two can name the same slot.
#[derive(Clone, Copy, Default)]
pub struct Membership {
    pub alternate: bool,
    pub matches: [bool; 4],
}

impl Membership {
    fn contains(self, a: &Adapter) -> bool {
        self.matches[usize::from(self.alternate)]
            || self.matches[usize::from(!a.special())]
            || self.matches[2]
            || self.matches[3]
    }
}

pub enum Call<'a> {
    /// Resolve the channel device's +A8 receiver. The caller pins the
    /// same directory for the whole operation.
    Resolve,
    Membership(&'a mut Membership),
    Duplicate(&'a mut [u8; 28]),
    Map(&'a mut [u8; 64]),
    Unmap(&'a mut [u8; 48]),
    Free(&'a mut [u8; 16]),
    Diagnostic,
}

pub trait Provider: Services {
    /// Channel interface state, independent of the owner interface.
    fn channel_state(&self) -> (u8, u8);
    fn buffer(&mut self, b: &Buffer, occupied: u32, op: Call<'_>) -> NvStatus;
}

pub enum Route<'a> {
    Private(&'a mut Directory),
    /// Live direct adapter views. The scheduler descriptor must have
    /// type 1 or 4, with the complete eight-entry array available.
    Direct {
        views: &'a Channel,
        device_present: bool,
    },
}

pub enum Retirement<'a> {
    Direct,
    Private(Option<&'a mut Directory>),
}

#[derive(Clone, Copy)]
struct Target {
    owner: Handles,
    dma: u32,
    handle: u32,
}

impl Source {
    fn target(&self) -> Target {
        Target {
            owner: self.channel,
            dma: self.dma,
            handle: self.handle,
        }
    }
}

impl Directory {
    fn target(&self, handle: u32) -> Target {
        Target {
            owner: self.aliases.process,
            dma: self.aliases.dma,
            handle,
        }
    }
}

impl Buffer {
    /// One member. Caller retains the channel allocation even on failure.
    /// Only a successful preferred alias transfers a bitmap reservation.
    #[inline(never)]
    pub fn map(
        &mut self,
        p: &mut impl Provider,
        adapter: &Adapter,
        source: Source,
        bytes: u32,
        route: Route<'_>,
    ) -> Result {
        match route {
            Route::Private(d) => {
                self.resolve(p, d.occupied)?;
                d.aliases
                    .publish(adapter, Outputs::CHANNEL, &mut self.views, p)?;
                self.resolve(p, d.occupied)?;
                if !self.preferred(p, d, source, bytes) {
                    self.register(p, d.occupied, source.target(), bytes, p.channel_state())?;
                }
                if adapter.control_enabled() && self.views.first == 0 {
                    p.buffer(self, d.occupied, Call::Diagnostic);
                }
            }
            Route::Direct {
                views,
                device_present,
            } => {
                let mut member = Membership::default();
                let st = p.buffer(self, 0, Call::Membership(&mut member));
                if st != NvStatus::OK {
                    return Err(Failure::Provider(st));
                }
                if !member.contains(adapter) && device_present && source.flags & 4 != 0 {
                    p.buffer(self, 0, Call::Diagnostic);
                }
                self.register(p, 0, source.target(), bytes, p.channel_state())?;
                self.views = *views;
            }
        }
        Ok(())
    }

    fn resolve(&self, p: &mut impl Provider, bits: u32) -> Result {
        match p.buffer(self, bits, Call::Resolve) {
            NvStatus::OK => Ok(()),
            st => Err(Failure::Provider(st)),
        }
    }

    #[inline(never)]
    fn preferred(
        &mut self,
        p: &mut impl Provider,
        d: &mut Directory,
        source: Source,
        bytes: u32,
    ) -> bool {
        let Some(index) = d.reserve() else {
            return false;
        };
        let target = d.target(FIRST + index);
        if !transition(p.state()) {
            let mut b = duplicate_packet(
                target.owner.client,
                target.owner.device,
                target.handle,
                source.channel.client,
                source.handle,
            );
            if p.buffer(self, d.occupied, Call::Duplicate(&mut b)) == NvStatus::OK {
                if self
                    .register(p, d.occupied, target, bytes, p.state())
                    .is_ok()
                {
                    self.alias = target.handle;
                    return true;
                }
                self.free(p, d.occupied, target);
            } else {
                p.buffer(self, d.occupied, Call::Diagnostic);
            }
        }
        d.occupied &= !(1 << index);
        false
    }

    #[inline(never)]
    fn register(
        &mut self,
        p: &mut impl Provider,
        bits: u32,
        target: Target,
        bytes: u32,
        state: (u8, u8),
    ) -> Result {
        if transition(state) {
            self.gpu = 0;
            return Err(Failure::Blocked);
        }
        let mut b = mapping::gpu_packet(
            target.owner,
            target.dma,
            target.handle,
            u64::from(bytes),
            0x100,
            self.gpu,
        );
        let st = p.buffer(self, bits, Call::Map(&mut b));
        if st != NvStatus::OK {
            p.buffer(self, bits, Call::Diagnostic);
        }
        self.gpu = mapping::address(&b, 48, st);
        if st == NvStatus::OK {
            Ok(())
        } else {
            Err(Failure::Provider(st))
        }
    }

    fn free(&self, p: &mut impl Provider, bits: u32, t: Target) {
        let mut b = free_packet(t.owner.client, t.owner.device, t.handle);
        if p.buffer(self, bits, Call::Free(&mut b)) != NvStatus::OK {
            p.buffer(self, bits, Call::Diagnostic);
        }
    }
    fn unmap(&self, p: &mut impl Provider, bits: u32, t: Target, va: u64) {
        let mut b = mapping::unmap_packet(t.owner, t.dma, t.handle, va);
        p.buffer(self, bits, Call::Unmap(&mut b));
    }

    /// Withdraw channel views before testing for an active mapping.
    /// The caller quiesces the channel and retains both address spaces
    /// through the last unmap and duplicate release.
    #[inline(never)]
    pub fn retire(&mut self, p: &mut impl Provider, source: Source, route: Retirement<'_>) {
        self.views = Channel {
            secondary: u64::MAX,
            members: [u64::MAX; 8],
            ..Channel::default()
        };
        if self.gpu == 0 {
            return;
        }
        let address = if source.flags & (1 << 14) != 0 {
            self.gpu
        } else {
            self.ring_gpu
        };
        if let Retirement::Private(directory) = route {
            if self.alias == 0 {
                self.unmap(
                    p,
                    directory.as_ref().map_or(0, |d| d.occupied),
                    source.target(),
                    address,
                );
            } else if let Some(d) = directory {
                if d.aliases.process.device != 0 && self.resolve(p, d.occupied).is_ok() {
                    let index = self.alias.wrapping_sub(FIRST);
                    if index < 32 && d.occupied & (1 << index) != 0 {
                        let target = d.target(self.alias);
                        self.unmap(p, d.occupied, target, address);
                        self.free(p, d.occupied, target);
                        d.occupied &= !(1 << index);
                    }
                    self.alias = 0;
                }
            }
        }
        self.gpu = 0;
        self.cpu = 0;
        self.ring_gpu = 0;
        self.ring_cpu = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Allocation, Cache, Request, Sources};
    use super::*;
    use crate::rmapi::memory::{word, Policy};

    #[derive(Default)]
    struct Lab {
        reject: bool,
        failure_seed: u64,
        unmap: u64,
        free: u32,
        fallback: bool,
    }

    impl Services for Lab {
        fn state(&self) -> (u8, u8) {
            (0, 0)
        }
        fn request(&mut self, _: &Cache, _: Option<&Channel>, _: Request<'_>) -> NvStatus {
            panic!()
        }
    }
    impl Provider for Lab {
        fn channel_state(&self) -> (u8, u8) {
            (0, 0)
        }
        fn buffer(&mut self, b: &Buffer, used: u32, op: Call<'_>) -> NvStatus {
            match op {
                Call::Resolve | Call::Diagnostic => (),
                Call::Duplicate(p) => {
                    assert_eq!(
                        (word(p, 0), word(p, 4), word(p, 12), word(p, 16)),
                        (11, 21, 31, 41)
                    );
                    assert_ne!(used & (1 << (word(p, 8) - FIRST)), 0);
                }
                Call::Map(p) => {
                    let owner = word(p, 0) == 11;
                    assert_eq!(mapping::address(p, 48, NvStatus::OK), b.gpu);
                    p[48..56].copy_from_slice(&0x400000u64.to_le_bytes());
                    if owner && self.reject {
                        return NvStatus(0x51);
                    }
                    if !owner {
                        self.fallback = true;
                        assert_eq!(b.gpu, self.failure_seed);
                        assert_eq!(word(p, 8), 51);
                    }
                }
                Call::Free(p) => {
                    self.free = word(p, 8);
                    assert_ne!(used & (1 << (self.free - FIRST)), 0);
                    return NvStatus(0x51);
                }
                Call::Unmap(p) => {
                    self.unmap = mapping::address(p, 24, NvStatus::OK);
                    assert_eq!(b.views.scheduler, 0);
                    assert_eq!(b.views.members, [u64::MAX; 8]);
                    return NvStatus(0x51);
                }
                _ => panic!(),
            }
            NvStatus::OK
        }
    }

    fn setup(used: u32) -> (Adapter, Directory, Source) {
        let mut aliases = Owner::new(
            Handles {
                client: 11,
                device: 21,
                subdevice: 22,
            },
            91,
        );
        aliases.cache.scheduler = 1;
        aliases.cache.secondary = 2;
        aliases.cache.padding[0] = 3;
        let a = Adapter {
            client: 61,
            control: 62,
            kind: 1,
            policy: Policy {
                capabilities: 0,
                global_enabled: false,
                adapter_enabled: false,
            },
            capabilities_high: 0,
            flags_19ec: 0,
            flags_3b6c: 0,
            flags_c2c: 0,
            member_mapping: false,
            storage_mode: 0,
            sources: Sources {
                scheduler: Allocation::default(),
                padding: Allocation::default(),
                common: 0,
                optional: Allocation::default(),
            },
        };
        let s = Source {
            channel: Handles {
                client: 31,
                device: 32,
                subdevice: 33,
            },
            handle: 41,
            dma: 51,
            flags: 0,
        };
        (a, Directory::resume(aliases, used), s)
    }
    #[test]
    fn exhausted_and_failed_preferred_paths_forward_different_seeds() {
        for full in [true, false] {
            let mask = if full { u32::MAX } else { 7 };
            let (a, mut d, s) = setup(mask);
            let mut p = Lab {
                reject: true,
                failure_seed: if full { 0x9000 } else { 0 },
                ..Lab::default()
            };
            let mut b = Buffer {
                gpu: 0x9000,
                ..Buffer::default()
            };
            b.map(&mut p, &a, s, 0x2b000, Route::Private(&mut d))
                .unwrap();
            assert!(p.fallback);
            assert_eq!(p.free, if full { 0 } else { FIRST + 3 });
            assert_eq!((d.occupied(), b.alias, b.gpu), (mask, 0, 0x400000));
            b.ring_gpu = 0x1234;
            b.retire(&mut p, s, Retirement::Private(Some(&mut d)));
            assert_eq!(p.unmap, 0x1234);
            assert_eq!(b.gpu, 0);
        }
    }
    #[test]
    fn last_slot_is_held_through_free_and_reusable_after_failed_cleanup() {
        let (a, mut d, mut s) = setup(0x7fff_ffff);
        let mut p = Lab::default();
        let mut b = Buffer::default();
        s.flags = 1 << 14;
        for _ in 0..2 {
            b.map(&mut p, &a, s, 0x2b000, Route::Private(&mut d))
                .unwrap();
            assert_eq!((b.alias, d.occupied()), (FIRST + 31, u32::MAX));
            b.ring_gpu = 0x1234;
            b.retire(&mut p, s, Retirement::Private(Some(&mut d)));
            assert_eq!(
                (p.unmap, p.free, b.alias, d.occupied()),
                (0x400000, FIRST + 31, 0, 0x7fff_ffff)
            );
        }
    }
}
