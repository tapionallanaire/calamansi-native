// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! Where the vertices and indices of a draw are, and how much of its target it can reach.

use super::VulkanRasterizer;
use crate::pipelines::{VertexAttribute, VertexBinding, VertexLayout};
use ash::vk;
use bytemuck::Zeroable;
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_mem::{GpuUse, GuestSlice};
use cal3ds_pica::accelerated::{HardwareVertex, VertexArrayInfo, index_range};
use cal3ds_pica::draw_facts;
use cal3ds_pica::regs::{AttributeLoader, IndexFormat, PipelineRegs, VertexAttributeFormat};
use cal3ds_pica::{PicaState, frame_state};

/// A vertex as shaded on the CPU, one buffer of them.
pub(super) fn software_layout() -> VertexLayout {
    let mut layout = VertexLayout { binding_count: 1, attribute_count: 8, ..Zeroable::zeroed() };
    layout.bindings[0] = binding(0, false, size_of::<HardwareVertex>() as u32);
    let mut offset = 0;
    for (location, size) in HardwareVertex::ATTRIBUTE_SIZES.into_iter().enumerate() {
        layout.attributes[location] = attribute(0, location, VertexAttributeFormat::FLOAT, size, offset);
        offset += size * 4;
    }
    layout
}
fn binding(number: u32, fixed: bool, byte_count: u32) -> u16 {
    let mut binding = VertexBinding::default();
    binding.set_binding(number as u16);
    binding.set_fixed(fixed.into());
    binding.set_byte_count(byte_count as u16);
    binding.0
}
fn attribute(binding: u32, location: usize, kind: VertexAttributeFormat, size: u32, offset: u32) -> u32 {
    let mut attribute = VertexAttribute::default();
    attribute.set_binding(binding);
    attribute.set_location(location as u32);
    attribute.set_kind(kind.0);
    attribute.set_size(size);
    attribute.set_offset(offset);
    attribute.0
}

/// What [`VulkanRasterizer::set_up_vertices`] uploads at the most. Unlike `VertexArrayInfo::input_size` it does not wrap
/// around, so a count of vertices that makes no sense is seen to be too much.
pub(super) fn upload_size(regs: &PipelineRegs, info: &VertexArrayInfo, stride_alignment: u32) -> u64 {
    let count = u64::from(info.max.wrapping_sub(info.min).wrapping_add(1));
    let loaders = regs.vertex_attributes().attribute_loaders();
    let strides = loaders.iter().filter(|loader| loader.component_count() != 0).map(AttributeLoader::byte_count);
    strides.map(|stride| (u64::from(stride.next_multiple_of(stride_alignment)) * count).next_multiple_of(4)).sum()
}

impl VulkanRasterizer {
    /// Where the range is in the buffer that guest memory is, if this draw may read it there: not a copy that came with the
    /// command, for a page the game keeps writing, and only what the game leaves alone, as the GPU reads it later than now.
    fn in_place(&mut self, addr: PAddr, data: &GuestSlice<'_>, alignment: u32) -> Option<u32> {
        let len = data.len() as u32;
        if self.memory.phys(addr, len)?.as_ptr() != data.as_ptr() {
            return None;
        }
        let offset = self.guest.as_ref()?.offset(addr, len).filter(|offset| offset.is_multiple_of(alignment))?;
        let tick = self.runtime.gfx.scheduler.ticks().current();
        let may = self.in_place.lock().may_use_range(addr, len, tick);
        may.then(|| {
            self.in_place_tick = tick;
            self.draw.in_place.push((addr, len, tick));
            offset
        })
    }
    /// The draw is about to be recorded. What came after its vertices were set up (a target or a texture that was read
    /// back, a full buffer) may have submitted: then the GPU reads them in a later tick than was said, and a write would
    /// not have waited for it.
    pub(super) fn renew_in_place(&mut self) {
        let tick = self.runtime.gfx.scheduler.ticks().current();
        for (addr, len, said) in &mut self.draw.in_place {
            if *said != tick {
                self.in_place.lock().may_use_range(*addr, *len, tick);
                (*said, self.in_place_tick) = (tick, tick);
            }
        }
    }
    fn watch_use(&self, addr: PAddr, len: u32, indices: bool, in_place: bool) {
        if let Some(watch) = &self.data_watch {
            let tick = self.runtime.gfx.scheduler.ticks().current();
            watch.lock().note_use(addr, len, indices, in_place, tick);
        }
    }

