// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-scheduler`: buffers, some of it on the GPU of this computer. Computers without Vulkan pass.

use super::*;
use crate::descriptors::{DescriptorHeap, DescriptorUpdates};
use crate::scheduler::tests::{assert_no_misuse, device, schedulers};
use cal3ds_api::regions::{FCRAM_PADDR, VRAM_PADDR, VRAM_SIZE};
use std::collections::HashSet;
use vk::MemoryPropertyFlags as Kind;

const HOST: Kind = Kind::from_raw(Kind::HOST_VISIBLE.as_raw() | Kind::HOST_COHERENT.as_raw());

fn memory_of(kinds: &[Kind]) -> vk::PhysicalDeviceMemoryProperties {
    let mut memory = vk::PhysicalDeviceMemoryProperties { memory_type_count: kinds.len() as u32, ..Default::default() };
    for (to, &property_flags) in memory.memory_types.iter_mut().zip(kinds) {
        to.property_flags = property_flags;
    }
    memory
}

#[test]
fn memory_for_each_kind_of_buffer() {
    use StreamKind::{Download, Stream, Upload};
    let choose = |kinds: &[Kind], kind| memory_type(&memory_of(kinds), !0, kind);
    // A PC with a card.
    let card = [Kind::DEVICE_LOCAL, HOST, HOST | Kind::HOST_CACHED, HOST | Kind::DEVICE_LOCAL];
    assert_eq!([Upload, Download, Stream].map(|kind| choose(&card, kind)), [Some(1), Some(2), Some(3)]);
    assert_eq!(memory_type(&memory_of(&card), 0b0110, Stream), Some(1), "of those the buffer can be in");
    assert_eq!(choose(&card[..2], Download), Some(1), "coherent goes first, and then cached");
    // An Adreno 610: what is cached is not coherent. Reading fast is worth more.
    let adreno = [Kind::DEVICE_LOCAL, HOST | Kind::DEVICE_LOCAL, Kind::HOST_VISIBLE | Kind::HOST_CACHED];
    assert_eq!([Upload, Download, Stream].map(|kind| choose(&adreno, kind)), [Some(1), Some(2), Some(1)]);
    assert_eq!(choose(&[Kind::HOST_VISIBLE], Stream), Some(0));
    assert_eq!(choose(&[Kind::DEVICE_LOCAL, HOST | Kind::PROTECTED], Upload), None);
}

#[test]
fn whole_atoms_only() {
    assert_eq!(whole_atoms_of(0, 0, 64, 1000), None);
    assert_eq!(whole_atoms_of(1000, 4, 64, 1000), None);
    assert_eq!(whole_atoms_of(70, 10, 64, 1000), Some((64, 64)));
    assert_eq!(whole_atoms_of(64, 64, 64, 1000), Some((64, 64)));
    assert_eq!(whole_atoms_of(60, 10, 64, 1000), Some((0, 128)));
    assert_eq!(whole_atoms_of(970, 10, 64, 1000), Some((960, vk::WHOLE_SIZE)), "the memory ends there");
    assert_eq!(whole_atoms_of(5, 7, 1, 1000), Some((5, 7)));
}

fn copy(scheduler: &mut Scheduler, from: (vk::Buffer, u32), to: (vk::Buffer, u32), size: u32) {
    let region = vk::BufferCopy { src_offset: from.1.into(), dst_offset: to.1.into(), size: size.into() };
    scheduler.record(move |device, commands| {
        let to_host = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ | vk::AccessFlags::TRANSFER_WRITE);
        let (transfer, host) = (vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST);
        // SAFETY: the test waits for the GPU before the buffers go.
        unsafe {
            device.cmd_copy_buffer(commands, from.0, to.0, &[region]);
            let none = Default::default();
            device.cmd_pipeline_barrier(commands, transfer, host | transfer, none, &[to_host], &[], &[]);
        }
    });
}

