// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: draws from guest memory through a small vertex shader, and coverage against a second way of
//! working it out. The tests of the C++ for the texture units and the edges of the viewport are here too.

use super::cover::{EdgeCoverage, PixelGrid};
use super::*;
use crate::accelerated::tests::Random;
use crate::core::{PicaCore, UsedOfLight};
use crate::regs::{
    CullMode, IndexFormat, LightingBumpMode, LightingConfig, LightingLutInput, LightingRegs, TevStageConfig,
    TriangleTopology, VertexAttributeFormat, base, shader_id,
};
use crate::wide_screen::WideScales;
use bytemuck::Zeroable;
use std::sync::Arc;

const VERTICES: PAddr = PAddr(0x1800_0000);
const INDICES: u32 = 0x10_0000;
const TARGET: PAddr = PAddr(0x1820_0000);
const TEXTURE: PAddr = PAddr(0x1828_0000);

/// Position, coordinates 0 and 1, colour, coordinates 2.
type Vertex = [[f32; 4]; 4];

/// Raw float24. Rounds down.
pub(crate) fn raw(value: f32) -> u32 {
    let bits = value.to_bits();
    if value == 0.0 { 0 } else { bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF }
}

struct Bench {
    memory: Arc<GuestMemory>,
    core: PicaCore,
    caches: FactCaches,
    programs: ProgramAnalysis,
    indexed: bool,
}
impl Bench {
    /// A target of 64x32 that the viewport covers, and a shader that passes four attributes on.
    fn new() -> Self {
        let memory = GuestMemory::new(false).unwrap();
        let mut core = PicaCore::new(memory.clone());
        let state = &mut core.state;
        state.draw.assembler_empty = true;
        let moves: [u32; 4] = std::array::from_fn(|n| 0x13 << 26 | (n as u32) << 21 | (n as u32) << 12);
        state.vs.write_program(0, &moves);
        state.vs.write_program(4, &[0x22 << 26]);
        state.vs.write_swizzles(0, &[0x1B << 5 | 0xF]);
        let regs = &mut state.regs.internal;
        let words = regs.words_mut();
        words[(base::VS + 0x09) as usize] = 0xA000_0003; // attributes
        words[(base::VS + 0x0A) as usize] = 0;
        words[(base::VS + 0x0B) as usize] = 0x7654_3210;
        words[(base::VS + shader_id::OUTPUT_MASK) as usize] = 0xF;
        words[0x04F] = 4;
        words[0x050..0x054].copy_from_slice(&[0x0302_0100, 0x0F0E_0D0C, 0x0B0A_0908, 0x1F1F_1716]);
        let arrays = regs.pipeline.vertex_attributes_mut();
        arrays.set_base_address(VERTICES.0 / 16);
        arrays.set_max_attribute_index(3);
        let loader = &mut arrays.attribute_loaders_mut()[0];
        loader.set_byte_count(64);
        loader.set_component_count(4);
        (0..4).for_each(|n| loader.set_component(n as usize, n));
        (0..4).for_each(|n| arrays.set_format(n, VertexAttributeFormat::FLOAT, 4));
        regs.pipeline.index_array_mut().set_offset(INDICES);
        let target = regs.framebuffer.framebuffer_mut();
        target.set_width(64);
        target.set_height_minus_1(31);
        target.set_flip(true);
        target.set_color_buffer_address(TARGET.0 / 8);
        let mut bench =
            Self { memory, core, caches: FactCaches::default(), programs: ProgramAnalysis::default(), indexed: false };
        bench.viewport(0, 0, 64.0, 32.0);
        bench.topology(TriangleTopology::LIST);
        bench
    }
    fn regs(&mut self) -> &mut RegsInternal {
        &mut self.core.state.regs.internal
    }
    fn viewport(&mut self, x: i32, y: i32, width: f32, height: f32) {
        let regs = &mut self.regs().rasterizer;
        regs.set_viewport_size_x(raw(width / 2.0));
        regs.set_viewport_size_y(raw(height / 2.0));
        regs.viewport_corner_mut().set_x(x);
        regs.viewport_corner_mut().set_y(y);
    }
    fn topology(&mut self, topology: TriangleTopology) {
        self.regs().pipeline.set_triangle_topology(topology);
    }
    fn put(&mut self, vertices: &[Vertex]) {
        assert!(self.memory.write_phys(VERTICES, bytemuck::cast_slice(vertices)));
        self.regs().pipeline.set_num_vertices(vertices.len() as u32);
    }
    fn positions(&mut self, positions: &[[f32; 4]]) {
        self.put(&positions.iter().map(|&at| [at, [0.0; 4], [0.0; 4], [0.0; 4]]).collect::<Vec<_>>());
    }
    fn draw<'a>(&'a mut self, engine: &'a mut dyn ShaderEngine) -> Draw<'a> {
        Draw::new(&self.memory, &mut self.core.state, engine, self.indexed)
    }
    fn facts(&mut self) -> Box<dyn DrawFacts + '_> {
        let Self { memory, core, caches, programs, indexed } = self;
        facts(memory, &mut core.state, Box::leak(Box::new(Interpreter)), caches, programs, *indexed, None)
    }
    fn hints(&mut self) -> DrawHints {
        let Self { memory, core, caches, programs, indexed } = self;
        hints(memory, &mut core.state, &mut Interpreter, caches, programs, *indexed, true)
    }
    /// Of a small draw, without the analysis of its program.
    fn covers(&mut self) -> Option<bool> {
        let mut cache = CoverCache::default();
        cache.covers_viewport(&mut self.draw(&mut Interpreter), &mut |_| 1)
    }
}
/// Two triangles over a box.
fn quad([left, right]: [f32; 2], [bottom, top]: [f32; 2]) -> [[f32; 2]; 6] {
    [[left, bottom], [right, bottom], [right, top], [left, bottom], [right, top], [left, top]]
}
const FULL: [f32; 2] = [-1.0, 1.0];
fn at(points: &[[f32; 2]], z: f32, w: f32) -> Vec<[f32; 4]> {
    points.iter().map(|[x, y]| [x * w, y * w, z * w, w]).collect()
}

