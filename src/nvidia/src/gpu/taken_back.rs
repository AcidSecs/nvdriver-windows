//! Jobs that Windows has taken back from a node while the GPU has them.
//!
//! When another program shall have a node, Windows asks for it (`DxgkDdiPreemptCommand`). The driver takes the programs that run
//! there off the card and answers, and `dxgmms2` takes back every packet behind the last one that was reported. Later it sends
//! them again, each with a new fence and with the flag `Resubmission`, those of one context in their old order.
//!
//! The GPU has not forgotten these jobs: a compute shader goes on at the instruction where it was stopped, and what stood behind
//! it in the ring of its channel is still there. A packet that comes again must not be handed over a second time. This list
//! says what the GPU has of it, and which number it writes when the job ends: the fence that the packet had at first.
//!
//! Pure logic without a lock. `put` is for the completion poller only, while Windows sends nothing to the node.

use super::submit_fence::{fence_after, Fault};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Windows has at most 16 packets of a node in the hands of the driver, but it may take back those of one program after those of
/// another one before it sends the first ones again.
pub const PLACES: usize = 128;

const FREE: u32 = 0;
/// The GPU has it: it runs, or stands behind a running one.
const OPEN: u32 = 1;
const DONE: u32 = 2;
const FAILED: u32 = 3;

struct Entry {
    state: AtomicU32,
    context: AtomicU32,
    job: AtomicU32,
    /// Bit 31: [`Fault::write`].
    fault_code: AtomicU32,
    fault_address: AtomicU64,
    /// What Windows knows the packet by: the address of its private data.
    mark: AtomicU64,
}

/// What the GPU has of a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Done,
    Failed(Fault),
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

pub struct TakenBack {
    used: AtomicU32,
    places: [Entry; PLACES],
}

impl Default for TakenBack {
    fn default() -> Self {
        Self::new()
    }
}

impl TakenBack {
    pub const fn new() -> Self {
        Self {
            used: AtomicU32::new(0),
            places: [const {
                Entry {
                    state: AtomicU32::new(FREE),
                    context: AtomicU32::new(0),
                    job: AtomicU32::new(0),
                    fault_code: AtomicU32::new(0),
                    fault_address: AtomicU64::new(0),
                    mark: AtomicU64::new(0),
                }
            }; PLACES],
        }
    }

