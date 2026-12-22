// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-rasterizer-base`: Rasterizer trait, shared draw-state uniforms, PICA float types, Morton helpers and the frame text dump.
//!
//! `RasterizerAccelerated`: the parts of a hardware rasterizer that do not depend on its API: uniform
//! blocks that follow the registers, a hash of the registers that shape a draw, vertices that the CPU
//! shaded, and which vertices a draw reads.

use crate::core::PicaState;
use crate::regs::{DirtyRegs, IndexFormat, LightColor, PipelineRegs, RegsInternal, Rgba8};
use crate::shader::OutputVertex;
use crate::shader_gen::{FsUniforms, LightSource, VsUniforms};
use crate::wide_screen::WideScales;
use crate::{F16, F20, F24};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;
use cal3ds_common::math::{find_min_max_u8, find_min_max_u16, vector};
use cal3ds_mem::{GuestMemory, GuestSlice, gpu_guard::GpuUse};

#[cfg(test)]
mod float_tests;
#[cfg(test)]
pub(crate) mod tests;

/// Vertices that a draw reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VertexArrayInfo {
    pub min: u32,
    pub max: u32,
    /// Bytes that all arrays take for them.
    pub input_size: u32,
}
impl VertexArrayInfo {
    /// For a draw whose lowest and highest vertex are known. The host wants the bytes from one vertex to the next
    /// in multiples of `stride_alignment`.
    ///
    /// `None` if there is nothing to draw: one vertex, the first, and no arrays.
    pub fn of_range(regs: &PipelineRegs, min: u32, max: u32, stride_alignment: u32) -> Option<Self> {
        // An indexed draw without indices has min > max. It wraps around, as in the C++.
        let vertices = max.wrapping_sub(min).wrapping_add(1);
        let input_size = regs
            .vertex_attributes()
            .attribute_loaders()
            .iter()
            .filter(|loader| loader.component_count() != 0)
            .map(|loader| align_up(align_up(loader.byte_count(), stride_alignment).wrapping_mul(vertices), 4))
            .fold(0, u32::wrapping_add);
        let info = Self { min, max, input_size };
        (info != Self::default()).then_some(info)
    }
}
fn align_up(value: u32, alignment: u32) -> u32 {
    value.wrapping_add(alignment - 1) / alignment * alignment
}

/// [`analyze_vertex_array`] for a host that takes any stride. Memory must be up to date at [`index_range`].
pub fn vertex_array_info(memory: &GuestMemory, regs: &PipelineRegs, indexed: bool) -> Option<VertexArrayInfo> {
    analyze_vertex_array(memory, regs, indexed, 1, |_, _| ())
}
/// The vertices of a draw. `flush` writes back what the rasterizer has newer than memory in the range of the indices.
///
/// `None` if there is nothing to draw. Mario & Luigi: Superstar Saga sets a base address that is not memory.
pub fn analyze_vertex_array(
    memory: &GuestMemory,
    regs: &PipelineRegs,
    indexed: bool,
    stride_alignment: u32,
    flush: impl FnOnce(PAddr, u32),
) -> Option<VertexArrayInfo> {
    let (min, max) = if indexed {
        let (address, size) = index_range(regs);
        let indices = memory.gpu_read(address, size, GpuUse::IndexData)?;
        flush(address, size);
        find_index_range(&indices, regs.index_array().format())
    } else {
        let first = regs.vertex_offset();
        (first, first.wrapping_add(regs.num_vertices()).wrapping_sub(1))
    };
    VertexArrayInfo::of_range(regs, min, max, stride_alignment)
}
/// Lowest and highest index. Copies a piece at a time, because the game may write while this reads.
fn find_index_range(indices: &GuestSlice<'_>, format: IndexFormat) -> (u32, u32) {
    let wide = format != IndexFormat::BYTE;
    let mut piece = [0u16; 256];
    let mut range = if wide { (0xFFFF, 0) } else { (0xFF, 0) };
    for start in (0..indices.len()).step_by(size_of_val(&piece)) {
        let len = (indices.len() - start).min(size_of_val(&piece));
        indices.copy_to(start, &mut bytemuck::bytes_of_mut(&mut piece)[..len]);
        let (min, max) = if wide {
            find_min_max_u16(&piece[..len / 2])
        } else {
            let (min, max) = find_min_max_u8(&bytemuck::bytes_of(&piece)[..len]);
            (min.into(), max.into())
        };
        range = (range.0.min(min.into()), range.1.max(max.into()));
    }
    range
}
/// Address and length of the index data.
pub fn index_range(regs: &PipelineRegs) -> (PAddr, u32) {
    let index = regs.index_array();
    let size = if index.format() == IndexFormat::BYTE { 1 } else { 2 };
    let address = regs.vertex_attributes().physical_base_address().0.wrapping_add(index.offset());
    // More than there is memory stays more: the C++ wraps around and then reads past the end.
    (PAddr(address), regs.num_vertices().saturating_mul(size))
}

