// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-concurrency-host`: queues between threads, and the ready list of the scheduler.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bytemuck::Pod;
use cal3ds_api::state::{State, StateError, StateReader, StateWriter};
use parking_lot::{Condvar, Mutex};

use super::{StopToken, wait_or_stop};

/// First in, first out, for any number of threads on both sides. It has what `std::sync::mpsc` has not: a look
/// at the length without a lock, and a wait that a stop request ends.
pub struct Queue<T> {
    items: Arc<(Mutex<VecDeque<T>>, Condvar)>,
    /// A copy of the length, so that polling an empty queue costs one load.
    len: AtomicUsize,
    capacity: usize,
}

impl<T: Send + 'static> Default for Queue<T> {
    fn default() -> Self {
        Self::bounded(usize::MAX)
    }
}

impl<T: Send + 'static> Queue<T> {
    pub fn new() -> Self {
        Self::default()
    }
    /// Holds at most `capacity` items, which is not 0.
    pub fn bounded(capacity: usize) -> Self {
        assert!(capacity != 0);
        Self { items: Arc::default(), len: AtomicUsize::new(0), capacity }
    }

    /// Waits while the queue is full.
    pub fn push(&self, item: T) {
        let mut items = self.items.0.lock();
        self.items.1.wait_while(&mut items, |items| items.len() == self.capacity);
        self.add(&mut items, item);
    }
    /// Gives the item back if the queue is full.
    pub fn try_push(&self, item: T) -> Result<(), T> {
        let mut items = self.items.0.lock();
        if items.len() == self.capacity {
            return Err(item);
        }
        self.add(&mut items, item);
        Ok(())
    }
    // One condition variable is enough: nobody waits for room and for an item at the same time.
    fn add(&self, items: &mut VecDeque<T>, item: T) {
        items.push_back(item);
        self.len.store(items.len(), Ordering::Release);
        self.items.1.notify_one();
    }

    pub fn pop(&self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        self.take(&mut self.items.0.lock())
    }
    /// Waits for an item. `None` once `stop` is asked for, even if there are items.
    pub fn pop_wait(&self, stop: &StopToken) -> Option<T> {
        if !stop.is_stopped()
            && let Some(item) = self.pop()
        {
            return Some(item);
        }
        self.take(&mut *wait_or_stop(&self.items, stop, |items| !items.is_empty())?)
    }
    fn take(&self, items: &mut VecDeque<T>) -> Option<T> {
        let item = items.pop_front()?;
        self.len.store(items.len(), Ordering::Release);
        if items.len() + 1 == self.capacity {
            self.items.1.notify_all();
        }
        Some(item)
    }

    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn clear(&self) {
        let mut items = self.items.0.lock();
        let dropped = std::mem::take(&mut *items);
        self.len.store(0, Ordering::Release);
        self.items.1.notify_all();
        drop(items);
        drop(dropped);
    }
}

/// On cache lines of its own, so that the two sides of a ring do not slow each other down.
#[repr(align(128))]
#[derive(Default)]
struct Side {
    /// Counts on past `N` and wraps at the end of `usize`, which a power of two divides.
    index: AtomicUsize,
    busy: AtomicBool,
}

impl Side {
    /// Runs `f` with the index unless another thread is on this side.
    fn enter(&self, f: impl FnOnce(usize) -> usize) -> usize {
        if self.busy.swap(true, Ordering::Acquire) {
            return 0;
        }
        let index = self.index.load(Ordering::Relaxed);
        let count = f(index);
        self.index.store(index.wrapping_add(count), Ordering::Release);
        self.busy.store(false, Ordering::Release);
        count
    }
}

/// Lock-free ring for one producer and one consumer thread. `N` is a power of two.
///
/// A second producer at the same time finds it full, a second consumer finds it empty.
pub struct RingBuffer<T, const N: usize> {
    slots: Box<[UnsafeCell<T>]>,
    read: Side,
    write: Side,
}

// SAFETY: slots between the two indices are only read by the consumer, the others only written by the
// producer, and `Side::enter` lets one thread at a time be either.
unsafe impl<T: Send, const N: usize> Sync for RingBuffer<T, N> {}

impl<T: Copy + Default, const N: usize> Default for RingBuffer<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> RingBuffer<T, N> {
    pub fn new() -> Self {
        const { assert!(N.is_power_of_two()) };
        Self { slots: (0..N).map(|_| UnsafeCell::default()).collect(), read: Side::default(), write: Side::default() }
    }

    fn slot(&self, index: usize) -> *mut T {
        UnsafeCell::raw_get(self.slots.as_ptr()).wrapping_add(index % N)
    }

