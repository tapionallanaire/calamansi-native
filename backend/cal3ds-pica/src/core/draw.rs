// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-core`: makes draws: on the host's GPU where that is possible, else vertex by vertex here.

use super::commands::Run;
use super::{DrawSetup, PicaState, Processor};
// A test can say what the facts are.
#[cfg(test)]
use super::tests::{facts, hints};
use crate::accelerated::index_range;
#[cfg(not(test))]
use crate::draw_facts::{facts, hints};
use crate::frame_state;
use crate::list_handover::index_bounds;
use crate::rasterizer::DrawHints;
use crate::regs::{BlendFactor, GsMode, IndexFormat, Semantic, ShaderMode, TriangleTopology, UseGs};
use crate::shader::{
    AttributeBuffer, GeometryPipeline, Interpreter, OutputVertex, PROGRAM_WORDS, ShaderEngine, ShaderUnit, VertexLoader,
};
use crate::wide_screen::WideScales;
use bytemuck::Zeroable;
use cal3ds_common::logging::trace_markers::{Counter, trace_count, trace_detail};
use cal3ds_common::logging::{Experiment, PROFILING};
use cal3ds_mem::GpuUse;

/// The most draws shaded on the CPU that go to the host together: see [`super::SoftwareBatch`].
const MAX_BATCHED_DRAWS: u32 = 128;
/// So many vertices are interpreted in less time than the recompiler takes for a shader it has not seen, so they do not
/// wait for it.
const FEW_VERTICES: u32 = 512;
/// Index that makes the default attributes a vertex.
const IMMEDIATE_MODE: u32 = 15;

/// Why a draw cannot be made with registers that contradict each other. The C++ ends the program at these.
fn contradiction(state: &PicaState) -> Option<&'static str> {
    let regs = &state.regs.internal;
    let outputs = &regs.rasterizer.vs_output_attributes()[..regs.rasterizer.vs_output_total() as usize];
    let exists = |semantic: Semantic| semantic.0 < 24 || semantic == Semantic::INVALID;
    if !outputs.iter().flat_map(|output| output.semantics()).all(exists) {
        return Some("an output of the vertex shader has a meaning that does not exist");
    }
    if regs.vs.main_offset() as usize >= PROGRAM_WORDS {
        return Some("the vertex shader begins behind the end of its memory");
    }
    let pipeline = &regs.pipeline;
    match pipeline.use_gs() {
        UseGs::NO => return None,
        UseGs::YES => {}
        _ => return Some("the use of the geometry shader is not known"),
    }
    if regs.gs.shader_mode() != ShaderMode::GS || regs.gs.main_offset() as usize >= PROGRAM_WORDS {
        return Some("a geometry shader is in use that is not set up");
    }
    let per_vertex = pipeline.vs_outmap_total_minus_1_a() + 1;
    let inputs = regs.gs.max_input_attribute_index() + 1;
    let config = pipeline.gs_config();
    let input = (pipeline.variable_primitive(), regs.gs.input_to_uniform());
    let agrees = per_vertex == pipeline.vs_outmap_total_minus_1_b() + 1
        && match config.mode() {
            GsMode::POINT => input == (false, 0) && inputs.is_multiple_of(per_vertex),
            GsMode::VARIABLE_PRIMITIVE => input == (true, 1),
            GsMode::FIXED_PRIMITIVE => input == (false, 1) && per_vertex == config.stride_minus_1() + 1,
            _ => false,
        };
    (!agrees).then_some("the input of the geometry shader contradicts itself")
}

/// Measurement aid: drops whole classes of draws, to see what they cost or hide.
fn is_dropped(state: &PicaState) -> bool {
    if !PROFILING {
        return false;
    }
    let regs = &state.regs.internal;
    let merger = regs.framebuffer.output_merger();
    let class = if !regs.lighting.disable() {
        Experiment::SkipLitDraws
    } else if !merger.depth_test_enable() {
        Experiment::SkipFlatDraws
    } else if !merger.depth_write_enable() {
        Experiment::SkipEffectDraws
    } else {
        Experiment::SkipUnlitSolidDraws
    };
    let opaque = || {
        let blending = merger.alpha_blending();
        let blends = merger.alphablend_enable()
            && (blending.factor_source_rgb(), blending.factor_dest_rgb()) != (BlendFactor::ONE, BlendFactor::ZERO);
        merger.depth_test_enable()
            && merger.depth_write_enable()
            && regs.framebuffer.framebuffer().allow_depth_stencil_write() != 0
            && !merger.alpha_test().enable()
            && !blends
    };
    class.on() || Experiment::OnlyOpaqueDraws.on() && !opaque()
}

