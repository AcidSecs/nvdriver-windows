//! One question to GSP-RM takes all channels of a context off the card (`NV2080_CTRL_CMD_FIFO_DISABLE_CHANNELS`), or lets
//! them go on where they were. A context of CUDA has 8 to 11 channels, and a question for each of them took most of the time
//! that its end needs.

pub const CONTROL: u32 = 0x2080_110b;
/// Channels in one question.
const MOST: usize = 64;
const CLIENTS: usize = 0x18;
const CHANNELS: usize = CLIENTS + 4 * MOST;
pub const BYTES: usize = CHANNELS + 4 * MOST;

/// Writes the question for `channels` of `client`, without those that are 0. When GSP-RM has answered, none of them runs any
/// more, or with `run` all of them do. `None`: there is no channel, or there are too many.
pub fn write(
    client: u32,
    channels: impl Iterator<Item = u32>,
    run: bool,
    out: &mut [u8; BYTES],
) -> Option<()> {
    out.fill(0);
    let mut n = 0;
    for channel in channels.filter(|&channel| channel != 0) {
        let at = 4 * n;
        out.get_mut(CHANNELS + at..CHANNELS + at + 4)?
            .copy_from_slice(&channel.to_le_bytes());
        out[CLIENTS + at..CLIENTS + at + 4].copy_from_slice(&client.to_le_bytes());
        n += 1;
    }
    // bDisable; bOnlyDisableScheduling and bRewindGpPut stay 0.
    out[0] = u8::from(!run);
    out[4..8].copy_from_slice(&(n as u32).to_le_bytes());
    (n != 0).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_channels_of_a_context_are_in_one_question() {
        let mut out = [0xffu8; BYTES];
        assert_eq!(BYTES, 0x218);
        let word = |out: &[u8], at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!(
            write(0xc1, [0x71, 0, 0x73].into_iter(), false, &mut out),
            Some(())
        );
        assert_eq!((word(&out, 0), word(&out, 4)), (1, 2));
        assert_eq!(
            (word(&out, 8), word(&out, 0x10), word(&out, 0x14)),
            (0, 0, 0)
        );
        assert_eq!(
            (word(&out, 0x18), word(&out, 0x1c), word(&out, 0x20)),
            (0xc1, 0xc1, 0)
        );
        assert_eq!(
            (word(&out, 0x118), word(&out, 0x11c), word(&out, 0x120)),
            (0x71, 0x73, 0)
        );
        assert_eq!(write(0xc1, [0, 0].into_iter(), false, &mut out), None);
        assert_eq!(write(0xc1, 1..65, true, &mut out), Some(()));
        assert_eq!((word(&out, 0), word(&out, BYTES - 4)), (0, 64));
        assert_eq!(write(0xc1, 1..66, true, &mut out), None);
    }
}
