// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: how long the GPU takes, from time stamps in the command buffers.
//!
//! The thread that records writes them, another one takes them in. One stretch at a time is open in each meter.
//! The GPU must be done with a meter before it is dropped.

use crate::Device;
use ash::vk;
use cal3ds_common::logging::PROFILING;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

/// Pairs of time stamps with something said about each.
struct Stamps<T> {
    device: Arc<Device>,
    /// Null if the device cannot write time stamps.
    pool: vk::QueryPool,
    clock: Clock,
    slots: Mutex<Slots<T>>,
}
#[derive(Clone, Copy, Default)]
struct Clock {
    /// Nanoseconds.
    period: f64,
    valid: u64,
}
impl Clock {
    fn time(self, ticks: u64) -> Duration {
        Duration::from_nanos((ticks as f64 * self.period) as u64)
    }
    /// Zero for an end before the beginning.
    fn between(self, [begin, end]: [u64; 2]) -> Duration {
        self.time((end & self.valid).saturating_sub(begin & self.valid))
    }
}

struct Slots<T> {
    next: u32,
    open: Option<u32>,
    /// Recorded and not taken in yet, oldest first.
    pending: VecDeque<(u32, T)>,
    /// Where the stretch that had the slot last began. Tells the old figures of a slot, which the GPU has not come to
    /// clearing yet, from new ones.
    last_begin: Vec<u64>,
}
impl<T: Copy> Slots<T> {
    fn new(count: u32) -> Self {
        Self { next: 0, open: None, pending: VecDeque::new(), last_begin: vec![0; count as usize] }
    }
    /// Slots are handed out and taken in in the same order, so with one to spare the next one is not among those that
    /// still wait. What finds no room is not measured.
    fn open(&mut self) -> Option<u32> {
        let count = self.last_begin.len();
        self.open = (self.pending.len() < count - 1).then_some(self.next);
        if self.open.is_some() {
            self.next = (self.next + 1) % count as u32;
        }
        self.open
    }
    fn close(&mut self, about: T) -> Option<u32> {
        let slot = self.open.take()?;
        self.pending.push_back((slot, about));
        Some(slot)
    }
    /// Takes off the oldest one, if `read` has its stamps and they are not those of the last use of the slot.
    fn take(&mut self, read: impl FnOnce(u32) -> Option<[u64; 2]>) -> Option<(u32, T, [u64; 2])> {
        let &(slot, about) = self.pending.front()?;
        let stamps = read(slot)?;
        if std::mem::replace(&mut self.last_begin[slot as usize], stamps[0]) == stamps[0] {
            return None;
        }
        self.pending.pop_front();
        Some((slot, about, stamps))
    }
}

impl<T: Copy> Stamps<T> {
    fn new(device: &Arc<Device>, count: u32) -> Self {
        // SAFETY: queries, and a pool that lives as long as this.
        let (bits, period, pool) = unsafe {
            let families = device.instance.get_physical_device_queue_family_properties(device.physical);
            let bits = families.get(device.graphics.0 as usize).map_or(0, |family| family.timestamp_valid_bits);
            let period = device.instance.get_physical_device_properties(device.physical).limits.timestamp_period;
            let info = vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(count * 2);
            let pool = (bits != 0).then(|| device.raw.create_query_pool(&info, None));
            (bits, period, pool)
        };
        let pool = pool.and_then(|pool| {
            pool.inspect_err(|error| {
                log::warn!(target: "Render.Vulkan", "No timestamp queries, GPU time is not measured: {error}");
            })
            .ok()
        });
        Self {
            device: device.clone(),
            pool: pool.unwrap_or_default(),
            clock: Clock { period: period.into(), valid: u64::MAX.checked_shr(64 - bits.min(64)).unwrap_or(0) },
            slots: Mutex::new(Slots::new(count)),
        }
    }
    fn is_available(&self) -> bool {
        self.pool != vk::QueryPool::null()
    }
    fn begin(&self, commands: vk::CommandBuffer, stage: vk::PipelineStageFlags) -> Option<u32> {
        if !self.is_available() {
            return None;
        }
        let slot = self.slots.lock().open()?;
        // SAFETY: the command buffer is being recorded, and the GPU is done with the slot.
        unsafe {
            self.device.raw.cmd_reset_query_pool(commands, self.pool, slot * 2, 2);
            self.device.raw.cmd_write_timestamp(commands, stage, self.pool, slot * 2);
        }
        Some(slot)
    }
    /// At the bottom of the pipe: when what was recorded before is done, not when the GPU has read as far as this.
    fn end(&self, commands: vk::CommandBuffer, about: T) {
        if let Some(slot) = self.slots.lock().close(about) {
            let stage = vk::PipelineStageFlags::BOTTOM_OF_PIPE;
            // SAFETY: as in `begin`.
            unsafe { self.device.raw.cmd_write_timestamp(commands, stage, self.pool, slot * 2 + 1) };
        }
    }
    /// The oldest stretch that is finished and was not taken in yet.
    fn take(&self) -> Option<(u32, T, [u64; 2])> {
        self.slots.lock().take(|slot| {
            // Each with whether it is there.
            let mut stamps = [[0_u64; 2]; 2];
            let flags = vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WITH_AVAILABILITY;
            // SAFETY: the slot was handed out by this pool.
            let read = unsafe { self.device.raw.get_query_pool_results(self.pool, slot * 2, &mut stamps, flags) };
            (read.is_ok() && stamps[0][1] != 0 && stamps[1][1] != 0).then_some([stamps[0][0], stamps[1][0]])
        })
    }
}
impl<T> Drop for Stamps<T> {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU. A null pool is ignored.
        unsafe { self.device.raw.destroy_query_pool(self.pool, None) };
    }
}

