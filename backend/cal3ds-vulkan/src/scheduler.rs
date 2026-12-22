// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: Command scheduler, tick semaphores, pools, stream buffers, descriptor updates, guest memory in place.
//!
//! Records commands as closures, which a worker thread runs into a command buffer and submits. Ticks
//! number the submissions.
//!
//! A submission ends the open render pass first, which records the draws that were held back. The scheduler cannot
//! reach either, so whoever has a [`Gfx`] submits and waits with that: [`Gfx::flush`], [`Gfx::wait`] and so on. Those
//! of [`Scheduler`] are for where no pass can be open.

mod chunk;
mod meters;
mod pool;
mod ticks;

pub use meters::{GpuPassMeter, GpuSpanMeter, PassSum, PassTarget, SpanSum};
pub(crate) use pool::TickPool;
pub use ticks::Ticks;

use crate::Gfx;
use crate::depth_first::DepthFirst;
use crate::descriptors::DescriptorUpdates;
use crate::device::Device;
use crate::render_pass::RenderPasses;
use ash::vk;
use cal3ds_common::hitch_tracker::{Category, HitchScope, ScopeMode, hitch_scope};
use cal3ds_common::host::ThreadWorker;
use cal3ds_common::logging::checked::{Role, set_role};
use cal3ds_common::logging::trace_markers::{Counter, trace, trace_count};
use cal3ds_pica::frame_state;
use chunk::Chunk;
use meters::GpuTimeMeter;
use parking_lot::Mutex;
use pool::CommandPool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bound state that a new command buffer, or another user of it, has lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// Also stands for the dynamic state.
    Pipeline,
    DescriptorSets,
}

/// To signal and to wait for.
type Semaphores = (Option<vk::Semaphore>, Option<vk::Semaphore>);
struct Submission {
    tick: u64,
    semaphores: Box<dyn FnOnce() -> Semaphores + Send>,
}

/// What the worker thread uses.
struct Recorder {
    device: Arc<Device>,
    ticks: Arc<Ticks>,
    time: GpuTimeMeter,
    commands: Mutex<(CommandPool, vk::CommandBuffer)>,
    /// Chunks to use again.
    spare: Mutex<Vec<Chunk>>,
}
impl Recorder {
    fn new(device: &Arc<Device>, ticks: Arc<Ticks>) -> Self {
        let mut pool = CommandPool::new(device);
        let time = GpuTimeMeter::new(device);
        let first = Self::begin(device, &ticks, &time, &mut pool);
        Self { device: device.clone(), ticks, time, commands: Mutex::new((pool, first)), spare: Default::default() }
    }
    fn begin(device: &Device, ticks: &Ticks, time: &GpuTimeMeter, pool: &mut CommandPool) -> vk::CommandBuffer {
        let commands = pool.commit(ticks);
        let info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the GPU is done with it. Beginning it again empties it.
        if let Err(error) = unsafe { device.raw.begin_command_buffer(commands, &info) } {
            fatal("The command buffer cannot be begun", error);
        }
        time.begin(commands);
        commands
    }
    fn execute(&self, mut chunk: Chunk, submission: Option<Submission>) {
        /// The worker would go on with a command buffer that lacks something.
        struct AbortOnPanic;
        impl Drop for AbortOnPanic {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    std::process::abort();
                }
            }
        }
        let _abort = AbortOnPanic;
        let mut commands = self.commands.lock();
        let (pool, current) = &mut *commands;
        {
            let _trace = trace("Vulkan::ExecuteChunk");
            chunk.execute(&self.device.raw, *current);
        }
        self.spare.lock().push(chunk);
        let Some(Submission { tick, semaphores }) = submission else { return };
        {
            let _trace = trace("vkQueueSubmit");
            self.time.end(*current, tick);
            let (signal, wait) = semaphores();
            self.ticks.submit(&self.device, *current, tick, signal, wait);
        }
        *current = Self::begin(&self.device, &self.ticks, &self.time, pool);
    }
    fn chunk(&self) -> Chunk {
        self.spare.lock().pop().unwrap_or_else(Chunk::new)
    }
}

