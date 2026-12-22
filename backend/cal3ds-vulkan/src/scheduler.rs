// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: Command scheduler, tick semaphores, pools, stream buffers, descriptor updates, guest memory in place.
//!
//! Records commands as closures, which a worker thread runs into a command buffer and submits. Ticks
//! number the submissions.

use crate::device::Device;
use ash::vk;
use std::sync::Arc;
use std::time::Duration;

/// Ticks of the GPU: a timeline semaphore, or fences where there is none. Shared with other threads.
pub struct Ticks {
    _private: (),
}
impl Ticks {
    pub fn current(&self) -> u64 {
        todo!("vulkan-scheduler")
    }
    pub fn is_free(&self, tick: u64) -> bool {
        todo!("vulkan-scheduler")
    }
    pub fn wait(&self, tick: u64) {
        todo!("vulkan-scheduler")
    }
    /// Asks the driver for the last finished tick.
    pub fn refresh(&self) -> u64 {
        todo!("vulkan-scheduler")
    }
}

/// Bound state that a new command buffer, or another user of it, has lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    Pipeline,
    DescriptorSets,
}

pub struct Scheduler {
    ticks: Arc<Ticks>,
}
impl Scheduler {
    pub fn new(device: &Arc<Device>) -> Self {
        todo!("vulkan-scheduler")
    }
    pub fn ticks(&self) -> &Arc<Ticks> {
        &self.ticks
    }
    /// Whatever the closure needs must be moved into it: it runs later, on another thread.
    pub fn record(&mut self, command: impl FnOnce(&ash::Device, vk::CommandBuffer) + Send + 'static) {
        todo!("vulkan-scheduler")
    }
    /// Gives what is recorded to the worker without submitting it.
    pub fn dispatch(&mut self) {
        todo!("vulkan-scheduler")
    }
    /// Ends the command buffer and submits it.
    pub fn flush(&mut self, signal: Option<vk::Semaphore>, wait: Option<vk::Semaphore>) {
        todo!("vulkan-scheduler")
    }
    /// `flush` and wait for the GPU.
    pub fn finish(&mut self) {
        todo!("vulkan-scheduler")
    }
    pub fn wait_worker(&mut self) {
        todo!("vulkan-scheduler")
    }
    /// Submits first if the tick is the current one.
    pub fn wait(&mut self, tick: u64) {
        todo!("vulkan-scheduler")
    }
    pub fn has_unsent(&self) -> bool {
        todo!("vulkan-scheduler")
    }
    pub fn is_gpu_running_out(&mut self) -> bool {
        todo!("vulkan-scheduler")
    }

    /// Commands go to a side list until `release_held` puts them in front of what `resume` recorded.
    pub fn begin_holding(&mut self) {
        todo!("vulkan-scheduler")
    }
    pub fn pause_holding(&mut self) {
        todo!("vulkan-scheduler")
    }
    pub fn resume_holding(&mut self) {
        todo!("vulkan-scheduler")
    }
    pub fn release_held(&mut self) {
        todo!("vulkan-scheduler")
    }

    pub fn mark_dirty(&mut self, bound: Bound) {
        todo!("vulkan-scheduler")
    }
    pub fn mark_clean(&mut self, bound: Bound) {
        todo!("vulkan-scheduler")
    }
    pub fn is_dirty(&self, bound: Bound) -> bool {
        todo!("vulkan-scheduler")
    }

    /// GPU time of the submissions that finished since the last call.
    pub fn take_gpu_time(&mut self, wanted: bool) -> Option<Duration> {
        todo!("vulkan-scheduler")
    }
}
