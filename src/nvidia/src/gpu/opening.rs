//! Contexts whose channel is made with their first job: which of them have none yet, and where their jobs go meanwhile.
//! Pure logic; the kernel driver guards it with a lock and makes the channels.

use crate::channels::ChannelWish;
use crate::mmu::Aperture;

/// As many as there can be contexts.
const PLACES: usize = crate::wddm_state::MAX_WDDM_CONTEXTS;

/// What `open_context` needs. All zero: a free place.
#[derive(Clone, Copy)]
pub struct Root {
    pub context: u32,
    pub node: u32,
    pub process: u64,
    pub address: u64,
    pub aperture: Aperture,
    pub wish: ChannelWish,
    state: State,
    /// Jobs of this context that have not been handed to a channel yet.
    jobs: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Unopened,
    /// A thread is making the channel.
    Opening,
    Open,
    Failed,
    /// It had a channel before the card slept.
    Lost,
}

/// The contexts that are not open, or have jobs from that time. Guarded by `state_lock`.
pub struct Roots {
    list: [Root; PLACES],
    /// The place after the last one in use: nobody searches further.
    end: usize,
}

/// Where a job goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// To its channel.
    Free,
    /// It waits for the channel. True: nobody makes it yet.
    Waits(bool),
    /// There is none and will be none.
    Lost,
}

impl Root {
    pub const fn new(
        context: u32,
        node: u32,
        process: u64,
        address: u64,
        aperture: Aperture,
    ) -> Self {
        Self {
            context,
            node,
            process,
            address,
            aperture,
            wish: ChannelWish {
                others: 0,
                interruptible: false,
                id: 0,
                joins: 0,
                queue_group: 0,
                gdi: 0,
            },
            state: State::Unopened,
            jobs: 0,
        }
    }

    pub const fn with_wish(mut self, wish: ChannelWish) -> Self {
        self.wish = wish;
        self
    }
}

impl Roots {
    pub fn clear(&mut self) {
        for place in &mut self.list {
            place.context = 0;
        }
        self.end = 0;
    }

    fn find(&mut self, context: u32) -> Option<&mut Root> {
        if context == 0 {
            return None;
        }
        self.list[..self.end]
            .iter_mut()
            .find(|r| r.context == context)
    }

    /// Notes the root of a context without a channel, or its new one. False: the caller opens the context itself, for a
    /// thread may be about to do it with the old root, or there is no place.
    pub fn leave(&mut self, root: Root) -> bool {
        if let Some(known) = self.find(root.context) {
            known.address = root.address;
            known.aperture = root.aperture;
            return matches!(known.state, State::Unopened | State::Lost);
        }
        let Some(place) = self.list.iter().position(|r| r.context == 0) else {
            return false;
        };
        self.list[place] = root;
        self.end = self.end.max(place + 1);
        true
    }

    /// The channel of a context is gone, and with it all that its program had set up there. The context gets no other one:
    /// its next job is lost, and the program makes everything anew.
    pub fn lose(&mut self, context: u32) {
        self.forget(context);
        if let Some(place) = self.list.iter().position(|r| r.context == 0) {
            self.list[place] = Root {
                state: State::Lost,
                ..Root::new(context, 0, 0, 0, Aperture::Video)
            };
            self.end = self.end.max(place + 1);
        }
    }

    /// The context is gone.
    pub fn forget(&mut self, context: u32) {
        if let Some(known) = self.find(context) {
            known.context = 0;
        }
        while self.end != 0 && self.list[self.end - 1].context == 0 {
            self.end -= 1;
        }
    }

    /// A new job. True: it goes to the poller, behind the others that wait.
    pub fn has_to_wait(&mut self, context: u32) -> bool {
        let known = self.find(context).filter(|r| r.state != State::Lost);
        known.is_some_and(|r| {
            r.jobs += 1;
            true
        })
    }

    /// Where a job that the poller has goes now.
    pub fn way(&mut self, context: u32) -> Way {
        self.find(context).map_or(Way::Free, |r| match r.state {
            State::Unopened => {
                r.state = State::Opening;
                Way::Waits(true)
            }
            State::Opening => Way::Waits(false),
            State::Open => Way::Free,
            State::Failed | State::Lost => Way::Lost,
        })
    }

    /// A job that had to wait is gone, to its channel or for good. After the last one the context needs no place here.
    pub fn served(&mut self, context: u32) {
        let done = self.find(context).is_some_and(|r| {
            r.jobs = r.jobs.saturating_sub(1);
            r.jobs == 0 && matches!(r.state, State::Open | State::Failed)
        });
        if done {
            self.forget(context);
        }
    }

    /// What the thread needs that makes the channel. `None`: the context is gone.
    pub fn root_to_open(&mut self, context: u32) -> Option<Root> {
        self.find(context)
            .filter(|r| r.state == State::Opening)
            .copied()
    }

    /// The context whose channel group `guest` joins, when it has no channel yet: it gets one first. The caller makes it and
    /// says so with [`Self::opened`].
    pub fn host_to_open(&mut self, guest: &Root) -> Option<Root> {
        let host = self.list[..self.end].iter_mut().find(|r| {
            r.context != 0
                && guest.wish.joins != 0
                && r.wish.id == guest.wish.joins
                && (r.process, r.address) == (guest.process, guest.address)
                && r.state == State::Unopened
        })?;
        host.state = State::Opening;
        Some(*host)
    }

