extern crate std;
use super::*;
use std::vec::Vec;

fn put(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// A compute queue as 621.47 asks for it.
fn request() -> Vec<u8> {
    let mut data = std::vec![0; QueueRequest::BYTES];
    for (at, value) in [
        (0, SIGNATURE),
        (4, 0x1_0000),
        (8, 0xb4),
        (0x10, 0xe02),
        (0x18, 0x0827_b000),
        (0x20, 0x1_0000),
    ] {
        put(&mut data, at, value);
    }
    data
}

#[test]
fn a_queue_brings_its_ring() {
    let expected = QueueRequest {
        ring: 0x0827_b000,
        entries: 0x2000,
        subcontext: 2,
    };
    assert_eq!(QueueRequest::read(&request(), 12), Some(expected));
}

#[test]
fn a_ring_the_card_cannot_have_is_refused() {
    for (at, value) in [
        (0, 0),
        (8, 0xb0),
        (0x10, 0x602),
        (0x10, 0x141),
        (0x10, 0x841),
        (0x18, 0),
        (0x18, 0x0827_b008),
        (0x20, 0),
        (0x20, 0x1_1000),
    ] {
        let mut data = request();
        put(&mut data, at, value);
        assert_eq!(QueueRequest::read(&data, 12), None, "{at:x} = {value:x}");
    }
    assert_eq!(QueueRequest::read(&request()[..0xb0], 12), None);
}

#[test]
fn the_answer_is_that_of_stock() {
    let mut data = request();
    let answer = QueueAnswer {
        queue: 0x5472_b071,
        group: 0x72,
        channel: 0x74,
        entries: 0x2000,
        in_flight: 12,
    };
    answer.write(&mut data);
    let words: Vec<u32> = (0x40..0x5c).step_by(4).map(|at| word(&data, at)).collect();
    assert_eq!(
        words,
        [0x5472_b071, 0, 0x72, 0x74, 0x2aa, u32::MAX, u32::MAX]
    );
    let mut copy = request();
    QueueAnswer {
        in_flight: 32,
        ..answer
    }
    .write(&mut copy);
    assert_eq!(word(&copy, 0x50), 0x100);
    // 621.47 has its page for ray tracing at 4 GiB.
    let page = u64::from(word(&data, 0x60)) << 32 | u64::from(word(&data, 0x5c));
    assert_eq!(page, crate::mmu::RAY_TRACING_PAGE);
    assert_eq!(
        QueueRequest::read(&data, 12),
        QueueRequest::read(&request(), 12),
        "the request stays"
    );
}

/// The first job of a compute queue with its two companions.
fn job() -> Vec<u8> {
    let mut data = std::vec![0; 0x180];
    for (at, value) in [
        (0, SIGNATURE),
        (4, 0x1_0000),
        (0xc, 0x180),
        (0x78, 0x15),
        (0x7c, 0x049f_0000),
        (0x8c, 0x71),
        (0x90, 7),
        (0x94, 2),
        (0x98, 0x11),
        (0x9c, 0x045b_0000),
        (0xac, 0x73),
        (0xb0, 3),
        (0xb4, 0xf),
        (0xb8, 0x045a_0000),
        (0xc8, 0x72),
        (0xcc, 1),
        (0x178, 0x50),
    ] {
        put(&mut data, at, value);
    }
    data
}

#[test]
fn a_job_may_go_to_several_rings() {
    let data = job();
    let Some(Job::Started(job)) = Job::read(&data) else {
        panic!();
    };
    let kicks: Vec<_> = job
        .kicks()
        .map(|k| (k.put, k.channel, k.count, k.first(0x2000)))
        .collect();
    assert_eq!(
        kicks,
        [
            (0x15, 0x71, 7, Some(14)),
            (0x11, 0x73, 3, Some(14)),
            (0xf, 0x72, 1, Some(14)),
        ]
    );
}

#[test]
fn a_job_may_go_on_in_another_ring() {
    let mut data = job();
    for (at, value) in [(0x80, 0x12), (0x84, 0x7700_0012), (0x88, 4)] {
        put(&mut data, at, value);
    }
    let Some(Job::Started(job)) = Job::read(&data) else {
        panic!();
    };
    let next = RingChange {
        token: 0x7700_0012,
        ring: 0x12_049f_0000,
        put: 4,
    };
    let kicks: Vec<_> = job.kicks().map(|k| (k.put, k.next)).collect();
    assert_eq!(kicks, [(0x15, Some(next)), (0x11, None), (0xf, None)]);
}

#[test]
fn without_the_flag_there_are_no_others() {
    let mut data = job();
    put(&mut data, 0x178, 0x10);
    let Some(Job::Started(job)) = Job::read(&data) else {
        panic!();
    };
    assert_eq!(job.kicks().count(), 1);
}

#[test]
fn cuda_has_the_number_of_entries_in_another_place() {
    let mut data = job();
    put(&mut data, 0x90, 0);
    put(&mut data, 0xb0, 0);
    put(&mut data, 0x14, 5);
    let Some(Job::Started(job)) = Job::read(&data) else {
        panic!();
    };
    let counts: Vec<_> = job.kicks().map(|k| k.count).collect();
    assert_eq!(counts, [5, 5, 1]);
}

#[test]
fn a_job_that_makes_no_sense_is_refused() {
    for (at, value) in [(0, 0), (0xc, 0x100), (0x94, 8), (0x178, 0x40)] {
        let mut data = job();
        put(&mut data, at, value);
        assert_eq!(Job::read(&data), None, "{at:x} = {value:x}");
    }
    assert_eq!(Job::read(&job()[..0x17c]), None);
}

#[test]
fn the_kernel_puts_listed_entries_into_the_ring() {
    let mut data = std::vec![0; 0x180];
    put(&mut data, 0, SIGNATURE);
    put(&mut data, 0xc, 0x180);
    assert_eq!(Job::read(&data), Some(Job::Listed(&[])));
    put(&mut data, 0x14, 3);
    assert_eq!(Job::read(&data), None, "they are not there");
    let entries = [0x0000_3001_0022_3080u64, 0, 0x0000_2801_0023_2080];
    data.extend(entries.iter().flat_map(|e| e.to_le_bytes()));
    let Some(Job::Listed(list)) = Job::read(&data) else {
        panic!();
    };
    let words: Vec<u64> = listed(list).map(|e| e.0).collect();
    assert_eq!(words, [entries[0], entries[2]]);
}

#[test]
fn direct3d_9_leaves_its_list_in_memory() {
    let mut data = std::vec![0; 0x180];
    for (at, value) in [(0, SIGNATURE), (4, 0x1_0000), (0xc, 0x180), (0x14, 2)] {
        put(&mut data, at, value);
    }
    put(&mut data, 0x18, 0x1555);
    put(&mut data, 0x1c, 0x8002_0000);
    let list = 0x8002_0000;
    assert_eq!(Job::read(&data), Some(Job::InMemory { list, count: 2 }));
    put(&mut data, 0x14, 0);
    assert_eq!(Job::read(&data), None);
    put(&mut data, 0x14, 2);
    put(&mut data, 0x20, 0x100);
    assert_eq!(Job::read(&data), None);
}

#[test]
fn the_card_copies_a_list_around_the_end_of_the_ring() {
    let copy = ListCopy {
        list: 0x12_8002_0000,
        count: 5,
        ring: 0xff_cf60_0000,
        entries: 0x1000,
        at: 0x100,
        semaphore: 0xff_cf60_bff0,
        value: 7,
    };
    let mut words = [0; ListCopy::WORDS];
    let n = copy.write(&mut words);
    assert_eq!(words[..5], [0x2002_8104, 40, 40, 0x2001_8107, 1]);
    let launch = [
        0x2001_8106,
        5,
        0x2004_8100,
        0x12,
        0x8002_0000,
        0xff,
        0xcf60_0800,
        0x2001_80c0,
        0x586,
    ];
    assert_eq!(words[12..21], launch);
    let (high, low) = (0xff, 0xcf60_bff0);
    let release = [0x2003_8090, high, low, 7, 0x2001_80c0, 0xc];
    assert_eq!(words[21..27], release);
    assert_eq!(words[27..n], [0x2005_0017, low, high, 7, 0, 0]);
    let split = ListCopy { at: 0xffd, ..copy };
    let n = split.write(&mut words);
    assert_eq!(words[13], 3);
    assert_eq!(words[17..19], [0xff, 0xcf60_7fe8]);
    assert_eq!(
        words[21..28],
        [
            0x2001_8106,
            2,
            0x2004_8100,
            0x12,
            0x8002_0018,
            0xff,
            0xcf60_0000
        ]
    );
    assert!(n <= ListCopy::WORDS);
    assert_eq!(ListCopy::needs(2, 8), Some(13));
    assert_eq!(ListCopy::needs(u32::MAX, 8), None);
}

#[test]
fn a_queue_without_a_ring_gets_one_of_the_kernel() {
    let mut data = request();
    put(&mut data, 0x10, 0x100);
    put(&mut data, 0x18, 0);
    put(&mut data, 0x20, 0);
    let made = QueueRequest {
        ring: 0,
        entries: QueueRequest::KERNEL_ENTRIES,
        subcontext: 0,
    };
    assert_eq!(QueueRequest::read(&data, 12), Some(made));
}

#[test]
fn a_ring_of_the_kernel_holds_the_jobs_a_program_asks_for() {
    // Direct3D 9 asks for 0x1000 entries. 621.47 makes a ring of 512 KiB then and answers 0x1555.
    let mut data = request();
    put(&mut data, 0x10, 0x100);
    put(&mut data, 0x14, 0x1000);
    assert_eq!(QueueRequest::read(&data, 12).unwrap().entries, 0x1_0000);
    assert_eq!(0x1_0000 / 12, 0x1555);
    let entries = QueueRequest::kernel_entries;
    assert_eq!(entries(0x155, 12), 0x1000);
    assert_eq!(entries(0x156, 12), 0x4000);
    assert_eq!(entries(0x1000, 32), 0x4_0000);
    assert_eq!(entries(u32::MAX, 12), 0x4_0000);
    assert_eq!(entries(u32::MAX, 32), 0x8_0000);
}

#[test]
fn a_job_starts_before_the_end_of_the_ring() {
    let kick = |put, count| Kick {
        put,
        count,
        ..Kick::default()
    };
    assert_eq!(kick(0x2d, 10).first(0x2000), Some(0x23));
    assert_eq!(kick(4, 10).first(0x2000), Some(0x1ffa));
    assert_eq!(kick(0x2000, 1).first(0x2000), None);
    assert_eq!(kick(5, 0x2000).first(0x2000), None);
    assert_eq!(kick(5, 0).first(0x2000), None);
}

#[test]
fn the_end_of_a_job_of_the_kernel() {
    let mut out = [u32::MAX; END_WORDS];
    assert_eq!(end_of_job(0x12_3456_7890, 7, 0x100, &mut out), 8);
    let words = [
        0x2002_06c0,
        0x12,
        0x3456_7890,
        0x2002_06c2,
        7,
        0x1000_f010,
        0x2001_06c3,
        0xf003,
    ];
    assert_eq!(out[..8], words);
    // It never ends at the edge of a page.
    assert_eq!(end_of_job(0x1000, 7, 0x5fe0, &mut out), 10);
    assert_eq!(out[8..], [0, 0]);
    assert_eq!(end_of_job(0x1000, 7, 0x5fe4, &mut out), 8);
    assert!(LEAST_ROOM as usize >= END_WORDS * 4);
}

#[test]
fn a_program_says_where_a_copy_goes() {
    let data = |bytes: usize, place: [u32; 2]| {
        let mut data = std::vec![0; bytes];
        let header = [(0, SIGNATURE), (4, 1 << 16), (8, bytes as u32), (0xc, 7)];
        for (at, value) in header
            .into_iter()
            .chain([(bytes - 8, place[0]), (bytes - 4, place[1])])
        {
            put(&mut data, at, value);
        }
        data
    };
    assert_eq!(place_of_copy(&[]), Ok(None));
    assert_eq!(place_of_copy(&data(0x1c, [1, 0x20])), Ok(None));
    assert_eq!(place_of_copy(&data(0xc7, [1, 0x20])), Ok(Some(0x20)));
    assert_eq!(place_of_copy(&data(0xc7, [0, 0x20])), Ok(None));
    assert_eq!(place_of_copy(&data(0x40, [1, 0x20])), Err(BadData));
    for at in [0, 4, 8, 0xc] {
        let mut bad = data(0xc7, [1, 0x20]);
        put(&mut bad, at, 0);
        assert_eq!(place_of_copy(&bad), Err(BadData), "{at:x}");
    }
}

#[test]
fn the_kernel_never_goes_back_in_a_ring() {
    assert_eq!(next_entry(5, None, 0x100), Some(5));
    assert_eq!(next_entry(5, Some(0x20), 0x100), Some(0x20));
    assert_eq!(next_entry(0xf0, Some(4), 0x100), Some(4));
    assert_eq!(next_entry(0x20, Some(5), 0x100), Some(0x20));
    assert_eq!(next_entry(5, Some(0x85), 0x100), Some(5));
    assert_eq!(next_entry(5, Some(0x100), 0x100), None);
}
