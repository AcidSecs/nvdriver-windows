//! 621.01 adapter memory (synthetic RM boundaries, no device I/O).
use nv_win_abi::NvStatus;
use nv_win_core::rmapi::framebuffer::{Candidate, Heap, Search};
use nv_win_core::rmapi::memory::{self, Failure, Policy, Resource};
use nv_win_core::{
    mmu::activation::{Handles, Request},
    rmapi::process::transport::{dispatch, Message, Transport},
};

const OWNER: Handles = Handles {
    client: 11,
    device: 21,
    subdevice: 31,
};

struct Service {
    state: (u8, u8),
    observed: Vec<[u8; 184]>,
    status: NvStatus,
}
impl Transport for Service {
    fn adapter_state(&self) -> (u8, u8) {
        self.state
    }
    fn synchronized<T>(&mut self, _: impl FnOnce(&mut Self) -> T) -> T {
        panic!("single adapter")
    }
    fn send(&mut self, message: Message<'_>) -> NvStatus {
        let Message::Memory(b) = message else {
            panic!("unexpected dispatch")
        };
        self.observed.push(*b);
        b[44..48].copy_from_slice(&12345u32.to_le_bytes());
        b[88..96].copy_from_slice(&0x20000u64.to_le_bytes());
        self.status
    }
}

