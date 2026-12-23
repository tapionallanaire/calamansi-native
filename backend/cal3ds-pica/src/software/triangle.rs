// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: from triangles to pixels (`sw_rasterizer.cpp`).

use super::clipper::{Vertex, clip_triangle, cube_coordinates, is_right_side_or_flat_bottom, signed_area, to_fixed};
use super::framebuffer::{Framebuffer, blend, logic_op, stencil_action};
use super::texturing::{alpha_modifier, color_modifier, combine, combine_color, wrap};
use super::{Window, error_once, lighting, proctex};
use crate::F24;
use crate::core::Luts;
use crate::regs::{
    BlendFactor, CompareFunc, CubeFace, CullMode, DepthBuffering, DepthFormat, FogMode, FragmentOperationMode,
    FullTextureConfig, RegsInternal, ScissorMode, Semantic, StencilAction, TevOperation, TevSource, TextureType,
    WrapMode,
};
use crate::shader::OutputVertex;
use crate::texture::{TextureInfo, lookup_in, tile_size};
use cal3ds_common::math::{Quaternion, vector};
use cal3ds_mem::GuestMemory;
use rayon::prelude::*;

type Rgba = [u8; 4];

/// A pixel, in 12.4 fixed point.
const ONE: u16 = 0x10;
const FRACTION: u16 = 0xF;
/// Pixels in the box around a triangle from which on it is worth to wake other threads.
const PARALLEL: usize = 4096;

/// `triangles` holds three vertices each.
pub(super) fn draw(memory: &GuestMemory, regs: &RegsInternal, luts: &Luts, triangles: &[OutputVertex]) {
    if triangles.len() < 3 {
        return;
    }
    let textures = regs.texturing.textures();
    let target = Framebuffer::new(memory, &regs.framebuffer);
    let texture_infos = [0, 1, 2].map(|unit| TextureInfo::of_unit(&regs.texturing, unit));
    let samples_target = (0..).zip(textures.iter().zip(&texture_infos)).any(|(unit, (texture, info))| {
        let is_cube =
            unit == 0 && matches!(texture.config.texture_type(), TextureType::TEXTURE_CUBE | TextureType::SHADOW_CUBE);
        let faces =
            if is_cube { CubeFace::ALL.map(|face| regs.texturing.cube_physical_address(face)) } else { [info.addr; 6] };
        let size = tile_size(info.format) as u32 * (info.width / 8) * (info.height / 8);
        texture.enabled && faces.iter().any(|&face| target.overlaps(face, size))
    });
    let draw = Draw { memory, regs, luts, target, textures, texture_infos, samples_target };
    for triangle in triangles.as_chunks::<3>().0 {
        clip_triangle(&regs.rasterizer, triangle, |vertices| draw.triangle(vertices));
    }
}

/// Everything that stays the same during a draw.
struct Draw<'a> {
    memory: &'a GuestMemory,
    regs: &'a RegsInternal,
    luts: &'a Luts,
    target: Framebuffer<'a>,
    textures: [FullTextureConfig<'a>; 3],
    texture_infos: [TextureInfo; 3],
    /// A texture lies where the draw goes to, whole or in part.
    samples_target: bool,
}

fn compare(func: CompareFunc, value: u32, reference: u32) -> bool {
    match func {
        CompareFunc::NEVER => false,
        CompareFunc::ALWAYS => true,
        CompareFunc::EQUAL => value == reference,
        CompareFunc::NOT_EQUAL => value != reference,
        CompareFunc::LESS_THAN => value < reference,
        CompareFunc::LESS_THAN_OR_EQUAL => value <= reference,
        CompareFunc::GREATER_THAN => value > reference,
        // `GREATER_THAN_OR_EQUAL`. The field has no other values.
        _ => value >= reference,
    }
}

