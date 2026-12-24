//! Jobs that Windows has taken back from a node while the GPU has them.
//!
//! When another program shall have a node, Windows asks for it (`DxgkDdiPreemptCommand`). The driver takes the programs that run
//! there off the card and answers ([`super::leave`]), and `dxgmms2` takes back every packet behind the last one that was
//! reported. Later it sends them again, each with a new fence and with the flag `Resubmission`, those of one context in their
//! old order.
//!
//! The GPU has not forgotten these jobs: a compute shader goes on at the instruction where it was stopped, and what stood behind
//! it in the ring of its channel is still there. A packet that comes again must not be handed over a second time. This list
//! keeps its record, with what the GPU has made of it and the number that it writes when the job ends.
//!
//! Pure logic. The caller owns the records of the node as well.

use super::{Fault, SubmissionRecord};

/// Windows has at most 16 packets of a node in the hands of the driver, but it may take back those of one program after those of
/// another one before it sends the first ones again.
pub const PLACES: usize = 128;

/// All zero is an empty list. Too big for the stack: use [`Self::clear`].
pub struct TakenBack {
    used: usize,
    /// A place without a mark is free.
    records: [SubmissionRecord; PLACES],
}

impl Default for TakenBack {
    fn default() -> Self {
        Self::new()
    }
}

/// Where the program of a channel is, as far as the driver knows. All zero is on the card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum Place {
    #[default]
    OnCard = 0,
    /// It stands still, and all that its jobs have written is there.
    Off = 1,
    /// It has work again, and a thread brings it back. It may run at any moment.
    ComesBack = 2,
}

impl Place {
    pub fn from_word(word: u32) -> Self {
        match word {
            1 => Self::Off,
            2 => Self::ComesBack,
            _ => Self::OnCard,
        }
    }
}

/// `job` ends behind `other`.
fn behind(job: u32, other: u32) -> bool {
    (job.wrapping_sub(other) as i32) > 0
}

impl TakenBack {
    pub const fn new() -> Self {
        Self {
            used: 0,
            records: [SubmissionRecord::new(0, 0, 0, false); PLACES],
        }
    }

    pub fn clear(&mut self) {
        self.used = 0;
        for record in &mut self.records {
            record.mark = 0;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.used == 0
    }

    /// How many more there is room for.
    pub fn room(&self) -> usize {
        PLACES - self.used
    }

    /// Remembers a job. False: it has no mark, or there is no place.
    pub fn put(&mut self, record: &SubmissionRecord) -> bool {
        if record.mark == 0 {
            return false;
        }
        let Some(place) = self.records.iter_mut().find(|r| r.mark == 0) else {
            return false;
        };
        *place = *record;
        self.used += 1;
        true
    }

    fn of(&mut self, context: u32) -> impl Iterator<Item = &mut SubmissionRecord> {
        let places = if self.used == 0 { 0 } else { PLACES };
        self.records[..places]
            .iter_mut()
            .filter(move |r| r.mark != 0 && r.context == context)
    }

    /// The packet comes again: takes its record out of the list, the oldest one should there be several.
    pub fn take(&mut self, context: u32, mark: u64) -> Option<SubmissionRecord> {
        let place = self.of(context).filter(|r| r.mark == mark).reduce(|a, b| {
            if behind(a.job, b.job) {
                b
            } else {
                a
            }
        })?;
        let record = *place;
        place.mark = 0;
        self.used -= 1;
        Some(record)
    }

    /// The channel of `context` has finished everything up to number `job`.
    pub fn done_to(&mut self, context: u32, job: u32) {
        for record in self.of(context) {
            if !behind(record.job, job) {
                record.finished = true;
            }
        }
    }

    /// The channel of `context` is dead: its oldest job here that has not ended is the one that failed.
    pub fn fail(&mut self, context: u32, fault: Fault) -> Option<u32> {
        let record = self.of(context).filter(|r| !r.finished).reduce(|a, b| {
            if behind(a.job, b.job) {
                b
            } else {
                a
            }
        })?;
        record.finished = true;
        record.fault = Some(fault);
        Some(record.fence)
    }

    /// The channels of these contexts are gone, but not the contexts: their jobs have failed when Windows sends them again.
    pub fn lose(&mut self, contexts: impl Fn(u32) -> bool) {
        for r in &mut self.records {
            if r.mark != 0 && !r.finished && contexts(r.context) {
                r.finished = true;
                r.fault = Some(Fault::default());
            }
        }
    }

    /// The context is gone, and Windows sends none of its packets again.
    pub fn forget(&mut self, context: u32) {
        let mut gone = 0;
        for record in self.of(context) {
            record.mark = 0;
            gone += 1;
        }
        self.used -= gone;
    }

    /// Whether the end of a job of `context` may be reported. Not while the GPU works for it on a job that Windows has not sent
    /// again: as soon as Windows knows of no work for a program, it may move its memory.
    pub fn may_report(&self, context: u32, place: Place) -> bool {
        self.used == 0 || place == Place::Off || !self.is_open(context)
    }

    /// The GPU has a job of `context` that Windows has not sent again.
    fn is_open(&self, context: u32) -> bool {
        self.records
            .iter()
            .any(|r| r.mark != 0 && r.context == context && !r.finished)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::super::leave::{Leave, Stage, Step, PATIENCE_US};
    use super::super::{Tracking, DEFAULT_IN_FLIGHT};
    use super::*;
    use std::boxed::Box;
    use std::collections::{BTreeSet, VecDeque};
    use std::vec::Vec;

    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n
        }
        fn one_in(&mut self, n: usize) -> bool {
            self.below(n) == 0
        }
    }