fn put(b: &mut [u8], offset: usize, value: u32) {
    b[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn scheduler_and_pad_share_the_single_adapter_dispatch() {
    for (pad, owner, handle, flags, bytes) in [
        (false, 0x4c44_444d, 0xff00_00fa, 0x14004, 65536),
        (true, 0xff08_000b, 0xff00_00ff, 0x1400c, 8192),
    ] {
        let mut b = [0u8; 184];
        for (off, v) in [
            (8, 2),
            (40, owner),
            (44, handle),
            (52, flags),
            (56, 0x800000),
            (88, bytes),
            (144, 8),
        ] {
            put(&mut b, off, v);
        }
        let mut service = Service {
            state: (0, 0),
            observed: Vec::new(),
            status: NvStatus::OK,
        };
        let result = dispatch(
            &mut service,
            Request::Memory {
                owners: &[OWNER],
                packet: &mut b,
            },
            |_, _| panic!(),
        );
        assert_eq!(result, None);
        assert!(service.observed.is_empty());
        let kind = if pad {
            Resource::Padding
        } else {
            Resource::Scheduler {
                mode: 1,
                words: 16384,
            }
        };
        let policy = Policy {
            capabilities: 1 << 17,
            global_enabled: false,
            adapter_enabled: false,
        };
        let backing = kind.acquire(&mut service, OWNER, policy).unwrap();
        put(&mut b, 0, OWNER.client);
        put(&mut b, 4, OWNER.device);
        assert_eq!(service.observed, [b]);
        assert_eq!((backing.handle(), backing.extent()), (12345, 0x20000));
        service.state = (2, 1);
        service.status = NvStatus::INVALID_ARGUMENT;
        assert_eq!(
            kind.acquire(&mut service, OWNER, policy).unwrap_err(),
            Failure::Blocked
        );
        assert_eq!(service.observed.len(), 1);
        // Releases are still dispatched in a state that bars allocations.
        assert_eq!(
            backing.release(&mut service),
            Some(NvStatus::INVALID_ARGUMENT)
        );
        let mut release = [0; 184];
        for (off, v) in [(0, 11), (4, 21), (8, 3), (40, owner), (44, 12345), (48, 1)] {
            put(&mut release, off, v);
        }
        assert_eq!(service.observed[1], release);
        service.state = (0, 0);
        assert_eq!(
            kind.acquire(&mut service, OWNER, policy).unwrap_err(),
            Failure::Provider(NvStatus::INVALID_ARGUMENT)
        );
        assert_eq!(service.observed, [b, release, b]);
    }
}

#[test]
fn allocation_callback_failure_keeps_the_returned_fields_only() {
    for (flags, attr, class) in [
        (0x1400c, 0x800000, 0x40),
        (0x4004, 0x2a000000, 0x3e),
        (0, 0x4000000, 0x3e),
        (0xa0002, 0x6000000, 0x50a0),
    ] {
        let mut b = core::array::from_fn(|i| i as u8);
        put(&mut b, 8, 2);
        put(&mut b, 0x34, flags);
        put(&mut b, 0x38, attr);
        let mut expected = b;
        let mut entered = false;
        let status = memory::allocate(&mut b, |a| {
            entered = true;
            assert_eq!(
                (a.client, a.device, a.class),
                (0x03020100, 0x07060504, class)
            );
            assert_eq!(*a.handle, if flags & 0x4000 != 0 { 0x2f2e2d2c } else { 0 });
            assert_eq!(
                &a.parameters[0x30..0x40],
                if flags & 0x20000 != 0 {
                    &expected[0x80..0x90]
                } else {
                    &[0u8; 16][..]
                }
            );
            assert_eq!(a.parameters[0x40..0x68], expected[0x58..0x80]);
            *a.handle = 44;
            a.parameters.fill(0xad);
            NvStatus::INVALID_CLIENT
        });
        assert!(entered);
        assert_eq!(status, NvStatus::INVALID_CLIENT);
        put(&mut expected, 0x2c, 44);
        put(&mut expected, 0x48, 0x100);
        expected[0x18..0x28].fill(0);
        for range in [0x38..0x48, 0x58..0x60, 0x68..0x80, 0x90..0x98] {
            expected[range].fill(0xad);
        }
        assert_eq!(b, expected);
    }
}

#[test]
fn info_preserves_partial_control_values_and_releases_only_its_temporary() {
    use memory::Info;
    for borrowed in [false, true] {
        let mut b = [0xa5; 184];
        put(&mut b, 0, 11);
        put(&mut b, 4, 21);
        put(&mut b, 8, 5);
        let mut events = Vec::new();
        let status = memory::info(&mut b, &mut [0xcc; 0x404], |op| match op {
            Info::Control {
                client,
                object,
                command,
                parameters: p,
            } => {
                assert_eq!(client, 11);
                events.push(command);
                match command {
                    0xd02 => {
                        assert_eq!(object, 11);
                        assert_eq!(p, &[21, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                        put(p, 8, 0x80);
                        NvStatus::OK
                    }
                    0x800293 => {
                        assert_eq!(object, 21);
                        assert_eq!(p, &[0; 8]);
                        put(p, 4, 31);
                        if borrowed {
                            NvStatus::OK
                        } else {
                            NvStatus::OBJECT_NOT_FOUND
                        }
                    }
                    0x20801303 => {
                        assert_eq!(object, if borrowed { 31 } else { 41 });
                        let mut expected = [0; 0x404];
                        expected[0] = 6;
                        for (i, v) in [0x16, 9, 0x10, 0x11, 0x12, 0x13].into_iter().enumerate() {
                            expected[4 + i * 8] = v;
                        }
                        assert_eq!(p, expected);
                        put(p, 0, 0);
                        for (i, v) in [33, u32::MAX, u32::MAX, 55].into_iter().enumerate() {
                            put(p, 8 + i * 8, v);
                        }
                        NvStatus::INVALID_DATA
                    }
                    _ => panic!(),
                }
            }
            Info::Temporary {
                client,
                device,
                handle,
            } => {
                assert_eq!((client, device, *handle), (11, 21, 0));
                *handle = 41;
                events.push(2);
                NvStatus::OK
            }
            Info::Release { client, handle } => {
                assert_eq!((client, handle), (11, 41));
                events.push(3);
                NvStatus::INVALID_CLIENT
            }
        });
        assert_eq!(status, NvStatus::INVALID_DATA);
        if borrowed {
            assert_eq!(events, [0xd02, 0x800293, 0x20801303]);
        } else {
            assert_eq!(events, [0xd02, 0x800293, 2, 0x20801303, 3]);
        }
        for (offset, kib) in [
            (24, u64::from(u32::MAX) * 2),
            (32, 33),
            (48, 0),
            (56, 0),
            (64, 55),
        ] {
            assert_eq!(&b[offset..offset + 8], &(kib << 10).to_le_bytes());
        }
        assert_eq!(b[40..48], [0xa5; 8]);
    }
}

fn physical_owner() -> memory::local::Owner {
    use nv_win_core::surface::layout::{Mmu, Policy};
    memory::local::Owner {
        layout: Policy {
            mmu: Some(Mmu {
                big_page: 65536,
                large: [true; 3],
            }),
            force_small: false,
            prefer_2m: true,
            compression_quantum: 65536,
            compression_floor: false,
            round_small_compressed: false,
        },
        client_value: 0,
        alternate: false,
        allow_fallback: true,
    }
}

#[test]
fn local_scheduler_and_padding_reach_the_same_physical_granularity() {
    for (flags, size) in [(0x14004, 65536), (0x1400c, 8192)] {
        let mut packet = [0; 184];
        for (k, x) in [
            (0, 11),
            (4, 21),
            (8, 2),
            (52, flags),
            (56, 0x800000),
            (88, size),
            (144, 8),
        ] {
            put(&mut packet, k, x);
        }
        let result = memory::allocate(&mut packet, |call| {
            assert_eq!((call.client, call.device, call.class), (11, 21, 0x40));
            let mut heap = Heap::<Vec<u8>, 1>::EMPTY;
            heap.register(0, 64, false, |n| Some(vec![0; n])).unwrap();
            heap.update(0, 0..6, 2, 127).unwrap();
            let r = physical_owner()
                .reserve(
                    call.parameters,
                    |n| {
                        assert_eq!(n, 48);
                        Some(vec![0xaa; n])
                    },
                    |plan, addresses| {
                        assert_eq!(
                            plan,
                            memory::local::Placement {
                                pages: 1,
                                page_bytes: 65536,
                                flags: 0x2c2,
                                minimum: 0,
                                maximum: 0,
                                alignment: 65536
                            }
                        );
                        assert_eq!(addresses, &[[0; 8]]);
                        // Inject only the outer admission and commit boundary.
                        let mut found = Candidate::default();
                        let status = heap
                            .contiguous(
                                0,
                                Search {
                                    minimum: plan.minimum,
                                    maximum: plan.maximum,
                                    count: u64::from(plan.pages),
                                    page_bytes: plan.page_bytes,
                                    alignment: plan.alignment,
                                    upper_half: None,
                                    reverse: false,
                                    suppress_fallback: false,
                                },
                                &mut found,
                            )
                            .unwrap();
                        assert_eq!(found.completed, 1);
                        addresses[0] = found.address.to_le_bytes();
                        status
                    },
                )
                .unwrap();
            assert!(r.contiguous());
            assert_eq!(r.extent(), 65536);
            // Emulate a failure later in construction. No parent is attached.
            r.rollback(|a, bytes, special| {
                assert_eq!(a, &[0x60000u64.to_le_bytes()]);
                assert_eq!((bytes, special), (65536, false));
            });
            NvStatus::INVALID_DATA
        });
        assert_eq!(result, NvStatus::INVALID_DATA);
        assert_eq!(&packet[56..60], &0x10800000u32.to_le_bytes());
        assert_eq!(&packet[88..92], &size.to_le_bytes());
    }
}

#[test]
fn placement_retries_only_when_allowed_and_rebuilds_the_record() {
    for (mode, alternate, allow, choices) in [
        (0, false, true, &[true, false][..]),
        (0, false, false, &[true]),
        (0x08000000, false, true, &[false]),
        (0x10000000, false, true, &[true]),
        (0x18000000, false, false, &[true, false]),
        (0x18000000, true, false, &[false]),
    ] {
        let mut owner = physical_owner();
        owner.alternate = alternate;
        owner.allow_fallback = allow;
        let mut p = [0; 128];
        put(&mut p, 24, mode | 0x800000);
        put(&mut p, 64, 3 * 65536);
        put(&mut p, 112, 4);
        let original = p;
        let mut calls = Vec::new();
        let result = owner.reserve(
            &mut p,
            |n| Some(vec![0xa5; n]),
            |plan, a| {
                assert!(a.iter().all(|v| v == &[0; 8]));
                calls.push(plan.flags & 64 != 0);
                assert_eq!(a.len(), if plan.flags & 64 != 0 { 1 } else { 3 });
                for (i, v) in a.iter_mut().enumerate() {
                    *v = (0x80000 + i as u64 * 65536).to_le_bytes();
                }
                if plan.flags & 64 != 0 {
                    NvStatus(0x51)
                } else {
                    NvStatus::OK
                }
            },
        );
        assert_eq!(calls, choices);
        if *choices.last().unwrap() {
            assert_eq!(result.err(), Some(NvStatus(0x51)));
            assert_eq!(p, original);
        } else {
            assert_eq!(&p[24..28], &0x08800000u32.to_le_bytes());
            result.unwrap().rollback(|a, n, extra| {
                assert_eq!((a.len(), n, extra), (3, 65536, true));
                assert_eq!(a[2], 0xa0000u64.to_le_bytes());
            });
        }
    }
}
