// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: Command scheduler, tick semaphores, pools, stream buffers, descriptor updates, guest memory in place.
//!
//! Descriptor sets that are used again once the GPU is done with them, and batched writes to them.

use crate::Device;
use crate::scheduler::{TickPool, Ticks, fatal};
use ash::vk;
use parking_lot::Mutex;
use std::sync::Arc;

/// The GPU must be done with it before it is dropped.
pub struct DescriptorHeap {
    device: Arc<Device>,
    ticks: Arc<Ticks>,
    layout: vk::DescriptorSetLayout,
    /// What a pool has room for.
    sets_per_pool: u32,
    sizes: Vec<vk::DescriptorPoolSize>,
    /// Sets are never given back, so only the last one has room.
    pools: Vec<vk::DescriptorPool>,
    sets: TickPool<vk::DescriptorSet>,
}
impl DescriptorHeap {
    /// Sets made at a time.
    const BATCH: usize = 64;

    /// For sets that change with nearly every draw.
    pub fn new(device: &Arc<Device>, ticks: &Arc<Ticks>, bindings: &[vk::DescriptorSetLayoutBinding<'_>]) -> Self {
        Self::with_count(device, ticks, bindings, 1024)
    }
    /// `count` sets are expected to be in use at a time. More can be.
    pub fn with_count(
        device: &Arc<Device>,
        ticks: &Arc<Ticks>,
        bindings: &[vk::DescriptorSetLayoutBinding<'_>],
        count: u32,
    ) -> Self {
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(bindings);
        // SAFETY: the caller's description.
        let layout = unsafe { device.raw.create_descriptor_set_layout(&info, None) };
        let layout = layout.unwrap_or_else(|error| fatal("No descriptor set layout", error));
        device.set_name(layout, "DescriptorSetLayout");
        // At least a batch, or no pool would ever have room for one.
        let sets_per_pool = (count * 4).max(Self::BATCH as u32);
        Self {
            device: device.clone(),
            ticks: ticks.clone(),
            layout,
            sets_per_pool,
            sizes: pool_sizes(bindings, sets_per_pool),
            pools: Vec::new(),
            sets: Default::default(),
        }
    }
    pub fn layout(&self) -> vk::DescriptorSetLayout {
        self.layout
    }
    /// A set for the current tick.
    pub fn commit(&mut self) -> vk::DescriptorSet {
        let Self { device, ticks, layout, sets_per_pool, sizes, pools, sets } = self;
        sets.commit(ticks, || {
            if let Some(made) = pools.last().and_then(|&pool| allocate(device, pool, *layout)) {
                return made;
            }
            if !pools.is_empty() {
                log::info!(target: "Render.Vulkan", "Run out of pools, creating new one!");
            }
            let info = vk::DescriptorPoolCreateInfo::default()
                .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                .max_sets(*sets_per_pool)
                .pool_sizes(sizes);
            // SAFETY: the sizes outlive the call.
            let pool = unsafe { device.raw.create_descriptor_pool(&info, None) };
            let pool = pool.unwrap_or_else(|error| fatal("No descriptor pool", error));
            pools.push(pool);
            let none = || fatal("No descriptor sets from a new pool", vk::Result::ERROR_OUT_OF_POOL_MEMORY);
            allocate(device, pool, *layout).unwrap_or_else(none)
        })
    }
}
impl Drop for DescriptorHeap {
    fn drop(&mut self) {
        // SAFETY: the owner has waited for the GPU. The sets go with their pools.
        unsafe {
            self.pools.drain(..).for_each(|pool| self.device.raw.destroy_descriptor_pool(pool, None));
            self.device.raw.destroy_descriptor_set_layout(self.layout, None);
        }
    }
}

/// A batch, or `None` if the pool has no room for one.
fn allocate(
    device: &Device,
    pool: vk::DescriptorPool,
    layout: vk::DescriptorSetLayout,
) -> Option<Vec<vk::DescriptorSet>> {
    let layouts = [layout; DescriptorHeap::BATCH];
    let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts);
    // SAFETY: only the heap of the pool uses it, by `&mut`.
    match unsafe { device.raw.allocate_descriptor_sets(&info) } {
        Ok(sets) => Some(sets),
        Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => None,
        Err(error) => fatal("No descriptor sets", error),
    }
}

/// One entry for each type of descriptor.
fn pool_sizes(bindings: &[vk::DescriptorSetLayoutBinding<'_>], sets: u32) -> Vec<vk::DescriptorPoolSize> {
    let mut sizes: Vec<vk::DescriptorPoolSize> = Vec::new();
    for binding in bindings.iter().filter(|binding| binding.descriptor_count != 0) {
        let count = binding.descriptor_count * sets;
        match sizes.iter_mut().find(|size| size.ty == binding.descriptor_type) {
            Some(size) => size.descriptor_count += count,
            None => {
                sizes.push(vk::DescriptorPoolSize::default().ty(binding.descriptor_type).descriptor_count(count));
            }
        }
    }
    sizes
}

#[derive(Clone, Copy)]
enum Info {
    Image(vk::DescriptorImageInfo),
    Buffer(vk::DescriptorBufferInfo),
    Texels(vk::BufferView),
}
struct Write {
    set: vk::DescriptorSet,
    binding: u32,
    index: u32,
    kind: vk::DescriptorType,
    info: Info,
}
struct Queue {
    device: Arc<Device>,
    writes: Vec<Write>,
}
impl Queue {
    const MOST: usize = 2048;

    fn add(&mut self, write: Write) {
        if self.writes.len() >= Self::MOST {
            self.flush();
        }
        self.writes.push(write);
    }
    fn flush(&mut self) {
        if self.writes.is_empty() {
            return;
        }
        let write = |write: &Write| {
            let of = vk::WriteDescriptorSet {
                descriptor_count: 1,
                ..vk::WriteDescriptorSet::default()
                    .dst_set(write.set)
                    .dst_binding(write.binding)
                    .dst_array_element(write.index)
                    .descriptor_type(write.kind)
            };
            match &write.info {
                Info::Image(info) => vk::WriteDescriptorSet { p_image_info: info, ..of },
                Info::Buffer(info) => vk::WriteDescriptorSet { p_buffer_info: info, ..of },
                Info::Texels(view) => vk::WriteDescriptorSet { p_texel_buffer_view: view, ..of },
            }
        };
        let writes: Vec<_> = self.writes.iter().map(write).collect();
        // SAFETY: the pointers are into `self.writes`, which stays until after the call. The sets are not in use: they
        // are of the current tick, and nothing that binds them has gone to the worker (`Scheduler::before_dispatch`).
        unsafe { self.device.raw.update_descriptor_sets(&writes, &[]) };
        self.writes.clear();
    }
}

/// Collects writes to descriptor sets until commands that may bind them go to the worker.
pub struct DescriptorUpdates {
    /// Shared with the scheduler, which writes them (`writer`). Both are used by one thread.
    queue: Arc<Mutex<Queue>>,
}
impl DescriptorUpdates {
    pub fn new(device: &Arc<Device>) -> Self {
        Self { queue: Arc::new(Mutex::new(Queue { device: device.clone(), writes: Vec::with_capacity(Queue::MOST) })) }
    }
    /// For `Scheduler::before_dispatch`.
    pub fn writer(&self) -> impl FnMut() + Send + 'static {
        let queue = self.queue.clone();
        move || queue.lock().flush()
    }
    fn add(&self, set: vk::DescriptorSet, binding: u32, index: u32, kind: vk::DescriptorType, info: Info) {
        self.queue.lock().add(Write { set, binding, index, kind, info });
    }
    /// An image in the layout `GENERAL`, where all of them are kept. Without a sampler, only the image.
    pub fn image(
        &mut self,
        set: vk::DescriptorSet,
        binding: u32,
        index: u32,
        view: vk::ImageView,
        sampler: vk::Sampler,
    ) {
        self.image_in(vk::ImageLayout::GENERAL, set, binding, index, view, sampler);
    }
    pub fn image_in(
        &mut self,
        layout: vk::ImageLayout,
        set: vk::DescriptorSet,
        binding: u32,
        index: u32,
        view: vk::ImageView,
        sampler: vk::Sampler,
    ) {
        let kind = match sampler == vk::Sampler::null() {
            true => vk::DescriptorType::SAMPLED_IMAGE,
            false => vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
        };
        let info = vk::DescriptorImageInfo { sampler, image_view: view, image_layout: layout };
        self.add(set, binding, index, kind, Info::Image(info));
    }
    pub fn storage_image(&mut self, set: vk::DescriptorSet, binding: u32, view: vk::ImageView) {
        self.add(set, binding, 0, vk::DescriptorType::STORAGE_IMAGE, general(view));
    }
    /// An attachment of the render pass that the shader reads as an input of its subpass.
    pub fn input_attachment(&mut self, set: vk::DescriptorSet, binding: u32, view: vk::ImageView) {
        self.add(set, binding, 0, vk::DescriptorType::INPUT_ATTACHMENT, general(view));
    }
    /// A range that ends at `vk::WHOLE_SIZE` goes to the end of the buffer.
    pub fn buffer(
        &mut self,
        set: vk::DescriptorSet,
        binding: u32,
        buffer: vk::Buffer,
        range: std::ops::Range<u64>,
        kind: vk::DescriptorType,
    ) {
        let size = if range.end == vk::WHOLE_SIZE { vk::WHOLE_SIZE } else { range.end - range.start };
        let info = vk::DescriptorBufferInfo { buffer, offset: range.start, range: size };
        self.add(set, binding, 0, kind, Info::Buffer(info));
    }
    pub fn texel_buffer(&mut self, set: vk::DescriptorSet, binding: u32, view: vk::BufferView) {
        self.add(set, binding, 0, vk::DescriptorType::UNIFORM_TEXEL_BUFFER, Info::Texels(view));
    }
    /// Before the sets are bound. The scheduler does it by itself before it hands commands on.
    pub fn flush(&mut self) {
        self.queue.lock().flush();
    }
}
fn general(view: vk::ImageView) -> Info {
    Info::Image(vk::DescriptorImageInfo {
        sampler: vk::Sampler::null(),
        image_view: view,
        image_layout: vk::ImageLayout::GENERAL,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_by_type() {
        let binding =
            |kind, count| vk::DescriptorSetLayoutBinding::default().descriptor_type(kind).descriptor_count(count);
        let (sampler, texels) = (vk::DescriptorType::COMBINED_IMAGE_SAMPLER, vk::DescriptorType::UNIFORM_TEXEL_BUFFER);
        let sizes =
            pool_sizes(&[binding(sampler, 3), binding(texels, 1), binding(sampler, 1), binding(texels, 0)], 128);
        assert_eq!(
            sizes.iter().map(|size| (size.ty, size.descriptor_count)).collect::<Vec<_>>(),
            [(sampler, 512), (texels, 128)]
        );
    }
}
