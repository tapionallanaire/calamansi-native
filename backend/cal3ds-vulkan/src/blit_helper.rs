// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-blit-helper`: Blit helper: format reinterpretation, relayout, depth copies, texture filters.
//!
//! Blits and conversions that need a shader. Its GLSL files are in `shaders/`, next to their SPIR-V.
//! Those that can fail return `false` if this device or format cannot do it.
//!
//! Where this differs from the C++:
//!
//! - The open render pass ends before anything else. Its end may submit, and descriptor sets and room in the stencil
//!   buffer that were taken before that would be given out again while the GPU still uses them.
//! - Every pass waits for what was done to its images and makes what it writes visible to all their uses. In the C++ the
//!   passes that draw leave that out, and D24S8 to RGBA8 only thinks of transfers and discards the rest of its target.
//! - A depth blit goes by coordinates from 0 to 1, which its sampler wants, and writes the stencil. The C++ gives texels,
//!   so that nearly every pixel gets the last one of the source, and leaves the stencil test off, so that none is written.
//! - Shaders that take the 24 bits of a depth round to the nearest. The C++ cuts off, which gives one too many for most of
//!   the farther half, so that a depth that goes to RGBA8 and back moves each time. The farthest one it also shifts out of
//!   32 bits, which is undefined.
//! - Filters and depth blits into images with several samples are refused: the render pass has one.
//!
//! Anime4K is its last step alone, as in the C++: only the OpenGL renderer, which is not ported, runs `x_gradient.frag` and
//! `y_gradient.frag` before it.

mod pipelines;
#[cfg(test)]
mod tests;

use crate::Gfx;
use crate::buffers::{StreamBuffer, StreamKind};
use crate::descriptors::{DescriptorHeap, DescriptorUpdates};
use crate::render_pass::{PassBegin, PassKey};
use crate::scheduler::Bound;
use crate::texture_runtime::{Slot, Surface, View};
use ash::vk;
use bytemuck::Pod;
use cal3ds_api::settings::TextureFilter;
use cal3ds_common::math::Rect;
use cal3ds_video::runtime::CachedSurface;
use cal3ds_video::surface::{BufferTextureCopy, PixelFormat, SurfaceType, TextureBlit, TextureCopy, TextureRelayout};
use pipelines::{Compute, Fragment, Pipelines};
use vk::{AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stages};

/// Conversions between formats that share memory in the console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversion {
    D24S8ToRgba8,
    D16ToRg8,
    Rg8ToD16,
    Rgba8ToD24S8,
    Rgba4ToRgb5A1,
}

/// The most bytes of stencil that are in the buffer at once: the largest depth buffer at a high scale (1024x1024 at 4x)
/// fits twice.
const STENCIL_BUFFER_SIZE: u64 = 32 << 20;

/// An image, and how it is used outside of here.
#[derive(Clone, Copy)]
struct Picture {
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    access: Access,
    stages: Stages,
}
impl Picture {
    fn of(surface: &Surface, slot: Slot) -> Self {
        let (aspect, mut access, mut stages) = (surface.aspect(), surface.access(), surface.stages());
        if aspect.contains(vk::ImageAspectFlags::DEPTH) {
            // Depth comes from passes, whether the surface was noted as a target or not.
            access |= Access::DEPTH_STENCIL_ATTACHMENT_READ | Access::DEPTH_STENCIL_ATTACHMENT_WRITE;
            stages |= Stages::EARLY_FRAGMENT_TESTS | Stages::LATE_FRAGMENT_TESTS;
        }
        Self { image: surface.image(slot), aspect, access, stages }
    }
    fn layout_to_sample(&self) -> Layout {
        match self.aspect.contains(vk::ImageAspectFlags::DEPTH) {
            true => Layout::DEPTH_STENCIL_READ_ONLY_OPTIMAL,
            false => Layout::GENERAL,
        }
    }
    fn barrier(&self, from: (Access, Layout), to: (Access, Layout)) -> vk::ImageMemoryBarrier<'static> {
        vk::ImageMemoryBarrier::default()
            .src_access_mask(from.0)
            .dst_access_mask(to.0)
            .old_layout(from.1)
            .new_layout(to.1)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: self.aspect,
                level_count: vk::REMAINING_MIP_LEVELS,
                layer_count: vk::REMAINING_ARRAY_LAYERS,
                ..Default::default()
            })
    }
}