    pub fn clear(&self) {
        for place in 0..PLACES {
            self.take(place);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.used.load(Ordering::Acquire) == 0
    }

    /// How many more there is room for.
    pub fn room(&self) -> usize {
        PLACES.saturating_sub(self.used.load(Ordering::Acquire) as usize)
    }

    /// Remembers a job. False: there is no place.
    pub fn put(&self, context: u32, job: u32, mark: u64, state: State) -> bool {
        let free = |p: &&Entry| p.state.load(Ordering::Acquire) == FREE;
        let Some(place) = self.places.iter().find(free) else {
            return false;
        };
        place.context.store(context, Ordering::Relaxed);
        place.job.store(job, Ordering::Relaxed);
        place.mark.store(mark, Ordering::Relaxed);
        let state = match state {
            State::Open => OPEN,
            State::Done => DONE,
            State::Failed(fault) => {
                place.note(fault);
                FAILED
            }
        };
        self.used.fetch_add(1, Ordering::AcqRel);
        place.state.store(state, Ordering::Release);
        true
    }

    fn of(&self, context: u32) -> impl Iterator<Item = (usize, &Entry)> {
        let places = if self.is_empty() {
            &self.places[..0]
        } else {
            &self.places[..]
        };
        places.iter().enumerate().filter(move |(_, p)| {
            p.state.load(Ordering::Acquire) != FREE && p.context.load(Ordering::Relaxed) == context
        })
    }

    /// The place of a packet that comes again, and the number that the GPU has for it. The oldest one, should there be several.
    pub fn find(&self, context: u32, mark: u64) -> Option<(usize, u32)> {
        self.of(context)
            .filter(|(_, p)| p.mark.load(Ordering::Relaxed) == mark)
            .map(|(i, p)| (i, p.job.load(Ordering::Relaxed)))
            .reduce(|old, new| if fence_after(old.1, new.1) { new } else { old })
    }

    /// Empties a place. The answer is what the GPU had of the job at this moment.
    pub fn take(&self, place: usize) -> Option<State> {
        let place = &self.places[place];
        let state = place.state.swap(FREE, Ordering::AcqRel);
        if state != FREE {
            self.used.fetch_sub(1, Ordering::AcqRel);
        }
        match state {
            OPEN => Some(State::Open),
            DONE => Some(State::Done),
            FAILED => Some(State::Failed(place.fault())),
            _ => None,
        }
    }

    /// The channel of `context` has finished everything up to number `job`.
    pub fn done_to(&self, context: u32, job: u32) {
        for (_, p) in self.of(context) {
            if !fence_after(p.job.load(Ordering::Relaxed), job) {
                p.change(OPEN, DONE);
            }
        }
    }

    /// The channel of `context` is dead. Its oldest open job, when that is one of these, is the one that failed.
    pub fn fail(&self, context: u32, fault: Fault) -> Option<u32> {
        let mut oldest: Option<(&Entry, u32)> = None;
        for (_, p) in self.of(context) {
            let job = p.job.load(Ordering::Relaxed);
            if p.state.load(Ordering::Acquire) == OPEN
                && oldest.is_none_or(|(_, o)| fence_after(o, job))
            {
                oldest = Some((p, job));
            }
        }
        let (place, job) = oldest?;
        place.note(fault);
        place.change(OPEN, FAILED).then_some(job)
    }

    /// The channels of these contexts are gone, but not the contexts: their jobs have failed when Windows sends them again.
    pub fn lose(&self, contexts: impl Fn(u32) -> bool) {
        for p in &self.places {
            let open = p.state.load(Ordering::Acquire) == OPEN;
            if open && contexts(p.context.load(Ordering::Relaxed)) {
                p.note(Fault::default());
                p.change(OPEN, FAILED);
            }
        }
    }

    /// The context is gone, and Windows sends none of its packets again.
    pub fn forget(&self, context: u32) {
        for (i, _) in self.of(context) {
            self.take(i);
        }
    }

    /// The GPU has a job of `context` that Windows has not sent again.
    pub fn is_open(&self, context: u32) -> bool {
        self.of(context)
            .any(|(_, p)| p.state.load(Ordering::Acquire) == OPEN)
    }
}

impl Entry {
    fn note(&self, fault: Fault) {
        let write = u32::from(fault.write) << 31;
        self.fault_address.store(fault.address, Ordering::Relaxed);
        self.fault_code
            .store(fault.code & !(1 << 31) | write, Ordering::Relaxed);
    }

    fn fault(&self) -> Fault {
        let code = self.fault_code.load(Ordering::Relaxed);
        Fault {
            address: self.fault_address.load(Ordering::Relaxed),
            write: code >> 31 != 0,
            code: code & !(1 << 31),
        }
    }

    fn change(&self, from: u32, to: u32) -> bool {
        self.state
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::super::submit_fence::{preemption_step, raise_watermark, Again, NodeFifo, Stage};
    use super::super::submit_fence::{Step, PATIENCE_US};
    use super::*;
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
                !fence_after(self.completed, fence) && !fence_after(fence, self.sent),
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
        TakeOff(usize),
        /// Also whether it has the lock.
        BringBack(usize, bool),
    }

    /// The parts of the kernel driver around `NodeFifo`, in the same order.
    struct Node {
        windows: Windows,
        channels: Vec<Channel>,
        fifo: NodeFifo,
        queue: VecDeque<(usize, u64, u32, u32)>,
        turn: u32,
        submitted: u32,
        notified: u32,
        request: u32,
        stage: Stage,
        since_us: u64,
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
                fifo: NodeFifo::new(),
                queue: VecDeque::new(),
                turn: 0,
                submitted: start,
                notified: start,
                request: 0,
                stage: Stage::Open,
                since_us: 0,
                now_us: 0,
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
            let Some((i, packet, fence)) = self.windows.send(dice) else {
                return;
            };
            self.submitted = raise_watermark(self.submitted, fence).unwrap();
            let (mark, now) = (packet.mark, self.now_us);
            if packet.again {
                match self.fifo.push_again(fence, context(i), 0, mark, now) {
                    Some(Again::Open) => {
                        self.came_open += 1;
                        return;
                    }
                    Some(Again::Ended) => {
                        self.came_ended += 1;
                        return;
                    }
                    None => {}
                }
            }
            assert!(self.fifo.push(fence, context(i), 0, mark, now));
            let behind = self.queue.iter().any(|q| q.0 == i);
            if behind || dice.one_in(3) {
                self.queue.push_back((i, mark, fence, self.turn));
            } else {
                self.launch(i, mark, fence, dice);
            }
        }

