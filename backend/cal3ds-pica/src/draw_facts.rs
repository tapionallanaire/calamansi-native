// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: Draw analysis (DrawFacts), coverage and texture-use policies, 16:9 widescreen.
//!
//! Works the facts of a draw out, and the hints for the rasterizer.
//!
//! What costs something is found out when it is first asked for. Most of it comes from shading a few vertices here
//! ([`shading`]), which are kept while the same `facts` or `hints` look at the draw. Every answer is on the safe side:
//! what is not known is no fact, because a wrong one has the renderer leave out work that shows.

// `!(a > b)` puts a value that is not a number on the side it has in the C++.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

use crate::F24;
use crate::core::{Overwrites, PicaState, for_state_registers, may_overwrite};
use crate::facts::{DrawFacts, DrawPixelCopy, DrawTextureRows, UniformSet};
use crate::policies::{BlurBuffer, BlurTapDetector, FilterUnit, MultiUnitFilter, SubpixelCull, TapDraw};
use crate::program_analysis::ProgramAnalysis;
use crate::rasterizer::{DrawHints, LeftOutDraw};
use crate::regs::{
    AlphaModifier, ColorFormat, ColorModifier, DepthBuffering, FogMode, RegsInternal, TevOperation, TevSource,
    TextureFilter, TextureFormat, TextureType, UseGs,
};
use crate::shader::{FloatUniforms, Interpreter, OutputVertex, ShaderEngine};
use cal3ds_api::PAddr;
use cal3ds_common::logging::diagnostics;
use cal3ds_common::math::{hash_combine, hash_struct, hash64};
use cal3ds_mem::GuestMemory;
use cover::CoverCache;
use shading::{Draw, QUAD, coordinates, is_list, target_pixel, viewport_size};
use std::cell::{OnceCell, RefCell};
use std::sync::LazyLock;

mod cover;
mod shading;
#[cfg(test)]
pub(crate) mod tests;
mod usage;

pub use usage::{sampled_units, used_of_light, uses_fragment_lighting};

/// Kept between draws: coverage by index and vertex data, detectors.
pub struct FactCaches {
    pub blur: BlurTapDetector,
    pub cull: SubpixelCull,
    /// [`Rasterizer::partly_left_out`](crate::Rasterizer::partly_left_out), set before each call of [`hints`]. Without
    /// it no draw is told which part of a texture it reads, and the renderer takes it for all.
    pub partly_left_out: Option<(PAddr, PAddr)>,
    interpreter: Interpreter,
    /// Of its own, because the caller keeps the one it draws with. Both go by the same shaders.
    engine: Box<dyn ShaderEngine>,
    cover: CoverCache,
}
impl Default for FactCaches {
    fn default() -> Self {
        Self {
            blur: BlurTapDetector::default(),
            cull: SubpixelCull,
            partly_left_out: None,
            interpreter: Interpreter,
            engine: crate::shader::engine(true),
            cover: CoverCache::default(),
        }
    }
}
impl FactCaches {
    /// `Settings::use_shader_jit`. On until this says otherwise.
    pub fn set_shader_jit(&mut self, on: bool) {
        self.engine = crate::shader::engine(on);
    }
}

/// Bounds of a small draw in normalized device coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawBox {
    // The box around the vertices, cut to the viewport, which goes from -1 to 1 both ways.
    pub left: f32,
    pub right: f32,
    pub bottom: f32,
    pub top: f32,
    /// How far out the farthest vertex is, not cut.
    pub max_abs_ndc: f32,
    pub min_w: f32,
    pub max_w: f32,
    pub min_z: f32,
    pub max_z: f32,
}

/// Facts of the draw that the registers describe now. `immediate` holds its vertices if they came
/// through registers.
pub fn facts<'a>(
    memory: &'a GuestMemory,
    pica: &'a mut PicaState,
    caches: &'a mut FactCaches,
    programs: &'a mut ProgramAnalysis,
    indexed: bool,
    immediate: Option<&'a [OutputVertex]>,
) -> Box<dyn DrawFacts + 'a> {
    let draw = Draw::new(memory, pica, &mut *caches.engine, indexed);
    Box::new(Facts {
        regs: draw.regs,
        looked_at: RefCell::new((draw, programs)),
        interpreter: &mut caches.interpreter,
        cover: &mut caches.cover,
        immediate: immediate.is_some(),
        may: None,
        covers: None,
        output: None,
        state: [None; 3],
        read: None,
        uniforms: OnceCell::new(),
    })
}

