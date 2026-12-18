//! 621.01 private Device control. Synthetic owners and forwarding services.
use super::*;
use crate::mmu::process::ProcessRanges;
use core::cell::Cell;
const H: u32 = 0x3040;
const R: Handles = Handles {
    client: 0x312,
    device: 0x1001,
    subdevice: 0x2001,
};
const S: Handles = Handles { client: 0x313, ..R };

#[derive(Default)]
struct TestProvider {
    state: (u8, u8),
    no_context: bool,
    mask: u32,
    wrong: u32,
    tokens: Cell<usize>,
    flags: u8,
    route: Option<bool>,
    calls: [usize; 2],
    status: u32,
    other: usize,
}
impl Execution for TestProvider {
    fn context_present(&self) -> bool {
        !self.no_context
    }
    fn selected(&self) -> u32 {
        assert!(!self.no_context);
        self.mask
    }
    fn current_token(&self) -> u64 {
        assert_ne!(self.mask, 0);
        self.tokens.set(self.tokens.get() + 1);
        1 << 40
    }
    fn lock_owner(&self, index: u32) -> u64 {
        assert_ne!(self.mask & (1 << index), 0);
        if self.wrong & (1 << index) != 0 {
            0
        } else {
            1 << 40
        }
    }
}
impl transport::Transport for TestProvider {
    fn adapter_state(&self) -> (u8, u8) {
        self.state
    }
    fn synchronized<T>(&mut self, _: impl FnOnce(&mut Self) -> T) -> T {
        panic!("unexpected multi-owner lock")
    }
    fn send(&mut self, _: transport::Message<'_>) -> NvStatus {
        panic!("unexpected resource message")
    }
}
impl Provider for TestProvider {
    fn forwarding(&self, _: Handles) -> (bool, bool) {
        (self.flags & 1 != 0, self.flags & 2 != 0)
    }
    fn request_gpu(&mut self, _: Handles) -> Option<bool> {
        assert_ne!(self.flags, 0);
        self.route
    }
    fn forward(
        &mut self,
        route: Route,
        owner: Handles,
        command: u32,
        packet: &mut [u8],
    ) -> NvStatus {
        assert_eq!(
            (owner, command, &*packet),
            (R, 0x0080_1812, &H.to_le_bytes()[..])
        );
        self.calls[usize::from(route == Route::Embedded)] += 1;
        NvStatus(self.status)
    }
    fn submit(&mut self, _: Request<'_>) -> NvStatus {
        self.other += 1;
        NvStatus::NOT_SUPPORTED
    }
}
fn device(ns: &mut Namespace, owner: Handles, mode: u32) {
    ns.client(owner.client).unwrap();
    let mut p = [0; 56];
    p[4..8].copy_from_slice(&owner.client.to_le_bytes());
    p[16..20].copy_from_slice(&0x131eu32.to_le_bytes());
    p[24..32].copy_from_slice(&(4u64 << 30).to_le_bytes());
    p[48..52].copy_from_slice(&mode.to_le_bytes());
    ns.device(owner, &mut p).unwrap();
}
fn setup() -> TestProvider {
    TestProvider {
        mask: 1,
        ..TestProvider::default()
    }
}
fn alloc(ns: &mut Namespace, owner: Handles, provider: &mut TestProvider) {
    let mut ranges = ProcessRanges::new(8);
    ranges.private.bytes = 4 << 30;
    let mut packet = ranges.private.allocation();
    assert_eq!(
        ns.dispatch(
            Request::Allocate {
                owner,
                handle: H,
                class: 0x90f1,
                packet: &mut packet
            },
            provider
        ),
        Some(NvStatus::OK)
    );
}
fn bind(
    ns: &mut Namespace,
    owner: Handles,
    h: u32,
    provider: &mut TestProvider,
) -> Option<NvStatus> {
    ns.dispatch(
        Request::Associate {
            owner,
            command: ASSOCIATE,
            packet: &mut h.to_le_bytes(),
        },
        provider,
    )
}
#[test]
fn private_registration_1812_to_1809() {
    let mut ns = Namespace {
        server: RmServer::new(),
    };
    let mut provider = setup();
    device(&mut ns, R, 0);
    device(&mut ns, S, 0);
    alloc(&mut ns, R, &mut provider);
    let explicit = ns.server.resolve_va(R.client, R.device, H).unwrap();
    assert_eq!(explicit.low, 4 << 30);
    let index = ns.server.device_index(R.client, R.device).unwrap();
    assert_ne!(
        ns.server.dispatch_control_params(
            None,
            R.client,
            R.device,
            ASSOCIATE,
            &mut H.to_le_bytes()
        ),
        NvStatus::OK
    );
    assert!(ns.server.objects[index].va.is_none());
    assert_eq!(
        bind(&mut ns, S, H, &mut provider),
        Some(NvStatus::INVALID_OBJECT_HANDLE)
    );
    assert_eq!(bind(&mut ns, R, H, &mut provider), Some(NvStatus::OK));
    assert_eq!(
        bind(&mut ns, R, H, &mut provider),
        Some(NvStatus::INVALID_OBJECT_HANDLE)
    );
    assert_eq!(
        ns.server.resolve_va(R.client, R.device, 0).unwrap(),
        explicit
    );
    assert_eq!(ns.free(R.client, H), NvStatus::OK);
    assert_eq!(
        ns.server.resolve_va(R.client, R.device, 0).unwrap(),
        explicit
    );
    assert_eq!(
        ns.server.resolve_va(R.client, R.device, H),
        Err(NvStatus::OBJECT_NOT_FOUND)
    );
    alloc(&mut ns, S, &mut provider);
    assert_eq!(bind(&mut ns, S, H, &mut provider), Some(NvStatus::OK));
    let j = ns.server.device_index(S.client, S.device).unwrap();
    assert_ne!(ns.server.objects[index].va, ns.server.objects[j].va);
    for h in [R, S] {
        assert_eq!(ns.free(h.client, h.client), NvStatus::OK);
    }
    assert_eq!((provider.calls, provider.other), ([0, 0], 0));
}
#[test]
fn gates_precede_handle_validation_and_failed_transport_keeps_assignment() {
    for flags in 1..=3 {
        for target in [None, Some(false), Some(true)] {
            let mut ns = Namespace {
                server: RmServer::new(),
            };
            device(&mut ns, R, 2);
            let mut provider = TestProvider {
                flags,
                route: target,
                status: 0x56,
                ..TestProvider::default()
            };
            alloc(&mut ns, R, &mut provider);
            for (mask, wrong, absent) in
                [(1, 0, true), (0, 0, false), (0x8000_0001, 1 << 31, false)]
            {
                provider.no_context = absent;
                provider.mask = mask;
                provider.wrong = wrong;
                assert_eq!(
                    bind(&mut ns, R, 0, &mut provider),
                    Some(NvStatus::INVALID_LOCK_STATE)
                );
            }
            provider.mask = 1;
            assert_eq!(
                bind(&mut ns, R, 0, &mut provider),
                Some(NvStatus::INVALID_ARGUMENT)
            );
            assert_eq!(
                bind(&mut ns, R, R.device, &mut provider),
                Some(NvStatus::INVALID_OBJECT_HANDLE)
            );
            assert_eq!(
                bind(&mut ns, R, H, &mut provider),
                Some(NvStatus(if target.is_some() { 0x56 } else { 0x1a }))
            );
            assert_eq!(
                bind(&mut ns, R, H, &mut provider),
                Some(NvStatus::INVALID_OBJECT_HANDLE)
            );
            assert_eq!(
                provider.calls,
                [
                    usize::from(target == Some(false)),
                    usize::from(target == Some(true))
                ]
            );
            assert_eq!(
                ns.server.resolve_va(R.client, R.device, 0),
                Err(NvStatus(0x40))
            );
            assert!(ns.server.resolve_va(R.client, R.device, H).is_ok());
        }
    }
}