    /// A packet of a program. `mark` is its private data for the driver.
    #[derive(Clone, Copy)]
    struct Packet {
        mark: u64,
        again: bool,
    }

    enum InHand {
        Job(usize, u64, u32),
        Preemption(u32),
    }

    #[derive(Default)]
    struct Program {
        packets: VecDeque<Packet>,
        /// So many packets at the front are in the hands of the driver.
        sent: usize,
        lost: bool,
        gone: bool,
    }

    /// The scheduler of `dxgmms2` 10.0.26100 for one node, with the checks that end in bug check 0x119.
    struct Windows {
        programs: Vec<Program>,
        hands: VecDeque<InHand>,
        cap: usize,
        sent: u32,
        completed: u32,
        asked: u32,
        open: bool,
        retired: BTreeSet<u64>,
    }

    impl Windows {
        /// `VidSchiSubmitQueueCommand`. Nothing goes to a node while a request for it is open.
        fn send(&mut self, dice: &mut Dice) -> Option<(usize, Packet, u32)> {
            if self.open || self.hands.len() >= self.cap {
                return None;
            }
            let n = self.programs.len();
            let first = dice.below(n);
            let ready = |p: &Program| !p.lost && !p.gone && p.sent < p.packets.len();
            let i = (0..n)
                .map(|k| (first + k) % n)
                .find(|&i| ready(&self.programs[i]))?;
            let program = &mut self.programs[i];
            let packet = program.packets[program.sent];
            program.sent += 1;
            self.sent = self.sent.wrapping_add(1);
            self.hands.push_back(InHand::Job(i, packet.mark, self.sent));
            Some((i, packet, self.sent))
        }

        /// `VidSchiSubmitPreemptionCommand`: another program has waited long enough.
        fn ask(&mut self) -> Option<u32> {
            if self.open || self.hands.is_empty() {
                return None;
            }
            self.open = true;
            self.asked = self.asked.wrapping_add(1);
            self.hands.push_back(InHand::Preemption(self.asked));
            Some(self.asked)
        }

        /// `VidSchiVerifyDriverReportedFenceId` and `VidSchiProcessIsrCompletedPacket`. Returns the jobs that are done.
        fn completed(&mut self, fence: u32) -> Vec<u64> {
            assert!(
                !behind(self.completed, fence) && !behind(fence, self.sent),
                "bug check 0x119: {fence:#x} is not in {:#x}..{:#x}",
                self.completed,
                self.sent
            );
            let mut done = Vec::new();
            while self.completed != fence {
                let Some(InHand::Job(i, mark, number)) = self.hands.pop_front() else {
                    panic!("bug check 0x119: nothing has fence {fence:#x}");
                };
                self.completed = number;
                let program = &mut self.programs[i];
                assert_eq!(program.packets.pop_front().unwrap().mark, mark);
                program.sent -= 1;
                assert!(self.retired.insert(mark));
                done.push(mark);
            }
            done
        }

