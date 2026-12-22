// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-device`: Vulkan instance, device, feature and format negotiation, allocator, image memory blocks.
//!
//! Memory for the images of surfaces, in blocks that a thread of its own asks the driver for ahead of need.
//!
//! The kernel hands memory over at a few hundred megabytes a second: 100 ms for 256 MiB on an Adreno 722. On
//! the thread that makes images, which decodes the game's commands, that is a stutter. So a block is asked
//! for when the free space falls under a mark, by a thread that nothing waits for, and with no lock held.
//! Only when images take more at once than was kept ahead does their maker wait.
//!
//! Images of more than half a block, and those the driver wants to give memory of their own, are not for here.

use ash::vk;
use parking_lot::{Condvar, Mutex};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The driver, as far as blocks need it.
pub(super) trait Source: Send + Sync + 'static {
    fn allocate(&self, size: u64) -> Result<vk::DeviceMemory, vk::Result>;
    fn free(&self, memory: vk::DeviceMemory);
}

/// The part of a block that an image has. Goes back through [`ImageMemory::free`].
#[derive(Debug)]
pub(super) struct Place {
    pub memory: vk::DeviceMemory,
    pub offset: u64,
    size: u64,
}

/// What is free in a block: size by offset. Two stretches never touch.
struct Book(BTreeMap<u64, u64>);
impl Book {
    fn new(size: u64) -> Self {
        Self(BTreeMap::from([(0, size)]))
    }
    /// The smallest stretch that fits, so that large ones stay whole.
    fn take(&mut self, size: u64, alignment: u64) -> Option<u64> {
        let fits = |(&start, &free): (&u64, &u64)| {
            let offset = start.next_multiple_of(alignment.max(1));
            (offset + size <= start + free).then_some((free, start, offset))
        };
        let (free, start, offset) = self.0.iter().filter_map(fits).min()?;
        self.0.remove(&start);
        if offset > start {
            self.0.insert(start, offset - start);
        }
        let (end, free_end) = (offset + size, start + free);
        if free_end > end {
            self.0.insert(end, free_end - end);
        }
        Some(offset)
    }
    fn give_back(&mut self, mut offset: u64, mut size: u64) {
        if let Some(after) = self.0.remove(&(offset + size)) {
            size += after;
        }
        if let Some((&before, &free)) = self.0.range(..offset).next_back()
            && before + free == offset
        {
            offset = before;
            size += free;
        }
        self.0.insert(offset, size);
    }
}

struct Block {
    memory: vk::DeviceMemory,
    book: Book,
    used: u64,
}

#[derive(Default)]
struct State {
    blocks: Vec<Block>,
    /// Blocks left empty that are to be given back to the driver.
    retired: Vec<vk::DeviceMemory>,
    /// What is free in all the blocks together.
    free: u64,
    /// A block is being asked for ahead.
    growing: bool,
    /// The driver had no block to give. It is not asked again.
    failed: bool,
    stop: bool,
    made: u32,
    not_here: u32,
    waits: u32,
}

struct Shared {
    source: Box<dyn Source>,
    block_size: u64,
    /// Free space under which the next block is asked for.
    headroom: u64,
    state: Mutex<State>,
    wake: Condvar,
    grown: Condvar,
}

pub(super) struct ImageMemory {
    shared: Arc<Shared>,
    memory_type: u32,
    worker: Option<JoinHandle<()>>,
}

