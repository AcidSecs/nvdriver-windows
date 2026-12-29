//! HDR10: the curves and colours between Windows and a monitor that takes BT.2020 with the PQ curve of SMPTE ST 2084.
//!
//! The composition adds up light: 1.0 is 80 nits, as in the scRGB of Windows, in the colours of BT.2020. A window turns the
//! numbers of its surface into that, and the head turns the sum into the numbers for the monitor.

use super::evo::TABLE_ENTRIES;

/// 1.0 in the numbers of this file. The kernel has no floating point.
const ONE: u64 = 1 << 32;

/// The base-2 logarithm of `x`, which is not 0.
fn log2(x: u64) -> i64 {
    let top = i64::from(x.ilog2());
    let mut rest = x << (63 - top);
    let mut out = (top - 32) << 32;
    for bit in (0..32).rev() {
        let square = u128::from(rest) * u128::from(rest);
        // From 1 to 4 now. Above 2 this digit of the logarithm is set.
        let two = square >> 127 != 0;
        rest = (square >> if two { 64 } else { 63 }) as u64;
        out |= i64::from(two) << bit;
    }
    out
}

/// 2 to the power of `y`, which is less than 31.
fn exp2(y: i64) -> u64 {
    const LN_2: u64 = 2_977_044_472;
    let (whole, part) = (y >> 32, y as u64 & (ONE - 1));
    let part = (part * (LN_2 >> 1)) >> 31;
    let mut term = 1u64 << 62;
    let mut sum = term;
    for n in 1..16 {
        term = ((u128::from(term) * u128::from(part)) >> 32) as u64 / n;
        sum += term;
    }
    match u32::try_from(30 - whole) {
        Ok(less @ 0..=63) => sum >> less,
        _ => 0,
    }
}

/// `x` to the power of `a` / `b`, times 2 to the power of `more`.
fn power(x: u64, a: i64, b: i64, more: i64) -> u64 {
    if x == 0 {
        return 0;
    }
    exp2(log2(x) * a / b + more)
}

/// The number of PQ for this light, as 16 bits. 1.0 is 10000 nits.
fn to_pq(light: u64) -> u32 {
    let p = power(light, 1305, 8192, 0);
    let part = (((107 * ONE + 2413 * p) << 20) / ((128 * ONE + 2392 * p) >> 12)).min(ONE);
    ((power(part, 2523, 32, 0) * 0xffff + ONE / 2) >> 32) as u32
}

/// The light for the number `n` / 1023 of PQ. 1.0 is 80 nits.
fn from_pq(n: u64) -> u64 {
    const LOG2_125: i64 = 29_917_815_694;
    let p = power(n * ONE / 1023, 32, 2523, 0);
    let above = (128 * p).saturating_sub(107 * ONE);
    let part = (above << 26) / ((2413 * ONE - 2392 * p) >> 6);
    power(part, 8192, 1305, LOG2_125)
}

/// The light for the number `n` / 1023 of sRGB. 1.0 is white.
fn from_srgb(n: u64) -> u64 {
    // 0.04045 is 41.4 of 1023.
    if n <= 41 {
        return n * ONE * 25 / (1023 * 323);
    }
    let base = (n * 1000 + 55 * 1023) * (ONE >> 8) / (1055 * 1023);
    power(base << 8, 12, 5, 0)
}

/// `x` as a 16-bit floating point number.
fn half(x: u64) -> u32 {
    let top = if x == 0 { 0 } else { x.ilog2() };
    if top < 18 {
        return ((x + (1 << 7)) >> 8) as u32;
    }
    let less = top - 10;
    ((top - 18) << 10) + ((x + (1 << (less - 1))) >> less) as u32
}

/// The tables of the colours, in the order in which they are in the video memory. The first two change nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Table {
    Window,
    Head,
    /// From sRGB to light, for a window.
    Srgb,
    /// From PQ to light, for a window.
    Pq,
    /// From light to PQ, for a head.
    HeadPq,
}

pub const TABLES: [Table; 5] = [
    Table::Window,
    Table::Head,
    Table::Srgb,
    Table::Pq,
    Table::HeadPq,
];