struct Facts<'a> {
    regs: &'a RegsInternal,
    /// Behind a cell for `for_state_registers`, which has to look at the program.
    looked_at: RefCell<(Draw<'a>, &'a mut ProgramAnalysis)>,
    interpreter: &'a mut Interpreter,
    cover: &'a mut CoverCache,
    /// Nothing is known of the triangle of an immediate draw.
    immediate: bool,
    may: Option<Overwrites>,
    covers: Option<Option<bool>>,
    output: Option<Option<u64>>,
    /// Of a draw, of one but for where its lights are, and of a clear.
    state: [Option<u64>; 3],
    read: Option<(UniformSet, UniformSet)>,
    /// A copy, because of the cell.
    uniforms: OnceCell<Box<FloatUniforms>>,
}
impl Facts<'_> {
    fn may(&mut self) -> Overwrites {
        let (regs, immediate) = (self.regs, self.immediate);
        *self.may.get_or_insert_with(|| if immediate { Overwrites::default() } else { may_overwrite(regs) })
    }
    fn is_mesh(&self) -> bool {
        self.regs.pipeline.num_vertices() > crate::core::MAX_COVER_VERTICES
    }
    /// See [`CoverCache::covers_viewport`].
    fn covers(&mut self) -> Option<bool> {
        if let Some(known) = self.covers {
            return known;
        }
        let covers = if self.immediate {
            None
        } else if self.is_mesh() {
            // Its vertices are only shaded where something depends on it.
            let may = self.may();
            (may.colour || may.depth_values).then(|| self.state_hash(false)).and_then(|state| {
                let (draw, _) = self.looked_at.get_mut();
                self.cover.large_mesh_covers(draw, state, true)
            })
        } else {
            let (draw, programs) = self.looked_at.get_mut();
            self.cover.covers_viewport(draw, &mut |draw| state_hash(draw, programs, false, true))
        };
        self.covers = Some(covers);
        covers
    }
    fn state(&mut self, which: usize, clears: bool, light_vectors: bool) -> u64 {
        let (draw, programs) = self.looked_at.get_mut();
        *self.state[which].get_or_insert_with(|| state_hash(draw, programs, clears, light_vectors))
    }
    fn read(&mut self) -> (UniformSet, UniformSet) {
        let (draw, programs) = self.looked_at.get_mut();
        *self.read.get_or_insert_with(|| programs.floats_that_matter(draw.regs, draw.vs, self.interpreter))
    }
}
impl DrawFacts for Facts<'_> {
    fn regs(&self) -> &RegsInternal {
        self.regs
    }
    fn is_immediate(&self) -> bool {
        self.immediate
    }
    fn may_overwrite_colour(&mut self) -> bool {
        self.may().colour
    }
    fn may_overwrite_depth(&mut self) -> bool {
        self.may().depth
    }
    fn may_overwrite_depth_values(&mut self) -> bool {
        self.may().depth_values
    }
    fn covers_viewport(&mut self) -> bool {
        self.covers().is_some()
    }
    fn covers_viewport_exactly(&mut self) -> bool {
        self.covers() == Some(true)
    }
    fn cover_test_is_costly(&self) -> bool {
        !self.immediate && self.is_mesh()
    }
    fn viewport_spans_target(&mut self) -> bool {
        let left = self.regs.rasterizer.viewport_corner().x();
        let [width, _] = viewport_size(&self.regs.rasterizer);
        left <= 0 && left as f32 + width >= self.regs.framebuffer.framebuffer().width() as f32
    }
    fn texture_rows(&mut self) -> Option<DrawTextureRows> {
        if self.immediate { None } else { texture_rows(&mut self.looked_at.get_mut().0) }
    }
    fn copies_pixels(&mut self) -> Option<DrawPixelCopy> {
        if self.immediate {
            return None;
        }
        let copy = pixel_copy(&mut self.looked_at.get_mut().0)?;
        self.covers_viewport_exactly().then_some(copy)
    }
    fn state_hash(&mut self, as_clear: bool) -> u64 {
        self.state(if as_clear { 2 } else { 0 }, as_clear, true)
    }
    fn state_hash_but_light_vectors(&mut self) -> u64 {
        self.state(1, false, false)
    }
    fn for_state_registers(&self, as_clear: bool, range: &mut dyn FnMut(u32, u32)) {
        // Not borrowed any more while `range` runs, which may ask for the uniforms.
        let ints_read = {
            let (draw, programs) = &mut *self.looked_at.borrow_mut();
            ints_read(draw, programs, as_clear)
        };
        state_registers(self.regs, ints_read, as_clear, true, range);
    }
    fn uniforms(&self) -> &FloatUniforms {
        self.uniforms.get_or_init(|| Box::new(self.looked_at.borrow().0.vs.uniforms.f))
    }
    fn uniforms_read(&mut self) -> UniformSet {
        self.read().0
    }
    fn uniforms_zero_sign(&mut self) -> UniformSet {
        self.read().1
    }
    fn output_hash(&mut self) -> Option<u64> {
        let immediate = self.immediate;
        let (draw, _) = self.looked_at.get_mut();
        *self.output.get_or_insert_with(|| if immediate { None } else { output_hash(draw) })
    }
}

