//! R620 checked register access using aperture zero, instance zero.
//! The provider owns the mapping, synchronization and GPU-specific services.
//! This is the checked access path, separate from the low-level DWORD load.

use nv_win_abi::NvStatus;

mod write;
pub use write::*;

/// Sampling boundaries of 14012D2C0 for both checked reads and writes.
pub trait Validation {
    /// Save the optional G+27D0 object's +120 byte before any callback.
    fn dependent(&self) -> bool;
    /// Any of A52, A53, A54 or A65.
    fn blocked(&self) -> bool;
    fn enabled(&self) -> bool;
    fn check(&mut self, offset: u32) -> NvStatus;
    /// 140125570 returns true when both A41 and A42 are clear.
    fn unrestricted(&self) -> bool;
    fn state(&self) -> u32;
    fn pci_present(&mut self) -> bool;
    /// AA4 or A87. Sample after a failed PCI predicate.
    fn override_active(&self) -> bool;
    fn a44(&self) -> bool;
    fn state_error(&mut self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registration {
    pub flags: u32,
    pub aperture: u32,
    pub instance: u32,
    pub first: u32,
    pub last: u32,
}

/// Intrusive registration list shared by read and write dispatchers.
/// Callbacks may change an entry's flags and successor during a walk.
pub trait List {
    type Key: Copy;
    fn first(&self) -> Option<Self::Key>;
    fn next(&self, key: Self::Key) -> Option<Self::Key>;
    fn registration(&self, key: Self::Key) -> Registration;
}

pub trait Traversal: List {
    /// None denotes a null function. Width and preceding flags are inputs.
    fn invoke(&mut self, key: Self::Key, offset: u32, width: u32, flags: u32) -> Option<u32>;
}

// Both traversals consume the pre-call range and the post-call flags
// and successor. A missing callback still contributes its node's flags.
fn walk<L: List>(
    list: &mut L,
    offset: u32,
    mut invoke: impl FnMut(&mut L, L::Key, u32) -> Option<u32>,
) -> (u32, u32) {
    let mut item = list.first();
    let mut flags = 0;
    let mut value = 0;
    while let Some(key) = item {
        let before = list.registration(key);
        if before.flags & 4 == 0
            && before.aperture == 0
            && before.instance == 0
            && (before.first..=before.last).contains(&offset)
        {
            let result = invoke(list, key, flags);
            let current = list.registration(key).flags;
            if current & 1 != 0
                && let Some(v) = result
            {
                value = v;
            }
            flags |= current;
        }
        item = list.next(key);
    }
    (flags, value)
}

/// The last supplying read callback wins. Requires a pinned list.
/// Use observe_read to manage walker references and final cleanup.
pub fn observe(list: &mut impl Traversal, offset: u32) -> Option<u32> {
    let (flags, value) = walk(list, offset, |l, k, f| l.invoke(k, offset, 32, f));
    (flags & 1 != 0).then_some(value)
}

/// Operations on a live, retained GPU and its aperture-zero descriptor.
/// Direct reads include 140170A80 window handling. Observers run only in
/// the outer dispatcher. Recovery and diagnostics do not supply a value.
pub trait Aperture: Validation {
    /// G+A5E and the optional G+22B8 object chain.
    fn redirect(&mut self, offset: u32) -> Option<u32>;
    /// Count one read, acquire/cache descriptor zero and return G+A66.
    fn begin_read(&mut self) -> bool;
    fn observe(&mut self, offset: u32) -> Option<u32>;
    fn direct(&mut self, offset: u32) -> u32;
    fn recover(&mut self);
    fn report_bad(&mut self, offset: u32, value: u32);
}

/// 14012D2C0 returns a status and a separate substitution value.
/// None means access can proceed.
pub fn rejection(io: &mut impl Validation, offset: u32) -> Option<(NvStatus, u32)> {
    let dependent = io.dependent();
    if io.blocked() {
        return Some((NvStatus(0x10), u32::MAX));
    }
    if !io.enabled() {
        return Some((NvStatus(0x0f), u32::MAX));
    }
    let status = io.check(offset);
    if status != NvStatus::OK {
        return Some((status, 0));
    }
    if io.unrestricted() {
        return None;
    }
    match io.state() {
        1 => return None,
        3 if io.pci_present() => return None,
        _ => {}
    }
    if io.override_active() || dependent || io.a44() {
        return None;
    }
    io.state_error();
    Some((NvStatus(0x11), u32::MAX))
}

/// 14012E5F0. GB202 selector 41h, role 1, slot +698 returns offset zero.
/// A failed precheck and a redirected or direct read bypass postprocessing.
pub fn read_gb202(io: &mut impl Aperture, offset: u32) -> u32 {
    if let Some(v) = io.redirect(offset) {
        return v;
    }
    if io.begin_read() {
        return io.direct(offset);
    }
    if let Some((_, v)) = rejection(io, offset) {
        return v;
    }
    let mut value = io.observe(offset).unwrap_or_else(|| io.direct(offset));
    if value == u32::MAX && io.direct(0) == u32::MAX {
        io.recover();
        value = io.direct(offset);
    }
    if value & 0xfff0_0000 == 0xbad0_0000 {
        io.report_bad(offset, value);
    }
    value
}
