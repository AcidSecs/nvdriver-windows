//! A bounded, read-only comparator for the ordinary 621.01 paging path.
//! Pipe verified device observations on stdin. Print aggregates and
//! relative differences only. See tools/compare_gpu_messages.md.
#[path = "compare_paging/methods.rs"]
mod methods;
#[path = "compare_paging/secondary.rs"]
mod secondary;
use nv_win_core::{
    channels::GpEntry,
    paging::{absolute_range, paired, DESCRIPTORS},
    scheduler::{
        copy::{Channel, Dispatch, Engine, Work},
        ring::{Controller, Event, Get, Ring},
        semaphore::{Layout, Topology},
    },
};
use std::io::{self, BufRead};

#[derive(Default)]
struct Mock {
    gp: Vec<u64>,
    payload: Vec<u32>,
    publications: Vec<u32>,
}
impl Controller for Mock {
    fn sample(&mut self, source: Get) -> u32 {
        // Input profile requires the observed tracking sentinel.
        assert_eq!(source, Get::Tracking);
        u32::MAX
    }
    fn issue(&mut self, event: Event) {
        match event {
            Event::Slot(_, GpEntry(v)) => self.gp.push(v),
            Event::Put(p) => self.publications.push(p),
            _ => {}
        }
    }
}

#[derive(Default, Debug)]
struct Summary {
    compared: usize,
    skipped: usize,
    descriptors: usize,
    consumed_markers: usize,
    methods: usize,
    groups_differ: usize,
    gp_differences: usize,
    word_differences: usize,
    first_gp: Option<usize>,
    first_word: Option<usize>,
}

fn differences<T: PartialEq>(a: &[T], b: &[T], first: &mut Option<usize>) -> usize {
    let mut n = 0;
    for i in 0..a.len().max(b.len()) {
        if a.get(i) != b.get(i) {
            first.get_or_insert(i);
            n += 1;
        }
    }
    n
}

fn compare(line: &str, total: &mut Summary) -> Option<()> {
    // Keep the control record separate from the observed command stream.
    let mut words = line.split_ascii_whitespace();
    let mut next = || words.next()?.parse::<u64>().ok();
    macro_rules! field {
        () => {
            u32::try_from(next()?).ok()?
        };
    }
    if field!() != 1 {
        return None;
    }
    let topology = Topology {
        nodes: field!(),
        engines: field!(),
        members: field!(),
    };
    let capacity_words = field!();
    let engine = Engine {
        role: field!(),
        class: field!(),
        flags: field!(),
        preferred: field!() == 1,
        bits: next()?,
        cap66: field!() == 1,
    };
    let channel = Channel {
        node: field!(),
        member: field!(),
        flags: field!(),
        registered_base: next()?,
        mapped_bytes: 4 * u64::from(capacity_words),
        reserved_target: next()?,
        reserved_count: field!(),
        tracking_base: Some(next()?),
    };
    let capacity = field!();
    let first = field!();
    let pb_base = next()?;
    let cursor = field!();
    let usable = field!();
    let seq = field!();
    let start = next()?;
    let end = start.checked_add(u64::from(field!()))?;
    let count = field!() as usize;
    if !(1..=DESCRIPTORS).contains(&count)
        || !(2..=1 << 20).contains(&capacity)
        || channel.reserved_count > capacity
        || channel.flags & 0x42 != 0x40
        || engine.flags & 0x10000 == 0
        || engine.flags & 0x4000 != 0
        || engine.bits & (1 << 61) != 0
        || cursor > usable
        || usable < 120
        || end > 1 << 40
        || end <= start
    {
        return None;
    }
    // Only already-consumed service entries are safe to project
    // out of a primary queue replay. Validate them before comparing
    // addresses. A marker may precede the submitted slice.
    const MASK: u64 = (1 << 40) - 1;
    let mut raw = Vec::with_capacity(count);
    let mut markers = 0;
    for _ in 0..count {
        let v = next()?;
        if paired::consumed(v, markers) {
            markers += 1;
            continue;
        }
        if v & (3 << 40 | 3) != 0
            || v >> 42 == 0
            || raw.last().is_some_and(|last: &u64| last & MASK >= v & MASK)
        {
            return None;
        }
        raw.push(v);
    }
    let range = absolute_range(&raw, start, end);
    let mut work = Vec::new();
    for &v in &raw[range] {
        let a = v & MASK;
        let size = (v >> 42) * 4;
        if a + size > end {
            return None;
        }
        work.push(GpEntry(v));
    }
    let actual_words = field!() as usize;
    if actual_words > 256 {
        return None;
    }
    let observed: Vec<u32> = (0..actual_words)
        .map(|_| Some(field!()))
        .collect::<Option<_>>()?;
    let actual_slots = field!() as usize;
    if actual_slots > capacity as usize {
        return None;
    }
    let slots: Vec<_> = (0..actual_slots).map(|_| next()).collect::<Option<_>>()?;
    if words.next().is_some() {
        return None;
    }

    let mut table = Layout::default();
    // The base portion is common to both vtables. The extension
    // retains these four targets.
    table
        .initialize(topology, capacity_words, engine.bits, None)
        .ok()?;
    let mut pb = [0; 128];
    let msg = channel
        .encode(
            engine,
            &table,
            Dispatch {
                sequence: seq,
                private_count: None,
                preamble_enabled: false,
                counter: None,
                padding: 0,
            },
            &mut pb,
        )
        .ok()?;
    let (pre, post) = msg.lengths();
    let mut device = Mock::default();
    let mut ring = Ring::new(channel.flags, capacity, first, first, capacity, true).ok()?;
    // E57E88 uses the 78h DWORD reservation for a zero inline size.
    let offset = if usable - cursor <= 120 { 0 } else { cursor };
    let address = pb_base.checked_add(4 * u64::from(offset))?;
    msg.issue(address, Work::Descriptors(&work))
        .ok()?
        .advance(&mut ring, &mut device)
        .ok()?;
    let expected = &pb[..(pre + post) as usize];
    let gp = differences(&device.gp, &slots, &mut total.first_gp);
    let methods = differences(expected, &observed, &mut total.first_word);
    total.compared += 1;
    total.consumed_markers += markers as usize;
    total.groups_differ += usize::from(gp + methods > 0);
    total.gp_differences += gp;
    total.word_differences += methods;
    total.descriptors += slots.len();
    total.methods += observed.len();
    Some(())
}

