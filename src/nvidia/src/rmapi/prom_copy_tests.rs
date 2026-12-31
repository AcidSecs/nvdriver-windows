use super::*;
extern crate std;
use std::{cell::RefCell, vec, vec::Vec};

fn at(offset: u64) -> u64 {
    PROM_BASE + offset
}

#[test]
fn a_good_word_is_read_once() {
    let mut buffer = vec![0u8; PromCopy::BYTES];
    let copy = PromCopy::new(&mut buffer).unwrap();
    let asked = RefCell::new(Vec::new());
    let read = |address: u64| {
        asked.borrow_mut().push(address);
        Some(0x1234_0000 | (address as u32 & 0xffff))
    };
    // First, last and two neighbours, whose words are different. Zero is a word like any other.
    let last = u64::from(PROM_BYTES) - 4;
    for _ in 0..3 {
        assert_eq!(copy.read(at(0), read), Some(0x1234_0000));
        assert_eq!(copy.read(at(0x20), read), Some(0x1234_0020));
        assert_eq!(copy.read(at(0x24), read), Some(0x1234_0024));
        assert_eq!(copy.read(at(last), read), Some(0x1234_fffc));
    }
    assert_eq!(*asked.borrow(), [at(0), at(0x20), at(0x24), at(last)]);
    assert_eq!(copy.read(at(0x40), |_| Some(0)), Some(0));
    assert_eq!(copy.read(at(0x40), |_| panic!("held")), Some(0));
    // A second handle is the same copy.
    let other = copy;
    assert_eq!(other.read(at(0x20), |_| panic!("held")), Some(0x1234_0020));
}

#[test]
fn a_failed_or_error_word_is_not_kept() {
    let mut buffer = vec![0u8; PromCopy::BYTES];
    let copy = PromCopy::new(&mut buffer).unwrap();
    assert_eq!(copy.read(at(8), |_| None), None);
    for error in [u32::MAX, 0xbadf_1100, 0xbad0_0200] {
        assert_eq!(copy.read(at(8), |_| Some(error)), Some(error));
    }
    assert_eq!(copy.read(at(8), |_| Some(0x55aa)), Some(0x55aa));
    assert_eq!(copy.read(at(8), |_| None), Some(0x55aa));
}

#[test]
fn other_addresses_are_always_read() {
    let mut buffer = vec![0u8; PromCopy::BYTES];
    let copy = PromCopy::new(&mut buffer).unwrap();
    for address in [
        0,
        0x2_1c1c,
        at(0) - 4,
        at(u64::from(PROM_BYTES)),
        at(2),
        u64::MAX,
    ] {
        for value in [1, 2] {
            assert_eq!(
                copy.read(address, |a| (a == address).then_some(value)),
                Some(value)
            );
        }
    }
}

#[test]
fn a_buffer_of_another_size_is_refused() {
    assert!(PromCopy::new(&mut vec![0u8; PromCopy::BYTES - 1]).is_none());
    assert!(PromCopy::new(&mut vec![0u8; PromCopy::BYTES + 1]).is_none());
}

#[test]
fn prom_mmio_caches_prom_reads_and_falls_back_when_none() {
    use crate::gpu::MmioAccess;
    use core::cell::Cell;

    struct CountingMmio {
        reads: Cell<u32>,
        fault_once: Cell<bool>,
    }

    impl MmioAccess for CountingMmio {
        fn read32(&self, offset: u32) -> u32 {
            self.reads.set(self.reads.get() + 1);
            if offset == PROM_BASE as u32 + 0x10 && self.fault_once.replace(false) {
                return 0xbadf_1100;
            }
            0xaa00_0000 | (offset & 0xffff)
        }

        fn write32(&mut self, _offset: u32, _value: u32) {}
    }

    let backing = CountingMmio {
        reads: Cell::new(0),
        fault_once: Cell::new(true),
    };
    let mut buffer = vec![0u8; PromCopy::BYTES];
    let mmio = PromMmio::new(&backing, PromCopy::new(&mut buffer));
    // Aligned PROM word is read once and served from cache thereafter.
    assert_eq!(mmio.read32(PROM_BASE as u32 + 0x20), 0xaa00_0020);
    assert_eq!(mmio.read32(PROM_BASE as u32 + 0x20), 0xaa00_0020);
    assert_eq!(backing.reads.get(), 1);
    // PRI fault is returned without caching; next read hits BAR0 and caches the good word.
    assert_eq!(mmio.read32(PROM_BASE as u32 + 0x10), 0xbadf_1100);
    assert_eq!(mmio.read32(PROM_BASE as u32 + 0x10), 0xaa00_0010);
    assert_eq!(mmio.read32(PROM_BASE as u32 + 0x10), 0xaa00_0010);
    assert_eq!(backing.reads.get(), 3);
    // Non-PROM address always passes through.
    assert_eq!(mmio.read32(0), 0xaa00_0000);
    assert_eq!(mmio.read32(0), 0xaa00_0000);
    assert_eq!(backing.reads.get(), 5);

    // Without a cache buffer, PromMmio falls back directly to backing on every read.
    let uncached = PromMmio::new(&backing, None);
    assert_eq!(uncached.read32(PROM_BASE as u32 + 0x20), 0xaa00_0020);
    assert_eq!(uncached.read32(PROM_BASE as u32 + 0x20), 0xaa00_0020);
    assert_eq!(backing.reads.get(), 7);
}
