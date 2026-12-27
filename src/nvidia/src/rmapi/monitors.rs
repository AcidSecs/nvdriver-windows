//! What NVIDIA's libraries ask about the monitors that a card drives, answered as 621.47 does. Vulkan shows a full-screen
//! picture without DWM only when it finds the monitor of its window this way.
//!
//! The answers of a card that drives none are in [`super::stock_answers`].

use super::stock_answers::{put, word};
use crate::gpu::display::evo::HEADS;
use crate::gpu::display::timing::Timing;
use crate::present::Shape;
use nv_win_abi::wddm::{esc_id, NVL_ESC_HEADER_BYTES};

/// Which screen a full-screen program would have.
pub const MAIN_DESKTOP: u32 = 0x0100_00a7;
/// What a source of Windows shows, how its surface is in memory, and on which heads (1415c5320).
const SOURCE: u32 = 0x0200_000c;
/// Something about a source that is 0 on a card without Surround (1415b40b0).
const SOURCE_STATE: u32 = 0x0100_0069;
/// Whether a source shows something (1418c8883).
const SOURCE_SHOWS: u32 = 0x0100_0116;

/// `NV0073_CTRL_CMD_SYSTEM_GET_NUM_HEADS`: with flag 1 those that a monitor uses.
const NUM_HEADS: u32 = 0x0073_0102;
/// `NV0073_CTRL_CMD_SYSTEM_GET_ACTIVE`: the display of a head.
const HEAD_DISPLAY: u32 = 0x0073_010c;
/// Pixels, whole picture and refresh rate of a display.
const DISPLAY_TIMING: u32 = 0x0073_011a;

const NO_SUCH_SOURCE: i32 = -14;

/// A monitor that shows a desktop.
#[derive(Clone, Copy)]
pub struct Lit {
    /// The source of Windows.
    pub source: u32,
    pub head: u32,
    /// One bit: the display id of RM.
    pub display: u32,
    pub desktop: (u32, u32),
    pub mode: Timing,
    /// The surface that it shows.
    pub surface: Option<Shape>,
}

pub type Heads = [Option<Lit>; HEADS];

/// Answers the packet if it is one of these questions and a monitor shows something. False: somebody else's.
pub fn answer(packet: &mut [u8], now: impl FnOnce() -> Option<Heads>) -> bool {
    if packet.len() < NVL_ESC_HEADER_BYTES + 4 {
        return false;
    }
    let size = packet.len() - NVL_ESC_HEADER_BYTES;
    let question: fn(&mut [u8], &Heads) -> Option<i32> = match (word(packet, 4), size) {
        (MAIN_DESKTOP, 0x990) => main_desktop,
        (SOURCE, 0x7c) => source,
        (SOURCE_STATE, 0x10) => source_state,
        (SOURCE_SHOWS, 9) => source_shows,
        (esc_id::RM_CONTROL_INLINE, 0x20..) => control,
        _ => return false,
    };
    let Some(heads) = now().filter(|heads| heads.iter().any(Option::is_some)) else {
        return false;
    };
    let Some(code) = question(&mut packet[NVL_ESC_HEADER_BYTES..], &heads) else {
        return false;
    };
    put(packet, 11, code as u32);
    true
}

fn of_source(heads: &Heads, source: u32) -> impl Iterator<Item = &Lit> {
    heads
        .iter()
        .flatten()
        .filter(move |lit| lit.source == source)
}

/// The desktop of the first source (141609f80, for a card without Surround).
///
/// Bit 5 of the last word asks for the desktop of one source instead, with its monitors. No library was seen to ask that.
fn main_desktop(p: &mut [u8], heads: &Heads) -> Option<i32> {
    if word(p, 0x98c / 4) & 1 << 5 != 0 {
        return None;
    }
    let main = heads.iter().flatten().min_by_key(|lit| lit.source)?;
    let (width, height) = main.desktop;
    p.fill(0);
    // One grid with one part: what kind, its size; how many parts, the first one, its source, its place and size.
    for (i, v) in [
        (1, 1),
        (4, width),
        (5, height),
        (0x22, 1),
        (0x23, 1),
        (0x24, main.source),
        (0x27, width),
        (0x28, height),
    ] {
        put(p, i, v);
    }
    Some(1)
}