/// A vertex that the CPU shaded, as the pipelines read it: tightly packed floats in the order of the locations in
/// [`attribute`](crate::shader_gen::attribute).
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct HardwareVertex {
    pub position: [f32; 4],
    pub colour: [f32; 4],
    pub tex_coord0: [f32; 2],
    pub tex_coord1: [f32; 2],
    pub tex_coord2: [f32; 2],
    pub tex_coord0_w: f32,
    pub normquat: [f32; 4],
    pub view: [f32; 3],
}
impl HardwareVertex {
    /// Floats of each attribute, by location.
    pub const ATTRIBUTE_SIZES: [u32; 8] = [4, 4, 2, 2, 2, 1, 4, 3];

    pub fn new(vertex: &OutputVertex, flip_quaternion: bool) -> Self {
        let quaternion = vertex.quaternion.map(F24::get);
        Self {
            position: vertex.position.map(F24::get),
            colour: vertex.colour.map(F24::get),
            tex_coord0: vertex.tc0.map(F24::get),
            tex_coord1: vertex.tc1.map(F24::get),
            tex_coord2: vertex.tc2.map(F24::get),
            tex_coord0_w: vertex.tc0_w.get(),
            normquat: if flip_quaternion { quaternion.map(|v| -v) } else { quaternion },
            view: vertex.view.map(F24::get),
        }
    }
}
/// Adds triangles, three vertices each, to a batch.
///
/// For any rotation there are two quaternions, Q and -Q. Interpolating between two that are opposite, whose dot
/// product is negative, goes the long way around. Then one of them has to be flipped.
///
/// This compares the second and third vertex with the first, which can still go the long way sometimes:
/// `lerp(lerp(Q1, Q2), Q3)` with a check at each step would not. But the console does exactly this too, so it is
/// the more accurate way.
pub fn add_triangles(batch: &mut Vec<HardwareVertex>, triangles: &[OutputVertex]) {
    let (triangles, rest) = triangles.as_chunks::<3>();
    debug_assert!(rest.is_empty());
    batch.extend(triangles.iter().flat_map(|triangle| {
        let first = triangle[0].quaternion.map(F24::get);
        // The first is never opposite to itself.
        triangle
            .each_ref()
            .map(|vertex| HardwareVertex::new(vertex, vector::dot4(first, vertex.quaternion.map(F24::get)) < 0.0))
    }));
}