fn main() -> io::Result<()> {
    let mut totals = Summary::default();
    let mut work = methods::Report::default();
    let mut service = secondary::Secondary::default();
    for row in io::stdin().lock().lines() {
        let line = row?;
        if line.split_ascii_whitespace().next() == Some("5") {
            if service.compare(&line).is_none() {
                service.rejected += 1;
            }
        } else if matches!(line.split_ascii_whitespace().next(), Some("2" | "3" | "4")) {
            if work.row(&line).is_none() {
                work.rejected += 1;
            }
        } else if compare(&line, &mut totals).is_none() {
            totals.skipped += 1;
        }
    }
    println!("{totals:?} {work:?} {service:?}");
    if service.failed()
        || work.failed()
        || totals.compared == 0
        || totals.skipped > 0
        || totals.groups_differ > 0
    {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A 364-byte span with 128 bytes of staged data. Independent
    // synthetic addresses and receipt at the command-buffer wrap.
    fn sample() -> Vec<u64> {
        let mut line = vec![
            1,
            17,
            1,
            1,
            16384,
            0x1d,
            0xcab5,
            0x1020e,
            1,
            (1 << 25) | (1 << 45),
            1,
            12,
            0,
            0xed,
            0x30000000,
            0x15000000,
            96,
            0x1fffff80,
            16384,
            16382,
            0x20000000,
            10080,
            10176,
            1,
            0x400000,
            364,
            3,
            0x400000400080,
            0x5800004000c0,
            0x540000400118,
            28,
            0x20050017,
            0x30000180,
            0,
            0,
            0,
            0x1003,
            0x20050017,
            0x30000500,
            0,
            1,
            0,
            1,
            0x20050017,
            0x300003f0,
            0,
            0xfeed,
            0,
            0x1000,
            0x2001801e,
            1,
            0x2001800d,
            0x28000000,
            0x20038090,
            0,
            0x30000180,
            1,
            0x200180c0,
            0x4c,
            102,
            0x580020000000,
            1 << 63,
        ];
        line.extend([0x040015000000; 96]);
        line.extend([
            0x400000400080,
            0x5800004000c0,
            0x540000400118,
            0x180020000058,
        ]);
        line
    }
    fn run(data: &[u64]) -> Option<Summary> {
        let mut s = Summary::default();
        compare(
            &data
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            &mut s,
        )?;
        Some(s)
    }
    #[test]
    fn consumed_markers_do_not_change_gp_order_or_authorize_other_tags() {
        let mut data = sample();
        data[26] += 2;
        data.insert(28, 0x2308_0000_0000);
        data.insert(30, 0x2308_0000_0001);
        let summary = run(&data).unwrap();
        assert_eq!((summary.consumed_markers, summary.groups_differ), (2, 0));
        for bad in [
            0x1308_0000_0000,
            0x2308_0000_0001,
            0x2307_0000_0000,
            0x2308_0000_0007,
            0x2308_8000_0000,
            0x2388_0000_0000,
        ] {
            data[28] = bad;
            assert!(run(&data).is_none());
        }
        data[28] = 0x2308_0000_0000;
        data.swap(27, 29);
        assert!(run(&data).is_none());
    }

    #[test]
    fn detects_each_changed_opcode_target_and_descriptor() {
        let mut line = sample();
        let s = run(&line).unwrap();
        assert_eq!(
            (s.compared, s.descriptors, s.methods, s.groups_differ),
            (1, 102, 28, 0)
        );
        let first = line.len() - 102;
        for i in 0..102 {
            line[first + i] ^= 4;
            let s = run(&line).unwrap();
            line[first + i] ^= 4;
            assert_eq!(
                (s.first_gp, s.gp_differences, s.groups_differ),
                (Some(i), 1, 1)
            );
        }
        for i in 0..28 {
            let at = first - 29 + i;
            line[at] ^= 1;
            let s = run(&line).unwrap();
            line[at] ^= 1;
            assert_eq!(
                (s.first_word, s.word_differences, s.groups_differ),
                (Some(i), 1, 1)
            );
        }
        for n in 0..line.len() {
            assert!(run(&line[..n]).is_none());
        }
    }
}
