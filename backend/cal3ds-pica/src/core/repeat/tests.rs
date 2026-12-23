// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: lists sent again and again to two consoles. One has a rasterizer that can keep pictures, the
//! other draws every list, and they are not to differ in anything a game can see.

use super::super::{DrawJudge, ListContext, PicaCore, PicaState};
use crate::accelerated::tests::Random;
use crate::draw_facts::tests::raw;
use crate::facts::DrawFacts;
use crate::list_repeat::{ListRepeatFigures, PriorRule, RepeatEnd};
use crate::rasterizer::{DrawHints, ListResults, Rasterizer};
use crate::regs::{
    BlendFactor, CompareFunc, DisplayTransferConfig, IndexFormat, LogicOp, MemoryFillConfig, RegsInternal, ScissorMode,
    TextureFormat, TriangleTopology, UseGs, VertexAttributeFormat, base, id, shader_id,
};
use crate::shader::{AttributeBuffer, OutputVertex, ShaderUnit};
use bytemuck::Zeroable;
use cal3ds_api::{PAddr, State, StateMode, StateReader, StateWriter};
use cal3ds_common::math::{Rect, hash_combine, hash64};
use cal3ds_mem::{GpuUse, GuestMemory};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Of a target, in pixels.
const SIZE: i32 = 16;
const PIXELS: usize = (SIZE * SIZE) as usize;
const BYTES: u32 = PIXELS as u32 * 4;
const TARGETS: [[PAddr; 2]; 2] = [[PAddr(0x1800_0000), PAddr(0x1801_0000)], [PAddr(0x1802_0000), PAddr(0x1803_0000)]];
const TEXTURES: [PAddr; 2] = [PAddr(0x2100_0000), PAddr(0x2101_0000)];
const VERTICES: PAddr = PAddr(0x2200_0000);
const INDICES: u32 = 0x10_0000;
const LIST: PAddr = PAddr(0x2000_0000);