fn source(p: &mut [u8], heads: &Heads) -> Option<i32> {
    let source = word(p, 1);
    let Some(first) = of_source(heads, source).next() else {
        return Some(NO_SUCH_SOURCE);
    };
    // 621.47 finds out itself which source the program means. No library was seen to ask that.
    p.fill(0);
    let refresh = (first.mode.refresh_mhz() + 500) / 1000;
    for (i, v) in [
        (1, source),
        (4, first.desktop.0),
        (5, first.desktop.1),
        (7, refresh),
    ] {
        put(p, i, v);
    }
    if let Some((bits, format)) = first.surface.as_ref().and_then(windows_format) {
        put(p, 6, bits);
        put(p, 8, format);
    }
    if let Some(s) = first.surface.filter(|s| s.tiled) {
        // Exponents of a block in GOBs, then the surface: GOBs of a row, blocks one below the other and deep, bytes.
        const GOB: (u32, u32) = (64, 8);
        let block = GOB.1 << s.block[0];
        let rows = s.height.div_ceil(block);
        let bytes = u64::from(s.pitch) * u64::from(rows * block);
        for (i, v) in [
            (13, s.block[0]),
            (14, s.block[1]),
            (15, s.pitch / GOB.0),
            (16, rows),
            (17, 1),
            (20, bytes as u32),
            (21, (bytes >> 32) as u32),
        ] {
            put(p, i, v);
        }
    }
    let mut count = 0;
    for lit in of_source(heads, source) {
        put(p, 23 + count, lit.head);
        put(p, 27 + count, lit.display);
        count += 1;
    }
    put(p, 22, count as u32);
    Some(1)
}

/// Bits of a sample and the `D3DDDIFORMAT` of a surface that a window of the display engine shows.
fn windows_format(s: &Shape) -> Option<(u32, u32)> {
    Some(match crate::present::pixel_format(s.format)? {
        0xcf | 0xe6 => (32, 21),
        0xd1 => (32, 31),
        0xd5 => (32, 32),
        0xca => (64, 113),
        _ => return None,
    })
}

fn source_state(p: &mut [u8], heads: &Heads) -> Option<i32> {
    of_source(heads, word(p, 0)).next()?;
    p[4..].fill(0);
    Some(1)
}

fn source_shows(p: &mut [u8], heads: &Heads) -> Option<i32> {
    let shows = of_source(heads, word(p, 0)).next().is_some();
    p[4..].fill(0);
    put(p, 1, 1);
    Some(if shows { 1 } else { NO_SUCH_SOURCE })
}

