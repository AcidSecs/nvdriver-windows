//! `NV2080_CTRL_CMD_CLK_PMUMON_CLK_DOMAINS_GET_SAMPLES` (`0x2080_1037`): live clock samples taken
//! by the PMU, as used by the Linux open kernel modules (open-gpu-kernel-modules 620.85.02
//! `ctrl2080clk.h`).
//!
//! Parameter layout (`NV2080_CTRL_CLK_PMUMON_CLK_DOMAINS_GET_SAMPLES_PARAMS`):
//!
//! ```text
//! +0x00 super (24 B): tailIndex, sequenceId, headIndex, numSamples, resetCount, retrievalMode
//! +0x18 samples[250], 24 B each:
//!         +0x00 u64 timestamp
//!         +0x08 u32 gpcClkFreqKHz
//!         +0x0c u32 dramClkFreqKHz
//!         +0x10 u32 nvdClkFreqKHz
//!         +0x14 u32 activeGpcClkFreqKHz
//! ```
//!
//! With `retrievalMode` = `LATEST_SAMPLE_ONLY` (1) the firmware returns the newest sample(s); the
//! last valid one is at index `numSamples - 1`. A domain the firmware does not sample reads as
//! `0xffff_ffff`. The DRAM value follows the nvidia-smi convention (14 001 000 kHz is reported by
//! nvidia-smi as 14001 MHz on an RTX 5090).

use super::MAX_CARDS;
use core::sync::atomic::{AtomicU32, Ordering};

/// Size of the fixed sample-buffer header (`super`).
pub const HEADER_SIZE: usize = 24;
/// Size of one sample.
pub const SAMPLE_SIZE: usize = 24;
/// Number of samples in the parameter structure.
pub const SAMPLE_COUNT: usize = 250;
/// Total parameter size: 6024 bytes.
pub const PARAMS_SIZE: usize = HEADER_SIZE + SAMPLE_SIZE * SAMPLE_COUNT;
/// RM control command.
pub const CMD_GET_SAMPLES: u32 = 0x2080_1037;
/// `retrievalMode` value asking for the latest sample only.
pub const RETRIEVAL_MODE_LATEST: u32 = 1;
/// Value of a clock domain the firmware does not sample.
pub const NOT_SAMPLED: u32 = u32::MAX;

const OFF_NUM_SAMPLES: usize = 12;
const OFF_RETRIEVAL_MODE: usize = 20;

/// One PMU clock sample, all frequencies in kHz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClkSample {
    pub timestamp: u64,
    /// Programmed GPC clock.
    pub gpc_khz: u32,
    /// DRAM clock (nvidia-smi convention).
    pub dram_khz: u32,
    /// Video (NVD) clock.
    pub nvd_khz: u32,
    /// Effective GPC clock while the GPU is active.
    pub active_gpc_khz: u32,
}

impl ClkSample {
    /// Converts a frequency to MHz for logging: `None` when the domain is not sampled.
    pub fn mhz(khz: u32) -> Option<u32> {
        (khz != NOT_SAMPLED).then_some(khz / 1000)
    }
}

/// Prepares `params` (at least [`PARAMS_SIZE`] bytes) as a "latest sample only" request.
/// Returns `false` (and leaves `params` untouched) when the buffer is too small.
pub fn init_latest_request(params: &mut [u8]) -> bool {
    if params.len() < PARAMS_SIZE {
        return false;
    }
    params[..PARAMS_SIZE].fill(0);
    params[OFF_RETRIEVAL_MODE..OFF_RETRIEVAL_MODE + 4]
        .copy_from_slice(&RETRIEVAL_MODE_LATEST.to_le_bytes());
    true
}

/// Returns the newest sample from a completed request, or `None` when the buffer is too small or
/// holds no samples.
pub fn latest_sample(params: &[u8]) -> Option<ClkSample> {
    if params.len() < PARAMS_SIZE {
        return None;
    }
    let n = read_u32(params, OFF_NUM_SAMPLES) as usize;
    if n == 0 {
        return None;
    }
    let base = HEADER_SIZE + SAMPLE_SIZE * (n.min(SAMPLE_COUNT) - 1);
    let mut ts = [0u8; 8];
    ts.copy_from_slice(&params[base..base + 8]);
    Some(ClkSample {
        timestamp: u64::from_le_bytes(ts),
        gpc_khz: read_u32(params, base + 0x08),
        dram_khz: read_u32(params, base + 0x0c),
        nvd_khz: read_u32(params, base + 0x10),
        active_gpc_khz: read_u32(params, base + 0x14),
    })
}

/// Graphics, memory and video clock of one card in kHz; 0 = not known.
struct Published([AtomicU32; 3]);

impl Published {
    const fn unknown() -> Self {
        Self([const { AtomicU32::new(0) }; 3])
    }