        /// `VidSchiProcessIsrPreemptedPacket`: what is still open comes again.
        fn preempted(&mut self, request: u32, last: u32) {
            assert!(self.open && request == self.asked);
            assert!(self.completed(last).is_empty());
            loop {
                match self.hands.pop_front().expect("the request is there") {
                    InHand::Preemption(number) => {
                        assert_eq!(number, request);
                        break;
                    }
                    InHand::Job(i, mark, _) => {
                        let program = &mut self.programs[i];
                        let packet = program.packets.iter_mut().find(|p| p.mark == mark);
                        packet.unwrap().again = true;
                        program.sent -= 1;
                    }
                }
            }
            assert!(self.hands.is_empty());
            self.open = false;
        }

        fn works_for(&self, i: usize) -> bool {
            let of_it = |h: &InHand| matches!(h, InHand::Job(j, _, _) if *j == i);
            self.hands.iter().any(of_it)
        }
    }

    /// The channel of a program: it writes the number of each job at its end.
    #[derive(Default)]
    struct Channel {
        ring: VecDeque<(u32, u64, usize)>,
        written: u32,
        stands: bool,
        dead: bool,
        // What the driver remembers about it.
        place: Place,
        seen: u32,
        last: u32,
    }

    /// The next channel. Between the answer of GSP-RM and the note of the driver there is time for others.
    enum Thread {
        TakeOff(u32, usize),
        /// Also whether it has the lock.
        BringBack(usize, bool),
    }

    /// What waits in the queue of the adapter.
    enum Item {
        Job {
            program: usize,
            mark: u64,
            fence: u32,
            ticket: u32,
        },
        Preemption(u32),
        /// Something of another node that has to wait.
        Other(usize),
    }

    /// The parts of the kernel driver around [`Tracking`], in the same order.
    struct Node {
        windows: Windows,
        channels: Vec<Channel>,
        records: Box<Tracking>,
        back: Box<TakenBack>,
        leave: Leave,
        queue: VecDeque<Item>,
        sequence: u32,
        completed: u32,
        /// A request that the driver has seen and not answered.
        request: Option<u32>,
        now_us: u64,
        threads: Vec<Thread>,
        ran: BTreeSet<u64>,
        failing: BTreeSet<u64>,
        failed: BTreeSet<u64>,
        given_up: BTreeSet<u64>,
        refuses: bool,
        taken_back: u32,
        came_open: u32,
        came_ended: u32,
    }

    fn context(i: usize) -> u32 {
        0xc000_0000 + i as u32
    }

    impl Node {
        fn new(programs: usize, cap: usize, start: u32) -> Self {
            Self {
                windows: Windows {
                    programs: (0..programs).map(|_| Program::default()).collect(),
                    hands: VecDeque::new(),
                    cap,
                    sent: start,
                    completed: start,
                    asked: 0,
                    open: false,
                    retired: BTreeSet::new(),
                },
                channels: (0..programs)
                    .map(|_| Channel {
                        written: start,
                        seen: start,
                        last: start,
                        ..Channel::default()
                    })
                    .collect(),
                records: Box::new(Tracking::new()),
                back: Box::new(TakenBack::new()),
                leave: Leave::new(),
                queue: VecDeque::new(),
                sequence: 0,
                completed: start,
                request: None,
                now_us: 1,
                threads: Vec::new(),
                ran: BTreeSet::new(),
                failing: BTreeSet::new(),
                failed: BTreeSet::new(),
                given_up: BTreeSet::new(),
                refuses: false,
                taken_back: 0,
                came_open: 0,
                came_ended: 0,
            }
        }

        /// `DxgkDdiSubmitCommandVirtual`.
        fn submit(&mut self, dice: &mut Dice) {
            let Some((program, packet, fence)) = self.windows.send(dice) else {
                return;
            };
            let mark = packet.mark;
            self.sequence = self.sequence.wrapping_add(1);
            if packet.again
                && let Some(mut record) = self.back.take(context(program), mark)
            {
                if record.finished {
                    self.came_ended += 1;
                } else {
                    self.came_open += 1;
                }
                record.sequence = self.sequence;
                record.fence = fence;
                self.records.accept(record).unwrap();
                return;
            }
            let mut record = SubmissionRecord::new(self.sequence, fence, context(program), true);
            record.mark = mark;
            let ticket = self.records.accept(record).unwrap();
            self.queue.push_back(Item::Job {
                program,
                mark,
                fence,
                ticket,
            });
        }

