extern crate std;

use super::pixel::{draw, Memory};
use super::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::vec::Vec;

/// Memory of the card, by address. What nobody has written cannot be read.
#[derive(Default)]
struct Card(RefCell<HashMap<u64, u8>>);

impl Memory for Card {
    fn load(&self, address: u64, bytes: u32) -> u32 {
        assert_eq!(address % u64::from(bytes), 0);
        let memory = self.0.borrow();
        (0..u64::from(bytes)).fold(0, |n, i| n | u32::from(memory[&(address + i)]) << (8 * i))
    }

    fn store(&self, address: u64, bytes: u32, value: u32) {
        assert_eq!(address % u64::from(bytes), 0);
        for i in 0..u64::from(bytes) {
            self.0
                .borrow_mut()
                .insert(address + i, (value >> (8 * i)) as u8);
        }
    }
}

const TO: u64 = 0x1_2345_0000;
const FROM: u64 = 0x2_0000_1000;
const GAMMA: u64 = 0x3_0000_0000;
const PAGE: u64 = descriptors(3);
const BUFFER: u64 = 0x7f_ffff_4010;

fn window(width: u32, height: u32, high: u32) -> Shape {
    Shape {
        format: 0x09,
        width,
        height,
        samples: 1,
        tiled: true,
        pitch: (width * 4).next_multiple_of(64),
        block: [high, 0],
    }
}