fn ints_read(draw: &mut Draw<'_>, programs: &mut ProgramAnalysis, clears: bool) -> u32 {
    if clears { 0 } else { programs.ints_read(draw.vs, draw.regs.vs.main_offset()) }
}
fn state_registers(
    regs: &RegsInternal,
    ints_read: u32,
    clears: bool,
    light_vectors: bool,
    range: impl FnMut(u32, u32),
) {
    for_state_registers(regs, clears, light_vectors, ints_read, |slot| used_of_light(&regs.lighting, slot), range);
}
/// What makes a draw the same as another one (`TwinState`).
fn state_hash(draw: &mut Draw<'_>, programs: &mut ProgramAnalysis, clears: bool, light_vectors: bool) -> u64 {
    let regs = draw.regs;
    let mut state = match (clears, light_vectors) {
        (true, _) => 1,
        (_, true) => 2,
        _ => 3,
    };
    let ints_read = ints_read(draw, programs, clears);
    state_registers(regs, ints_read, clears, light_vectors, |from, to| {
        state = hash_combine(state, hash64(bytemuck::cast_slice(&regs.words()[from as usize..to as usize])));
    });
    if regs.texturing.fog_mode() != FogMode::NONE {
        state = hash_combine(state, hash64(bytemuck::cast_slice(&draw.luts.fog)));
    }
    if clears {
        return state;
    }
    state = hash_combine(state, programs.runnable_hash(draw.vs, regs.vs.main_offset()));
    if regs.pipeline.use_gs() != UseGs::NO {
        state = hash_combine(state, programs.runnable_hash(draw.gs, regs.gs.main_offset()));
    }
    state
}
/// Over all that the vertex shader puts out for the few vertices of a draw.
fn output_hash(draw: &mut Draw<'_>) -> Option<u64> {
    if !draw.can_shade(1..=crate::core::MAX_COVER_VERTICES) {
        return None;
    }
    // The output registers that are on, which is what the rasterizer is given of a vertex.
    let outputs = draw.regs.vs.output_mask().count_ones() as usize;
    let mut hash = hash_combine(draw.count() as u64, outputs as u64);
    draw.for_outputs(|output| {
        let used = &output[..outputs.min(output.len())];
        hash = hash_combine(hash, hash64(bytemuck::cast_slice(used)));
    })
    .then_some(hash)
}

/// Rows of the textures that a quad reads, where they go in a straight line with the rows of the target.
fn texture_rows(draw: &mut Draw<'_>) -> Option<DrawTextureRows> {
    /// A small part of a texel of the largest texture there is.
    const TOLERANCE: f32 = 1.0 / 16384.0;

    let regs = draw.regs;
    let [_, height] = viewport_size(&regs.rasterizer);
    let bottom = regs.rasterizer.viewport_corner().y() as f32;
    // The row each vertex ends up in, and its three texture coordinates along the rows.
    let vertices = draw.flat_quad()?.iter().map(|vertex| {
        let row = (vertex.position[1].get() / vertex.position[3].get() + 1.0) * height / 2.0 + bottom;
        (row, [vertex.tc0[1], vertex.tc1[1], vertex.tc2[1]].map(F24::get))
    });
    let vertices: Vec<_> = vertices.collect();
    if !vertices.iter().all(|(row, _)| row.is_finite()) {
        return None;
    }
    let (mut lowest, mut highest) = (vertices[0], vertices[0]);
    for &vertex in &vertices {
        if vertex.0 < lowest.0 {
            lowest = vertex;
        }
        if vertex.0 > highest.0 {
            highest = vertex;
        }
    }
    let span = highest.0 - lowest.0;
    if !(span >= 1.0) {
        return None;
    }
    // The line through the lowest and the highest vertex has to pass through all the others.
    let units = [0, 1, 2].map(|set| {
        let scale = (highest.1[set] - lowest.1[set]) / span;
        let offset = lowest.1[set] - scale * lowest.0;
        let fits = |(row, at): &(f32, [f32; 3])| (scale * row + offset - at[set]).abs() <= TOLERANCE;
        (scale.is_finite() && offset.is_finite() && vertices.iter().all(fits)).then_some((scale, offset))
    });
    // All vertices are in front of the viewer, so what is drawn lies between them.
    Some(DrawTextureRows { units, span: Some((lowest.0, highest.0)) })
}