    /// The layout and the buffers of the draw's vertices.
    ///
    /// The console has 12 attribute loaders, each with an address relative to a common base, a stride and a list of the
    /// attributes that one element has. They are what bindings are to Vulkan: a game keeps its attributes apart or
    /// interleaves them.
    pub(super) fn set_up_vertices(&mut self, pica: &PicaState, info: &VertexArrayInfo) {
        let memory = self.memory.clone();
        let regs = &pica.regs.internal;
        let arrays = regs.pipeline.vertex_attributes();
        let base = arrays.physical_base_address();
        let stride_alignment = self.runtime.gfx.device.features.vertex_stride_alignment.max(1);
        let count = info.max.wrapping_sub(info.min).wrapping_add(1);
        let loaders = arrays.attribute_loaders();
        let is_used = |loader: &&_| AttributeLoader::component_count(loader) != 0 && loader.byte_count() != 0;
        let range = |loader: &AttributeLoader| {
            let start = loader.data_offset().wrapping_add(info.min.wrapping_mul(loader.byte_count()));
            (PAddr(base.0.wrapping_add(start)), loader.byte_count() * count)
        };
        // All of them before any is used: this can submit what was recorded, and with it the tick in which the draw is said
        // to read in place.
        for (addr, len) in loaders.iter().filter(is_used).map(range) {
            self.settle_for_write_back(addr, len);
            self.cache.flush(&mut self.runtime, addr, len);
        }
        let (start, _) = self.stream.map(&mut self.runtime.gfx, info.input_size, 16);
        let mut used = 0;
        let mut layout = VertexLayout { attribute_count: 16, ..Zeroable::zeroed() };
        let mut is_set = [false; 16];
        self.draw.vertex_buffers.clear();
        self.draw.in_place.clear();
        if let Some(watch) = &self.data_watch {
            watch.lock().note_draw();
        }

        for loader in loaders.iter().filter(is_used) {
            let byte_count = loader.byte_count();
            let number = u32::from(layout.binding_count);
            let mut offset = 0u32;
            for component in 0..loader.component_count().min(12) as usize {
                let which = loader.component(component);
                if which >= 12 {
                    // 12 to 15 are 4, 8, 12 and 16 bytes of nothing.
                    offset = offset.next_multiple_of(4) + (which - 11) * 4;
                    continue;
                }
                let which = which as usize;
                offset = offset.next_multiple_of(arrays.element_size(which));
                let register = regs.vs.register_for_attribute(which);
                let (kind, size) = (arrays.format(which), arrays.num_elements(which));
                layout.attributes[register] = attribute(number, register, kind, size, offset);
                is_set[register] = true;
                offset += arrays.stride(which);
            }
            // The pipeline aligns it up where the host has to have that, so that what is stored does not depend on the host.
            layout.bindings[number as usize] = binding(number, false, byte_count);
            layout.binding_count += 1;

            let (addr, len) = range(loader);
            let stride = byte_count.next_multiple_of(stride_alignment);
            let data = memory.gpu_read(addr, len, GpuUse::VertexData);
            if let Some(data) = &data {
                // Not if the device wants another stride than the game's, and not from an address that is no multiple of
                // four, where a copy would not put it either: a device may refuse that for an attribute of that size.
                let in_place = (stride == byte_count).then(|| self.in_place(addr, data, 4)).flatten();
                self.watch_use(addr, len, false, in_place.is_some());
                if let (Some(offset), Some(guest)) = (in_place, &self.guest) {
                    self.draw.vertex_buffers.push((guest.handle(), offset.into()));
                    continue;
                }
            }
            let out = self.stream.data(start + used, stride * count);
            match &data {
                Some(data) if stride == byte_count => {
                    data.copy_to(0, out);
                }
                Some(data) => {
                    for (vertex, out) in out.chunks_exact_mut(stride as usize).enumerate() {
                        data.copy_to(vertex * byte_count as usize, &mut out[..byte_count as usize]);
                    }
                }
                // Memory the game has not mapped: an array set up from stale state.
                None => out.fill(0),
            }
            self.draw.vertex_buffers.push((self.stream.handle(), (start + used).into()));
            used += (stride * count).next_multiple_of(4);
        }
        self.stream.commit(&self.runtime.gfx.scheduler, used);

        self.set_up_fixed_attributes(pica, &mut layout, is_set);
        self.draw.state.vertex = layout;
    }
    /// Attributes without an array, in a last binding that is the same for all vertices. Also those that nobody set, in
    /// case the shader reads them.
    fn set_up_fixed_attributes(&mut self, pica: &PicaState, layout: &mut VertexLayout, mut is_set: [bool; 16]) {
        const VALUE: u32 = size_of::<[f32; 4]>() as u32;
        let regs = &pica.regs.internal;
        let mut values = [[0.0f32; 4]; 17];
        values[0] = [0.0, 0.0, 0.0, 1.0];
        let mut count = 1;
        let number = u32::from(layout.binding_count);
        for which in (0..16).filter(|which| regs.pipeline.vertex_attributes().is_default_attribute(*which)) {
            let register = regs.vs.register_for_attribute(which);
            if !std::mem::replace(&mut is_set[register], true) {
                values[count] = pica.default_attributes[which].map(|value| value.get());
                let offset = count as u32 * VALUE;
                layout.attributes[register] = attribute(number, register, VertexAttributeFormat::FLOAT, 4, offset);
                count += 1;
            }
        }
        for register in (0..16).filter(|register| !is_set[*register]) {
            layout.attributes[register] = attribute(number, register, VertexAttributeFormat::FLOAT, 4, 0);
        }

        let values: &[u8] = bytemuck::cast_slice(&values[..count]);
        let len = values.len() as u32;
        let (offset, _) = self.stream.map(&mut self.runtime.gfx, len, 0);
        self.stream.data(offset, len).copy_from_slice(values);
        self.stream.commit(&self.runtime.gfx.scheduler, len);
        self.draw.vertex_buffers.push((self.stream.handle(), offset.into()));
        layout.bindings[number as usize] = binding(number, true, len);
        layout.binding_count += 1;
    }