        /// `DxgkDdiPreemptCommand`.
        fn ask(&mut self) {
            if let Some(request) = self.windows.ask() {
                if self.queue.is_empty() {
                    self.request = Some(request);
                } else {
                    self.queue.push_back(Item::Preemption(request));
                }
            }
        }

        /// The card for a moment.
        fn work(&mut self) {
            for (i, ch) in self.channels.iter_mut().enumerate() {
                if ch.stands || ch.dead || ch.ring.is_empty() {
                    continue;
                }
                assert!(
                    self.windows.works_for(i),
                    "program {i} runs, and Windows does not know it"
                );
                let job = ch.ring.front_mut().unwrap();
                job.2 -= 1;
                if job.2 == 0 {
                    let (number, mark, _) = ch.ring.pop_front().unwrap();
                    if self.failing.contains(&mark) {
                        self.given_up.insert(mark);
                        ch.dead = true;
                        continue;
                    }
                    ch.written = number;
                    assert!(self.ran.insert(mark), "a job ran twice");
                }
            }
        }

        /// `scan_channel_fences_ex`.
        fn look(&mut self) {
            for (i, ch) in self.channels.iter_mut().enumerate() {
                ch.seen = ch.written;
                if ch.place != Place::OnCard || !ch.dead || ch.seen == ch.last {
                    continue;
                }
                let fault = Fault {
                    code: 31,
                    ..Fault::default()
                };
                // Behind a failed job everything of its program counts as done.
                self.given_up.extend(ch.ring.drain(..).map(|job| job.1));
                if self.records.fail_context(context(i), fault).is_none() {
                    self.back.fail(context(i), fault);
                }
                ch.written = ch.last;
                ch.seen = ch.last;
            }
        }

        /// `retire_submissions` with its synchronized part, which answers a request as well.
        fn retire(&mut self) {
            for (i, ch) in self.channels.iter().enumerate() {
                self.back.done_to(context(i), ch.seen);
            }
            let (channels, back) = (&self.channels, &self.back);
            self.records.observe(|r| {
                let ch = &channels[(r.context - context(0)) as usize];
                !behind(r.job, ch.seen) && back.may_report(r.context, ch.place)
            });
            let mut reported = Vec::new();
            self.records.process_ready(
                DEFAULT_IN_FLIGHT,
                || None,
                |event, r, _| {
                    if event == super::super::Retirement::Report {
                        reported.push((r.fence, r.context, r.mark, r.fault));
                    }
                },
            );
            for (fence, of, mark, fault) in reported {
                self.completed = fence;
                let done = self.windows.completed(fence);
                assert_eq!(done, [mark]);
                assert!(self.ran.contains(&mark) || self.given_up.contains(&mark));
                if fault.is_some() {
                    assert!(self.failed.insert(mark));
                    self.windows.programs[(of - context(0)) as usize].lost = true;
                }
            }
            self.records.cleanup(DEFAULT_IN_FLIGHT, |_, _| {});
            self.answer();
        }

        /// `service_preemption`.
        fn answer(&mut self) {
            if let Some(request) = self.request
                && self.records.outstanding() == 0
            {
                self.request = None;
                self.windows.preempted(request, self.completed);
            }
        }

        /// The queue of the adapter: something that has to wait holds up everything behind it.
        fn serve(&mut self, dice: &mut Dice) {
            while let Some(item) = self.queue.front_mut() {
                match item {
                    Item::Other(0) => {}
                    Item::Other(rounds) => {
                        *rounds -= 1;
                        break;
                    }
                    Item::Preemption(request) => {
                        assert!(self.request.is_none());
                        self.request = Some(*request);
                    }
                    Item::Job {
                        program,
                        mark,
                        fence,
                        ticket,
                    } => {
                        if self.records.begin_issue(*ticket, 1, 1) {
                            let time = [1, 3, 30, 200][dice.below(4)];
                            let ch = &mut self.channels[*program];
                            ch.ring.push_back((*fence, *mark, time));
                            ch.last = *fence;
                            assert!(self.records.end_issue(*ticket, false));
                        } else {
                            assert!(self.windows.programs[*program].gone);
                        }
                    }
                }
                self.queue.pop_front();
            }
        }

