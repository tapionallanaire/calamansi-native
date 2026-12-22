// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: things that are used again once the GPU is done with them.

use super::{Ticks, fatal};
use crate::Device;
use ash::vk;
use std::sync::Arc;

/// Items that are each in use for one tick. Makes more when none is free.
pub(crate) struct TickPool<T> {
    /// With the tick each was last used in.
    items: Vec<(T, u64)>,
    /// Where a free one is likely to be.
    next: usize,
}
impl<T> Default for TickPool<T> {
    fn default() -> Self {
        Self { items: Vec::new(), next: 0 }
    }
}
impl<T: Copy> TickPool<T> {
    /// One for the current tick.
    pub fn commit(&mut self, ticks: &Ticks, more: impl FnOnce() -> Vec<T>) -> T {
        let free = |items: &[(T, u64)], known| items.iter().position(|item| known >= item.1);
        let (before, after) = self.items.split_at(self.next);
        // The driver is only asked if what is known does not do.
        let found = free(after, ticks.known())
            .or_else(|| free(after, ticks.refresh()))
            .map(|at| at + self.next)
            .or_else(|| free(before, ticks.known()));
        let found = found.unwrap_or_else(|| {
            let count = self.items.len();
            self.items.extend(more().into_iter().map(|item| (item, 0)));
            count
        });
        self.next = (found + 1) % self.items.len();
        self.items[found].1 = ticks.current();
        self.items[found].0
    }
}

pub(super) struct CommandPool {
    device: Arc<Device>,
    handle: vk::CommandPool,
    buffers: TickPool<vk::CommandBuffer>,
}
impl CommandPool {
    const GROWTH: u32 = 4;

    pub fn new(device: &Arc<Device>) -> Self {
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::TRANSIENT | vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(device.graphics.0);
        // SAFETY: the family the device was made with.
        let handle = unsafe { device.raw.create_command_pool(&info, None) };
        let handle = handle.unwrap_or_else(|error| fatal("No command pool", error));
        device.set_name(handle, "CommandPool");
        Self { device: device.clone(), handle, buffers: Default::default() }
    }
    pub fn commit(&mut self, ticks: &Ticks) -> vk::CommandBuffer {
        self.buffers.commit(ticks, || {
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.handle)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(Self::GROWTH);
            // SAFETY: only the thread that has this uses the pool.
            let made = unsafe { self.device.raw.allocate_command_buffers(&info) };
            let made = made.unwrap_or_else(|error| fatal("No command buffers", error));
            made.iter().for_each(|&buffer| self.device.set_name(buffer, "CommandPool: Command Buffer"));
            made
        })
    }
}
impl Drop for CommandPool {
    fn drop(&mut self) {
        // SAFETY: the scheduler has waited for the queue.
        unsafe { self.device.raw.destroy_command_pool(self.handle, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_comes_back_when_its_tick_is_over() {
        let (ticks, mut pool, mut made) = (Ticks::fake(), TickPool::default(), 0);
        let mut commit = |ticks: &Ticks| {
            let item = pool.commit(ticks, || {
                made += 4;
                (made - 4..made).collect()
            });
            (item, pool.items.len())
        };
        assert_eq!([commit(&ticks), commit(&ticks), commit(&ticks)], [(0, 4), (1, 4), (2, 4)]);
        ticks.advance();
        assert_eq!([commit(&ticks), commit(&ticks)], [(3, 4), (4, 8)], "none of tick 1 is given out again");
        // Tick 1 ends. First what is behind the last one, though older ones are free, then from the start.
        ticks.finish(1);
        assert_eq!([commit(&ticks), commit(&ticks), commit(&ticks)], [(5, 8), (6, 8), (7, 8)]);
        assert_eq!([commit(&ticks), commit(&ticks), commit(&ticks)], [(0, 8), (1, 8), (2, 8)]);
        assert_eq!(commit(&ticks), (8, 12), "3 to 7 are in use in tick 2");
    }
}
