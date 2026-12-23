// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: how far the GPU has come, by a timeline semaphore or by fences.

use super::fatal;
use crate::Device;
use ash::{khr, vk};
use cal3ds_common::hitch_tracker::{Category, ScopeMode, hitch_scope};
use cal3ds_common::host::ThreadWorker;
use cal3ds_common::logging::trace_markers::{Counter, trace, trace_count};
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Ticks of the GPU: a timeline semaphore, or fences where there is none. Shared with other threads.
///
/// Each submission has a tick, from 1. The current one is that of the commands being recorded.
pub struct Ticks {
    known: Arc<AtomicU64>,
    current: AtomicU64,
    kind: Kind,
}
enum Kind {
    Timeline {
        device: Arc<Device>,
        api: khr::timeline_semaphore::Device,
        semaphore: vk::Semaphore,
    },
    /// The worker waits for the fences, one after the other.
    Fences {
        worker: ThreadWorker,
        fences: Arc<Fences>,
    },
    /// Finishes what a test says.
    #[cfg(test)]
    Fake(AtomicU64),
}
struct Fences {
    device: Arc<Device>,
    free: Mutex<Vec<vk::Fence>>,
    finished: Condvar,
}
impl Drop for Fences {
    fn drop(&mut self) {
        // SAFETY: none of the free ones is in use, and the worker has given all back.
        self.free.get_mut().drain(..).for_each(|fence| unsafe { self.device.raw.destroy_fence(fence, None) });
    }
}

impl Ticks {
    pub(super) fn new(device: &Arc<Device>) -> Self {
        Self::with(device, device.features.timeline_semaphore)
    }
    pub(super) fn with(device: &Arc<Device>, timeline: bool) -> Self {
        let kind = if timeline {
            let mut kind =
                vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
            // SAFETY: the device has the feature.
            let semaphore = unsafe { device.raw.create_semaphore(&info, None) };
            Kind::Timeline {
                api: khr::timeline_semaphore::Device::new(&device.instance, &device.raw),
                semaphore: semaphore.unwrap_or_else(|error| fatal("No timeline semaphore", error)),
                device: device.clone(),
            }
        } else {
            let fences = Fences { device: device.clone(), free: Default::default(), finished: Condvar::new() };
            Kind::Fences { worker: ThreadWorker::new(1, "VulkanFences"), fences: Arc::new(fences) }
        };
        Self { known: Default::default(), current: AtomicU64::new(1), kind }
    }
    #[cfg(test)]
    pub fn fake() -> Self {
        Self { known: Default::default(), current: AtomicU64::new(1), kind: Kind::Fake(AtomicU64::new(0)) }
    }
    /// What `refresh` finds from now on.
    #[cfg(test)]
    pub fn finish(&self, tick: u64) {
        let Kind::Fake(finished) = &self.kind else { panic!("a real one") };
        finished.store(tick, Ordering::Release);
    }

    pub fn current(&self) -> u64 {
        self.current.load(Ordering::Acquire)
    }
    /// The last tick the GPU is known to be done with. Does not ask the driver.
    pub fn known(&self) -> u64 {
        self.known.load(Ordering::Acquire)
    }
    pub fn is_free(&self, tick: u64) -> bool {
        self.known() >= tick
    }
    /// Begins a new tick and returns the one that ends.
    pub(crate) fn advance(&self) -> u64 {
        self.current.fetch_add(1, Ordering::Release)
    }
    /// Asks the driver for the last finished tick. With fences there is nothing to ask: a thread waits for them.
    pub fn refresh(&self) -> u64 {
        match &self.kind {
            Kind::Timeline { api, semaphore, .. } => {
                // SAFETY: a live semaphore.
                let counter = unsafe { api.get_semaphore_counter_value(*semaphore) };
                let counter = counter.unwrap_or_else(|error| fatal("No tick of the GPU", error));
                // Another thread may have asked later and got more.
                self.known.fetch_max(counter, Ordering::AcqRel).max(counter)
            }
            Kind::Fences { .. } => self.known(),
            #[cfg(test)]
            Kind::Fake(finished) => {
                self.known.store(finished.load(Ordering::Acquire), Ordering::Release);
                self.known()
            }
        }
    }
    /// For a tick that is not submitted yet this lasts until another thread submits it. `Gfx::wait` does so first.
    pub fn wait(&self, tick: u64) {
        if self.is_free(tick) || self.refresh() >= tick {
            return;
        }
        let _trace = trace("Vulkan::WaitGpu");
        let _stall = hitch_scope(Category::GpuWait, ScopeMode::Exclusive);
        trace_count(Counter::GpuWaits, 1);
        match &self.kind {
            Kind::Timeline { api, semaphore, .. } => {
                let (semaphores, values) = ([*semaphore], [tick]);
                let info = vk::SemaphoreWaitInfo::default().semaphores(&semaphores).values(&values);
                loop {
                    // SAFETY: a live semaphore.
                    match unsafe { api.wait_semaphores(&info, u64::MAX) } {
                        Ok(()) => break,
                        Err(vk::Result::TIMEOUT) => {}
                        Err(error) => fatal("Waiting for the GPU failed", error),
                    }
                }
                self.refresh();
            }
            Kind::Fences { fences, .. } => {
                fences.finished.wait_while(&mut fences.free.lock(), |_| !self.is_free(tick));
            }
            #[cfg(test)]
            Kind::Fake(_) => panic!("nobody finishes tick {tick}"),
        }
    }