/// Used by one thread.
pub struct Scheduler {
    worker: ThreadWorker,
    recorder: Arc<Recorder>,
    ticks: Arc<Ticks>,
    chunk: Chunk,
    /// Commands that are held back, in order, and whether what is recorded now goes there.
    held: Vec<Chunk>,
    holding: bool,
    /// Something was recorded since the last submission.
    unsent: bool,
    /// By [`Bound`].
    clean: [bool; 2],
    before_dispatch: Option<Box<dyn FnMut() + Send>>,
    before_submit: Option<Box<dyn FnMut() + Send>>,
    /// While a submission is put together, when nothing else may be submitted.
    submitting: bool,
}
impl Scheduler {
    pub fn new(device: &Arc<Device>) -> Self {
        Self::with(device, Ticks::new(device))
    }
    fn with(device: &Arc<Device>, ticks: Ticks) -> Self {
        let ticks = Arc::new(ticks);
        let worker = ThreadWorker::new(1, "VulkanWorker");
        worker.queue(|| set_role(Role::VulkanWorker));
        Self {
            worker,
            recorder: Arc::new(Recorder::new(device, ticks.clone())),
            ticks,
            chunk: Chunk::new(),
            held: Vec::new(),
            holding: false,
            unsent: false,
            clean: [false; 2],
            before_dispatch: None,
            before_submit: None,
            submitting: false,
        }
    }
    pub fn ticks(&self) -> &Arc<Ticks> {
        &self.ticks
    }
    /// Called before commands go to the worker: what they bind has to be written by then. [`Gfx::new`] has it write
    /// the descriptors.
    pub fn before_dispatch(&mut self, call: impl FnMut() + Send + 'static) {
        self.before_dispatch = Some(Box::new(call));
    }
    /// Called at each submission, when all of it is recorded. For looking on (`GuestDataWatch`).
    pub fn before_submit(&mut self, call: impl FnMut() + Send + 'static) {
        self.before_submit = Some(Box::new(call));
    }

    /// Whatever the closure needs must be moved into it: it runs later, on another thread.
    pub fn record(&mut self, command: impl FnOnce(&ash::Device, vk::CommandBuffer) + Send + 'static) {
        self.unsent = true;
        let chunk = if self.holding { self.held.last_mut().expect("holding") } else { &mut self.chunk };
        let Err(command) = chunk.record(command) else { return };
        let chunk = if self.holding {
            self.held.push(self.recorder.chunk());
            self.held.last_mut().expect("just added")
        } else {
            self.dispatch();
            &mut self.chunk
        };
        assert!(chunk.record(command).is_ok(), "an empty chunk has room for any");
    }
    /// Gives what is recorded to the worker without submitting it.
    pub fn dispatch(&mut self) {
        if !self.chunk.is_empty() {
            self.send(None);
        }
    }
    fn send(&mut self, submission: Option<Submission>) {
        if let Some(call) = &mut self.before_dispatch {
            call();
        }
        if self.chunk.is_empty() && submission.is_none() {
            return;
        }
        let chunk = std::mem::replace(&mut self.chunk, self.recorder.chunk());
        self.queue(chunk, submission);
    }
    fn queue(&self, chunk: Chunk, submission: Option<Submission>) {
        let recorder = self.recorder.clone();
        self.worker.queue(move || recorder.execute(chunk, submission));
    }

