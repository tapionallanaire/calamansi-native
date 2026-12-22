// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: which part of a stream buffer comes next, and when the GPU is done with it.

/// The GPU uses what lies below `end`, from the watch before on, in `tick`.
struct Watch {
    tick: u64,
    end: u64,
}

/// Hands out a buffer from the start to the end, and then from the start again.
pub(super) struct Ring {
    pub size: u64,
    pub offset: u64,
    mapped: u64,
    /// Of this round and the one before, oldest first.
    current: Vec<Watch>,
    previous: Vec<Watch>,
    /// How many of `previous` were waited for, and up to where that is.
    waited: usize,
    free_to: u64,
}
impl Ring {
    pub fn new(size: u64) -> Self {
        Self { size, offset: 0, mapped: 0, current: Vec::new(), previous: Vec::new(), waited: 0, free_to: 0 }
    }
    /// Offset of `size` bytes, and whether the buffer began again. `wait` waits for a tick.
    pub fn map(&mut self, size: u64, alignment: u64, mut wait: impl FnMut(u64)) -> (u64, bool) {
        assert!(size <= self.size, "{size} bytes of a buffer with {}", self.size);
        self.mapped = size;
        self.offset = self.offset.next_multiple_of(alignment.max(1));
        let again = self.offset + size > self.size;
        if again {
            self.offset = 0;
            // What is left of the round before last is older than all of the last one.
            std::mem::swap(&mut self.previous, &mut self.current);
            self.current.clear();
            (self.waited, self.free_to) = (0, 0);
        }
        while self.offset + size > self.free_to
            && let Some(watch) = self.previous.get(self.waited)
        {
            self.free_to = watch.end;
            self.waited += 1;
            wait(watch.tick);
        }
        (self.offset, again)
    }
    /// The first `size` bytes of what was mapped are used in `tick`.
    pub fn commit(&mut self, size: u64, tick: u64) {
        assert!(size <= self.mapped, "Reserved size {} is too small compared to {size}", self.mapped);
        self.offset += size;
        // Uses that follow each other in one tick are one.
        match self.current.last_mut() {
            Some(watch) if watch.tick == tick => watch.end = self.offset,
            _ => self.current.push(Watch { tick, end: self.offset }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(ring: &mut Ring, size: u64, alignment: u64) -> (u64, bool, Vec<u64>) {
        let mut waits = Vec::new();
        let (offset, again) = ring.map(size, alignment, |tick| waits.push(tick));
        (offset, again, waits)
    }

    #[test]
    fn waits_only_for_what_it_needs() {
        let mut ring = Ring::new(100);
        for tick in 1..=5 {
            assert_eq!(map(&mut ring, 20, 0), ((tick - 1) * 20, false, vec![]));
            ring.commit(20, tick);
        }
        assert_eq!(map(&mut ring, 10, 0), (0, true, vec![1]));
        ring.commit(10, 6);
        assert_eq!(map(&mut ring, 10, 0), (10, false, vec![]), "tick 1 had 20 bytes");
        ring.commit(5, 6);
        assert_eq!(map(&mut ring, 30, 8), (16, false, vec![2, 3]));
        ring.commit(30, 7);
        assert_eq!(map(&mut ring, 60, 0), (0, true, vec![6, 7]), "46 + 60 is too much");
    }

    /// An odd size, as that of a vertex.
    #[test]
    fn aligns_to_anything() {
        let mut ring = Ring::new(1000);
        ring.map(5, 0, |_| ());
        ring.commit(5, 1);
        assert_eq!(map(&mut ring, 12, 12).0, 12);
        ring.commit(12, 1);
        assert_eq!(map(&mut ring, 976, 0), (24, false, vec![]), "all that is left");
    }

    #[test]
    #[should_panic(expected = "too small")]
    fn more_than_was_asked_for() {
        let mut ring = Ring::new(100);
        ring.map(5, 0, |_| ());
        ring.commit(6, 1);
    }

    /// Nothing that a tick uses is handed out before that tick is over.
    #[test]
    fn never_hands_out_what_is_in_use() {
        const SIZE: u64 = 257;
        let (mut ring, mut last_use, mut done) = (Ring::new(SIZE), [0_u64; SIZE as usize], 0);
        let mut random = 12345_u64;
        for step in 0..20_000_u64 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let (size, alignment, tick) = (random >> 33 & 63, random >> 40 & 15, 1 + step / 7);
            let (offset, _) = ring.map(size, alignment, |tick| done = done.max(tick));
            let used = size - (random >> 50) % (size + 1);
            let range = offset as usize..(offset + size) as usize;
            assert!(alignment == 0 || offset % alignment == 0 && range.end <= SIZE as usize);
            assert!(last_use[range].iter().all(|&tick| tick <= done), "step {step}");
            last_use[offset as usize..(offset + used) as usize].fill(tick);
            ring.commit(used, tick);
        }
    }
}