        fn launch(&mut self, i: usize, mark: u64, fence: u32, dice: &mut Dice) {
            self.fifo.mark_on_gpu(fence, self.now_us);
            let time = [1, 3, 30, 200][dice.below(4)];
            self.channels[i].ring.push_back((fence, mark, time));
            self.channels[i].last = fence;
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

        fn settle(&mut self, i: usize) {
            let ch = &mut self.channels[i];
            if ch.written != ch.seen {
                ch.seen = ch.written;
                self.fifo
                    .mark_context_done_to(context(i), ch.written, self.now_us);
            }
        }

        fn report(&mut self) {
            loop {
                let channels = &self.channels;
                let on_card = |c: u32| channels[(c - context(0)) as usize].place != Place::Off;
                let found = self
                    .fifo
                    .drain(self.notified, self.submitted, self.now_us, on_card);
                let Some(f) = found else {
                    return;
                };
                self.notified = f.fence;
                let of = self.windows.hands.iter().find_map(|h| match h {
                    InHand::Job(i, mark, fence) if *fence == f.fence => Some((*i, *mark)),
                    _ => None,
                });
                let done = self.windows.completed(f.fence);
                let (i, mark) = of.unwrap();
                if f.fault.is_some() {
                    assert_eq!(done, [mark]);
                    assert!(self.failed.insert(mark));
                    self.windows.programs[i].lost = true;
                }
                for mark in done {
                    assert!(self.ran.contains(&mark) || self.given_up.contains(&mark));
                }
            }
        }

        /// One round of the completion poller.
        fn poll(&mut self, dice: &mut Dice) {
            for i in 0..self.channels.len() {
                let ch = &mut self.channels[i];
                if ch.place != Place::OnCard || ch.seen == ch.last {
                    continue;
                }
                if ch.dead {
                    let fault = Fault {
                        code: 31,
                        ..Fault::default()
                    };
                    ch.written = ch.last;
                    // Behind a failed job everything of its program counts as done.
                    self.given_up.extend(ch.ring.drain(..).map(|job| job.1));
                    self.fifo.fail_context(context(i), fault);
                }
                self.settle(i);
            }
            self.report();
            while let Some(&(i, mark, fence, turn)) = self.queue.front() {
                let stale = turn != self.turn || self.windows.programs[i].gone;
                // Nobody begins to run while the programs leave the card, and a ring can be full.
                let held = matches!(self.stage, Stage::Asked | Stage::Off);
                if !stale && (held || dice.one_in(3)) {
                    break;
                }
                self.queue.pop_front();
                if !stale {
                    self.launch(i, mark, fence, dice);
                }
            }
            self.report();
            if self.request != 0 {
                self.answer(dice);
            }
            self.bring_back();
        }

        /// The poller says which programs come back, as it is the one that reports.
        fn bring_back(&mut self) {
            let held = self.request != 0 && matches!(self.stage, Stage::Asked | Stage::Off);
            for (i, ch) in self.channels.iter_mut().enumerate() {
                if ch.place == Place::Off && !held && self.fifo.works_for(context(i)) {
                    ch.place = Place::ComesBack;
                }
            }
            let one = |t: &Thread| matches!(t, Thread::BringBack(..));
            let mut channels = self.channels.iter();
            if channels.any(|ch| ch.place == Place::ComesBack) && !self.threads.iter().any(one) {
                self.threads.push(Thread::BringBack(0, false));
            }
        }

        fn answer(&mut self, dice: &mut Dice) {
            let busy = self.submitted != self.notified;
            let waited = self.now_us - self.since_us;
            let room = self.fifo.can_take_back();
            match preemption_step(self.stage, busy, waited, room) {
                Step::Wait => {}
                Step::TakeOff => {
                    self.stage = Stage::Asked;
                    // Whoever has the lock of GSP-RM first goes first.
                    let at = if dice.one_in(2) {
                        0
                    } else {
                        self.threads.len()
                    };
                    let begun = |t: &Thread| !matches!(t, Thread::BringBack(_, false));
                    let at = at.max(self.threads.iter().filter(|t| begun(t)).count());
                    self.threads.insert(at, Thread::TakeOff(0));
                }
                Step::Report => {
                    for i in 0..self.channels.len() {
                        self.settle(i);
                    }
                    self.report();
                    if self.stage == Stage::Off {
                        self.taken_back += self.fifo.take_back();
                        self.turn += 1;
                        self.submitted = self.notified;
                    }
                    let request = core::mem::take(&mut self.request);
                    self.stage = Stage::Open;
                    self.windows.preempted(request, self.notified);
                }
            }
        }

        /// The threads own GSP-RM one after the other: one of them goes on until it is ready.
        fn thread(&mut self, dice: &mut Dice) {
            let count = self.channels.len();
            let end = match self.threads.first_mut() {
                None => return,
                Some(Thread::TakeOff(at)) if *at == count => {
                    self.stage = Stage::Off;
                    true
                }
                Some(Thread::TakeOff(at)) => {
                    let ch = &mut self.channels[*at];
                    let mut refused = false;
                    if ch.place == Place::ComesBack || ch.stands {
                        // Nobody has brought it back yet, or GSP-RM has just taken it off.
                        ch.place = Place::Off;
                        *at += 1;
                    } else if ch.seen == ch.last || ch.dead {
                        *at += 1;
                    } else {
                        refused = self.refuses && dice.one_in(4);
                        ch.stands = !refused;
                    }
                    if refused {
                        self.stage = Stage::Refused;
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
            self.channels[i].ring.clear();
            self.channels[i].last = self.channels[i].seen;
            self.fifo.mark_context_gone(context(i));
        }
    }

    #[test]
    fn a_job_is_found_by_its_mark_and_keeps_its_end() {
        let back = TakenBack::new();
        let fault = Fault {
            address: 0x7_0000_1000,
            write: true,
            code: 31,
        };
        assert!(back.is_empty() && back.find(1, 0x10).is_none());
        assert!(back.put(1, u32::MAX, 0x10, State::Open));
        assert!(back.put(1, 0, 0x20, State::Open));
        assert!(back.put(2, 7, 0x10, State::Failed(fault)));
        assert_eq!(back.room(), PLACES - 3);
        let (first, job) = back.find(1, 0x10).unwrap();
        assert_eq!(job, u32::MAX);
        back.done_to(1, u32::MAX);
        assert!(back.is_open(1) && !back.is_open(2));
        assert_eq!(back.take(first), Some(State::Done));
        assert_eq!(back.take(first), None);
        // The channel of context 1 fails, then the card is reset.
        assert_eq!(back.fail(2, Fault::default()), None);
        assert_eq!(back.fail(1, fault), Some(0));
        let (second, _) = back.find(1, 0x20).unwrap();
        assert_eq!(back.take(second), Some(State::Failed(fault)));
        assert!(back.put(3, 5, 0, State::Open) && back.put(3, 4, 0, State::Open));
        assert_eq!(back.find(3, 0).unwrap().1, 4);
        back.lose(|context| context == 4);
        assert!(back.is_open(3));
        back.lose(|_| true);
        assert!(!back.is_open(3));
        let (lost, _) = back.find(3, 0).unwrap();
        assert_eq!(back.take(lost), Some(State::Failed(Fault::default())));
        back.forget(3);
        back.forget(2);
        assert!(back.is_empty());
        assert!((0..PLACES as u32).all(|i| back.put(9, i, 0, State::Open)));
        assert!(!back.put(9, 0, 0, State::Open) && back.room() == 0);
        back.clear();
        assert_eq!(back.room(), PLACES);
    }

    /// Up to four programs with short and long jobs on one node. Windows asks for the node at any moment, the threads come
    /// late, jobs fail, programs end, GSP-RM refuses.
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
                node.now_us += 100;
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
                    1 if dice.one_in(6) => {
                        if let Some(request) = node.windows.ask() {
                            node.request = request;
                            node.stage = Stage::Open;
                            node.since_us = node.now_us;
                            if dice.one_in(3) {
                                node.since_us = node.now_us.saturating_sub(PATIENCE_US);
                            }
                        }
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
        assert!(taken_back > 50_000 && open > 40_000 && ended > 5_000 && jobs > 50_000);
    }
}