    /// Ends the command buffer and submits it.
    pub fn flush(&mut self, signal: Option<vk::Semaphore>, wait: Option<vk::Semaphore>) {
        self.flush_late(move || (signal, wait));
    }
    /// The same with semaphores that are only known once the commands recorded before this are carried out: the worker
    /// asks for them at that point. The first is signalled, the second waited for.
    pub fn flush_late(&mut self, semaphores: impl FnOnce() -> Semaphores + Send + 'static) {
        let tick = self.ticks.advance();
        if let Some(call) = &mut self.before_submit {
            call();
        }
        // What was held back is let go by whoever held it, as its render pass has ended by now.
        self.release_held();
        // Only now: the next command buffer has none of the state that was set in this one. What was recorded while the
        // pass ended still goes into this one, and it may be draws (those the rasterizer held back). Binding them marks
        // the state as set. Marked as lost before them, the next command buffer would begin with that mark and leave out
        // whatever its first draw has in common with the last one here: no pipeline bound, no viewport, depth or blend
        // state set, which draws wrong on some frames and can hang the GPU.
        self.clean = [false; 2];
        trace_count(Counter::Submits, 1);
        frame_state::line(|| "vk submit".into());
        self.send(Some(Submission { tick, semaphores: Box::new(semaphores) }));
        self.ticks.refresh();
        self.unsent = false;
    }
    /// `flush` and wait for the GPU.
    pub fn finish(&mut self) {
        let _trace = trace("Vulkan::Finish");
        let tick = self.ticks.current();
        self.flush(None, None);
        self.ticks.wait(tick);
    }
    /// Until every command recorded so far is in a command buffer.
    pub fn wait_worker(&mut self) {
        let _trace = trace("Vulkan::WaitWorker");
        let _stall = stalled(Category::RenderThread);
        self.dispatch();
        self.worker.wait_idle();
    }
    /// Submits first if the tick is the current one.
    pub fn wait(&mut self, tick: u64) {
        if tick >= self.ticks.current() {
            self.flush(None, None);
        }
        self.ticks.wait(tick);
    }
    pub fn has_unsent(&self) -> bool {
        self.unsent
    }
    /// Whether the GPU is at the last of what it was sent, or done with that too.
    pub fn is_gpu_running_out(&mut self) -> bool {
        self.ticks.refresh();
        let last = self.ticks.current() - 1;
        last <= 1 || self.ticks.is_free(last - 1)
    }

    /// Commands go to a side list until [`Self::release_held`] puts them behind everything that was recorded outside of
    /// it: for a render pass whose beginning is only known when it ends, and one that goes on after others that have
    /// nothing to do with it. [`Self::pause_holding`] goes back to recording at once, with what is held kept;
    /// [`Self::resume_holding`] takes it up again. Each of these leaves the pipeline and the dynamic state to be set anew
    /// by the next draw: what precedes it in the command buffer is not what was recorded before it.
    pub fn begin_holding(&mut self) {
        assert!(!self.holding && self.held.is_empty(), "something is held already");
        self.held.push(self.recorder.chunk());
        self.set_holding(true);
    }
    pub fn pause_holding(&mut self) {
        assert!(self.holding, "nothing is being held");
        self.set_holding(false);
    }
    pub fn resume_holding(&mut self) {
        assert!(!self.holding && !self.held.is_empty(), "nothing to go on with");
        self.set_holding(true);
    }
    fn set_holding(&mut self, on: bool) {
        self.holding = on;
        self.clean = [false; 2];
    }
    pub fn release_held(&mut self) {
        if self.held.is_empty() {
            return;
        }
        self.set_holding(false);
        // Also writes what the held commands bind.
        self.send(None);
        for chunk in std::mem::take(&mut self.held) {
            if !chunk.is_empty() {
                self.queue(chunk, None);
            }
        }
    }
    pub fn is_holding(&self) -> bool {
        self.holding
    }
    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }

    pub fn mark_dirty(&mut self, bound: Bound) {
        self.clean[bound as usize] = false;
    }
    pub fn mark_clean(&mut self, bound: Bound) {
        self.clean[bound as usize] = true;
    }
    pub fn is_dirty(&self, bound: Bound) -> bool {
        !self.clean[bound as usize]
    }

    /// GPU time of the submissions that finished since the last call. `None` if the device cannot tell or it is not
    /// `wanted`, which also stops the measuring.
    pub fn take_gpu_time(&mut self, wanted: bool) -> Option<Duration> {
        let time = &self.recorder.time;
        time.set_enabled(wanted);
        if !time.is_available() {
            return None;
        }
        // Also when nobody wants it any more: what is still under way has to leave the queue.
        let busy = time.collect(self.ticks.refresh());
        wanted.then_some(busy)
    }
}
impl Scheduler {
    /// Before what the commands use goes. What was submitted is carried out, what was only recorded is not.
    fn settle(&self) {
        self.worker.wait_idle();
        let device = &self.recorder.device;
        let _queue = device.queue_lock.lock();
        // SAFETY: the queue is ours while the lock is held. If the device is lost nothing uses the pools any more either.
        let _ = unsafe { device.raw.queue_wait_idle(device.graphics.1) };
    }
}
impl Drop for Scheduler {
    fn drop(&mut self) {
        self.settle();
    }
}
/// The render passes and their framebuffers are dropped before the scheduler, which may still be drawing with them.
impl Drop for Gfx {
    fn drop(&mut self) {
        self.scheduler.settle();
    }
}

