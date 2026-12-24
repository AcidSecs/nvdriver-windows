//! Questions to GSP-RM that need several records.
//!
//! A message has room for 64 KiB, and `nv_rs_core` cuts a longer one into at most three. `nvapi64.dll` asks for the state of the power
//! policies with 60ef8h bytes, and those are seven. The order is that of `_issueRpcLarge` in the rpc.c of NVIDIA's open kernel
//! modules: first every record of the question, each with a sequence number of its own, then those of the answer.

use super::gsp_rpc::func::CONTINUATION_RECORD;

/// The transport remembers so many answers that come too late.
pub const MOST_RECORDS: usize = 8;

/// The queues to and from GSP-RM.
pub trait Records {
    /// The next sequence number.
    fn next_number(&mut self) -> u32;
    fn send(&mut self, function: u32, payload: &[u8], number: u32) -> Result<(), i32>;
    /// Waits for the answer with this number and puts as much of it as fits into `room`. Returns the result of the call and the bytes
    /// of the record. When it fails, it has forgotten the answer itself.
    fn receive(&mut self, function: u32, number: u32, room: &mut [u8])
        -> Result<(u32, usize), i32>;
    /// Nobody waits for this answer any more.
    fn forget(&mut self, function: u32, number: u32);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// Nothing was sent.
    TooLong,
    /// The error, and whether GSP-RM has a part of the question.
    Send(i32, bool),
    Receive(i32),
    /// The answer needs so many bytes.
    NoRoom(usize),
}

/// How many records a question needs.
pub fn records(len: usize, max_payload: usize) -> Option<usize> {
    let records = len.max(1).checked_next_multiple_of(max_payload)? / max_payload;
    (records <= MOST_RECORDS).then_some(records)
}

