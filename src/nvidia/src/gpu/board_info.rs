//! What the board says about itself, for Windows and the programs that watch the card: the version of its BIOS, the highest
//! clocks, the power limit, and how much power it takes and how fast its fan turns right now.
//!
//! The layouts are those of the GA10x branch (RTX 3060, GSP-RM 620.85.02), compared with the answers of 621.47 on an RTX PRO
//! 4000 Blackwell.

/// Live board power. Request: +0x14 = 1. Reply: total board power in mW at +0x3c.
pub const CMD_POWER_STATUS: u32 = 0x2080_a637;
pub const POWER_STATUS_SIZE: usize = 0x1_7718;
/// Board power limit. Request: +0x00 = 1. Reply: limit in mW at +0x04.
pub const CMD_POWER_LIMIT: u32 = 0x2080_a61f;
pub const POWER_LIMIT_SIZE: usize = 8;
/// Fan status. Request: fan mask at +0x04. Reply: speed of the first fan in RPM at +0x14.
pub const CMD_FAN_STATUS: u32 = 0x2080_852f;
pub const FAN_STATUS_SIZE: usize = 0x34c;

/// Fan properties. Request: zero. Reply: highest speed of the first fan in RPM at +0x38.
pub const CMD_FAN_INFO: u32 = 0x2080_852e;
pub const FAN_INFO_SIZE: usize = 0x598;

/// Fills a zeroed [`CMD_POWER_STATUS`] request.
pub fn power_status_request(p: &mut [u8]) {
    p[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
}

/// Board power in mW, `None` when the value is not believable.
pub fn power_mw(reply: &[u8]) -> Option<u32> {
    rd32(reply, 0x3c).filter(|mw| (1..=2_000_000).contains(mw))
}

/// Power limit in mW, `None` when the value is not believable.
pub fn power_limit_mw(reply: &[u8]) -> Option<u32> {
    rd32(reply, 0x04).filter(|mw| (1_000..=2_000_000).contains(mw))
}

/// Fills a zeroed [`CMD_FAN_STATUS`] request for the first fan.
pub fn fan_status_request(p: &mut [u8]) {
    p[0x04..0x08].copy_from_slice(&1u32.to_le_bytes());
}

/// Speed of the first fan in RPM (0 = stopped), `None` when the value is not believable.
pub fn fan_rpm(reply: &[u8]) -> Option<u32> {
    rd32(reply, 0x14).filter(|&rpm| rpm <= 20_000)
}

/// Highest speed of the first fan in RPM, `None` when the value is not believable.
pub fn fan_max_rpm(reply: &[u8]) -> Option<u32> {
    rd32(reply, 0x38).filter(|rpm| (1..=20_000).contains(rpm))
}

/// Power as the tenths of a percent of `limit_mw` that `DXGK_ADAPTER_PERFDATA` wants, 0 without a limit.
pub fn power_permille(mw: u32, limit_mw: u32) -> u32 {
    if limit_mw == 0 {
        return 0;
    }
    (u64::from(mw) * 1000 / u64::from(limit_mw)) as u32
}

/// `NV2080_CTRL_CMD_BIOS_GET_INFO_V2`: the number of entries, then pairs of index and value.
pub const CMD_BIOS_INFO: u32 = 0x2080_0810;
pub const BIOS_INFO_SIZE: usize = 0x7c;

/// Fills a zeroed [`CMD_BIOS_INFO`] request: the revision (0) and that of the board maker (1).
pub fn bios_request(p: &mut [u8]) {
    p[0..4].copy_from_slice(&2u32.to_le_bytes());
    p[0x0c..0x10].copy_from_slice(&1u32.to_le_bytes());
}

/// The version, five bytes with the most significant first.
pub fn bios_version(reply: &[u8]) -> Option<[u8; 5]> {
    let revision = rd32(reply, 0x08).filter(|v| !matches!(*v, 0 | u32::MAX))?;
    let [a, b, c, d] = revision.to_be_bytes();
    Some([a, b, c, d, rd32(reply, 0x10)? as u8])
}

/// Writes a version the way the stock driver tells it to Windows and nvidia-smi shows it, `98.03.9a.00.04`.
pub fn format_bios(v: [u8; 5]) -> [u8; 14] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [b'.'; 14];
    for (i, b) in v.into_iter().enumerate() {
        out[i * 3] = HEX[usize::from(b >> 4)];
        out[i * 3 + 1] = HEX[usize::from(b & 0xf)];
    }
    out
}

