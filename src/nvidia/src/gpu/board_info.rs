//! Facts about the board that the kernel driver reads once and reports to Windows and NVML: the VBIOS version
//! and the power limit, plus the decoders for the live power and fan speed.
//!
//! The RM control layouts are as read on an RTX 3060 (GA106, GSP-RM 620.85.02), checked against what nvidia-smi
//! shows on the same board.

use super::MAX_CARDS;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Live board power. Request: +0x14 = 1. Reply: total board power in mW at +0x3c.
pub const CMD_POWER_STATUS: u32 = 0x2080_a637;
pub const POWER_STATUS_SIZE: usize = 0x1_7718;
/// Board power limit. Request: +0x00 = 1. Reply: limit in mW at +0x04.
pub const CMD_POWER_LIMIT: u32 = 0x2080_a61f;
pub const POWER_LIMIT_SIZE: usize = 8;
/// Fan status. Request: fan mask at +0x04. Reply: speed of the first fan in RPM at +0x14.
pub const CMD_FAN_STATUS: u32 = 0x2080_852f;
pub const FAN_STATUS_SIZE: usize = 0x34c;

/// Fan settings. Request: fan mask at +0x0c. Reply: lowest and highest speed of the first fan in RPM at +0x1c and +0x20.
pub const CMD_FAN_INFO: u32 = 0x2080_8530;
pub const FAN_INFO_SIZE: usize = 0x3d4;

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

/// Fills a zeroed [`CMD_FAN_INFO`] request for the first fan.
pub fn fan_info_request(p: &mut [u8]) {
    p[0x0c..0x10].copy_from_slice(&1u32.to_le_bytes());
}

/// Highest speed of the first fan in RPM, `None` when the value is not believable.
pub fn fan_max_rpm(reply: &[u8]) -> Option<u32> {
    rd32(reply, 0x20).filter(|rpm| (1..=20_000).contains(rpm))
}

/// Power as the tenths of a percent of `limit_mw` that `DXGK_ADAPTER_PERFDATA` wants, 0 without a limit.
pub fn power_permille(mw: u32, limit_mw: u32) -> u32 {
    if limit_mw == 0 {
        return 0;
    }
    (u64::from(mw) * 1000 / u64::from(limit_mw)) as u32
}

/// The VBIOS version (five bytes, most significant first) from the `BIOSDATA` (`'B'`) token of the BIT table
/// in `rom`, a PCI ROM image. The token's data is the version as a little-endian u32, then the OEM byte.
pub fn vbios_version(rom: &[u8]) -> Option<[u8; 5]> {
    let bit = rom.windows(6).position(|w| w == b"\xff\xb8BIT\0")?;
    let at = |off: usize| rom.get(off).copied().map(usize::from);
    let (header, size, count) = (at(bit + 8)?, at(bit + 9)?, at(bit + 10)?);
    for i in 0..count {
        let t = bit + header + i * size;
        if at(t)? != usize::from(b'B') {
            continue;
        }
        let data = if size >= 8 {
            rd32(rom, t + 4)? as usize
        } else {
            at(t + 4)? | at(t + 5)? << 8
        };
        let v = rd32(rom, data)?;
        if v == 0 || v == u32::MAX {
            return None;
        }
        let b = v.to_be_bytes();
        return Some([b[0], b[1], b[2], b[3], *rom.get(data + 4)?]);
    }
    None
}

/// Writes a version the way the stock driver tells it to Windows and nvidia-smi shows it, `94.06.14.00.5f`.
pub fn format_vbios(v: [u8; 5]) -> [u8; 14] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [b'.'; 14];
    for (i, b) in v.into_iter().enumerate() {
        out[i * 3] = HEX[usize::from(b >> 4)];
        out[i * 3 + 1] = HEX[usize::from(b & 0xf)];
    }
    out
}

/// What is published of one card.
struct Published {
    /// Bit 40 set = published, below it the five version bytes.
    vbios: AtomicU64,
    /// Power in mW and speed of the fan in RPM: the limits, and the latest reading.
    limits: [AtomicU32; 2],
    reading: [AtomicU32; 2],
}

static CARDS: [Published; MAX_CARDS] = [const {
    Published {
        vbios: AtomicU64::new(0),
        limits: [const { AtomicU32::new(0) }; 2],
        reading: [const { AtomicU32::new(0) }; 2],
    }
}; MAX_CARDS];

fn of(card: u8) -> &'static Published {
    &CARDS[usize::from(card) % MAX_CARDS]
}