/// The images of a pass, and what it does with them. All are in the layout `GENERAL` before and after, with their
/// contents kept.
#[derive(Clone, Copy)]
struct Use {
    images: [(Picture, Access, Layout); 2],
    /// The second is only there where the pass writes an image.
    count: usize,
    stages: Stages,
}
impl Use {
    /// Barriers from the use outside to this one, or back.
    fn record(&self, device: &ash::Device, commands: vk::CommandBuffer, begins: bool) {
        let used = &self.images[..self.count];
        let outside = used.iter().fold(Stages::empty(), |all, (picture, ..)| all | picture.stages);
        let barriers = self.images.map(|(picture, access, layout)| {
            let (there, here) = ((picture.access, Layout::GENERAL), (access, layout));
            if begins { picture.barrier(there, here) } else { picture.barrier(here, there) }
        });
        let (from, to) = if begins { (outside, self.stages) } else { (self.stages, outside) };
        // SAFETY: images live until the GPU is done, and no pass is open.
        unsafe {
            device.cmd_pipeline_barrier(
                commands,
                from,
                to,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers[..self.count],
            );
        }
    }
}

/// A stencil in the buffer: its first byte and its row length, as the shaders take it.
type StencilAt = [i32; 2];
/// Where a shader takes the stencil from.
#[derive(Clone, Copy)]
enum Stencil {
    Bytes(StencilAt),
    Sampled(vk::ImageView),
}
impl Stencil {
    fn at(self) -> StencilAt {
        match self {
            Self::Bytes(at) => at,
            Self::Sampled(_) => [0; 2],
        }
    }
}

/// What a shader takes, by view: colour, or depth and stencil.
#[derive(Clone, Copy)]
struct Source {
    picture: Picture,
    view: vk::ImageView,
    stencil: Option<Stencil>,
}
/// An image that a shader writes as a storage image.
#[derive(Clone, Copy)]
struct Stored {
    picture: Picture,
    view: vk::ImageView,
}
/// One that is drawn to, in a pass that keeps what is not drawn over.
struct Target {
    picture: Picture,
    begin: PassBegin,
}

pub struct BlitHelper {
    pipelines: Pipelines,
    /// Depth or colour, stencil, image that is written, stencil in the buffer.
    compute: DescriptorHeap,
    /// The same with a buffer that is written, and samplers.
    to_buffer: DescriptorHeap,
    depth_blit: DescriptorHeap,
    one_texture: DescriptorHeap,
    three_textures: DescriptorHeap,
    linear: vk::Sampler,
    nearest: vk::Sampler,
    stencil: StreamBuffer,
    stencil_view: vk::BufferView,
}
impl BlitHelper {
    pub fn new(gfx: &mut Gfx) -> Self {
        let device = &gfx.device;
        let heap = |bindings: &[_], count| DescriptorHeap::with_count(device, gfx.scheduler.ticks(), bindings, count);
        let compute = heap(&pipelines::COMPUTE_BINDINGS, 1024);
        let to_buffer = heap(&pipelines::TO_BUFFER_BINDINGS, 1024);
        let depth_blit = heap(&pipelines::DEPTH_BLIT_BINDINGS, 16);
        let one_texture = heap(&pipelines::TEXTURE_BINDINGS[..1], 16);
        let three_textures = heap(&pipelines::TEXTURE_BINDINGS, 16);

        // A view cannot have more texels than this.
        let size = STENCIL_BUFFER_SIZE.min(device.features.max_texel_buffer);
        let usage = vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER;
        let stencil = StreamBuffer::new(device, usage, size, StreamKind::Stream);
        let view = vk::BufferViewCreateInfo::default()
            .buffer(stencil.handle())
            .format(vk::Format::R8_UINT)
            .range(vk::WHOLE_SIZE);
        // SAFETY: a buffer of this device, which goes after its view.
        let stencil_view = unsafe { device.raw.create_buffer_view(&view, None) };
        let stencil_view =
            stencil_view.unwrap_or_else(|error| crate::scheduler::fatal("No view of the stencil buffer", error));
        let layouts = [&compute, &to_buffer, &depth_blit, &one_texture, &three_textures].map(DescriptorHeap::layout);
        Self {
            pipelines: Pipelines::new(gfx, layouts),
            linear: pipelines::sampler(device, vk::Filter::LINEAR, "BlitHelper: linear_sampler"),
            nearest: pipelines::sampler(device, vk::Filter::NEAREST, "BlitHelper: nearest_sampler"),
            compute,
            to_buffer,
            depth_blit,
            one_texture,
            three_textures,
            stencil,
            stencil_view,
        }
    }