/// Many rounds through small buffers. A piece that is handed out while the GPU still uses it would come out wrong.
#[test]
fn data_goes_through_the_gpu() {
    let Some(device) = device() else { return };
    use vk::BufferUsageFlags as Usage;
    for mut scheduler in schedulers(&device) {
        for kind in [StreamKind::Upload, StreamKind::Stream] {
            let mut up = StreamBuffer::new(&device, Usage::TRANSFER_SRC, 4096, kind);
            let mut down = StreamBuffer::new(&device, Usage::TRANSFER_DST, 64 << 10, StreamKind::Download);
            assert_eq!(up.size(), 4096);
            let (mut expected, mut rounds) = (Vec::new(), 0);
            for step in 0..600_u32 {
                let size = 4 + step * 52 % 1000;
                let (from, again) = up.map(&mut scheduler, size, 16);
                rounds += u32::from(again);
                let bytes = |step: u32| (0..size).map(move |at| (at * 7 + step) as u8);
                up.data(from, size).iter_mut().zip(bytes(step)).for_each(|(to, byte)| *to = byte);
                up.commit(&scheduler, size);
                let (to, _) = down.map(&mut scheduler, size, 4);
                down.commit(&scheduler, size);
                copy(&mut scheduler, (up.handle(), from), (down.handle(), to), size);
                expected.push((to, bytes(step).collect::<Vec<_>>()));
                // Often in the middle of a round, and at times not within one.
                if step % 11 == 10 && step % 100 < 60 {
                    scheduler.flush(None, None);
                }
                if step % 60 == 59 {
                    scheduler.finish();
                    for (at, bytes) in expected.drain(..) {
                        down.invalidate(at, bytes.len() as u32);
                        assert!(down.data(at, bytes.len() as u32) == &bytes[..], "step {step}, at {at}");
                    }
                }
            }
            assert!(rounds > 50);
            scheduler.finish();
        }
    }
    assert_no_misuse();
}

/// A size no heap has becomes one that it has.
#[test]
fn a_buffer_that_is_too_large() {
    let Some(device) = device() else { return };
    let heaps = &device.memory.memory_heaps[..device.memory.memory_heap_count as usize];
    let index = memory_type(&device.memory, !0, StreamKind::Stream).unwrap();
    let heap = heaps[device.memory.memory_types[index as usize].heap_index as usize].size;
    if heap > 1 << 30 {
        return; // Not worth filling the memory for.
    }
    let buffer = StreamBuffer::new(&device, vk::BufferUsageFlags::VERTEX_BUFFER, heap, StreamKind::Stream);
    assert!(buffer.size() <= heap / 2 && buffer.size() >= 8 << 10);
}

/// What the game writes, the GPU reads, without a copy.
#[test]
fn guest_memory_on_the_gpu() {
    let Some(device) = device() else { return };
    let memory = GuestMemory::new(true).unwrap();
    let Some(buffer) = GuestBuffer::new(&device, &memory) else {
        assert!(!device.features.external_memory_host || cfg!(not(windows)), "this device can");
        return eprintln!("not tested, the device takes no memory by its address");
    };
    assert_eq!(buffer.offset(PAddr(VRAM_PADDR + VRAM_SIZE - 4), 5), None);
    assert_eq!(buffer.offset(PAddr(0x100), 4), None);
    for mut scheduler in schedulers(&device) {
        let usage = vk::BufferUsageFlags::TRANSFER_DST;
        let mut down = StreamBuffer::new(&device, usage, 4096, StreamKind::Download);
        for (number, addr) in
            [FCRAM_PADDR + 0x123_4560, VRAM_PADDR, VRAM_PADDR + VRAM_SIZE - 16].into_iter().enumerate()
        {
            let data: [u8; 16] = std::array::from_fn(|at| (at * 3 + number) as u8);
            let (to, _) = down.map(&mut scheduler, 16, 4);
            down.commit(&scheduler, 16);
            copy(&mut scheduler, (buffer.handle(), buffer.offset(PAddr(addr), 16).unwrap()), (down.handle(), to), 16);
            // After the command was recorded, before it is sent.
            memory.write_phys(PAddr(addr), &data);
            if !buffer.is_coherent() {
                let page = memory.phys(PAddr(addr), 16).unwrap();
                unsafe { write_out_data_cache(page.as_ptr(), page.len()) };
            }
            scheduler.finish();
            down.invalidate(to, 16);
            assert_eq!(down.data(to, 16), data, "{addr:#x}");
        }
    }
    drop(buffer);
    assert_no_misuse();
}