    /// Somebody has tried to make the channel.
    pub fn opened(&mut self, context: u32, open: bool) {
        if let Some(r) = self.find(context) {
            r.state = if open { State::Open } else { State::Failed };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Roots {
        Roots {
            list: [Root::new(0, 0, 0, 0, Aperture::Video); PLACES],
            end: 0,
        }
    }

    fn root(context: u32, address: u64) -> Root {
        Root::new(context, 3, 1, address, Aperture::SystemCoherent)
    }

    #[test]
    fn jobs_wait_for_the_channel_and_keep_their_order() {
        let mut r = roots();
        assert!(!r.has_to_wait(7));
        assert_eq!(r.way(7), Way::Free);
        assert!(r.leave(root(7, 0x1000)));
        // Windows moves the page tables before the first job.
        assert!(r.leave(root(7, 0x2000)));
        assert!(r.leave(root(8, 0x3000)));
        assert!(r.has_to_wait(7) && r.has_to_wait(7));
        assert_eq!(r.way(7), Way::Waits(true));
        assert_eq!(r.way(7), Way::Waits(false));
        // The page tables move while the thread is on its way: it must not bind the old ones after the new ones.
        assert!(!r.leave(root(7, 0x4000)));
        assert_eq!(r.root_to_open(7).unwrap().address, 0x4000);
        r.opened(7, true);
        assert_eq!(r.way(7), Way::Free);
        // A third job comes while the first two are on their way: it goes behind them.
        assert!(r.has_to_wait(7));
        r.served(7);
        r.served(7);
        assert!(r.has_to_wait(7));
        r.served(7);
        r.served(7);
        assert!(!r.has_to_wait(7));
        assert_eq!(r.end, 2);
    }

    #[test]
    fn a_context_without_a_channel_loses_its_jobs() {
        let mut r = roots();
        assert!(r.leave(root(7, 0x1000)));
        assert!(r.has_to_wait(7));
        assert_eq!(r.way(7), Way::Waits(true));
        r.opened(7, false);
        assert_eq!(r.way(7), Way::Lost);
        r.served(7);
        assert_eq!(r.end, 0);
    }

    #[test]
    fn a_context_that_had_a_channel_before_the_card_slept_gets_no_other_one() {
        let mut r = roots();
        // One without a channel yet, one whose jobs came before its channel, and one that nobody remembers.
        assert!(r.leave(root(6, 0x1000)));
        assert!(r.leave(root(7, 0x1000)));
        assert!(r.has_to_wait(7));
        assert_eq!(r.way(7), Way::Waits(true));
        r.opened(7, true);
        r.lose(7);
        r.lose(8);
        for context in [7, 8] {
            // Windows sets the page tables of every context when the card is awake.
            assert!(r.leave(root(context, 0x2000)));
            assert!(!r.has_to_wait(context));
            assert_eq!(r.way(context), Way::Lost);
            assert!(r.root_to_open(context).is_none());
            r.forget(context);
            assert_eq!(r.way(context), Way::Free);
        }
        assert!(r.leave(root(6, 0x2000)));
        assert!(r.has_to_wait(6));
        assert_eq!(r.way(6), Way::Waits(true));
        assert_eq!(r.root_to_open(6).unwrap().address, 0x2000);
    }

    #[test]
    fn the_context_with_the_group_is_opened_first() {
        let mut r = roots();
        let wish = |id, joins| ChannelWish {
            id,
            joins,
            ..ChannelWish::default()
        };
        let guest = root(8, 0x1000).with_wish(wish(2, 1));
        // The same number in another address space.
        assert!(r.leave(root(6, 0x2000).with_wish(wish(1, 0))));
        assert!(r.host_to_open(&guest).is_none());
        assert!(r.leave(root(7, 0x1000).with_wish(wish(1, 0))));
        assert!(r.leave(guest));
        assert!(r.host_to_open(&root(9, 0x1000)).is_none());
        assert_eq!(r.host_to_open(&guest).unwrap().context, 7);
        // A job of the host comes meanwhile: it waits, and no other thread makes the channel.
        assert!(r.has_to_wait(7));
        assert_eq!(r.way(7), Way::Waits(false));
        assert!(r.host_to_open(&guest).is_none());
        r.opened(7, true);
        assert_eq!(r.way(7), Way::Free);
        assert!(r.host_to_open(&guest).is_none());
    }

    #[test]
    fn a_context_that_goes_is_not_opened_any_more() {
        let mut r = roots();
        assert!(r.leave(root(7, 0x1000)));
        assert!(r.has_to_wait(7));
        assert_eq!(r.way(7), Way::Waits(true));
        r.forget(7);
        assert!(r.root_to_open(7).is_none());
        r.opened(7, true);
        r.forget(7);
        assert_eq!((r.end, r.way(7)), (0, Way::Free));
        for context in 1..=PLACES as u32 {
            assert!(r.leave(root(context, 0x1000)));
        }
        assert!(!r.leave(root(9999, 0x1000)));
        r.clear();
        assert!(r.leave(root(9999, 0x1000)));
    }
}