    /// Scales an upload with one of the texture filters, from the base to the scaled image. It takes the scale to be the
    /// same in both directions.
    ///
    /// `true` without having done anything for the smaller levels: only the first one is filtered.
    pub fn filter(&mut self, gfx: &mut Gfx, surface: &mut Surface, filter: TextureFilter, blit: &TextureBlit) -> bool {
        let fragment = match filter {
            TextureFilter::NoFilter => return false,
            TextureFilter::Anime4K => Fragment::Refine,
            TextureFilter::Bicubic => Fragment::Bicubic,
            TextureFilter::ScaleForce => Fragment::ScaleForce,
            TextureFilter::Xbrz => Fragment::Xbrz,
            TextureFilter::Mmpx => Fragment::Mmpx,
        };
        if surface.base().params.samples > 1 {
            return false;
        }
        if blit.src_level != 0 {
            return true;
        }
        let view = surface.view(&gfx.device, View::Sample, Slot::Base);
        let target = self.target(gfx, surface);
        let from = Source { picture: Picture::of(surface, Slot::Base), view, stencil: None };
        let base = surface.base();
        let scale = base.params.scale.scale.factor();
        self.draw_filtered(gfx, fragment, base.params.format, from, base.extent(false), &target, blit, scale);
        true
    }
    #[allow(clippy::too_many_arguments)]
    fn draw_filtered(
        &mut self,
        gfx: &mut Gfx,
        fragment: Fragment,
        format: PixelFormat,
        from: Source,
        size: (u32, u32),
        target: &Target,
        blit: &TextureBlit,
        scale: f32,
    ) {
        let pipeline = self.pipelines.graphics(gfx, fragment, format);
        let [x, y, left, bottom] = part_of(&blit.src_rect, size);
        // The one for Anime4K has a second input, which gets the texture as well.
        let (heap, count) = match fragment {
            Fragment::Refine => (&mut self.three_textures, 3),
            _ => (&mut self.one_texture, 1),
        };
        let sampler = self.linear;
        draw(
            gfx,
            target,
            &from,
            pipeline,
            heap,
            area_of(&blit.dst_rect),
            [x, y, left, bottom, scale],
            |updates, set| {
                for binding in 0..count {
                    updates.image(set, binding, 0, from.view, sampler);
                }
            },
        );
    }

    /// For depth with stencil, where the device has no blit for it.
    pub fn blit_depth_stencil(
        &mut self,
        gfx: &mut Gfx,
        from: &mut Surface,
        to: &mut Surface,
        blit: &TextureBlit,
    ) -> bool {
        if !gfx.device.features.shader_stencil_export || to.base().params.samples > 1 {
            log::error!(target: "Render.Vulkan", "Unable to emulate depth stencil images");
            return false;
        }
        let from_size = from.base().extent(true);
        let from = self.depth_source(gfx, from, Slot::Current);
        let target = self.target(gfx, to);
        self.draw_depth(gfx, from, from_size, &target, blit);
        true
    }
    fn draw_depth(&mut self, gfx: &mut Gfx, from: Source, size: (u32, u32), target: &Target, blit: &TextureBlit) {
        let stencil = from.stencil.expect("a source with stencil");
        let fragment = match stencil {
            Stencil::Bytes(_) => Fragment::DepthBlitBytes,
            Stencil::Sampled(_) => Fragment::DepthBlit,
        };
        let pipeline = self.pipelines.graphics(gfx, fragment, PixelFormat::D24S8);
        let [x, y, left, bottom] = part_of(&blit.src_rect, size).map(f32::to_bits);
        let [first, row] = stencil.at().map(|value| value as u32);
        let (sampler, bytes) = (self.nearest, self.stencil_view);
        let constants = [x, y, left, bottom, first, row];
        let area = area_of(&blit.dst_rect);
        draw(gfx, target, &from, pipeline, &mut self.depth_blit, area, constants, |updates, set| {
            let layout = from.picture.layout_to_sample();
            updates.image_in(layout, set, 0, 0, from.view, sampler);
            match stencil {
                Stencil::Bytes(_) => updates.texel_buffer(set, 2, bytes),
                Stencil::Sampled(view) => updates.image_in(layout, set, 1, 0, view, sampler),
            }
        });
    }

