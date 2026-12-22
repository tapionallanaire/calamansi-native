// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: a draw whose vertices are shaded here, one by one as somebody asks for them.

use super::cover::{Point, clip, signed_area};
use crate::accelerated::index_range;
use crate::core::{DrawSetup, Luts, MAX_COVER_VERTICES, PicaState};
use crate::regs::{CullMode, IndexFormat, RasterizerRegs, RegsInternal, TriangleTopology, UseGs};
use crate::shader::{
    AttributeBuffer, Interpreter, OutputVertex, PROGRAM_WORDS, ShaderEngine, ShaderSetup, ShaderUnit, VertexLoader,
};
use crate::wide_screen::{WideScales, widen};
use crate::{F24, frame_state};
use cal3ds_api::PAddr;
use cal3ds_mem::{GuestMemory, GuestSlice};
use std::ops::RangeInclusive;

/// Vertices of what is looked at vertex by vertex: two triangles at the most.
pub(super) const QUAD: RangeInclusive<u32> = 3..=6;
/// Pieces smaller than this, in square pixels of the console, are what rounding leaves along the edges that two
/// triangles share.
pub(super) const SLIVER: f32 = 1e-3;
/// How far outside of the depth range still counts as inside.
pub(super) const DEPTH_TOLERANCE: f32 = 1e-4;

/// The registers of a draw, and its vertices as far as they were asked for.
pub(super) struct Draw<'a> {
    memory: &'a GuestMemory,
    pub regs: &'a RegsInternal,
    pub luts: &'a Luts,
    pub vs: &'a mut ShaderSetup,
    pub gs: &'a mut ShaderSetup,
    defaults: &'a AttributeBuffer,
    pub wide: WideScales,
    pub setup: DrawSetup,
    indexed: bool,
    engine: &'a mut dyn ShaderEngine,
    shading: Option<Shading<'a>>,
}
struct Shading<'a> {
    base: PAddr,
    /// `None` if the vertices come one after the other.
    indices: Option<GuestSlice<'a>>,
    loader: VertexLoader,
    /// Registers that the program does not set keep their value from vertex to vertex.
    unit: ShaderUnit,
    /// The engine does not have the program yet.
    interpreted: bool,
    vertices: Vec<OutputVertex>,
}