/// How far a texel may be off the pixel it is read for, in pixels of the console. At a resolution scale the texel beside
/// comes into a filtered sample by no more than this times the scale.
const OWN_PIXEL_TOLERANCE: f32 = 1.0 / 128.0;

/// Whether every pixel of a quad takes the texel at its own place, on each of the units. Then the texture is as large as
/// the target.
fn reads_own_pixels(draw: &mut Draw<'_>, units: u32) -> bool {
    let regs = draw.regs;
    let target = regs.framebuffer.framebuffer();
    let size = [target.width() as f32, target.height() as f32];
    draw.flat_quad().is_some_and(|vertices| {
        vertices.iter().all(|vertex| {
            let pixel = target_pixel(&regs.rasterizer, vertex);
            bits(units).all(|unit| {
                let texel = coordinates(regs, vertex, unit);
                [0, 1].into_iter().all(|axis| (texel[axis] * size[axis] - pixel[axis]).abs() <= OWN_PIXEL_TOLERANCE)
            })
        })
    })
}
fn bits(units: u32) -> impl Iterator<Item = usize> {
    (0..3).filter(move |unit| units >> unit & 1 != 0)
}

/// What is copied if the draw does nothing but put what its texture 0 holds into its target, pixel for pixel. The caller
/// makes sure that it covers its viewport up to the edges.
fn pixel_copy(draw: &mut Draw<'_>) -> Option<DrawPixelCopy> {
    let regs = draw.regs;
    let (target, merger) = (regs.framebuffer.framebuffer(), regs.framebuffer.output_merger());
    // Every pixel of the viewport is written, all of it, and nothing else is: no depth, no stencil.
    if !may_overwrite(regs).colour
        || merger.depth_write_enable() && target.allow_depth_stencil_write() != 0
        || regs.framebuffer.has_stencil() && merger.stencil_test().enable()
    {
        return None;
    }
    // What is written is the texel and nothing but it: the first combiner stage takes it as it is, the others pass on what
    // they are given, and no fog comes over it.
    let stages = regs.texturing.tev_stages().into_iter().enumerate();
    let mut passes = stages
        .map(|(index, stage)| passes_on(stage, if index == 0 { TevSource::TEXTURE0 } else { TevSource::PREVIOUS }));
    if !passes.all(|passes| passes) || regs.texturing.fog_mode() != FogMode::NONE {
        return None;
    }
    // The texture is an image laid out as the target is, of which the texel nearest is taken. (Colour buffers are kept the
    // way textures are, in tiles of 8x8 pixels.)
    let texture = regs.texturing.texture0();
    let (width, height) = (target.width(), target.height());
    if !regs.texturing.main_config().texture0_enable()
        || texture.texture_type() != TextureType::TEXTURE_2D
        || regs.texturing.texture0_format() != TextureFormat::RGBA8
        || target.color_format() != ColorFormat::RGBA8
        || (texture.width(), texture.height()) != (width, height)
        || (texture.mag_filter(), texture.min_filter()) != (TextureFilter::NEAREST, TextureFilter::NEAREST)
        || texture.lod().min_level() != 0
        || target.is_flipped()
    {
        return None;
    }
    // The area: the viewport, whole tiles of it inside the target.
    let area = regs.rasterizer.viewport_rect();
    if area.left < 0
        || area.bottom < 0
        || area.right <= area.left
        || area.top <= area.bottom
        || area.right as u32 > width
        || area.top as u32 > height
        || (area.left | area.right | area.bottom | area.top) & 7 != 0
        || (width | height) & 7 != 0
        || !reads_own_pixels(draw, 1)
    {
        return None;
    }
    // As memory: rows of tiles, the topmost first, 64 pixels of 4 bytes to a tile.
    let stride_bytes = width * 8 * 4;
    let offset = (height - area.top as u32) / 8 * stride_bytes + area.left as u32 * 8 * 4;
    let copy = DrawPixelCopy {
        source: texture.physical_address().offset(offset),
        dest: target.color_buffer_physical_address().offset(offset),
        row_bytes: area.width() * 8 * 4,
        stride_bytes,
        rows: area.height() / 8,
    };
    // It is carried out as a texture copy, which moves 16 bytes at a time: a draw it could not stand for is drawn. And what
    // is read is not what is written.
    let extent = (copy.rows - 1) * stride_bytes + copy.row_bytes;
    let apart = copy.source.offset(extent) <= copy.dest || copy.dest.offset(extent) <= copy.source;
    ((copy.source.0 | copy.dest.0) & 15 == 0 && apart).then_some(copy)
}
/// Whether a combiner stage gives what it takes from `source`, unchanged.
fn passes_on(stage: &crate::regs::TevStageConfig, source: TevSource) -> bool {
    [stage.color_source1(), stage.alpha_source1()] == [source; 2]
        && stage.color_modifier1() == ColorModifier::SOURCE_COLOR
        && stage.alpha_modifier1() == AlphaModifier::SOURCE_ALPHA
        && [stage.color_op(), stage.alpha_op()] == [TevOperation::REPLACE; 2]
        && [stage.color_multiplier(), stage.alpha_multiplier()] == [1; 2]
}

