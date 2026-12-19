//! Deterministic scheduler for the platform boundary. The RefCell also
//! rejects any wait, stall or wake while the registry is still locked.
use nv_win_abi::NvStatus;
use nv_win_core::rmapi::guard::slots::{acquire, release, Registry, Runtime, Shared, Slot};
use std::{
    cell::{Cell, RefCell, RefMut},
    sync::atomic::Ordering::SeqCst,
};

#[derive(Default)]
pub(super) struct Driver {
    pub(super) registry: RefCell<Registry>,
    shared: Shared,
    irql: Cell<u8>,
    clock: Cell<u64>,
    stalls: Cell<u32>,
    waits: Cell<u32>,
    signals: RefCell<Vec<Option<u32>>>,
    diagnostics: RefCell<Vec<u32>>,
    events: RefCell<Vec<(u32, u32)>>,
}

impl Driver {
    pub(super) fn new(active: u32) -> Self {
        let mut d = Self::default();
        let r = d.registry.get_mut();
        r.active = active;
        for (i, slot) in r.entries.iter_mut().enumerate() {
            if active & (1 << i) != 0 {
                *slot = Slot::available()
            }
        }
        d
    }
}

impl Runtime for Driver {
    type Object = u32;
    type Guard<'a> = RefMut<'a, Registry>;
    fn enter(&self) -> Self::Guard<'_> {
        self.registry.borrow_mut()
    }
    fn shared(&self) -> &Shared {
        &self.shared
    }
    fn thread(&self) -> u64 {
        9
    }
    fn irql(&self) -> u8 {
        self.irql.get()
    }
    fn adjust(&self) -> [u16; 2] {
        [11, 12]
    }
    fn restore(&self) {
        assert!(self.registry.try_borrow().is_ok())
    }
    fn poll_first(&self) -> bool {
        true
    }
    fn timing(&self) -> bool {
        true
    }
    fn now(&self) -> u64 {
        self.clock.set(self.clock.get() + 1);
        self.clock.get()
    }
    fn stall_us(&self, us: u32) {
        assert_eq!(us, 30);
        assert!(self.registry.try_borrow().is_ok());
        self.stalls.set(self.stalls.get() + 1)
    }
    fn wait(&self, i: u32) {
        let mut r = self.enter();
        self.waits.set(self.waits.get() + 1);
        assert!(self.waits.get() <= 2);
        let slot = &mut r.entries[i as usize];
        assert_eq!(slot.count, -1);
        assert!(!slot.notified);
        slot.notified = true;
        if self.waits.get() == 2 {
            slot.count += 1;
            slot.busy = false;
            slot.owner = None;
            r.held &= !(1 << i);
        }
    }
    fn signal(&self, i: Option<u32>) {
        assert!(self.registry.try_borrow().is_ok());
        self.signals.borrow_mut().push(i)
    }
    fn acquired(&self, i: u32) {
        self.events.borrow_mut().push((1, i))
    }
    fn releasing(&self, i: u32) {
        self.events.borrow_mut().push((2, i))
    }
    fn event(&self, n: u32) {
        assert!(self.registry.try_borrow().is_err());
        self.events.borrow_mut().push((3, n))
    }
    fn diagnostic(&self, n: u32) {
        self.diagnostics.borrow_mut().push(n)
    }
    fn first(&self, _: u32) -> Option<u32> {
        panic!("unexpected rollback")
    }
    fn group(&self, object: u32) -> u32 {
        object
    }
    fn defer(&self, target: u32, mode: u32) {
        self.events.borrow_mut().push((target, mode))
    }
    fn held_mask(&self) -> u32 {
        self.registry.borrow().held
    }
    fn conflict_mask(&self) -> u32 {
        0
    }
    fn owner(&self, i: u32) -> Option<u64> {
        self.registry.borrow().entries[i as usize].owner
    }
}

#[test]
fn irql_preflight_and_nonrecursive_order_precede_slot_changes() {
    let d = Driver::new(0x8000_0003);
    assert_eq!(acquire(&d, 0, 0), Err(NvStatus(0x10006)));
    assert_eq!(acquire(&d, 4, 0), Err(NvStatus(0x3f)));
    assert_eq!(acquire(&d, 6, 0), Ok(2));
    d.irql.set(2);
    assert_eq!(acquire(&d, 3, 0), Err(NvStatus(0x63)));
    assert!(d.diagnostics.borrow().is_empty());
    assert_eq!(acquire(&d, 1, 0), Err(NvStatus(0x2f)));
    assert_eq!(*d.diagnostics.borrow(), [0x388]);
    assert_eq!(acquire(&d, 1 << 31, 0), Ok(1 << 31));
    assert_eq!(d.enter().owned(9), 0x8000_0002);
    assert_eq!(release(&d, 0x8000_0002, None, 4), NvStatus::OK);
    assert_eq!(
        *d.events.borrow(),
        [(1, 1), (3, 2), (1, 31), (3, 2), (2, 31), (2, 1), (3, 3)]
    );
    let r = d.enter();
    assert_eq!(r.held, 0);
    assert!(r.history[1].elevated);
    assert_eq!(r.history[2].caller, 4);
    assert_eq!(r.entries[31].metadata, [11, 12]);
}

#[test]
fn repeated_wakes_charge_the_count_once_and_clear_notification() {
    let d = Driver::new(1);
    d.enter().held = 1;
    d.enter().entries[0] = Slot {
        owner: Some(7),
        busy: true,
        ..Slot::default()
    };
    assert_eq!(acquire(&d, u32::MAX, 5), Ok(1));
    assert_eq!((d.stalls.get(), d.waits.get()), (20, 2));
    let slot = d.enter().entries[0];
    assert_eq!((slot.count, slot.owner, slot.notified), (0, Some(9), false));
    assert_eq!(release(&d, 1, None, 10), NvStatus::OK);
    assert_eq!(d.enter().entries[0].count, 1);
}

#[test]
fn wake_at_high_irql_defers_the_whole_set_then_drains_descending() {
    let d = Driver::new(3);
    d.enter().cursor = 31;
    assert_eq!(acquire(&d, u32::MAX, 4), Ok(3));
    d.enter().entries[0].count = -1;
    d.shared.auxiliary.store(1, SeqCst);
    d.irql.set(3);
    assert_eq!(release(&d, 3, Some(3), 5), NvStatus(0x4d));
    assert_eq!(d.events.borrow().last(), Some(&(3, 2)));
    assert_eq!(release(&d, 3, None, 6), NvStatus(0x40));
    assert_eq!(d.held_mask(), 3);
    assert!(!d.enter().entries[0].notified);
    assert_eq!(d.shared.pending.fetch_or(2, SeqCst), 1);
    assert!(d.signals.borrow().is_empty());
    d.irql.set(2);
    assert_eq!(release(&d, 3, None, 7), NvStatus(0x4d));
    assert_eq!(*d.signals.borrow(), [Some(1), Some(0), None]);
    assert_eq!(d.shared.pending.load(SeqCst), 0);
    let r = d.enter();
    assert_eq!(r.cursor, 3);
    assert!(r.entries[0].notified);
    assert_eq!((r.history[1].index, r.history[2].index), (1, 0));
    assert_eq!(r.held, 0);
}