/// The table of a head for PQ has 33 parts. The first one ends at 2^-32, each other one at twice the end of the one before it.
/// These are the entries of each, as powers of 2: those of NVIDIA's open driver.
const PARTS: [u8; 33] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 2, 2, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5,
    5,
];
/// Four entries that say how long the parts are, the 335 of the parts, and one for the end of the last.
pub const PQ_ENTRIES: usize = 4 + 335 + 1;

/// Entry `i` of a table: red, green, blue. Zeros after the last.
pub fn entry(table: Table, i: usize) -> [u32; 2] {
    let entries = if table == Table::HeadPq {
        PQ_ENTRIES
    } else {
        TABLE_ENTRIES
    };
    if i >= entries {
        return [0; 2];
    }
    let level = i.checked_sub(4).map(|n| n.min(1023) as u64);
    let value = match (table, level) {
        (Table::Window, _) => return super::evo::table(false, i),
        (Table::Head, _) => return super::evo::table(true, i),
        (Table::HeadPq, None) => {
            let parts = PARTS.iter().skip(i * 16).take(16).enumerate();
            let word = parts.fold(0, |w, (at, part)| w | u64::from(*part) << (3 * at));
            return [word as u32, (word >> 32) as u32];
        }
        (Table::HeadPq, Some(n)) => to_pq(start(n)),
        (_, None) => 0,
        (Table::Srgb, Some(n)) => half(from_srgb(n)),
        (Table::Pq, Some(n)) => half(from_pq(n)),
    };
    [value << 16 | value, value]
}

/// Where the entry `n` of the [`PARTS`] is, from 0 to 1.
fn start(mut n: u64) -> u64 {
    for (k, part) in PARTS.iter().enumerate() {
        let count = 1 << part;
        if n < count {
            let from = if k == 0 { 0 } else { 1 << (k - 1) };
            return from + ((n * from) >> part);
        }
        n -= count;
    }
    ONE
}

/// How a window reads its surface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Colours {
    /// The monitor gets the numbers as they are: there is no HDR.
    AsTheyAre,
    /// Light, 1.0 is 80 nits, in the colours of BT.709.
    Linear,
    /// sRGB, whose white is so many thousandths of 80 nits.
    Srgb(u32),
    /// BT.2020 with PQ.
    Pq,
}

impl Colours {
    pub fn pack(self) -> u64 {
        match self {
            Self::AsTheyAre => 0,
            Self::Linear => 1,
            Self::Srgb(white) => 2 | u64::from(white) << 32,
            Self::Pq => 3,
        }
    }

    pub fn unpack(word: u64) -> Self {
        match word & 3 {
            0 => Self::AsTheyAre,
            1 => Self::Linear,
            2 => Self::Srgb((word >> 32) as u32),
            _ => Self::Pq,
        }
    }

    pub const fn table(self) -> Option<Table> {
        match self {
            Self::AsTheyAre => Some(Table::Window),
            Self::Linear => None,
            Self::Srgb(_) => Some(Table::Srgb),
            Self::Pq => Some(Table::Pq),
        }
    }

    /// Whether the window changes the colours (if not, the rest means nothing), then three rows of a matrix with 65536 for 1.0, whose last column is added.
    pub fn matrix(self) -> [u32; 13] {
        /// From BT.709 to BT.2020.
        const WIDER: [[u32; 4]; 3] = [
            [0xa09c, 0x544c, 0x0b18, 0],
            [0x11b0, 0xeb68, 0x02e8, 0],
            [0x0434, 0x1688, 0xe544, 0],
        ];
        let white = match self {
            Self::AsTheyAre | Self::Pq => {
                return [0; 13];
            }
            Self::Linear => 1000,
            // A coefficient has to stay below 16.
            Self::Srgb(white) => white.min(16_000),
        };
        let mut out = [1; 13];
        for (to, from) in out[1..].iter_mut().zip(WIDER.as_flattened()) {
            *to = (from * white + 500) / 1000;
        }
        out
    }
}