    /// Returns how many fitted.
    pub fn push(&self, items: &[T]) -> usize {
        self.write.enter(|write| {
            let used = write.wrapping_sub(self.read.index.load(Ordering::Acquire));
            let count = items.len().min(N - used);
            let first = count.min(N - write % N);
            // SAFETY: `count` slots from `write` on are free, and the first `first` of them do not wrap.
            unsafe {
                self.slot(write).copy_from_nonoverlapping(items.as_ptr(), first);
                self.slot(0).copy_from_nonoverlapping(items.as_ptr().add(first), count - first);
            }
            count
        })
    }

    /// Returns how many there were, at most `out.len()`.
    pub fn pop(&self, out: &mut [T]) -> usize {
        self.read.enter(|read| {
            let used = self.write.index.load(Ordering::Acquire).wrapping_sub(read);
            let count = out.len().min(used);
            let first = count.min(N - read % N);
            // SAFETY: `count` slots from `read` on are filled, and the first `first` of them do not wrap.
            unsafe {
                self.slot(read).copy_to_nonoverlapping(out.as_mut_ptr(), first);
                self.slot(0).copy_to_nonoverlapping(out.as_mut_ptr().add(first), count - first);
            }
            count
        })
    }

    /// Exact on the two threads that use the ring. Elsewhere an estimate between 0 and `N`.
    pub fn len(&self) -> usize {
        // `read` first: it can only come closer to a `write` that is read later.
        let read = self.read.index.load(Ordering::Acquire);
        self.write.index.load(Ordering::Acquire).wrapping_sub(read).min(N)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub const fn capacity(&self) -> usize {
        N
    }
}

/// A queue for each of `N` priorities, at most 64. Priority 0 is the best. The kernel keeps its ready threads here.
#[derive(Clone, Debug)]
pub struct ThreadQueueList<T, const N: usize> {
    /// Bit `i` is set while queue `i` has something. Every switch of threads asks, so it must not cost a search.
    filled: u64,
    queues: [VecDeque<T>; N],
}

impl<T, const N: usize> Default for ThreadQueueList<T, N> {
    fn default() -> Self {
        const { assert!(N <= 64) };
        Self { filled: 0, queues: std::array::from_fn(|_| VecDeque::new()) }
    }
}

impl<T: PartialEq, const N: usize> ThreadQueueList<T, N> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_empty(&self) -> bool {
        self.filled == 0
    }
    pub fn is_empty_at(&self, priority: u32) -> bool {
        self.queues[priority as usize].is_empty()
    }
    /// The priority an item is queued with. Searches, so it is for debugging.
    pub fn priority_of(&self, item: &T) -> Option<u32> {
        self.queues.iter().position(|q| q.contains(item)).map(|i| i as u32)
    }

    /// The longest waiting item of the best priority.
    pub fn first(&self) -> Option<&T> {
        self.queues.get(self.filled.trailing_zeros() as usize)?.front()
    }
    pub fn pop_first(&mut self) -> Option<(u32, T)> {
        self.pop_from(self.filled)
    }
    /// The same, if its priority is strictly better than `priority`.
    pub fn pop_first_better(&mut self, priority: u32) -> Option<(u32, T)> {
        self.pop_from(self.filled & 1u64.checked_shl(priority).map_or(u64::MAX, |bit| bit - 1))
    }
    fn pop_from(&mut self, candidates: u64) -> Option<(u32, T)> {
        let priority = candidates.trailing_zeros();
        let item = self.queues.get_mut(priority as usize)?.pop_front()?;
        self.update(priority);
        Some((priority, item))
    }

    pub fn push_front(&mut self, priority: u32, item: T) {
        self.queues[priority as usize].push_front(item);
        self.update(priority);
    }
    pub fn push_back(&mut self, priority: u32, item: T) {
        self.queues[priority as usize].push_back(item);
        self.update(priority);
    }
    pub fn remove(&mut self, priority: u32, item: &T) {
        self.queues[priority as usize].retain(|queued| queued != item);
        self.update(priority);
    }
    /// To the end of another queue. The item is there afterwards even if it was not in the old one.
    pub fn move_to(&mut self, item: T, old_priority: u32, new_priority: u32) {
        self.remove(old_priority, &item);
        self.push_back(new_priority, item);
    }
    /// The first of a priority goes behind the others.
    pub fn rotate(&mut self, priority: u32) {
        let queue = &mut self.queues[priority as usize];
        if !queue.is_empty() {
            queue.rotate_left(1);
        }
    }
    pub fn clear(&mut self) {
        self.queues.iter_mut().for_each(VecDeque::clear);
        self.filled = 0;
    }

    fn update(&mut self, priority: u32) {
        let bit = 1 << priority;
        if self.queues[priority as usize].is_empty() { self.filled &= !bit } else { self.filled |= bit }
    }
}