    /// The bytes of a surface as those of another format. The target keeps what it holds elsewhere.
    ///
    /// Two that are written as storage images need a target that can be: from D24S8 and from D16. The first also takes
    /// images with several samples if both have them, and resolves the target. Its
    /// multisampled image must be one for storage too.
    pub fn convert(
        &mut self,
        gfx: &mut Gfx,
        conversion: Conversion,
        from: &mut Surface,
        to: &mut Surface,
        copy: &TextureCopy,
    ) -> bool {
        let several = [&*from, &*to].map(|surface| surface.base().params.samples > 1);
        let fragment = match conversion {
            Conversion::D24S8ToRgba8 => {
                let all_samples = several == [true; 2];
                if all_samples && !gfx.device.features.multisample {
                    log::error!(
                        target: "Render.Vulkan",
                        "Multisampled DS24S8->RGBA8 conversion is not supported on this device"
                    );
                    return false;
                }
                let slot = if all_samples { Slot::MultiSampled } else { Slot::Current };
                let from = self.depth_source(gfx, from, slot);
                let stored = self.stored(gfx, to, slot);
                self.depth_to_colour(gfx, all_samples, from, stored, copy);
                if all_samples {
                    self.resolve(gfx, to);
                }
                return true;
            }
            _ if several != [false; 2] => return false,
            Conversion::D16ToRg8 => {
                let from = self.source(gfx, from);
                let stored = self.stored(gfx, to, Slot::Current);
                self.compute(gfx, Compute::D16ToRg8, from, stored, copy.extent, compute_info(copy, [0; 2]));
                return true;
            }
            Conversion::Rg8ToD16 => Fragment::Rg8ToD16,
            Conversion::Rgba8ToD24S8 if !gfx.device.features.shader_stencil_export => return false,
            Conversion::Rgba8ToD24S8 => Fragment::Rgba8ToD24S8,
            Conversion::Rgba4ToRgb5A1 => Fragment::Rgba4ToRgb5A1,
        };
        if (copy.src_level, copy.dst_level) != (0, 0) || copy.extent.0 == 0 || copy.extent.1 == 0 {
            return false;
        }
        let from = self.source(gfx, from);
        let target = self.target(gfx, to);
        self.draw_converted(gfx, fragment, from, &target, copy);
        true
    }
    fn depth_to_colour(&mut self, gfx: &mut Gfx, all_samples: bool, from: Source, to: Stored, copy: &TextureCopy) {
        let stencil = from.stencil.expect("a source with stencil");
        let compute = match stencil {
            _ if all_samples => Compute::D24S8ToRgba8AllSamples,
            Stencil::Bytes(_) => Compute::D24S8ToRgba8Bytes,
            Stencil::Sampled(_) => Compute::D24S8ToRgba8,
        };
        self.compute(gfx, compute, from, to, copy.extent, compute_info(copy, stencil.at()));
    }
    fn draw_converted(&mut self, gfx: &mut Gfx, fragment: Fragment, from: Source, target: &Target, copy: &TextureCopy) {
        let format = match fragment {
            Fragment::Rg8ToD16 => PixelFormat::D16,
            Fragment::Rgba8ToD24S8 => PixelFormat::D24S8,
            _ => PixelFormat::Rgb5A1,
        };
        let pipeline = self.pipelines.graphics(gfx, fragment, format);
        let (x, y) = copy.src_offset;
        let (width, height) = copy.extent;
        // In texels: these shaders fetch them.
        let constants = [width as f32, height as f32, x as f32, y as f32, 1.0];
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: copy.dst_offset.0 as i32, y: copy.dst_offset.1 as i32 },
            extent: vk::Extent2D { width, height },
        };
        let sampler = self.nearest;
        draw(gfx, target, &from, pipeline, &mut self.one_texture, area, constants, |updates, set| {
            updates.image(set, 0, 0, from.view, sampler);
        });
    }

    /// Fills part of a surface from another one that holds the same bytes of the console with another layout. The target
    /// is RGBA8 and can be a storage image.
    pub fn relayout(
        &mut self,
        gfx: &mut Gfx,
        from: &mut Surface,
        to: &mut Surface,
        relayout: &TextureRelayout,
    ) -> bool {
        let source = match from.base().params.kind {
            SurfaceType::DepthStencil => self.depth_source(gfx, from, Slot::Current),
            _ => self.source(gfx, from),
        };
        let stored = self.stored(gfx, to, Slot::Current);
        let (from, to) = (&from.base().params, &to.base().params);
        let compute = match source.stencil {
            Some(Stencil::Bytes(_)) => Compute::RelayoutDepthBytes,
            Some(Stencil::Sampled(_)) => Compute::RelayoutDepth,
            None if from.format == PixelFormat::Rgb8 => Compute::RelayoutRgb,
            None => Compute::RelayoutColour,
        };
        let [first, row] = source.stencil.map_or([0; 2], Stencil::at);
        let rect = &relayout.dst_rect;
        let extent = (rect.width(), rect.height());
        // `RelayoutInfo` of the shader.
        let info = [
            rect.left as i32,
            rect.bottom as i32,
            extent.0 as i32,
            extent.1 as i32,
            to.scale.eighths_x() as i32,
            from.scale.eighths_x() as i32,
            from.scale.eighths_y() as i32,
            to.width as i32,
            to.height as i32,
            to.is_tiled as i32,
            from.width as i32,
            from.height as i32,
            from.is_tiled as i32,
            relayout.pixel_delta,
            relayout.first_pixel as i32,
            relayout.end_pixel as i32,
            first,
            row,
        ];
        self.compute(gfx, compute, source, stored, extent, info);
        true
    }

    /// Depth and stencil at the console's scale, as D24S8 lies in guest memory but in rows, into a storage buffer.
    pub fn depth_to_buffer(
        &mut self,
        gfx: &mut Gfx,
        from: &mut Surface,
        to: vk::Buffer,
        copy: &BufferTextureCopy,
    ) -> bool {
        let size = from.base().extent(false);
        let from = self.depth_source(gfx, from, Slot::Current);
        self.depth_into(gfx, from, size, to, copy);
        true
    }
    fn depth_into(&mut self, gfx: &mut Gfx, from: Source, size: (u32, u32), to: vk::Buffer, copy: &BufferTextureCopy) {
        let stencil = from.stencil.expect("a source with stencil");
        let compute = match stencil {
            Stencil::Bytes(_) => Compute::DepthToBufferBytes,
            Stencil::Sampled(_) => Compute::DepthToBuffer,
        };
        let (pipeline, layout) = self.pipelines.compute(compute);
        let from_layout = from.picture.layout_to_sample();
        let (start, bytes) = (u64::from(copy.buffer_offset), u64::from(copy.buffer_size));
        let set = self.to_buffer.commit();
        gfx.updates.image_in(from_layout, set, 0, 0, from.view, self.nearest);
        match stencil {
            Stencil::Bytes(_) => gfx.updates.texel_buffer(set, 3, self.stencil_view),
            Stencil::Sampled(view) => gfx.updates.image_in(from_layout, set, 1, 0, view, self.nearest),
        }
        gfx.updates.buffer(set, 2, to, start..start + bytes, vk::DescriptorType::STORAGE_BUFFER);

        let [first, row] = stencil.at();
        let rect = &copy.rect;
        let info = [rect.left as i32, rect.bottom as i32, 0, 0, size.0 as i32, size.1 as i32, first, row];
        let groups = (rect.width() / 8, rect.height() / 8);
        let written = vk::BufferMemoryBarrier::default()
            .src_access_mask(Access::SHADER_WRITE)
            .dst_access_mask(Access::HOST_READ | Access::TRANSFER_READ)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .buffer(to)
            .offset(start)
            .size(bytes);
        let images = Use {
            images: [(from.picture, Access::SHADER_READ, from_layout); 2],
            count: 1,
            stages: Stages::COMPUTE_SHADER,
        };
        dispatch(gfx, pipeline, layout, set, images, groups, info);
        gfx.scheduler.record(move |device, commands| {
            let (from, to) = (Stages::COMPUTE_SHADER, Stages::HOST | Stages::TRANSFER);
            // SAFETY: the buffer lives until the GPU is done.
            unsafe { device.cmd_pipeline_barrier(commands, from, to, Default::default(), &[], &[written], &[]) };
        });
    }

    /// Multisampled to scaled image. Does nothing for depth, which its passes resolve themselves.
    ///
    /// Nothing is left to resolve then, and the surface knows.
    pub fn resolve(&mut self, gfx: &mut Gfx, surface: &mut Surface) {
        surface.clear_msaa_dirty();
        if surface.aspect() != vk::ImageAspectFlags::COLOR {
            return;
        }
        gfx.end_pass();
        let params = &surface.base().params;
        let size = (params.scaled_width(), params.scaled_height());
        resolve(gfx, Picture::of(surface, Slot::MultiSampled), Picture::of(surface, Slot::Current), size);
    }

    // What the passes need of a surface. Whatever these do to it (a blit that waited, images of another kind) is recorded
    // before the pass, and its images are asked for last.

    fn source(&mut self, gfx: &mut Gfx, surface: &mut Surface) -> Source {
        gfx.end_pass();
        let view = surface.view(&gfx.device, View::Sample, Slot::Current);
        Source { picture: Picture::of(surface, Slot::Current), view, stencil: None }
    }
    /// The stencil is read from a copy where that is possible, as an image whose stencil is sampled is not compressed on
    /// every GPU. The view of the stencil is asked for only without one, and first: the surface may get other images then.
    fn depth_source(&mut self, gfx: &mut Gfx, surface: &mut Surface, slot: Slot) -> Source {
        gfx.end_pass();
        let one_sample = surface.base().params.samples == 1;
        let extent = surface.base().extent(true);
        let copied = match one_sample {
            true => self.copy_stencil(gfx, Picture::of(surface, slot), extent),
            false => None,
        };
        let stencil = match copied {
            Some(at) => Stencil::Bytes(at),
            None => Stencil::Sampled(surface.view(&gfx.device, View::Stencil, slot)),
        };
        let view = surface.view(&gfx.device, View::Depth, slot);
        Source { picture: Picture::of(surface, slot), view, stencil: Some(stencil) }
    }
    fn stored(&mut self, gfx: &mut Gfx, surface: &mut Surface, slot: Slot) -> Stored {
        let view = surface.view(&gfx.device, View::Sample, slot);
        Stored { picture: Picture::of(surface, slot), view }
    }
    fn target(&mut self, gfx: &mut Gfx, surface: &mut Surface) -> Target {
        let framebuffer = surface.framebuffer(gfx);
        let params = &surface.base().params;
        let size = (params.scaled_width(), params.scaled_height());
        target(gfx, Picture::of(surface, Slot::Current), framebuffer, params.format, size)
    }

    /// Copies the stencil of an image into the stencil buffer, a byte a texel, for a shader to read it there instead of
    /// sampling it: an image whose stencil is sampled is not compressed on GPUs that sample it from depth and stencil as
    /// one (the Adreno 610). `None` if it does not fit.
    fn copy_stencil(&mut self, gfx: &mut Gfx, from: Picture, (width, height): (u32, u32)) -> Option<StencilAt> {
        let size = u64::from(width) * u64::from(height);
        // Half the buffer at most, so that one copy never waits for the one before it.
        if size == 0 || size > self.stencil.size() / 2 {
            return None;
        }
        gfx.end_pass();
        // The copy of an image with depth and stencil begins at a multiple of four bytes.
        let (offset, _) = self.stencil.map(gfx, size as u32, 4);
        self.stencil.commit(&gfx.scheduler, size as u32);
        let buffer = self.stencil.handle();
        gfx.scheduler.record(move |device, commands| {
            let general = Layout::GENERAL;
            let before = from.barrier((from.access, general), (Access::TRANSFER_READ, general));
            // Writes after the copy wait for it.
            let after = from.barrier((Access::empty(), general), (from.access, general));
            let copy = vk::BufferImageCopy::default()
                .buffer_offset(offset.into())
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::STENCIL,
                    layer_count: 1,
                    ..Default::default()
                })
                .image_extent(vk::Extent3D { width, height, depth: 1 });
            let copied = vk::BufferMemoryBarrier::default()
                .src_access_mask(Access::TRANSFER_WRITE)
                .dst_access_mask(Access::SHADER_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .buffer(buffer)
                .offset(offset.into())
                .size(size);
            let readers = from.stages | Stages::COMPUTE_SHADER | Stages::FRAGMENT_SHADER;
            let none = vk::DependencyFlags::empty();
            // SAFETY: image and buffer live until the GPU is done, and no pass is open.
            unsafe {
                device.cmd_pipeline_barrier(commands, from.stages, Stages::TRANSFER, none, &[], &[], &[before]);
                device.cmd_copy_image_to_buffer(commands, from.image, general, buffer, &[copy]);
                device.cmd_pipeline_barrier(commands, Stages::TRANSFER, readers, none, &[], &[copied], &[after]);
            }
        });
        Some([offset as i32, width as i32])
    }

    /// A pass over `extent` texels of the target.
    fn compute<const N: usize>(
        &mut self,
        gfx: &mut Gfx,
        compute: Compute,
        from: Source,
        to: Stored,
        extent: (u32, u32),
        info: [i32; N],
    ) {
        let (pipeline, layout) = self.pipelines.compute(compute);
        let from_layout = from.picture.layout_to_sample();
        let set = self.compute.commit();
        let updates = &mut gfx.updates;
        let no_sampler = vk::Sampler::null();
        updates.image_in(from_layout, set, 0, 0, from.view, no_sampler);
        match from.stencil {
            Some(Stencil::Bytes(_)) => updates.texel_buffer(set, 3, self.stencil_view),
            Some(Stencil::Sampled(view)) => updates.image_in(from_layout, set, 1, 0, view, no_sampler),
            None => {}
        }
        updates.storage_image(set, 2, to.view);
        let images = Use {
            images: [
                (from.picture, Access::SHADER_READ, from_layout),
                (to.picture, Access::SHADER_WRITE, Layout::GENERAL),
            ],
            count: 2,
            stages: Stages::COMPUTE_SHADER,
        };
        // The host's pixels of a tile are not a multiple of eight at every scale.
        dispatch(gfx, pipeline, layout, set, images, (extent.0.div_ceil(8), extent.1.div_ceil(8)), info);
    }
}
impl Drop for BlitHelper {
    fn drop(&mut self) {
        let raw = self.pipelines.raw();
        // SAFETY: the owner has waited for the GPU. The buffer goes after this.
        unsafe {
            raw.destroy_sampler(self.linear, None);
            raw.destroy_sampler(self.nearest, None);
            raw.destroy_buffer_view(self.stencil_view, None);
        }
    }
}