fn set(pair: &[AtomicU32; 2], (power_mw, fan_rpm): (u32, u32)) {
    pair[0].store(power_mw, Ordering::Relaxed);
    pair[1].store(fan_rpm, Ordering::Relaxed);
}

fn get([power, fan]: &[AtomicU32; 2]) -> (u32, u32) {
    (power.load(Ordering::Relaxed), fan.load(Ordering::Relaxed))
}

/// Stores the VBIOS version of card `card` (see [`published_vbios`]).
pub fn publish_vbios(card: u8, v: [u8; 5]) {
    let n = v.into_iter().fold(1u64, |n, b| n << 8 | u64::from(b));
    of(card).vbios.store(n, Ordering::Relaxed);
}

/// The version stored with [`publish_vbios`].
pub fn published_vbios(card: u8) -> Option<[u8; 5]> {
    let b = of(card).vbios.load(Ordering::Relaxed).to_be_bytes();
    (b[2] == 1).then_some([b[3], b[4], b[5], b[6], b[7]])
}

/// Stores the power limit in mW and the highest fan speed in RPM, 0 = not known.
pub fn publish_limits(card: u8, power_mw: u32, fan_rpm: u32) {
    set(&of(card).limits, (power_mw, fan_rpm));
}

/// The power limit in mW and fan speed in RPM stored with [`publish_limits`].
pub fn published_limits(card: u8) -> (u32, u32) {
    get(&of(card).limits)
}

/// Stores the latest power draw in mW and fan speed in RPM, 0 = not known.
pub fn publish_reading(card: u8, power_mw: u32, fan_rpm: u32) {
    set(&of(card).reading, (power_mw, fan_rpm));
}

/// The power draw in mW and fan speed in RPM stored with [`publish_reading`].
pub fn last_reading(card: u8) -> (u32, u32) {
    get(&of(card).reading)
}

fn rd32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(token_size: u8) -> [u8; 0x100] {
        let mut r = [0u8; 0x100];
        r[0x20..0x26].copy_from_slice(b"\xff\xb8BIT\0");
        r[0x28] = 12;
        r[0x29] = token_size;
        r[0x2a] = 2;
        let first = 0x20 + 12;
        r[first] = b'2';
        let t = first + usize::from(token_size);
        r[t] = b'B';
        r[t + 4] = 0x80;
        r[0x80..0x85].copy_from_slice(&[0x00, 0x14, 0x06, 0x94, 0x5f]);
        r
    }

    #[test]
    fn vbios_version_comes_from_the_biosdata_token() {
        for size in [6, 8] {
            let v = vbios_version(&rom(size)).unwrap();
            assert_eq!(&format_vbios(v), b"94.06.14.00.5f");
        }
        assert_eq!(vbios_version(&[0u8; 0x100]), None);
        assert_eq!(vbios_version(&rom(6)[..0x82]), None); // data past the end
        assert_eq!(vbios_version(&rom(6)[..0x2c]), None); // table past the end
    }

    #[test]
    fn published_version_round_trips() {
        assert_eq!(published_vbios(0), None);
        publish_vbios(0, [0, 0x06, 0x14, 0, 0]);
        assert_eq!(published_vbios(0), Some([0, 0x06, 0x14, 0, 0]));
        assert_eq!(published_vbios(1), None);
    }

    #[test]
    fn power_and_fan_values_are_checked() {
        let mut b = [0u8; 0x40];
        b[0x3c..0x40].copy_from_slice(&37_684u32.to_le_bytes());
        assert_eq!(power_mw(&b), Some(37_684));
        assert_eq!(power_permille(37_684, 170_000), 221);
        assert_eq!(power_permille(37_684, 0), 0);
        assert_eq!(power_mw(&[0u8; 0x40]), None);
        assert_eq!(power_mw(&b[..0x3f]), None);
        assert_eq!(
            power_limit_mw(&[1, 0, 0, 0, 0x10, 0x98, 2, 0]),
            Some(170_000)
        );
        b[0x14..0x18].copy_from_slice(&1097u32.to_le_bytes());
        assert_eq!(fan_rpm(&b), Some(1097));
        b[0x14..0x18].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(fan_rpm(&b), None);
        // An RTX 3050 6 GB.
        let mut b = [0u8; FAN_INFO_SIZE];
        fan_info_request(&mut b);
        assert_eq!(b[..0x10], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(fan_max_rpm(&b), None);
        for (i, v) in [1u32, 1, 0, 1, 0, 3, 0, 1500, 2700].into_iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        assert_eq!(fan_max_rpm(&b), Some(2700));
    }
}