/// Measures how long the GPU works on what is sent to it. A time stamp is written at the start and at the end of every
/// submission, and once the GPU is done with them the stretches between the two are added up, each from where the one
/// before ended. The stamps are only compared within a submission and with the one before: the counter behind them need
/// not keep running while the GPU has nothing to do.
pub(super) struct GpuTimeMeter {
    stamps: Stamps<u64>,
    enabled: AtomicBool,
    busy: Mutex<Busy>,
}
/// Adds up stretches that may overlap.
#[derive(Default)]
struct Busy {
    last_end: u64,
}
impl Busy {
    fn add(&mut self, begin: u64, end: u64) -> u64 {
        if end < self.last_end {
            // Submissions end in the order they were made, so the GPU's counter started again: some devices stop it when
            // the GPU is powered down between frames that come far apart.
            self.last_end = 0;
        }
        // The GPU may have read the start of a submission while it still worked on the one before.
        let start = begin.max(self.last_end);
        self.last_end = self.last_end.max(end);
        end.saturating_sub(start)
    }
}
impl GpuTimeMeter {
    pub fn new(device: &Arc<Device>) -> Self {
        Self { stamps: Stamps::new(device, 128), enabled: AtomicBool::new(false), busy: Default::default() }
    }
    pub fn is_available(&self) -> bool {
        self.stamps.is_available()
    }
    /// Counts for the submissions begun from now on.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Relaxed);
    }
    /// At the start of a command buffer.
    pub fn begin(&self, commands: vk::CommandBuffer) {
        if self.enabled.load(Relaxed) {
            self.stamps.begin(commands, vk::PipelineStageFlags::TOP_OF_PIPE);
        }
    }
    /// At the end of that command buffer, which is submitted as `tick`.
    pub fn end(&self, commands: vk::CommandBuffer, tick: u64) {
        self.stamps.end(commands, tick);
    }
    /// The time the GPU worked on the submissions up to `finished` that were not taken in yet. It must be done with them.
    pub fn collect(&self, finished: u64) -> Duration {
        let (Stamps { device, pool, clock, slots }, mut busy) = (&self.stamps, self.busy.lock());
        let mut ticks = 0;
        // The slot stays in the queue while it is read, which keeps it from being handed out again.
        while let Some((slot, _)) = { slots.lock().pending.front().copied().filter(|&(_, tick)| tick <= finished) } {
            let mut stamps = [0_u64; 2];
            // SAFETY: the slot was handed out by this pool.
            let read = unsafe {
                device.raw.get_query_pool_results(*pool, slot * 2, &mut stamps, vk::QueryResultFlags::TYPE_64)
            };
            slots.lock().pending.pop_front();
            if read.is_ok() {
                let [begin, end] = stamps.map(|stamp| stamp & clock.valid);
                ticks += busy.add(begin, end);
            }
        }
        clock.time(ticks)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpanSum {
    pub time: Duration,
    pub spans: u32,
}

/// Measures how long the GPU takes for stretches of command buffers, of up to four kinds. It needs to know of no
/// submissions: a stretch is taken in once its time stamps are there.
pub struct GpuSpanMeter(Stamps<usize>);
impl GpuSpanMeter {
    pub const KINDS: usize = 4;

    pub fn new(device: &Arc<Device>) -> Self {
        Self(Stamps::new(device, 64))
    }
    /// Outside of a render pass, in a recorded command.
    pub fn begin(&self, commands: vk::CommandBuffer) {
        // At the bottom of the pipe: what came before is done then.
        self.0.begin(commands, vk::PipelineStageFlags::BOTTOM_OF_PIPE);
    }
    pub fn end(&self, commands: vk::CommandBuffer, kind: usize) {
        assert!(kind < Self::KINDS);
        self.0.end(commands, kind);
    }
    /// The stretches that were finished since the last call, by kind.
    pub fn take(&self) -> [SpanSum; Self::KINDS] {
        let mut sums = [SpanSum::default(); Self::KINDS];
        while let Some((_, kind, stamps)) = self.0.take() {
            sums[kind].time += self.0.clock.between(stamps);
            sums[kind].spans += 1;
        }
        sums
    }
}

/// What a pass draws into, and what it does to that as it begins and ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassTarget {
    pub framebuffer: vk::Framebuffer,
    pub width: u32,
    pub height: u32,
    /// Pixel formats, as numbers.
    pub color: u32,
    pub depth: u32,
    /// 1: loads colour, 2: loads depth, 4: stores depth.
    pub loads: u32,
    /// Of a pass with a run of draws whose depth can be drawn first: 1 if it was, 2 if it was not, to compare the two.
    pub depth_first: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassSum {
    pub target: PassTarget,
    pub time: Duration,
    pub passes: u32,
    pub draws: u32,
    /// Runs of the fragment shader in those passes, 0 while they are not counted. Against the pixels of the area: how
    /// often a pixel is shaded.
    pub fragments: u64,
}
#[derive(Clone, Copy)]
struct Pass {
    target: PassTarget,
    draws: u32,
    counted: bool,
}

/// Measures how long the GPU takes for each render pass, and adds it up by what they draw into.
pub struct GpuPassMeter {
    stamps: Stamps<Pass>,
    /// Runs of the fragment shader, a query for each slot. Null where the device does not count them.
    counts: vk::QueryPool,
    wants_fragments: AtomicBool,
    /// The slot whose count is open.
    counting: Mutex<Option<u32>>,
}
impl GpuPassMeter {
    pub fn new(device: &Arc<Device>) -> Self {
        const SLOTS: u32 = 512;
        let stamps = Stamps::new(device, SLOTS);
        // SAFETY: a query, and a pool that lives as long as this. Only such a build turns the feature on.
        let counts = unsafe {
            let info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::PIPELINE_STATISTICS)
                .query_count(SLOTS)
                .pipeline_statistics(vk::QueryPipelineStatisticFlags::FRAGMENT_SHADER_INVOCATIONS);
            let counts = PROFILING
                && stamps.is_available()
                && device.instance.get_physical_device_features(device.physical).pipeline_statistics_query != vk::FALSE;
            counts.then(|| device.raw.create_query_pool(&info, None).ok()).flatten().unwrap_or_default()
        };
        Self { stamps, counts, wants_fragments: AtomicBool::new(false), counting: Default::default() }
    }
    /// Counts what the fragment shaders of a pass run, while hitches are tracked. Only a profiling build can.
    pub fn count_fragments(&self, on: bool) {
        self.wants_fragments.store(on, Relaxed);
    }
    /// Before the pass begins, in a recorded command.
    pub fn begin(&self, commands: vk::CommandBuffer) {
        let slot = self.stamps.begin(commands, vk::PipelineStageFlags::BOTTOM_OF_PIPE);
        let slot = slot.filter(|_| self.counts != vk::QueryPool::null() && self.wants_fragments.load(Relaxed));
        *self.counting.lock() = slot;
        if let Some(slot) = slot {
            let raw = &self.stamps.device.raw;
            // SAFETY: as in `Stamps::begin`. The count spans the pass: begun before it and ended after it.
            unsafe {
                raw.cmd_reset_query_pool(commands, self.counts, slot, 1);
                raw.cmd_begin_query(commands, self.counts, slot, vk::QueryControlFlags::empty());
            }
        }
    }
    /// After it has ended.
    pub fn end(&self, commands: vk::CommandBuffer, target: &PassTarget, draws: u32) {
        let counting = self.counting.lock().take();
        if let Some(slot) = counting {
            // SAFETY: `begin` began it in the same command buffer.
            unsafe { self.stamps.device.raw.cmd_end_query(commands, self.counts, slot) };
        }
        self.stamps.end(commands, Pass { target: *target, draws, counted: counting.is_some() });
    }
    /// What was finished since the last call, by target, what took longest first.
    pub fn take(&self) -> Vec<PassSum> {
        let mut sums = Vec::new();
        while let Some((slot, pass, stamps)) = self.stamps.take() {
            let fragments = if pass.counted { self.fragments(slot) } else { 0 };
            add_pass(&mut sums, &pass, self.stamps.clock.between(stamps), fragments);
        }
        sums.sort_by_key(|sum| std::cmp::Reverse(sum.time));
        sums
    }
    fn fragments(&self, slot: u32) -> u64 {
        let mut count = [[0_u64; 2]];
        let flags = vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WITH_AVAILABILITY;
        // SAFETY: a slot of this pool. The count ended before the second time stamp, which is there.
        let read = unsafe { self.stamps.device.raw.get_query_pool_results(self.counts, slot, &mut count, flags) };
        if read.is_ok() && count[0][1] != 0 { count[0][0] } else { 0 }
    }
}
impl Drop for GpuPassMeter {
    fn drop(&mut self) {
        // SAFETY: as for the time stamps.
        unsafe { self.stamps.device.raw.destroy_query_pool(self.counts, None) };
    }
}