        /// One round of the completion poller.
        fn poll(&mut self, dice: &mut Dice) {
            self.look();
            self.serve(dice);
            self.retire();
            let Some(request) = self.request else {
                return self.bring_back();
            };
            let (records, back) = (&self.records, &self.back);
            let can_leave = || {
                let count = records.open().count();
                back.room() >= count && records.open().all(|r| r.issued && r.mark != 0)
            };
            match self.leave.next(request, self.now_us, can_leave) {
                Step::Wait => {}
                Step::TakeOff => {
                    self.leave.ask(request);
                    // Whoever has the lock of GSP-RM first goes first.
                    let at = if dice.one_in(2) {
                        0
                    } else {
                        self.threads.len()
                    };
                    let begun = |t: &Thread| !matches!(t, Thread::BringBack(_, false));
                    let at = at.max(self.threads.iter().filter(|t| begun(t)).count());
                    self.threads.insert(at, Thread::TakeOff(request, 0));
                }
                Step::GiveBack => {
                    let (back, mut count) = (&mut self.back, 0);
                    assert!(self.records.take_back(|r| {
                        assert!(back.put(r));
                        count += 1;
                    }));
                    self.taken_back += count;
                    self.answer();
                }
            }
            self.bring_back();
        }

        /// The poller says which programs come back, as it is the one that reports.
        fn bring_back(&mut self) {
            let held = self.request.is_some_and(|r| self.leave.holds(r));
            for (i, ch) in self.channels.iter_mut().enumerate() {
                let has_work = |r: &SubmissionRecord| r.context == context(i) && r.is_running();
                if ch.place == Place::Off && !held && self.records.open().any(has_work) {
                    ch.place = Place::ComesBack;
                }
            }
            let one = |t: &Thread| matches!(t, Thread::BringBack(..));
            let mut channels = self.channels.iter();
            if channels.any(|ch| ch.place == Place::ComesBack) && !self.threads.iter().any(one) {
                self.threads.push(Thread::BringBack(0, false));
            }
        }

        /// The threads own GSP-RM one after the other: one of them goes on until it is ready.
        fn thread(&mut self, dice: &mut Dice) {
            let count = self.channels.len();
            let end = match self.threads.first_mut() {
                None => return,
                Some(Thread::TakeOff(request, at)) if *at == count => {
                    self.leave.end(*request, Stage::Off);
                    true
                }
                Some(Thread::TakeOff(request, at)) => {
                    let ch = &mut self.channels[*at];
                    let mut refused = false;
                    if ch.place == Place::ComesBack || ch.stands {
                        // Nobody has brought it back yet, or GSP-RM has just taken it off.
                        ch.place = Place::Off;
                        *at += 1;
                    } else if ch.seen == ch.last {
                        *at += 1;
                    } else {
                        refused = self.refuses && dice.one_in(4);
                        ch.stands = !refused;
                    }
                    if refused {
                        self.leave.end(*request, Stage::Refused);
                    }
                    refused
                }
                Some(Thread::BringBack(at, _)) if *at == count => true,
                Some(Thread::BringBack(at, begun)) => {
                    *begun = true;
                    let ch = &mut self.channels[*at];
                    if ch.place == Place::ComesBack && ch.stands {
                        ch.stands = false;
                    } else {
                        if ch.place == Place::ComesBack {
                            ch.place = Place::OnCard;
                        }
                        *at += 1;
                    }
                    false
                }
            };
            if end {
                self.threads.remove(0);
            }
        }

        fn end_program(&mut self, i: usize) {
            let program = &mut self.windows.programs[i];
            if program.gone || program.sent != 0 {
                return;
            }
            program.gone = true;
            program.packets.clear();
            let ch = &mut self.channels[i];
            ch.ring.clear();
            ch.last = ch.seen;
            ch.written = ch.seen;
            self.back.forget(context(i));
        }
    }