    fn set(&self, clocks: [u32; 3]) {
        for (to, khz) in self.0.iter().zip(clocks) {
            to.store(khz, Ordering::Relaxed);
        }
    }

    fn get(&self) -> [u32; 3] {
        [0, 1, 2].map(|domain| self.0[domain].load(Ordering::Relaxed))
    }
}

fn of(cards: &'static [Published; MAX_CARDS], card: u8) -> &'static Published {
    &cards[usize::from(card) % MAX_CARDS]
}

/// `NV2080_CTRL_CMD_CLK_GET_INFO_V2` (`0x2080_9004`): the clock of each domain that the request names. Turing answers
/// [`CMD_GET_SAMPLES`] with `NOT_SUPPORTED`, and this one with the clocks that nvidia-smi shows.
///
/// Word +0x04 is the number of entries, which start at +0x08 with 48 bytes each: the domain at +0x04, its clock in kHz
/// at +0x08.
pub const CMD_CLK_INFO: u32 = 0x2080_9004;
/// Parameter size of [`CMD_CLK_INFO`]: room for 32 entries.
pub const CLK_INFO_SIZE: usize = 8 + 32 * CLK_INFO_ENTRY;
const CLK_INFO_ENTRY: usize = 48;
/// GPC, memory and video clock.
const CLK_INFO_DOMAINS: [u32; 3] = [0x1, 0x10, 0x10_0000];

/// Asks for the three domains of [`CLK_INFO_DOMAINS`]. `params` is zeroed.
pub fn clk_info_request(params: &mut [u8]) {
    let mut put = |at: usize, v: u32| params[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(4, CLK_INFO_DOMAINS.len() as u32);
    for (i, domain) in CLK_INFO_DOMAINS.into_iter().enumerate() {
        put(8 + i * CLK_INFO_ENTRY + 4, domain);
    }
}

/// The clocks in a reply to [`clk_info_request`], `None` without a graphics clock. A domain without one reads as not
/// sampled.
pub fn clk_info_sample(params: &[u8]) -> Option<ClkSample> {
    if params.len() < CLK_INFO_SIZE {
        return None;
    }
    let clock = |domain: u32| {
        (8..CLK_INFO_SIZE)
            .step_by(CLK_INFO_ENTRY)
            .take(read_u32(params, 4) as usize)
            .find(|&e| read_u32(params, e + 4) == domain)
            .map(|e| read_u32(params, e + 8))
            .filter(|&khz| khz != 0)
            .unwrap_or(NOT_SAMPLED)
    };
    let [gpc_khz, dram_khz, nvd_khz] = CLK_INFO_DOMAINS.map(clock);
    (gpc_khz != NOT_SAMPLED).then_some(ClkSample {
        timestamp: 0,
        gpc_khz,
        dram_khz,
        nvd_khz,
        active_gpc_khz: NOT_SAMPLED,
    })
}

/// Latest clocks of each card of this driver file, published by the kernel driver (see [`publish`]).
///
/// The clocks reported to NVML / nvidia-smi (`KMTQAITYPE_UMDRIVERPRIVATE` +0xa8) are read from here
/// instead of a fixed rated value.
static LIVE: [Published; MAX_CARDS] = [const { Published::unknown() }; MAX_CARDS];

/// Graphics, memory and video clock in kHz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReportedClocks {
    pub gr_khz: u32,
    pub mem_khz: u32,
    pub video_khz: u32,
}

/// Stores `s` as the latest live clocks of card `card`. A domain the firmware does not sample (or reports
/// as 0) is cleared, so readers fall back to their rated value for it.
pub fn publish(card: u8, s: &ClkSample) {
    let v = |khz: u32| if khz == NOT_SAMPLED { 0 } else { khz };
    of(&LIVE, card).set([v(s.gpc_khz), v(s.dram_khz), v(s.nvd_khz)]);
}

/// Returns the clocks to report: the live value per domain when one has been published,
/// otherwise the caller's `rated` value.
pub fn reported(card: u8, rated: ReportedClocks) -> ReportedClocks {
    let [gr, mem, video] = of(&LIVE, card).get();
    let pick = |live, rated| if live == 0 { rated } else { live };
    ReportedClocks {
        gr_khz: pick(gr, rated.gr_khz),
        mem_khz: pick(mem, rated.mem_khz),
        video_khz: pick(video, rated.video_khz),
    }
}

/// `NV2080_CTRL_CMD_PERF_PSTATES_GET_INFO` (`0x2080_a0a7`): the clock range of every P-state.
///
/// Reply as read on an RTX 3060 (GA106, GSP-RM 620.85.02): entries from +0x0c, 0x228 bytes each, with the
/// P-state bit at +0x04 (`1` = P0) and one 0x1c byte record per clock domain from +0x14: type, then min, max and
/// nominal in kHz, each without and with the board's clock offset. The domains come in the order of
/// `0x2080_9019`: graphics is 0, memory 2, video 5.
pub const CMD_PSTATES_GET_INFO: u32 = 0x2080_a0a7;
/// Parameter size of [`CMD_PSTATES_GET_INFO`].
pub const PSTATES_INFO_SIZE: usize = 0x450c;

/// Highest clocks of P0 in a [`CMD_PSTATES_GET_INFO`] reply (GA10x domain order), `None` when the reply has no
/// P0 entry or no believable value in it.
pub fn pstates_max_clocks(params: &[u8]) -> Option<ReportedClocks> {
    const FIRST: usize = 0x0c;
    const STRIDE: usize = 0x228;
    if params.len() < PSTATES_INFO_SIZE {
        return None;
    }
    let p0 = (FIRST..=PSTATES_INFO_SIZE - STRIDE)
        .step_by(STRIDE)
        .find(|&e| read_u32(params, e) != 0 && read_u32(params, e + 4) == 1)?;
    let max = |domain: usize| read_u32(params, p0 + 0x14 + domain * 0x1c + 0x10);
    let c = ReportedClocks {
        gr_khz: max(0),
        mem_khz: max(2),
        video_khz: max(5),
    };
    let ok = |khz: u32| (100_000..=40_000_000).contains(&khz);
    (ok(c.gr_khz) && ok(c.mem_khz) && ok(c.video_khz)).then_some(c)
}

static HIGHEST: [Published; MAX_CARDS] = [const { Published::unknown() }; MAX_CARDS];

/// Stores the highest clocks of card `card` (see [`reported_max`]).
pub fn publish_max(card: u8, c: ReportedClocks) {
    of(&HIGHEST, card).set([c.gr_khz, c.mem_khz, c.video_khz]);
}

/// The highest clocks published with [`publish_max`], 0 when not known.
pub fn reported_max(card: u8) -> ReportedClocks {
    let [gr_khz, mem_khz, video_khz] = of(&HIGHEST, card).get();
    ReportedClocks {
        gr_khz,
        mem_khz,
        video_khz,
    }
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    let mut v = [0u8; 4];
    v.copy_from_slice(&b[off..off + 4]);
    u32::from_le_bytes(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(b: &mut [u8], off: usize, v: u32) {
        b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_sample(b: &mut [u8], idx: usize, s: ClkSample) {
        let base = HEADER_SIZE + SAMPLE_SIZE * idx;
        b[base..base + 8].copy_from_slice(&s.timestamp.to_le_bytes());
        put_u32(b, base + 0x08, s.gpc_khz);
        put_u32(b, base + 0x0c, s.dram_khz);
        put_u32(b, base + 0x10, s.nvd_khz);
        put_u32(b, base + 0x14, s.active_gpc_khz);
    }

    #[test]
    fn layout_matches_open_kernel_modules() {
        assert_eq!(PARAMS_SIZE, 6024);
    }

    #[test]
    fn init_sets_latest_mode_and_clears_buffer() {
        let mut b = [0xaau8; PARAMS_SIZE];
        assert!(init_latest_request(&mut b));
        assert_eq!(read_u32(&b, OFF_RETRIEVAL_MODE), RETRIEVAL_MODE_LATEST);
        assert_eq!(read_u32(&b, OFF_NUM_SAMPLES), 0);
        assert!(b[HEADER_SIZE..].iter().all(|&x| x == 0));

        let mut short = [0xaau8; PARAMS_SIZE - 1];
        assert!(!init_latest_request(&mut short));
        assert!(short.iter().all(|&x| x == 0xaa));
    }

    #[test]
    fn returns_the_newest_sample() {
        let mut b = [0u8; PARAMS_SIZE];
        let old = ClkSample {
            timestamp: 1,
            gpc_khz: 2_407_000,
            dram_khz: 14_001_000,
            nvd_khz: 2_085_000,
            active_gpc_khz: 2_970_000,
        };
        let new = ClkSample {
            timestamp: 2,
            gpc_khz: 2_940_000,
            dram_khz: 13_801_000,
            nvd_khz: 2_377_000,
            active_gpc_khz: 2_970_000,
        };
        put_sample(&mut b, 0, old);
        put_sample(&mut b, 1, new);
        put_u32(&mut b, OFF_NUM_SAMPLES, 2);
        assert_eq!(latest_sample(&b), Some(new));
    }

    #[test]
    fn clamps_an_out_of_range_sample_count() {
        let mut b = [0u8; PARAMS_SIZE];
        let last = ClkSample {
            timestamp: 9,
            gpc_khz: 1,
            dram_khz: 2,
            nvd_khz: 3,
            active_gpc_khz: 4,
        };
        put_sample(&mut b, SAMPLE_COUNT - 1, last);
        put_u32(&mut b, OFF_NUM_SAMPLES, 10_000);
        assert_eq!(latest_sample(&b), Some(last));
    }

    #[test]
    fn rejects_empty_or_short_buffers() {
        let b = [0u8; PARAMS_SIZE];
        assert_eq!(latest_sample(&b), None);
        let mut short = [0u8; PARAMS_SIZE - 1];
        put_u32(&mut short, OFF_NUM_SAMPLES, 1);
        assert_eq!(latest_sample(&short), None);
    }

    #[test]
    fn clock_info_names_three_domains_and_reads_them_back() {
        let mut b = [0u8; CLK_INFO_SIZE];
        clk_info_request(&mut b);
        assert_eq!(CLK_INFO_SIZE, 1544);
        assert_eq!(
            [4, 0x0c, 0x3c, 0x6c].map(|at| read_u32(&b, at)),
            [3, 0x1, 0x10, 0x10_0000]
        );
        // No clock at all: no sample.
        assert_eq!(clk_info_sample(&b), None);
        put_u32(&mut b, 0x10, 1_935_000);
        put_u32(&mut b, 0x40, 7_000_000);
        let mut want = ClkSample {
            timestamp: 0,
            gpc_khz: 1_935_000,
            dram_khz: 7_000_000,
            nvd_khz: NOT_SAMPLED,
            active_gpc_khz: NOT_SAMPLED,
        };
        assert_eq!(clk_info_sample(&b), Some(want));
        put_u32(&mut b, 0x70, 1_785_000);
        want.nvd_khz = 1_785_000;
        assert_eq!(clk_info_sample(&b), Some(want));
        // A count beyond the table, and a short reply.
        put_u32(&mut b, 4, u32::MAX);
        assert_eq!(clk_info_sample(&b), Some(want));
        assert_eq!(clk_info_sample(&b[..CLK_INFO_SIZE - 1]), None);
    }

    #[test]
    fn unsampled_domains_have_no_mhz_value() {
        assert_eq!(ClkSample::mhz(NOT_SAMPLED), None);
        assert_eq!(ClkSample::mhz(13_801_000), Some(13_801));
    }

    fn put_pstate(b: &mut [u8], index: usize, pstate: u32, max: [u32; 3]) {
        let e = 0x0c + index * 0x228;
        put_u32(b, e, 4);
        put_u32(b, e + 4, pstate);
        for (domain, khz) in [0usize, 2, 5].into_iter().zip(max) {
            put_u32(b, e + 0x14 + domain * 0x1c + 0x10, khz);
        }
    }

    #[test]
    fn max_clocks_come_from_the_p0_entry() {
        let mut b = [0u8; PSTATES_INFO_SIZE];
        // Values of an RTX 3060: P8, P2 and P0.
        put_pstate(&mut b, 0, 0x100, [420_000, 405_000, 555_000]);
        put_pstate(&mut b, 4, 0x4, [2_130_000, 7_301_000, 1_950_000]);
        assert_eq!(pstates_max_clocks(&b), None);
        put_pstate(&mut b, 6, 0x1, [2_130_000, 7_501_000, 1_950_000]);
        assert_eq!(
            pstates_max_clocks(&b),
            Some(ReportedClocks {
                gr_khz: 2_130_000,
                mem_khz: 7_501_000,
                video_khz: 1_950_000,
            })
        );
        assert_eq!(pstates_max_clocks(&b[..PSTATES_INFO_SIZE - 1]), None);
    }

    // The only test that touches the global live clocks, so parallel tests do not race on them
    // (it expects nothing to have been published before it runs).
    #[test]
    fn live_clocks_override_rated_values_per_domain() {
        let rated = ReportedClocks {
            gr_khz: 2_407_000,
            mem_khz: 14_001_000,
            video_khz: 1_950_000,
        };
        // Not the cards that other tests ask about.
        let (card, next) = (2, 3);
        assert_eq!(reported(card, rated), rated);
        let sample = ClkSample {
            timestamp: 1,
            gpc_khz: 2_940_000,
            dram_khz: 13_801_000,
            nvd_khz: NOT_SAMPLED,
            active_gpc_khz: 2_970_000,
        };
        publish(card, &sample);
        assert_eq!(
            reported(card, rated),
            ReportedClocks {
                gr_khz: 2_940_000,
                mem_khz: 13_801_000,
                video_khz: 1_950_000,
            }
        );
        // Another card of the same driver file keeps its own.
        assert_eq!(reported(next, rated), rated);
        publish_max(next, rated);
        assert_eq!(reported_max(next), rated);
        assert_eq!(reported_max(card), ReportedClocks::default());
    }
}