#[test]
fn adapter_transition_blocks_registration_but_not_release() {
    for a in 0..=4 {
        for b in 0..=4 {
            let mut ns = Namespace {
                server: RmServer::new(),
            };
            device(&mut ns, R, 0);
            let mut p = setup();
            alloc(&mut ns, R, &mut p);
            p.state = (a, b);
            let blocked = [(2, 1), (3, 1), (1, 2), (2, 2), (2, 3), (3, 3)].contains(&p.state);
            let result = bind(&mut ns, R, H, &mut p);
            assert_eq!(result, if blocked { None } else { Some(NvStatus::OK) });
            assert_eq!(
                ns.dispatch(
                    Request::Control {
                        client: R.client,
                        object: H,
                        command: 0x90f1_0104,
                        packet: &mut [0; 32]
                    },
                    &mut p
                ),
                Some(NvStatus::NOT_SUPPORTED)
            );
            assert_eq!(p.other, 1);
            assert_eq!(
                ns.dispatch(
                    Request::Free {
                        owners: &[R],
                        handle: H,
                        class: 0x90f1
                    },
                    &mut p
                ),
                Some(NvStatus::OK)
            );
            let index = ns.server.device_index(R.client, R.device).unwrap();
            assert_eq!(ns.server.objects[index].va.is_some(), !blocked);
            assert_eq!(ns.free(R.client, R.client), NvStatus::OK);
        }
    }
}