type Picture = Vec<u64>;
/// A pixel is a hash of all that went into it, so that no difference is lost.
struct Painter {
    memory: Arc<GuestMemory>,
    pictures: BTreeMap<PAddr, Picture>,
    keeps: bool,
    kept: BTreeMap<u32, [Option<Picture>; 2]>,
    /// Pictures that there is memory for.
    room: usize,
    restores: bool,
    /// Draws that are left out as if their pipelines were not ready.
    leaves_out: u32,
    left_out: u64,
    triangles: u32,
}
impl Painter {
    fn picture(&mut self, addr: PAddr) -> &mut Picture {
        self.memory.note_gpu_written(addr, BYTES);
        self.pictures.entry(addr).or_insert_with(|| vec![0; PIXELS])
    }
    fn target(pica: &PicaState) -> [PAddr; 2] {
        let target = pica.regs.internal.framebuffer.framebuffer();
        assert_eq!((target.width(), target.height()), (SIZE as u32, SIZE as u32));
        [target.color_buffer_physical_address(), target.depth_buffer_physical_address()]
    }
    /// What the fragments of a triangle go by.
    fn source(&self, pica: &PicaState, triangle: &[OutputVertex]) -> u64 {
        let regs = &pica.regs.internal;
        let mut hash = hash64(bytemuck::cast_slice(triangle));
        let mut words = *regs.words();
        words[id::FOG_LUT_OFFSET as usize..id::FOG_LUT_DATA as usize + 8].fill(0);
        for (unit, texture) in regs.texturing.textures().iter().enumerate() {
            if !texture.enabled {
                words[id::TEXTURES[unit] as usize..][..5].fill(0);
                words[id::TEXTURE_FORMATS[unit] as usize] = 0;
                continue;
            }
            let addr = texture.config.physical_address();
            let content = if let Some(picture) = self.pictures.get(&addr) {
                let range = |axis: usize| {
                    let at = triangle.iter().map(|vertex| vertex.tc0[axis].get() * SIZE as f32);
                    let (low, high) = (at.clone().fold(f32::MAX, f32::min), at.fold(f32::MIN, f32::max));
                    low.floor().clamp(0.0, 16.0) as i32..high.ceil().clamp(0.0, 16.0) as i32
                };
                let pixels = range(1).flat_map(|y| range(0).map(move |x| (y * SIZE + x) as usize));
                pixels.fold(1, |hash, at| hash_combine(hash, picture[at]))
            } else {
                let mut bytes = vec![0; BYTES as usize];
                self.memory.gpu_read(addr, BYTES, GpuUse::Texture).unwrap().copy_to(0, &mut bytes);
                hash64(&bytes)
            };
            hash = hash_combine(hash, content);
        }
        hash = hash_combine(hash, hash64(bytemuck::cast_slice(&words[base::TEXTURING as usize..0x110])));
        if !regs.lighting.disable() {
            hash = hash_combine(hash, regs.words()[id::GLOBAL_AMBIENT as usize].into());
            hash = hash_combine(hash, hash64(bytemuck::cast_slice(&pica.luts.lighting)));
        }
        hash
    }
}
impl Rasterizer for Painter {
    fn draw_accelerated(&mut self, _: &mut PicaState, _: bool, _: &DrawHints) -> bool {
        false
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], _: &DrawHints) {
        if triangles.is_empty() {
            return;
        }
        if self.leaves_out != 0 {
            self.leaves_out -= 1;
            self.left_out += 1;
            return;
        }
        let regs = pica.regs.internal;
        let (merger, scissor) = (regs.framebuffer.output_merger(), regs.rasterizer.scissor_test());
        let view = regs.rasterizer.viewport_rect();
        let [colour, depth] = Self::target(pica);
        for triangle in triangles.as_chunks::<3>().0 {
            self.triangles += 1;
            let source = self.source(pica, triangle);
            let corners = triangle.map(|vertex| {
                let [x, y] = [vertex.position[0].get(), vertex.position[1].get()];
                [(x + 1.0) * SIZE as f32 / 2.0, (y + 1.0) * SIZE as f32 / 2.0]
            });
            assert_eq!([view.left, view.bottom, view.right, view.top], [0, 0, SIZE, SIZE]);
            for at in 0..PIXELS {
                let (x, y) = (at as i32 % SIZE, at as i32 / SIZE);
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let sides = [0, 1, 2].map(|i| {
                    let ([ax, ay], [bx, by]) = (corners[i], corners[(i + 1) % 3]);
                    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
                });
                let inside = sides.iter().all(|&side| side >= 0.0) || sides.iter().all(|&side| side <= 0.0);
                let [x, y] = [x as u32, y as u32];
                let left_by_scissor = scissor.mode() == ScissorMode::INCLUDE
                    && !((scissor.x1()..=scissor.x2()).contains(&x) && (scissor.y1()..=scissor.y2()).contains(&y));
                if !inside || left_by_scissor {
                    continue;
                }
                let tests = merger.depth_test_enable() && merger.depth_test_func() != CompareFunc::ALWAYS;
                let mut value = source;
                if tests {
                    value = hash_combine(value, self.picture(depth)[at]);
                }
                if merger.depth_write_enable() {
                    self.picture(depth)[at] = value;
                }
                let blends =
                    merger.alphablend_enable() && merger.alpha_blending().factor_dest_rgb() != BlendFactor::ZERO;
                let old = self.picture(colour)[at];
                self.picture(colour)[at] = if blends || tests { hash_combine(value, old) } else { value };
            }
        }
    }
    fn fill(&mut self, _: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn flush(&mut self, _: PAddr, _: u32) {}
    fn invalidate(&mut self, _: PAddr, _: u32) {}
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _: bool) {}
    fn draws_not_drawn(&self) -> u64 {
        self.left_out
    }
    fn list_results(&mut self) -> Option<&mut dyn ListResults> {
        self.keeps.then_some(self as _)
    }
}
fn pixels(area: &Rect<i32>) -> impl Iterator<Item = usize> {
    let area = *area;
    (area.bottom..area.top).flat_map(move |y| (area.left..area.right).map(move |x| (y * SIZE + x) as usize))
}
impl ListResults for Painter {
    fn capture(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        assert!(!self.kept.contains_key(&slot));
        let picture = |addr| {
            let picture = &self.pictures[&addr];
            pixels(area).map(|at| picture[at]).collect()
        };
        let [colour, its_depth] = Self::target(pica);
        self.kept.insert(slot, [Some(picture(colour)), depth.then(|| picture(its_depth))]);
        true
    }
    fn restore(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>, depth: bool) -> bool {
        let kept = self.kept[&slot].clone();
        assert_eq!(kept[1].is_some(), depth);
        if !self.restores {
            return false;
        }
        for (addr, kept) in Self::target(pica).into_iter().zip(kept) {
            for (at, pixel) in pixels(area).zip(kept.into_iter().flatten()) {
                self.picture(addr)[at] = pixel;
            }
        }
        true
    }
    fn release(&mut self, slot: u32) {
        assert!(self.kept.remove(&slot).is_some());
    }
    fn fits(&mut self, _: &PicaState, _: u32, _: &Rect<i32>, _: bool) -> bool {
        self.kept.len() < self.room
    }
    fn verify(&mut self, pica: &PicaState, slot: u32, area: &Rect<i32>) -> Option<u32> {
        let mut differing = 0;
        for (addr, kept) in Self::target(pica).into_iter().zip(&self.kept[&slot]) {
            let Some(kept) = kept else { continue };
            differing += pixels(area).zip(kept).filter(|&(at, pixel)| self.pictures[&addr][at] != *pixel).count();
        }
        Some(differing as u32)
    }
}
struct Nobody;
impl DrawJudge for Nobody {
    fn leaves_out_draw(&mut self, _: &mut dyn DrawFacts) -> bool {
        false
    }
    fn other_work(&mut self) {}
}

