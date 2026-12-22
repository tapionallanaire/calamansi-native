// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: Command scheduler, tick semaphores, pools, stream buffers, descriptor updates, guest memory in place.
//!
//! Ring buffers for streaming, and guest memory used as a buffer without a copy.

use crate::Device;
use crate::scheduler::{Scheduler, Ticks};
use ash::vk;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Upload,
    Download,
    Stream,
}
pub struct StreamBuffer {
    handle: vk::Buffer,
}
impl StreamBuffer {
    pub fn new(device: &Arc<Device>, usage: vk::BufferUsageFlags, size: u64, kind: StreamKind) -> Self {
        todo!("vulkan-scheduler")
    }
    pub fn handle(&self) -> vk::Buffer {
        self.handle
    }
    /// Offset, and whether the buffer began again at 0 so that bound offsets are stale. Waits for the
    /// GPU if it still reads there. Write through `data`, then `commit` what was used.
    pub fn map(&mut self, scheduler: &mut Scheduler, size: u32, alignment: u64) -> (u32, bool) {
        todo!("vulkan-scheduler")
    }
    pub fn data(&mut self, offset: u32, size: u32) -> &mut [u8] {
        todo!("vulkan-scheduler")
    }
    pub fn commit(&mut self, scheduler: &Scheduler, size: u32) {
        todo!("vulkan-scheduler")
    }
    /// Before the CPU reads a download.
    pub fn invalidate(&mut self, offset: u32, size: u32) {
        todo!("vulkan-scheduler")
    }
}

/// The host pool of guest memory as a buffer (`VK_EXT_external_memory_host`).
pub struct GuestBuffer {
    handle: vk::Buffer,
}
impl GuestBuffer {
    /// `None` if the driver cannot import it; vertices are copied then.
    pub fn new(device: &Arc<Device>, memory: &cal3ds_mem::GuestMemory) -> Option<Self> {
        todo!("vulkan-scheduler")
    }
    pub fn handle(&self) -> vk::Buffer {
        self.handle
    }
    pub fn offset(&self, addr: cal3ds_api::PAddr, len: u32) -> Option<u32> {
        todo!("vulkan-scheduler")
    }
}

/// Finds data that the game changes while the GPU still reads it in place (`vk_in_place_policy`).
pub struct InPlaceWatch {
    _private: (),
}
impl InPlaceWatch {
    pub fn new(ticks: Arc<Ticks>) -> Self {
        todo!("vulkan-scheduler")
    }
    /// Whether this draw may read the range in place.
    pub fn may_use(&mut self, addr: cal3ds_api::PAddr, data: &[u8], tick: u64) -> bool {
        todo!("vulkan-scheduler")
    }
    pub fn end_frame(&mut self) {
        todo!("vulkan-scheduler")
    }
}