/// What the renderer is told of a draw. `PicaState::draw` says who shades it and what it overwrites. All but the units that
/// read their own pixel is for draws that the host shades.
pub fn hints(
    memory: &GuestMemory,
    pica: &mut PicaState,
    caches: &mut FactCaches,
    programs: &mut ProgramAnalysis,
    indexed: bool,
    upscaled: bool,
) -> DrawHints {
    let FactCaches { blur, engine, partly_left_out, .. } = caches;
    let mut draw = Draw::new(memory, pica, &mut **engine, indexed);
    let mut hints = DrawHints { own_pixel_units: own_pixel_units(&mut draw), ..DrawHints::default() };
    let setup = draw.setup;
    if !setup.accelerated {
        return hints;
    }
    if upscaled {
        (hints.subpixel_cull_mask, hints.subpixel_all_culled) = subpixel_cull(&mut draw);
    }
    hints.texel_step_units = texel_step_units(&mut draw);
    if hints.texel_step_units != 0 {
        blur.reset();
    } else {
        hints.texel_step_units = blur_tap_units(&mut draw, blur);
        hints.native_blur_target = hints.texel_step_units != 0;
    }
    if let Some(range) = *partly_left_out {
        hints.texel_bounds = texel_bounds(&mut draw, range);
    }
    // A draw over all of its area whose colour comes from its vertices can be a clear in all but name (a quad games clear a
    // target with). The same for one that leaves one depth there.
    if setup.overwrites_colour && usage::names_vertex_colour(draw.regs) {
        hints.vertex_colour = vertex_colour(&mut draw);
    }
    if setup.overwrites_depth {
        hints.vertex_depth = vertex_depth(&mut draw);
    }
    hints
}

/// The units that take the colour buffer the draw goes into, each pixel at its own place.
fn own_pixel_units(draw: &mut Draw<'_>) -> u32 {
    let regs = draw.regs;
    let target = regs.framebuffer.framebuffer();
    let address = target.color_buffer_physical_address();
    // (A target that is turned over is not laid out as a texture of its memory is.)
    if address.is_null() || target.is_flipped() || regs.framebuffer.is_shadow_rendering() {
        return 0;
    }
    let textures = regs.texturing.textures();
    let mut units = 0;
    for unit in bits(sampled_units(regs)).filter(|&unit| textures[unit].config.physical_address() == address) {
        let texture = textures[unit].config;
        if unit == 0 && texture.texture_type() != TextureType::TEXTURE_2D
            || (texture.width(), texture.height()) != (target.width(), target.height())
        {
            // It takes the buffer some other way: none is told of.
            return 0;
        }
        units |= 1 << unit;
    }
    if units != 0 && reads_own_pixels(draw, units) { units } else { 0 }
}

/// Units that read the same small texture a step apart: a filter of one draw.
fn texel_step_units(draw: &mut Draw<'_>) -> u32 {
    let regs = draw.regs;
    let textures = regs.texturing.textures();
    let sampled = sampled_units(regs);
    let mut filter = MultiUnitFilter {
        vertices: draw.count(),
        units: [0, 1, 2].map(|unit| {
            let texture = textures[unit].config;
            FilterUnit {
                enabled: sampled >> unit & 1 != 0,
                is_2d: texture.texture_type() == TextureType::TEXTURE_2D,
                linear_filter: (texture.min_filter(), texture.mag_filter())
                    == (TextureFilter::LINEAR, TextureFilter::LINEAR),
                addr: texture.physical_address(),
                width: texture.width(),
                height: texture.height(),
                format: textures[unit].format.0,
                texels: [[0.0; 2]; 6],
            }
        }),
    };
    // Before any vertex is shaded.
    let candidates = filter.candidates();
    if candidates == 0 {
        return 0;
    }
    let Some(vertices) = draw.flat_quad() else { return 0 };
    for unit in bits(candidates) {
        let to = &mut filter.units[unit];
        for (texel, vertex) in to.texels.iter_mut().zip(vertices) {
            let [x, y] = coordinates(regs, vertex, unit);
            *texel = [x * to.width as f32, y * to.height as f32];
        }
    }
    filter.detect()
}