    /// The indices as the game has them, where the device can read them.
    pub(super) fn set_up_indices(&mut self, pica: &PicaState) {
        let memory = self.memory.clone();
        let regs = &pica.regs.internal.pipeline;
        let (addr, len) = index_range(regs);
        let is_bytes = regs.index_array().format() == IndexFormat::BYTE;
        let takes_bytes = is_bytes && self.runtime.gfx.device.features.index_type_uint8;
        let kind = if takes_bytes { vk::IndexType::UINT8_EXT } else { vk::IndexType::UINT16 };
        let data = memory.gpu_read(addr, len, GpuUse::IndexData);

        let in_place = match &data {
            Some(data) if !is_bytes || takes_bytes => self.in_place(addr, data, if is_bytes { 1 } else { 2 }),
            _ => None,
        };
        self.watch_use(addr, len, true, in_place.is_some());
        // Read where they are, the indices cannot change without the watch hearing of it: from here on the range that was
        // worked out for this draw holds until it does.
        if let Some(site) = self.sites.current_mut()
            && site.range_since.is_none()
            && in_place.is_some()
        {
            site.range_since = Some(self.in_place.lock().generation());
        }
        if let (Some(offset), Some(guest)) = (in_place, &self.guest) {
            self.draw.index = Some((guest.handle(), offset.into(), kind));
            return;
        }

        let count = regs.num_vertices();
        let widens = is_bytes && !takes_bytes;
        let size = if widens { count * 2 } else { len };
        let (offset, _) = self.stream.map(&mut self.runtime.gfx, size, 2);
        let out = self.stream.data(offset, size);
        match &data {
            Some(data) if widens => {
                for (at, out) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    *out = u16::from(data.read::<u8>(at).unwrap_or(0)).to_ne_bytes();
                }
            }
            Some(data) => {
                data.copy_to(0, out);
            }
            None => out.fill(0),
        }
        self.stream.commit(&self.runtime.gfx.scheduler, size);
        self.draw.index = Some((self.stream.handle(), offset.into(), kind));
    }
    /// Indices of the triangles that are not culled. Gives how many there are.
    pub(super) fn set_up_filtered_indices(&mut self, pica: &PicaState, indexed: bool, first: u32, culled: u64) -> u32 {
        let regs = &pica.regs.internal.pipeline;
        let triangles = regs.num_vertices() / 3;
        let is_kept = |triangle: &u32| culled.checked_shr(*triangle).unwrap_or(0) & 1 == 0;
        let corners = (0..triangles).filter(is_kept).flat_map(|triangle| triangle * 3..triangle * 3 + 3);
        let indices: Vec<u16> = if indexed {
            let (addr, len) = index_range(regs);
            let is_bytes = regs.index_array().format() == IndexFormat::BYTE;
            let data = self.memory.gpu_read(addr, len, GpuUse::IndexData);
            let read = |at: u32| {
                let data = data.as_ref()?;
                if is_bytes { data.read::<u8>(at as usize).map(u16::from) } else { data.read(at as usize * 2) }
            };
            corners.map(|at| read(at).unwrap_or(0)).collect()
        } else {
            let base = regs.vertex_offset().wrapping_sub(first);
            corners.map(|at| base.wrapping_add(at) as u16).collect()
        };
        if indices.is_empty() {
            return 0;
        }

        let bytes: &[u8] = bytemuck::cast_slice(&indices);
        let len = bytes.len() as u32;
        let (offset, _) = self.stream.map(&mut self.runtime.gfx, len, 2);
        self.stream.data(offset, len).copy_from_slice(bytes);
        self.stream.commit(&self.runtime.gfx.scheduler, len);
        self.draw.index = Some((self.stream.handle(), offset.into(), vk::IndexType::UINT16));
        let count = indices.len() as u32;
        frame_state::line(|| format!("  vk sub-pixel flat cull: kept {}/{triangles} triangles", count / 3));
        count
    }

    /// The rectangle of its target, in the target's pixels, that the draw about to be made can write to: the box around
    /// its triangles where they are few, with a console pixel to spare, and the rectangle the draw is confined to
    /// otherwise.
    ///
    /// A game that scales an image down step by step inside one target (the levels of a glow, side by side) draws a small
    /// quad at each step that samples what the step before drew. For each of them the target's second image is brought up
    /// to date where the target was written since the last time: with every draw counted as writing all of the rectangle
    /// it is confined to that was the whole screen each time, 25 times a frame in Metal Gear Solid: Snake Eater 3D, more
    /// pixels copied than drawn.
    pub(super) fn written_by(
        &self,
        pica: &mut PicaState,
        accelerated: Option<bool>,
        draw: Rect<u32>,
        viewport: [f32; 4],
        scale: ResolutionScale,
    ) -> Rect<u32> {
        if Experiment::WholeAreaWritten.on() {
            return draw;
        }
        // Left, right, bottom and top in the coordinates of the viewport.
        let bounds = match accelerated {
            Some(indexed) => draw_facts::small_draw_box(&self.memory, pica, indexed, true)
                .map(|bounds| [bounds.left, bounds.right, bounds.bottom, bounds.top]),
            None => bounds_of(&self.batch),
        };
        let written = bounds.map_or(draw, |bounds| pixels_within(bounds, draw, viewport, scale));
        if written.width() < draw.width() || written.height() < draw.height() {
            frame_state::line(|| {
                format!(
                    "  vk draw writes only {}x{} at {},{} of its rectangle",
                    written.width(),
                    written.height(),
                    written.left,
                    written.bottom
                )
            });
        }
        written
    }
}