#[test]
fn watches_guest_memory() {
    let ticks = Arc::new(Ticks::fake());
    let mut watch = InPlaceWatch::new(ticks.clone());
    let (addr, data) = (PAddr(FCRAM_PADDR + 0x2000), [0_u8; 64]);
    let draw_for_a_while = |watch: &mut InPlaceWatch| {
        (0..40).fold(false, |_, _| {
            watch.end_frame();
            watch.may_use(addr, &data, 5)
        })
    };
    assert!(!draw_for_a_while(&mut watch), "nobody would tell of writes");
    assert_eq!((watch.on_write(addr, 4), watch.generation()), (None, 0));

    let Some(device) = device() else { return };
    let memory = GuestMemory::new(false).unwrap();
    let Some(buffer) = GuestBuffer::new(&device, &memory) else { return };
    watch.bind(&memory, &buffer);
    assert!(draw_for_a_while(&mut watch));
    let before = watch.generation();
    ticks.finish(4);
    ticks.refresh();
    assert_eq!(watch.on_write(PAddr(addr.0 + 0x1000), 4), None);
    assert_eq!(watch.on_write(addr, 4), Some(5));
    assert_eq!((watch.on_write(addr, 4), watch.generation()), (None, before + 1));
    watch.note_wait(Duration::from_millis(1));
    assert!(!watch.may_use(addr, &data, 6));
    watch.reset();
    assert!(draw_for_a_while(&mut watch));
    ticks.finish(5);
    ticks.refresh();
    assert_eq!(watch.on_write(addr, 4), None, "the GPU is done");
}

/// More sets than a pool has room for, each its own, and written before the commands go.
#[test]
fn descriptor_sets() {
    let Some(device) = device() else { return };
    let binding = |binding, kind| {
        let stages = vk::ShaderStageFlags::ALL;
        vk::DescriptorSetLayoutBinding::default()
            .binding(binding)
            .descriptor_type(kind)
            .descriptor_count(1)
            .stage_flags(stages)
    };
    let (uniform, storage) = (vk::DescriptorType::UNIFORM_BUFFER, vk::DescriptorType::STORAGE_BUFFER);
    let usage = vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER;
    for mut scheduler in schedulers(&device) {
        let buffer = StreamBuffer::new(&device, usage, 4096, StreamKind::Stream);
        let bindings = [binding(0, uniform), binding(1, storage)];
        let mut heap = DescriptorHeap::with_count(&device, scheduler.ticks(), &bindings, 16);
        let mut updates = DescriptorUpdates::new(&device);
        scheduler.before_dispatch(updates.writer());
        let layouts = [heap.layout()];
        let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts);
        // SAFETY: destroyed below, when the GPU is done.
        let layout = unsafe { device.raw.create_pipeline_layout(&info, None).unwrap() };
        let mut sets = HashSet::new();
        let mut draw = |scheduler: &mut Scheduler, sets: &mut HashSet<vk::DescriptorSet>| {
            let set = heap.commit();
            updates.buffer(set, 0, buffer.handle(), 0..256, uniform);
            updates.buffer(set, 1, buffer.handle(), 256..vk::WHOLE_SIZE, storage);
            scheduler.record(move |device, commands| {
                let compute = vk::PipelineBindPoint::COMPUTE;
                // SAFETY: the set stays until the tick is over.
                unsafe { device.cmd_bind_descriptor_sets(commands, compute, layout, 0, &[set], &[]) };
            });
            sets.insert(set)
        };
        // Also more writes than are kept.
        for _ in 0..1500 {
            assert!(draw(&mut scheduler, &mut sets), "in use in this tick");
        }
        scheduler.finish();
        for _ in 0..1000 {
            draw(&mut scheduler, &mut sets);
        }
        assert_eq!(sets.len(), 1536, "the batches of the first tick are enough");
        scheduler.finish();
        unsafe { device.raw.destroy_pipeline_layout(layout, None) };
    }
    assert_no_misuse();
}
