//! How busy a card is. Its PMU takes a sample of the engines every 200 ms, and GSP-RM keeps the last 72
//! (`NV2080_CTRL_CMD_PERF_GET_GPUMON_PERFMON_UTIL_SAMPLES_V2`, `ctrl2080perf.h`).

/// The control.
pub const SAMPLES: u32 = 0x2080_2096;
const COUNT: usize = 72;
/// `NV2080_CTRL_PERF_GPUMON_ENGINE_UTIL_SAMPLE`: hundredths of a percent, then the program that used the engine.
const ENGINE: usize = 0x80;
/// `NV2080_CTRL_PERF_GPUMON_PERFMON_UTIL_SAMPLE`: the time in ns, then memory, graphics, encoder, decoder, JPEG and optical flow.
const SAMPLE: usize = 8 + 6 * ENGINE;
/// `type`, `bufSize`, `count` and `tracker`.
const HEADER: usize = 0x10;
/// Length of the parameters.
pub const BYTES: usize = HEADER + COUNT * SAMPLE;
/// Time between two samples in us.
pub const PERIOD_US: u32 = 200_000;

/// In percent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Load {
    pub graphics: u32,
    pub memory: u32,
    /// The encoder or the decoder, whichever has more to do.
    pub video: u32,
}

/// Fills in the question, for parameters of [`BYTES`] zeros.
pub fn question(params: &mut [u8]) {
    const PERFMON_UTIL: u32 = 2;
    let words = [PERFMON_UTIL, (COUNT * SAMPLE) as u32, COUNT as u32];
    for (at, word) in params.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        *at = word.to_le_bytes();
    }
}

/// The newest sample. `None`: there is none yet.
pub fn newest(params: &[u8]) -> Option<Load> {
    fn time(sample: &[u8; SAMPLE]) -> u64 {
        sample
            .first_chunk()
            .map_or(0, |time| u64::from_le_bytes(*time))
    }
    let samples = params.get(HEADER..BYTES)?.as_chunks::<SAMPLE>().0;
    let sample = samples.iter().max_by_key(|sample| time(sample))?;
    if time(sample) == 0 {
        return None;
    }
    let percent = |engine: usize| {
        let used = sample[8 + engine * ENGINE..].first_chunk();
        used.map_or(0, |used| u32::from_le_bytes(*used).saturating_add(50) / 100)
    };
    Some(Load {
        graphics: percent(1),
        memory: percent(0),
        video: percent(2).max(percent(3)),
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    #[test]
    fn the_question_has_the_form_of_nvapi() {
        let mut params = vec![0u8; BYTES];
        question(&mut params);
        assert_eq!(BYTES, 0xda50);
        assert_eq!(
            params[..HEADER],
            *b"\x02\0\0\0\x40\xda\0\0\x48\0\0\0\0\0\0\0"
        );
        assert!(params[HEADER..].iter().all(|b| *b == 0));
    }

    /// Two samples of an RTX 4060 at work, the newer one before the older one in the ring.
    #[test]
    fn the_newest_sample_counts() {
        let mut params = vec![0u8; BYTES];
        assert_eq!(newest(&params), None);
        let mut put = |i: usize, time: u64, used: [u32; 6]| {
            let sample = &mut params[HEADER + i * SAMPLE..][..SAMPLE];
            sample[..8].copy_from_slice(&time.to_le_bytes());
            for (engine, used) in used.iter().enumerate() {
                sample[8 + engine * ENGINE..][..4].copy_from_slice(&used.to_le_bytes());
            }
        };
        put(71, 1_798_063_463_332_586_688, [9_783, 9_913, 0, 0, 0, 0]);
        put(
            0,
            1_798_063_463_532_660_736,
            [5_980, 8_025, 1_249, 4_950, 0, 0],
        );
        let load = Load {
            graphics: 80,
            memory: 60,
            video: 50,
        };
        assert_eq!(newest(&params), Some(load));
        assert_eq!(newest(&params[..BYTES - 1]), None);
    }
}