#[test]
fn full_screen_quads_cover_their_viewport() {
    let mut bench = Bench::new();
    let mut check = |points: &[[f32; 2]], covers| {
        bench.positions(&at(points, -0.5, 1.0));
        assert_eq!(bench.covers(), covers, "{points:?}");
    };
    check(&quad(FULL, FULL), Some(true));
    // Pixels are 1/32 wide and 1/16 high in these coordinates.
    check(&quad([-1.0 + 0.4 / 32.0, 1.0], FULL), Some(false));
    check(&quad([-1.0 + 0.5 / 32.0, 1.0], FULL), None);
    check(&quad([-1.02, 1.02], [-1.02, 1.02]), Some(true));
    check(&quad([-9.0, 7.0], [-5.0, 30.0]), Some(true));
    check(&quad([-0.5, 1.0], FULL), None);
    // One triangle twice.
    let mut points = quad(FULL, FULL);
    points.copy_within(..3, 3);
    check(&points, None);
    // One alone, far larger than the viewport.
    check(&[[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]], Some(true));
    // Triangles that do not meet: they overlap, or leave a gap.
    let mut points = quad(FULL, FULL);
    (points[3], points[4]) = ([-1.0, -1.02], [1.02, 1.0]);
    check(&points, Some(true));
    let mut points = quad(FULL, FULL);
    (points[3], points[4]) = ([-1.02, -1.0], [1.0, 1.02]);
    check(&points, None);
}

#[test]
fn coverage_goes_by_depth_and_facing() {
    let mut bench = Bench::new();
    for (z, w, covers) in [
        (0.0, 1.0, true),
        (-1.0, 1.0, true),
        (-1.0001, 1.0, true),
        (0.001, 1.0, false),
        (-1.01, 1.0, false),
        (-0.5, 600.0, true),
        (-0.5, 0.0, false),
        (-0.5, -1.0, false),
        (f32::NAN, 1.0, false),
        (-0.5, f32::NAN, false),
    ] {
        bench.positions(&at(&quad(FULL, FULL), z, w));
        assert_eq!(bench.covers().is_some(), covers, "{z} {w}");
    }
    let mut fan = at(&[[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]], -0.5, 1.0);
    let list = at(&quad(FULL, FULL), -0.5, 1.0);
    for turned in [false, true] {
        for (topology, points) in [
            (TriangleTopology::LIST, list.clone()),
            (TriangleTopology::FAN, fan.clone()),
            (TriangleTopology::STRIP, vec![fan[0], fan[1], fan[3], fan[2]]),
            // The same as a mesh, with a triangle that shows nothing.
            (TriangleTopology::FAN, [&fan[..], &fan[3..]].concat()),
        ] {
            let points: Vec<_> =
                if turned { points.iter().map(|&[x, y, z, w]| [y, x, z, w]).collect() } else { points };
            bench.topology(topology);
            bench.positions(&points);
            for (mode, covers) in [
                (CullMode::KEEP_ALL, true),
                (CullMode::KEEP_COUNTER_CLOCKWISE, !turned),
                (CullMode::KEEP_CLOCKWISE, turned),
            ] {
                bench.regs().rasterizer.set_cull_mode(mode);
                assert_eq!(bench.covers().is_some(), covers, "{topology:?} {turned} {mode:?}");
            }
        }
    }
    // Vertices left from the draw before, or a geometry shader.
    bench.regs().rasterizer.set_cull_mode(CullMode::KEEP_ALL);
    bench.positions(&fan);
    assert!(bench.covers().is_some());
    bench.core.state.draw.assembler_empty = false;
    assert_eq!(bench.covers(), None);
    bench.core.state.draw.assembler_empty = true;
    bench.regs().pipeline.set_use_gs(UseGs::YES);
    assert_eq!(bench.covers(), None);
    bench.regs().pipeline.set_use_gs(UseGs::NO);
    // A shape wider than the console's narrows what is drawn.
    bench.core.state.wide = WideScales { flat: 15.0 / 16.0, ..WideScales::default() };
    assert_eq!(bench.covers(), None);
    fan.iter_mut().for_each(|vertex| vertex[1] *= 1.1);
    bench.positions(&fan);
    assert_eq!(bench.covers(), Some(true));
}

