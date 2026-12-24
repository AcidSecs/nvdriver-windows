//! What the libraries of games hear about the channel of a new context.

/// Goes into the private data of `DxgkDdiCreateContext`, at the places where 621.47 has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelAnswer {
    /// Most entries that one job of the context may have, `[dach]`.
    ///
    /// nvoglv64.dll keeps the entries of its jobs in a ring of 800h places. Without a number here it puts a job of any length into
    /// it, and with one that has more entries than the ring has places it waits for ever: places come back only after the job was
    /// handed over. Quake II RTX has such a job. 621.47 says 8c0h for the graphics queue on an RTX 4060, and 1b00h on an RTX PRO
    /// 4000 Blackwell.
    pub entries: u32,
}

impl ChannelAnswer {
    pub fn write(self, data: &mut [u8]) {
        for (at, value) in [
            // The entries of the jobs stand in memory of the GPU. 621.47 has 0 for copy and video engines, whose jobs bring up to
            // 180h entries in their data. This driver has room for 64 there.
            (0xd80, 1),
            (0xdac, self.entries),
            (0xdb0, u32::MAX),
        ] {
            if let Some(out) = data.get_mut(at..at + 4) {
                out.copy_from_slice(&value.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    fn words(answer: ChannelAnswer, len: usize) -> Vec<(usize, u32)> {
        let mut data = vec![0u8; len];
        answer.write(&mut data);
        (0..len / 4)
            .map(|n| {
                let at = 4 * n;
                (at, u32::from_le_bytes(data[at..at + 4].try_into().unwrap()))
            })
            .filter(|&(_, word)| word != 0)
            .collect()
    }

    /// What 621.47 wrote for the graphics queue of Vulkan on an RTX 4060.
    #[test]
    fn a_context_learns_how_long_its_jobs_may_be() {
        let graphics = ChannelAnswer { entries: 0x8c0 };
        assert_eq!(
            words(graphics, 0xdf5),
            [(0xd80, 1), (0xdac, 0x8c0), (0xdb0, 0xffff_ffff)]
        );
        // Data without the places stays as it is.
        assert_eq!(words(graphics, 0x354), []);
    }
}