impl ImageMemory {
    pub fn new(source: impl Source, memory_type: u32, block_size: u64) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            source: Box::new(source),
            block_size,
            headroom: block_size / 2,
            // The first block, while the game starts.
            state: Mutex::new(State { growing: true, ..Default::default() }),
            wake: Condvar::new(),
            grown: Condvar::new(),
        });
        let of_worker = shared.clone();
        let worker = std::thread::Builder::new().name("ImageMemory".into()).spawn(move || of_worker.work())?;
        Ok(Self { shared, memory_type, worker: Some(worker) })
    }

    /// `None` if the image is not one for here, or there is no memory. `own` if the driver would rather give
    /// it memory of its own.
    pub fn take(&self, need: &vk::MemoryRequirements, own: bool) -> Option<Place> {
        let shared = &*self.shared;
        let reason = if own {
            "the driver wants memory of its own for it"
        } else if need.size > shared.block_size / 2 {
            "more than half a block"
        } else if need.memory_type_bits & (1 << self.memory_type) == 0 {
            "another kind of memory"
        } else {
            return shared.take(need);
        };
        let mut state = shared.state.lock();
        state.not_here += 1;
        if state.not_here == 1 {
            log::info!(
                target: "Render.Vulkan",
                "Image memory: an image of {} KiB is not for the blocks ({reason}); such images get their own",
                need.size >> 10
            );
        }
        None
    }

    /// Destroy the image first.
    pub fn free(&self, place: Place) {
        let shared = &*self.shared;
        let mut state = shared.state.lock();
        let Some(index) = state.blocks.iter().position(|block| block.memory == place.memory) else { return };
        let block = &mut state.blocks[index];
        block.book.give_back(place.offset, place.size);
        block.used -= place.size;
        let empty = block.used == 0;
        state.free += place.size;
        // An empty block goes back to the driver once there is a block's worth free beside it and the
        // headroom. Sooner, and it would be asked for again at the next image.
        if empty && state.free >= 2 * shared.block_size + shared.headroom {
            let block = state.blocks.remove(index);
            state.retired.push(block.memory);
            state.free -= shared.block_size;
            shared.wake.notify_one();
        }
    }
}

impl Drop for ImageMemory {
    fn drop(&mut self) {
        self.shared.state.lock().stop = true;
        self.shared.wake.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let state = self.shared.state.lock();
        let blocks = state.blocks.iter().map(|block| block.memory);
        blocks.chain(state.retired.iter().copied()).for_each(|memory| self.shared.source.free(memory));
        log::info!(
            target: "Render.Vulkan",
            "Image memory: {} images made in its blocks, {} not for it, {} times the maker waited for a block",
            state.made, state.not_here, state.waits
        );
    }
}

impl Shared {
    fn make_block(&self, how: &str) -> Option<Block> {
        let start = Instant::now();
        let memory = match self.source.allocate(self.block_size) {
            Ok(memory) => memory,
            Err(error) => {
                log::warn!(target: "Render.Vulkan", "Image memory: the driver gave no block ({error:?})");
                return None;
            }
        };
        log::info!(
            target: "Render.Vulkan",
            "Image memory: a block of {} MiB from the driver in {:.1} ms, {how}",
            self.block_size >> 20, milliseconds(start.elapsed())
        );
        Some(Block { memory, book: Book::new(self.block_size), used: 0 })
    }

    /// The thread that asks ahead, and gives back the blocks left empty.
    fn work(&self) {
        let mut state = self.state.lock();
        loop {
            self.wake.wait_while(&mut state, |state| !state.stop && !state.growing && state.retired.is_empty());
            if state.stop {
                // Whoever waits for a block is not left waiting.
                state.growing = false;
                state.failed = true;
                self.grown.notify_all();
                return;
            }
            // Calls into the kernel, with nothing locked.
            if !state.retired.is_empty() {
                let retired = std::mem::take(&mut state.retired);
                parking_lot::MutexGuard::unlocked(&mut state, || {
                    retired.into_iter().for_each(|memory| self.source.free(memory));
                });
                continue;
            }
            let block = parking_lot::MutexGuard::unlocked(&mut state, || self.make_block("ahead of need"));
            self.add(&mut state, block);
            state.growing = false;
            self.grown.notify_all();
        }
    }

    fn add(&self, state: &mut State, block: Option<Block>) {
        match block {
            Some(block) => {
                state.blocks.push(block);
                state.free += self.block_size;
            }
            None => state.failed = true,
        }
    }