/// Registers that do not say how a draw is shaped, first and last. Data only passes through them on its way elsewhere
/// (uniform values, shader code, lookup tables, a fixed attribute), or they say where the command list is, or start a
/// draw. The values of the lights, which reach the shader as uniforms, are left out in [`SHAPING`]. A register that is not certain to be one of these counts as shaping: left out wrongly, it makes a draw use the
/// pipeline of another.
const NOT_SHAPING: [(u32, u32); 15] = [
    (0x000, 0x03F), // Interrupts and the end of a list
    (0x0AF, 0x0B7), // Procedural texture tables
    (0x0E6, 0x0EF), // Fog table
    (0x1C0, 0x1C0), // Global ambient
    (0x1C5, 0x1CF), // Lighting tables
    (0x22E, 0x22F), // The two a draw is started with
    (0x232, 0x235), // Fixed attribute
    (0x238, 0x23D), // Where the command list is
    (0x25F, 0x25F), // Primitive restart
    (0x290, 0x298), // Geometry shader uniforms
    (0x29B, 0x2A3), // Geometry shader code
    (0x2A5, 0x2AD), // Geometry shader operand descriptors
    (0x2C0, 0x2C8), // Vertex shader uniforms
    (0x2CB, 0x2D3), // Vertex shader code
    (0x2D5, 0x2DD), // Vertex shader operand descriptors
];
/// Bit per register that says how a draw is shaped.
const SHAPING: [u64; 12] = {
    const fn leave_out(bits: &mut [u64; 12], first: u32, last: u32) {
        let mut id = first;
        while id <= last {
            bits[id as usize >> 6] &= !(1 << (id & 63));
            id += 1;
        }
    }
    let mut bits = [u64::MAX; 12];
    let mut at = 0;
    while at < NOT_SHAPING.len() {
        leave_out(&mut bits, NOT_SHAPING[at].0, NOT_SHAPING[at].1);
        at += 1;
    }
    let mut light = 0x140;
    while light < 0x1C0 {
        leave_out(&mut bits, light, light + 7); // Colours, position, spot direction
        leave_out(&mut bits, light + 0xA, light + 0xB); // Attenuation
        light += 0x10;
    }
    bits
};
/// What a register with a value puts into the hash. The hash is these of all shaping registers, one exclusive-or'ed
/// with the next, so that a register that changes takes its old one out and puts its new one in, and the order of the
/// writes does not matter.
fn mix_register(id: u32, value: u32) -> u64 {
    let mut x = u64::from(id) << 32 | u64::from(value);
    for factor in [0x9E37_79B9_7F4A_7C15, 0xD6E8_FEB8_6659_FD93] {
        x = x.wrapping_mul(factor);
        x ^= x >> 32;
    }
    x
}
/// See [`UniformSync::shaping_hash`].
struct ShapingHash {
    hash: u64,
    /// The value of each register that is in `hash`.
    values: Box<[u32; RegsInternal::COUNT]>,
}
impl ShapingHash {
    /// Takes over the registers that were written.
    fn fold(&mut self, regs: &RegsInternal, dirty: &DirtyRegs) {
        for (word, (written, shaping)) in dirty.0.iter().zip(SHAPING).enumerate() {
            let mut written = written & shaping;
            while written != 0 {
                let id = word * 64 + written.trailing_zeros() as usize;
                written &= written - 1;
                let value = regs.words()[id];
                let old = std::mem::replace(&mut self.values[id], value);
                if value != old {
                    self.hash ^= mix_register(id as u32, old) ^ mix_register(id as u32, value);
                }
            }
        }
    }
}

pub struct UniformSync {
    pub fs: FsUniforms,
    pub vs: VsUniforms,
    pub fs_dirty: bool,
    pub vs_dirty: bool,
    shaping: ShapingHash,
}
impl Default for UniformSync {
    fn default() -> Self {
        Self::new()
    }
}
impl UniformSync {
    pub fn new() -> Self {
        Self {
            fs: FsUniforms::zeroed(),
            vs: VsUniforms {
                free_camera: std::array::from_fn(|row| std::array::from_fn(|column| (row == column) as u8 as f32)),
                free_camera_skip_2d: 1,
                wide: [1.0, 1.0, 1.0, 0.0],
                ..Zeroable::zeroed()
            },
            fs_dirty: true,
            vs_dirty: true,
            shaping: ShapingHash { hash: 0, values: Box::new([0; RegsInternal::COUNT]) },
        }
    }
    /// Takes over the registers in `pica.dirty` and clears those bits. `scale` is the resolution scale.
    pub fn sync(&mut self, pica: &mut PicaState, scale: u32) {
        self.sync_registers(&pica.regs.internal, &mut pica.dirty, &pica.wide, scale);
    }
    /// A hash of all the registers that shape a draw, as they are now. Two draws with the same hash are set up the same
    /// way. They can still differ in what data only passes through registers for: uniform values, shader code, tables,
    /// the values of the lights.
    ///
    /// The decoder notes every register it writes, and this takes over those written since it was last asked. So it
    /// costs what was written, not the 768 registers.
    pub fn shaping_hash(&mut self, pica: &PicaState) -> u64 {
        self.shaping.fold(&pica.regs.internal, &pica.dirty);
        self.shaping.hash
    }
    pub fn set_free_camera(&mut self, matrix: &[f32; 16], skip_2d: bool) {
        self.vs.free_camera = bytemuck::cast(*matrix);
        self.vs.free_camera_skip_2d = skip_2d.into();
        self.vs_dirty = true;
    }