/// `NV2080_CTRL_CMD_PERF_PSTATES_GET_INFO`: the clock range of every P-state. Entries from +0ch, 228h bytes each, with the
/// bit of the P-state at +04h (1 is P0) and one record of 1ch bytes per clock domain from +14h. Its highest kHz is at +10h.
pub const CMD_PSTATES: u32 = 0x2080_a0a7;
pub const PSTATES_SIZE: usize = 0x450c;

/// The highest graphics, memory and video clock of P0 in kHz.
pub fn max_clocks(reply: &[u8]) -> Option<[u32; 3]> {
    const FIRST: usize = 0x0c;
    const STRIDE: usize = 0x228;
    const DOMAINS: [usize; 3] = [0, 2, 5];
    let p0 = (FIRST..reply.len().checked_sub(STRIDE)?)
        .step_by(STRIDE)
        .find(|&e| rd32(reply, e) != Some(0) && rd32(reply, e + 4) == Some(1))?;
    let clocks = DOMAINS.map(|d| rd32(reply, p0 + 0x14 + d * 0x1c + 0x10).unwrap_or(0));
    clocks
        .iter()
        .all(|khz| (100_000..=40_000_000).contains(khz))
        .then_some(clocks)
}

fn rd32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec;

    fn put(b: &mut [u8], off: usize, v: u32) {
        b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn the_version_of_an_rtx_pro_4000() {
        let mut p = [0u8; BIOS_INFO_SIZE];
        bios_request(&mut p);
        assert_eq!(
            p[..0x14],
            [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(bios_version(&p), None);
        put(&mut p, 8, 0x9803_9a00);
        put(&mut p, 0x10, 4);
        assert_eq!(&format_bios(bios_version(&p).unwrap()), b"98.03.9a.00.04");
    }

    #[test]
    fn the_highest_clocks_are_those_of_p0() {
        let mut p = vec![0u8; PSTATES_SIZE];
        assert_eq!(max_clocks(&p), None);
        for (entry, state, khz) in [(0, 0x100, 885_000), (1, 1, 3_090_000)] {
            let at = 0x0c + entry * 0x228;
            put(&mut p, at, 0x80);
            put(&mut p, at + 4, state);
            for d in 0..6 {
                put(
                    &mut p,
                    at + 0x14 + d * 0x1c + 0x10,
                    if d == 2 { 14_001_000 } else { khz },
                );
            }
        }
        assert_eq!(max_clocks(&p), Some([3_090_000, 14_001_000, 3_090_000]));
    }

    #[test]
    fn power_and_fan_values_are_checked() {
        let mut b = [0u8; 0x40];
        put(&mut b, 0x3c, 37_684);
        assert_eq!(power_mw(&b), Some(37_684));
        assert_eq!(power_permille(37_684, 145_000), 259);
        assert_eq!(power_permille(37_684, 0), 0);
        assert_eq!(power_mw(&[0u8; 0x40]), None);
        assert_eq!(
            power_limit_mw(&[1, 0, 0, 0, 0x68, 0x36, 2, 0]),
            Some(145_000)
        );
        put(&mut b, 0x14, 1500);
        assert_eq!(fan_rpm(&b), Some(1500));
        put(&mut b, 0x14, u32::MAX);
        assert_eq!(fan_rpm(&b), None);
    }
}
