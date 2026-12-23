// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! One draw, from the registers to the commands.

use super::VulkanRasterizer;
use super::textures::{OwnTarget, is_cube};
use super::vertices::{software_layout, upload_size};
use crate::Gfx;
use crate::clear_substitution::{DepthClear, constant_colour, draw_as_clear, draw_as_depth_clear};
use crate::depth_first::{DepthFirstPipelines, HeldDraw};
use crate::disk_cache::{FragmentOptions, VertexShader};
use crate::pipelines::{
    BuildFor, DepthStencil, DynamicState, PipelineCache, Rasterization, Shader, StaticPipelineState,
};
use crate::render_pass::PassKey;

use ash::vk;
use bytemuck::Zeroable;
use cal3ds_api::PAddr;
use cal3ds_common::logging::{Experiment, diagnostics};
use cal3ds_common::math::Rect;
use cal3ds_common::{checked_gpu_side, hitch_tracker};
use cal3ds_pica::accelerated::{HardwareVertex, VertexArrayInfo, analyze_vertex_array, index_range};
use cal3ds_pica::draw_facts::sampled_units;
use cal3ds_pica::fs_config::{FsConfig, viewport_depth_range};
use cal3ds_pica::rasterizer::{DrawHints, LeftOutDraw};
use cal3ds_pica::regs::{
    BlendEquation, BlendFactor, CompareFunc, DepthFormat, FragmentOperationMode, GsMode, LogicOp, RegsInternal,
    ScissorMode, StencilAction, TriangleTopology, UseGs,
};
use cal3ds_pica::wide_screen::flat_snap_half_height;
use cal3ds_pica::{PicaState, frame_state};
use cal3ds_video::Runtime;
use cal3ds_video::cache::DrawTarget;
use cal3ds_video::runtime::CachedSurface;
use cal3ds_video::surface::PixelFormat;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

const LOG: &str = super::LOG;

/// A stage's shader. The pipeline cache finds shaders by hash among those that somebody has, so it is kept.
#[derive(Clone, Default)]
pub(super) struct Chosen {
    pub hash: u64,
    /// `None` for a stage that is left out.
    #[expect(dead_code, reason = "kept for the pipeline cache")]
    pub shader: Option<Arc<Shader>>,
}
impl From<Arc<Shader>> for Chosen {
    fn from(shader: Arc<Shader>) -> Self {
        Self { hash: shader.hash, shader: Some(shader) }
    }
}
/// Places in [`StaticPipelineState::shaders`].
pub(super) const VS: usize = 0;
pub(super) const GS: usize = 1;
pub(super) const FS: usize = 2;

/// What `depth_first` goes by for a draw: whether its depth can be drawn first, and whether it ends a run of draws held
/// back for that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DepthFirstFacts {
    /// Done unless switched off, with this driver.
    pub by_default: bool,
    pub eligible: bool,
    pub ends_run: bool,
    /// Writes depth where it lets what is below show (blended, or without all the channels): a solid draw behind it that
    /// comes after it is not seen, and yet its depth, drawn first, would turn away what was drawn before both and shows
    /// through.
    pub veils: bool,
    pub host_scissor: bool,
}

/// The draw that is being made.
pub(super) struct DrawState {
    pub state: StaticPipelineState,
    pub dynamic: DynamicState,
    pub pass: PassKey,
    /// Their hashes are in `state`.
    pub chosen: [Chosen; 3],
    /// Buffers and offsets of the bindings.
    pub vertex_buffers: Vec<(vk::Buffer, u64)>,
    pub index: Option<(vk::Buffer, u64, vk::IndexType)>,
    /// What it reads where the game has it, and the tick that was given for it.
    pub in_place: Vec<(PAddr, u32, u64)>,
    /// Texture units: see `FragmentOptions`.
    pub rows_from_top: u32,
    pub own_pixel: u32,
    pub options: FragmentOptions,
    /// All the images it samples, if they are known.
    pub reads: Vec<vk::Image>,
    pub reads_known: bool,
    /// The source of its vertex shader is still being written.
    pub vs_pending: bool,
    pub target: Option<DrawTarget>,
    /// The first vertex that was uploaded.
    pub first_vertex: u32,
    pub facts: DepthFirstFacts,
}
impl DrawState {
    pub fn new(depth_first_by_default: bool) -> Self {
        Self {
            state: Zeroable::zeroed(),
            dynamic: Default::default(),
            pass: PassKey::new(PixelFormat::Invalid, PixelFormat::Invalid, 1),
            chosen: Default::default(),
            vertex_buffers: Vec::new(),
            index: None,
            in_place: Vec::new(),
            rows_from_top: 0,
            own_pixel: 0,
            options: Default::default(),
            reads: Vec::new(),
            reads_known: false,
            vs_pending: false,
            target: None,
            first_vertex: 0,
            facts: DepthFirstFacts { by_default: depth_first_by_default, ..Default::default() },
        }
    }
    pub fn choose(&mut self, stage: usize, shader: Chosen) {
        self.state.shaders[stage] = shader.hash;
        self.chosen[stage] = shader;
    }
}

/// What was worked out for a draw, for the draws that have the same registers: most of a frame's draws come again in the
/// next.
#[derive(Default)]
pub(super) struct DrawSites {
    all: Vec<Option<Site>>,
    current: Option<usize>,
    /// The current one was there before this draw.
    pub is_known: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct SiteKey {
    shaping: u64,
    code: u64,
    swizzle: u64,
    /// Of the pipeline cache, which has other shaders for another title.
    generation: u64,
    wide: bool,
}
pub(super) struct Site {
    key: SiteKey,
    vs: Option<Chosen>,
    gs: Option<Chosen>,
    fs: Option<(FragmentOptions, Arc<Shader>)>,
    /// The first and the last vertex.
    range: (u32, u32),
    /// The indices with that range are read in place, and no write to such data was seen since this generation of
    /// `InPlaceWatch`.
    pub range_since: Option<u64>,
}
impl DrawSites {
    const BITS: u32 = 12;