fn add_pass(sums: &mut Vec<PassSum>, pass: &Pass, time: Duration, fragments: u64) {
    let same = |a: &PassTarget, b: &PassTarget| {
        // The formats are those of the framebuffer.
        (a.framebuffer, a.width, a.height, a.loads, a.depth_first)
            == (b.framebuffer, b.width, b.height, b.loads, b.depth_first)
    };
    let at = sums.iter().position(|sum| same(&sum.target, &pass.target)).unwrap_or_else(|| {
        sums.push(PassSum { target: pass.target, ..Default::default() });
        sums.len() - 1
    });
    let sum = &mut sums[at];
    sum.time += time;
    sum.passes += 1;
    sum.draws += pass.draws;
    sum.fragments += fragments;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_work_counts_once() {
        let mut busy = Busy::default();
        assert_eq!(busy.add(100, 150), 50);
        assert_eq!(busy.add(140, 170), 20, "began while the one before was not done");
        assert_eq!(busy.add(200, 210), 10, "the gap is not work");
        assert_eq!(busy.add(5, 25), 20, "the counter began again");
        assert_eq!(busy.add(20, 30), 5);
    }

    #[test]
    fn a_slot_is_not_given_out_while_it_waits() {
        let mut slots = Slots::new(4);
        for at in 0..3 {
            assert_eq!((slots.open(), slots.close(at)), (Some(at), Some(at)));
        }
        assert_eq!((slots.open(), slots.close(9)), (None, None), "one is kept free");
        assert_eq!(slots.take(|_| None), None, "the GPU is not there yet");
        assert_eq!(slots.take(|slot| Some([slot as u64 + 5, 9])), Some((0, 0, [5, 9])));
        assert_eq!((slots.open(), slots.close(3)), (Some(3), Some(3)));
        assert!(slots.take(|_| Some([6, 7])).is_some() && slots.take(|_| Some([7, 8])).is_some());
        assert_eq!((slots.open(), slots.close(4)), (Some(0), Some(0)));
        assert!(slots.take(|_| Some([8, 9])).is_some());
        // Slot 0 still has what it had the first time.
        assert_eq!(slots.take(|_| Some([5, 9])), None);
        assert_eq!(slots.take(|_| Some([10, 12])), Some((0, 4, [10, 12])));
    }

    #[test]
    fn stamps_of_fewer_bits() {
        let clock = Clock { period: 2.5, valid: (1 << 36) - 1 };
        assert_eq!(clock.between([0xF000_0000_0000_0004, 0xA000_0000_0000_0008]), Duration::from_nanos(10));
        assert_eq!(clock.between([8, 4]), Duration::ZERO);
    }

    #[test]
    fn passes_add_up_by_target() {
        let target = PassTarget { width: 400, height: 240, loads: 3, color: 1, ..Default::default() };
        let pass = |target, draws| Pass { target, draws, counted: false };
        let mut sums = Vec::new();
        let ms = Duration::from_millis;
        add_pass(&mut sums, &pass(target, 5), ms(2), 10);
        add_pass(&mut sums, &pass(PassTarget { color: 2, ..target }, 1), ms(3), 20);
        add_pass(&mut sums, &pass(PassTarget { loads: 7, ..target }, 1), ms(1), 0);
        assert_eq!(sums.len(), 2);
        assert_eq!(sums[0], PassSum { target, time: ms(5), passes: 2, draws: 6, fragments: 30 });
    }
}
