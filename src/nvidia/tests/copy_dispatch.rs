use nv_win_core::{
    channels::GpEntry,
    scheduler::{
        copy::{Channel, Dispatch, Engine, Work},
        ring::{Controller, Event, Get, Ring, RingError},
        semaphore::{Layout, Topology},
    },
};

fn setup() -> (Engine, Channel, Dispatch, Layout) {
    // Captured geometry, synthetic registered VA aliases. Nothing in
    // this fixture advances either progress semaphore.
    let engine = Engine {
        role: 0x1d,
        class: 0xcab5,
        flags: 0x1020e,
        preferred: true,
        bits: (1 << 19) | (1 << 25) | (1 << 45),
        cap66: true,
    };
    let channel = Channel {
        node: 12,
        member: 0,
        flags: 0xed,
        registered_base: 0x1234abc000,
        mapped_bytes: 65536,
        reserved_target: 0x7699234000,
        reserved_count: 96,
        tracking_base: Some(0x12d0000080),
    };
    let dispatch = Dispatch {
        sequence: 1,
        private_count: Some(0),
        preamble_enabled: true,
        counter: None,
        padding: 0,
    };
    let mut layout = Layout::default();
    layout
        .initialize(
            Topology {
                nodes: 17,
                engines: 1,
                members: 1,
            },
            16384,
            engine.bits,
            None,
        )
        .unwrap();
    (engine, channel, dispatch, layout)
}
#[derive(Default)]
struct Sink {
    operations: Vec<Event>,
    polls: Vec<u32>,
}
impl Controller for Sink {
    fn sample(&mut self, g: Get) -> u32 {
        self.operations.push(Event::Sample(g));
        self.polls.pop().unwrap_or(u32::MAX)
    }
    fn issue(&mut self, v: Event) {
        self.operations.push(v);
    }
}
#[test]
fn one_descriptor_621_profile() {
    let (e, c, d, t) = setup();
    let mut words = [0xaaaabbbb; 32];
    let messages = c.encode(e, &t, d, &mut words).unwrap();
    assert_eq!(messages.lengths(), (22, 6));
    assert_eq!(
        words,
        [
            0x20050017, 0x34abc180, 0x12, 0, 0, 0x1003, 0x20050017, 0x34abc500, 0x12, 1, 0, 1,
            0x20050017, 0x34abc3f0, 0x12, 0xfeed, 0, 0x1000, 0x2001801e, 1, 0x2001800d, 0x28000000,
            0x20038090, 0x12, 0x34abc180, 1, 0x200180c0, 0x4c, 0xaaaabbbb, 0xaaaabbbb, 0xaaaabbbb,
            0xaaaabbbb,
        ]
    );
    for direct in [true, false] {
        let mut ring = Ring::new(c.flags, 16384, 0, 0, 16384, true).unwrap();
        let mut io = Sink::default();
        let gp = [GpEntry((84 << 40) | 0x400000)];
        let w = if direct {
            Work::Direct(&gp)
        } else {
            Work::Descriptors(&gp)
        };
        let mut issue = messages.issue(0x20000000, w).unwrap();
        assert_eq!(issue.advance(&mut ring, &mut io), Ok((98, 99)));
        assert_eq!((ring.staged(), ring.published()), (100, 100));
        let mut slots = vec![];
        let mut puts = vec![];
        for event in &io.operations {
            match *event {
                Event::Put(p) => puts.push(p),
                Event::Slot(i, GpEntry(v)) => {
                    assert_eq!(i as usize, slots.len());
                    slots.push(v);
                }
                _ => {}
            }
        }
        assert_eq!(
            puts,
            if direct {
                vec![1, 99, 100]
            } else {
                vec![1, 100]
            }
        );
        assert_eq!(slots.len(), 100);
        assert_eq!(slots[..2], [0x580020000000, 1 << 63]);
        assert_eq!(slots[2..98], [0x47699234000; 96]);
        assert_eq!(slots[98..], [0x540000400000, 0x180020000058]);
        let n = io.operations.len();
        assert_eq!(issue.advance(&mut ring, &mut io), Ok((98, 99)));
        assert_eq!(io.operations.len(), n);
    }
}

#[test]
fn pause_after_prefix_preserves_ownership_across_wrap() {
    let (e, c, d, t) = setup();
    let mut words = [0; 28];
    let m = c.encode(e, &t, d, &mut words).unwrap();
    let mut issue = m.issue(0x100000, Work::Descriptors(&[])).unwrap();
    let mut q = Ring::new(c.flags, 128, 126, 126, 128, true).unwrap();
    let mut io = Sink {
        polls: vec![85, 85],
        ..Sink::default()
    };
    assert_eq!(issue.advance(&mut q, &mut io), Err(RingError::Pending));
    assert_eq!((q.staged(), q.published()), (0, 127));
    assert_eq!(issue.advance(&mut q, &mut io), Ok((96, 96)));
    assert_eq!(q.published(), 97);
    assert_eq!(
        io.operations
            .iter()
            .filter(|e| matches!(e, Event::Doorbell))
            .count(),
        2
    );
    assert_eq!(
        io.operations
            .iter()
            .filter(|e| matches!(e, Event::Slot(..)))
            .count(),
        99
    );
}

#[test]
fn route_and_capacity_rejections_do_not_issue_prefix() {
    let (e, c, d, t) = setup();
    let mut words = [0x555; 28];
    for wrong in [
        Engine {
            preferred: false,
            ..e
        },
        Engine { class: 0xce97, ..e },
        Engine { flags: 0, ..e },
        Engine { bits: 1 << 61, ..e },
    ] {
        assert!(c.encode(wrong, &t, d, &mut words).is_err());
    }
    assert!(c.encode(e, &t, d, &mut words[..27]).is_err());
    assert!(Channel { member: 1, ..c }
        .encode(e, &t, d, &mut words)
        .is_err());
    assert!(Channel {
        registered_base: u64::MAX - 20,
        ..c
    }
    .encode(e, &t, d, &mut words)
    .is_err());
    assert_eq!(words, [0x555; 28]);
}