    /// Ends the command buffer and submits it as `tick`.
    pub(super) fn submit(
        &self,
        device: &Device,
        commands: vk::CommandBuffer,
        tick: u64,
        signal: Option<vk::Semaphore>,
        wait: Option<vk::Semaphore>,
    ) {
        let commands = [commands];
        // SAFETY: the caller recorded it and gives it up. The fence and the semaphores are not in use.
        let submitted = unsafe {
            if let Err(error) = device.raw.end_command_buffer(commands[0]) {
                fatal("The command buffer cannot be ended", error);
            }
            let _queue = device.queue_lock.lock();
            match &self.kind {
                Kind::Timeline { semaphore, .. } => {
                    // The values of binary semaphores mean nothing.
                    let (signals, values) = ([*semaphore, signal.unwrap_or_default()], [tick, 0]);
                    let count = 1 + usize::from(signal.is_some());
                    let mut timeline = vk::TimelineSemaphoreSubmitInfo::default()
                        .wait_semaphore_values(&[1][..wait.iter().len()])
                        .signal_semaphore_values(&values[..count]);
                    let info = vk::SubmitInfo::default()
                        .wait_semaphores(wait.as_slice())
                        .wait_dst_stage_mask(&[vk::PipelineStageFlags::ALL_COMMANDS][..wait.iter().len()])
                        .command_buffers(&commands)
                        .signal_semaphores(&signals[..count])
                        .push_next(&mut timeline);
                    device.raw.queue_submit(device.graphics.1, &[info], vk::Fence::null())
                }
                Kind::Fences { worker, fences } => {
                    let free = fences.free.lock().pop();
                    let fence = free.map_or_else(|| device.raw.create_fence(&Default::default(), None), Ok);
                    let fence = fence.unwrap_or_else(|error| fatal("No fence", error));
                    let info = vk::SubmitInfo::default()
                        .wait_semaphores(wait.as_slice())
                        .wait_dst_stage_mask(&[vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT][..wait.iter().len()])
                        .command_buffers(&commands)
                        .signal_semaphores(signal.as_slice());
                    let submitted = device.raw.queue_submit(device.graphics.1, &[info], fence);
                    if submitted.is_ok() {
                        let (fences, known) = (fences.clone(), self.known.clone());
                        worker.queue(move || fences.wait_for(fence, tick, &known));
                    }
                    submitted
                }
                #[cfg(test)]
                Kind::Fake(_) => panic!("no GPU"),
            }
        };
        if let Err(error) = submitted {
            fatal("The GPU takes no commands", error);
        }
    }
}
impl Fences {
    fn wait_for(&self, fence: vk::Fence, tick: u64, known: &AtomicU64) {
        // SAFETY: submitted, and nobody else has it.
        let result = unsafe {
            let raw = &self.device.raw;
            raw.wait_for_fences(&[fence], true, u64::MAX).and_then(|()| raw.reset_fences(&[fence]))
        };
        if let Err(error) = result {
            fatal("Waiting for a fence failed", error);
        }
        let mut free = self.free.lock();
        // With the lock held, or a thread that has just looked would miss the call.
        known.store(tick, Ordering::Release);
        free.push(fence);
        self.finished.notify_all();
    }
}
impl Drop for Ticks {
    fn drop(&mut self) {
        match &self.kind {
            // SAFETY: the scheduler has waited for the queue.
            Kind::Timeline { device, semaphore, .. } => unsafe { device.raw.destroy_semaphore(*semaphore, None) },
            Kind::Fences { worker, .. } => worker.wait_idle(),
            #[cfg(test)]
            Kind::Fake(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ticks() {
        let ticks = Ticks::fake();
        assert_eq!((ticks.current(), ticks.known()), (1, 0));
        assert!(ticks.is_free(0) && !ticks.is_free(1));
        assert_eq!((ticks.advance(), ticks.current()), (1, 2));
        ticks.finish(1);
        assert!(!ticks.is_free(1), "nobody asked yet");
        ticks.wait(1);
        assert!(ticks.is_free(1) && !ticks.is_free(2));
    }
}