/// Turns a picture of the pointer (A8R8G8B8, sRGB) into light. The head adds it to the light of its windows as it is, so white
/// is 80 nits: more does not fit into its numbers, and 621.47 shows the pointer from the same kind of memory.
#[inline(never)]
pub fn pointer_light(words: &mut [u32]) {
    let light: [u16; 256] = core::array::from_fn(|n| {
        let n = (n as u64 * 1023 + 127) / 255;
        ((from_srgb(n).min(ONE) * 0xffff + ONE / 2) >> 32) as u16
    });
    let matrix = Colours::Linear.matrix();
    let rows = matrix[1..].as_chunks::<4>().0;
    for word in words {
        // Most of the picture is empty, black or white, which stay what they are.
        if matches!(*word & 0xff_ffff, 0 | 0xff_ffff) {
            continue;
        }
        let from = [16, 8, 0].map(|at| u64::from(light[(*word >> at & 0xff) as usize]));
        let mut out = *word & 0xff00_0000;
        for (row, at) in rows.iter().zip([16, 8, 0]) {
            let sum: u64 = row.iter().zip(from).map(|(m, x)| u64::from(*m) * x).sum();
            out |= ((((sum >> 16) * 255 + 0x7fff) / 0xffff).min(255) as u32) << at;
        }
        *word = out;
    }
}

/// The light of a monitor as an InfoFrame has it: red, green, blue and white in 1/50000, the brightest and (in
/// 1/10000 nits) the darkest light, the brightest of the content and of the average of its pictures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Light(pub [u16; 12]);

impl Light {
    /// What an EDID says about its monitor: the ten bytes of its colours, and the three of its light (CTA-861.3).
    pub fn of_monitor(colours: &[u8; 10], [most, average, least]: [u8; 3]) -> Self {
        let mut out = [0; 12];
        for (i, to) in out[..8].iter_mut().enumerate() {
            let low = colours[i / 4] >> (6 - i % 4 * 2) & 3;
            let value = u32::from(colours[2 + i]) << 2 | u32::from(low);
            *to = (value * 50_000 / 1024) as u16;
        }
        // 0: the monitor does not say it.
        let nits = |code: u8| match code {
            0 => 0,
            _ => ((50 * exp2(i64::from(code) << 27)) >> 32) as u32,
        };
        let dark = nits(most) * u32::from(least) * u32::from(least) * 100 / (255 * 255);
        out[8] = nits(most) as u16;
        out[9] = dark.min(0xffff) as u16;
        out[10] = nits(most) as u16;
        out[11] = nits(average) as u16;
        Self(out)
    }

    /// The packet with it for DisplayPort: header and content (`SDP` with the InfoFrame of CTA-861.3).
    pub fn packet(self) -> [u32; 8] {
        // Kind 0x87 with 0x1d + 1 bytes, version 1.3 of the packet. InfoFrame: version 1, 26 bytes, PQ, first kind of data.
        let mut out = [0x4c1d_8700, 0x0002_1a01, 0, 0, 0, 0, 0, 0];
        for (to, [low, high]) in out[2..].iter_mut().zip(self.0.as_chunks::<2>().0) {
            *to = u32::from(*high) << 16 | u32::from(*low);
        }
        out
    }
}

/// The packet that says how to read the numbers of a pixel on DisplayPort (`VSC SDP`, revision 5): RGB of BT.2020, 8 bits from
/// 0 to 255, graphics.
pub const COLOURS_PACKET: [u32; 8] = [0x1305_0700, 0, 0, 0, 0, 0x0001_0106, 0, 0];

