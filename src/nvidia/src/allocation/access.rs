//! Which memory an allocation may live in, and whether the processor may reach it.
//! 621.47 1418d12a0 (selectors) and 1418d19f0 (access). Checked with 2100 allocations recorded on the stock driver:
//! `EXISTING` is set exactly when the program brings its own memory.

use super::segments::Selectors;
use nv_win_abi::NtStatus;

const PRIMARY: u64 = 1 << 1;
const PIN: u64 = 1 << 10;
const NO_HOST: u64 = 1 << 11;
const EXISTING: u64 = 1 << 24;
const HISTORY: u64 = 1 << 59;
const USAGE_PRIMARY: u32 = 4;
const USAGE_LOCAL: u32 = 0x24_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub selectors: Selectors,
    /// The program may ask for a view of it. Windows refuses to share video memory that says so.
    pub host: bool,
    /// Processor caches stay on (system memory with selector bit 6).
    pub cached: bool,
    /// The memory is that of the program (`pSystemMem`).
    pub existing: bool,
}

impl Access {
    pub fn resolve(attributes: u64, usage: u32, mut s: Selectors) -> Result<Self, NtStatus> {
        s.fold();
        let existing = attributes & EXISTING != 0;
        let primary = usage & USAGE_PRIMARY != 0;
        let local = usage & USAGE_LOCAL != 0;
        if attributes & PIN != 0 {
            s.read = 1;
            s.write = 1;
        }
        if existing {
            if s.read | s.write == 1 || attributes & PRIMARY != 0 || primary {
                return Err(NtStatus::INVALID_PARAMETER);
            }
            s.read &= !1;
            s.write &= !1;
        }
        if primary {
            s.force(if usage & 0x0100_0010 == 0x0100_0010 {
                2
            } else {
                1
            });
        }
        if local {
            s.force(1);
        }
        let mut no_host = attributes & NO_HOST != 0;
        let mut host = attributes & HISTORY != 0;
        let mut cached = false;
        if s.read & 0x40 != 0 {
            cached = true;
            host = true;
            no_host = s.read & 1 != 0;
        }
        if local {
            host = false;
            no_host = true;
        }
        if attributes & PIN != 0 {
            host = false;
            cached = false;
            no_host = true;
        }
        Ok(Self {
            selectors: s,
            host: host || !no_host,
            cached,
            existing,
        })
    }

    /// May it be in video memory?
    pub fn local(&self) -> bool {
        self.selectors.read & 1 != 0
    }
}