    #[test]
    fn a_job_is_found_by_its_mark_and_keeps_its_end() {
        let mut back = TakenBack::new();
        let fault = Fault {
            address: 0x7_0000_1000,
            code: 31,
        };
        let job = |context, job, mark| {
            let mut record = SubmissionRecord::new(1, job, context, true);
            record.mark = mark;
            record.issued = true;
            record
        };
        assert!(back.is_empty() && back.take(1, 0x10).is_none());
        assert!(!back.put(&job(1, 1, 0)) && back.is_empty());
        assert!(back.put(&job(1, u32::MAX, 0x10)) && back.put(&job(1, 0, 0x20)));
        let mut failed = job(2, 7, 0x10);
        failed.finished = true;
        failed.fault = Some(fault);
        assert!(back.put(&failed));
        assert_eq!(back.room(), PLACES - 3);
        back.done_to(1, u32::MAX);
        assert!(!back.may_report(1, Place::OnCard) && !back.may_report(1, Place::ComesBack));
        assert!(back.may_report(1, Place::Off) && back.may_report(2, Place::OnCard));
        let first = back.take(1, 0x10).unwrap();
        assert_eq!(
            (first.job, first.finished, first.fault),
            (u32::MAX, true, None)
        );
        assert_eq!(back.take(1, 0x10), None);
        // The channel of context 1 fails, then the card is reset.
        assert_eq!(back.fail(2, Fault::default()), None);
        assert_eq!(back.fail(1, fault), Some(0));
        let second = back.take(1, 0x20).unwrap();
        assert_eq!((second.finished, second.fault), (true, Some(fault)));
        assert!(back.put(&job(3, 5, 0x30)) && back.put(&job(3, 4, 0x30)));
        back.lose(|context| context == 4);
        assert!(back.is_open(3));
        back.lose(|_| true);
        assert!(back.may_report(3, Place::OnCard));
        let lost = back.take(3, 0x30).unwrap();
        assert_eq!((lost.job, lost.fault), (4, Some(Fault::default())));
        back.forget(3);
        back.forget(2);
        assert!(back.is_empty());
        assert!((0..PLACES as u32).all(|i| back.put(&job(9, i, 1))));
        assert!(!back.put(&job(9, 0, 1)) && back.room() == 0);
        back.clear();
        assert_eq!(back.room(), PLACES);
    }

    /// Up to four programs with short and long jobs on one node. Windows asks for the node at any moment, the threads come
    /// late, jobs fail, programs end, GSP-RM refuses, and another node holds up the queue.
    #[test]
    fn every_job_runs_once_however_often_windows_takes_it_back() {
        let (mut taken_back, mut open, mut ended, mut jobs) = (0, 0, 0, 0u64);
        for round in 0..1500u64 {
            let dice = &mut Dice(0x9e37_79b9_7f4a_7c15 ^ ((round + 1) * 0x1_0001));
            let start = [0u32, 7, 0x7fff_fff0, 0xffff_ffe0][dice.below(4)];
            let cap = [1, 2, 3, 16][dice.below(4)];
            let mut node = Node::new(1 + dice.below(4), cap, start);
            node.refuses = dice.one_in(8);
            let trouble = dice.one_in(4);
            let n = node.windows.programs.len();
            for step in 0..30_000 {
                node.now_us += [100, 100, 100, PATIENCE_US / 4][dice.below(4)];
                let busy = step < 3000;
                match dice.below(8) {
                    0 if busy && dice.one_in(6) => {
                        jobs += 1;
                        let mark = 0xffff_8000_0000_0000 + jobs * 0x400;
                        let program = &mut node.windows.programs[dice.below(n)];
                        if !program.gone && !program.lost {
                            program.packets.push_back(Packet { mark, again: false });
                            if trouble && dice.one_in(40) {
                                node.failing.insert(mark);
                            }
                        }
                    }
                    1 if dice.one_in(6) => node.ask(),
                    1 if busy && dice.one_in(9) => {
                        node.queue.push_back(Item::Other(dice.below(12)))
                    }
                    2 | 3 => node.submit(dice),
                    4 | 5 => node.poll(dice),
                    6 => node.thread(dice),
                    7 if trouble && dice.one_in(300) => node.end_program(dice.below(n)),
                    _ => {}
                }
                for i in 0..n {
                    if node.windows.programs[i].lost {
                        node.end_program(i);
                    }
                }
                node.work();
                if !busy && node.windows.programs.iter().all(|p| p.packets.is_empty()) {
                    break;
                }
                assert!(step < 29_999, "round {round}: a job never ended");
            }
            taken_back += node.taken_back;
            open += node.came_open;
            ended += node.came_ended;
        }
        // All of it did happen, and often.
        std::println!(
            "{jobs} jobs, {taken_back} taken back, {open} came again open, {ended} ended"
        );
        assert!(taken_back > 20_000 && open > 15_000 && ended > 2_000 && jobs > 50_000);
    }
}