/// `ComputeInfo` of the shaders: offsets in source and target, size, stencil.
fn compute_info(copy: &TextureCopy, [first, row]: StencilAt) -> [i32; 8] {
    let [(from_x, from_y), (to_x, to_y), (width, height)] = [copy.src_offset, copy.dst_offset, copy.extent];
    [from_x as i32, from_y as i32, to_x as i32, to_y as i32, width as i32, height as i32, first, row]
}
/// Size and place of a rectangle as parts of an image, as the vertex shader takes them.
fn part_of(rect: &Rect<u32>, (width, height): (u32, u32)) -> [f32; 4] {
    let (width, height) = (width as f32, height as f32);
    [rect.width() as f32 / width, rect.height() as f32 / height, rect.left as f32 / width, rect.bottom as f32 / height]
}
fn area_of(rect: &Rect<u32>) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D { x: rect.left.min(rect.right) as i32, y: rect.bottom.min(rect.top) as i32 },
        extent: vk::Extent2D { width: rect.width(), height: rect.height() },
    }
}

fn target(
    gfx: &Gfx,
    picture: Picture,
    framebuffer: vk::Framebuffer,
    format: PixelFormat,
    (width, height): (u32, u32),
) -> Target {
    let begin = PassBegin {
        framebuffer,
        pass: gfx.passes.get(&pass_of(format)),
        area: vk::Rect2D { offset: Default::default(), extent: vk::Extent2D { width, height } },
        clears: Default::default(),
        clear_count: 0,
    };
    Target { picture, begin }
}
/// The pass that draws to one image, which keeps the rest of it.
fn pass_of(format: PixelFormat) -> PassKey {
    match format.surface_type() {
        SurfaceType::Depth | SurfaceType::DepthStencil => PassKey::new(PixelFormat::Invalid, format, 1),
        _ => PassKey::new(format, PixelFormat::Invalid, 1),
    }
}