impl<'r, 'a: 'r> Run<'r, 'a> {
    pub(super) fn flush_software_batch(&mut self) {
        if self.processor.batch.open {
            self.draw_batch(&DrawHints::default());
        }
    }
    /// Draws all triangles that wait.
    fn draw_batch(&mut self, hints: &DrawHints) {
        let batch = &mut self.processor.batch;
        (batch.open, batch.draws) = (false, 0);
        // Also if there are none: a rasterizer that waits for the triangles of a draw it did not take has to know.
        self.cx.rasterizer.draw_triangles(self.state, &batch.triangles, hints);
        batch.triangles.clear();
    }
    /// The draws that wait go out with the scales they were given.
    fn set_wide(&mut self, scales: WideScales) {
        if scales != self.state.wide {
            self.flush_software_batch();
            self.state.wide = scales;
        }
    }

    pub(super) fn submit_immediate(&mut self, word: u32) {
        let immediate = &mut self.processor.immediate;
        // It is still full if the last attribute had nowhere to go.
        if immediate.queue.index < 3 && !immediate.queue.push(word, false) {
            return;
        }
        let pipeline = &mut self.state.regs.internal.pipeline;
        let inputs = pipeline.max_input_attrib_index();
        let setup = pipeline.vs_default_attributes_setup_mut();
        let index = setup.index();
        if index > IMMEDIATE_MODE {
            log::error!(target: "HW.GPU", "Invalid VS default attribute index {index}");
            return;
        }
        let attribute = immediate.queue.take(false);
        if index < IMMEDIATE_MODE {
            self.state.default_attributes[index as usize] = attribute;
            setup.set_index(index + 1);
            return;
        }
        immediate.vertex[immediate.attribute as usize] = attribute;
        if immediate.attribute < inputs {
            immediate.attribute += 1;
            return;
        }
        self.draw_immediate();
        self.processor.immediate.attribute = 0;
    }

    /// One vertex is complete.
    fn draw_immediate(&mut self) {
        if self.repeat.note_immediate() {
            self.stop = true;
            return;
        }
        trace_count(Counter::SwVertices, 1);
        // Vertices given one at a time are left as they are for a top screen of another shape.
        self.set_wide(WideScales::default());
        if let Some(why) = contradiction(self.state) {
            log::error!(target: "HW.GPU", "A vertex is left out: {why}");
            return;
        }
        let entry = self.state.regs.internal.vs.main_offset();
        self.processor.engine.prepare(&mut self.state.vs, entry);
        let config = &self.state.regs.internal.vs;
        let mut unit = ShaderUnit::default();
        unit.load_input(config, &self.processor.immediate.vertex);
        self.processor.engine.run(&self.state.vs, &mut unit, None);
        let output = unit.output(config);

        if std::mem::take(&mut self.processor.immediate.reset_geometry_pipeline) {
            self.reconfigure_geometry();
        }
        if self.processor.geometry.needs_index_input() {
            log::error!(target: "HW.GPU", "A vertex is left out: the geometry shader waits for a number of vertices");
            return;
        }
        self.setup_geometry();
        let waiting = self.processor.batch.triangles.len();
        self.submit_vertex(&output);

        // Its triangle is made in any case. The rules are told of it.
        self.note_setup(DrawSetup::default());
        let processor = &mut *self.processor;
        let mut facts = facts(
            self.memory,
            self.state,
            &mut *processor.engine,
            &mut processor.caches,
            &mut processor.programs,
            false,
            Some(&processor.batch.triangles[waiting..]),
        );
        self.cx.judge.leaves_out_draw(&mut *facts);
        drop(facts);
        self.draw_batch(&DrawHints::default());
    }

    fn note_setup(&mut self, setup: DrawSetup) {
        self.state.draw = DrawSetup { assembler_empty: self.processor.assembler.is_empty(), ..setup };
        self.state.command_site = self.processor.at.site();
    }

    pub(super) fn draw_arrays(&mut self, indexed: bool) {
        let _trace = trace_detail("PICA::DrawArrays");
        self.note_setup(DrawSetup::default());
        if Experiment::MeasureCommandLists.on() {
            self.processor.measures.draw(self.processor.at.site(), self.state.regs.internal.words());
        }
        // Before anyone shades its vertices to learn about it. The host cannot run it either.
        if self.state.regs.internal.vs.main_offset() as usize >= PROGRAM_WORDS {
            log::error!(target: "HW.GPU", "A draw is left out: the vertex shader begins behind the end of its memory");
            return;
        }
        if self.leaves_draw_to_repeat(indexed) {
            return;
        }
        let scales = self.wide_scales(indexed);
        self.set_wide(scales);

        let processor = &mut *self.processor;
        let mut facts = facts(
            self.memory,
            self.state,
            &mut *processor.engine,
            &mut processor.caches,
            &mut processor.programs,
            indexed,
            None,
        );
        // Left out if nobody sees its result, or if it only makes again what is there. The registers were written as
        // usual.
        if self.cx.judge.leaves_out_draw(&mut *facts) {
            frame_state::line(|| "draw left out".into());
            return;
        }
        // A pixel of the target is several of the host's, which are all overwritten only by triangles that reach the
        // edges of the viewport, not just the middle of its last pixels.
        let may_colour = facts.may_overwrite_colour();
        let may_depth = facts.may_overwrite_depth();
        let overwrites = (may_colour || may_depth) && facts.covers_viewport_exactly();
        // A backdrop: every pixel of the viewport gets a new depth from it, by the pixel's middle (a mesh of hundreds of
        // vertices drawn with the depth test at always), and with it a new stencil, or the stencil is left as it was.
        // Looked at only for a renderer that has a use for it: a mesh's vertices are shaded here to find out.
        let resets_depth = !(overwrites && may_depth)
            && (may_depth || facts.may_overwrite_depth_values())
            && self.cx.rasterizer.wants_depth_resets(may_depth)
            && facts.covers_viewport();
        drop(facts);
        if is_dropped(self.state) {
            return;
        }

        let pipeline = &self.state.regs.internal.pipeline;
        let (count, topology) = (pipeline.num_vertices(), pipeline.triangle_topology());
        let accelerated = self.can_accelerate(count);
        self.processor.delay.add_vertices(count, topology);
        if frame_state::is_active() {
            frame_state::draw(&self.state.regs.internal, accelerated, indexed, || self.state.vs.program_hash());
            if contradiction(self.state).is_none() {
                crate::debug::dump_small_draw(self.memory, self.state, &mut *self.processor.engine, indexed);
            }
            crate::debug::dump_geometry_program(self.state, &mut self.processor.dumped_programs);
        }

        self.note_setup(DrawSetup {
            accelerated,
            overwrites_colour: overwrites && may_colour,
            overwrites_depth: overwrites && may_depth,
            ..DrawSetup::default()
        });
        let upscaled = self.cx.rasterizer.is_upscaled();
        let Processor { caches, programs, engine, .. } = &mut *self.processor;
        caches.partly_left_out = self.cx.rasterizer.partly_left_out();
        let found = hints(self.memory, self.state, &mut **engine, caches, programs, indexed, upscaled);
        // A draw that takes the buffer it goes into as a texture, at the pixel each fragment is written to (a filter over
        // the picture done in place): the renderer is told which units. The rest is for draws the host shades.
        let own_pixel_units = found.own_pixel_units;
        let found = if accelerated { found } else { DrawHints { own_pixel_units, ..DrawHints::default() } };
        let hints = DrawHints {
            overwrites_colour: overwrites && may_colour,
            overwrites_depth: overwrites && may_depth,
            resets_depth,
            ..found
        };
        // The draws that wait go before one that is not added to them: one the host shades, or one the rasterizer is told
        // about.
        let is_told = overwrites || resets_depth || own_pixel_units != 0;
        if accelerated || is_told {
            self.flush_software_batch();
        }
        if accelerated && self.cx.rasterizer.draw_accelerated(self.state, indexed, &hints) {
            trace_count(Counter::HwDraws, 1);
            if PROFILING && let Some(left) = self.cx.rasterizer.take_left_out_draw() {
                crate::draw_facts::log_left_out_draw(self.memory, self.state, indexed, &left);
            }
            return;
        }

        frame_state::line(|| "  draw: vertex shading on the CPU".into());
        trace_count(Counter::SwDraws, 1);
        trace_count(Counter::SwVertices, count.into());
        self.load_vertices(indexed);

        // Draws like this one come in runs, so they are drawn together unless this one has to be seen on its own.
        let batch = &mut self.processor.batch;
        batch.draws += 1;
        if is_told || batch.draws >= MAX_BATCHED_DRAWS || frame_state::is_active() {
            let hints = DrawHints {
                texel_bounds: Default::default(),
                vertex_colour: None,
                vertex_depth: None,
                texel_step_units: 0,
                ..hints
            };
            self.draw_batch(&hints);
        } else {
            batch.open = true;
        }
    }

    /// For a top screen that is shown in another shape than the console's.
    fn wide_scales(&mut self, indexed: bool) -> WideScales {
        let Processor { wide, engine, .. } = &mut *self.processor;
        self.state.draws_wide = wide.enabled && wide.factor != 1.0;
        if !self.state.draws_wide {
            return WideScales::default();
        }
        wide.scales(self.memory, self.state, &*self.cx.rasterizer, &mut **engine, indexed)
    }

    fn can_accelerate(&self, vertices: u32) -> bool {
        // Not geometry shaders: registers keep their values from one run to the next.
        //
        // TODO (wwylele): with strips and fans the vertices that are left in the assembler, if it is not restarted after
        // this draw, should "leak" to the next one. Then they would have to be put into the assembler here, or the draw
        // not be accelerated at all. No game is known to do it.
        let processor = &*self.processor;
        self.state.regs.internal.pipeline.use_gs() != UseGs::YES
            && processor.hardware_shaders
            && processor.assembler.is_empty()
            && !Experiment::CpuVertexShading.on()
            && (matches!(processor.assembler.topology(), TriangleTopology::STRIP | TriangleTopology::FAN)
                || vertices.is_multiple_of(3))
    }

    /// Runs the vertex shader for every vertex of the draw. Its triangles go to the batch.
    fn load_vertices(&mut self, indexed: bool) {
        let _trace = trace_detail("PICA::SoftwareVertexShading");
        if let Some(why) = contradiction(self.state) {
            log::error!(target: "HW.GPU", "A draw is left out: {why}");
            return;
        }
        let pipeline = self.state.regs.internal.pipeline;
        let base = pipeline.vertex_attributes().physical_base_address();
        let (index_addr, index_len) = index_range(&pipeline);
        // Mario & Luigi: Superstar Saga sets a base address for the vertices that is not in memory. (This is looked at
        // for draws without indices as well.)
        let Some(indices) = self.memory.gpu_peek(index_addr, index_len) else { return };
        let count = pipeline.num_vertices();
        if count == 0 {
            return;
        }
        let format = pipeline.index_array().format();

        // What is read here is read when the list is decoded, which may be after the game was told it is done.
        let (lowest, highest) = if indexed {
            self.memory.guard.note_gpu_read(index_addr, index_len, GpuUse::IndexData);
            index_bounds(&indices, format)
        } else {
            (pipeline.vertex_offset(), pipeline.vertex_offset().wrapping_add(count - 1))
        };
        for array in pipeline.vertex_attributes().attribute_loaders() {
            if array.component_count() != 0 && array.byte_count() != 0 {
                let stride = array.byte_count();
                let first = base.offset(array.data_offset()).offset(lowest.wrapping_mul(stride));
                let len = highest.wrapping_sub(lowest).wrapping_add(1).wrapping_mul(stride);
                self.memory.guard.note_gpu_read(first, len, GpuUse::VertexData);
            }
        }

        let entry = self.state.regs.internal.vs.main_offset();
        let mut interpreter = None;
        if count > FEW_VERTICES || pipeline.use_gs() != UseGs::NO {
            self.processor.engine.prepare(&mut self.state.vs, entry);
        } else if !self.processor.engine.prepare_if_ready(&mut self.state.vs, entry) {
            interpreter.insert(Interpreter).prepare(&mut self.state.vs, entry);
        }
        self.reconfigure_geometry();
        self.setup_geometry();
        if self.processor.geometry.needs_index_input() && !indexed {
            log::error!(target: "HW.GPU", "A draw is left out: its geometry shader takes numbers of vertices from indices");
            return;
        }

        let loader = VertexLoader::new(&pipeline);
        let mut unit = ShaderUnit::default();
        let mut cache = VertexCache::new();
        for index in 0..count {
            // Indices do not count from the first vertex.
            let vertex = if !indexed {
                index.wrapping_add(pipeline.vertex_offset())
            } else if format == IndexFormat::BYTE {
                indices.read::<u8>(index as usize).unwrap_or(0).into()
            } else {
                indices.read::<u16>(index as usize * 2).unwrap_or(0).into()
            };
            if indexed && self.processor.geometry.needs_index_input() {
                self.processor.geometry.submit_index(vertex);
                continue;
            }
            if indexed && let Some(output) = cache.find(vertex) {
                let output = *output;
                self.submit_vertex(&output);
                continue;
            }
            let config = &self.state.regs.internal.vs;
            unit.load_input(config, &loader.load(self.memory, base, vertex, &self.state.default_attributes));
            match &interpreter {
                Some(interpreter) => interpreter.run(&self.state.vs, &mut unit, None),
                None => self.processor.engine.run(&self.state.vs, &mut unit, None),
            }
            let output = unit.output(config);
            if indexed {
                cache.add(vertex, &output);
            }
            self.submit_vertex(&output);
        }
    }

    fn reconfigure_geometry(&mut self) {
        let geometry = &mut self.processor.geometry;
        if !geometry.is_empty() {
            log::error!(target: "HW.GPU", "Vertices still wait for the geometry shader when a draw begins: they are dropped");
            *geometry = GeometryPipeline::new();
        }
        geometry.reconfigure(&self.state.regs.internal);
    }
    fn setup_geometry(&mut self) {
        let processor = &mut *self.processor;
        processor.geometry.setup(&self.state.regs.internal, &mut self.state.gs, &mut *processor.engine);
    }
    /// From the vertex shader by way of the geometry shader and the assembler to the batch.
    fn submit_vertex(&mut self, output: &AttributeBuffer) {
        let Processor { geometry, assembler, batch, engine, emitted, .. } = &mut *self.processor;
        let PicaState { regs, gs, .. } = &mut *self.state;
        geometry.submit_vertex(&regs.internal, gs, &mut **engine, output, emitted);
        for (winding, vertex) in emitted.drain(..) {
            if winding {
                assembler.set_winding();
            }
            assembler.submit(&OutputVertex::new(&regs.internal.rasterizer, &vertex), &mut batch.triangles);
        }
    }
}

/// The last 64 vertices that were shaded. The oldest goes first.
struct VertexCache {
    /// Indices have at most 16 bits, so this is none.
    vertices: [u32; 64],
    outputs: [AttributeBuffer; 64],
    next: usize,
}
impl VertexCache {
    fn new() -> Self {
        Self { vertices: [u32::MAX; 64], outputs: [AttributeBuffer::zeroed(); 64], next: 0 }
    }
    fn find(&self, vertex: u32) -> Option<&AttributeBuffer> {
        self.vertices.iter().position(|&it| it == vertex).map(|at| &self.outputs[at])
    }
    fn add(&mut self, vertex: u32, output: &AttributeBuffer) {
        self.vertices[self.next] = vertex;
        self.outputs[self.next] = *output;
        self.next = (self.next + 1) % 64;
    }
}