impl<'a> Draw<'a> {
    pub fn new(
        memory: &'a GuestMemory,
        pica: &'a mut PicaState,
        engine: &'a mut dyn ShaderEngine,
        indexed: bool,
    ) -> Self {
        let PicaState { regs, vs, gs, luts, default_attributes, wide, draw, .. } = pica;
        Self {
            memory,
            regs: &regs.internal,
            luts,
            vs,
            gs,
            defaults: default_attributes,
            wide: *wide,
            setup: *draw,
            indexed,
            engine,
            shading: None,
        }
    }
    pub fn count(&self) -> usize {
        self.regs.pipeline.num_vertices() as usize
    }
    /// Whether the draw is one whose triangles can be told from its vertices alone.
    pub fn is_plain(&self) -> bool {
        self.regs.pipeline.use_gs() == UseGs::NO && self.setup.assembler_empty
    }
    /// Whether it is such a draw of so many vertices, and they can be shaded here. Comes before any vertex is asked for.
    pub fn can_shade(&mut self, counts: RangeInclusive<u32>) -> bool {
        self.is_plain() && counts.contains(&self.regs.pipeline.num_vertices()) && self.begin(false)
    }
    fn begin(&mut self, compiled: bool) -> bool {
        if self.shading.is_none() {
            self.shading = self.shading(compiled);
        }
        self.shading.is_some()
    }
    fn shading(&mut self, compiled: bool) -> Option<Shading<'a>> {
        let (pipeline, entry) = (&self.regs.pipeline, self.regs.vs.main_offset());
        if entry as usize >= PROGRAM_WORDS {
            return None;
        }
        let indices = if self.indexed {
            let (addr, len) = index_range(pipeline);
            Some(self.memory.gpu_peek(addr, len)?)
        } else {
            None
        };
        let interpreted = if compiled {
            self.engine.prepare(self.vs, entry);
            false
        } else {
            !self.engine.prepare_if_ready(self.vs, entry)
        };
        Some(Shading {
            base: pipeline.vertex_attributes().physical_base_address(),
            indices,
            loader: VertexLoader::new(pipeline),
            unit: ShaderUnit::default(),
            interpreted,
            vertices: Vec::new(),
        })
    }
    /// The outputs that are on, in their order. Vertices are shaded in the order of the draw.
    fn shade(&self, shading: &mut Shading<'a>, index: usize) -> AttributeBuffer {
        let vertex = match (&shading.indices, self.regs.pipeline.index_array().format()) {
            (None, _) => (index as u32).wrapping_add(self.regs.pipeline.vertex_offset()),
            (Some(indices), IndexFormat::BYTE) => indices.read::<u8>(index).unwrap_or(0).into(),
            (Some(indices), _) => indices.read::<u16>(index * 2).unwrap_or(0).into(),
        };
        let input = shading.loader.load(self.memory, shading.base, vertex, self.defaults);
        shading.unit.load_input(&self.regs.vs, &input);
        if shading.interpreted {
            Interpreter.run(self.vs, &mut shading.unit, None);
        } else {
            self.engine.run(self.vs, &mut shading.unit, None);
        }
        shading.unit.output(&self.regs.vs)
    }
    /// A vertex as the shader puts it out, without the scales of a wider screen. Those before it are shaded first.
    pub fn vertex(&mut self, index: usize) -> OutputVertex {
        let mut shading = self.shading.take().expect("`can_shade` comes first");
        while shading.vertices.len() <= index {
            let next = shading.vertices.len();
            let output = self.shade(&mut shading, next);
            shading.vertices.push(OutputVertex::new(&self.regs.rasterizer, &output));
        }
        self.shading.insert(shading).vertices[index]
    }
    pub fn wide_vertex(&mut self, index: usize) -> OutputVertex {
        let mut vertex = self.vertex(index);
        widen(&self.wide, &mut vertex, 0.0);
        vertex
    }
    /// All vertices of a quad if they are in front of the viewer at one distance: then what goes in a straight line at
    /// the vertices does so at every pixel between them.
    pub fn flat_quad(&mut self) -> Option<&[OutputVertex]> {
        if !self.can_shade(QUAD) {
            return None;
        }
        let first_w = self.vertex(0).position[3].get();
        for index in 0..self.count() {
            let w = self.vertex(index).position[3].get();
            // Written so that values that are not numbers fall on the side they do in the C++.
            if !(w > 0.0) || (w - first_w).abs() > 1e-5 * first_w {
                return None;
            }
        }
        self.shading.as_ref().map(|shading| &shading.vertices[..])
    }
    /// Calls `each` with the outputs that are on of each vertex. `false` if they cannot be shaded.
    pub fn for_outputs(&mut self, mut each: impl FnMut(&AttributeBuffer)) -> bool {
        let Some(mut shading) = self.shading(false) else { return false };
        for index in 0..self.count() {
            each(&self.shade(&mut shading, index));
        }
        true
    }

    /// Calls `sink` with each triangle that is drawn, as a convex polygon in pixels of the console from the corner of
    /// the viewport, cut to what the GPU draws of it, until it returns `false`.
    ///
    /// `false` if nothing can be said of the triangles.
    pub fn for_drawn_triangles(&mut self, most_vertices: u32, mut sink: impl FnMut(&[Point]) -> bool) -> bool {
        let regs = self.regs;
        let topology = regs.pipeline.triangle_topology();
        let count = regs.pipeline.num_vertices();
        let is_list = is_list(topology);
        let [width, height] = viewport_size(&regs.rasterizer);
        // A mesh is shaded with the vertex shader made into host code, which is made for it here once if the host has
        // not been shading on the CPU with it: hundreds of vertices with every frame are too many for the interpreter
        // that a few vertices are given to.
        if !self.is_plain()
            || !(3..=most_vertices).contains(&count)
            || is_list && !count.is_multiple_of(3)
            || !(width >= 1.0 && height >= 1.0)
            || !self.begin(count > MAX_COVER_VERTICES)
        {
            return false;
        }
        let count = count as usize;
        let mut at = Vec::with_capacity(count);
        for index in 0..count {
            let position = self.wide_vertex(index).position.map(F24::get);
            if !position.iter().all(|value| value.is_finite()) {
                return false;
            }
            at.push(position);
        }

        let kept = kept_side(regs.rasterizer.cull_mode());
        let (mut drawn, mut next, mut shape) = (Vec::new(), Vec::new(), Vec::new());
        for triangle in 0..if is_list { count / 3 } else { count - 2 } {
            let corners = match topology {
                _ if is_list => [triangle * 3, triangle * 3 + 1, triangle * 3 + 2],
                // A strip takes the vertices of every other triangle the other way round.
                TriangleTopology::STRIP if triangle % 2 == 1 => [triangle + 1, triangle, triangle + 2],
                TriangleTopology::STRIP => [triangle, triangle + 1, triangle + 2],
                _ => [0, triangle + 1, triangle + 2],
            }
            .map(|index| at[index]);
            // A triangle that is wholly beyond one side of the viewport covers nothing of it, and neither does what the
            // cuts below leave of it: no more is done with it. Of a backdrop around the camera most triangles are such.
            let beyond =
                |axis: usize| corners.iter().all(|p| p[axis] > p[3]) || corners.iter().all(|p| p[axis] < -p[3]);
            if beyond(0) || beyond(1) {
                continue;
            }
            // What lies far beside the viewport is cut off too, a band of a quarter of it left around: a corner close to
            // the plane of the eye lands millions of pixels out, too far to say where its edges pass a pixel
            // (`FAR_OUT`), and its triangle was then not counted on, though what it covers of the viewport is plain. A
            // backdrop around the camera has such triangles whenever the camera turns one of them edge on.
            const BAND: f32 = 1.5;
            // What is in front of the depth range, behind it or behind the eye is cut off, as the console and the host do
            // (a box around the scene, as a game may clear with, has faces that reach behind the range).
            let cuts: [fn(&[f32; 4]) -> f32; 7] = [
                |p| p[3] - 1e-6,
                |p| p[3] * DEPTH_TOLERANCE - p[2],
                |p| p[2] + p[3] * (1.0 + DEPTH_TOLERANCE),
                |p| p[3] * BAND - p[0],
                |p| p[3] * BAND + p[0],
                |p| p[3] * BAND - p[1],
                |p| p[3] * BAND + p[1],
            ];
            drawn.clear();
            drawn.extend(corners);
            for cut in cuts {
                clip(&drawn, &mut next, cut);
                std::mem::swap(&mut drawn, &mut next);
            }
            // A corner too far out to say where its edges pass to a part of a pixel: such a triangle is not counted on.
            const FAR_OUT: f32 = 1e5;
            shape.clear();
            shape.extend(drawn.iter().map(|[x, y, _, w]| [(x / w + 1.0) * width / 2.0, (y / w + 1.0) * height / 2.0]));
            if shape.len() < 3 || !shape.as_flattened().iter().all(|value| value.abs() < FAR_OUT) {
                continue;
            }
            let area = signed_area(&shape);
            if kept.is_some_and(|kept| !(area * kept > 0.0)) || !(area.abs() > SLIVER) {
                continue;
            }
            if !sink(&shape) {
                break;
            }
        }
        true
    }

    /// The box around the vertices of a small draw. `None` if one of them is behind the eye: its triangle can reach
    /// anywhere.
    pub fn bounds(&mut self, wide: bool) -> Option<super::DrawBox> {
        if !self.can_shade(1..=6) {
            return None;
        }
        let mut bounds = super::DrawBox {
            left: 1.0,
            right: -1.0,
            bottom: 1.0,
            top: -1.0,
            max_abs_ndc: 0.0,
            min_w: f32::MAX,
            max_w: 0.0,
            min_z: f32::MAX,
            max_z: f32::MIN,
        };
        for index in 0..self.count() {
            let vertex = if wide { self.wide_vertex(index) } else { self.vertex(index) };
            let [x, y, z, w] = vertex.position.map(F24::get);
            let [x, y, z] = [x / w, y / w, z / w];
            if !(w > 0.0) || ![x, y, z].iter().all(|value| value.is_finite()) {
                return None;
            }
            bounds.left = bounds.left.min(x.clamp(-1.0, 1.0));
            bounds.right = bounds.right.max(x.clamp(-1.0, 1.0));
            bounds.bottom = bounds.bottom.min(y.clamp(-1.0, 1.0));
            bounds.top = bounds.top.max(y.clamp(-1.0, 1.0));
            bounds.max_abs_ndc = bounds.max_abs_ndc.max(x.abs()).max(y.abs());
            bounds.min_w = bounds.min_w.min(w);
            bounds.max_w = bounds.max_w.max(w);
            bounds.min_z = bounds.min_z.min(z);
            bounds.max_z = bounds.max_z.max(z);
        }
        Some(bounds)
    }
}