/// Sends the first `len` bytes of `buf` with up to `max_payload` bytes a record and puts the answer in their place. Returns the
/// result of the call and the bytes of the answer.
#[inline(never)]
pub fn ask<T: Records>(
    io: &mut T,
    function: u32,
    buf: &mut [u8],
    len: usize,
    max_payload: usize,
) -> Result<(u32, usize), Failure> {
    let records = records(len, max_payload)
        .filter(|_| len <= buf.len())
        .ok_or(Failure::TooLong)?;
    let name = |k| {
        if k == 0 {
            function
        } else {
            CONTINUATION_RECORD
        }
    };
    let mut first = 0;
    for k in 0..records {
        let number = io.next_number();
        if k == 0 {
            first = number;
        }
        let part = k * max_payload..len.min((k + 1) * max_payload);
        if let Err(e) = io.send(name(k), &buf[part], number) {
            for j in 0..k {
                io.forget(name(j), first.wrapping_add(j as u32));
            }
            return Err(Failure::Send(e, k > 0));
        }
    }

    let (mut k, mut got) = (0, 0);
    let end = loop {
        let number = first.wrapping_add(k as u32);
        let (result, n) = match io.receive(name(k), number, &mut buf[got..]) {
            Ok(record) => record,
            Err(e) => break Err(Failure::Receive(e)),
        };
        if n > buf.len() - got {
            break Err(Failure::NoRoom(got.saturating_add(n)));
        }
        got += n;
        k += 1;
        // The answer is as long as the question, or it ends with a record that is not full.
        if got >= len || n < max_payload || k == records {
            break Ok((result, got));
        }
    };
    let k = if end.is_ok() { k } else { k + 1 };
    for j in k..records {
        io.forget(name(j), first.wrapping_add(j as u32));
    }
    end
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    /// GSP-RM that adds one to every byte of a question.
    #[derive(Default)]
    struct Firmware {
        number: u32,
        records: Vec<(u32, u32, Vec<u8>)>,
        /// There is no room for this record, or no answer to this one.
        full_at: Option<usize>,
        silent_at: Option<usize>,
        /// The answer to this one is shorter or longer by some bytes.
        other_length: Option<(usize, isize)>,
        answered: usize,
        forgotten: Vec<u32>,
    }

    impl Records for Firmware {
        fn next_number(&mut self) -> u32 {
            self.number += 1;
            self.number
        }
        fn send(&mut self, function: u32, payload: &[u8], number: u32) -> Result<(), i32> {
            if self.full_at == Some(self.records.len()) {
                return Err(-110);
            }
            self.records.push((function, number, payload.to_vec()));
            Ok(())
        }
        fn receive(
            &mut self,
            function: u32,
            number: u32,
            room: &mut [u8],
        ) -> Result<(u32, usize), i32> {
            let k = self.answered;
            if self.silent_at == Some(k) {
                return Err(-110);
            }
            let (f, n, payload) = &self.records[k];
            assert_eq!((*f, *n), (function, number));
            self.answered += 1;
            for (to, from) in room.iter_mut().zip(payload) {
                *to = from.wrapping_add(1);
            }
            let more = self
                .other_length
                .map_or(0, |(at, more)| if at == k { more } else { 0 });
            Ok((0, payload.len().wrapping_add_signed(more)))
        }
        fn forget(&mut self, _function: u32, number: u32) {
            self.forgotten.push(number);
        }
    }

    #[test]
    fn a_question_of_seven_records() {
        let question: Vec<u8> = (0..0x6_0f10usize)
            .map(|i| (i * 7 + i / 251) as u8)
            .collect();
        let (mut gsp, mut buf) = (Firmware::default(), question.clone());
        buf.resize(0x6_2000, 0x55);
        let answer = ask(&mut gsp, 0x4c, &mut buf, question.len(), 0xffb0);
        assert_eq!(answer, Ok((0, question.len())));
        assert!((question.iter().zip(&buf)).all(|(q, a)| *a == q.wrapping_add(1)));
        assert!(buf[question.len()..].iter().all(|b| *b == 0x55));
        let functions: Vec<u32> = gsp.records.iter().map(|r| r.0).collect();
        assert_eq!(functions, [0x4c, 0x47, 0x47, 0x47, 0x47, 0x47, 0x47]);
        let numbers: Vec<u32> = gsp.records.iter().map(|r| r.1).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 7]);
        assert!(gsp.forgotten.is_empty());
    }

    #[test]
    fn what_is_too_long_is_not_sent() {
        let (mut gsp, mut buf) = (Firmware::default(), vec![0u8; 0x100]);
        for (len, max) in [(0x101, 0x40), (0x100, 0x1f), (0x100, 0)] {
            let answer = ask(&mut gsp, 0x4c, &mut buf, len, max);
            assert_eq!(answer, Err(Failure::TooLong));
        }
        assert!(gsp.records.is_empty() && gsp.number == 0);
        assert_eq!(ask(&mut gsp, 0x4c, &mut buf, 0x100, 0x20), Ok((0, 0x100)));
        assert_eq!(gsp.records.len(), MOST_RECORDS);
        // Nothing in it is a question, too.
        assert_eq!(records(0, 0x20), Some(1));
        assert_eq!([0x20, 0x21].map(|n| records(n, 0x20)), [Some(1), Some(2)]);
    }

    #[test]
    fn answers_that_nobody_waits_for() {
        let run = |gsp: &mut Firmware| ask(gsp, 0x4c, &mut [0u8; 0x100], 0x100, 0x40);
        // No room for the fourth record: GSP-RM may still answer the three before it.
        let mut gsp = Firmware {
            full_at: Some(3),
            ..Default::default()
        };
        assert_eq!(run(&mut gsp), Err(Failure::Send(-110, true)));
        assert_eq!(gsp.forgotten, [1, 2, 3]);
        let mut gsp = Firmware {
            full_at: Some(0),
            ..Default::default()
        };
        assert_eq!(run(&mut gsp), Err(Failure::Send(-110, false)));
        assert!(gsp.forgotten.is_empty());
        // The second answer does not come: the transport forgets that one itself.
        let mut gsp = Firmware {
            silent_at: Some(1),
            ..Default::default()
        };
        assert_eq!(run(&mut gsp), Err(Failure::Receive(-110)));
        assert_eq!(gsp.forgotten, [3, 4]);
        // A record that is not full is the last one, and one that is too long has no room.
        let mut gsp = Firmware {
            other_length: Some((1, -8)),
            ..Default::default()
        };
        assert_eq!(run(&mut gsp), Ok((0, 0x78)));
        assert_eq!(gsp.forgotten, [3, 4]);
        let mut gsp = Firmware {
            other_length: Some((3, 8)),
            ..Default::default()
        };
        assert_eq!(run(&mut gsp), Err(Failure::NoRoom(0x108)));
        assert!(gsp.forgotten.is_empty());
    }
}