/// The unit that a tap of a blur of several draws reads.
fn blur_tap_units(draw: &mut Draw<'_>, blur: &mut BlurTapDetector) -> u32 {
    let regs = draw.regs;
    let (target, merger) = (regs.framebuffer.framebuffer(), regs.framebuffer.output_merger());
    let into =
        BlurBuffer { addr: target.color_buffer_physical_address(), width: target.width(), height: target.height() };
    let sampled = sampled_units(regs);
    let mut tap = || {
        if regs.framebuffer.is_shadow_rendering()
            || into.addr.is_null()
            || !into.is_small()
            || merger.depth_test_enable()
            || merger.depth_write_enable()
            || !merger.alphablend_enable()
            || !sampled.is_power_of_two()
        {
            return None;
        }
        let unit = sampled.trailing_zeros() as usize;
        let texture = regs.texturing.textures()[unit];
        let source = BlurBuffer {
            addr: texture.config.physical_address(),
            width: texture.config.width(),
            height: texture.config.height(),
        };
        if unit == 0 && texture.config.texture_type() != TextureType::TEXTURE_2D
            || source.addr.is_null()
            || !source.is_small()
        {
            return None;
        }
        let (mut positions, mut texels) = ([[0.0; 2]; 6], [[0.0; 2]; 6]);
        let vertices = draw.flat_quad()?;
        for (index, vertex) in vertices.iter().enumerate() {
            positions[index] = target_pixel(&regs.rasterizer, vertex);
            let [x, y] = coordinates(regs, vertex, unit);
            texels[index] = [x * source.width as f32, y * source.height as f32];
        }
        Some((source, texture.format, positions, texels, vertices.len()))
    };
    let Some((source, format, positions, texels, count)) = tap() else {
        blur.reset();
        return 0;
    };
    let [width, height] = viewport_size(&regs.rasterizer).map(f32::abs);
    let is_step = blur.note_draw(&TapDraw {
        target: into,
        source,
        source_format: format.0,
        viewport: (width, height),
        positions: &positions[..count],
        texels: &texels[..count],
    });
    if is_step { sampled } else { 0 }
}

/// Bit per triangle of a flat draw that covers no pixel on the console, and whether none does.
fn subpixel_cull(draw: &mut Draw<'_>) -> (u64, bool) {
    let regs = draw.regs;
    if !is_list(regs.pipeline.triangle_topology())
        || !draw.count().is_multiple_of(3)
        || !regs.lighting.disable()
        || regs.framebuffer.output_merger().depth_test_enable()
        || regs.framebuffer.is_shadow_rendering()
        || !draw.can_shade(3..=SubpixelCull::MAX_VERTICES as u32)
    {
        return (0, false);
    }
    let mut vertices = [[0.0; 3]; SubpixelCull::MAX_VERTICES];
    let count = draw.count();
    for (index, to) in vertices[..count].iter_mut().enumerate() {
        let vertex = draw.vertex(index);
        let w = vertex.position[3].get();
        if !(w > 0.0) {
            return (0, false);
        }
        let [x, y] = target_pixel(&regs.rasterizer, &vertex);
        *to = [x, y, w];
    }
    SubpixelCull::cull(&vertices[..count])
}

/// The part of each texture in `first..last` that a quad reads.
fn texel_bounds(draw: &mut Draw<'_>, (first, last): (PAddr, PAddr)) -> [Option<[f32; 4]>; 3] {
    let regs = draw.regs;
    let textures = regs.texturing.textures();
    let mut bounds = [0, 1, 2].map(|unit| {
        let texture = textures[unit];
        (texture.enabled
            && (first..last).contains(&texture.config.physical_address())
            && (unit != 0 || texture.config.texture_type() == TextureType::TEXTURE_2D))
            .then_some([f32::MAX, f32::MAX, f32::MIN, f32::MIN])
    });
    if bounds == [None; 3] || !draw.can_shade(QUAD) {
        return [None; 3];
    }
    // What a pixel of a triangle takes lies between what its vertices take, with all of them in front of the viewer; and
    // coordinates within the texture are not wrapped, mirrored or clamped anywhere else.
    for index in 0..draw.count() {
        let vertex = draw.vertex(index);
        if !(vertex.position[3].get() > 0.0) {
            return [None; 3];
        }
        for (unit, bounds) in bounds.iter_mut().enumerate() {
            let Some([x0, y0, x1, y1]) = *bounds else { continue };
            let [s, t] = coordinates(regs, &vertex, unit);
            *bounds = ((0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t)).then(|| {
                let (x, y) = (s * textures[unit].config.width() as f32, t * textures[unit].config.height() as f32);
                [x0.min(x), y0.min(y), x1.max(x), y1.max(y)]
            });
        }
    }
    bounds
}

