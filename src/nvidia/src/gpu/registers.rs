//! R620 register reads using aperture zero, instance zero.
//! The provider owns the mapping, synchronization and GPU-specific services.
//! This is the checked access path, separate from the low-level DWORD load.

use nv_win_abi::NvStatus;

/// Inputs consumed by the second half of 621.01 14012D2C0 after +310.
/// The PCI query for state 3 must occur before testing the last four flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadState {
    pub a41: bool,
    pub a42: bool,
    pub state: u32,
    pub aa4: bool,
    pub a87: bool,
    /// Optional G+27D0 object's byte +120. False when absent.
    pub dependent: bool,
    pub a44: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registration {
    pub flags: u32,
    pub aperture: u32,
    pub instance: u32,
    pub first: u32,
    pub last: u32,
}

/// An active traversal of the 140327BF0 registrations. Only provide this
/// after checking the thread's bit 3 and pinning the list under its lock.
/// The provider releases that reference under the lock and drains pending
/// removals at the last exit. Callbacks execute outside the lock.
pub trait Traversal {
    type Key: Copy;
    fn first(&self) -> Option<Self::Key>;
    fn next(&self, key: Self::Key) -> Option<Self::Key>;
    fn registration(&self, key: Self::Key) -> Registration;
    /// None denotes a null function. Width and preceding flags are inputs.
    fn invoke(&mut self, key: Self::Key, offset: u32, width: u32, flags: u32) -> Option<u32>;
}

/// Flags are accumulated even when the matching registration lacks a
/// callback. The last supplying callback wins. An observer can unregister
/// during its call, so sample its flags and successor again afterwards.
pub fn observe(list: &mut impl Traversal, offset: u32) -> Option<u32> {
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
            let result = list.invoke(key, offset, 32, flags);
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
    (flags & 1 != 0).then_some(value)
}

/// Operations on a live, retained GPU and its aperture-zero descriptor.
/// Direct reads include 140170A80 window handling. Observers run only in
/// the outer dispatcher. Recovery and diagnostics do not supply a value.
pub trait Aperture {
    /// G+A5E and the optional G+22B8 object chain.
    fn redirect(&mut self, offset: u32) -> Option<u32>;
    /// Count one read, acquire/cache descriptor zero and return G+A66.
    fn begin_read(&mut self) -> bool;
    /// Any of A52, A53, A54 or A65.
    fn blocked(&self) -> bool;
    /// G+A4F.
    fn enabled(&self) -> bool;
    fn check(&mut self, offset: u32) -> NvStatus;
    fn state(&self) -> ReadState;
    fn pci_present(&mut self) -> bool;
    fn state_error(&mut self);
    fn observe(&mut self, offset: u32) -> Option<u32>;
    fn direct(&mut self, offset: u32) -> u32;
    fn recover(&mut self);
    fn report_bad(&mut self, offset: u32, value: u32);
}

/// 14012D2C0 returns a status and a separate substitution value.
/// None means access can proceed.
pub fn rejection(io: &mut impl Aperture, offset: u32) -> Option<(NvStatus, u32)> {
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
    let s = io.state();
    if (!s.a41 && !s.a42)
        || s.state == 1
        || (s.state == 3 && io.pci_present())
        || s.aa4
        || s.a87
        || s.dependent
        || s.a44
    {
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