pub(super) fn is_list(topology: TriangleTopology) -> bool {
    matches!(topology, TriangleTopology::LIST | TriangleTopology::SHADER)
}
/// Sign of the area on the screen of the triangles that are drawn, with the vertices in the order the triangle is put
/// together in: what the software rasterizer goes by. `None` if both ways are.
pub(super) fn kept_side(mode: CullMode) -> Option<f32> {
    match mode {
        CullMode::KEEP_COUNTER_CLOCKWISE => Some(1.0),
        CullMode::KEEP_CLOCKWISE => Some(-1.0),
        _ => None,
    }
}
/// In pixels of the console.
pub(super) fn viewport_size(regs: &RasterizerRegs) -> Point {
    [regs.viewport_size_x(), regs.viewport_size_y()].map(|half| F24::from_raw(half).get() * 2.0)
}
/// Where a vertex lands in the target, in pixels of the console.
pub(super) fn target_pixel(regs: &RasterizerRegs, vertex: &OutputVertex) -> Point {
    let half = [regs.viewport_size_x(), regs.viewport_size_y()].map(|half| F24::from_raw(half).get());
    let corner = [regs.viewport_corner().x() as f32, regs.viewport_corner().y() as f32];
    let w = vertex.position[3].get();
    [0, 1].map(|axis| (vertex.position[axis].get() / w + 1.0) * half[axis] + corner[axis])
}
/// The coordinates that a texture unit is read at.
pub(super) fn coordinates(regs: &RegsInternal, vertex: &OutputVertex, unit: usize) -> Point {
    match unit {
        0 => vertex.tc0,
        2 if !regs.texturing.main_config().texture2_use_coord1() => vertex.tc2,
        _ => vertex.tc1,
    }
    .map(F24::get)
}
/// A line of the frame dump about the draw.
pub(super) fn dump(text: impl FnOnce() -> String) {
    frame_state::line(|| format!("  draw: {}", text()));
}