/// Which queues have something, then those queues. Checkpoints for Run-Ahead are taken every frame, and most
/// queues are empty.
impl<T: Pod + PartialEq, const N: usize> State for ThreadQueueList<T, N> {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.filled);
        for queue in self.queues.iter().filter(|q| !q.is_empty()) {
            w.pod(&(queue.len() as u64));
            let (head, tail) = queue.as_slices();
            w.bytes(bytemuck::cast_slice(head));
            w.bytes(bytemuck::cast_slice(tail));
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.clear();
        let mut left: u64 = r.pod()?;
        while left != 0 {
            let priority = left.trailing_zeros();
            left &= left - 1;
            let items: Vec<T> = r.vec()?;
            if priority as usize >= N || items.is_empty() {
                return Err(StateError::Invalid("bad thread queue"));
            }
            self.queues[priority as usize].extend(items);
            self.update(priority);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::state::StateMode;
    use std::time::Duration;

    #[test]
    fn queue_keeps_order_and_clears() {
        let queue = Queue::new();
        assert_eq!(queue.pop(), None);
        for i in 0..5 {
            queue.push(i);
        }
        assert_eq!(queue.len(), 5);
        assert_eq!((queue.pop(), queue.pop()), (Some(0), Some(1)));
        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn bounded_queue_passes_everything_between_many_threads() {
        let queue = Queue::bounded(3);
        let stop = StopToken::new();
        let sum = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let consumers: Vec<_> = (0..3)
                .map(|_| {
                    s.spawn(|| {
                        // 0 ends one consumer.
                        while let Some(item @ 1..) = queue.pop_wait(&stop) {
                            sum.fetch_add(item, Ordering::SeqCst);
                        }
                    })
                })
                .collect();
            let producers: Vec<_> = (0..4).map(|_| s.spawn(|| (1..=2000).for_each(|i| queue.push(i)))).collect();
            producers.into_iter().for_each(|p| p.join().unwrap());
            (0..3).for_each(|_| queue.push(0));
            consumers.into_iter().for_each(|c| c.join().unwrap());
        });
        assert_eq!(sum.load(Ordering::SeqCst), 4 * 2000 * 2001 / 2);
        for i in 0..3 {
            assert_eq!(queue.try_push(i), Ok(()));
        }
        assert_eq!(queue.try_push(9), Err(9));
    }

    #[test]
    fn stop_ends_the_wait_and_wins_over_items() {
        let queue = Queue::<u32>::new();
        let stop = StopToken::new();
        std::thread::scope(|s| {
            let waiter = s.spawn(|| queue.pop_wait(&stop));
            std::thread::sleep(Duration::from_millis(5));
            stop.stop();
            assert_eq!(waiter.join().unwrap(), None);
        });
        queue.push(1);
        assert_eq!(queue.pop_wait(&stop), None);
        assert_eq!(queue.pop_wait(&StopToken::new()), Some(1));
    }

    #[test]
    fn ring_takes_what_fits_and_wraps() {
        let ring = RingBuffer::<[i16; 2], 8>::new();
        // The indices are about to pass the end of `usize`.
        ring.read.index.store(usize::MAX - 2, Ordering::SeqCst);
        ring.write.index.store(usize::MAX - 2, Ordering::SeqCst);
        let input: Vec<[i16; 2]> = (0..10).map(|i| [i, -i]).collect();
        let mut out = [[0; 2]; 10];
        assert_eq!(ring.push(&input), 8);
        assert_eq!(ring.push(&input), 0);
        assert_eq!(ring.len(), ring.capacity());
        assert_eq!(ring.pop(&mut out[..5]), 5);
        assert_eq!(out[..5], input[..5]);
        assert_eq!(ring.push(&input[8..]), 2);
        assert_eq!(ring.pop(&mut out), 5);
        assert_eq!(out[..5], input[5..]);
        assert_eq!(ring.pop(&mut out), 0);
        assert!(ring.is_empty());
    }

    #[test]
    fn ring_between_two_threads() {
        const COUNT: u32 = 200_000;
        let ring = RingBuffer::<u32, 64>::new();
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut next = 0;
                while next < COUNT {
                    let batch: Vec<u32> = (next..COUNT.min(next + next % 90 + 1)).collect();
                    let pushed = ring.push(&batch);
                    next += pushed as u32;
                    if pushed == 0 {
                        std::thread::yield_now();
                    }
                }
            });
            let (mut next, mut out) = (0, [0; 50]);
            while next < COUNT {
                let popped = ring.pop(&mut out);
                for value in &out[..popped] {
                    assert_eq!(*value, next);
                    next += 1;
                }
                if popped == 0 {
                    std::thread::yield_now();
                }
            }
        });
    }

    fn reload(list: &ThreadQueueList<i32, 64>) -> ThreadQueueList<i32, 64> {
        let mut out = Vec::new();
        list.save(&mut StateWriter::new(&mut out, StateMode::SaveState));
        let mut loaded = ThreadQueueList::new();
        loaded.push_back(5, 1234); // What was there before is gone after the load.
        let mut reader = StateReader::new(&out, StateMode::SaveState);
        loaded.load(&mut reader).unwrap();
        assert_eq!(reader.remaining(), 0);
        loaded
    }

    /// The case "ThreadQueueList: bitmask priority operations and serialization round-trip" of core_timing.cpp.
    #[test]
    fn thread_queue_list_cpp_case() {
        let mut q = ThreadQueueList::<i32, 64>::new();
        assert!(q.is_empty());
        assert_eq!(q.first(), None);
        assert_eq!(q.pop_first(), None);
        assert_eq!(q.pop_first_better(0), None);
        assert_eq!(q.pop_first_better(63), None);
        q.push_back(63, 100);
        q.push_back(0, 1);
        q.push_back(24, 24);
        q.push_front(24, 23);
        assert_eq!(q.first(), Some(&1));
        assert_eq!(q.pop_first_better(0), None);
        assert_eq!(q.pop_first_better(1), Some((0, 1)));
        assert_eq!(q.first(), Some(&23));
        q.move_to(100, 63, 10);
        assert_eq!(q.first(), Some(&100));
        assert_eq!(q.priority_of(&100), Some(10));

        let mut loaded = reload(&q);
        assert_eq!(loaded.first(), Some(&100));
        assert_eq!(loaded.pop_first_better(24), Some((10, 100)));
        assert_eq!(loaded.pop_first(), Some((24, 23)));
        assert_eq!(loaded.pop_first(), Some((24, 24)));
        assert!(loaded.is_empty());

        q.remove(10, &100);
        q.remove(24, &23);
        q.remove(24, &24);
        assert!(q.is_empty());
    }

    #[test]
    fn thread_queue_list_matches_a_sorted_list() {
        let mut list = ThreadQueueList::<i32, 64>::new();
        let mut model: Vec<(u32, i32)> = Vec::new(); // Best first.
        let mut seed = 1u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % below
        };
        for step in 0..20_000 {
            let (priority, item) = (random(64), random(40) as i32);
            let start = model.partition_point(|e| e.0 < priority);
            let end = model.partition_point(|e| e.0 <= priority);
            match random(9) {
                0 | 1 => {
                    list.push_back(priority, item);
                    model.insert(end, (priority, item));
                }
                2 => {
                    list.push_front(priority, item);
                    model.insert(start, (priority, item));
                }
                3 => {
                    let expected = (!model.is_empty()).then(|| model.remove(0));
                    assert_eq!(list.pop_first(), expected);
                }
                4 | 5 => {
                    let limit = priority + random(3); // Up to 65, past the last priority.
                    let expected = model.first().is_some_and(|e| e.0 < limit).then(|| model.remove(0));
                    assert_eq!(list.pop_first_better(limit), expected);
                }
                6 => {
                    list.remove(priority, &item);
                    model.retain(|e| *e != (priority, item));
                }
                7 => {
                    let old = random(64);
                    list.move_to(item, old, priority);
                    model.retain(|e| *e != (old, item));
                    model.insert(model.partition_point(|e| e.0 <= priority), (priority, item));
                }
                _ => {
                    list.rotate(priority);
                    model[start..end].rotate_left(usize::from(start != end));
                }
            }
            assert_eq!(list.first(), model.first().map(|e| &e.1));
            assert_eq!(list.is_empty(), model.is_empty());
            assert_eq!(list.is_empty_at(priority), !model.iter().any(|e| e.0 == priority));
            if step % 500 == 0 {
                list = reload(&list);
            }
        }
        while let Some(entry) = list.pop_first() {
            assert_eq!(entry, model.remove(0));
        }
        assert!(model.is_empty());
    }

    #[test]
    fn a_bad_thread_queue_state_is_refused() {
        let load = |mask: u64, count: u64| {
            let mut data = mask.to_le_bytes().to_vec();
            data.extend(count.to_le_bytes());
            data.extend([0; 16]);
            ThreadQueueList::<i32, 8>::new().load(&mut StateReader::new(&data, StateMode::SaveState))
        };
        assert_eq!(load(1 << 7, 4), Ok(()));
        assert!(load(1 << 8, 1).is_err());
        assert!(load(1, 0).is_err());
        assert_eq!(load(1, 5), Err(StateError::Truncated));
    }
}