    fn take(&self, need: &vk::MemoryRequirements) -> Option<Place> {
        let mut state = self.state.lock();
        let mut waiting: Option<Instant> = None;
        let place = loop {
            let found = state.blocks.iter_mut().find_map(|block| {
                let offset = block.book.take(need.size, need.alignment)?;
                block.used += need.size;
                Some(Place { memory: block.memory, offset, size: need.size })
            });
            if let Some(place) = found {
                break place;
            }
            if state.failed {
                return None;
            }
            if waiting.is_none() {
                state.waits += 1;
                waiting = Some(Instant::now());
            }
            if state.growing {
                // More at once than was kept ahead: wait for the block under way.
                self.grown.wait_while(&mut state, |state| state.growing);
            } else {
                // Nothing under way, what is free is in pieces too small.
                let make = || self.make_block("by the thread that needs it");
                let block = parking_lot::MutexGuard::unlocked(&mut state, make);
                self.add(&mut state, block);
            }
        };
        state.free -= need.size;
        state.made += 1;
        if state.free < self.headroom && !state.growing && !state.failed {
            state.growing = true;
            self.wake.notify_one();
        }
        drop(state);
        if let Some(start) = waiting {
            log::info!(
                target: "Render.Vulkan",
                "Image memory: an image of {} KiB waited {:.1} ms for a block",
                need.size >> 10, milliseconds(start.elapsed())
            );
        }
        Some(place)
    }
}