/// `p`: client, object, command, size and status, then the parameters.
fn control(p: &mut [u8], heads: &Heads) -> Option<i32> {
    const STATUS: usize = 4;
    let (header, q) = p.split_at_mut(0x14);
    match (word(header, 2), word(header, 3), q.len()) {
        (NUM_HEADS, 12, 12) if word(q, 1) & 1 != 0 => {
            put(q, 2, heads.iter().flatten().count() as u32);
        }
        (HEAD_DISPLAY, 20, 20) => {
            let head = word(q, 1);
            let lit = heads.iter().flatten().find(|lit| lit.head == head);
            q[12..].fill(0);
            put(q, 3, lit.map_or(0, |lit| lit.display));
        }
        (DISPLAY_TIMING, 28, 28) => {
            let display = word(q, 0);
            let mode = heads
                .iter()
                .flatten()
                .find(|lit| lit.display == display)?
                .mode;
            q[4..].fill(0);
            for (i, v) in [
                (1, u32::from(mode.h.active)),
                (2, u32::from(mode.v.active)),
                (3, mode.h.total()),
                (4, mode.v.total()),
                (6, (mode.refresh_mhz() + 500) / 1000),
            ] {
                put(q, i, v);
            }
        }
        _ => return None,
    }
    put(header, STATUS, 0);
    Some(1)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::gpu::display::timing::Axis;
    use std::{vec, vec::Vec};

    const fn axis(active: u16, front: u16, sync: u16, back: u16) -> Axis {
        Axis {
            active,
            front,
            sync,
            back,
            negative: false,
        }
    }

    const fn desktop(width: u32, height: u32) -> Option<Shape> {
        Some(Shape {
            format: 7,
            width,
            height,
            samples: 1,
            tiled: true,
            pitch: width * 4,
            block: [4, 0],
        })
    }

    /// The monitors of the recording: DisplayPort with 200 Hz and HDMI with 60 Hz.
    const HEADS_LIT: Heads = [
        Some(Lit {
            source: 0,
            head: 0,
            display: 0x2000,
            desktop: (2560, 1080),
            mode: Timing {
                clock: 628_899_000,
                h: axis(2560, 48, 32, 160),
                v: axis(1080, 3, 10, 30),
            },
            surface: desktop(2560, 1080),
        }),
        Some(Lit {
            source: 1,
            head: 1,
            display: 0x1000,
            desktop: (1920, 1080),
            mode: Timing {
                clock: 148_500_000,
                h: axis(1920, 88, 44, 148),
                v: axis(1080, 4, 5, 36),
            },
            surface: desktop(1920, 1080),
        }),
        None,
        None,
    ];

    /// Offsets and values of the words after the header, from the code on, that are not 0.
    fn ask(
        id: u32,
        bytes: usize,
        given: &[(usize, u32)],
        now: Option<Heads>,
    ) -> Option<Vec<(usize, u32)>> {
        let mut packet = vec![0u8; bytes.next_multiple_of(4)];
        put(&mut packet, 4, id);
        for (at, v) in given {
            put(&mut packet, at / 4, *v);
        }
        answer(&mut packet[..bytes], || now).then(|| {
            (0x2c..bytes)
                .step_by(4)
                .map(|at| (at, word(&packet, at / 4)))
                .filter(|(_, v)| *v != 0)
                .collect()
        })
    }

    // The expected answers are those of 621.47 with an RTX 2060 SUPER, but for the desktop of the first source: it had 64
    // bits per sample there.
    #[test]
    fn what_a_source_shows() {
        let asked = |source| ask(SOURCE, 0xac, &[(0x34, source), (0x38, 1)], Some(HEADS_LIT));
        let second = [
            (0x2c, 1),
            (0x34, 1),
            (0x40, 0x780),
            (0x44, 0x438),
            (0x48, 0x20),
            (0x4c, 0x3c),
            (0x50, 0x15),
            (0x64, 4),
            (0x6c, 0x78),
            (0x70, 9),
            (0x74, 1),
            (0x80, 0x87_0000),
            (0x88, 1),
            (0x8c, 1),
            (0x9c, 0x1000),
        ];
        assert_eq!(asked(1), Some(second.to_vec()));
        let first = asked(0).unwrap();
        for word in [(0x40, 0xa00), (0x4c, 200), (0x88, 1), (0x9c, 0x2000)] {
            assert!(first.contains(&word), "{word:x?}");
        }
        assert_eq!(asked(2).unwrap()[0], (0x2c, NO_SUCH_SOURCE as u32));
    }

    #[test]
    fn whether_a_source_shows_something() {
        let shows = |source| ask(SOURCE_SHOWS, 0x39, &[(0x30, source)], Some(HEADS_LIT)).unwrap();
        assert_eq!(shows(0), [(0x2c, 1), (0x34, 1)]);
        assert_eq!(
            shows(2),
            [(0x2c, NO_SUCH_SOURCE as u32), (0x30, 2), (0x34, 1)]
        );
        let state = |source| {
            ask(
                SOURCE_STATE,
                0x40,
                &[(0x30, source), (0x3c, 9)],
                Some(HEADS_LIT),
            )
        };
        assert_eq!(state(1), Some(vec![(0x2c, 1), (0x30, 1)]));
        assert_eq!(state(2), None);
    }

    #[test]
    fn the_main_desktop() {
        let ask = |last, now| ask(MAIN_DESKTOP, 0x9c0, &[(0x9bc, last)], now);
        let stock = [
            (0x2c, 1),
            (0x34, 1),
            (0x40, 2560),
            (0x44, 1080),
            (0xb8, 1),
            (0xbc, 1),
            (0xcc, 2560),
            (0xd0, 1080),
        ];
        assert_eq!(ask(0, Some(HEADS_LIT)), Some(stock.to_vec()));
        assert_eq!(ask(8, Some(HEADS_LIT)), Some(stock.to_vec()));
        assert_eq!(ask(1 << 5, Some(HEADS_LIT)), None);
        assert_eq!(ask(0, None), None);
        assert_eq!(ask(0, Some([None; HEADS])), None);
    }

    #[test]
    fn the_controls_of_the_displays() {
        let control = |cmd, size: usize, given: &[(usize, u32)]| {
            let mut words = vec![(0x38, cmd), (0x3c, size as u32), (0x40, 7)];
            words.extend(given);
            let answer = ask(
                esc_id::RM_CONTROL_INLINE,
                0x44 + size,
                &words,
                Some(HEADS_LIT),
            )?;
            Some(
                answer
                    .into_iter()
                    .filter(|(at, _)| *at >= 0x40)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            control(NUM_HEADS, 12, &[(0x48, 1)]),
            Some(vec![(0x48, 1), (0x4c, 2)])
        );
        assert_eq!(control(NUM_HEADS, 12, &[]), None);
        assert_eq!(
            control(HEAD_DISPLAY, 20, &[(0x48, 1)]),
            Some(vec![(0x48, 1), (0x50, 0x1000)])
        );
        assert_eq!(
            control(HEAD_DISPLAY, 20, &[(0x48, 3), (0x50, 5)]),
            Some(vec![(0x48, 3)])
        );
        let timing = |display| control(DISPLAY_TIMING, 28, &[(0x44, display)]);
        assert_eq!(
            timing(0x2000).unwrap()[1..],
            [
                (0x48, 0xa00),
                (0x4c, 0x438),
                (0x50, 0xaf0),
                (0x54, 0x463),
                (0x5c, 0xc8)
            ]
        );
        assert_eq!(
            timing(0x1000).unwrap()[1..],
            [
                (0x48, 0x780),
                (0x4c, 0x438),
                (0x50, 0x898),
                (0x54, 0x465),
                (0x5c, 0x3c)
            ]
        );
        assert_eq!(timing(0x4000), None);
        assert_eq!(control(0x0073_0101, 2, &[]), None);
    }
}