struct Console {
    memory: Arc<GuestMemory>,
    core: PicaCore,
    painter: Painter,
    interrupts: Vec<u64>,
    figures: ListRepeatFigures,
}
impl Console {
    fn new(keeps: bool) -> Self {
        let memory = GuestMemory::new(false).unwrap();
        let mut core = PicaCore::new(memory.clone());
        let vs = &mut core.state.vs;
        // The position is moved by c0, the coordinates are passed on.
        vs.write_program(0, &[0x20 << 12, 0x13 << 26 | 1 << 21 | 1 << 12, 0x22 << 26]);
        vs.write_swizzles(0, &[PLAIN]);
        core.state.gs.write_swizzles(0, &[PLAIN]);
        core.state.gs.write_program(0, &geometry_program());
        let painter = Painter {
            memory: memory.clone(),
            pictures: TARGETS.as_flattened().iter().map(|&addr| (addr, vec![0; PIXELS])).collect(),
            keeps,
            kept: BTreeMap::new(),
            room: 8,
            restores: true,
            leaves_out: 0,
            left_out: 0,
            triangles: 0,
        };
        Self { memory, core, painter, interrupts: Vec::new(), figures: ListRepeatFigures::default() }
    }
    fn write(&self, addr: PAddr, data: &[u32]) {
        assert!(self.memory.write_phys(addr, bytemuck::cast_slice(data)));
    }
    fn send(&mut self, addr: PAddr, list: &[u32]) {
        self.write(addr, list);
        let mut cx = ListContext {
            rasterizer: &mut self.painter,
            judge: &mut Nobody,
            interrupts: &mut self.interrupts,
            list_copy: None,
            called: &[],
            called_bytes: &[],
        };
        self.core.process_list(addr, list.len() as u32 * 4, false, &mut cx);
        // Added up.
        let new = self.core.take_repeat_figures();
        let sum = bytemuck::cast_slice_mut::<_, u32>(std::slice::from_mut(&mut self.figures));
        sum.iter_mut().zip(bytemuck::cast_slice::<_, u32>(&[new])).for_each(|(sum, new)| *sum += new);
    }
    fn fill(&mut self, addr: PAddr, value: u32) {
        self.painter.picture(addr).fill(value.into());
        self.core.note_fill(addr, addr.offset(BYTES), value, 0);
    }
    fn end(&self, why: RepeatEnd) -> u32 {
        self.figures.ends[0][why as usize]
    }
    /// All that a later list can go by.
    fn state(&self) -> Vec<u8> {
        let (state, processor) = (&self.core.state, &self.core.processor);
        let saved = |part: &dyn State| {
            let mut out = Vec::new();
            part.save(&mut StateWriter::new(&mut out, StateMode::RunAhead));
            out
        };
        // How the pipeline takes its inputs, which comes last, is set for every draw. The unit and the emitter stay.
        let mut geometry = saved(&processor.geometry);
        assert!(processor.geometry.is_empty());
        geometry.truncate(size_of::<ShaderUnit>() + 7 + 3 * size_of::<AttributeBuffer>());
        // The vertices in the assembler have been drawn. Behind them are two flags.
        let mut assembler = saved(&processor.assembler);
        assert!(processor.assembler.is_empty());
        let flags = assembler.len() - 2;
        assembler[flags - 2 * size_of::<OutputVertex>()..flags].fill(0);
        let plain = [bytemuck::bytes_of(&state.regs), bytemuck::bytes_of(&state.default_attributes)].concat();
        [plain, saved(&state.vs), saved(&state.gs), saved(&state.luts), geometry, assembler, saved(&processor.delay)]
            .concat()
    }
}
/// The console that keeps pictures and the one that does not.
struct Pair([Console; 2]);
impl Pair {
    fn new() -> Self {
        Self([true, false].map(Console::new))
    }
    fn both(&mut self, what: impl FnMut(&mut Console)) {
        self.0.iter_mut().for_each(what);
    }
    #[track_caller]
    fn send(&mut self, addr: PAddr, list: &[u32]) {
        self.both(|console| console.send(addr, list));
        let [keeps, draws] = &self.0;
        assert!(keeps.painter.pictures == draws.painter.pictures, "the pictures differ");
        assert_eq!(keeps.interrupts, draws.interrupts);
        assert!(keeps.state() == draws.state(), "the states differ");
    }
}