#[test]
fn vertices_come_by_index_or_offset() {
    let mut bench = Bench::new();
    let corners = [[9.0, 9.0], [-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    let order = [1u16, 2, 3, 1, 3, 4];
    let indices = VERTICES.offset(INDICES);
    bench.positions(&at(&corners, -0.5, 1.0));
    bench.regs().pipeline.set_num_vertices(6);
    bench.indexed = true;
    bench.regs().pipeline.index_array_mut().set_format(IndexFormat::SHORT);
    assert!(bench.memory.write_phys(indices, bytemuck::cast_slice(&order)));
    assert_eq!(bench.covers(), Some(true));
    bench.regs().pipeline.index_array_mut().set_format(IndexFormat::BYTE);
    assert_eq!(bench.covers(), None);
    assert!(bench.memory.write_phys(indices, &order.map(|index| index as u8)));
    assert_eq!(bench.covers(), Some(true));
    // Nowhere in memory.
    bench.regs().pipeline.index_array_mut().set_offset(0x0FFF_FFF0);
    assert_eq!(bench.covers(), None);
    bench.indexed = false;
    bench.topology(TriangleTopology::FAN);
    bench.regs().pipeline.set_num_vertices(4);
    assert_eq!(bench.covers(), None);
    bench.regs().pipeline.set_vertex_offset(1);
    assert_eq!(bench.covers(), Some(true));
}

/// Whether a triangle in clip space draws the point, worked out without cutting it. `slack` lets points in that are a
/// little outside.
fn draws([a, b, c]: [[f32; 4]; 3], [x, y]: [f64; 2], keeps: Option<f32>, slack: f64) -> bool {
    let [a, b, c] = [a, b, c].map(|vertex| vertex.map(f64::from));
    let cross = |p: [f64; 4], q: [f64; 4]| {
        (p[1] * q[3] - p[3] * q[1]) * x + (p[3] * q[0] - p[0] * q[3]) * y + (p[0] * q[1] - p[1] * q[0])
    };
    let volume =
        a[0] * (b[1] * c[3] - b[3] * c[1]) - a[1] * (b[0] * c[3] - b[3] * c[0]) + a[3] * (b[0] * c[1] - b[1] * c[0]);
    if volume == 0.0 || keeps.is_some_and(|keeps| volume * f64::from(keeps) <= 0.0) {
        return false;
    }
    // Shares of the vertices, each divided by its w.
    let shares = [cross(b, c), cross(c, a), cross(a, b)].map(|share| share / volume);
    let one_by_w: f64 = shares.iter().sum();
    let z: f64 = shares.iter().zip([a, b, c]).map(|(share, vertex)| share * vertex[2]).sum();
    one_by_w > 0.0
        && shares.iter().all(|&share| share >= -slack * one_by_w.max(share.abs()))
        && (-1.0 - 1e-4 - slack..=1e-4 + slack).contains(&z)
}

/// Meshes around the viewport: a grid with some of its corners moved, seen from an angle, and now and then with a hole.
fn random_mesh(random: &mut Random, cells: usize) -> Vec<[f32; 4]> {
    let mut part = |from: f32, to: f32| from + (to - from) * (random.next() >> 8) as f32 / (1 << 24) as f32;
    let reach = part(0.97, 1.6);
    let (tilt_x, tilt_y, near) = (part(-0.6, 0.6), part(-0.6, 0.6), part(-1.1, -0.2));
    let grid: Vec<_> = (0..(cells + 1) * (cells + 1))
        .map(|n| {
            let [x, y] = [n % (cells + 1), n / (cells + 1)].map(|at| at as f32 / cells as f32 * 2.0 - 1.0);
            let w = 1.0 + tilt_x * x + tilt_y * y;
            let bend = 0.3 / cells as f32;
            [x * reach * w + part(-bend, bend), y * reach * w + part(-bend, bend), near * w, w]
        })
        .collect();
    let mut mesh = Vec::new();
    for n in (0..cells * cells).map(|n| n / cells * (cells + 1) + n % cells) {
        let [a, b, c, d] = [n, n + 1, n + cells + 2, n + cells + 1].map(|n| grid[n]);
        mesh.extend([a, b, c, a, c, d]);
    }
    if random.next().is_multiple_of(3) {
        let hole = random.next() as usize % (mesh.len() / 3) * 3;
        mesh.drain(hole..hole + 3);
    }
    mesh
}

/// Everything that is said to be covered is, by a test of single points, and nearly everything that is covered is said to
/// be.
#[test]
fn coverage_agrees_with_points() {
    const SIZE: [usize; 2] = [40, 24];
    let mut bench = Bench::new();
    bench.viewport(0, 0, SIZE[0] as f32, SIZE[1] as f32);
    let mut random = Random(0x3D5);
    let mut seen = [0; 6];
    for round in 0..600 {
        let cells = 1 + round % 4;
        let mesh = random_mesh(&mut random, cells);
        let keeps = [None, Some(1.0), Some(-1.0)][if round % 7 == 0 { 2 } else { round % 2 }];
        bench.regs().rasterizer.set_cull_mode(match keeps {
            None => CullMode::KEEP_ALL,
            Some(1.0) => CullMode::KEEP_COUNTER_CLOCKWISE,
            _ => CullMode::KEEP_CLOCKWISE,
        });
        bench.positions(&mesh);
        // As the memory and the shader have it.
        let triangles: Vec<[[f32; 4]; 3]> = mesh
            .as_chunks()
            .0
            .iter()
            .map(|corners| corners.map(|corner| corner.map(|at| F24::new(at).get())))
            .collect();
        let covered = |x: f64, y: f64, slack| {
            let point = [x / SIZE[0] as f64 * 2.0 - 1.0, y / SIZE[1] as f64 * 2.0 - 1.0];
            triangles.iter().any(|&triangle| draws(triangle, point, keeps, slack))
        };
        let middles = |slack| {
            (0..SIZE[0] * SIZE[1]).all(|n| covered((n % SIZE[0]) as f64 + 0.5, (n / SIZE[0]) as f64 + 0.5, slack))
        };
        let (surely, maybe) = (middles(-1e-4), middles(2e-4));

        let mut cache = CoverCache::default();
        let mut engine = Interpreter;
        let large = cache.large_mesh_covers(&mut bench.draw(&mut engine), 1, true);
        assert!(maybe || large.is_none(), "round {round}");
        assert!(!surely || large.is_some(), "round {round}");
        let mut claims = vec![large];
        if mesh.len() <= 36 {
            let small = bench.covers();
            // Pieces of up to a hundredth of a pixel are let go, so the middle of a pixel may just lie in one.
            assert!(maybe || small.is_none(), "round {round}");
            claims.push(small);
            seen[2] += usize::from(small.is_some());
            seen[3] += usize::from(small == Some(true));
            seen[4] += usize::from(surely && small.is_none());
        }
        // Up to the edges: many points along them and some between.
        if claims.contains(&Some(true)) {
            for n in 0..400 {
                let along = (random.next() >> 8) as f64 / (1 << 24) as f64;
                let across = (random.next() >> 8) as f64 / (1 << 24) as f64;
                let [width, height] = SIZE.map(|size| size as f64);
                let (x, y) = match n % 5 {
                    0 => (along * width, 0.02),
                    1 => (along * width, height - 0.02),
                    2 => (0.02, along * height),
                    3 => (width - 0.02, along * height),
                    _ => (along * width, across * height),
                };
                let (x, y) = (x.clamp(0.02, width - 0.02), y.clamp(0.02, height - 0.02));
                assert!(covered(x, y, 1e-3), "round {round}: {x} {y}");
            }
        }
        seen[0] += usize::from(large.is_some());
        seen[1] += usize::from(large == Some(true));
        seen[5] += usize::from(!maybe);
    }
    // Enough of each kind to mean something.
    assert!(seen[0] > 100 && seen[1] > 80 && seen[2] > 60 && seen[3] > 50 && seen[5] > 100, "{seen:?}");
    // Gaps between the middles of pixels may add up to too much.
    assert!(seen[4] < 5, "{seen:?}");
}

#[test]
fn a_mesh_that_does_not_cover_is_left_alone_for_a_while() {
    let mut bench = Bench::new();
    let mut cache = CoverCache::default();
    let mut engine = Interpreter;
    bench.positions(&at(&quad([-0.5, 1.0], FULL), -0.5, 1.0));
    for _ in 0..3 {
        assert_eq!(cache.large_mesh_covers(&mut bench.draw(&mut engine), 7, false), None);
    }
    bench.positions(&at(&quad(FULL, FULL), -0.5, 1.0));
    for _ in 0..512 {
        assert_eq!(cache.large_mesh_covers(&mut bench.draw(&mut engine), 7, false), None);
    }
    assert_eq!(cache.large_mesh_covers(&mut bench.draw(&mut engine), 8, true), Some(true));
    assert_eq!(cache.large_mesh_covers(&mut bench.draw(&mut engine), 7, false), Some(false));
    // Its misses count from the start again, and the oldest of nine is forgotten.
    bench.positions(&at(&quad([-0.5, 1.0], FULL), -0.5, 1.0));
    for state in [7, 7, 7].into_iter().chain(10..18) {
        assert_eq!(cache.large_mesh_covers(&mut bench.draw(&mut engine), state, false), None);
    }
    bench.positions(&at(&quad(FULL, FULL), -0.5, 1.0));
    assert_eq!(cache.large_mesh_covers(&mut bench.draw(&mut engine), 7, false), Some(false));
}

#[test]
fn pixel_grids_of_any_width_fill_up() {
    let mut bits = Vec::new();
    for columns in [1, 63, 64, 65, 128, 130, 1024] {
        let mut grid = PixelGrid::new(&mut bits, [columns, 3]);
        let split = columns as f32 / 3.0;
        assert!(!grid.is_full());
        grid.fill(&[[0.0, 0.0], [split, 0.0], [split, 3.0], [0.0, 3.0]]);
        assert_eq!(grid.is_full(), columns as f32 - split < 0.5);
        grid.fill(&[[split, 0.0], [columns as f32, 0.0], [columns as f32, 3.0], [split, 3.0]]);
        assert!(grid.is_full(), "{columns}");
    }
}

/// `ViewportEdgeCoverage` of the C++ tests.
#[test]
fn edges_are_covered_without_gaps() {
    const W: f32 = 480.0;
    const H: f32 = 400.0;
    let covers = |polygons: &[&[[f32; 2]]]| {
        let mut coverage = EdgeCoverage::default();
        polygons.iter().for_each(|polygon| coverage.add(polygon, [W, H]));
        coverage.covers_all([W, H])
    };
    let area =
        |left: f32, right: f32, bottom: f32, top: f32| [[left, bottom], [right, bottom], [right, top], [left, top]];
    let halves = [[[0.0, 0.0], [W, 0.0], [W, H]], [[0.0, 0.0], [W, H], [0.0, H]]];
    assert!(covers(&[&halves[0], &halves[1]]));
    assert!(!covers(&[&halves[0]]));
    // This covers the middles of all pixels, but not all pixels of a larger target.
    assert!(!covers(&[&area(0.4, W - 0.4, 0.4, H - 0.4)]));
    // A seam from cutting is let go, a gap of a fifth of a pixel is not.
    let left = area(-10.0, W / 2.0, -10.0, H + 10.0);
    assert!(covers(&[&left, &area(W / 2.0 + 0.0005, W + 10.0, -10.0, H + 10.0)]));
    assert!(!covers(&[&left, &area(W / 2.0 + 0.2, W + 10.0, -10.0, H + 10.0)]));
    // Too many on one edge.
    let tiny: &[[f32; 2]] = &[[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]];
    assert!(covers(&[&[&halves[0][..], &halves[1]][..], &vec![tiny; 254]].concat()));
    assert!(!covers(&[&vec![tiny; 257][..], &[&halves[0], &halves[1]]].concat()));
}

/// A stage that hands on what it is given.
fn pass_on(stage: &mut TevStageConfig, source: TevSource) {
    *stage = TevStageConfig::zeroed();
    stage.set_color_op(TevOperation::REPLACE);
    stage.set_alpha_op(TevOperation::REPLACE);
    stage.set_color_source1(source);
    stage.set_alpha_source1(source);
}
fn pass_on_all(regs: &mut RegsInternal, first: TevSource) {
    let texturing = &mut regs.texturing;
    pass_on(texturing.tev_stage0_mut(), first);
    pass_on(texturing.tev_stage1_mut(), TevSource::PREVIOUS);
    pass_on(texturing.tev_stage2_mut(), TevSource::PREVIOUS);
    pass_on(texturing.tev_stage3_mut(), TevSource::PREVIOUS);
    pass_on(texturing.tev_stage4_mut(), TevSource::PREVIOUS);
    pass_on(texturing.tev_stage5_mut(), TevSource::PREVIOUS);
}
/// `make_base` of the C++ tests.
fn unlit() -> Box<RegsInternal> {
    let mut regs: Box<RegsInternal> = bytemuck::zeroed_box();
    regs.lighting.set_disable(true);
    pass_on_all(&mut regs, TevSource::PREVIOUS);
    regs
}

/// `TextureUsagePolicy` of the C++ tests.
#[test]
fn units_count_that_a_stage_or_the_lights_read() {
    // The sky of Dragon Quest XI. The third source does not count for an operation with two.
    let mut regs = unlit();
    regs.texturing.main_config_mut().set_texture0_enable(true);
    regs.texturing.texture0_mut().set_texture_type(TextureType::TEXTURE_2D);
    let stage = regs.texturing.tev_stage0_mut();
    stage.set_color_op(TevOperation::MODULATE);
    stage.set_alpha_op(TevOperation::MODULATE);
    stage.set_color_source1(TevSource::PRIMARY_COLOR);
    stage.set_color_source2(TevSource::CONSTANT);
    stage.set_alpha_source1(TevSource::PRIMARY_COLOR);
    stage.set_alpha_source2(TevSource::CONSTANT);
    stage.set_color_source3(TevSource::TEXTURE0);
    assert_eq!(sampled_units(&regs), 0);

    let mut regs = unlit();
    let units = regs.texturing.main_config_mut();
    units.set_texture0_enable(true);
    units.set_texture1_enable(true);
    units.set_texture2_enable(true);
    regs.texturing.texture0_mut().set_texture_type(TextureType::TEXTURE_2D);
    let stage = regs.texturing.tev_stage0_mut();
    stage.set_color_op(TevOperation::MODULATE);
    stage.set_color_source1(TevSource::PRIMARY_COLOR);
    stage.set_color_source2(TevSource::TEXTURE1);
    let stage = regs.texturing.tev_stage1_mut();
    stage.set_alpha_op(TevOperation::LERP);
    stage.set_alpha_source2(TevSource::CONSTANT);
    stage.set_alpha_source3(TevSource::TEXTURE2);
    assert_eq!(sampled_units(&regs), 0b110);

    let mut regs = unlit();
    regs.texturing.main_config_mut().set_texture0_enable(true);
    regs.texturing.tev_stage0_mut().set_color_source1(TevSource::TEXTURE0);
    regs.texturing.texture0_mut().set_texture_type(TextureType::DISABLED);
    assert_eq!(sampled_units(&regs), 0);
    regs.texturing.texture0_mut().set_texture_type(TextureType::TEXTURE_2D);
    assert_eq!(sampled_units(&regs), 1);

    let mut regs = unlit();
    regs.texturing.main_config_mut().set_texture0_enable(true);
    regs.texturing.main_config_mut().set_texture1_enable(true);
    regs.texturing.texture0_mut().set_texture_type(TextureType::SHADOW_2D);
    regs.lighting.set_disable(false);
    let config = regs.lighting.config0_mut();
    config.set_bump_mode(LightingBumpMode::NORMAL_MAP);
    config.set_bump_selector(1);
    config.set_enable_shadow(true);
    config.set_shadow_selector(0);
    assert_eq!(sampled_units(&regs), 0b11);
    regs.lighting.set_disable(true);
    assert_eq!(sampled_units(&regs), 0);
}

/// `UsesFragmentLighting` of the C++ tests.
#[test]
fn a_draw_is_lit_if_a_stage_takes_the_light() {
    let mut regs = unlit();
    regs.lighting.set_disable(false);
    let stage = regs.texturing.tev_stage0_mut();
    stage.set_color_op(TevOperation::MODULATE);
    stage.set_color_source1(TevSource::PRIMARY_COLOR);
    stage.set_color_source2(TevSource::TEXTURE0);
    stage.set_color_source3(TevSource::PRIMARY_FRAGMENT_COLOR);
    assert!(!uses_fragment_lighting(&regs));
    regs.texturing.tev_stage1_mut().set_color_op(TevOperation::MODULATE);
    for source in [TevSource::PRIMARY_FRAGMENT_COLOR, TevSource::SECONDARY_FRAGMENT_COLOR] {
        regs.texturing.tev_stage1_mut().set_color_source2(source);
        assert!(uses_fragment_lighting(&regs));
    }
    regs.lighting.set_disable(true);
    assert!(!uses_fragment_lighting(&regs));

    // The first stage has none before it and takes its third source.
    let mut regs = unlit();
    regs.lighting.set_disable(false);
    regs.texturing.tev_stage0_mut().set_color_source3(TevSource::PRIMARY_FRAGMENT_COLOR);
    assert!(uses_fragment_lighting(&regs));
    pass_on(regs.texturing.tev_stage0_mut(), TevSource::PRIMARY_COLOR);
    regs.texturing.tev_stage1_mut().set_color_source3(TevSource::PRIMARY_FRAGMENT_COLOR);
    assert!(!uses_fragment_lighting(&regs));
}

#[test]
fn black_lights_are_used_for_the_fresnel_table_alone() {
    let mut regs = LightingRegs::zeroed();
    regs.set_max_light_index(1);
    regs.light_enable_mut().set_num(0, 5);
    regs.light_enable_mut().set_num(1, 2);
    regs.config0_mut().set_config(LightingConfig::CONFIG1);
    assert_eq!(used_of_light(&regs, 0), UsedOfLight::default());
    assert_eq!(used_of_light(&regs, 1), UsedOfLight::default());
    // By the angle of the light, for the last of them.
    regs.config0_mut().set_enable_primary_alpha(true);
    regs.lut_input_mut().set_fr(LightingLutInput::LN);
    assert_eq!(used_of_light(&regs, 0), UsedOfLight::default());
    assert!(used_of_light(&regs, 1).vector);
    // By the view, the table is off, or the configuration has none.
    regs.lut_input_mut().set_fr(LightingLutInput::NV);
    assert!(!used_of_light(&regs, 1).vector);
    regs.lut_input_mut().set_fr(LightingLutInput::LN);
    regs.config1_mut().set_disable_lut_fr(true);
    assert!(!used_of_light(&regs, 1).vector);
    regs.config1_mut().set_disable_lut_fr(false);
    regs.config0_mut().set_config(LightingConfig::CONFIG0);
    assert!(!used_of_light(&regs, 1).vector);

    // Light 5 shines.
    regs.light_mut()[5].ambient_mut().set_g(1);
    assert_eq!(used_of_light(&regs, 0), UsedOfLight { vector: true, spot: true, distance: true });
    regs.config1_mut().set_disable_dist_atten(1 << 5);
    regs.config1_mut().set_disable_spot_atten(1 << 5);
    assert_eq!(used_of_light(&regs, 0), UsedOfLight { vector: true, spot: false, distance: false });
    regs.lut_input_mut().set_rb(LightingLutInput::SP);
    assert!(used_of_light(&regs, 0).spot);
    regs.config1_mut().set_disable_lut_rb(true);
    assert!(!used_of_light(&regs, 0).spot);
    // The configuration has no table for the spot.
    regs.config1_mut().set_disable_spot_atten(0);
    regs.config0_mut().set_config(LightingConfig::CONFIG2);
    assert!(!used_of_light(&regs, 0).spot);
}

/// A quad that copies the texture to the target, pixel for pixel.
fn copying() -> Bench {
    let mut bench = Bench::new();
    let regs = bench.regs();
    pass_on_all(regs, TevSource::TEXTURE0);
    regs.lighting.set_disable(true);
    regs.texturing.main_config_mut().set_texture0_enable(true);
    let texture = regs.texturing.texture0_mut();
    texture.set_texture_type(TextureType::TEXTURE_2D);
    texture.set_width(64);
    texture.set_height(32);
    texture.set_address(TEXTURE.0 / 8);
    regs.framebuffer.framebuffer_mut().set_allow_color_write(0xF);
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_logic_op(crate::regs::LogicOp::COPY);
    merger.set_depth_color_mask(0xF00);
    bench.put(&textured([0.0, 1.0], [0.0, 1.0]));
    bench
}
fn textured([left, right]: [f32; 2], [bottom, top]: [f32; 2]) -> Vec<Vertex> {
    let texels = quad([left, right], [bottom, top]);
    let points = quad(FULL, FULL).into_iter().zip(texels);
    points.map(|([x, y], [s, t])| [[x, y, -0.5, 1.0], [s, t, s, t], [1.0, 0.0, 0.0, 1.0], [s, t, 0.0, 0.0]]).collect()
}

#[test]
fn copies_of_pixels_are_told_where_they_go() {
    let mut bench = copying();
    let whole = DrawPixelCopy { source: TEXTURE, dest: TARGET, row_bytes: 0x800, stride_bytes: 0x800, rows: 4 };
    assert_eq!(bench.facts().copies_pixels(), Some(whole));
    assert!(bench.facts().covers_viewport_exactly());

    // The part from (8, 16) on, 32x8.
    bench.viewport(8, 16, 32.0, 8.0);
    bench.put(&textured([8.0 / 64.0, 40.0 / 64.0], [0.5, 0.75]));
    let part = DrawPixelCopy {
        source: TEXTURE.offset(0x800 + 0x100),
        dest: TARGET.offset(0x800 + 0x100),
        row_bytes: 0x400,
        stride_bytes: 0x800,
        rows: 1,
    };
    assert_eq!(bench.facts().copies_pixels(), Some(part));

    type Change = fn(&mut Bench);
    let changes: [Change; 14] = [
        |b| b.put(&textured([0.01, 1.01], [0.0, 1.0])),
        |b| b.regs().texturing.set_fog_mode(FogMode::FOG),
        |b| b.regs().texturing.tev_stage3_mut().set_color_scale(1),
        |b| b.regs().texturing.tev_stage0_mut().set_color_modifier1(ColorModifier::ONE_MINUS_SOURCE_COLOR),
        |b| b.regs().texturing.tev_stage5_mut().set_alpha_source1(TevSource::CONSTANT),
        |b| b.regs().texturing.set_texture0_format(TextureFormat::RGB8),
        |b| b.regs().texturing.texture0_mut().set_mag_filter(TextureFilter::LINEAR),
        |b| b.regs().texturing.texture0_mut().set_width(128),
        |b| b.regs().texturing.texture0_mut().set_address(TARGET.0 / 8 + 0x80),
        |b| b.regs().texturing.texture0_mut().set_address(TEXTURE.0 / 8 + 1),
        |b| b.regs().framebuffer.framebuffer_mut().set_flip(false),
        |b| b.regs().framebuffer.output_merger_mut().set_red_enable(false),
        |b| {
            b.regs().framebuffer.output_merger_mut().set_depth_write_enable(true);
            b.regs().framebuffer.framebuffer_mut().set_allow_depth_stencil_write(3);
        },
        |b| b.viewport(0, 0, 60.0, 32.0),
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let mut bench = copying();
        change(&mut bench);
        assert_eq!(bench.facts().copies_pixels(), None, "change {n}");
    }
}

#[test]
fn texture_rows_are_lines() {
    let mut bench = copying();
    bench.viewport(0, 100, 64.0, 32.0);
    bench.put(&textured([0.0, 1.0], [0.25, 0.75]));
    let rows = bench.facts().texture_rows().unwrap();
    assert_eq!(rows.span, Some((100.0, 132.0)));
    let (scale, offset) = rows.units[0].unwrap();
    assert!((scale * 116.0 + offset - 0.5).abs() < 1e-6 && (scale * 100.0 + offset - 0.25).abs() < 1e-6);
    // The second set does not go with the rows.
    let mut vertices = textured([0.0, 1.0], [0.0, 1.0]);
    vertices[1][1][3] = 0.5;
    bench.put(&vertices);
    let rows = bench.facts().texture_rows().unwrap();
    assert_eq!(rows.units.map(|unit| unit.is_some()), [true, false, true]);
    // Not at one distance.
    vertices[2][0] = [2.0, 2.0, -1.0, 2.0];
    bench.put(&vertices);
    assert_eq!(bench.facts().texture_rows(), None);
    // Less than a row.
    bench.viewport(0, 0, 64.0, 0.5);
    bench.put(&textured([0.0, 1.0], [0.0, 1.0]));
    assert_eq!(bench.facts().texture_rows(), None);
}

#[test]
fn nothing_is_known_of_immediate_draws() {
    let mut bench = copying();
    let Bench { memory, core, caches, programs, .. } = &mut bench;
    let mut facts =
        facts(memory, &mut core.state, Box::leak(Box::new(Interpreter)), caches, programs, false, Some(&[]));
    assert!(facts.is_immediate() && !facts.cover_test_is_costly());
    assert!(!facts.may_overwrite_colour() && !facts.may_overwrite_depth() && !facts.may_overwrite_depth_values());
    assert!(!facts.covers_viewport() && !facts.covers_viewport_exactly());
    assert_eq!((facts.texture_rows(), facts.copies_pixels(), facts.output_hash()), (None, None, None));
    assert!(facts.viewport_spans_target());
}

#[test]
fn hashes_go_by_what_a_draw_puts_out() {
    let mut bench = copying();
    let hash = bench.facts().output_hash().unwrap();
    assert_eq!(bench.facts().output_hash(), Some(hash));
    let outputs = |bench: &mut Bench| small_draw_outputs(&bench.memory, &mut bench.core.state, false).unwrap();
    let as_drawn = outputs(&mut bench);
    // The same vertices from somewhere else in memory.
    let mut vertices = textured([0.0, 1.0], [0.0, 1.0]);
    vertices.insert(0, [[7.0; 4]; 4]);
    bench.put(&vertices);
    bench.regs().pipeline.set_num_vertices(6);
    bench.regs().pipeline.set_vertex_offset(1);
    assert_eq!(bench.facts().output_hash(), Some(hash));
    assert_eq!(outputs(&mut bench), as_drawn);
    // An output that is switched off.
    bench.regs().words_mut()[(base::VS + shader_id::OUTPUT_MASK) as usize] = 7;
    assert_ne!(bench.facts().output_hash(), Some(hash));
    bench.regs().words_mut()[(base::VS + shader_id::OUTPUT_MASK) as usize] = 0xF;
    bench.regs().pipeline.set_vertex_offset(0);
    assert_ne!(bench.facts().output_hash(), Some(hash));
    assert_ne!(outputs(&mut bench), as_drawn);

    // What a clear goes by: the viewport does, the texture's address does as well, and the fog only if it is on.
    let clear = bench.facts().state_hash(true);
    let mut ranges = Vec::new();
    let facts = bench.facts();
    facts.for_state_registers(true, &mut |from, to| {
        // Whoever compares registers may look at the uniforms meanwhile.
        assert_eq!(facts.uniforms()[95][3].get(), 0.0);
        ranges.push((from, to));
    });
    drop(facts);
    let regs = &bench.core.state.regs.internal;
    let by_hand = ranges.iter().fold(1, |state, &(from, to)| {
        hash_combine(state, hash64(bytemuck::cast_slice(&regs.words()[from as usize..to as usize])))
    });
    assert_eq!(clear, by_hand);
    bench.core.state.luts.fog[3] ^= 1;
    assert_eq!(bench.facts().state_hash(true), clear);
    bench.regs().texturing.set_fog_mode(FogMode::FOG);
    let foggy = bench.facts().state_hash(true);
    bench.core.state.luts.fog[3] ^= 1;
    assert_ne!(bench.facts().state_hash(true), foggy);
}

#[test]
fn hints_tell_of_pixels_that_are_read_in_place() {
    let mut bench = copying();
    assert_eq!(bench.hints().own_pixel_units, 0);
    bench.regs().texturing.texture0_mut().set_address(TARGET.0 / 8);
    assert_eq!(bench.hints(), DrawHints { own_pixel_units: 1, ..DrawHints::default() });
    // Off by a hundredth of a texel, and by a tenth.
    bench.put(&textured([0.01 / 64.0 * 0.7, 1.0 + 0.01 / 64.0 * 0.7], [0.0, 1.0]));
    assert_eq!(bench.hints().own_pixel_units, 1);
    bench.put(&textured([0.1 / 64.0, 1.0 + 0.1 / 64.0], [0.0, 1.0]));
    assert_eq!(bench.hints().own_pixel_units, 0);
    bench.put(&textured([0.0, 1.0], [0.0, 1.0]));
    bench.regs().framebuffer.framebuffer_mut().set_flip(false);
    assert_eq!(bench.hints().own_pixel_units, 0);
    bench.regs().framebuffer.framebuffer_mut().set_flip(true);
    // On another unit as well, of another size: none is told of.
    let texturing = &mut bench.regs().texturing;
    texturing.main_config_mut().set_texture1_enable(true);
    texturing.texture1_mut().set_address(TARGET.0 / 8);
    assert_eq!(sampled_units(bench.regs()), 1);
    assert_eq!(bench.hints().own_pixel_units, 1);
    bench.regs().texturing.tev_stage1_mut().set_color_source1(TevSource::TEXTURE1);
    assert_eq!(bench.hints().own_pixel_units, 0);
}

#[test]
fn hints_tell_the_colour_and_depth_of_a_quad() {
    let mut bench = copying();
    bench.core.state.draw.accelerated = true;
    assert_eq!((bench.hints().vertex_colour, bench.hints().vertex_depth), (None, None));
    (bench.core.state.draw.overwrites_colour, bench.core.state.draw.overwrites_depth) = (true, true);
    let depth = |bench: &mut Bench, range: f32, near: f32| {
        bench.regs().rasterizer.set_viewport_depth_range(raw(range));
        bench.regs().rasterizer.set_viewport_depth_near_plane(raw(near));
        bench.hints().vertex_depth
    };
    bench.regs().rasterizer.set_depthmap_enable(DepthBuffering::Z_BUFFERING);
    assert_eq!(depth(&mut bench, -1.0, 0.0), None);
    assert_eq!(depth(&mut bench, -2.0, 0.0), Some(1.0));
    assert_eq!(depth(&mut bench, 1.0, 0.5), Some(0.0));
    bench.regs().rasterizer.set_depthmap_enable(DepthBuffering::W_BUFFERING);
    assert_eq!(bench.hints().vertex_depth, None);
    // No stage names the colour of the vertices.
    let words = bench.regs().words_mut();
    [0x0C0, 0x0C8, 0x0D0, 0x0D8, 0x0F0, 0x0F8].into_iter().for_each(|stage| words[stage] = 0x0FFF_0FFF);
    assert_eq!(bench.hints().vertex_colour, None);
    pass_on(bench.regs().texturing.tev_stage0_mut(), TevSource::PRIMARY_COLOR);
    assert_eq!(bench.hints().vertex_colour, Some([255, 0, 0, 255]));
    let mut vertices = textured([0.0, 1.0], [0.0, 1.0]);
    for (red, told) in [(0.5, None), (100.2 / 255.0, Some(100)), (7.0, Some(255)), (-1.0, Some(255))] {
        vertices.iter_mut().for_each(|vertex| vertex[2][0] = red);
        bench.put(&vertices);
        assert_eq!(bench.hints().vertex_colour, told.map(|red| [red, 0, 0, 255]), "{red}");
    }
    vertices.iter_mut().for_each(|vertex| vertex[2][0] = 1.0);
    vertices[5][2][1] = 1.0;
    bench.put(&vertices);
    assert_eq!(bench.hints().vertex_colour, None);
}

#[test]
fn hints_tell_which_part_of_a_texture_is_read() {
    let mut bench = copying();
    bench.core.state.draw.accelerated = true;
    bench.put(&textured([0.25, 0.75], [0.5, 1.0]));
    assert_eq!(bench.hints().texel_bounds, [None; 3]);
    bench.caches.partly_left_out = Some((TEXTURE, TEXTURE.offset(4)));
    assert_eq!(bench.hints().texel_bounds, [Some([16.0, 16.0, 48.0, 32.0]), None, None]);
    bench.put(&textured([0.25, 1.25], [0.5, 1.0]));
    assert_eq!(bench.hints().texel_bounds, [None; 3]);
    bench.put(&textured([0.25, 0.75], [0.5, 1.0]));
    bench.caches.partly_left_out = Some((TEXTURE.offset(4), TEXTURE.offset(8)));
    assert_eq!(bench.hints().texel_bounds, [None; 3]);
}

#[test]
fn hints_tell_of_filters_and_thin_triangles() {
    // Two units a texel apart.
    let mut bench = copying();
    bench.core.state.draw.accelerated = true;
    let texturing = &mut bench.regs().texturing;
    texturing.main_config_mut().set_texture1_enable(true);
    *texturing.texture1_mut() = *texturing.texture0();
    texturing.tev_stage1_mut().set_color_source1(TevSource::TEXTURE1);
    let mut vertices = textured([0.0, 1.0], [0.0, 1.0]);
    assert_eq!(bench.hints().texel_step_units, 0);
    vertices.iter_mut().for_each(|vertex| vertex[1][2] += 1.0 / 64.0);
    bench.put(&vertices);
    assert_eq!((bench.hints().texel_step_units, bench.hints().native_blur_target), (0b11, false));

    // Taps of several draws, a texel apart each: from the second on.
    let mut bench = copying();
    bench.core.state.draw.accelerated = true;
    bench.regs().framebuffer.output_merger_mut().set_alphablend_enable(true);
    let mut tap = |step: f32| {
        bench.put(&textured([step / 64.0, 1.0 + step / 64.0], [0.0, 1.0]));
        let hints = bench.hints();
        assert_eq!(hints.native_blur_target, hints.texel_step_units != 0);
        hints.texel_step_units
    };
    assert_eq!([tap(0.0), tap(1.0), tap(2.0), tap(12.0), tap(13.0)], [0, 1, 1, 0, 1]);
    bench.regs().framebuffer.output_merger_mut().set_depth_test_enable(true);
    assert_eq!(bench.hints().texel_step_units, 0);
    bench.regs().framebuffer.output_merger_mut().set_depth_test_enable(false);
    assert_eq!(bench.hints().texel_step_units, 0);

    // The second quad lies between the middles of two columns.
    let mut bench = copying();
    bench.core.state.draw.accelerated = true;
    let column = |pixels: f32| pixels / 32.0 - 1.0;
    let thin = quad([column(9.75), column(10.25)], FULL);
    bench.positions(&at(&[quad(FULL, FULL), thin].concat(), -0.5, 1.0));
    assert_eq!((bench.hints().subpixel_cull_mask, bench.hints().subpixel_all_culled), (0b1100, false));
    bench.positions(&at(&thin, -0.5, 1.0));
    assert_eq!((bench.hints().subpixel_cull_mask, bench.hints().subpixel_all_culled), (0b11, true));
    bench.regs().framebuffer.output_merger_mut().set_depth_test_enable(true);
    assert_eq!(bench.hints().subpixel_cull_mask, 0);
}

#[test]
fn boxes_of_small_draws() {
    let mut bench = Bench::new();
    bench.positions(&at(&quad([-0.5, 1.5], [-1.0, 0.0]), -0.25, 2.0));
    let bench = &mut bench;
    let small_box = |bench: &mut Bench, wide| small_draw_box(&bench.memory, &mut bench.core.state, false, wide);
    let bounds = DrawBox {
        left: -0.5,
        right: 1.0,
        bottom: -1.0,
        top: 0.0,
        max_abs_ndc: 1.5,
        min_w: 2.0,
        max_w: 2.0,
        min_z: -0.25,
        max_z: -0.25,
    };
    assert_eq!(small_box(bench, true), Some(bounds));
    let share = |bench: &mut Bench| small_draw_viewport_share(&bench.memory, &mut bench.core.state, false);
    assert_eq!(share(bench), 0.375);
    bench.core.state.wide.y = 0.5;
    assert_eq!(small_box(bench, true), Some(DrawBox { bottom: -0.5, ..bounds }));
    assert_eq!(small_box(bench, false), Some(bounds));
    let span = |bench: &mut Bench, set| small_draw_texture_span(&bench.memory, &mut bench.core.state, false, set);
    bench.put(&textured([0.25, 2.0], [-1.0, 0.5]));
    assert_eq!(span(bench, 2), Some(([0.25, -1.0], [2.0, 0.5])));
    assert_eq!(span(bench, 3), None);
    // Wholly beside the viewport, behind the eye, and too many to look at.
    bench.positions(&at(&quad([2.0, 3.0], FULL), -0.5, 1.0));
    assert_eq!(share(bench), 0.0);
    bench.positions(&at(&quad(FULL, FULL), -0.5, -1.0));
    assert_eq!((small_box(bench, true), share(bench)), (None, 1.0));
    bench.positions(&at(&[quad(FULL, FULL); 2].concat(), -0.5, 1.0));
    assert_eq!((small_box(bench, true), span(bench, 0)), (None, None));
    // Several quads over all of the screen.
    let full = |bench: &mut Bench| is_full_screen_quads(&bench.memory, &mut bench.core.state, &mut Interpreter, false);
    assert!(full(bench));
    bench.positions(&at(&[quad(FULL, FULL), quad([0.5, 0.75], FULL)].concat(), -0.5, 1.0));
    assert!(!full(bench));
}

#[test]
fn draws_that_are_left_out_are_described() {
    let mut bench = copying();
    bench.positions(&at(&quad([0.0, 3.0], FULL), -0.5, 1.0));
    let left = LeftOutDraw { frame: 9, pipeline: 0xAB, why: 2 };
    let line = left_out_draw(&bench.memory, &mut bench.core.state, false, &left);
    assert_eq!(
        line,
        "Left out: frame 9 pipeline 00000000000000AB why 2 target 18200000 viewport 64x32 vertices 6 triangles 2 area 1024 \
         share 50.00 known 1 | lit 0 lights 0 lconfig 0 bump 0 | stages 1 units 1 t0type 0 proctex 0 fog 0 atest 0 blend 0 \
         dtest 0 dwrite 0 shadow 0 gs 0"
    );
}
