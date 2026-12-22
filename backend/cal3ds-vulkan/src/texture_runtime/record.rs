// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: the commands that copy, blit and clear images.
//!
//! Images are in the general layout between commands. All of these are recorded outside of a render pass: who calls them
//! has ended it.

use super::image::Kind;
use crate::scheduler::Scheduler;
use ash::vk;
use cal3ds_common::math::Rect;
use cal3ds_video::surface::{ClearValue, TextureBlit, TextureClear};
use vk::{AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stages};

/// One side of a copy: an image and what it is used for otherwise.
#[derive(Clone, Copy, Debug)]
pub(super) struct Side {
    pub image: vk::Image,
    pub access: Access,
    pub stages: Stages,
}

pub(super) fn range(aspect: vk::ImageAspectFlags, level: u32, levels: u32, layer: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: aspect,
        base_mip_level: level,
        level_count: levels,
        base_array_layer: layer,
        layer_count: vk::REMAINING_ARRAY_LAYERS,
    }
}
fn whole(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    range(aspect, 0, vk::REMAINING_MIP_LEVELS, 0)
}
pub(super) fn layer(aspect: vk::ImageAspectFlags, level: u32, layer: u32) -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level: level, base_array_layer: layer, layer_count: 1 }
}
fn change(
    image: vk::Image,
    range: vk::ImageSubresourceRange,
    from: (Access, Layout),
    to: (Access, Layout),
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_access_mask(from.0)
        .dst_access_mask(to.0)
        .old_layout(from.1)
        .new_layout(to.1)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range)
}
/// # Safety
/// The images live until the GPU is done, and no render pass is open.
unsafe fn barrier(
    device: &ash::Device,
    commands: vk::CommandBuffer,
    (from, to): (Stages, Stages),
    images: &[vk::ImageMemoryBarrier<'_>],
) {
    unsafe { device.cmd_pipeline_barrier(commands, from, to, vk::DependencyFlags::BY_REGION, &[], &[], images) }
}

/// Brings new images into the layout they are used in, and writes them once in full if they are of a kind that is.
///
/// An image nothing was written to is not harmless to draw into or to load. Where the GPU keeps side data for an image (an
/// Adreno's framebuffer compression has flags for every block of pixels, which it consults when it writes into a block and
/// not only when it reads one), a new image has there whatever its memory held before, and once a game has run a while the
/// memory of a new image is memory the allocator has handed out before. A render pass that begins on such an image without
/// a clear (its first draw covers the viewport, or it loads what is there) has the GPU take those bytes for flags. With a
/// Turnip that does not initialise them itself, an Adreno 650 locked up so that the whole device reset: Shinobi 3D at the
/// scene change after its opening video, four times out of four (2026-11-23); the image was the second image of a colour
/// target, made for a full-screen effect that samples what it draws over. Clearing all of an image writes every block and
/// its flags.
///
/// Whatever comes next waits for this: the barriers of what uses an image name what is done with it otherwise, and none of
/// them knows that it is new.
pub(super) fn init(scheduler: &mut Scheduler, kind: &Kind, images: Vec<vk::Image>) {
    let (aspect, is_colour, is_written) = (kind.aspect, kind.is_colour(), kind.is_written_when_new());
    scheduler.record(move |device, commands| {
        let anything = (Access::MEMORY_READ | Access::MEMORY_WRITE, Layout::GENERAL);
        let written = (Access::TRANSFER_WRITE, Layout::GENERAL);
        let (first, stage) = if is_written { (written, Stages::TRANSFER) } else { (anything, Stages::ALL_COMMANDS) };
        let range = whole(aspect);
        let barriers = |from, to| images.iter().map(|&image| change(image, range, from, to)).collect::<Vec<_>>();
        // SAFETY: images live until the GPU is done.
        unsafe {
            let new = barriers((Access::empty(), Layout::UNDEFINED), first);
            barrier(device, commands, (Stages::TOP_OF_PIPE, stage), &new);
            for &image in images.iter().filter(|_| is_written) {
                if is_colour {
                    let nothing = vk::ClearColorValue::default();
                    device.cmd_clear_color_image(commands, image, Layout::GENERAL, &nothing, &[range]);
                } else {
                    let nothing = vk::ClearDepthStencilValue::default();
                    device.cmd_clear_depth_stencil_image(commands, image, Layout::GENERAL, &nothing, &[range]);
                }
            }
            if is_written {
                barrier(device, commands, (Stages::TRANSFER, Stages::ALL_COMMANDS), &barriers(written, anything));
            }
        }
    });
}

/// Of one rectangle to the same place in another image.
pub(super) fn copy_in_place(aspect: vk::ImageAspectFlags, x: u32, y: u32, width: u32, height: u32) -> vk::ImageCopy {
    copy_region(aspect, (0, 0), (0, 0), (x, y), (x, y), (width, height))
}
/// Levels and layers of the two sides are pairs.
pub(super) fn copy_region(
    aspect: vk::ImageAspectFlags,
    (src_level, src_layer): (u32, u32),
    (dst_level, dst_layer): (u32, u32),
    src: (u32, u32),
    dst: (u32, u32),
    (width, height): (u32, u32),
) -> vk::ImageCopy {
    let offset = |(x, y): (u32, u32)| vk::Offset3D { x: x as i32, y: y as i32, z: 0 };
    vk::ImageCopy {
        src_subresource: layer(aspect, src_level, src_layer),
        src_offset: offset(src),
        dst_subresource: layer(aspect, dst_level, dst_layer),
        dst_offset: offset(dst),
        extent: vk::Extent3D { width, height, depth: 1 },
    }
}

/// Copies between two images, or within one.
pub(super) fn copies(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    from: Side,
    to: Side,
    copies: Vec<vk::ImageCopy>,
) {
    let stages = from.stages | to.stages;
    scheduler.record(move |device, commands| {
        let layouts = if from.image == to.image {
            (Layout::GENERAL, Layout::GENERAL)
        } else {
            (Layout::TRANSFER_SRC_OPTIMAL, Layout::TRANSFER_DST_OPTIMAL)
        };
        let range = whole(aspect);
        let before = [
            change(from.image, range, (from.access, Layout::GENERAL), (Access::TRANSFER_READ, layouts.0)),
            change(to.image, range, (to.access, Layout::GENERAL), (Access::TRANSFER_WRITE, layouts.1)),
        ];
        let after = [
            change(from.image, range, (Access::empty(), layouts.0), (Access::empty(), Layout::GENERAL)),
            change(to.image, range, (Access::TRANSFER_WRITE, layouts.1), (to.access, Layout::GENERAL)),
        ];
        // SAFETY: images live until the GPU is done.
        unsafe {
            barrier(device, commands, (stages, Stages::TRANSFER), &before);
            device.cmd_copy_image(commands, from.image, layouts.0, to.image, layouts.1, &copies);
            barrier(device, commands, (Stages::TRANSFER, stages), &after);
        }
    });
}

/// The contents of one image for a new one of the same size, which has no layout yet.
pub(super) fn copy_to_new(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    from: Side,
    to: vk::Image,
    (width, height): (u32, u32),
    levels: u32,
    layers: u32,
) {
    scheduler.record(move |device, commands| {
        let range = whole(aspect);
        let (src, dst) = (Layout::TRANSFER_SRC_OPTIMAL, Layout::TRANSFER_DST_OPTIMAL);
        let before = [
            change(from.image, range, (from.access, Layout::GENERAL), (Access::TRANSFER_READ, src)),
            change(to, range, (Access::empty(), Layout::UNDEFINED), (Access::TRANSFER_WRITE, dst)),
        ];
        let after = [change(to, range, (Access::TRANSFER_WRITE, dst), (from.access, Layout::GENERAL))];
        let copies: Vec<_> = (0..levels)
            .map(|level| {
                let size = ((width >> level).max(1), (height >> level).max(1));
                let mut copy = copy_region(aspect, (level, 0), (level, 0), (0, 0), (0, 0), size);
                (copy.src_subresource.layer_count, copy.dst_subresource.layer_count) = (layers, layers);
                copy
            })
            .collect();
        // SAFETY: images live until the GPU is done.
        unsafe {
            barrier(device, commands, (from.stages, Stages::TRANSFER), &before);
            device.cmd_copy_image(commands, from.image, src, to, dst, &copies);
            barrier(device, commands, (Stages::TRANSFER, from.stages), &after);
        }
    });
}

/// Brings the second image of a render target up to date.
pub(super) struct SecondImage {
    pub from: Side,
    pub to: vk::Image,
    /// Undefined for one that nothing was done with yet.
    pub to_layout: Layout,
    pub aspect: vk::ImageAspectFlags,
    pub levels: u32,
    pub copies: Vec<vk::ImageCopy>,
    /// The images change places: the first is sampled from here on and the second is drawn to. Otherwise it is the
    /// other way round.
    pub swaps: bool,
}
pub(super) fn second_image(scheduler: &mut Scheduler, what: SecondImage) {
    scheduler.record(move |device, commands| {
        let SecondImage { from, to, to_layout, aspect, levels, copies, swaps } = what;
        let range = range(aspect, 0, levels, 0);
        let (src, dst) = (Layout::TRANSFER_SRC_OPTIMAL, Layout::TRANSFER_DST_OPTIMAL);
        let (drawn, stages) = if aspect.contains(vk::ImageAspectFlags::COLOR) {
            (Access::COLOR_ATTACHMENT_WRITE, Stages::COLOR_ATTACHMENT_OUTPUT)
        } else {
            (Access::DEPTH_STENCIL_ATTACHMENT_WRITE, Stages::EARLY_FRAGMENT_TESTS | Stages::LATE_FRAGMENT_TESTS)
        };
        let (stages, sampled) = (from.stages | stages, Access::SHADER_READ);
        let (then_from, then_to) = if swaps { (sampled, drawn) } else { (drawn, sampled) };
        let before = [
            change(from.image, range, (drawn, Layout::GENERAL), (Access::TRANSFER_READ, src)),
            change(to, range, (sampled, to_layout), (Access::TRANSFER_WRITE, dst)),
        ];
        let after = [
            change(from.image, range, (Access::TRANSFER_READ, src), (then_from, Layout::GENERAL)),
            change(to, range, (Access::TRANSFER_WRITE, dst), (then_to, Layout::GENERAL)),
        ];
        // SAFETY: images live until the GPU is done.
        unsafe {
            barrier(device, commands, (stages, Stages::TRANSFER), &before);
            if !copies.is_empty() {
                device.cmd_copy_image(commands, from.image, src, to, dst, &copies);
            }
            barrier(device, commands, (Stages::TRANSFER, stages), &after);
        }
    });
}

fn corners(rect: &Rect<u32>) -> [vk::Offset3D; 2] {
    let corner = |x: u32, y: u32, z| vk::Offset3D { x: x as i32, y: y as i32, z };
    [corner(rect.left, rect.bottom, 0), corner(rect.right, rect.top, 1)]
}
fn blit_region(aspect: vk::ImageAspectFlags, blit: &TextureBlit) -> vk::ImageBlit {
    vk::ImageBlit {
        src_subresource: layer(aspect, blit.src_level, blit.src_layer),
        src_offsets: corners(&blit.src_rect),
        dst_subresource: layer(aspect, blit.dst_level, blit.dst_layer),
        dst_offsets: corners(&blit.dst_rect),
    }
}

pub(super) fn blit(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    from: Side,
    to: Side,
    filter: vk::Filter,
    blit: &TextureBlit,
) {
    let stages = from.stages | to.stages;
    let (region, src_level, dst_level) = (blit_region(aspect, blit), blit.src_level, blit.dst_level);
    scheduler.record(move |device, commands| {
        let (src, dst) = (Layout::TRANSFER_SRC_OPTIMAL, Layout::TRANSFER_DST_OPTIMAL);
        let ranges = (range(aspect, src_level, 1, 0), range(aspect, dst_level, 1, 0));
        let before = [
            change(from.image, ranges.0, (from.access, Layout::GENERAL), (Access::TRANSFER_READ, src)),
            change(to.image, ranges.1, (to.access, Layout::GENERAL), (Access::TRANSFER_WRITE, dst)),
        ];
        let after = [
            change(from.image, ranges.0, (Access::TRANSFER_READ, src), (from.access, Layout::GENERAL)),
            change(to.image, ranges.1, (Access::TRANSFER_WRITE, dst), (to.access, Layout::GENERAL)),
        ];
        // SAFETY: images live until the GPU is done.
        unsafe {
            barrier(device, commands, (stages, Stages::TRANSFER), &before);
            device.cmd_blit_image(commands, from.image, src, to.image, dst, &[region], filter);
            barrier(device, commands, (Stages::TRANSFER, stages), &after);
        }
    });
}

/// Between the images that one surface has at two scales.
pub(super) fn blit_scale(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    from: vk::Image,
    to: vk::Image,
    blit: &TextureBlit,
) {
    let (region, src_level, dst_level) = (blit_region(aspect, blit), blit.src_level, blit.dst_level);
    scheduler.record(move |device, commands| {
        let (src, dst) = (Layout::TRANSFER_SRC_OPTIMAL, Layout::TRANSFER_DST_OPTIMAL);
        let ranges = (range(aspect, src_level, 1, 0), range(aspect, dst_level, 1, 0));
        let read = Access::SHADER_READ
            | Access::DEPTH_STENCIL_ATTACHMENT_READ
            | Access::COLOR_ATTACHMENT_READ
            | Access::TRANSFER_READ;
        let anything = Access::MEMORY_WRITE | Access::MEMORY_READ;
        let before = [
            change(from, ranges.0, (Access::MEMORY_WRITE, Layout::GENERAL), (Access::TRANSFER_READ, src)),
            change(to, ranges.1, (read, Layout::GENERAL), (Access::TRANSFER_WRITE, dst)),
        ];
        let after = [
            change(from, ranges.0, (Access::empty(), src), (anything, Layout::GENERAL)),
            change(to, ranges.1, (Access::TRANSFER_WRITE, dst), (anything, Layout::GENERAL)),
        ];
        // SAFETY: images live until the GPU is done.
        unsafe {
            barrier(device, commands, (Stages::ALL_COMMANDS, Stages::TRANSFER), &before);
            device.cmd_blit_image(commands, from, src, to, dst, &[region], vk::Filter::NEAREST);
            barrier(device, commands, (Stages::TRANSFER, Stages::ALL_COMMANDS), &after);
        }
    });
}

pub(super) fn clear_value(value: ClearValue) -> vk::ClearValue {
    match value {
        ClearValue::Colour(float32) => vk::ClearValue { color: vk::ClearColorValue { float32 } },
        ClearValue::Depth(depth, stencil) => {
            vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth, stencil: stencil.into() } }
        }
    }
}
/// A whole level of one layer.
pub(super) fn clear_level(scheduler: &mut Scheduler, aspect: vk::ImageAspectFlags, of: Side, clear: &TextureClear) {
    let range = vk::ImageSubresourceRange { layer_count: 1, ..range(aspect, clear.level, 1, clear.layer) };
    let value = clear.value;
    scheduler.record(move |device, commands| {
        let dst = Layout::TRANSFER_DST_OPTIMAL;
        let before = [change(of.image, range, (of.access, Layout::GENERAL), (Access::TRANSFER_WRITE, dst))];
        let after = [change(of.image, range, (Access::TRANSFER_WRITE, dst), (of.access, Layout::GENERAL))];
        // SAFETY: images live until the GPU is done.
        unsafe {
            barrier(device, commands, (of.stages, Stages::TRANSFER), &before);
            match value {
                ClearValue::Colour(float32) => {
                    let value = vk::ClearColorValue { float32 };
                    device.cmd_clear_color_image(commands, of.image, dst, &value, &[range]);
                }
                ClearValue::Depth(depth, stencil) => {
                    let value = vk::ClearDepthStencilValue { depth, stencil: stencil.into() };
                    device.cmd_clear_depth_stencil_image(commands, of.image, dst, &value, &[range]);
                }
            }
            barrier(device, commands, (Stages::TRANSFER, of.stages), &after);
        }
    });
}
/// A part of an image, by a render pass that does nothing but begin with a clear.
pub(super) fn clear_by_pass(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    of: Side,
    clear: &TextureClear,
    pass: vk::RenderPass,
    framebuffer: vk::Framebuffer,
) {
    let (range, area) = (range(aspect, clear.level, 1, clear.layer), area_of(&clear.rect));
    // One for each attachment that the pass may clear.
    let values = [clear_value(clear.value); 2];
    scheduler.record(move |device, commands| {
        let (access, stages) = if aspect.contains(vk::ImageAspectFlags::COLOR) {
            (Access::COLOR_ATTACHMENT_READ | Access::COLOR_ATTACHMENT_WRITE, Stages::COLOR_ATTACHMENT_OUTPUT)
        } else {
            (
                Access::DEPTH_STENCIL_ATTACHMENT_READ | Access::DEPTH_STENCIL_ATTACHMENT_WRITE,
                // The late tests as well: the store of the pass is among them.
                Stages::EARLY_FRAGMENT_TESTS | Stages::LATE_FRAGMENT_TESTS,
            )
        };
        let before = [change(of.image, range, (of.access, Layout::GENERAL), (access, Layout::GENERAL))];
        let after = [change(of.image, range, (access, Layout::GENERAL), (of.access, Layout::GENERAL))];
        let begin = vk::RenderPassBeginInfo::default()
            .render_pass(pass)
            .framebuffer(framebuffer)
            .render_area(area)
            .clear_values(&values);
        // SAFETY: images and framebuffers live until the GPU is done.
        unsafe {
            barrier(device, commands, (of.stages, stages), &before);
            device.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
            device.cmd_end_render_pass(commands);
            barrier(device, commands, (stages, of.stages), &after);
        }
    });
}
/// The rectangle as an area of an image, whichever way round its edges are.
pub(super) fn area_of(rect: &Rect<u32>) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D { x: rect.left.min(rect.right) as i32, y: rect.bottom.min(rect.top) as i32 },
        extent: vk::Extent2D { width: rect.width(), height: rect.height() },
    }
}