/// Writes all, and every source as it is.
const PLAIN: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23 | 0xF;
/// A triangle of each three vertices. To the coordinates comes what the run before left in r1.
fn geometry_program() -> Vec<u32> {
    let vertex = |n: u32| {
        [
            0x2B << 26 | n << 24 | u32::from(n == 2) << 23,
            0x13 << 26 | (2 * n) << 12,
            1 << 21 | (2 * n + 1) << 12 | 0x11 << 7, // add o1, v, r1
            0x2A << 26,
        ]
    };
    let after = [0x13 << 26 | 0x11 << 21 | 1 << 12, 0x22 << 26]; // mov r1, v1
    [&vertex(0)[..], &vertex(1), &vertex(2), &after].concat()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Texture {
    None,
    Memory(usize),
    /// Colour of a target.
    Target(usize),
}
#[derive(Clone, Copy, Debug)]
struct Draw {
    /// Six vertices.
    quad: u32,
    /// `None` leaves the uniform as it is.
    shift: Option<f32>,
    colour: u32,
    blends: bool,
    /// Test and write.
    depth: Option<(CompareFunc, bool)>,
    scissor: Option<[u32; 4]>,
    texture: Texture,
    indexed: bool,
    geometry: bool,
    /// Ambient light.
    light: Option<u32>,
}
/// Covers everything, and makes depth over as well.
const CLEAR: Draw = Draw {
    quad: 0,
    shift: Some(0.0),
    colour: 1,
    blends: false,
    depth: Some((CompareFunc::ALWAYS, true)),
    scissor: None,
    texture: Texture::None,
    indexed: false,
    geometry: false,
    light: None,
};
const SMALL: Draw = Draw { quad: 1, depth: None, ..CLEAR };

/// `values` to the registers from `first` on.
fn write(list: &mut Vec<u32>, first: u32, values: &[u32]) {
    list.extend([values[0], first | 0xF << 16 | (values.len() as u32 - 1) << 20 | 1 << 31]);
    list.extend(&values[1..]);
    list.resize(list.len().next_multiple_of(2), 0);
}
fn target_registers(target: usize) -> RegsInternal {
    let mut regs = RegsInternal::zeroed();
    let [colour, depth] = TARGETS[target];
    let it = regs.framebuffer.framebuffer_mut();
    it.set_width(SIZE as u32);
    it.set_height_minus_1(SIZE as u32 - 1);
    it.set_color_buffer_address(colour.0 / 8);
    it.set_depth_buffer_address(depth.0 / 8);
    it.set_flip(true); // not flipped
    it.set_allow_color_write(0xF);
    it.set_allow_depth_stencil_write(3);
    it.set_depth_format(crate::regs::DepthFormat::D24);
    regs
}
/// All registers a game would set for the draw, and the draw.
fn add_draw(list: &mut Vec<u32>, target: usize, draw: &Draw) {
    let mut regs = target_registers(target);
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_logic_op(LogicOp::COPY);
    merger.set_depth_color_mask(0xF00);
    if let Some((func, writes)) = draw.depth {
        merger.set_depth_test_enable(true);
        merger.set_depth_test_func(func);
        merger.set_depth_write_enable(writes);
    }
    merger.set_alphablend_enable(draw.blends);
    merger.alpha_blending_mut().0[0] = if draw.blends { 0x1111_0000 } else { 0x0101_0000 };
    let view = &mut regs.rasterizer;
    view.set_viewport_size_x(raw(SIZE as f32 / 2.0));
    view.set_viewport_size_y(raw(SIZE as f32 / 2.0));
    view.set_vs_output_total(2);
    view.vs_output_attributes_mut()[0].set_raw(0x0302_0100);
    view.vs_output_attributes_mut()[1].set_raw(0x1F1F_0D0C);
    if let Some([x1, y1, x2, y2]) = draw.scissor {
        let scissor = view.scissor_test_mut();
        scissor.set_mode(ScissorMode::INCLUDE);
        scissor.set_x1(x1);
        scissor.set_y1(y1);
        scissor.set_x2(x2);
        scissor.set_y2(y2);
    }
    let texturing = &mut regs.texturing;
    let texture = match draw.texture {
        Texture::None => None,
        Texture::Memory(which) => Some(TEXTURES[which]),
        Texture::Target(which) => Some(TARGETS[which][0]),
    };
    if let Some(addr) = texture {
        texturing.main_config_mut().set_texture0_enable(true);
        let config = texturing.texture0_mut();
        config.set_width(SIZE as u32);
        config.set_height(SIZE as u32);
        config.set_address(addr.0 / 8);
        texturing.set_texture0_format(TextureFormat::RGBA8);
    }
    let pipeline = &mut regs.pipeline;
    let arrays = pipeline.vertex_attributes_mut();
    arrays.set_base_address(VERTICES.0 / 16);
    arrays.set_max_attribute_index(1);
    (0..2).for_each(|n| arrays.set_format(n, VertexAttributeFormat::FLOAT, 4));
    let loader = &mut arrays.attribute_loaders_mut()[0];
    loader.set_byte_count(32);
    loader.set_component_count(2);
    (0..2).for_each(|n| loader.set_component(n as usize, n));
    pipeline.index_array_mut().set_offset(INDICES + draw.quad * 0x100);
    pipeline.index_array_mut().set_format(IndexFormat::SHORT);
    pipeline.set_num_vertices(6);
    pipeline.set_vertex_offset(if draw.indexed { 0 } else { draw.quad * 6 });
    pipeline.set_vs_outmap_total_minus_1_a(1);
    pipeline.set_vs_outmap_total_minus_1_b(1);
    pipeline.set_triangle_topology(TriangleTopology::LIST);
    if draw.geometry {
        pipeline.set_use_gs(UseGs::YES);
        pipeline.set_triangle_topology(TriangleTopology(3));
    }
    regs.words_mut()[0x0C0 + 3] = draw.colour;
    regs.lighting.set_disable(draw.light.is_none());
    regs.words_mut()[id::GLOBAL_AMBIENT as usize] = draw.light.unwrap_or(0);

    let mut put = |first: u32, last: u32| write(list, first, &regs.words()[first as usize..=last as usize]);
    put(0x040, 0x06F);
    put(0x080, 0x09F);
    put(0x0C0, 0x0E1);
    put(0x100, 0x13F);
    put(id::GLOBAL_AMBIENT, id::GLOBAL_AMBIENT);
    put(id::LIGHTING_DISABLE, id::LIGHTING_DISABLE);
    put(0x200, 0x22A);
    put(0x24A, 0x24A);
    put(0x251, 0x252);
    put(0x25E, 0x25E);
    write(list, base::GS + 0x09, &[0x0800_0005, 0, 0x7654_3210, 0xFEDC_BA98, 3]);
    write(list, base::VS + 0x09, &[0xA000_0001, 0, 0x7654_3210, 0xFEDC_BA98, 3]);
    if let Some(shift) = draw.shift {
        write(list, base::VS + shader_id::UNIFORM_SETUP, &[0]);
        // w z y x
        write(list, base::VS + shader_id::UNIFORM_VALUE, &[0, 0, raw(shift)]);
    }
    write(list, if draw.indexed { id::TRIGGER_DRAW_INDEXED } else { id::TRIGGER_DRAW }, &[1]);
}
fn finish(list: &mut Vec<u32>) {
    write(list, id::IRQ_REQUEST, &[0x1234_5678]);
}
fn list(target: usize, draws: &[Draw]) -> Vec<u32> {
    let mut list = Vec::new();
    draws.iter().for_each(|draw| add_draw(&mut list, target, draw));
    finish(&mut list);
    list
}
/// Two triangles over a box of the target, in pixels, with the coordinates of a texture.
fn quad([left, bottom, right, top]: [f32; 4], coordinates: [f32; 4]) -> Vec<f32> {
    let corner = |x: usize, y: usize| {
        let place = [[left, right][x], [bottom, top][y]].map(|at| at / (SIZE as f32 / 2.0) - 1.0);
        [place[0], place[1], -0.5, 1.0, coordinates[2 * x], coordinates[2 * y + 1], 0.0, 1.0]
    };
    [(0, 0), (1, 0), (1, 1), (0, 0), (1, 1), (0, 1)].into_iter().flat_map(|(x, y)| corner(x, y)).collect()
}
fn put_quad(pair: &mut Pair, number: u32, at: [f32; 4], coordinates: [f32; 4]) {
    let vertices: Vec<u32> = quad(at, coordinates).into_iter().map(f32::to_bits).collect();
    let indices: Vec<u32> =
        (0..3).map(|n| [n * 2 + number * 6, n * 2 + 1 + number * 6]).map(|[a, b]| b << 16 | a).collect();
    pair.both(|console| {
        console.write(VERTICES.offset(number * 192), &vertices);
        console.write(VERTICES.offset(INDICES + number * 0x100), &indices);
    });
}
const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
/// With the quads the tests draw: 0 over everything, 1 over a part.
fn pair() -> Pair {
    let mut pair = Pair::new();
    let all = SIZE as f32;
    put_quad(&mut pair, 0, [0.0, 0.0, all, all], WHOLE);
    put_quad(&mut pair, 1, [2.0, 3.0, 9.0, 11.0], WHOLE);
    pair
}
fn many(count: u32) -> Vec<Draw> {
    let mut draws = vec![CLEAR];
    draws.extend((1..count).map(|colour| Draw { colour, blends: true, ..SMALL }));
    draws
}

#[test]
fn a_list_is_not_drawn_again_from_the_third_time_on() {
    let mut pair = pair();
    let draws = [CLEAR, SMALL, Draw { light: Some(1), ..SMALL }, Draw { blends: true, ..SMALL }, SMALL];
    let list = list(0, &draws);
    for _ in 0..6 {
        pair.send(LIST, &list);
    }
    let keeps = &pair.0[0];
    assert_eq!([RepeatEnd::FirstRun, RepeatEnd::Same].map(|why| keeps.end(why)), [1, 1]);
    assert_eq!((keeps.figures.repeated, keeps.figures.draws_left_out), ([4, 0], [20, 0]));
    assert_eq!((keeps.figures.kept, keeps.figures.different), (1, 0));
    assert_eq!((keeps.painter.triangles, pair.0[1].painter.triangles), (20, 60));
    assert_eq!(keeps.figures.prior, [[2, 0, 0]; 2]);
}

/// Its unit keeps its registers from list to list.
#[test]
fn a_geometry_shader_goes_by_what_was_left_there() {
    let mut pair = pair();
    let through = Draw { geometry: true, ..SMALL };
    let list = list(0, &[CLEAR, SMALL, through, through, SMALL]);
    (0..12).for_each(|_| pair.send(LIST, &list));
    let repeated = pair.0[0].figures.repeated[0];
    assert!(repeated >= 5, "{repeated}");
    // Another list leaves other coordinates there.
    put_quad(&mut pair, 2, [0.0, 0.0, 4.0, 4.0], [0.0, 0.5, 0.5, 1.0]);
    pair.send(LIST.offset(0x1_0000), &self::list(0, &[Draw { quad: 2, ..through }]));
    pair.send(LIST, &list);
    let figures = pair.0[0].figures;
    assert_eq!((figures.repeated[0], figures.different), (repeated, 1));
}

/// Of the unit's temporaries, those that the program reads before it writes them.
#[test]
fn only_what_is_read_of_a_geometry_unit_counts() {
    let mut pair = pair();
    let through = Draw { geometry: true, ..SMALL };
    let list = list(0, &[CLEAR, SMALL, through, through, SMALL]);
    let mut leave = |r1: f32, r2: f32| {
        let before = pair.0[0].figures;
        pair.both(|console| {
            let geometry = &mut console.core.processor.geometry;
            let mut state = Vec::new();
            geometry.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
            let unit = &mut state[..size_of::<ShaderUnit>()];
            let mut its: ShaderUnit = bytemuck::pod_read_unaligned(unit);
            (its.temporary[1], its.temporary[2]) = ([crate::F24::new(r1); 4], [crate::F24::new(r2); 4]);
            unit.copy_from_slice(bytemuck::bytes_of(&its));
            geometry.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
        });
        // Not the states: a register that the list does not use is put back too, as in the C++.
        pair.both(|console| console.send(LIST, &list));
        assert!(pair.0[0].painter.pictures == pair.0[1].painter.pictures);
        let after = pair.0[0].figures;
        [after.repeated[0] - before.repeated[0], after.different - before.different]
    };
    (0..12).for_each(|_| _ = leave(0.5, 0.0));
    assert_eq!(leave(0.5, 0.0), [1, 0]);
    assert_eq!(leave(0.5, 0.25), [1, 0], "not read");
    assert_eq!(leave(0.25, 0.25), [0, 1]);
}

/// A list that uses what was set before it, and sets something else for its later draws.
#[test]
fn a_different_list_begins_with_what_was_set_before_it() {
    let mut pair = pair();
    let mut before = Vec::new();
    write(&mut before, base::VS + shader_id::UNIFORM_SETUP, &[0]);
    write(&mut before, base::VS + shader_id::UNIFORM_VALUE, &[0, 0, raw(0.0)]);
    let (as_it_is, moved) = (Draw { shift: None, ..SMALL }, Draw { shift: Some(0.25), ..SMALL });
    let mut draws = [Draw { shift: None, ..CLEAR }, as_it_is, moved, SMALL, moved];
    for colour in [1, 1, 1, 2] {
        draws[4].colour = colour;
        pair.send(LIST.offset(0x10_0000), &before);
        pair.send(LIST, &list(0, &draws));
    }
    assert_eq!((pair.0[0].figures.repeated[0], pair.0[0].figures.different), (1, 1));
}

#[test]
fn whatever_a_draw_goes_by_makes_it_different() {
    let base = [CLEAR, SMALL, Draw { texture: Texture::Memory(0), light: Some(5), ..SMALL }, SMALL, SMALL];
    let changed = |at: usize, draw: Draw| {
        let mut draws = base;
        draws[at] = draw;
        list(0, &draws)
    };
    let same = list(0, &base);
    let clear_table = {
        let mut words = Vec::new();
        write(&mut words, id::LIGHTING_LUT_CONFIG, &[0]);
        write(&mut words, id::LIGHTING_LUT_DATA, &[0x123]);
        words
    };
    type Change<'a> = Box<dyn Fn(&mut Pair) -> Option<Vec<u32>> + 'a>;
    let sends = |list: Vec<u32>| -> Change<'_> { Box::new(move |_| Some(list.clone())) };
    let changes: Vec<(bool, Change<'_>)> = vec![
        (true, sends(same.clone())),
        (false, sends(changed(3, Draw { colour: 9, ..SMALL }))),
        (false, sends(changed(1, Draw { shift: Some(0.25), ..SMALL }))),
        (false, sends(changed(1, Draw { scissor: Some([3, 3, 8, 8]), ..SMALL }))),
        (false, sends(changed(2, Draw { light: Some(6), ..base[2] }))),
        (false, sends(changed(2, Draw { texture: Texture::Memory(1), ..base[2] }))),
        // Of draws without light.
        (true, sends(changed(3, Draw { light: None, ..SMALL }))),
        (
            false,
            Box::new(|pair| {
                put_quad(pair, 1, [2.0, 3.0, 9.0, 12.0], WHOLE);
                None
            }),
        ),
        (
            false,
            Box::new(|pair| {
                pair.both(|console| console.write(TEXTURES[0].offset(BYTES - 4), &[1]));
                None
            }),
        ),
        // Not read by any.
        (
            true,
            Box::new(|pair| {
                pair.both(|console| console.write(TEXTURES[1], &[1]));
                None
            }),
        ),
        (
            false,
            Box::new(|pair| {
                pair.send(LIST.offset(0x10_0000), &clear_table);
                None
            }),
        ),
        // Everything is made over, so it is no matter what was there.
        (
            true,
            Box::new(|pair| {
                pair.both(|console| console.fill(TARGETS[0][0], 7));
                None
            }),
        ),
    ];
    for (number, (repeats, change)) in changes.iter().enumerate() {
        let mut pair = pair();
        (0..3).for_each(|_| pair.send(LIST, &same));
        let other = change(&mut pair);
        pair.send(LIST, other.as_deref().unwrap_or(&same));
        let figures = pair.0[0].figures;
        assert_eq!((figures.repeated[0], figures.different), if *repeats { (2, 0) } else { (1, 1) }, "change {number}");
    }
}

#[test]
fn the_draws_that_stay_are_put_back_and_the_rest_is_drawn() {
    let mut pair = pair();
    let mut draws = many(20);
    for frame in 0..8 {
        draws[17].colour = 0x100 + frame;
        pair.send(LIST, &list(0, &draws));
    }
    let figures = pair.0[0].figures;
    // Two to find out, one that keeps the 17 before it.
    assert_eq!((figures.repeated[0], figures.draws_left_out[0], figures.kept), (5, 5 * 17, 1));
    // Now all of it stays: seen in two runs, which are drawn as far as they are not put back.
    for _ in 0..4 {
        pair.send(LIST, &list(0, &draws));
    }
    assert!(pair.0[0].figures.repeated[0] >= 9);
}

#[test]
fn what_was_there_before_is_known_from_fills_and_lists() {
    let mut pair = pair();
    let part = list(0, &[SMALL, Draw { depth: Some((CompareFunc::LESS_THAN, true)), ..SMALL }, SMALL, SMALL]);
    pair.send(LIST.offset(0x2_0000), &part);
    assert_eq!(pair.0[0].end(RepeatEnd::FirstNotCovering), 1);
    let fill = |pair: &mut Pair, value| {
        TARGETS[0].iter().for_each(|&addr| pair.both(|console| console.fill(addr, value)));
    };
    for _ in 0..4 {
        fill(&mut pair, 3);
        pair.send(LIST, &part);
    }
    let figures = pair.0[0].figures;
    assert_eq!((figures.repeated[0], figures.prior[0][PriorRule::Fill as usize]), (2, 2));
    fill(&mut pair, 4);
    pair.send(LIST, &part);
    assert_eq!(pair.0[0].figures.different, 1);

    // The colour alone, as nothing goes by the depth.
    let over = LIST.offset(0x1_0000);
    let (below, above) = (list(1, &many(5)), list(1, &[Draw { blends: true, ..SMALL }; 4]));
    for _ in 0..5 {
        pair.send(LIST, &below);
        pair.send(over, &above);
    }
    let figures = pair.0[0].figures;
    assert!(figures.repeated[0] >= 2 + 2 * 2, "{}", figures.repeated[0]);
    assert!(figures.prior[0][PriorRule::ListResult as usize] > 0 && figures.kept_colour_only > 0);
    // The game writes there itself.
    pair.both(|console| {
        console.painter.pictures.get_mut(&TARGETS[1][0]).unwrap()[100] = 1;
        console.memory.guard.note_cpu_written(TARGETS[1][0], BYTES);
    });
    let different = figures.different;
    pair.send(over, &above);
    assert_eq!(pair.0[0].figures.different, different + 1);
}

#[test]
fn a_list_that_moves_is_found_by_where_it_draws() {
    let mut pair = pair();
    let (list, other) = (list(0, &many(5)), list(0, &many(6)));
    for frame in 0..6 {
        // Two of the same place, told apart by their order.
        let at = LIST.offset((frame % 2) * 0x4000 + frame * 0x100);
        pair.send(at, &list);
        pair.send(at.offset(0x2000), &other);
        pair.both(|console| console.core.note_transfer());
    }
    let figures = pair.0[0].figures;
    assert_eq!((figures.found_by_role, figures.repeated[0]), (10, 8));
    pair.send(LIST.offset(0x100_0000), &list);
    assert_eq!(pair.0[0].figures.found_by_role, 10, "too far");
}

#[test]
fn lists_that_cannot_be_put_back() {
    let run = |list: &[u32]| {
        let mut pair = pair();
        (0..4).for_each(|_| pair.send(LIST, list));
        assert_eq!(pair.0[0].figures.repeated[0], 0);
        pair.0.into_iter().next().unwrap()
    };
    assert_eq!(run(&list(0, &[CLEAR, SMALL, SMALL])).end(RepeatEnd::FewDraws), 3);
    assert_eq!(run(&[0, 0x000F_0101]).end(RepeatEnd::NoDraws), 4);
    let mut two = list(0, &many(5));
    two.truncate(two.len() - 2);
    two.extend(list(1, &many(5)));
    assert_eq!(run(&two).end(RepeatEnd::OtherTarget), 2, "then it is backed off from");
    let with = |draw| list(0, &[CLEAR, SMALL, SMALL, draw]);
    let own = Draw { texture: Texture::Target(0), ..SMALL };
    assert_eq!(run(&list(0, &[Draw { texture: Texture::Target(0), ..CLEAR }; 4])).end(RepeatEnd::OwnColourRead), 2);
    // The names of the target and of a list's end may differ.
    let mut moved = with(SMALL);
    moved.truncate(moved.len() - 2);
    write(&mut moved, id::COLOR_BUFFER_ADDRESS, &[TARGETS[1][0].0 / 8]);
    finish(&mut moved);
    let console = run(&moved);
    assert_eq!((console.end(RepeatEnd::OtherTarget), console.figures.kept), (3, 0));
    // A triangle by registers.
    let mut single = with(SMALL);
    single.truncate(single.len() - 2);
    write(&mut single, id::DEFAULT_ATTRIBUTE_INDEX, &[15]);
    (0..6).for_each(|_| write(&mut single, id::DEFAULT_ATTRIBUTE_VALUE, &[0, 0, 0]));
    finish(&mut single);
    assert_eq!(run(&single).end(RepeatEnd::Immediate), 2);

    let mut pair = pair();
    (0..4).for_each(|_| pair.send(LIST, &with(own)));
    assert_eq!(pair.0[0].figures.repeated[0], 2, "what the list drew itself");
}

#[test]
fn a_list_that_always_changes_is_left_alone() {
    let mut pair = pair();
    for frame in 0..200 {
        pair.send(LIST, &list(0, &[Draw { colour: frame, ..CLEAR }, SMALL, SMALL, SMALL]));
    }
    let console = &pair.0[0];
    assert!(console.end(RepeatEnd::BackedOff) > 180);
    // One that stays the same again is found.
    for _ in 0..300 {
        pair.send(LIST, &list(0, &many(5)));
    }
    assert!(pair.0[0].figures.repeated[0] > 0);
}

#[test]
fn pictures_give_way_to_those_that_leave_out_more() {
    let mut pair = pair();
    pair.both(|console| console.painter.room = 2);
    let at = |n: u32| LIST.offset(n * 0x1_0000);
    for n in 0..3 {
        (0..2).for_each(|_| pair.send(at(n), &list(0, &many(6 - n))));
    }
    assert_eq!((pair.0[0].figures.kept, pair.0[0].end(RepeatEnd::OverBudget)), (2, 1));
    (0..2).for_each(|_| pair.send(at(3), &list(0, &many(9))));
    assert_eq!((pair.0[0].figures.kept, pair.0[0].painter.kept.keys().copied().collect::<Vec<_>>()), (3, vec![0, 3]));

    let mut pair = self::pair();
    pair.both(|console| console.painter.room = 99);
    for n in 0..9 {
        (0..2).for_each(|_| pair.send(at(n), &list(0, &many(5))));
    }
    assert_eq!((pair.0[0].figures.kept, pair.0[0].end(RepeatEnd::NoRoom)), (8, 1));
    // More lists than there are records, which push the kept ones out.
    for n in 9..80 {
        pair.send(at(n), &list(0, &many(5)));
    }
    assert!(pair.0[0].painter.kept.is_empty());
}

#[test]
fn a_run_with_a_draw_left_out_is_not_kept() {
    let mut pair = pair();
    let list = list(0, &many(5));
    for _ in 0..3 {
        pair.both(|console| console.painter.leaves_out = 1);
        pair.send(LIST, &list);
    }
    assert_eq!((pair.0[0].figures.kept, pair.0[0].end(RepeatEnd::DrawLeftOut)), (0, 2));
    (0..2).for_each(|_| pair.send(LIST, &list));
    assert_eq!((pair.0[0].figures.kept, pair.0[0].figures.repeated[0]), (1, 1));
}

#[test]
fn a_picture_that_cannot_be_put_back_is_drawn() {
    let mut pair = pair();
    let list = list(0, &many(5));
    (0..2).for_each(|_| pair.send(LIST, &list));
    pair.0[0].painter.restores = false;
    pair.send(LIST, &list);
    let keeps = &pair.0[0];
    assert_eq!((keeps.figures.not_put_back, keeps.figures.different), (1, 1));
    assert!(keeps.painter.kept.is_empty());
}

#[test]
fn kept_pictures_are_compared_if_asked() {
    for changes in [false, true] {
        let mut pair = pair();
        pair.0[0].core.repeat.verifies = true;
        let mut draws = many(20);
        for frame in 0..12 {
            draws[18].colour = if changes { frame } else { 0 };
            pair.send(LIST, &list(0, &draws));
        }
        let figures = pair.0[0].figures;
        assert!(figures.verified >= 2 && figures.repeated[0] >= 4, "{figures:?}");
        assert_eq!(figures.verified_different, 0);
        for kept in pair.0[0].painter.kept.values_mut() {
            kept[0].as_mut().unwrap()[0] ^= 1;
        }
        // Until it is its turn.
        while pair.0[0].figures.verified == figures.verified {
            pair.0[0].send(LIST, &list(0, &draws));
        }
        assert_eq!(pair.0[0].figures.verified_different, 1);
    }
}

#[test]
fn nothing_is_known_of_a_loaded_state() {
    let mut pair = pair();
    let list = list(0, &many(5));
    (0..3).for_each(|_| pair.send(LIST, &list));
    let console = &mut pair.0[0];
    console.core.repeat.forget(&mut console.painter);
    assert!(console.painter.kept.is_empty());
    pair.send(LIST, &list);
    assert_eq!((pair.0[0].figures.repeated[0], pair.0[0].end(RepeatEnd::FirstRun)), (1, 2));
}

struct Game {
    random: Random,
    pair: Pair,
}
impl Game {
    fn below(&mut self, end: u32) -> u32 {
        self.random.next() % end
    }
    fn chance(&mut self, of: u32) -> bool {
        self.below(of) == 0
    }
    fn draw(&mut self) -> Draw {
        let funcs = [CompareFunc::ALWAYS, CompareFunc::LESS_THAN];
        Draw {
            quad: self.below(6),
            shift: [Some(0.25), None, Some(0.0), Some(0.0)][self.below(4) as usize],
            colour: self.below(1000),
            blends: self.chance(2),
            depth: self.chance(2).then(|| (funcs[self.below(2) as usize], self.chance(2))),
            scissor: self.chance(4).then(|| [self.below(4), self.below(4), 8 + self.below(8), 8 + self.below(8)]),
            texture: match self.below(8) {
                0 => Texture::Target(self.below(2) as usize),
                n @ 1..3 => Texture::Memory(n as usize - 1),
                _ => Texture::None,
            },
            indexed: self.chance(3),
            geometry: self.chance(5),
            light: self.chance(3).then(|| self.below(100)),
        }
    }
    fn change_quad(&mut self, number: u32) {
        let [left, bottom] = [self.below(8), self.below(8)].map(|at| at as f32);
        let [right, top] = [left, bottom].map(|at| at + 1.0 + self.below(8) as f32);
        let part = [left, bottom, right, top];
        let coordinates = if self.chance(2) { WHOLE } else { part.map(|at| at / 16.0) };
        put_quad(&mut self.pair, number, part, coordinates);
    }
}

/// Frames of three lists over two targets, of which now and then something changes.
#[test]
fn a_game_does_not_notice() {
    let mut total = ListRepeatFigures::default();
    let mut prefixes = 0;
    for seed in 0..60 {
        let mut game = Game { random: Random(seed * 7 + 1), pair: pair() };
        game.pair.0[0].core.repeat.verifies = seed % 4 == 0;
        (1..6).for_each(|number| game.change_quad(number));
        let mut lists: Vec<(usize, Vec<Draw>)> = (0..3)
            .map(|n| {
                let count = [5, 24, 9][game.below(3) as usize];
                let mut draws: Vec<Draw> = (0..count).map(|_| game.draw()).collect();
                if n != 1 || game.chance(2) {
                    draws[0] = CLEAR;
                }
                (n % 2, draws)
            })
            .collect();
        let (moves, fills) = (game.chance(3), game.chance(2));
        let mut restless = None;
        for frame in 0..50 {
            for (n, value) in TARGETS.as_flattened().iter().zip([1, 2, 3, 4]) {
                if fills {
                    game.pair.both(|console| console.fill(*n, value));
                }
            }
            if game.chance(12) {
                let which = game.below(3) as usize;
                let at = game.below(lists[which].1.len() as u32) as usize;
                restless = game.chance(2).then_some((which, at));
            }
            if let Some((which, at)) = restless {
                lists[which].1[at].colour = frame;
            }
            match game.below(40) {
                0 => {
                    let number = 1 + game.below(5);
                    game.change_quad(number);
                }
                1 => {
                    let (at, value) = (TEXTURES[game.below(2) as usize].offset(game.below(256) * 4), game.below(9));
                    game.pair.both(|console| console.write(at, &[value]));
                }
                2 => {
                    let (which, draw) = (game.below(3) as usize, game.draw());
                    let at = game.below(lists[which].1.len() as u32) as usize;
                    lists[which].1[at] = draw;
                }
                3 => {
                    let (target, at) = (TARGETS.as_flattened()[game.below(4) as usize], game.below(256) as usize);
                    game.pair.both(|console| {
                        console.painter.pictures.get_mut(&target).unwrap()[at] ^= 5;
                        console.memory.guard.note_cpu_written(target, BYTES);
                    });
                }
                4 => {
                    let mut table = Vec::new();
                    write(&mut table, id::LIGHTING_LUT_CONFIG, &[game.below(256)]);
                    write(&mut table, id::LIGHTING_LUT_DATA, &[game.below(9)]);
                    game.pair.send(LIST.offset(0x80_0000), &table);
                }
                _ => {}
            }
            for (n, (target, draws)) in lists.iter().enumerate() {
                let place = n as u32 * 0x1_0000 + if moves { frame % 2 * 0x8000 + frame * 8 } else { 0 };
                let before = game.pair.0[0].figures;
                game.pair.send(LIST.offset(place), &list(*target, draws));
                let after = game.pair.0[0].figures;
                let left_out = after.draws_left_out[0] - before.draws_left_out[0];
                prefixes += u32::from(left_out != 0 && left_out < draws.len() as u32);
            }
            game.pair.both(|console| console.core.note_transfer());
        }
        let sum = bytemuck::cast_slice_mut::<_, u32>(std::slice::from_mut(&mut total));
        let new = [game.pair.0[0].figures];
        sum.iter_mut().zip(bytemuck::cast_slice::<_, u32>(&new)).for_each(|(sum, new)| *sum += new);
    }
    println!("{total:?} {prefixes}");
    assert_eq!((total.verified_different, total.not_put_back), (0, 0));
    assert!(total.repeated[0] > 1500 && total.different > 50 && prefixes > 100 && total.verified > 50);
    assert!(total.found_by_role > 100 && total.prior.as_flattened().iter().all(|&runs| runs > 10));
}