fn staging(width: u32, height: u32) -> Shape {
    Shape {
        tiled: false,
        ..window(width, height, 0)
    }
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// A colour for a pixel that no other one has.
fn colour(x: u32, y: u32) -> u32 {
    (x * 0x0101 + y * 0x0003_0000 + 0x5a00_0000) ^ (x * y).rotate_left(23)
}

fn fill(card: &Card, p: &Place, size: [u32; 2], f: impl Fn(u32, u32) -> u32) {
    let bytes = 1 << (p.surface.layout >> 16);
    for y in 0..size[1] {
        for x in 0..size[0] {
            card.store(p.surface.place(x, y), bytes, f(x, y));
        }
    }
}

fn get(card: &Card, p: &Place, x: i32, y: i32) -> u32 {
    let bytes = 1 << (p.surface.layout >> 16);
    card.load(p.surface.place(x as u32, y as u32), bytes)
}

/// A `DXGK_RENDERKM_COMMAND`: its words by offset.
fn command(op: u32, fields: &[(usize, u32)]) -> Command {
    let mut bytes = [0u8; 0x58];
    let mut put = |at: usize, n: u32| bytes[at..][..4].copy_from_slice(&n.to_le_bytes());
    put(0, op);
    put(4, 0x50);
    fields.iter().for_each(|&(at, n)| put(at, n));
    let (size, command) = Command::read(&bytes).unwrap();
    assert_eq!(size, 0x50);
    command.unwrap()
}

fn words(at: usize, r: &Rect) -> Vec<(usize, u32)> {
    [r.left, r.top, r.right, r.bottom]
        .iter()
        .enumerate()
        .map(|(i, &n)| (at + 4 * i, n as u32))
        .collect()
}

/// A copy of the 2D engine between surfaces in blocks. When both are one, it is as if all pixels were read first.
fn copy_2d(card: &Card, state: &HashMap<u32, u32>) {
    let s = |method: u32| state[&method];
    let surface = |at: u32, address: u32| Surface {
        address: u64::from(s(address)) << 32 | u64::from(s(address + 4)),
        pitch: s(at + 0x18) * 4,
        layout: 2 << 16 | s(at + 8) >> 4,
    };
    let (to, from) = (surface(0x200, 0x220), surface(0x230, 0x250));
    assert_eq!((s(0x204), s(0x234), s(0x2ac)), (0, 0, 3));
    let same = to.address == from.address;
    assert_eq!(
        [s(0x888), s(0x884), s(0x88c) & 1],
        if same { [1, 0x3f, 0] } else { [0, 0, 1] }
    );
    // One pixel of the source for one of the target.
    assert_eq!([s(0x8c0), s(0x8c4), s(0x8c8), s(0x8cc)], [0, 1, 0, 1]);
    let pixels: Vec<_> = (0..s(0x8bc))
        .flat_map(|y| (0..s(0x8b8)).map(move |x| (x, y)))
        .collect();
    let read = |&(x, y): &(u32, u32)| card.load(from.place(s(0x8d4) + x, s(0x8dc) + y), 4);
    let colours: Vec<_> = pixels.iter().map(read).collect();
    for ((x, y), colour) in pixels.into_iter().zip(colours) {
        card.store(to.place(s(0x8b0) + x, s(0x8b4) + y), 4, colour);
    }
}

/// What the card does with a buffer: it takes the runs from the memory that the methods name.
fn run(card: &Card, buffer: &[u32]) -> usize {
    let bits =
        |w: &[u32], first: usize, n: usize| (w[first / 32] >> (first % 32)) as u64 & ((1 << n) - 1);
    let (mut at, mut runs, mut to) = (0, 0, 0);
    let mut busy = Vec::new();
    let mut twod = HashMap::new();
    while at < buffer.len() {
        let head = buffer[at];
        let count = match head >> 29 {
            1 | 3 => (head >> 16 & 0x1fff) as usize,
            op => {
                assert_eq!((op, head & 0xfff), (4, NO_OPERATION >> 2));
                0
            }
        };
        let data = &buffer[at + 1..][..count];
        if head >> 13 & 7 == 3 {
            assert_eq!(head >> 29, 1);
            for (i, &word) in data.iter().enumerate() {
                let method = ((head & 0xfff) << 2) + 4 * i as u32;
                twod.insert(method, word);
                if method == 0x110 {
                    busy.clear();
                } else if method == 0x8dc {
                    copy_2d(card, &twod);
                    runs += 1;
                }
            }
            at += 1 + count;
            continue;
        }
        assert_eq!(head >> 13 & 7, 1);
        let from = at + 1;
        at += 1 + count;
        match (head & 0xfff) << 2 {
            WAIT_FOR_IDLE => busy.clear(),
            SET_INLINE_QMD_ADDRESS_A => {
                to = (u64::from(data[0]) << 32 | u64::from(data[1])) << 8;
                assert!((PAGE..PAGE + 0x1000).contains(&to));
                assert!(!busy.contains(&to), "the card still uses this descriptor");
                busy.push(to);
            }
            LOAD_INLINE_QMD_DATA => {
                assert_eq!((count, head >> 29), (64, 1));
                assert_eq!(busy.last(), Some(&to));
                runs += 1;
                let w = &buffer[from..][..RUN_WORDS];
                assert_eq!((bits(w, 576, 4), bits(w, 580, 4)), (3, 2));
                let constants = bits(w, 1024, 32) | bits(w, 1056, 17) << 32;
                assert_eq!(constants, BUFFER + from as u64 * 4);
                assert_eq!(constants % 64, 0);
                assert_eq!(bits(w, 1536, 32) | bits(w, 1568, 17) << 32, PROGRAM_VA);
                assert_eq!(bits(w, 1075, 13) * 16, RUN_WORDS as u64 * 4);
                let a = &w[0x58..];
                let long = |i: usize| u64::from(a[i]) | u64::from(a[i + 1]) << 32;
                let surface = |i: usize| Surface {
                    address: long(i),
                    pitch: a[i + 2],
                    layout: a[i + 3],
                };
                let job = Job {
                    to: surface(0),
                    from: surface(4),
                    gamma: surface(8),
                    step: [long(12), long(14)],
                    at: [a[16], a[17]],
                    size: [a[18], a[19]],
                    inside: [a[20], a[21]],
                    origin: [a[22] as i32, a[23] as i32],
                    op: a[24],
                    words: [a[25], a[26], a[27], a[28]],
                    reserved: 0,
                };
                for y in 0..bits(w, 416, 16) as u32 * 8 {
                    for x in 0..bits(w, 384, 32) as u32 * 8 {
                        if x < job.size[0] && y < job.size[1] {
                            draw(&job, card, x, y);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    runs
}

fn play(card: &Card, c: &Command, places: &Places, parts: &[Rect]) -> usize {
    let mut buffer = [0; 0x1000];
    let mut w = Writer::new(&mut buffer, BUFFER, PAGE).unwrap();
    assert_eq!(w.draw(c, places, parts, 0), parts.len());
    let used = w.end();
    run(card, &buffer[..used])
}

/// The arguments are at these places in the constant buffer: the shader takes them as `Job`.
#[test]
fn the_arguments_are_a_job() {
    use core::mem::offset_of;
    assert_eq!(size_of::<Job>(), 30 * 4);
    assert_eq!(offset_of!(Job, from), 4 * 4);
    assert_eq!(offset_of!(Job, gamma), 8 * 4);
    assert_eq!(offset_of!(Job, step), 12 * 4);
    assert_eq!(offset_of!(Job, at), 16 * 4);
    assert_eq!(offset_of!(Job, size), 18 * 4);
    assert_eq!(offset_of!(Job, inside), 20 * 4);
    assert_eq!(offset_of!(Job, origin), 22 * 4);
    assert_eq!(offset_of!(Job, op), 24 * 4);
    assert_eq!(offset_of!(Job, words), 25 * 4);
    assert_eq!((ARGUMENTS + JOB_WORDS).div_ceil(4) * 4, 120);
}

/// Every byte of a surface has an address of its own, and a block has its GOBs below each other.
#[test]
fn blocks() {
    let p = Place::new(&window(48, 40, 1), TO, 7).unwrap().surface;
    assert_eq!(p.pitch, 192);
    let mut seen: Vec<_> = (0..48 * 64).map(|i| p.place(i % 48, i / 48)).collect();
    seen.sort_unstable();
    let all: Vec<_> = (0..48 * 64).map(|i| TO + i * 4).collect();
    assert_eq!(seen, all);
    assert_eq!(p.place(0, 1) - TO, 0x10);
    assert_eq!(p.place(4, 0) - TO, 0x40);
    assert_eq!(p.place(0, 4) - TO, 0x80);
    assert_eq!(p.place(8, 0) - TO, 0x100);
    assert_eq!(p.place(0, 8) - TO, 0x200);
    assert_eq!(p.place(16, 0) - TO, 0x400);
    assert_eq!(p.place(0, 16) - TO, 0xc00);
}

#[test]
fn a_window_is_copied() {
    let card = Card::default();
    let to = Place::new(&window(100, 70, 2), TO, 0).unwrap();
    let from = Place::new(&staging(64, 50), FROM, 512).unwrap();
    // As many bytes as its own rows have, whatever Windows says of them.
    let from = Place {
        bytes: 512 * 50,
        ..from
    };
    fill(&card, &to, [100, 70], |_, _| 1);
    fill(&card, &from, [64, 50], colour);
    let (source, target) = (rect(3, 4, 33, 44), rect(60, 20, 90, 60));
    let mut fields = words(8, &source);
    fields.extend(words(0x18, &target));
    fields.extend([(0x28, 5), (0x2c, 6), (0x30, 2), (0x38, 9), (0x3c, 1)]);
    fields.extend([(0x40, 1), (0x44, 512), (0x48, 77)]);
    let c = command(1, &fields);
    assert_eq!((c.to, c.from), ((6, 77), Some((5, 512))));
    assert_eq!(c.parts, (2, 0x1_0000_0009));
    let places = Places {
        to,
        from: Some(from),
        gamma: None,
    };
    let parts = [rect(60, 20, 71, 60), rect(80, 30, 200, 40)];
    assert_eq!(play(&card, &c, &places, &parts), 2);
    for (x, y) in (0..70).flat_map(|y| (0..100).map(move |x| (x, y))) {
        let drawn = target.holds(&rect(x, y, x + 1, y + 1))
            && parts.iter().any(|p| p.holds(&rect(x, y, x + 1, y + 1)));
        let expected = if drawn {
            colour(x as u32 - 57, y as u32 - 16)
        } else {
            1
        };
        assert_eq!(get(&card, &to, x, y), expected, "{x} {y}");
    }
}

/// A window whose contents move, in two parts that Windows has in the right order.
#[test]
fn rectangles_out_of_every_surface_do_not_overflow() {
    let to = Place::new(&window(80, 60, 1), TO, 0).unwrap();
    let places = Places {
        to,
        from: Some(to),
        gamma: None,
    };
    for (low, high) in [(i32::MIN, i32::MAX), (i32::MAX, i32::MIN), (-1, i32::MAX)] {
        let (source, target) = (rect(low, low, high, high), rect(0, 1, high, high));
        for (source, target) in [(source, target), (target, source)] {
            let mut fields = words(8, &source);
            fields.extend(words(0x18, &target));
            fields.extend([(0x28, 1), (0x2c, 1), (0x40, 2)]);
            let c = command(1, &fields);
            let parts = [rect(0, 0, 80, 60), source];
            let mut buffer = [0; 4000];
            let mut w = Writer::new(&mut buffer, BUFFER, PAGE).unwrap();
            assert!(w.draw(&c, &places, &parts, 0) <= c.steps(&places, &parts));
        }
    }
}

#[test]
fn a_surface_is_copied_to_itself() {
    for (dx, dy) in [(0, 8), (0, -8), (3, 0), (-1, 0), (5, 7), (-9, 2), (6, -1)] {
        for code in [1, 2] {
            let card = Card::default();
            let to = Place::new(&window(80, 60, 1), TO, 0).unwrap();
            fill(&card, &to, [80, 60], colour);
            let target = rect(12 + dx, 11 + dy, 68 + dx, 48 + dy);
            let source = rect(12, 11, 68, 48);
            let mut fields = words(8, &source);
            fields.extend(words(0x18, &target));
            fields.extend([(0x28, 1), (0x2c, 1), (0x40, code)]);
            let c = command(1, &fields);
            let places = Places {
                to,
                from: Some(to),
                gamma: None,
            };
            let (upper, lower) = (
                rect(target.left, target.top, target.right, target.top + 20),
                rect(target.left, target.top + 20, target.right, target.bottom),
            );
            let parts = if dy > 0 {
                [lower, upper]
            } else {
                [upper, lower]
            };
            let (mut first, steps) = (0, c.steps(&places, &parts));
            assert_eq!(steps == 2, code == 1);
            while first < steps {
                // Not enough for all of them.
                let mut buffer = [0; 800];
                let mut w = Writer::new(&mut buffer, BUFFER, PAGE).unwrap();
                let next = w.draw(&c, &places, &parts, first);
                assert!(next > first);
                let used = w.end();
                assert_eq!(run(&card, &buffer[..used]), next - first);
                first = next;
            }
            for (x, y) in (0..60).flat_map(|y| (0..80).map(move |x| (x, y))) {
                let before = colour(x as u32, y as u32);
                let expected = if target.holds(&rect(x, y, x + 1, y + 1)) {
                    let from = colour((x - dx) as u32, (y - dy) as u32);
                    if code == 1 {
                        from
                    } else {
                        from ^ before
                    }
                } else {
                    before
                };
                assert_eq!(get(&card, &to, x, y), expected, "{dx} {dy} {code}: {x} {y}");
            }
        }
    }
}

/// All 256 raster operations, with the brush of a fill.
#[test]
fn raster_operations() {
    let (from, to, brush) = (0x3355_cc0f, 0x0f0f_5a5a, 0x00ff_3c69);
    for code in 0..256 {
        let masks = raster(code, brush);
        let expected = (0..32).fold(0, |n, i| {
            let bit = |w: u32| w >> i & 1;
            n | (code >> (bit(brush) << 2 | bit(from) << 1 | bit(to)) & 1) << i
        });
        let [a, b, c, d] = masks;
        let result = !from & !to & a | !from & to & b | from & !to & c | from & to & d;
        assert_eq!(result, expected, "{code:#x}");
    }
    assert_eq!(reads(raster(0xcc, 0)), READS_FROM);
    assert_eq!(reads(raster(0x66, 0)), READS_FROM | READS_TO);
    assert_eq!(reads(raster(0xf0, 7)), 0);
    assert_eq!(reads(raster(0x5a, 7)), READS_TO);
    // A brush that changes nothing.
    assert_eq!(reads(raster(0x55, 7)), READS_TO);
}

#[test]
fn fills() {
    let start = 0x1234_5678;
    let brush = 0x00c0_ffee;
    let results = [
        (1, brush),
        (2, start ^ brush),
        (3, !(start ^ brush)),
        (4, !start),
        (5, start & brush),
        (6, start | brush),
        (7 | 0x0f << 16, !brush),
    ];
    for (code, expected) in results {
        let card = Card::default();
        let to = Place::new(&window(20, 20, 0), TO, 0).unwrap();
        fill(&card, &to, [20, 20], |_, _| start);
        let mut fields = words(8, &rect(-5, 2, 40, 11));
        fields.extend([(0x18, 3), (0x1c, 1), (0x28, brush), (0x2c, code)]);
        let c = command(2, &fields);
        assert_eq!((c.to, c.from), ((3, 0), None));
        let places = Places {
            to,
            from: None,
            gamma: None,
        };
        assert_eq!(play(&card, &c, &places, &[rect(2, 2, 20, 11)]), 1);
        assert_eq!(get(&card, &to, 2, 2), expected);
        assert_eq!(get(&card, &to, 19, 10), expected);
        assert_eq!(get(&card, &to, 1, 2), start);
        assert_eq!(get(&card, &to, 19, 11), start);
        // A rectangle that leaves the surface is not drawn.
        assert_eq!(play(&card, &c, &places, &[rect(2, 2, 21, 11)]), 0);
    }
}

/// The pixel in the middle, for every size up to 40 and some large ones.
#[test]
fn stretching_is_exact() {
    let check = |from: u32, to: u32, x: u32| {
        let step = step(from, to).unwrap();
        let middle = 2 * u64::from(x) + 1;
        let exact = middle * u64::from(from) / (2 * u64::from(to));
        assert_eq!((middle * step) >> 48, exact, "{from} {to} {x}");
    };
    for (from, to) in (1..40).flat_map(|f| (1..40).map(move |t| (f, t))) {
        (0..to).for_each(|x| check(from, to, x));
    }
    for from in [1, 3, 1919, 1920, 32767, 32768] {
        for to in [1, 7, 2560, 32768, (1 << 23) - 1] {
            for x in [0, 1, to / 3, to / 2, to - 1] {
                check(from, to, x.min(to - 1));
            }
        }
    }
    assert_eq!(step(0, 1), None);
    assert_eq!(step(1, 1 << 23), None);
}

fn pair(card: &Card, to: u32, from: u32) -> Places {
    let places = Places {
        to: Place::new(&window(16, 16, 0), TO, 0).unwrap(),
        from: Place::new(&window(16, 16, 1), FROM, 0),
        gamma: None,
    };
    fill(card, &places.to, [16, 16], |_, _| to);
    fill(card, &places.from.unwrap(), [16, 16], |_, _| from);
    places
}

#[test]
fn blends() {
    let blend = |alpha: u32, to: u32, from: u32| {
        let card = Card::default();
        let places = pair(&card, to, from);
        let mut fields = words(8, &rect(0, 0, 4, 4));
        fields.extend(words(0x18, &rect(0, 0, 16, 16)));
        fields.push((0x40, alpha));
        let c = command(3, &fields);
        assert_eq!(play(&card, &c, &places, &[rect(3, 3, 4, 4)]), 1);
        get(&card, &places.to, 3, 3)
    };
    assert_eq!(blend(0xff, 0x1122_3344, 0x0055_6677), 0x0055_6677);
    assert_eq!(blend(0, 0x1122_3344, 0x0055_6677), 0x1122_3344);
    assert_eq!(blend(0x80, 0x0000_00ff, 0x00ff_0000), 0x0080_007f);
    // With alpha values in the source: they are part of its colours already.
    assert_eq!(blend(0x1ff, 0x00ff_ffff, 0x0000_0000), 0x00ff_ffff);
    assert_eq!(blend(0x1ff, 0x00ff_ffff, 0xff12_3456), 0xff12_3456);
    assert_eq!(blend(0x1ff, 0x00ff_ffff, 0x8040_0000), 0x80bf_7f7f);
    assert_eq!(blend(0x180, 0x0000_0000, 0xffff_ffff), 0x8080_8080);
}

#[test]
fn a_colour_is_left_out() {
    let copy = |flags: u32, colour: u32| {
        let card = Card::default();
        let places = pair(&card, 1, 0xff12_3456);
        let mut fields = words(8, &rect(0, 0, 16, 16));
        fields.extend(words(0x18, &rect(0, 0, 16, 16)));
        fields.extend([(0x30, colour), (0x34, 4), (0x38, 5), (0x40, flags)]);
        let c = command(6, &fields);
        assert_eq!(c.parts, (4, 5));
        play(&card, &c, &places, &[rect(0, 0, 16, 16)]);
        get(&card, &places.to, 15, 15)
    };
    assert_eq!(copy(0, 0x0012_3456), 1);
    assert_eq!(copy(0, 0x0012_3457), 0xff12_3456);
    assert_eq!(copy(1, 0x0012_3456), 0xff12_3456);
    assert_eq!(copy(1, 0xff12_3456), 1);
}

#[test]
fn text() {
    let write = |table: u32, to: u32, alpha: u32| {
        let card = Card::default();
        let tables = Shape {
            format: 0x24,
            ..window(128, 16, 1)
        };
        let gamma = Place::new(
            &Shape {
                width: 512,
                ..tables
            },
            GAMMA,
            0,
        )
        .unwrap();
        // Tables that show in the result which one was taken.
        let bend = |n: u32| (n * n + 127) / 255;
        let unbend = |n: u32| f64::from(n * 255).sqrt().round() as u32;
        fill(&card, &gamma, [512, 16], |x, y| match (y, x) {
            (3, 0..256) => bend(x),
            (3, _) => unbend(x - 256),
            _ => 0x77,
        });
        let places = Places {
            gamma: Some(gamma),
            ..pair(&card, to, alpha)
        };
        let mut fields = words(8, &rect(5, 5, 9, 9));
        fields.extend([(0x18, 1), (0x1c, 2), (0x20, 3), (0x24, 4)]);
        fields.extend([(0x28, -5i32 as u32), (0x2c, 1), (0x30, 0x0010_2030)]);
        fields.extend([
            (0x34, table),
            (0x38, 1),
            (0x40, 6),
            (0x48, 64),
            (0x4c, 0x0040_5060),
        ]);
        let c = command(7, &fields);
        assert_eq!((c.to.0, c.from), (4, Some((3, 64))));
        assert_eq!(c.gamma, (table == 3).then_some(2));
        assert_eq!(c.from_rect, rect(0, 6, 4, 10));
        play(&card, &c, &places, &[rect(5, 5, 9, 9)]);
        assert_eq!(get(&card, &places.to, 4, 5), to);
        get(&card, &places.to, 8, 8)
    };
    let paper = 0xabff_ffff;
    // Nothing, all, and half of a colour.
    assert_eq!(write(3, paper, 0), paper);
    assert_eq!(write(3, paper, 0xffff_ffff), 0xab40_5060);
    let mixed = |to: u32, colour: u32, alpha: u32| {
        let bent = (to * to + 127) / 255;
        let sum = (bent * (255 - alpha) + colour * alpha + 127) / 255;
        f64::from(sum * 255).sqrt().round() as u32
    };
    let expected = 0xab00_0000 | mixed(255, 0x10, 0x80) << 16 | 0xff00 | mixed(255, 0x30, 0x10);
    assert_eq!(write(3, paper, 0x0080_0010), expected);
    // Without tables red counts for lighter text and green for darker one.
    assert_eq!(write(u32::MAX, paper, 0x00ff_0000), paper);
    assert_eq!(write(u32::MAX, paper, 0x0000_ff00), 0xab10_2030);
    assert_eq!(write(u32::MAX, 0xab00_0000, 0x00ff_0000), 0xab10_2030);
}

#[test]
fn a_full_buffer_goes_on_in_the_next() {
    let card = Card::default();
    let places = pair(&card, 0, 0);
    let mut fields = words(8, &rect(0, 0, 16, 16));
    fields.extend([(0x28, 9), (0x2c, 1)]);
    let c = command(2, &fields);
    let parts: Vec<_> = (0..16)
        .flat_map(|y| (0..16).map(move |x| rect(x, y, x + 1, y + 1)))
        .collect();
    let (mut next, mut buffers) = (0, 0);
    while next < parts.len() {
        let mut buffer = [0; 1001];
        let mut w = Writer::new(&mut buffer, BUFFER, PAGE).unwrap();
        let before = next;
        next = w.draw(&c, &places, &parts, next);
        assert!(next > before);
        let used = w.end();
        assert_eq!(run(&card, &buffer[..used]), next - before);
        buffers += 1;
    }
    assert!(buffers > 30);
    assert!((0..256).all(|i| get(&card, &places.to, i % 16, i / 16) == 9));
    assert!(Writer::new(&mut [0; LEAST_WORDS - 1], BUFFER, PAGE).is_none());
    let mut least = [0; LEAST_WORDS];
    let mut w = Writer::new(&mut least, BUFFER + 4, PAGE).unwrap();
    assert_eq!(w.draw(&c, &places, &parts[..1], 0), 1);
}

#[test]
fn what_cannot_be_read_is_refused() {
    assert_eq!(Command::read(&[1, 0, 0, 0]), None);
    let mut bytes = [0u8; 0x50];
    assert_eq!(Command::read(&bytes), None);
    bytes[4] = 0x51;
    assert_eq!(Command::read(&bytes), None);
    // An escape is skipped.
    bytes[0] = 5;
    bytes[4] = 0x18;
    assert_eq!(Command::read(&bytes), Some((0x18, None)));
    // Formats and layouts that the shader does not know.
    let other = |s: Shape| Place::new(&s, TO, 0).is_none();
    let known = window(16, 16, 0);
    assert!(other(Shape { format: 6, ..known }));
    assert!(other(Shape {
        samples: 4,
        ..known
    }));
    assert!(other(Shape {
        block: [0, 1],
        ..known
    }));
    assert!(Place::new(&known, 0, 0).is_none());
    // Rows that are longer than the memory.
    let p = Place::new(&staging(16, 16), TO, 4096).unwrap();
    assert!(p.holds(&rect(0, 0, 256, 1)));
    assert!(!p.holds(&rect(0, 0, 16, 2)));
    assert!(!p.holds(&rect(-1, 0, 16, 1)));
}