    fn sync_registers(&mut self, regs: &RegsInternal, dirty: &mut DirtyRegs, wide: &WideScales, scale: u32) {
        let (fs, vs) = (&mut self.fs, &mut self.vs);
        // No shader reads it, but it is in the block.
        if fs.framebuffer_scale != scale as i32 {
            fs.framebuffer_scale = scale as i32;
            self.fs_dirty = true;
        }

        // How this draw is scaled for a top screen shown at another shape than the console's. The rasterizer sets the
        // last one, for draws that snap.
        let scales = [wide.x, wide.y, wide.flat, if wide.snap_flat { vs.wide[3] } else { 0.0 }];
        if scales.map(f32::to_bits) != vs.wide.map(f32::to_bits) {
            vs.wide = scales;
            self.vs_dirty = true;
        }

        // The register with the flip bit also has the size of the framebuffer, which does not matter here. So it is
        // compared instead of looked up among the written ones.
        let flipped = regs.framebuffer.framebuffer().is_flipped().into();
        self.vs_dirty |= std::mem::replace(&mut vs.flip_viewport, flipped) != flipped;

        if dirty.clipping() {
            vs.enable_clip1 = regs.rasterizer.clip_enable().into();
            vs.clip_coef = regs.rasterizer.clip_coefficients().map(F24::get);
            self.vs_dirty = true;
        }
        if dirty.depth() {
            fs.depth_scale = F24::from_raw(regs.rasterizer.viewport_depth_range()).get();
            fs.depth_offset = F24::from_raw(regs.rasterizer.viewport_depth_near_plane()).get();
            self.fs_dirty = true;
            // The geometry shader of a draw with W-buffering works the depth out per vertex.
            if (vs.depth_scale, vs.depth_offset) != (fs.depth_scale, fs.depth_offset) {
                (vs.depth_scale, vs.depth_offset) = (fs.depth_scale, fs.depth_offset);
                self.vs_dirty = true;
            }
        }
        if dirty.blend() {
            let merger = regs.framebuffer.output_merger();
            fs.alphatest_ref = merger.alpha_test().reference() as i32;
            fs.blend_color = colour(*merger.blend_const());
            self.fs_dirty = true;
        }
        if dirty.tex_units() {
            for (unit, texture) in regs.texturing.textures().iter().enumerate() {
                fs.lod_bias[unit] = texture.config.lod().bias() as f32 / 256.0;
                fs.border_color[unit] = colour(*texture.config.border_color());
            }
            self.fs_dirty = true;
        }
        if dirty.tex_env() {
            fs.const_color = regs.texturing.tev_stages().map(|stage| combiner_colour(Rgba8([stage.const_color()])));
            fs.combiner_buffer_color = combiner_colour(*regs.texturing.tev_combiner_buffer_color());
            self.fs_dirty = true;
        }
        if dirty.lighting_ambient() {
            fs.global_ambient = light_colour(regs.lighting.global_ambient());
            self.fs_dirty = true;
        }
        for (number, light) in regs.lighting.light().iter().enumerate() {
            if !dirty.light(number as u32) {
                continue;
            }
            let mut position = [light.x(), light.y(), light.z()].map(|raw| F16::from_raw(raw).get());
            let mut length = 0.0;
            if light.config().directional() {
                // The same for every fragment: the shaders take the direction and the distance as they are.
                length = vector::length(position);
                if length > 0.0 {
                    position = position.map(|v| v / length);
                }
            }
            let [x, y, z] = position;
            fs.lights[number] = LightSource {
                specular0: light_colour(light.specular_0()),
                specular1: light_colour(light.specular_1()),
                diffuse: light_colour(light.diffuse()),
                ambient: light_colour(light.ambient()),
                position: [x, y, z, length],
                spot_direction: [light.spot_x(), light.spot_y(), light.spot_z()].map(|v| v as f32 / 2047.0),
                distance_bias: F20::from_raw(light.dist_atten_bias()).get(),
                distance_scale: F20::from_raw(light.dist_atten_scale()).get(),
                padding: [0.0; 3],
            };
            self.fs_dirty = true;
        }
        if dirty.fog_color() {
            let [r, g, b, _] = colour(*regs.texturing.fog_color());
            fs.fog_color = [r, g, b, 0.0];
            self.fs_dirty = true;
        }
        if dirty.proctex() {
            let half = |raw| F16::from_raw(raw).get();
            let texturing = &regs.texturing;
            let (u, v) = (texturing.proctex_noise_u(), texturing.proctex_noise_v());
            let frequency = texturing.proctex_noise_frequency();
            fs.proctex_noise_f = [half(frequency.u()), half(frequency.v())];
            fs.proctex_noise_a = [u.amplitude() as f32 / 4095.0, v.amplitude() as f32 / 4095.0];
            fs.proctex_noise_p = [half(u.phase()), half(v.phase())];
            fs.proctex_bias = half(texturing.proctex().bias_low() | texturing.proctex_lut().bias_high() << 8);
            self.fs_dirty = true;
        }
        if dirty.shadow() {
            let shadow = regs.framebuffer.shadow();
            fs.shadow_bias_constant = F16::from_raw(shadow.constant()).get();
            fs.shadow_bias_linear = F16::from_raw(shadow.linear()).get();
            fs.shadow_texture_bias = (regs.texturing.shadow().bias() << 1) as i32;
            self.fs_dirty = true;
        }

        // What was written goes into the hash before it is forgotten.
        self.shaping.fold(regs, dirty);
        dirty.clear();
    }
}
fn colour(colour: Rgba8) -> [f32; 4] {
    colour.0[0].to_le_bytes().map(|v| v as f32 / 255.0)
}
/// A colour of the texture combiner: each byte times 1/255, which is what the combiner's own rounding to 1/255 gives and
/// not always the float of the byte divided by 255. A fragment shader can then take the colour for a rounded value and
/// need not round a result that is only this colour.
fn combiner_colour(colour: Rgba8) -> [f32; 4] {
    colour.0[0].to_le_bytes().map(|v| v as f32 * (1.0 / 255.0))
}
fn light_colour(colour: &LightColor) -> [f32; 4] {
    let [r, g, b] = colour.to_rgb();
    [r, g, b, 0.0]
}

/// Morton index of a pixel in an 8x8 tile (`utils.h`).
///
/// A tile is made of four 4x4 tiles, each of four 2x2 tiles, each of four texels, in the same diagonal order:
///
/// ```text
/// 42 43 46 47 58 59 62 63
/// 40 41 44 45 56 57 60 61
/// 34 35 38 39 50 51 54 55
/// 32 33 36 37 48 49 52 53
/// 10 11 14 15 26 27 30 31
/// 08 09 12 13 24 25 28 29
/// 02 03 06 07 18 19 22 23
/// 00 01 04 05 16 17 20 21
/// ```
pub const fn morton(x: u32, y: u32) -> u32 {
    const SPREAD: [u8; 8] = [0x00, 0x01, 0x04, 0x05, 0x10, 0x11, 0x14, 0x15];
    SPREAD[x as usize % 8] as u32 | (SPREAD[y as usize % 8] as u32) << 1
}
/// Bytes from the start of a row of tiles to a pixel. Which row it is, is up to the caller.
pub const fn morton_offset(x: u32, y: u32, bytes_per_pixel: u32) -> u32 {
    (morton(x, y) + (x & !7) * 8) * bytes_per_pixel
}