/// Who can wait for a tick, and submits first if it is the current one.
pub trait WaitForTick {
    fn wait_for_tick(&mut self, tick: u64);
}
impl WaitForTick for Gfx {
    fn wait_for_tick(&mut self, tick: u64) {
        self.wait(tick);
    }
}
/// Only where no render pass can be open.
impl WaitForTick for Scheduler {
    fn wait_for_tick(&mut self, tick: u64) {
        self.wait(tick);
    }
}

/// Submitting with an open render pass, which ends first.
impl Gfx {
    pub fn new(device: &Arc<Device>) -> Self {
        let updates = DescriptorUpdates::new(device);
        let mut scheduler = Scheduler::new(device);
        scheduler.before_dispatch(updates.writer());
        Self {
            depth_first: DepthFirst::default(),
            passes: RenderPasses::new(device),
            updates,
            scheduler,
            device: device.clone(),
        }
    }
    pub fn flush(&mut self, signal: Option<vk::Semaphore>, wait: Option<vk::Semaphore>) {
        self.flush_late(move || (signal, wait));
    }
    /// See [`Scheduler::flush_late`].
    pub fn flush_late(&mut self, semaphores: impl FnOnce() -> Semaphores + Send + 'static) {
        let outer = std::mem::replace(&mut self.scheduler.submitting, true);
        self.end_pass();
        self.scheduler.submitting = outer;
        self.scheduler.flush_late(semaphores);
    }
    pub fn finish(&mut self) {
        let _trace = trace("Vulkan::Finish");
        self.flush(None, None);
        // Not the tick from before: draws recorded as the pass ends may have had to submit for room in a buffer.
        self.scheduler.ticks.wait(self.scheduler.ticks.current() - 1);
    }
    /// Submits first if the tick is the current one.
    pub fn wait(&mut self, tick: u64) {
        if tick >= self.scheduler.ticks.current() {
            self.flush(None, None);
        }
        self.scheduler.ticks.wait(tick);
    }
    /// For frame dumps with GPU times: sends what was recorded so far to the GPU, waits until it is done and notes how
    /// long that took in the dump.
    pub fn time_gpu_work(&mut self, what: impl FnOnce() -> String) {
        // While a submission is put together its time goes to whoever asked for it.
        if !frame_state::times_gpu() || self.scheduler.submitting {
            return;
        }
        let start = Instant::now();
        self.finish();
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        frame_state::line(|| format!("  gpu {elapsed:6.2} ms  {}", what()));
    }
}

/// Where the C++ ends the program: a lost device, or no memory for the least there has to be.
#[cold]
pub(crate) fn fatal(what: &str, error: vk::Result) -> ! {
    cal3ds_common::log_critical!(target: "Render.Vulkan", "{what}: {error}");
    cal3ds_common::logging::flush();
    // Not a panic: the worker threads would swallow it, and others would wait for them forever.
    std::process::abort()
}

/// Accounts a stall. Not in tests, which do without the tracker.
fn stalled(category: Category) -> Option<HitchScope> {
    (!cfg!(test)).then(|| hitch_scope(category, ScopeMode::Exclusive))
}

#[cfg(test)]
pub(crate) mod tests;