/// Into one level of an image.
pub(super) fn upload(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    from: vk::Buffer,
    to: Side,
    level: u32,
    copies: Vec<vk::BufferImageCopy>,
) {
    scheduler.record(move |device, commands| {
        let (range, dst) = (range(aspect, level, 1, 0), Layout::TRANSFER_DST_OPTIMAL);
        let before = [change(to.image, range, (to.access, Layout::GENERAL), (Access::TRANSFER_WRITE, dst))];
        let after = [change(to.image, range, (Access::TRANSFER_WRITE, dst), (to.access, Layout::GENERAL))];
        // SAFETY: images and buffers live until the GPU is done.
        unsafe {
            barrier(device, commands, (to.stages, Stages::TRANSFER), &before);
            device.cmd_copy_buffer_to_image(commands, from, to.image, dst, &copies);
            barrier(device, commands, (Stages::TRANSFER, to.stages), &after);
        }
    });
}
/// From one level of an image, for the CPU to read.
pub(super) fn download(
    scheduler: &mut Scheduler,
    aspect: vk::ImageAspectFlags,
    from: Side,
    to: vk::Buffer,
    copy: vk::BufferImageCopy,
) {
    scheduler.record(move |device, commands| {
        let (range, src) = (range(aspect, copy.image_subresource.mip_level, 1, 0), Layout::TRANSFER_SRC_OPTIMAL);
        let before = [change(from.image, range, (Access::MEMORY_WRITE, Layout::GENERAL), (Access::TRANSFER_READ, src))];
        let after = [change(from.image, range, (Access::empty(), src), (Access::MEMORY_WRITE, Layout::GENERAL))];
        let memory = [vk::MemoryBarrier::default()
            .src_access_mask(Access::MEMORY_WRITE)
            .dst_access_mask(Access::MEMORY_READ | Access::MEMORY_WRITE)];
        let by_region = vk::DependencyFlags::BY_REGION;
        // SAFETY: images and buffers live until the GPU is done.
        unsafe {
            barrier(device, commands, (from.stages, Stages::TRANSFER), &before);
            device.cmd_copy_image_to_buffer(commands, from.image, src, to, &[copy]);
            device.cmd_pipeline_barrier(
                commands,
                Stages::TRANSFER,
                from.stages | Stages::HOST,
                by_region,
                &memory,
                &[],
                &after,
            );
        }
    });
}