    fn look_up(&mut self, key: SiteKey) {
        self.all.resize_with(1 << Self::BITS, || None);
        let mixed = key.shaping
            ^ key.code.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ key.swizzle.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        let slot = (mixed.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> (64 - Self::BITS)) as usize;
        self.current = Some(slot);
        self.is_known = self.all[slot].as_ref().is_some_and(|site| site.key == key);
        if !self.is_known {
            self.all[slot] = Some(Site { key, vs: None, gs: None, fs: None, range: (0, 0), range_since: None });
        }
    }
    pub fn leave(&mut self) {
        (self.current, self.is_known) = (None, false);
    }
    /// `None` for a draw whose vertices the CPU shades.
    pub fn current_mut(&mut self) -> Option<&mut Site> {
        self.all[self.current?].as_mut()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TargetKey {
    colour: PAddr,
    depth: PAddr,
    width: u32,
    height: u32,
    formats: [u32; 2],
}
impl TargetKey {
    fn of(regs: &RegsInternal) -> Self {
        let regs = regs.framebuffer.framebuffer();
        Self {
            colour: regs.color_buffer_physical_address(),
            depth: regs.depth_buffer_physical_address(),
            width: regs.width(),
            height: regs.height(),
            formats: [regs.color_format().0, regs.depth_format().0],
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct BoundTarget {
    key: TargetKey,
    colour: bool,
    depth: bool,
}
/// What was drawn to.
#[derive(Default)]
pub(super) struct Targets {
    /// The target of the last draw, with the attachments that were bound.
    pub bound: Option<BoundTarget>,
    /// The last frame in which each was drawn to, and the last one before that.
    uses: HashMap<PAddr, (u64, u64)>,
    frame: u64,
    /// The target is drawn anew every few frames.
    pub is_redrawn: bool,
}
impl Targets {
    fn note(&mut self, key: &TargetKey, is_same: bool, frame: u64) {
        if is_same && self.frame == frame {
            return;
        }
        let addr = if key.colour.0 != 0 { key.colour } else { key.depth };
        let (last, before) = self.uses.entry(addr).or_default();
        if *last != frame {
            (*before, *last) = (*last, frame);
        }
        // Drawn to a few frames ago too: a game at 20 frames a second draws every third.
        self.is_redrawn = *before != 0 && frame - *before <= 4;
        self.frame = frame;
    }
}

/// How a draw ended.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Handed over, or done as a clear.
    Drawn,
    /// It has no pixels.
    Empty,
    /// Taken and not drawn: the target lacks it.
    LeftOut,
    /// The caller is to shade its vertices, and it comes back.
    ShadeOnCpu,
}
/// What a draw does to its target.
#[derive(Clone, Copy)]
struct Writes {
    is_shadow: bool,
    /// By its masks, whether or not there is an attachment.
    colour: bool,
    depth: bool,
    needs_colour: bool,
    needs_depth: bool,
}

/// The part of the rectangle that a scissor leaves. Empty if there is none, and never inside out.
fn within(draw: Rect<u32>, scissor: Rect<i32>) -> Rect<u32> {
    let left = scissor.left.max(draw.left as i32);
    let bottom = scissor.bottom.max(draw.bottom as i32);
    Rect {
        left: left as u32,
        right: scissor.right.min(draw.right as i32).max(left) as u32,
        bottom: bottom as u32,
        top: scissor.top.min(draw.top as i32).max(bottom) as u32,
    }
}

/// The configuration that the fragment shader of a draw is made of, as `DiskCache::fragment_shader` works it out.
pub(super) fn fragment_config(regs: &RegsInternal, options: &FragmentOptions) -> FsConfig {
    let mut config = FsConfig::new(regs);
    config.lighting.fold_flat_tables(options.flat_zero, options.flat_one);
    config.framebuffer.set_depth_from_viewport(options.depth_from_viewport);
    config.texture.set_rows_from_top(options.rows_from_top);
    config.texture.set_own_pixel(options.own_pixel);
    config.texture.set_hardware_lod(options.hardware_lod);
    if options.host_scissor && config.framebuffer.scissor_test_mode() == ScissorMode::INCLUDE {
        config.framebuffer.set_scissor_test_mode(ScissorMode::DISABLED);
    }
    if options.color_unused {
        config.keep_depth_only();
    }
    config
}

/// `debug.azahar.left_out`: a line for each draw that waits for a pipeline.
pub(super) fn logs_waiting_draws() -> bool {
    static WANTED: LazyLock<bool> = LazyLock::new(|| {
        diagnostics::property("debug.azahar.left_out").is_some_and(|value| !value.is_empty() && value != "0")
    });
    *WANTED
}

/// Whether the draw reads the buffer that it goes into, as far as its registers tell.
fn samples_target(regs: &RegsInternal, target: &TargetKey) -> bool {
    let units = sampled_units(regs);
    if units & 1 != 0 && is_cube(regs) {
        return true;
    }
    // At the most four bytes a pixel, of the buffer and of a texture.
    let range = |addr: PAddr, width: u32, height: u32| {
        let start = u64::from(addr.0);
        start..start + u64::from(width) * u64::from(height) * 4
    };
    let written = range(target.colour, target.width, target.height);
    regs.texturing.textures().iter().enumerate().filter(|(unit, _)| units >> unit & 1 != 0).any(|(_, texture)| {
        let read = range(texture.config.physical_address(), texture.config.width(), texture.config.height());
        read.start < written.end && read.end > written.start
    })
}

fn passes_always(is_on: bool, func: CompareFunc) -> bool {
    !is_on || func == CompareFunc::ALWAYS
}
/// Every fragment of the draw is written: no test or scissor leaves any out.
fn writes_all(regs: &RegsInternal) -> bool {
    let merger = regs.framebuffer.output_merger();
    let alpha = merger.alpha_test();
    merger.fragment_operation_mode() == FragmentOperationMode::DEFAULT
        && passes_always(alpha.enable(), alpha.func())
        && passes_always(merger.depth_test_enable(), merger.depth_test_func())
        && regs.rasterizer.scissor_test().mode() != ScissorMode::EXCLUDE
}
/// Whether the stencil a draw leaves is one value: the reference, where every fragment replaces all of its bits.
fn one_stencil_left(regs: &RegsInternal) -> Option<u8> {
    let stencil = regs.framebuffer.output_merger().stencil_test();
    if !regs.framebuffer.has_stencil() {
        return Some(0);
    }
    let replaces_all = stencil.enable()
        && stencil.func() == CompareFunc::ALWAYS
        && stencil.action_depth_pass() == StencilAction::REPLACE
        && stencil.write_mask() == 0xFF;
    replaces_all.then(|| stencil.reference_value() as u8)
}

impl VulkanRasterizer {
    /// A draw whose vertices the GPU can shade. `false` if the caller has to.
    pub(super) fn accelerate(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        if hints.subpixel_all_culled {
            frame_state::line(|| "  vk draw culled: all flat 2D triangles miss 1x pixel centers".into());
            return true;
        }
        let regs = &pica.regs.internal;
        self.note_texel_steps(regs, hints);
        let topology = regs.pipeline.triangle_topology();
        if regs.pipeline.use_gs() != UseGs::NO
            && (regs.pipeline.gs_config().mode() != GsMode::POINT || topology != TriangleTopology::SHADER)
        {
            return false;
        }
        self.set_topology(topology);
        let features = &self.runtime.gfx.device.features;
        if topology == TriangleTopology::FAN && !features.triangle_fan {
            log::debug!(target: LOG, "Skipping accelerated draw with unsupported triangle fan topology");
            return false;
        }
        let stride_alignment = features.vertex_stride_alignment;

        // Vertex data setup might involve scheduler flushes so perform it early to avoid invalidating our state in the
        // middle of the draw.
        self.sites.look_up(SiteKey {
            shaping: self.uniforms.shaping_hash(pica),
            code: pica.vs.program_hash(),
            swizzle: pica.vs.swizzle_hash(),
            generation: self.pipelines.generation(),
            wide: pica.draws_wide,
        });
        let Some(info) = self.vertex_range(pica, indexed, stride_alignment) else {
            // Do not draw anything if the vertex array is invalid.
            return true;
        };
        let regs = &pica.regs.internal.pipeline;
        let indices = if indexed { u64::from(regs.num_vertices()) * 2 } else { 0 };
        let size = upload_size(regs, &info, stride_alignment.max(1)).max(indices);
        if size > self.stream.size() {
            // More than can be uploaded at all. The CPU reads each vertex from where it is.
            log::warn!(target: LOG, "{size} bytes of vertices or indices for one draw");
            return false;
        }
        self.draw.first_vertex = info.min;
        self.set_up_vertices(pica, &info);
        self.choose_vertex_shader(pica)
            && self.choose_geometry_shader(&pica.regs.internal)
            && self.draw(pica, Some(indexed), hints)
    }
    /// The draw of the vertices in `batch`.
    pub(super) fn draw_batch(&mut self, pica: &mut PicaState, hints: &DrawHints) {
        if self.batch.is_empty() {
            if self.waiting.leave_cpu_draw() && logs_waiting_draws() {
                log::info!(target: LOG, "Waiting draws' triangles: frame {}, none left to draw", self.frame);
            }
            return;
        }
        self.set_topology(TriangleTopology::LIST);
        self.draw.state.vertex = software_layout();
        self.draw.in_place.clear();
        let vs = self.pipelines.disk.trivial_vertex_shader(pica.draws_wide);
        self.draw.choose(VS, vs.into());
        self.draw.choose(GS, Chosen::default());
        // Takes over the registers that were written, before `sync` forgets which.
        self.uniforms.shaping_hash(pica);
        self.draw(pica, None, hints);
        self.waiting.leave_cpu_draw();
    }

    fn set_topology(&mut self, topology: TriangleTopology) {
        let mut raster = self.draw.state.raster();
        raster.set_topology(topology.0);
        self.draw.state.rasterization = raster.0;
    }
    /// The buffers a filter reads are remembered where surfaces are made.
    fn note_texel_steps(&mut self, regs: &RegsInternal, hints: &DrawHints) {
        if hints.texel_step_units == 0 {
            return;
        }
        let target = TargetKey::of(regs);
        for (unit, texture) in regs.texturing.textures().iter().enumerate() {
            if hints.texel_step_units >> unit & 1 == 0 {
                continue;
            }
            let (addr, width, height) =
                (texture.config.physical_address(), texture.config.width(), texture.config.height());
            if hints.native_blur_target {
                let dest = (target.colour, target.width, target.height);
                self.cache.note_native_blur_target((addr, width, height), dest);
            } else {
                self.cache.note_texel_stepped(addr, width, height);
            }
        }
    }

    /// The vertices the draw uses. `None` if there is nothing to draw.
    ///
    /// The range of the indices is worked out by reading them all. A draw in a state seen before, whose indices were read in
    /// place then and have not been written since (the cache's own writing back included: that ends their being read in
    /// place), has the range it had.
    fn vertex_range(&mut self, pica: &PicaState, indexed: bool, stride_alignment: u32) -> Option<VertexArrayInfo> {
        let regs = &pica.regs.internal.pipeline;
        if indexed {
            let (addr, len) = index_range(regs);
            self.settle_for_write_back(addr, len);
            let known = self.sites.current_mut().map(|site| (site.range, site.range_since));
            if let Some(((min, max), Some(since))) = known {
                self.cache.flush(&mut self.runtime, addr, len);
                if self.in_place.lock().generation() == since {
                    return VertexArrayInfo::of_range(regs, min, max, stride_alignment);
                }
            }
        }
        let flush = |addr, len| self.cache.flush(&mut self.runtime, addr, len);
        let info = analyze_vertex_array(&self.memory, regs, indexed, stride_alignment, flush);
        if let Some(site) = self.sites.current_mut() {
            site.range_since = None;
            site.range = info.map_or((0, 0), |info| (info.min, info.max));
        }
        info
    }

    fn choose_vertex_shader(&mut self, pica: &mut PicaState) -> bool {
        let vertices = pica.regs.internal.pipeline.num_vertices();
        let known = self.sites.current_mut().and_then(|site| site.vs.clone());
        if let Some(known) = known {
            self.draw.choose(VS, known);
            self.draw.vs_pending = self.is_pending_by_turn(vertices);
            return true;
        }
        // With shaders compiled in the background the source of a new vertex shader is written there too. Until it is, the
        // draw goes on to be put together (its fragment shader is asked for meanwhile) and is then treated as one whose
        // pipeline is not built.
        let layout = self.draw.state.vertex;
        match self.pipelines.disk.vertex_shader(pica, &layout, pica.draws_wide, self.asynchronous) {
            VertexShader::Ready(shader) => {
                let chosen = Chosen::from(shader);
                if let Some(site) = self.sites.current_mut() {
                    site.vs = Some(chosen.clone());
                }
                self.draw.choose(VS, chosen);
                self.draw.vs_pending = self.is_pending_by_turn(vertices);
                true
            }
            VertexShader::Pending => {
                self.draw.vs_pending = true;
                self.log_pending_vertex_shader(pica);
                true
            }
            VertexShader::Unusable => false,
        }
    }
    /// For tests on a device: vertex shaders count as not written yet, in two frames of 64.
    fn is_pending_by_turn(&self, vertices: u32) -> bool {
        let is_small = vertices <= 6;
        Experiment::VertexSourcesPendingByTurns.on()
            && self.frame % 64 < 2
            && (is_small || !Experiment::PendingByTurnsSmallOnly.on())
            && (!is_small || !Experiment::PendingByTurnsLargeOnly.on())
            && (vertices <= 24 || !Experiment::PendingByTurnsUpTo24.on())
    }
    fn log_pending_vertex_shader(&self, pica: &mut PicaState) {
        if !logs_waiting_draws() {
            return;
        }
        let regs = &pica.regs.internal;
        let (entry, bools, vertices) = (regs.vs.main_offset(), regs.vs.bool_uniforms(), regs.pipeline.num_vertices());
        let reached = pica.vs.reached(entry);
        let (program, swizzle) = (pica.vs.program_hash(), pica.vs.swizzle_hash());
        log::info!(
            target: LOG,
            "VS pending: frame {} program {program:016X} of {} words, swizzle {swizzle:016X} of {} words, entry {entry:03X}, bools \
             {bools:04X} of which tested {:04X} with {:04X}, {vertices} vertices; as far as it is run: code {:016X}, \
             descriptors {:016X}",
            self.frame,
            pica.vs.program_len,
            pica.vs.swizzle_len,
            reached.tested_bools,
            bools as u16 & reached.tested_bools,
            reached.code_hash,
            reached.swizzle_hash
        );
    }
    pub(super) fn log_waiting_draw(&self, regs: &RegsInternal, waits_for: &str, outcome: &str) {
        if !logs_waiting_draws() {
            return;
        }
        let (target, merger) = (TargetKey::of(regs), regs.framebuffer.output_merger());
        log::info!(
            target: LOG,
            "Waiting draw: frame {} for {waits_for}: {outcome} | {} vertices, target {:08X} {}x{}, blend {} ({} {}), \
             depth write {}, pipeline {:016X} fs {:016X}",
            self.frame,
            regs.pipeline.num_vertices(),
            target.colour.0,
            target.width,
            target.height,
            u32::from(merger.alphablend_enable()),
            merger.alpha_blending().factor_source_rgb().0,
            merger.alpha_blending().factor_dest_rgb().0,
            u32::from(merger.depth_write_enable()),
            self.draw.state.hash64(),
            self.draw.chosen[FS].hash
        );
    }
    fn choose_geometry_shader(&mut self, regs: &RegsInternal) -> bool {
        if regs.pipeline.use_gs() != UseGs::NO {
            log::error!(target: LOG, "Accelerate draw doesn't support geometry shader");
            return false;
        }
        // The shader that puts quaternions right is only there for lighting per fragment, which needs proper ones. It is
        // not needed either if fragments know their barycentric coordinates, but the pipeline cache decides that: what it
        // stores says which it would be.
        if regs.lighting.disable() {
            self.draw.choose(GS, Chosen::default());
            return true;
        }
        let known = self.sites.current_mut().and_then(|site| site.gs.clone());
        let chosen = known.unwrap_or_else(|| match self.pipelines.disk.geometry_shader(regs) {
            Some((hash, shader)) => Chosen { hash, shader },
            None => Chosen::default(),
        });
        if let Some(site) = self.sites.current_mut() {
            site.gs = Some(chosen.clone());
        }
        self.draw.choose(GS, chosen);
        true
    }
    fn choose_fragment_shader(&mut self, regs: &RegsInternal, options: FragmentOptions) {
        self.draw.options = options;
        let known = self.sites.current_mut().and_then(|site| site.fs.clone());
        let shader = match known {
            Some((of, shader)) if of == options => shader,
            _ => {
                let shader = self.pipelines.disk.fragment_shader(regs, &options);
                if let Some(site) = self.sites.current_mut() {
                    site.fs = Some((options, shader.clone()));
                }
                shader
            }
        };
        self.draw.choose(FS, shader.into());
    }

    /// The part of the state that the registers say.
    fn sync_state(&mut self, pica: &mut PicaState) {
        // No shader reads the scale.
        self.uniforms.sync(pica, 1);
        let regs = &pica.regs.internal;
        let (framebuffer, merger) = (regs.framebuffer.framebuffer(), regs.framebuffer.output_merger());
        let emulated = self.pipelines.blend_emulation(regs);
        let (state, dynamic) = (&mut self.draw.state, &mut self.draw.dynamic);

        let mut raster: Rasterization = state.raster();
        raster.set_cull_mode(regs.rasterizer.cull_mode().0);
        raster.set_flipped(framebuffer.is_flipped().into());
        state.rasterization = raster.0;

        let blending = merger.alpha_blending();
        let mut blend = state.blend();
        blend.set_color_equation(blending.blend_equation_rgb().0);
        blend.set_alpha_equation(blending.blend_equation_a().0);
        blend.set_src_color(blending.factor_source_rgb().0);
        blend.set_dst_color(blending.factor_dest_rgb().0);
        blend.set_src_alpha(blending.factor_source_a().0);
        blend.set_dst_alpha(blending.factor_dest_a().0);
        blend.set_color_emulated(emulated[0].into());
        blend.set_alpha_emulated(emulated[1].into());
        state.blend = blend.0;
        state.blend_enable = merger.alphablend_enable().into();
        state.logic_op = merger.logic_op().0;
        let writes_colour = framebuffer.allow_color_write() != 0;
        state.color_write_mask = if writes_colour { merger.depth_color_mask() >> 8 & 0xF } else { 0 };
        dynamic.blend_color = merger.blend_const().0[0];

        let stencil = merger.stencil_test();
        let may_write = framebuffer.allow_depth_stencil_write() != 0;
        let mut depth = DepthStencil::default();
        depth.set_stencil_test((stencil.enable() && framebuffer.depth_format() == DepthFormat::D24S8).into());
        depth.set_stencil_fail(stencil.action_stencil_fail().0);
        depth.set_stencil_pass(stencil.action_depth_pass().0);
        depth.set_stencil_depth_fail(stencil.action_depth_fail().0);
        depth.set_stencil_compare(stencil.func().0);
        dynamic.stencil_reference = stencil.reference_value() as u8;
        dynamic.stencil_compare_mask = stencil.input_mask() as u8;
        dynamic.stencil_write_mask = if may_write { stencil.write_mask() as u8 } else { 0 };
        // Without the test the host writes no depth.
        let tests = merger.depth_test_enable();
        depth.set_depth_test((tests || merger.depth_write_enable()).into());
        depth.set_depth_compare(if tests { merger.depth_test_func() } else { CompareFunc::ALWAYS }.0);
        depth.set_depth_write((may_write && merger.depth_write_enable()).into());
        state.depth_stencil = depth.0;
    }

    fn end_preparation(&mut self) {
        self.runtime.gfx.set_clear_deferral(false);
    }

    /// `accelerated` says whether there are indices, `None` that the vertices are in `batch`. `false` if the caller has to
    /// shade the vertices.
    fn draw(&mut self, pica: &mut PicaState, accelerated: Option<bool>, hints: &DrawHints) -> bool {
        checked_gpu_side!("VulkanRasterizer::draw");
        self.sync_state(pica);
        let regs = &pica.regs.internal;
        let merger = regs.framebuffer.output_merger();
        let is_shadow = regs.framebuffer.is_shadow_rendering();
        let has_stencil = regs.framebuffer.has_stencil();
        if has_stencil && merger.stencil_test().enable() {
            self.stencil_tested = Some(self.frame);
        }

        let state = &self.draw.state;
        let key = TargetKey::of(regs);
        let colour = is_shadow || state.final_color_write_mask(&self.runtime.gfx.device) != 0;
        let depth = state.writes_depth(&self.draw.dynamic, has_stencil);
        let writes = Writes {
            is_shadow,
            colour,
            depth,
            needs_colour: key.colour.0 != 0 && colour,
            needs_depth: !is_shadow
                && key.depth.0 != 0
                && (depth || merger.depth_test_enable() || has_stencil && state.depth().stencil_test() != 0),
        };

        // Games alternate between draws that only touch depth and draws that touch colour (depth pre-passes, occluders for
        // glows, 2D layers). Selecting a different attachment set for each would end the render pass every time, which on
        // tile-based GPUs means storing and reloading the whole target. So an attachment stays bound for as long as
        // consecutive draws render to the same guest target; the write masks and depth state already keep it untouched.
        let same = self.targets.bound.filter(|bound| !is_shadow && bound.key == key);
        let uses = (
            writes.needs_colour || same.is_some_and(|same| same.colour),
            writes.needs_depth || same.is_some_and(|same| same.depth),
        );
        self.targets.note(&key, same.is_some(), self.frame);
        self.targets.bound = (!is_shadow).then_some(BoundTarget { key, colour: uses.0, depth: uses.1 });

        // Getting the target ready brings to it what the game filled its memory with. That is held back until the render
        // pass begins, which can then clear instead of load.
        self.runtime.gfx.set_clear_deferral(true);
        let replaces_depth = depth && !is_shadow && !Experiment::LoadOverwrittenDepth.on();
        // A draw that replaces depth and stencil in all of its viewport needs nothing of what the depth buffer held there,
        // which can be costly to bring.
        let depth_overwritten = hints.overwrites_depth && replaces_depth;
        // The same goes for a backdrop: a mesh drawn with the depth test at always, which gives every pixel of its viewport
        // a new depth, and a new stencil or one the game does not test. A game that draws its bloom and its bottom screen
        // into the memory of its depth buffer and begins each eye with such a backdrop had those pictures read back from
        // the GPU for depth at the start of every frame, each read waiting for the GPU to be done with the frame before:
        // the GPU's time and the emulation's came one after the other (Batman: Arkham Origins Blackgate at 7x on an Adreno
        // 722: a frame in 40 ms with the GPU at work for 30 of them). Its triangles are known to cover the middle of every
        // pixel, not every pixel of the host's, so what is said of it ends here: the pass loads the depth image as it is,
        // and the pixels of the host the backdrop leaves at the viewport's edge keep the depth the image had, as those
        // beside a viewport narrower than its target do.
        let depth_reset = !depth_overwritten && hints.resets_depth && replaces_depth;
        if depth_reset && !std::mem::replace(&mut self.depth_reset_told, true) {
            log::info!(
                target: LOG,
                "A backdrop of {} vertices resets the depth of its viewport: what the depth buffer at {:08X} held there \
                 is not brought to it",
                regs.pipeline.num_vertices(),
                key.depth.0
            );
        }
        // Whatever of that ends the pass that is open: this draw goes on where that pass was. And whatever it ends that had
        // this draw's depth buffer leaves it for this draw.
        let coming_depth = if is_shadow { PAddr(0) } else { key.depth };
        self.runtime.gfx.passes.note_draw_coming(same.is_some(), coming_depth, depth_overwritten, false);
        // And a draw that replaces the colour in all of its viewport needs nothing of what the colour buffer held there,
        // unless it reads the buffer it goes into: a texture unit that takes its memory (a filter over the picture, done in
        // place) reads it before it is written.
        let colour_overwritten =
            hints.overwrites_colour && writes.needs_colour && !is_shadow && !samples_target(regs, &key);
        let overwrites = (colour_overwritten, depth_overwritten || depth_reset);
        let Some(mut target) = self.cache.draw_target(&mut self.runtime, regs, uses, overwrites) else {
            self.end_preparation();
            return true;
        };

        let outcome = if target.areas.draw.area() == 0 {
            self.end_preparation();
            Outcome::Empty
        } else if self.clear_instead(regs, hints, &writes, &mut target) {
            self.end_preparation();
            Outcome::Drawn
        } else {
            let outcome = self.draw_into(pica, accelerated, hints, &writes, &mut target);
            if frame_state::times_draws() {
                self.runtime.gfx.time_gpu_work(|| "draw".into());
            }
            outcome
        };
        self.not_drawn += u64::from(outcome == Outcome::LeftOut);
        // A draw that only tests depth leaves the depth buffer as it was: it is not written, and other surfaces of the same
        // memory keep what they hold. (Dragon Quest VIII tests its scene's depth, a buffer of 512x400, through a target of
        // 512x512 at the same address and then goes on with the scene: counted as written, the depth went back into the
        // scene's own image by a copy of all of it, every frame.)
        //
        // And where nothing was drawn, the vertices go to be shaded on the CPU and come back as a draw of their own, or the
        // draw is left out while its pipeline is built. The target is then as it was, and is not counted as written. Counted
        // so, every other surface in the memory of the viewport stopped being valid, with the target as the one to bring
        // them back from, the pictures a game keeps beside each other in one buffer among them: Fire Emblem Echoes: Shadows
        // of Valentia halves its scene twice into the buffer it draws its glow in and blurs each half with quads of 18
        // vertices drawn into the same viewport, and every frame in which such a draw came back from the CPU was shown
        // without its glow, a quarter darker (with a cold shader cache 8 to 16 frames in the first ten seconds of a battle).
        let is_drawn = outcome == Outcome::Drawn;
        let wrote_depth = is_drawn && writes.needs_depth && writes.depth;
        self.cache.finish_draw(&mut self.runtime, &target, is_drawn && writes.needs_colour, wrote_depth);
        outcome != Outcome::ShadeOnCpu
    }

    /// Does a draw that gives one colour or one depth to all it covers as a clear. `false` if it is none.
    fn clear_instead(
        &mut self,
        regs: &RegsInternal,
        hints: &DrawHints,
        writes: &Writes,
        target: &mut DrawTarget,
    ) -> bool {
        let framebuffer = &self.cache.framebuffers[target.framebuffer];
        let (params, pass) = (framebuffer.params, framebuffer.pass);
        if writes.is_shadow || pass.samples > 1 || params.colour_level != 0 {
            return false;
        }
        let is_included = regs.rasterizer.scissor_test().mode() == ScissorMode::INCLUDE;
        let draw = target.areas.draw;
        let area = if is_included { within(draw, target.areas.scissor) } else { draw };
        let replaces_colour = hints.overwrites_colour && writes.needs_colour && pass.colour != PixelFormat::Invalid;

        // A draw that begins a render pass by filling all it covers with one depth and stencil, and one colour or none: the
        // quad a game clears its scene's target with before the scene (Monster Hunter 4 Ultimate). Done as the clears the
        // pass begins with: a GPU that renders in tiles then has the depth from the start, to cull hidden geometry with, and
        // does not draw the quad.
        if hints.overwrites_depth
            && let Some(depth) = hints.vertex_depth
            && let Some(stencil) = one_stencil_left(regs)
            && writes.depth
            && writes.needs_depth
            && params.depth_level == 0
            && params.depth.is_some()
            && pass.depth != PixelFormat::Invalid
            && self.runtime.gfx.passes.open_framebuffer() != Some(framebuffer.handle)
            && writes_all(regs)
        {
            let colour = if replaces_colour { constant_colour(regs, hints, true).ok() } else { None };
            // A colour that has no surface to go to is left to the draw.
            let is_known = if writes.needs_colour { colour.is_some() && params.colour.is_some() } else { true };
            if is_known && area.area() != 0 {
                if colour.is_some() {
                    // All of the colour there is replaced: a target whose picture waits to be copied out leaves its image to
                    // that copy and goes on in another, before anything of the clear is recorded.
                    self.runtime.note_overwritten(&mut self.cache.surfaces[params.colour], &area);
                    self.cache.refresh_target(&mut self.runtime, target);
                }
                let framebuffer = &self.cache.framebuffers[target.framebuffer];
                let clear = DepthClear { area, depth, stencil, colour };
                draw_as_depth_clear(&mut self.runtime, &mut self.cache.surfaces, framebuffer, &clear);
                return true;
            }
        }

        // A draw that fills all it covers with one colour that the registers tell is a clear: a quad most games clear a
        // target with. The clear writes the same bytes without the draw's shader, pipeline and textures.
        if !replaces_colour {
            return false;
        }
        let colour = constant_colour(regs, hints, false);
        hitch_tracker::note_full_area_draw(colour.err().unwrap_or(0));
        let Ok(colour) = colour else { return false };
        if area.area() == 0 {
            return false;
        }
        if params.colour.is_some() {
            // As above; and what still waits to be read from the target is read before the clear, which nothing said of this
            // way of clearing.
            let surface = &mut self.cache.surfaces[params.colour];
            self.runtime.note_overwritten(surface, &area);
            self.runtime.note_written(surface, &area);
            self.cache.refresh_target(&mut self.runtime, target);
        }
        draw_as_clear(&mut self.runtime.gfx, &self.cache.framebuffers[target.framebuffer], draw, area, colour);
        true
    }

    /// Texture units for which the draw reads the pixel it is drawn to from the framebuffer.
    ///
    /// A draw that takes its colour target as a texture, at the pixel each fragment is written to: a filter over the picture
    /// done in place (Monster Hunter 4 Ultimate runs three of them a frame over the target both its screens are drawn into).
    /// Its shader reads the pixel from the framebuffer, which a GPU that renders in tiles has at hand, and the draw stays in
    /// the pass with what was drawn before it and what comes after. Otherwise the target has to be in a second image for the
    /// draw to sample the first: the pass ends and is stored, what the draw does not cover is copied across, and the next
    /// pass loads again. The target is drawn as one that is read like this from here on (its passes have the colour
    /// attachment as an input, and the pipelines of all draws into it are made for such passes), until no draw has done so
    /// for a while.
    ///
    /// Not where the second image costs nothing: a draw that overwrites all of its area in a target of which nothing else
    /// has changed since the draw before it of this kind (Kid Icarus: Uprising runs one such filter a frame, as the first
    /// draw of its pass). The target then changes places with its second image, nothing is copied, and no pass has to read
    /// what it writes, which is not free everywhere: a GPU without coherent caches for its framebuffer compression (an
    /// Adreno 6xx) draws the primitives of a reading draw one at a time when it renders direct, and Mesa's driver for it
    /// renders every pass of such a target in tiles instead (that game at 7x on an Adreno 650: 12.7 ms of GPU a VBlank read
    /// in place against 11.3 with the second image; Monster Hunter 4 Ultimate, whose filters leave parts of the target to
    /// copy, 14.3 against 15.2). So a target is read in place once changing places has had to copy at three of its last
    /// eight times (`TextureRuntime::swaps_cost`).
    ///
    /// And never where the driver draws such a pass one primitive at a time whatever is drawn in it, which the app's own
    /// driver says of itself where it renders every pass direct on such a GPU (Monster Hunter 4 Ultimate at 7x on an Adreno
    /// 650 with that driver: 28 to 36 ms of GPU a VBlank read in place, 13 to 14 with the second image).
    fn own_pixel_units(&mut self, hints: &DrawHints, writes: &Writes, target: &mut DrawTarget) -> u32 {
        const READ_IN_PLACE_FRAMES: u32 = 300;
        let framebuffer = &self.cache.framebuffers[target.framebuffer];
        let (params, samples) = (framebuffer.params, framebuffer.pass.samples);
        if writes.is_shadow || !params.colour.is_some() {
            return 0;
        }
        let frame = self.frame as u32;
        let by_primitive = self.runtime.gfx.device.features.own_pixel_by_primitive;
        let reads_own =
            hints.own_pixel_units != 0 && writes.colour && samples <= 1 && params.colour_level == 0 && !by_primitive;
        let blend = self.draw.state.blend();
        let blends_in_shader = blend.color_emulated() | blend.alpha_emulated() != 0;
        let surface = &mut self.cache.surfaces[params.colour];
        // As `sync_textures` takes the second image.
        let second_image_does = reads_own
            && !surface.base().read_in_place
            && hints.overwrites_colour
            && !blends_in_shader
            && surface.can_swap_for_overwrite()
            && !self.runtime.swaps_cost(surface);
        let mut units = 0;
        if reads_own && !second_image_does && self.runtime.make_read_in_place(surface) {
            let base = surface.base_mut();
            if !base.read_in_place {
                log::info!(
                    target: LOG,
                    "Target {:08X} is read by draws into it at their own pixels: from the framebuffer from here on",
                    base.params.addr.0
                );
            }
            base.read_in_place = true;
            base.read_in_place_frame = frame;
            units = hints.own_pixel_units;
        } else {
            let base = surface.base_mut();
            if base.read_in_place && frame.wrapping_sub(base.read_in_place_frame) > READ_IN_PLACE_FRAMES {
                base.read_in_place = false;
            }
        }
        // For the target as it is now: other images, or passes of the other kind.
        self.cache.refresh_target(&mut self.runtime, target);
        units
    }

    fn draw_into(
        &mut self,
        pica: &mut PicaState,
        accelerated: Option<bool>,
        hints: &DrawHints,
        writes: &Writes,
        target: &mut DrawTarget,
    ) -> Outcome {
        let is_shadow = writes.is_shadow;
        let depth_surface = self.cache.framebuffers[target.framebuffer].params.depth;
        // A draw tests and writes its depth target without asking the surface for its image: what waits to be put there (a
        // list's depth put back) goes there first.
        if depth_surface.is_some() && self.runtime.has_pending_blits() {
            self.runtime.carry_out_blits_into(&mut self.cache.surfaces[depth_surface]);
        }
        let own_pixel_units = self.own_pixel_units(hints, writes, target);

        let mut pass = self.cache.framebuffers[target.framebuffer].pass;
        pass.colour_input &= pass.samples <= 1 && pass.colour != PixelFormat::Invalid;
        self.draw.pass = pass;
        let state = &mut self.draw.state;
        state.attachments = [pass.colour as u32, pass.depth as u32];
        state.samples = pass.samples.into();
        state.colour_input = pass.colour_input.into();

        let scissor = target.areas.scissor;
        let uniform = [scissor.left, scissor.bottom, scissor.right, scissor.top];
        if self.uniforms.fs.scissor != uniform {
            self.uniforms.fs.scissor = uniform;
            self.uniforms.fs_dirty = true;
        }

        let regs = &pica.regs.internal;
        let overwrites_colour = hints.overwrites_colour && writes.colour && !is_shadow;
        let overwrites_depth = hints.overwrites_depth && writes.depth && !is_shadow;
        let own = OwnTarget { overwritten: overwrites_colour, own_pixel_units };
        self.sync_textures(regs, target, own, &hints.texel_bounds);
        self.cache.refresh_target(&mut self.runtime, target);
        self.draw.target = Some(*target);
        // What it overwrites it reads first: a pass that begins with it loads the colour.
        let overwrites_colour = overwrites_colour && self.draw.own_pixel == 0;
        self.sync_utility_images(regs, target);
        if hitch_tracker::is_enabled() && !regs.lighting.disable() {
            note_lights(regs);
        }

        // With Z-buffering the viewport applies the PICA depth range, so the shader does not write depth and the host GPU
        // can reject hidden fragments early.
        let depth_range = viewport_depth_range(regs);
        self.draw.dynamic.depth_range = depth_range.map_or([0.0, 1.0], |(min, max)| [min, max]);
        // A scissor that keeps the inside of a rectangle is done with the scissor of the draw.
        let host_scissor = regs.rasterizer.scissor_test().mode() == ScissorMode::INCLUDE;
        // A draw that writes no colour (a stencil mask, depth-only geometry) still has the scene's lighting and combiner
        // state set. Unless the alpha test can drop fragments by it, or the shader writes a shadow map itself, what that
        // state computes goes nowhere: such a draw gets a shader without it. A GPU that cannot leave an unused fragment
        // shader out runs it for every pixel otherwise (an Adreno 6xx does: 1.9 ms for one mask of 1.2 million pixels in
        // Luigi's Mansion: Dark Moon at 5x).
        let alpha_test = regs.framebuffer.output_merger().alpha_test();
        let alpha_passes = passes_always(alpha_test.enable(), alpha_test.func());
        let color_unused = !writes.colour && !is_shadow && alpha_passes;
        let is_lit = !regs.lighting.disable();
        self.upload_light_tables(pica);
        let regs = &pica.regs.internal;
        let options = FragmentOptions {
            custom_normal: false,
            depth_from_viewport: depth_range.is_some(),
            host_scissor,
            color_unused,
            rows_from_top: self.draw.rows_from_top,
            flat_zero: if is_lit { self.light_tables.zero } else { 0 },
            flat_one: if is_lit { self.light_tables.one } else { 0 },
            own_pixel: self.draw.own_pixel,
            hardware_lod: self.hardware_lod,
        };
        self.choose_fragment_shader(regs, options);
        if hitch_tracker::is_enabled() {
            let hash = self.draw.chosen[FS].hash;
            self.census.note_fragment_shader(hash, || fragment_config(regs, &options));
            if is_lit {
                let mut lighting = FsConfig::new(regs).lighting;
                lighting.fold_flat_tables(self.light_tables.zero, self.light_tables.one);
                self.census.lookups.count(&lighting, &self.light_tables, target.areas.draw.area().into());
            }
        }

        // Snap squeezed 16:9 flat-2D Y coordinates to whole host pixel boundaries so integer guest quad edges cannot land on
        // Vulkan half-integer pixel centers (N + 0.5).
        let viewport = target.areas.viewport;
        let snap = flat_snap_half_height(&pica.wide, viewport[1], viewport[3]);
        if self.uniforms.vs.wide[3] != snap {
            self.uniforms.vs.wide[3] = snap;
            self.uniforms.vs_dirty = true;
        }
        self.upload_proctex_tables(pica);
        self.upload_uniforms(pica, accelerated.is_some());

        let draw = target.areas.draw;
        frame_state::line(|| {
            format!("  vk draw rect {},{} {}x{}", draw.left, draw.bottom, draw.width(), draw.height())
        });
        if is_lit {
            frame_state::line(|| super::tables::describe(pica));
        }
        self.note_written(pica, accelerated, is_shadow, target);

        // The draw is confined to that rectangle. If it overwrites all of it and a render pass begins with it, there is
        // nothing in the rectangle for the pass to load.
        self.tell_reads();
        let regs = &pica.regs.internal;
        let merger = regs.framebuffer.output_merger();
        // Whether the draw's outcome depends on what its depth and stencil buffer holds: a depth test that can fail, or a
        // stencil test. (One that always passes only writes.)
        let can_fail = !matches!(merger.depth_test_func(), CompareFunc::ALWAYS | CompareFunc::NEVER);
        let tests_stencil = self.draw.state.depth().stencil_test() != 0;
        let tests = merger.depth_test_enable() && can_fail || regs.framebuffer.has_stencil() && tests_stencil;
        let gfx = &mut self.runtime.gfx;
        gfx.passes.note_draw_tests_depth(depth_surface.is_some() && !is_shadow && tests);
        let framebuffer = &self.cache.framebuffers[target.framebuffer];
        gfx.begin_pass(framebuffer, draw, overwrites_colour, overwrites_depth);
        let has_both = framebuffer.params.colour.is_some() && framebuffer.params.depth.is_some();
        self.end_preparation();

        self.draw.dynamic.viewport = viewport;
        // The same pixels the shader's test would keep.
        let kept = if host_scissor { within(draw, scissor) } else { draw };
        self.draw.dynamic.scissor = [kept.left, kept.bottom, kept.width(), kept.height()].map(|value| value as i32);
        self.judge_depth_first(regs, writes, accelerated.is_some() && has_both, alpha_passes);

        match accelerated {
            Some(indexed) => self.record_accelerated(pica, indexed, hints.subpixel_cull_mask),
            None => self.record_batch(pica),
        }
    }

    /// Where the colour target is written: its second image is kept up with it only there.
    fn note_written(&mut self, pica: &mut PicaState, accelerated: Option<bool>, is_shadow: bool, target: &DrawTarget) {
        let colour = self.cache.framebuffers[target.framebuffer].params.colour;
        if !colour.is_some() {
            return;
        }
        if is_shadow {
            self.runtime.note_all_written(&mut self.cache.surfaces[colour]);
            return;
        }
        let surface = &self.cache.surfaces[colour];
        let (draw, viewport, scale) = (target.areas.draw, target.areas.viewport, surface.base().params.scale.scale);
        let written =
            if surface.tracks_written() { self.written_by(pica, accelerated, draw, viewport, scale) } else { draw };
        self.runtime.note_written(&mut self.cache.surfaces[colour], &written);
    }

    /// See `depth_first` for why these and no others.
    fn judge_depth_first(&mut self, regs: &RegsInternal, writes: &Writes, may: bool, alpha_passes: bool) {
        let state = &self.draw.state;
        let (depth, blend) = (state.depth(), state.blend());
        let func = CompareFunc(depth.depth_compare());
        let writes_depth = depth.depth_test() & depth.depth_write() != 0;
        let is_usual = !writes.is_shadow
            && regs.framebuffer.output_merger().fragment_operation_mode() == FragmentOperationMode::DEFAULT;
        let replaces = if state.blend_enable != 0 {
            [blend.src_color(), blend.src_alpha()] == [BlendFactor::ONE.0; 2]
                && [blend.dst_color(), blend.dst_alpha()] == [BlendFactor::ZERO.0; 2]
                && [blend.color_equation(), blend.alpha_equation()] == [BlendEquation::ADD.0; 2]
        } else {
            LogicOp(state.logic_op) == LogicOp::COPY
        };
        // Covers what is below it wherever it passes: all four channels, nothing mixed in.
        let covers = replaces
            && blend.color_emulated() | blend.alpha_emulated() == 0
            && state.color_write_mask == 0xF
            && !self.draw.options.color_unused;
        let host_scissor = self.draw.options.host_scissor;
        let scissor_outside_shader = host_scissor || regs.rasterizer.scissor_test().mode() == ScissorMode::DISABLED;
        let turns_away = matches!(func, CompareFunc::LESS_THAN | CompareFunc::LESS_THAN_OR_EQUAL | CompareFunc::NEVER);

        let facts = &mut self.draw.facts;
        facts.veils = writes_depth && !covers && !Experiment::DepthFirstPastVeils.on();
        facts.ends_run = !is_usual || depth.stencil_test() != 0 || facts.veils || writes_depth && !turns_away;
        facts.eligible = may
            && !facts.ends_run
            && writes_depth
            && func == CompareFunc::LESS_THAN_OR_EQUAL
            && writes.needs_colour
            && writes.needs_depth
            && covers
            && self.draw.options.depth_from_viewport
            && alpha_passes
            && scissor_outside_shader
            && !regs.rasterizer.clip_enable();
        facts.host_scissor = host_scissor;
    }

    fn record_accelerated(&mut self, pica: &mut PicaState, indexed: bool, culled: u64) -> Outcome {
        let vertices = pica.regs.internal.pipeline.num_vertices();
        let first = self.draw.first_vertex;
        let (mut count, mut vertex_offset) = (vertices, (first as i32).wrapping_neg());
        self.draw.index = None;
        if culled != 0 {
            count = self.set_up_filtered_indices(pica, indexed, first, culled);
            if count == 0 {
                return Outcome::LeftOut;
            }
            if !indexed {
                vertex_offset = 0;
            }
        } else if indexed {
            self.set_up_indices(pica);
        }

        // With shaders compiled in the background a draw whose pipeline is not built yet is left out, to turn up a frame or
        // two later. Small draws used to wait instead, all of them, since among them are the passes over the whole screen;
        // now only those wait that would be missed.
        if self.draw.vs_pending {
            // A worker is still writing the source of the draw's vertex shader, so there is no pipeline to ask for yet: left
            // out for now like a draw whose pipeline is not built, or, if it would be missed, shown with its vertices shaded
            // on the CPU.
            return self.without_pipeline(pica, indexed, "its vertex source", 2);
        }
        let build = if self.asynchronous { BuildFor::Draw } else { BuildFor::WaitingDraw };
        let state = self.draw.state;
        let own = self.pipelines.find(&mut self.runtime.gfx, &state, &self.draw.pass, build);
        // Not built yet: drawn with the stand-in for its fragment shader, where that is asked for and can be had at once.
        let not_ready_before = self.waiting.not_ready();
        let mut stand_in = None;
        if self.stand_in.is_some() {
            self.refresh_stand_in(pica);
            if own.is_none() || Experiment::StandInForAll.on() {
                stand_in = self.find_stand_in(pica);
            }
        }
        if stand_in.is_some() && own.is_none() {
            self.log_waiting_draw(&pica.regs.internal, "its pipeline", "drawn with the stand-in");
        }
        let own = own.map(|pipeline| (pipeline, self.pipelines.bindings));
        let Some((pipeline, bindings)) = stand_in.or(own) else {
            // It may have to be drawn now, but not with this pipeline: its vertex shader can take the driver tens of
            // milliseconds, and the render thread would stand still for them. The caller shades the few vertices on the CPU
            // and draws them with the vertex shader that passes them on, which is always there. What is left to wait for is
            // the fragment shader, a few milliseconds, if that is new as well. The pipeline asked for here is built in the
            // background for the frames to come.
            let outcome = self.without_pipeline(pica, indexed, "its pipeline", 1);
            if outcome == Outcome::ShadeOnCpu && self.waiting.is_cpu_draw() {
                // The stand-in's pipeline was not there either: its vertex stage is not built. The draw was counted as left
                // out for that, and is counted again where it is drawn.
                self.waiting.set_not_ready(not_ready_before);
            }
            return outcome;
        };
        let draw = HeldDraw {
            pipeline,
            first: None,
            dynamic: self.draw.dynamic,
            bindings,
            vertex_buffers: self.draw.vertex_buffers.clone(),
            index: self.draw.index,
            count,
            vertex_offset,
            reads_target: self.draw.own_pixel != 0,
        };
        self.hand_over(&pica.regs.internal, draw);
        Outcome::Drawn
    }
    fn without_pipeline(&mut self, pica: &mut PicaState, indexed: bool, waits_for: &str, why: u32) -> Outcome {
        let vertices = pica.regs.internal.pipeline.num_vertices();
        if vertices <= 6 && self.small_draw_must_show(pica, indexed) {
            log::debug!(target: LOG, "Small draw shown with its vertices shaded on the CPU");
            let outcome = "small, shaded on the CPU and waited for";
            self.log_waiting_draw(&pica.regs.internal, waits_for, outcome);
            self.waiting.enter_batch();
            return Outcome::ShadeOnCpu;
        }
        if self.may_shade_on_cpu(pica, vertices) {
            self.log_waiting_draw(&pica.regs.internal, waits_for, "shaded on the CPU, not waited for");
            self.waiting.enter_batch();
            return Outcome::ShadeOnCpu;
        }
        self.log_waiting_draw(&pica.regs.internal, waits_for, "left out");
        self.left_out = Some(LeftOutDraw { why, pipeline: self.draw.state.hash64(), frame: self.frame });
        Outcome::LeftOut
    }

    /// The draw of vertices that the CPU shaded.
    fn record_batch(&mut self, pica: &mut PicaState) -> Outcome {
        const VERTEX: u32 = size_of::<HardwareVertex>() as u32;
        let count = self.batch.len() as u32;
        // A batch that is larger than the buffer goes in parts, each of whole triangles.
        // ponytail: the C++ asserts instead. No game is known to reach it.
        let most = (self.stream.size() / u64::from(VERTEX * 3)) as usize * 3;

        let cpu_draw = self.waiting.end_shading();
        if self.stand_in.is_some() {
            self.refresh_stand_in(pica);
        }
        let state = self.draw.state;
        let pass = self.draw.pass;
        // Such a draw waits for its pipeline. Where the stand-in is asked for it does not, if the pipeline with that is
        // there: its own is built behind it.
        let mut own = None;
        let mut stand_in = None;
        if self.stand_in.is_some() || cpu_draw.is_some() {
            own = self.pipelines.find(&mut self.runtime.gfx, &state, &pass, BuildFor::Background);
            if own.is_none() && self.stand_in.is_some() {
                stand_in = self.find_stand_in(pica);
            }
        }
        // A draw shaded here only so as not to be left out is not waited for.
        let mut waited = false;
        if own.is_none() && stand_in.is_none() && cpu_draw.is_none() {
            own = self.pipelines.find(&mut self.runtime.gfx, &state, &pass, BuildFor::WaitingDraw);
            waited = true;
        }
        let stood_in = stand_in.is_some();
        let own = own.map(|pipeline| (pipeline, self.pipelines.bindings));
        let found = stand_in.or(own);
        if self.waiting.is_batch() && logs_waiting_draws() {
            log::info!(
                target: LOG,
                "Waiting draws' triangles: frame {}, {count} vertices, {} | target {:08X}, not waited for {}, fs {:016X}",
                self.frame,
                match &found {
                    _ if stood_in => "drawn with the stand-in",
                    None => "NOT DRAWN",
                    _ if waited => "drawn with their own pipeline, waited for",
                    _ => "drawn with their own pipeline, there at once",
                },
                TargetKey::of(&pica.regs.internal).colour.0,
                u32::from(cpu_draw.is_some()),
                self.draw.chosen[FS].hash
            );
        }
        let is_drawn = found.is_some();
        if let Some((pipeline, bindings)) = found {
            let batch = std::mem::take(&mut self.batch);
            for part in batch.chunks(most) {
                let bytes: &[u8] = bytemuck::cast_slice(part);
                let len = bytes.len() as u32;
                let (offset, _) = self.stream.map(&mut self.runtime.gfx, len, VERTEX.into());
                self.stream.data(offset, len).copy_from_slice(bytes);
                self.stream.commit(&self.runtime.gfx.scheduler, len);
                self.hand_over(
                    &pica.regs.internal,
                    HeldDraw {
                        pipeline: pipeline.clone(),
                        first: None,
                        dynamic: self.draw.dynamic,
                        bindings,
                        vertex_buffers: vec![(self.stream.handle(), offset.into())],
                        index: None,
                        count: part.len() as u32,
                        vertex_offset: 0,
                        reads_target: self.draw.own_pixel != 0,
                    },
                );
            }
            self.batch = batch;
        }
        if let Some(cpu_draw) = cpu_draw {
            self.waiting.note_cpu_draw(cpu_draw, stood_in, is_drawn);
        }
        if is_drawn { Outcome::Drawn } else { Outcome::LeftOut }
    }

    fn tell_reads(&mut self) {
        if self.draw.reads_known {
            self.runtime.gfx.passes.note_draw_reads(&self.draw.reads);
        }
    }
    fn hand_over(&mut self, regs: &RegsInternal, draw: HeldDraw) {
        // Uploading indices or uniforms may have submitted, and that ends the pass.
        if self.runtime.gfx.passes.open_framebuffer().is_none()
            && let Some(target) = self.draw.target
        {
            self.tell_reads();
            // With what is there: whatever the draw was going to overwrite at the pass's beginning, the draws before it in
            // the pass that has ended have drawn there since.
            let framebuffer = &self.cache.framebuffers[target.framebuffer];
            self.runtime.gfx.begin_pass(framebuffer, target.areas.draw, false, false);
            self.end_preparation();
        }
        self.renew_in_place();
        let Self { runtime, pipelines, draw: own, frame, .. } = self;
        // The stand-in's, if it is drawn with that.
        let state = draw.pipeline.state;
        let mut make = |gfx: &mut Gfx| depth_first_pipelines(pipelines, gfx, regs, &state, own);
        runtime.gfx.hold_or_record(draw, &own.facts, *frame, &mut make);
    }
}

/// `MakeDepthFirst`. `None` if they are not built yet: the draw is then drawn as it is this time, which is as right.
fn depth_first_pipelines(
    pipelines: &mut PipelineCache,
    gfx: &mut Gfx,
    regs: &RegsInternal,
    state: &StaticPipelineState,
    draw: &DrawState,
) -> Option<DepthFirstPipelines> {
    // For its depth alone: no colour written, and the fragment shader that goes with that.
    let mut first = *state;
    first.color_write_mask = 0;
    let FragmentOptions { host_scissor, hardware_lod, .. } = draw.options;
    let depth_only = FragmentOptions {
        depth_from_viewport: true,
        host_scissor,
        color_unused: true,
        hardware_lod,
        ..Default::default()
    };
    // Kept while its pipeline is looked for.
    let shader = (!Experiment::DepthFirstOwnShader.on()).then(|| pipelines.disk.fragment_shader(regs, &depth_only));
    if let Some(shader) = &shader {
        first.shaders[FS] = shader.hash;
    }
    let first = pipelines.find(gfx, &first, &draw.pass, BuildFor::Background);
    // In its place in the order: shaded where it is what the depth drawn first left. Its own test, "less or equal" with the
    // depth written again, lets through the same pixels (its depth is there already) and needs no pipeline of its own, but
    // writing the depth a second time costs: Monster Hunter's scene pass 5.83 ms at "equal" against 5.99 (Adreno 650, 7x).
    let mut then = *state;
    if !Experiment::DepthFirstKeepsTest.on() {
        let mut depth = then.depth();
        depth.set_depth_compare(CompareFunc::EQUAL.0);
        depth.set_depth_write(0);
        then.depth_stencil = depth.0;
    }
    let then = pipelines.find(gfx, &then, &draw.pass, BuildFor::Background);
    Some(DepthFirstPipelines { first: first?, then: then? })
}

/// Lights that add no colour, to see what leaving their lookups out would come to.
fn note_lights(regs: &RegsInternal) {
    let lights = 0..=regs.lighting.max_light_index();
    let is_colourless = |slot: &u32| {
        let light = &regs.lighting.light()[regs.lighting.light_enable().num(*slot) as usize];
        [light.ambient(), light.diffuse(), light.specular_0(), light.specular_1()]
            .iter()
            .all(|colour| [colour.r(), colour.g(), colour.b()] == [0; 3])
    };
    hitch_tracker::note_lit_draw(lights.clone().count() as u32, lights.filter(is_colourless).count() as u32);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_scissor_leaves() {
        let draw = Rect { left: 10, top: 100, right: 50, bottom: 20 };
        let of = |left, top, right, bottom| within(draw, Rect { left, top, right, bottom });
        assert_eq!(of(-5, 500, 500, -5), draw);
        assert_eq!(of(20, 60, 40, 30), Rect { left: 20, top: 60, right: 40, bottom: 30 });
        assert_eq!(of(60, 60, 70, 30).area(), 0);
        assert_eq!(of(-20, -5, -10, -9), Rect { left: 10, top: 20, right: 10, bottom: 20 });
    }

    #[test]
    fn targets_that_come_again() {
        let key = |addr| TargetKey { colour: PAddr(addr), depth: PAddr(9), width: 1, height: 1, formats: [0; 2] };
        let mut targets = Targets::default();
        targets.note(&key(1), false, 1);
        assert!(!targets.is_redrawn);
        targets.note(&key(1), true, 4);
        assert!(targets.is_redrawn);
        // Another in the same frame, and back.
        targets.note(&key(2), false, 4);
        assert!(!targets.is_redrawn);
        targets.note(&key(1), false, 4);
        assert!(targets.is_redrawn, "by the frame before this one");
        targets.note(&key(1), true, 9);
        assert!(!targets.is_redrawn, "too long ago");
        // Without colour it goes by the depth buffer.
        targets.note(&key(0), false, 10);
        targets.note(&key(0), false, 11);
        assert!(targets.is_redrawn);
        assert_eq!(targets.uses[&PAddr(9)], (11, 10));
    }

    #[test]
    fn sites() {
        let key = |shaping| SiteKey { shaping, code: 1, swizzle: 2, generation: 3, wide: false };
        let mut sites = DrawSites::default();
        assert!(sites.current_mut().is_none());
        sites.look_up(key(7));
        assert!(!sites.is_known);
        sites.current_mut().unwrap().range_since = Some(5);
        sites.leave();
        assert!(sites.current_mut().is_none());
        sites.look_up(key(8));
        assert!(!sites.is_known);
        sites.look_up(key(7));
        assert!(sites.is_known);
        assert_eq!(sites.current_mut().unwrap().range_since, Some(5));
        sites.look_up(SiteKey { generation: 4, ..key(7) });
        assert!(!sites.is_known);
        assert_eq!(sites.current_mut().unwrap().range_since, None);
    }
}