/// Where head `head` has the packet with the colours and the one with the light: whether it is sent (bit 0), then the words.
pub const fn packets(head: usize) -> [u32; 2] {
    let at = super::infoframe::registers(head);
    [at + 0x300, at + 0x340]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pq(light: f64) -> f64 {
        let p = light.powf(2610.0 / 16384.0);
        ((3424.0 + 2413.0 * 32.0 * p) / (4096.0 + 2392.0 * 32.0 * p)).powf(2523.0 / 32.0)
    }

    fn float(half: u32) -> f64 {
        let (power, digits) = (half >> 10, f64::from(half & 0x3ff));
        match power {
            0 => digits / f64::from(1 << 24),
            _ => (1024.0 + digits) * 2f64.powi(power as i32 - 25),
        }
    }

    #[test]
    fn a_pointer_becomes_light() {
        let mut words = [0, 0xffff_ffff, 0x8000_0000, 0xff80_8080, 0x40ff_0000];
        pointer_light(&mut words);
        // Half of sRGB is 0.216 of the light, and grey stays grey. Red of BT.709 is 0.627, 0.069 and 0.016 in BT.2020.
        assert_eq!(
            words,
            [0, 0xffff_ffff, 0x8000_0000, 0xff37_3737, 0x40a0_1204]
        );
    }

    #[test]
    fn a_head_turns_light_into_pq() {
        assert_eq!(PARTS.iter().map(|p| 1 << p).sum::<usize>(), 335);
        for i in 4..PQ_ENTRIES {
            let light = start(i as u64 - 4) as f64 / ONE as f64;
            let [two, one] = entry(Table::HeadPq, i);
            assert_eq!(two, one << 16 | one);
            assert!((f64::from(one) - pq(light) * 65535.0).abs() < 1.0, "{i}");
        }
        assert_eq!(entry(Table::HeadPq, PQ_ENTRIES - 1)[1], 0xffff);
        assert_eq!(entry(Table::HeadPq, PQ_ENTRIES), [0; 2]);
        // Parts 16 to 31, three bits for each.
        assert_eq!(entry(Table::HeadPq, 1), [0x2492_48db, 0xb649]);
    }

    #[test]
    fn a_window_turns_numbers_into_light() {
        for n in 0..1024usize {
            let level = n as f64 / 1023.0;
            let srgb = if level <= 0.04045 {
                level / 12.92
            } else {
                ((level + 0.055) / 1.055).powf(2.4)
            };
            let got = float(entry(Table::Srgb, 4 + n)[1]);
            assert!((got - srgb).abs() <= srgb / 2000.0 + 1e-7, "{n}");
            let got = float(entry(Table::Pq, 4 + n)[1]);
            assert!((pq(got / 125.0) - level).abs() < 0.0004, "{n} {got}");
        }
        assert_eq!(entry(Table::Srgb, 4 + 1023)[1], 0x3c00);
        assert_eq!(entry(Table::Pq, 4 + 1023)[1], 0x57d0);
    }

    #[test]
    fn white_stays_white() {
        for (colours, white) in [(Colours::Linear, 1.0), (Colours::Srgb(2500), 2.5)] {
            let m = colours.matrix();
            assert_eq!(m[0], 1);
            for row in m[1..].chunks(4) {
                let sum = f64::from(row.iter().sum::<u32>()) / 65536.0;
                assert!((sum - white).abs() < 0.001, "{sum}");
            }
        }
        assert_eq!(Colours::Pq.matrix()[0], 0);
        assert!(Colours::Srgb(u32::MAX)
            .matrix()
            .iter()
            .all(|c| *c < 1 << 20));
        for colours in [
            Colours::AsTheyAre,
            Colours::Linear,
            Colours::Srgb(6000),
            Colours::Pq,
        ] {
            assert_eq!(Colours::unpack(colours.pack()), colours);
        }
    }

    #[test]
    fn a_monitor_is_described_as_the_original_driver_does() {
        // The words that 621.47 sends to a monitor with these bytes in its EDID.
        let colours = [0x23, 0x75, 0xb2, 0x4d, 0x45, 0xb0, 0x24, 0x0c, 0x50, 0x54];
        let light = Light::of_monitor(&colours, [0x5b, 0x5b, 0x29]);
        let sent = [
            0x4c1d_8700,
            0x0002_1a01,
            0x3b20_87cd,
            0x86d9_34a4,
            0x09ba_1ba8,
            0x4047_3d39,
            0x039d_0166,
            0x0166_0166,
        ];
        assert_eq!(light.packet(), sent);
    }
}
