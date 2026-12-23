//! How much of a channel's GPFIFO ring is free.

/// Jobs that [`RingUse`] keeps in mind.
const JOBS: usize = 16;

/// The entries that the host has still to read. It reads them in order, so the end of a job shows that it has read all entries
/// up to there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingUse {
    /// Fence of a job and the place behind its last entry, oldest job first.
    jobs: [(u32, u32); JOBS],
    known: usize,
    /// Nothing before this place is still to be read.
    read_to: u32,
}

impl RingUse {
    /// A ring in which nothing waits. `put` is the place of the next entry.
    pub fn empty(put: u32) -> Self {
        Self {
            read_to: put,
            ..Self::default()
        }
    }

    /// The entries of a job stand in the ring now, `end` is the place behind them. `done` is the last finished fence.
    pub fn add(&mut self, done: u32, fence: u32, end: u32) {
        self.look(done);
        if self.known == JOBS {
            // Without the oldest job, its places count as taken until the next one has ended.
            self.jobs.copy_within(1.., 0);
            self.known -= 1;
        }
        self.jobs[self.known] = (fence, end);
        self.known += 1;
    }

    /// Free places from `put` on in a ring of `places`, a power of two. One is never given away: a full ring would look like an
    /// empty one.
    pub fn free(&mut self, done: u32, put: u32, places: u32) -> u32 {
        self.look(done);
        places - 1 - (put.wrapping_sub(self.read_to) & (places - 1))
    }

    fn look(&mut self, done: u32) {
        let ended = self.jobs[..self.known]
            .iter()
            .take_while(|(fence, _)| done.wrapping_sub(*fence) < 0x8000_0000)
            .count();
        if ended != 0 {
            self.read_to = self.jobs[ended - 1].1;
            self.jobs.copy_within(ended..self.known, 0);
            self.known -= ended;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_come_back_with_the_end_of_a_job() {
        let mut ring = RingUse::empty(2);
        assert_eq!(ring.free(0, 2, 8), 7);
        ring.add(0, 100, 5);
        ring.add(0, 101, 0);
        // Six of the seven are taken, over the end of the ring.
        assert_eq!(ring.free(0, 0, 8), 1);
        assert_eq!(ring.free(99, 0, 8), 1);
        assert_eq!(ring.free(100, 0, 8), 4);
        assert_eq!(ring.free(101, 0, 8), 7);
        ring.add(101, 102, 7);
        assert_eq!(ring.free(101, 7, 8), 0);
        assert_eq!(ring.free(102, 7, 8), 7);
    }

    #[test]
    fn fences_go_over_the_end_of_their_range() {
        let mut ring = RingUse::default();
        ring.add(0xffff_fff0, 0xffff_ffff, 3);
        ring.add(0xffff_fff0, 1, 6);
        assert_eq!(ring.free(0xffff_fffe, 6, 8), 1);
        assert_eq!(ring.free(0xffff_ffff, 6, 8), 4);
        assert_eq!(ring.free(1, 6, 8), 7);
    }

    /// More jobs than it can keep in mind: it may say less than what is free, never more.
    #[test]
    fn it_never_gives_away_what_is_still_to_be_read() {
        const PLACES: u32 = 256;
        let (mut ring, mut ends) = (RingUse::default(), [0u32; 200]);
        let (mut put, mut done) = (0u32, 0u32);
        for fence in 1..200u32 {
            // The host is up to 40 jobs behind.
            done = done.max(fence.saturating_sub(1 + fence % 41));
            let need = 1 + fence % 5;
            let taken = put.wrapping_sub(ends[done as usize]);
            let free = ring.free(done, put % PLACES, PLACES);
            assert!(free <= PLACES - 1 - taken, "job {fence}");
            assert!(need <= free, "job {fence}");
            put += need;
            ends[fence as usize] = put;
            ring.add(done, fence, put % PLACES);
        }
        assert_eq!(ring.free(199, put % PLACES, PLACES), PLACES - 1);
    }
}