/// The box around vertices that the CPU shaded, of one draw or of several drawn together, cut to the viewport.
fn bounds_of(vertices: &[HardwareVertex]) -> Option<[f32; 4]> {
    const MOST_VERTICES: usize = 384;
    if vertices.is_empty() || vertices.len() > MOST_VERTICES {
        return None;
    }
    vertices.iter().try_fold([1.0f32, -1.0, 1.0, -1.0], |[left, right, bottom, top], vertex| {
        let [x, y, _, w] = vertex.position;
        let (x, y) = (x / w, y / w);
        let is_known = w > 0.0 && x.is_finite() && y.is_finite();
        let (x, y) = (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0));
        is_known.then(|| [left.min(x), right.max(x), bottom.min(y), top.max(y)])
    })
}
fn pixels_within(
    [left, right, bottom, top]: [f32; 4],
    draw: Rect<u32>,
    [x, y, width, height]: [f32; 4],
    scale: ResolutionScale,
) -> Rect<u32> {
    if !(right >= left && top >= bottom) {
        return draw;
    }
    // The viewport of the host puts -1 at its x and y and 1 at the far side, as the console's does. The host shades the
    // vertices itself and may end up a fraction of a pixel away from where they were found here: a pixel of the console
    // on every side covers that.
    let spare = scale.rounded_up() as i32 + 1;
    let along = |at: f32, start: f32, length: f32| start + (at + 1.0) * 0.5 * length;
    let low = |at, start, length| (along(at, start, length).floor() as i32).saturating_sub(spare);
    let high = |at, start, length| (along(at, start, length).ceil() as i32).saturating_add(spare);
    let within = |at: i32, a: u32, b: u32| at.clamp(a.min(b) as i32, a.max(b) as i32) as u32;
    Rect {
        left: within(low(left, x, width), draw.left, draw.right),
        right: within(high(right, x, width), draw.left, draw.right),
        bottom: within(low(bottom, y, height), draw.bottom, draw.top),
        top: within(high(top, y, height), draw.bottom, draw.top),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(x: f32, y: f32, w: f32) -> HardwareVertex {
        HardwareVertex { position: [x, y, 0.0, w], ..Default::default() }
    }

    #[test]
    fn layout_of_shaded_vertices() {
        let layout = software_layout();
        assert_eq!((layout.binding_count, layout.attribute_count), (1, 8));
        assert_eq!(VertexBinding(layout.bindings[0]).byte_count(), 88);
        let offsets = layout.attributes[..8].iter().map(|raw| VertexAttribute(*raw).offset());
        assert_eq!(offsets.collect::<Vec<_>>(), [0, 16, 32, 40, 48, 56, 60, 76]);
        assert_eq!(std::mem::offset_of!(HardwareVertex, view), 76);
    }

    #[test]
    fn box_around_shaded_vertices() {
        let triangle = [vertex(-1.0, 0.0, 2.0), vertex(0.5, 9.0, 1.0), vertex(0.0, 0.25, 1.0)];
        assert_eq!(bounds_of(&triangle), Some([-0.5, 0.5, 0.0, 1.0]));
        assert_eq!(bounds_of(&[]), None);
        assert_eq!(bounds_of(&[triangle[0], vertex(0.0, 0.0, 0.0)]), None, "behind the eye");
        assert_eq!(bounds_of(&[vertex(f32::NAN, 0.0, 1.0)]), None);
        assert_eq!(bounds_of(&[triangle[1]; 385]), None, "too many");
    }

    #[test]
    fn pixels_a_small_draw_reaches() {
        let draw = Rect { left: 0, top: 240, right: 400, bottom: 0 };
        let viewport = [0.0, 0.0, 400.0, 240.0];
        let part = |bounds, scale| pixels_within(bounds, draw, viewport, scale);
        // -0.5 to 0 is 100 to 200 across, 0 to 0.5 is 120 to 180 up; one pixel of the console and one more around it.
        let of = |left, top, right, bottom| Rect { left, top, right, bottom };
        assert_eq!(part([-0.5, 0.0, 0.0, 0.5], ResolutionScale::ONE), of(98, 182, 202, 118));
        assert_eq!(part([-0.5, 0.0, 0.0, 0.5], ResolutionScale::whole(3)), of(96, 184, 204, 116));
        assert_eq!(part([-1.0, 1.0, -1.0, 1.0], ResolutionScale::ONE), draw);
        assert_eq!(part([1.0, -1.0, 1.0, -1.0], ResolutionScale::ONE), draw, "no vertex in it");
    }
}