/// The one colour that all vertices of a quad have.
fn vertex_colour(draw: &mut Draw<'_>) -> Option<[u8; 4]> {
    if !draw.can_shade(QUAD) {
        return None;
    }
    // As the host's vertex shader takes it: its size, no more than one.
    let colour = draw.vertex(0).colour;
    // The fragment shader rounds it to a byte: only where it is well away from halfway between two, so that the GPU's
    // interpolation cannot tip it.
    let scaled = colour.map(|value| value.get() * 255.0);
    if !scaled.iter().all(|value| (value - value.round()).abs() <= 0.25)
        || (1..draw.count()).any(|index| draw.vertex(index).colour != colour)
    {
        return None;
    }
    Some(scaled.map(|value| value.round() as u8))
}

/// The one depth that a quad leaves, if it is 0 or 1.
fn vertex_depth(draw: &mut Draw<'_>) -> Option<f32> {
    let regs = &draw.regs.rasterizer;
    if regs.depthmap_enable() == DepthBuffering::W_BUFFERING || !draw.can_shade(QUAD) {
        return None;
    }
    // As the fragment shader and the viewport's depth range work it out: z/w times the scale plus the offset.
    let scale = F24::from_raw(regs.viewport_depth_range()).get();
    let offset = F24::from_raw(regs.viewport_depth_near_plane()).get();
    let mut depth = None;
    for index in 0..draw.count() {
        let [_, _, z, w] = draw.vertex(index).position.map(F24::get);
        let own = z / w * scale + offset;
        // Only the two depths that every format and every way of working it out hold exactly: a clear then writes the very
        // bits the draw would.
        if !(w > 0.0) || (own != 0.0 && own != 1.0) || depth.is_some_and(|depth| depth != own) {
            return None;
        }
        depth = Some(own);
    }
    depth
}

/// `None` if the draw is not small or its position is not known.
pub fn small_draw_box(memory: &GuestMemory, pica: &mut PicaState, indexed: bool, wide: bool) -> Option<DrawBox> {
    Draw::new(memory, pica, &mut Interpreter, indexed).bounds(wide)
}
/// How much of the viewport the box around a small draw takes up. All of it if that is not known.
pub fn small_draw_viewport_share(memory: &GuestMemory, pica: &mut PicaState, indexed: bool) -> f32 {
    small_draw_box(memory, pica, indexed, true).map_or(1.0, |DrawBox { left, right, bottom, top, .. }| {
        if right > left && top > bottom { (right - left) * (top - bottom) / 4.0 } else { 0.0 }
    })
}
/// Whether the draw is several quads without perspective that each fill the screen. Shades them until one does not.
pub(crate) fn is_full_screen_quads(memory: &GuestMemory, pica: &mut PicaState, indexed: bool) -> bool {
    use crate::wide_screen::{MAX_MULTI_QUAD_VERTICES, MultiQuad, may_be_multi_quad};
    let mut engine = Interpreter;
    let mut draw = Draw::new(memory, pica, &mut engine, indexed);
    if !may_be_multi_quad(draw.regs) || !draw.can_shade(6..=MAX_MULTI_QUAD_VERTICES) {
        return false;
    }
    let mut quads = MultiQuad::default();
    (0..draw.count() / 6)
        .all(|quad| quads.add(std::array::from_fn(|index| draw.vertex(quad * 6 + index).position.map(F24::get))))
        && quads.covers_viewport()
}
/// Over what the rasterizer is given of each vertex. For `list_repeat`, which asks it of small draws without geometry
/// shader only, while the assembler is empty.
pub(crate) fn small_draw_outputs(memory: &GuestMemory, pica: &mut PicaState, indexed: bool) -> Option<u64> {
    let mut engine = Interpreter;
    let mut draw = Draw::new(memory, pica, &mut engine, indexed);
    let regs = draw.regs;
    let mut hash = 0;
    draw.for_outputs(|output| {
        hash = hash_combine(hash, hash_struct(&OutputVertex::new(&regs.rasterizer, output)));
    })
    .then_some(hash)
}
/// The least and greatest of the texture coordinates that a small draw gives in a set (0 to 2). For `list_repeat`.
pub(crate) fn small_draw_texture_span(
    memory: &GuestMemory,
    pica: &mut PicaState,
    indexed: bool,
    set: usize,
) -> Option<([f32; 2], [f32; 2])> {
    let mut engine = Interpreter;
    let mut draw = Draw::new(memory, pica, &mut engine, indexed);
    if set > 2 || !draw.can_shade(1..=6) {
        return None;
    }
    let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
    for index in 0..draw.count() {
        let vertex = draw.vertex(index);
        let at = [vertex.tc0, vertex.tc1, vertex.tc2][set].map(F24::get);
        if !at.iter().all(|value| value.is_finite()) {
            return None;
        }
        for axis in 0..2 {
            (low[axis], high[axis]) = (low[axis].min(at[axis]), high[axis].max(at[axis]));
        }
    }
    Some((low, high))
}

