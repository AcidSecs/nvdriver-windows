//! DriverEntry configuration for the Windows miniport. NVIDIA 621.01
//! 14195ae90 selects the key, 141959a60 reads a DWORD and 1461e472d
//! copies just its low byte into a byte-width configuration entry.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriverKey {
    Parameters,
    Service,
}

pub const VPR_PAGING_CONTEXT: &str = "WDDMv21EnableVprPagingContext";

#[derive(Clone, Copy)]
pub struct Value {
    pub kind: u32,
    pub len: u32,
    pub bytes: [u8; 4],
}

impl Value {
    pub fn dword(self) -> Option<u32> {
        // REG_BINARY has an exact length check. Types 4 and 5 use
        // the same byte order. Refuse a short read of any type.
        match (self.kind, self.len) {
            (3, 4) | (4 | 5, 4..) => Some(u32::from_le_bytes(self.bytes)),
            _ => None,
        }
    }
}

/// Backend handles stay private to one read and are closed on all
/// outcomes, including malformed values and fallback.
pub trait DriverRegistry {
    type Key;
    fn open(&self, key: DriverKey) -> Option<Self::Key>;
    fn query(&self, key: &Self::Key, name: &str) -> Option<Value>;
    fn close(&self, key: Self::Key);
}

fn read<R: DriverRegistry>(registry: &R, key: DriverKey, name: &str) -> Option<u32> {
    let key = registry.open(key)?;
    let result = registry.query(&key, name);
    registry.close(key);
    result?.dword()
}

/// 14195af0d..b01a and 140e0dcb0. The fallback uses the incoming
/// DriverEntry path. Both the version and the build are unsigned.
pub fn driver_dword<R: DriverRegistry>(
    registry: &R,
    major: u32,
    build: u32,
    name: &str,
) -> Option<u32> {
    if build > 0x4298 {
        if let Some(value) = read(registry, DriverKey::Parameters, name) {
            return Some(value);
        }
    }
    if major >= 10 && build >= 0x64fa {
        return None;
    }
    read(registry, DriverKey::Service, name)
}

pub fn vpr_setting<R: DriverRegistry>(registry: &R, major: u32, build: u32) -> u8 {
    // 1461e5bd6 initializes 1413f432e to zero before row 5bh is read.
    driver_dword(registry, major, build, VPR_PAGING_CONTEXT).unwrap_or(0) as u8
}

/// One-byte settings in 1461e3110, stored as predicates after applying
/// the matching OS tests. Configured values use only their low byte.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreemptionSettings(u8);

pub const PREEMPTION_NAMES: [&str; 6] = [
    "EnableMidBufferPreemption",
    "EnableAsyncMidBufferPreemption",
    "EnableSCGMidBufferPreemption",
    "EnableCEPreemption",
    "DisableCudaContextPreemption",
    "EnableKMBufferResetEngineOnNonSLI",
];

impl PreemptionSettings {
    /// 140e0db40, 140e0dbb0 and 140e0dbf0 use unsigned comparisons.
    pub fn from_bytes(major: u32, build: u32, values: [u8; 6]) -> Self {
        let [mid, asynchronous, scg, copy, disable_cuda, kernel] = values;
        let enabled = [
            major >= 10 && build >= 0x2b2a && mid != 0,
            asynchronous != 0,
            scg != 0,
            copy != 0,
            major >= 10 && build >= 0x3f7c && disable_cuda == 0,
            kernel != 0,
        ];
        let mut bits = 0;
        for (index, flag) in enabled.into_iter().enumerate() {
            bits |= u8::from(flag) << index;
        }
        Self(bits)
    }

    pub const fn packed(self) -> u8 {
        self.0
    }
    pub const fn unpack(bits: u8) -> Self {
        Self(bits)
    }
    pub fn mid_buffer(self) -> bool {
        self.0 & 1 != 0
    }
    pub fn asynchronous(self) -> bool {
        self.0 & 2 != 0
    }
    pub fn scg(self) -> bool {
        self.0 & 4 != 0
    }
    pub fn copy_engine(self) -> bool {
        self.0 & 8 != 0
    }
    pub fn cuda(self) -> bool {
        self.0 & 16 != 0
    }
    pub fn kernel_reset(self) -> bool {
        self.0 & 32 != 0
    }
}

pub fn preemption_settings<R: DriverRegistry>(
    registry: &R,
    major: u32,
    build: u32,
) -> PreemptionSettings {
    // 1461e5a5f..74, 1461e5af5, 1461e5b1f..39.
    let mut entries = [
        u8::from(major >= 10 && build >= 0x2b2a),
        1,
        0,
        1,
        u8::from(major < 10 || build < 0x42ad),
        0,
    ];
    for (name, value) in PREEMPTION_NAMES.into_iter().zip(&mut entries) {
        if let Some(data) = driver_dword(registry, major, build, name) {
            *value = data as u8;
        }
    }
    PreemptionSettings::from_bytes(major, build, entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    struct Keys {
        opened: Cell<u32>,
        closed: Cell<u32>,
        parameters: Option<Value>,
        service: Option<Value>,
    }

    impl DriverRegistry for Keys {
        type Key = DriverKey;
        fn open(&self, key: DriverKey) -> Option<Self::Key> {
            // Earlier keys must be released before trying the next.
            assert_eq!(self.opened.get(), self.closed.get());
            self.opened.set(self.opened.get() + 1);
            Some(key)
        }
        fn query(&self, key: &Self::Key, name: &str) -> Option<Value> {
            assert_eq!(name, "WDDMv21EnableVprPagingContext");
            match key {
                DriverKey::Parameters => self.parameters,
                DriverKey::Service => self.service,
            }
        }
        fn close(&self, _: Self::Key) {
            self.closed.set(self.closed.get() + 1);
        }
    }
    #[test]
    fn precedence_fallback_and_byte_width() {
        let mut k = Keys {
            opened: Cell::new(0),
            closed: Cell::new(0),
            parameters: None,
            service: Some(Value {
                kind: 4,
                len: 4,
                bytes: 257u32.to_le_bytes(),
            }),
        };
        for (major, build, count, value) in [
            (10, 17048, 1, 1),
            (10, 17049, 2, 1),
            (10, 25849, 2, 1),
            (10, 25850, 1, 0),
            (6, 25850, 2, 1),
        ] {
            let before = k.opened.get();
            assert_eq!(vpr_setting(&k, major, build), value);
            assert_eq!(k.closed.get(), before + count);
            assert_eq!(k.closed.get(), k.opened.get());
        }
        for (kind, len, value) in [
            (3, 3, 1),
            (3, 4, 2),
            (4, 4, 2),
            (5, 4, 2),
            (5, 0, 1),
            (11, 8, 1),
        ] {
            k.parameters = Some(Value {
                kind,
                len,
                bytes: [2, 3, 4, 5],
            });
            assert_eq!(vpr_setting(&k, 10, 22000), value);
            assert_eq!(k.opened.get(), k.closed.get());
        }
    }
}