pub(super) fn milliseconds(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    const BLOCK: u64 = 1 << 20;

    #[derive(Default)]
    struct Driver {
        /// Blocks it still has to give.
        left: u64,
        made: u64,
        live: Vec<u64>,
    }
    #[derive(Clone)]
    struct Fake(Arc<Mutex<Driver>>);
    impl Fake {
        fn new(left: u64) -> Self {
            Self(Arc::new(Mutex::new(Driver { left, ..Default::default() })))
        }
        fn live(&self) -> usize {
            self.0.lock().live.len()
        }
    }
    impl Source for Fake {
        fn allocate(&self, size: u64) -> Result<vk::DeviceMemory, vk::Result> {
            assert_eq!(size, BLOCK);
            let mut driver = self.0.lock();
            if driver.left == 0 {
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            }
            driver.left -= 1;
            driver.made += 1;
            let handle = driver.made;
            driver.live.push(handle);
            Ok(vk::DeviceMemory::from_raw(handle))
        }
        fn free(&self, memory: vk::DeviceMemory) {
            let mut driver = self.0.lock();
            let index = driver.live.iter().position(|&live| live == memory.as_raw());
            driver.live.remove(index.expect("freed once"));
        }
    }
    fn need(size: u64) -> vk::MemoryRequirements {
        vk::MemoryRequirements { size, alignment: 4096, memory_type_bits: 0b10 }
    }
    fn settle(memory: &ImageMemory) {
        while memory.shared.state.lock().growing {
            std::thread::yield_now();
        }
    }
    /// The thread gives blocks back with nothing locked, so its state does not say when that is done.
    fn wait_for_live(driver: &Fake, blocks: usize) {
        let start = Instant::now();
        while driver.live() != blocks {
            assert!(start.elapsed() < Duration::from_secs(10), "{} blocks, not {blocks}", driver.live());
            std::thread::yield_now();
        }
    }

    /// Against a map of single units, with random sizes and alignments.
    #[test]
    fn book_never_overlaps_and_merges() {
        let mut book = Book::new(256);
        let mut used = [false; 256];
        let mut held: Vec<(u64, u64)> = Vec::new();
        let mut random = 1u32;
        let mut next = |below: u32| {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            u64::from((random >> 16) % below)
        };
        for _ in 0..20_000 {
            if next(2) == 0 && !held.is_empty() {
                let (offset, size) = held.swap_remove(next(held.len() as u32) as usize);
                used[offset as usize..(offset + size) as usize].fill(false);
                book.give_back(offset, size);
            } else {
                let (size, alignment) = (next(40) + 1, 1 << next(5));
                let free = |offset: u64| {
                    offset + size <= 256 && !used[offset as usize..(offset + size) as usize].contains(&true)
                };
                let possible = (0..256).step_by(alignment as usize).any(free);
                let got = book.take(size, alignment);
                assert_eq!(got.is_some(), possible);
                if let Some(offset) = got {
                    assert!(free(offset) && offset % alignment == 0);
                    used[offset as usize..(offset + size) as usize].fill(true);
                    held.push((offset, size));
                }
            }
        }
        held.into_iter().for_each(|(offset, size)| book.give_back(offset, size));
        assert_eq!(book.0, BTreeMap::from([(0, 256)]));
    }

    #[test]
    fn grows_ahead_and_gives_empty_blocks_back() {
        let driver = Fake::new(100);
        let memory = ImageMemory::new(driver.clone(), 1, BLOCK).unwrap();
        settle(&memory);
        assert_eq!(driver.live(), 1);
        // At half a block free nothing happens yet, under it the next one comes.
        let first = memory.take(&need(BLOCK / 2), false).unwrap();
        settle(&memory);
        assert_eq!(driver.live(), 1);
        let second = memory.take(&need(4096), false).unwrap();
        settle(&memory);
        assert_eq!(driver.live(), 2);
        assert_eq!(first.memory, second.memory);
        assert_ne!(first.offset, second.offset);

        let more: Vec<_> = (0..6).map(|_| memory.take(&need(BLOCK / 2), false).unwrap()).collect();
        settle(&memory);
        let most = driver.live();
        assert!(most >= 4);
        for place in more.into_iter().chain([first, second]) {
            memory.free(place);
        }
        // Two stay: a block's worth and the headroom are free without the third.
        wait_for_live(&driver, 2);
        assert_eq!(memory.shared.state.lock().free, 2 * BLOCK);
        drop(memory);
        assert_eq!(driver.live(), 0);
    }

    #[test]
    fn some_images_are_not_for_here() {
        let memory = ImageMemory::new(Fake::new(9), 1, BLOCK).unwrap();
        assert!(memory.take(&need(4096), true).is_none());
        assert!(memory.take(&need(BLOCK / 2 + 1), false).is_none());
        assert!(memory.take(&vk::MemoryRequirements { memory_type_bits: 0b101, ..need(4096) }, false).is_none());
        assert_eq!(memory.shared.state.lock().not_here, 3);
        assert!(memory.take(&need(4096), false).is_some());
    }

    #[test]
    fn a_driver_without_memory_does_not_block() {
        let driver = Fake::new(1);
        let memory = ImageMemory::new(driver.clone(), 1, BLOCK).unwrap();
        let taken: Vec<_> = (0..3).map(|_| memory.take(&need(BLOCK / 2), false)).collect();
        assert!(taken[0].is_some() && taken[1].is_some() && taken[2].is_none());
        // What is given back is still used.
        memory.free(taken.into_iter().next().unwrap().unwrap());
        assert!(memory.take(&need(BLOCK / 2), false).is_some());
        drop(memory);
        assert_eq!(driver.live(), 0);
    }

    #[test]
    fn many_threads() {
        let driver = Fake::new(1000);
        let memory = ImageMemory::new(driver.clone(), 1, BLOCK).unwrap();
        std::thread::scope(|scope| {
            for thread in 0..4u64 {
                let memory = &memory;
                scope.spawn(move || {
                    for round in 0..200 {
                        let sizes = (1..9).map(|n| n * 16384 * (1 + (round + thread) % 4));
                        let held: Vec<_> = sizes.map(|size| memory.take(&need(size), false).unwrap()).collect();
                        held.into_iter().for_each(|place| memory.free(place));
                    }
                });
            }
        });
        settle(&memory);
        let state = memory.shared.state.lock();
        assert_eq!(state.free, state.blocks.len() as u64 * BLOCK);
        assert!(state.blocks.len() <= 4, "{}", state.blocks.len());
        drop(state);
        drop(memory);
        assert_eq!(driver.live(), 0);
    }
}