fn dispatch<const N: usize>(
    gfx: &mut Gfx,
    pipeline: vk::Pipeline,
    layout: vk::PipelineLayout,
    set: vk::DescriptorSet,
    images: Use,
    groups: (u32, u32),
    info: [i32; N],
) {
    gfx.scheduler.record(move |device, commands| {
        let point = vk::PipelineBindPoint::COMPUTE;
        images.record(device, commands, true);
        // SAFETY: no pass is open, and all of it lives until the GPU is done. The constants are those of the layout.
        unsafe {
            device.cmd_bind_descriptor_sets(commands, point, layout, 0, &[set], &[]);
            device.cmd_bind_pipeline(commands, point, pipeline);
            let stage = vk::ShaderStageFlags::COMPUTE;
            device.cmd_push_constants(commands, layout, stage, 0, bytemuck::cast_slice(&info));
            device.cmd_dispatch(commands, groups.0, groups.1, 1);
        }
        images.record(device, commands, false);
    });
}

/// A pass that draws a triangle over `area` of the target.
#[allow(clippy::too_many_arguments)]
fn draw<T: Pod + Send, const N: usize>(
    gfx: &mut Gfx,
    target: &Target,
    from: &Source,
    (pipeline, layout): (vk::Pipeline, vk::PipelineLayout),
    heap: &mut DescriptorHeap,
    area: vk::Rect2D,
    constants: [T; N],
    bind: impl FnOnce(&mut DescriptorUpdates, vk::DescriptorSet),
) {
    let (written, stages) = match target.picture.aspect.contains(vk::ImageAspectFlags::DEPTH) {
        true => (
            Access::DEPTH_STENCIL_ATTACHMENT_READ | Access::DEPTH_STENCIL_ATTACHMENT_WRITE,
            Stages::EARLY_FRAGMENT_TESTS | Stages::LATE_FRAGMENT_TESTS,
        ),
        false => (Access::COLOR_ATTACHMENT_READ | Access::COLOR_ATTACHMENT_WRITE, Stages::COLOR_ATTACHMENT_OUTPUT),
    };
    let images = Use {
        images: [
            (from.picture, Access::SHADER_READ, from.picture.layout_to_sample()),
            (target.picture, written, Layout::GENERAL),
        ],
        count: 2,
        stages: stages | Stages::FRAGMENT_SHADER,
    };
    gfx.end_pass();
    gfx.scheduler.record(move |device, commands| images.record(device, commands, true));
    gfx.begin_raw_pass(&target.begin);
    let set = heap.commit();
    bind(&mut gfx.updates, set);
    gfx.scheduler.record(move |device, commands| {
        let vk::Rect2D { offset, extent } = area;
        let viewport = vk::Viewport {
            x: offset.x as f32,
            y: offset.y as f32,
            width: extent.width as f32,
            height: extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let point = vk::PipelineBindPoint::GRAPHICS;
        // SAFETY: in the pass that was begun above. All of it lives until the GPU is done, and the constants are those of
        // the layout.
        unsafe {
            device.cmd_bind_pipeline(commands, point, pipeline);
            device.cmd_bind_descriptor_sets(commands, point, layout, 0, &[set], &[]);
            device.cmd_push_constants(
                commands,
                layout,
                pipelines::GRAPHICS_STAGES,
                0,
                bytemuck::cast_slice(&constants),
            );
            device.cmd_set_viewport(commands, 0, &[viewport]);
            device.cmd_set_scissor(commands, 0, &[area]);
            device.cmd_draw(commands, 3, 1, 0, 0);
        }
    });
    gfx.end_pass();
    gfx.scheduler.record(move |device, commands| images.record(device, commands, false));
    gfx.scheduler.mark_dirty(Bound::Pipeline);
    gfx.scheduler.mark_dirty(Bound::DescriptorSets);
}

fn resolve(gfx: &mut Gfx, from: Picture, to: Picture, (width, height): (u32, u32)) {
    let images = Use {
        images: [
            (from, Access::TRANSFER_READ, Layout::TRANSFER_SRC_OPTIMAL),
            (to, Access::TRANSFER_WRITE, Layout::TRANSFER_DST_OPTIMAL),
        ],
        count: 2,
        stages: Stages::TRANSFER,
    };
    gfx.scheduler.record(move |device, commands| {
        let layers = vk::ImageSubresourceLayers { aspect_mask: from.aspect, layer_count: 1, ..Default::default() };
        let area = vk::ImageResolve::default().src_subresource(layers).dst_subresource(layers).extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        });
        images.record(device, commands, true);
        // SAFETY: the images live until the GPU is done, and no pass is open.
        unsafe {
            device.cmd_resolve_image(
                commands,
                from.image,
                Layout::TRANSFER_SRC_OPTIMAL,
                to.image,
                Layout::TRANSFER_DST_OPTIMAL,
                &[area],
            );
        }
        images.record(device, commands, false);
    });
}
