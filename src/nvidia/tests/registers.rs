//! Synthetic singleton aperture. No device access.
use nv_win_abi::NvStatus;
use nv_win_core::gpu::registers::*;

#[derive(Default)]
struct Bus {
    dependent: bool,
    pci_change: bool,
    late: bool,
    redirected: bool,
    active: bool,
    attempts: u32,
    checks: u32,
    refused: u32,
    first: Option<usize>,
    retired: Option<usize>,
    next: [Option<usize>; 4],
    flags: [u32; 4],
    walkers: u32,
    pending: bool,
    locked: bool,
    calls: Vec<(usize, u32)>,
    stores: Vec<(u32, u32)>,
    window: Vec<(u32, u32)>,
    barriers: u32,
    extended: bool,
    elevated: bool,
    redirect_18: bool,
}

impl Validation for Bus {
    fn dependent(&self) -> bool {
        self.dependent
    }
    fn blocked(&self) -> bool {
        false
    }
    fn enabled(&self) -> bool {
        true
    }
    fn check(&mut self, _: u32) -> NvStatus {
        self.checks += 1;
        self.dependent = !self.dependent;
        NvStatus::OK
    }
    fn unrestricted(&self) -> bool {
        false
    }
    fn state(&self) -> u32 {
        3
    }
    fn pci_present(&mut self) -> bool {
        self.late = self.pci_change;
        false
    }
    fn override_active(&self) -> bool {
        self.late
    }
    fn a44(&self) -> bool {
        false
    }
    fn state_error(&mut self) {
        self.refused += 1
    }
}

impl List for Bus {
    type Key = usize;
    fn first(&self) -> Option<usize> {
        self.first
    }
    fn next(&self, k: usize) -> Option<usize> {
        self.next[k]
    }
    fn registration(&self, k: usize) -> Registration {
        Registration {
            flags: self.flags[k],
            aperture: 0,
            instance: 0,
            first: 4,
            last: 8,
        }
    }
}

impl Observers for Bus {
    fn under_lock(&mut self, f: impl FnOnce(&mut Self)) {
        assert!(!self.locked);
        self.locked = true;
        f(self);
        self.locked = false;
    }
    fn walkers(&self) -> u32 {
        self.walkers
    }
    fn set_walkers(&mut self, n: u32) {
        assert!(self.locked);
        self.walkers = n
    }
    fn pending(&self) -> bool {
        self.pending
    }
    fn clear_pending(&mut self) {
        assert!(self.locked);
        self.pending = false
    }
    fn set_first(&mut self, k: Option<usize>) {
        self.first = k
    }
    fn set_next(&mut self, k: usize, n: Option<usize>) {
        self.next[k] = n
    }
    fn retired(&self) -> Option<usize> {
        self.retired
    }
    fn set_retired(&mut self, k: usize) {
        self.retired = Some(k)
    }
}

impl WriteObservers for Bus {
    fn on_write(&mut self, k: usize, off: u32, data: u32, width: u32, prior: u32) {
        assert!(!self.locked && self.walkers > 0);
        assert_eq!((off, data, width), (8, 0x1234, 32));
        self.calls.push((k, prior));
        if k == 0 {
            self.flags[0] = 6;
            self.pending = true;
        }
    }
}

impl WriteAperture for Bus {
    fn scope(&mut self, start: bool) {
        assert_ne!(start, self.active);
        self.active = start
    }
    fn redirect_write(&mut self, _: u32, _: u32) -> bool {
        self.redirected
    }
    fn begin_write(&mut self) {
        assert!(self.active);
        self.attempts += 1
    }
    fn observers_disabled(&self) -> bool {
        false
    }
    fn window_enabled(&self) -> bool {
        true
    }
    fn discover(&mut self) -> Option<Window> {
        Some(Window::GB202)
    }
    fn extended(&self) -> bool {
        self.extended
    }
    fn mapped(&self) -> bool {
        true
    }
    fn redirect_18(&self) -> bool {
        self.redirect_18
    }
    fn above_dispatch(&mut self) -> bool {
        self.elevated
    }
    fn write_window(&mut self, r: u32, v: u32) {
        self.window.push((r, v))
    }
    fn store(&mut self, i: u32, v: u32) {
        self.stores.push((i, v))
    }
    fn barrier(&mut self) {
        self.barriers += 1;
        assert_eq!(self.barriers as usize, self.stores.len())
    }
}

#[test]
fn dependent_is_saved_before_check_but_late_flags_follow_pci() {
    let mut b = Bus {
        dependent: true,
        ..Default::default()
    };
    write_gb202(&mut b, 7, 1);
    write_gb202(&mut b, 7, 2);
    assert_eq!((b.attempts, b.checks, b.refused), (2, 2, 1));
    b.dependent = false;
    b.pci_change = true;
    write_gb202(&mut b, 9, 3);
    b.redirected = true;
    write_gb202(&mut b, 9, 4);
    assert_eq!(b.stores, [(1, 1), (2, 3)]);
    assert_eq!((b.attempts, b.checks, b.refused, b.barriers), (3, 3, 1, 2));
    assert!(!b.active);
}

#[test]
fn suppression_preserves_later_callbacks_and_final_cleanup_order() {
    let mut b = Bus {
        first: Some(0),
        next: [Some(1), Some(2), Some(3), None],
        flags: [0, 1, 4, 0],
        pci_change: true,
        ..Default::default()
    };
    write_gb202(&mut b, 8, 0x1234);
    assert_eq!(b.calls, [(0, 0), (1, 6), (3, 7)]);
    assert_eq!(b.walkers, 0);
    assert!(!b.pending);
    assert_eq!((b.first, b.next[1], b.next[3]), (Some(1), Some(3), None));
    assert_eq!((b.retired, b.next[2], b.next[0]), (Some(2), Some(0), None));
    assert!(b.stores.is_empty());
    assert!(!b.active);
}

#[test]
fn window_requires_a_complete_dword_and_redirect_precedes_irql() {
    let mut b = Bus {
        pci_change: true,
        ..Default::default()
    };
    write_gb202(&mut b, 0x92018, 1);
    write_gb202(&mut b, 0x9202c, 2);
    write_gb202(&mut b, 0x9202d, 3);
    b.extended = true;
    b.elevated = true;
    write_gb202(&mut b, 0x92040, 4);
    b.redirect_18 = true;
    write_gb202(&mut b, 0x92018, 5);
    assert_eq!(b.window, [(0x18, 1), (0x2c, 2), (0x1c, 5)]);
    assert_eq!(b.stores, [(0x9202d >> 2, 3)]);
    assert_eq!(b.barriers, 1);
    let wrapped = Window {
        base: 0xffff_ff00,
        length: 0x200,
    };
    assert_eq!(wrapped.relative(0xffff_ff00, true), None);
}