impl Draw<'_> {
    fn triangle(&self, vertices: [&Vertex; 3]) {
        let rasterizer = &self.regs.rasterizer;
        let [a, b, c] = vertices;
        let [fixed_a, fixed_b, fixed_c] = vertices.map(to_fixed);
        // The rest expects a triangle wound counter-clockwise.
        let area = signed_area(fixed_a, fixed_b, fixed_c);
        let turned = match rasterizer.cull_mode() {
            CullMode::KEEP_ALL | CullMode::KEEP_ALL2 => area <= 0,
            CullMode::KEEP_CLOCKWISE => {
                if signed_area(fixed_a, fixed_c, fixed_b) <= 0 {
                    return;
                }
                true
            }
            _ => {
                if area <= 0 {
                    return;
                }
                false
            }
        };
        let (vertices, points) =
            if turned { ([a, c, b], [fixed_a, fixed_c, fixed_b]) } else { ([a, b, c], [fixed_a, fixed_b, fixed_c]) };

        let scissor = rasterizer.scissor_test();
        let scissor_from = [scissor.x1(), scissor.y1()].map(|v| (v << 4) as u16);
        // +1 to cover the entire sub-pixel area
        let scissor_to = [scissor.x2(), scissor.y2()].map(|v| ((v + 1) << 4) as u16);
        // From the center of the first pixel of the bounding box to its end.
        let [(columns, max_x), (rows, _)] = [0, 1].map(|axis| {
            let [p, q, r] = points.map(|point| point[axis]);
            let (mut from, mut to) = (p.min(q).min(r), p.max(q).max(r));
            if scissor.mode() == ScissorMode::INCLUDE {
                (from, to) = (from.max(scissor_from[axis]), to.min(scissor_to[axis]));
            }
            let to = to.wrapping_add(FRACTION) & !FRACTION;
            (((from & !FRACTION) + ONE / 2..to).step_by(ONE.into()), to)
        });

        let bias = [0, 1, 2]
            .map(|i| -i32::from(is_right_side_or_flat_bottom(points[i], points[(i + 1) % 3], points[(i + 2) % 3])));
        let row = |y: u16| {
            for x in columns.clone() {
                if scissor.mode() == ScissorMode::EXCLUDE
                    && (scissor_from[0]..scissor_to[0]).contains(&x)
                    && (scissor_from[1]..scissor_to[1]).contains(&y)
                {
                    continue;
                }
                // Barycentric coordinates
                let weights: [i32; 3] = std::array::from_fn(|i| {
                    signed_area(points[(i + 1) % 3], points[(i + 2) % 3], [x, y]).wrapping_add(bias[i])
                });
                if weights.iter().all(|&weight| weight >= 0) {
                    self.pixel(vertices, weights, u32::from(x >> 4), u32::from(y >> 4));
                }
            }
        };
        // Rows have no pixel in common, unless they are longer than the target: what is past its width lies in the next
        // tiles. The C++ also has several threads where a row samples what another one draws, and no two pictures the same.
        let is_too_wide = u32::from(max_x >> 4) > self.target.width;
        if is_too_wide || self.samples_target || columns.len() * rows.len() < PARALLEL {
            rows.for_each(row);
        } else {
            rows.collect::<Vec<_>>().into_par_iter().for_each(row);
        }
    }

    fn pixel(&self, vertices: [&Vertex; 3], weights: [i32; 3], x: u32, y: u32) {
        let rasterizer = &self.regs.rasterizer;
        let weight_sum = weights[0].wrapping_add(weights[1]).wrapping_add(weights[2]) as f32;
        let weights = weights.map(|weight| weight as f32);
        let barycentric = weights.map(F24::new);
        let inverse_w = vertices.map(|v| v.values[Semantic::POSITION_W.0 as usize]);
        let w = F24::ONE / vector::dot(inverse_w, barycentric);

        // Not fully accurate. About 3 bits in precision are missing: text on a plate at the same depth loses pixels, as in
        // the C++ (Radiant Historia). With f64 here it does not, but then draws are not bit for bit those of the C++.
        // Z-Buffer (z / w * scale + offset)
        let z_over_w = vector::dot(vertices.map(|v| v.screen[2].get()), weights) / weight_sum;
        let scale = F24::from_raw(rasterizer.viewport_depth_range()).get();
        let offset = F24::from_raw(rasterizer.viewport_depth_near_plane()).get();
        let mut depth = z_over_w * scale + offset;
        if rasterizer.depthmap_enable() == DepthBuffering::W_BUFFERING {
            // W-Buffer (z * scale + w * offset = (z / w * scale + offset) * w)
            depth *= w.get() * weight_sum;
        }
        let depth = depth.clamp(0.0, 1.0);

        // Perspective correct attribute interpolation: attribute values cannot be calculated by simple linear
        // interpolation since they are not linear in screen space. However, the attribute value divided by the
        // clipspace w-coordinate (u/w) and the inverse w-coordinate (1/w) are linear in screenspace. Hence, we can
        // linearly interpolate these two independently and calculate the interpolated attribute by dividing the results.
        // I.e.
        //     u_over_w   = ((u0/v0.pos.w)*w0 + (u1/v1.pos.w)*w1)/(w0+w1)
        //     one_over_w = (( 1/v0.pos.w)*w0 + ( 1/v1.pos.w)*w1)/(w0+w1)
        //     u = u_over_w / one_over_w
        let attribute = |semantic: Semantic, component: usize| {
            vector::dot(vertices.map(|v| v.values[semantic.0 as usize + component]), barycentric) * w
        };
        let primary = std::array::from_fn(|i| (attribute(Semantic::COLOR_R, i).get() * 255.0).round() as i32 as u8);
        let uv = [Semantic::TEXCOORD0_U, Semantic::TEXCOORD1_U, Semantic::TEXCOORD2_U]
            .map(|semantic| [attribute(semantic, 0), attribute(semantic, 1)]);
        let textures = self.texture_colors(uv, attribute(Semantic::TEXCOORD0_W, 0));

        let mut fragment = [[0; 4]; 2];
        if !self.regs.lighting.disable() {
            let quaternion = |i| attribute(Semantic::QUATERNION_X, i).get();
            let normal = Quaternion { xyz: [quaternion(0), quaternion(1), quaternion(2)], w: quaternion(3) };
            let view = std::array::from_fn(|i| attribute(Semantic::VIEW_X, i).get());
            fragment = lighting::colors(&self.regs.lighting, self.luts, normal.normalized(), view, &textures).into();
        }
        let mut color = self.combine(textures, primary, fragment);

        let merger = self.regs.framebuffer.output_merger();
        if merger.fragment_operation_mode() == FragmentOperationMode::SHADOW {
            // Green is the intensity of the shadow. Nothing of the output merger applies.
            self.target.draw_shadow_pixel(x, y, (depth * 0xFF_FFFF as f32) as u32, color[1]);
            return;
        }
        // Does alpha testing happen before or after stencil?
        let alpha_test = merger.alpha_test();
        if alpha_test.enable() && !compare(alpha_test.func(), color[3].into(), alpha_test.reference()) {
            return;
        }
        self.fog(depth, &mut color);
        if !self.depth_stencil_test(x, y, depth) {
            return;
        }
        if self.regs.framebuffer.framebuffer().allow_color_write() != 0 {
            self.target.set_pixel(x, y, self.merge(color, self.target.pixel(x, y)));
        }
    }

    fn texture_colors(&self, uv: [[F24; 2]; 3], tc0_w: F24) -> [Rgba; 4] {
        let regs = &self.regs.texturing;
        let units = regs.main_config();
        let mut colors = [[0; 4]; 4];
        for (unit, texture) in self.textures.iter().enumerate() {
            let config = texture.config;
            if !texture.enabled {
                continue;
            }
            if config.address() == 0 {
                colors[unit] = [0, 0, 0, 255];
                continue;
            }
            let [mut u, mut v] = uv[if unit == 2 && units.texture2_use_coord1() { 1 } else { unit }];

            // Only unit 0 respects the texturing type (according to 3DBrew)
            let kind = if unit == 0 { config.texture_type() } else { TextureType::TEXTURE_2D };
            let mut addr = config.physical_address();
            let mut shadow_z = F24::ZERO;
            match kind {
                TextureType::TEXTURE_2D => {}
                TextureType::SHADOW_CUBE | TextureType::TEXTURE_CUBE => {
                    (u, v, shadow_z, addr) = cube_coordinates(u, v, tc0_w, regs);
                }
                TextureType::PROJECTION_2D => (u, v) = (u / tc0_w, v / tc0_w),
                TextureType::SHADOW_2D => {
                    if !regs.shadow().orthographic() {
                        (u, v) = (u / tc0_w, v / tc0_w);
                    }
                    shadow_z = F24::new(tc0_w.get().abs());
                }
                TextureType::DISABLED => continue,
                _ => error_once!("Unhandled texture type {:#x}", kind.0),
            }

            let (width, height) = (config.width(), config.height());
            let s = (u * F24::new(width as f32)).get() as i32;
            let t = (v * F24::new(height as f32)).get() as i32;
            let is_border = |mode: WrapMode, value: i32, size: u32| match mode {
                WrapMode::CLAMP_TO_BORDER => value < 0 || value >= size as i32,
                WrapMode::CLAMP_TO_BORDER2 => value >= size as i32,
                _ => false,
            };
            colors[unit] = if is_border(config.wrap_s(), s, width) || is_border(config.wrap_t(), t, height) {
                config.border_color().raw().to_le_bytes()
            } else {
                // Textures are laid out from bottom to top, hence we invert the t coordinate.
                // NOTE: This may not be the right place for the inversion.
                // TODO: Check if this applies to ETC textures, too.
                let s = wrap(config.wrap_s(), s, width) as u32;
                let t = height.wrapping_sub(1).wrapping_sub(wrap(config.wrap_t(), t, height) as u32);
                // TODO: Apply the min and mag filters to the texture
                lookup_in(&Window::new(self.memory, addr), s, t, &self.texture_infos[unit], false)
            };

            if matches!(kind, TextureType::SHADOW_2D | TextureType::SHADOW_CUBE) {
                let z = (super::std_min(shadow_z.get(), 1.0) * 0xFF_FFFF as f32) as i32;
                let z = z.wrapping_sub((regs.shadow().bias() << 1) as i32);
                // The shadow map as `draw_shadow_pixel` makes it.
                let [density, low, mid, high] = colors[unit];
                let reference = i32::from_be_bytes([0, high, mid, low]);
                colors[unit] = [if reference >= z { density } else { 0 }; 4];
            }
        }
        if units.texture3_enable() {
            // The field could name a fourth coordinate, which there is not.
            let [u, v] = uv.get(units.texture3_coordinates() as usize).copied().unwrap_or(uv[0]);
            colors[3] = proctex::sample(u.get(), v.get(), regs, self.luts);
        }
        colors
    }

    /// Texture environment - consists of 6 stages of color and alpha combining.
    ///
    /// Color combiners take three input color values from some source (e.g. interpolated vertex color, texture color,
    /// previous stage, etc), perform some very simple operations on each of them (e.g. inversion) and then calculate the
    /// output color with some basic arithmetic. Alpha combiners can be configured separately but work analogously.
    fn combine(&self, textures: [Rgba; 4], primary: Rgba, fragment: [Rgba; 2]) -> Rgba {
        let regs = &self.regs.texturing;
        let mut output = [0; 4];
        let mut buffer = [0; 4];
        let mut next_buffer = regs.tev_combiner_buffer_color().raw().to_le_bytes();
        for (index, stage) in regs.tev_stages().into_iter().enumerate() {
            let source = |source: TevSource| match source {
                TevSource::PRIMARY_COLOR => primary,
                TevSource::PRIMARY_FRAGMENT_COLOR => fragment[0],
                TevSource::SECONDARY_FRAGMENT_COLOR => fragment[1],
                TevSource::TEXTURE0 => textures[0],
                TevSource::TEXTURE1 => textures[1],
                TevSource::TEXTURE2 => textures[2],
                TevSource::TEXTURE3 => textures[3],
                TevSource::PREVIOUS_BUFFER => buffer,
                TevSource::CONSTANT => stage.const_color().to_le_bytes(),
                TevSource::PREVIOUS => output,
                _ => {
                    error_once!("Unknown color combiner source {}", source.0);
                    [0; 4]
                }
            };
            // The first stage has no previous one: the colour is that of its third source.
            let color_source = |own: TevSource| {
                source(if index == 0 && own == TevSource::PREVIOUS { stage.color_source3() } else { own })
            };
            let color = combine_color(
                stage.color_op(),
                [
                    color_modifier(stage.color_modifier1(), color_source(stage.color_source1())),
                    color_modifier(stage.color_modifier2(), color_source(stage.color_source2())),
                    color_modifier(stage.color_modifier3(), source(stage.color_source3())),
                ],
            );
            let alpha = if stage.color_op() == TevOperation::DOT3_RGBA {
                // The result is also placed to the alpha component
                color[0]
            } else {
                combine(
                    stage.alpha_op(),
                    [
                        alpha_modifier(stage.alpha_modifier1(), source(stage.alpha_source1())),
                        alpha_modifier(stage.alpha_modifier2(), source(stage.alpha_source2())),
                        alpha_modifier(stage.alpha_modifier3(), source(stage.alpha_source3())),
                    ],
                )
            };
            let scaled = |value: u8, factor: u32| (u32::from(value) * factor).min(255) as u8;
            let [r, g, b] = color.map(|c| scaled(c, stage.color_multiplier()));
            output = [r, g, b, scaled(alpha, stage.alpha_multiplier())];

            // What a stage writes to the buffer is there from the second stage after it on.
            buffer = next_buffer;
            let updates = regs.tev_combiner_buffer_input();
            if updates.stage_updates_color(index) {
                next_buffer[..3].copy_from_slice(&output[..3]);
            }
            if updates.stage_updates_alpha(index) {
                next_buffer[3] = output[3];
            }
        }
        output
    }

    /// Not fully accurate. We'd have to know what data type is used to store the depth etc.
    fn fog(&self, depth: f32, color: &mut Rgba) {
        let regs = &self.regs.texturing;
        if regs.fog_mode() != FogMode::FOG {
            return;
        }
        let position = if regs.fog_flip() { (1.0 - depth) * 128.0 } else { depth * 128.0 };
        let index = position.floor().clamp(0.0, 127.0);
        let raw = self.luts.fog.get(index as usize).copied().unwrap_or(0);
        let (value, difference) = ((raw >> 13 & 0x7FF) as f32 / 2047.0, ((raw << 19) as i32 >> 19) as f32 / 2047.0);
        let factor = (value + difference * (position - index)).clamp(0.0, 1.0);
        for (c, fog) in color.iter_mut().zip(regs.fog_color().raw().to_le_bytes()).take(3) {
            *c = (factor * f32::from(*c) + (1.0 - factor) * f32::from(fog)) as u8;
        }
    }

    fn depth_stencil_test(&self, x: u32, y: u32, depth: f32) -> bool {
        let merger = self.regs.framebuffer.output_merger();
        let may_write = self.regs.framebuffer.framebuffer().allow_depth_stencil_write() != 0;
        let stencil = merger.stencil_test();
        let has_stencil = stencil.enable() && self.target.depth_format == DepthFormat::D24S8;
        let old_stencil = if has_stencil { self.target.stencil(x, y) } else { 0 };
        let update_stencil = |action: StencilAction| {
            if has_stencil && may_write {
                let new = stencil_action(action, old_stencil, stencil.reference_value() as u8);
                let mask = stencil.write_mask() as u8;
                self.target.set_stencil(x, y, new & mask | old_stencil & !mask);
            }
        };
        if has_stencil {
            let mask = stencil.input_mask();
            if !compare(stencil.func(), stencil.reference_value() & mask, u32::from(old_stencil) & mask) {
                update_stencil(stencil.action_stencil_fail());
                return false;
            }
        }
        if let Some(bits) = self.target.depth_bits() {
            let z = (depth * ((1 << bits) - 1) as f32) as u32;
            if merger.depth_test_enable() && !compare(merger.depth_test_func(), z, self.target.depth(x, y)) {
                update_stencil(stencil.action_depth_fail());
                return false;
            }
            if may_write && merger.depth_write_enable() {
                self.target.set_depth(x, y, z);
            }
        }
        // The stencil depth_pass action is executed even if depth testing is disabled
        update_stencil(stencil.action_depth_pass());
        true
    }

    /// Blending or logic operation, and which channels are written.
    fn merge(&self, src: Rgba, dst: Rgba) -> Rgba {
        let merger = self.regs.framebuffer.output_merger();
        let blending = merger.alpha_blending();
        let constant = merger.blend_const().raw().to_le_bytes();
        let factor = |channel: usize, factor: BlendFactor| match factor {
            BlendFactor::ZERO => 0,
            BlendFactor::ONE => 255,
            BlendFactor::SOURCE_COLOR => src[channel],
            BlendFactor::ONE_MINUS_SOURCE_COLOR => 255 - src[channel],
            BlendFactor::DEST_COLOR => dst[channel],
            BlendFactor::ONE_MINUS_DEST_COLOR => 255 - dst[channel],
            BlendFactor::SOURCE_ALPHA => src[3],
            BlendFactor::ONE_MINUS_SOURCE_ALPHA => 255 - src[3],
            BlendFactor::DEST_ALPHA => dst[3],
            BlendFactor::ONE_MINUS_DEST_ALPHA => 255 - dst[3],
            BlendFactor::CONSTANT_COLOR => constant[channel],
            BlendFactor::ONE_MINUS_CONSTANT_COLOR => 255 - constant[channel],
            BlendFactor::CONSTANT_ALPHA => constant[3],
            BlendFactor::ONE_MINUS_CONSTANT_ALPHA => 255 - constant[3],
            // 1.0 for the alpha channel
            BlendFactor::SOURCE_ALPHA_SATURATE if channel == 3 => 255,
            BlendFactor::SOURCE_ALPHA_SATURATE => src[3].min(255 - dst[3]),
            _ => {
                error_once!("Unknown blend factor {:#x}", factor.0);
                src[channel]
            }
        };
        let written = [merger.red_enable(), merger.green_enable(), merger.blue_enable(), merger.alpha_enable()];
        std::array::from_fn(|i| {
            if !written[i] {
                return dst[i];
            }
            if !merger.alphablend_enable() {
                return logic_op(merger.logic_op(), src[i], dst[i]);
            }
            let (equation, src_factor, dst_factor) = if i == 3 {
                (blending.blend_equation_a(), blending.factor_source_a(), blending.factor_dest_a())
            } else {
                (blending.blend_equation_rgb(), blending.factor_source_rgb(), blending.factor_dest_rgb())
            };
            blend(equation, src[i], factor(i, src_factor), dst[i], factor(i, dst_factor))
        })
    }
}
