// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: Command scheduler, tick semaphores, pools, stream buffers, descriptor updates, guest memory in place.
//!
//! Descriptor sets that are used again once the GPU is done with them, and batched writes to them.

use crate::Device;
use crate::scheduler::Ticks;
use ash::vk;
use std::sync::Arc;

pub struct DescriptorHeap {
    layout: vk::DescriptorSetLayout,
}
impl DescriptorHeap {
    pub fn new(device: &Arc<Device>, ticks: &Arc<Ticks>, bindings: &[vk::DescriptorSetLayoutBinding<'_>]) -> Self {
        todo!("vulkan-scheduler")
    }
    pub fn layout(&self) -> vk::DescriptorSetLayout {
        self.layout
    }
    /// A set for the current tick.
    pub fn commit(&mut self) -> vk::DescriptorSet {
        todo!("vulkan-scheduler")
    }
}

pub struct DescriptorUpdates {
    _private: (),
}
impl DescriptorUpdates {
    pub fn new(device: &Arc<Device>) -> Self {
        todo!("vulkan-scheduler")
    }
    pub fn image(
        &mut self,
        set: vk::DescriptorSet,
        binding: u32,
        index: u32,
        view: vk::ImageView,
        sampler: vk::Sampler,
    ) {
        todo!("vulkan-scheduler")
    }
    pub fn storage_image(&mut self, set: vk::DescriptorSet, binding: u32, view: vk::ImageView) {
        todo!("vulkan-scheduler")
    }
    pub fn input_attachment(&mut self, set: vk::DescriptorSet, binding: u32, view: vk::ImageView) {
        todo!("vulkan-scheduler")
    }
    pub fn buffer(
        &mut self,
        set: vk::DescriptorSet,
        binding: u32,
        buffer: vk::Buffer,
        range: std::ops::Range<u64>,
        kind: vk::DescriptorType,
    ) {
        todo!("vulkan-scheduler")
    }
    pub fn texel_buffer(&mut self, set: vk::DescriptorSet, binding: u32, view: vk::BufferView) {
        todo!("vulkan-scheduler")
    }
    /// Before the sets are bound.
    pub fn flush(&mut self) {
        todo!("vulkan-scheduler")
    }
}