/// For profiling: says what a draw would have covered that the rasterizer left out because its pipeline was not ready, if
/// `debug.azahar.left_out` asks for it.
pub fn log_left_out_draw(memory: &GuestMemory, pica: &mut PicaState, indexed: bool, left: &LeftOutDraw) {
    static WANTED: LazyLock<bool> = LazyLock::new(|| {
        diagnostics::property("debug.azahar.left_out").is_some_and(|value| !matches!(&*value, "" | "0"))
    });
    if *WANTED {
        log::info!(target: "HW.GPU", "{}", left_out_draw(memory, pica, indexed, left));
    }
}
fn left_out_draw(memory: &GuestMemory, pica: &mut PicaState, indexed: bool, left: &LeftOutDraw) -> String {
    let mut engine = Interpreter;
    let mut draw = Draw::new(memory, pica, &mut engine, indexed);
    let regs = draw.regs;
    let size @ [width, height] = viewport_size(&regs.rasterizer);
    // Its triangles as far as they face the viewer and lie within the viewport and the depth range. What other draws hide of
    // them counts: a shader that discards or writes depth is run for those pixels too.
    let (mut area, mut triangles) = (0.0, 0);
    let shaded = draw.for_drawn_triangles(0x10000, |shape| {
        let inside = cover::inside_box(shape, [0.0; 2], size);
        if inside.len() >= 3 {
            area += f64::from(cover::signed_area(&inside).abs());
            triangles += 1;
        }
        true
    });
    let share = if width * height > 0.0 { area / (f64::from(width) * f64::from(height)) * 100.0 } else { 0.0 };
    let texturing = &regs.texturing;
    let stages = texturing.tev_stages().into_iter().filter(|stage| !passes_on(stage, TevSource::PREVIOUS)).count();
    let units = texturing.textures().iter().rev().fold(0, |units, texture| units << 1 | u32::from(texture.enabled));
    let merger = regs.framebuffer.output_merger();
    let lit = !regs.lighting.disable();
    let of_light = |value: u32| if lit { value } else { 0 };
    let config = regs.lighting.config0();
    format!(
        "Left out: frame {} pipeline {:016X} why {} target {:08X} viewport {width:.0}x{height:.0} vertices {} triangles \
         {triangles} area {area:.0} share {share:.2} known {} | lit {} lights {} lconfig {} bump {} | stages {stages} units \
         {units} t0type {} proctex {} fog {} atest {} blend {} dtest {} dwrite {} shadow {} gs {}",
        left.frame,
        left.pipeline,
        left.why,
        regs.framebuffer.framebuffer().color_buffer_physical_address().0,
        regs.pipeline.num_vertices(),
        u32::from(shaded),
        u32::from(lit),
        of_light(regs.lighting.max_light_index() + 1),
        of_light(config.config().0),
        of_light(config.bump_mode().0),
        texturing.texture0().texture_type().0,
        u32::from(texturing.main_config().texture3_enable()),
        texturing.fog_mode().0,
        if merger.alpha_test().enable() { merger.alpha_test().func().0 + 1 } else { 0 },
        u32::from(merger.alphablend_enable()),
        u32::from(merger.depth_test_enable()),
        u32::from(merger.depth_write_enable()),
        u32::from(regs.framebuffer.is_shadow_rendering()),
        u32::from(regs.pipeline.use_gs() != UseGs::NO),
    )
}
