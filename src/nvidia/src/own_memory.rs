//! The video memory that the driver keeps for itself, in parts of 64 KiB: the buffers of the graphics engine, and the images
//! of the contexts that find room. The images of the others are in system memory.

/// The big page of the graphics engine.
const PART: u64 = 64 << 10;
const WORDS: usize = 96;
/// So much it can hand out.
pub const MOST_BYTES: u64 = (WORDS as u64 * 64) * PART;

/// Zero-valid: there is none.
pub struct OwnMemory {
    start: u64,
    parts: usize,
    used: [u64; WORDS],
}

impl OwnMemory {
    /// All between `start` and `end` is free. Nobody uses it yet.
    pub fn set(&mut self, start: u64, end: u64) {
        self.start = start.next_multiple_of(PART);
        let bytes = end.saturating_sub(self.start).min(MOST_BYTES);
        self.parts = (bytes / PART) as usize;
        self.used.fill(0);
    }

    fn is_used(&self, part: usize) -> bool {
        self.used[part / 64] >> (part % 64) & 1 != 0
    }

    /// The first free place of `bytes` with this alignment.
    pub fn take(&mut self, bytes: u64, alignment: u64) -> Option<u64> {
        let need = usize::try_from(bytes.div_ceil(PART)).ok()?;
        if need == 0 || !alignment.is_power_of_two() {
            return None;
        }
        let (mut first, mut run) = (0, 0);
        for part in 0..self.parts {
            let address = self.start + part as u64 * PART;
            if self.is_used(part) || run == 0 && address & (alignment - 1) != 0 {
                run = 0;
                continue;
            }
            if run == 0 {
                first = part;
            }
            run += 1;
            if run == need {
                self.mark(first, need, true);
                return Some(self.start + first as u64 * PART);
            }
        }
        None
    }

    /// `take` has given `address` for `bytes`, and the card no longer uses it.
    pub fn give_back(&mut self, address: u64, bytes: u64) {
        let first = (address - self.start) / PART;
        self.mark(first as usize, bytes.div_ceil(PART) as usize, false);
    }

    fn mark(&mut self, first: usize, parts: usize, used: bool) {
        for part in first..(first + parts).min(self.parts) {
            let bit = 1 << (part % 64);
            if used {
                self.used[part / 64] |= bit;
            } else {
                self.used[part / 64] &= !bit;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: OwnMemory = OwnMemory {
        start: 0,
        parts: 0,
        used: [0; WORDS],
    };

    #[test]
    fn places_do_not_overlap_and_come_back() {
        let mut own = EMPTY;
        assert_eq!(own.take(1, 1), None);
        // The start is rounded up, a rest at the end that is no whole part is left alone.
        own.set(0x5_0000_1000, 0x5_0040_ffff);
        let main = own.take(0x35_9000, PART).unwrap();
        assert_eq!(main, 0x5_0001_0000);
        let next = own.take(0xf000, PART).unwrap();
        assert_eq!(next, main + 0x36_0000);
        assert_eq!(own.take(0x8_0001, PART), None);
        let last = own.take(0x8_0000, PART).unwrap();
        assert_eq!(last + 0x8_0000, 0x5_0040_0000);
        assert_eq!(own.take(1, 1), None);
        own.give_back(next, 0xf000);
        assert_eq!(own.take(1, 1), Some(next));
        own.give_back(main, 0x35_9000);
        // 2 MiB on 2 MiB: only one place is left for it.
        assert_eq!(own.take(0x10_0000, 0x20_0000), Some(0x5_0020_0000));
        assert_eq!(own.take(0x10_0000, 0x20_0000), None);
        assert_eq!(own.take(0x1f_0000, PART), Some(main));
        assert_eq!(own.take(0, PART), None);
    }

    #[test]
    fn all_of_the_largest_one_can_be_used() {
        let mut own = EMPTY;
        own.set(PART, 2 * MOST_BYTES);
        let places = core::iter::from_fn(|| own.take(4 << 20, PART)).count();
        assert_eq!(places as u64, MOST_BYTES / (4 << 20));
        own.set(PART, 0);
        assert_eq!(own.take(1, PART), None);
    }
}
