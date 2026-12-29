//! A larger ring for a hardware queue that runs already.
//!
//! When its ring stays full, the user mode driver allocates another one, names the queue for it in the private data and reads back
//! a token. Its last job in the old ring calls a method of the software class with that token. GSP-RM then gives the channel the new
//! ring and a new USERD, as it was told before ([`Update`]). The next job names the token and the new ring.

use crate::allocation::{Private, PRIVATE_BYTES};

/// `NV5080_CTRL_CMD_DEFERRED_API_INTERNAL`: what GSP-RM does when the method comes.
pub const CTRL_DEFER: u32 = 0x5080_0104;
/// `NV5080_CTRL_CMD_REMOVE_API`, with the token as its only parameter.
pub const CTRL_REMOVE: u32 = 0x5080_0102;
/// `NV2080_CTRL_CMD_FIFO_UPDATE_CHANNEL_INFO`.
const UPDATE_CHANNEL_INFO: u32 = 0x2080_1116;

/// What the private data of an allocation say when it is such a ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingRequest {
    /// The queue as its [`super::hw_queue::QueueAnswer`] names it.
    pub queue: u64,
    pub entries: u32,
}

impl RingRequest {
    /// Bit 40 of the flags (`1418e2f1d`).
    const IS_RING: u64 = 1 << 40;
    const WIDE: u64 = 1 << 50;
    /// One number for each card that works on the program together with others. Here it is always one.
    const QUEUE: usize = 0x1ea;
    const TOKEN: usize = 0x22a;
    const _FITS: () = assert!(Self::TOKEN + 4 <= PRIVATE_BYTES);

    pub fn read(p: &Private) -> Option<Self> {
        let long = |at: usize| {
            let (bytes, _) = p[at..].split_first_chunk().unwrap();
            u64::from_le_bytes(*bytes)
        };
        let flags = long(0x10);
        if flags & Self::IS_RING == 0 {
            return None;
        }
        let bytes = if flags & Self::WIDE != 0 {
            long(0x116)
        } else {
            long(0x112) & 0xffff_ffff
        };
        let entries = u32::try_from(bytes / 8).ok()?;
        let queue = long(Self::QUEUE);
        (queue != 0 && bytes.trailing_zeros() >= 12 && entries.is_power_of_two())
            .then_some(Self { queue, entries })
    }

    /// The token is what the user mode driver looks for. 0: it gives up its device.
    pub fn answer(p: &mut Private, token: u32) {
        p[Self::TOKEN..Self::TOKEN + 4].copy_from_slice(&token.to_le_bytes());
    }
}

/// What GSP-RM changes about a channel when the method with `token` comes. It does so once (`140e25739`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update {
    pub token: u32,
    pub client: u32,
    pub channel: u32,
    /// The memory object of the new USERD, which begins at its first byte.
    pub userd: u32,
    pub entries: u32,
    pub ring: u64,
}

impl Update {
    pub const BYTES: usize = 0x248;

    /// The parameters of [`CTRL_DEFER`]. `out` is zeroed.
    pub fn write(&self, out: &mut [u8; Self::BYTES]) {
        for (at, value) in [
            (0x00, self.token),
            (0x04, UPDATE_CHANNEL_INFO),
            (0x18, self.client),
            (0x1c, self.channel),
            (0x20, self.userd),
            (0x24, self.entries),
            (0x28, self.ring as u32),
            (0x2c, (self.ring >> 32) as u32),
        ] {
            out[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private(flags: u64, bytes: u32) -> Private {
        let mut p = [0; PRIVATE_BYTES];
        p[0x10..0x18].copy_from_slice(&flags.to_le_bytes());
        p[0x112..0x116].copy_from_slice(&bytes.to_le_bytes());
        p[0x1ea..0x1f2].copy_from_slice(&0x71u64.to_le_bytes());
        p
    }

    #[test]
    fn only_an_allocation_with_the_flag_is_a_ring() {
        let ring = RingRequest {
            queue: 0x71,
            entries: 0x1_0000,
        };
        assert_eq!(RingRequest::read(&private(1 << 40, 0x8_0000)), Some(ring));
        assert_eq!(RingRequest::read(&private(0, 0x8_0000)), None);
        for bytes in [0, 8, 0x8_0008, 0x3000] {
            assert_eq!(RingRequest::read(&private(1 << 40, bytes)), None);
        }
        let mut wide = private(1 << 40 | 1 << 50, 0);
        wide[0x116..0x11e].copy_from_slice(&0x8_0000u64.to_le_bytes());
        assert_eq!(RingRequest::read(&wide), Some(ring));
        wide[0x1ea] = 0;
        assert_eq!(RingRequest::read(&wide), None);
    }

    #[test]
    fn the_token_has_its_place() {
        let mut p = private(1 << 40, 0x8_0000);
        RingRequest::answer(&mut p, 0x7700_0012);
        assert_eq!(p[0x22a..0x22e], [0x12, 0, 0, 0x77]);
    }

    #[test]
    fn the_update_names_the_ring_and_its_userd() {
        let mut out = [0; Update::BYTES];
        Update {
            token: 1,
            client: 2,
            channel: 3,
            userd: 4,
            entries: 0x1_0000,
            ring: 0x12_3456_7000,
        }
        .write(&mut out);
        let word = |i: usize| u32::from_le_bytes(out.as_chunks::<4>().0[i]);
        assert_eq!([0, 1, 2, 3, 4, 5].map(word), [1, 0x2080_1116, 0, 0, 0, 0]);
        assert_eq!(
            [6, 7, 8, 9, 10, 11].map(word),
            [2, 3, 4, 0x1_0000, 0x3456_7000, 0x12]
        );
        assert!((12..Update::BYTES / 4).all(|i| word(i) == 0));
    }
}
