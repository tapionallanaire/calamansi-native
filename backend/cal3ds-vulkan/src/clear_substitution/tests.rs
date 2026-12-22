// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: draws with and without what the policies do to them, on the GPU of this computer. The
//! pictures have to be the same. Those of `depth_first` and `list_results` use the [`Bench`] too.

use super::*;
use crate::depth_first::Mode;
use crate::rasterizer::VulkanRasterizer;
use crate::scheduler::tests::{ONE_BLIT_HELPER, assert_no_misuse, kept_device};
use cal3ds_api::settings::StandInShaders;
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::files::UserDirs;
use cal3ds_mem::memory::GuestMemory;
use cal3ds_pica::core::ListContext;
use cal3ds_pica::facts::NoJudge;
use cal3ds_pica::rasterizer::{ListResults, Rasterizer};
use cal3ds_pica::regs::{
    ColorFormat, DepthBuffering, DepthFormat, DirtyRegs, DisplayTransferConfig, MemoryFillConfig, StencilAction,
    TriangleTopology, VertexAttributeFormat, base,
};
use cal3ds_pica::shader::OutputVertex;
use cal3ds_pica::{PicaCore, PicaState};
use cal3ds_video::runtime::CachedSurface;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const LIST: PAddr = PAddr(0x2000_0000);
const VERTICES: PAddr = PAddr(0x1800_0000);
pub(crate) const TARGET: PAddr = PAddr(0x1820_0000);
pub(crate) const DEPTH: PAddr = PAddr(0x1840_0000);
pub(crate) const WIDTH: u32 = 64;
pub(crate) const HEIGHT: u32 = 32;

pub(crate) struct Random(pub u64);
impl Random {
    pub fn below(&mut self, end: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % u64::from(end)) as u32
    }
    pub fn one_in(&mut self, times: u32) -> bool {
        self.below(times) == 0
    }
    pub fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u32) as usize]
    }
    pub fn colour(&mut self) -> [f32; 4] {
        std::array::from_fn(|_| self.below(256) as f32 / 255.0)
    }
}
/// Raw float24.
pub(crate) fn raw(value: f32) -> u32 {
    let bits = value.to_bits();
    if value == 0.0 { 0 } else { bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF }
}

/// Between the core and the renderer. It wants no depth resets: with those the stencil is lost where nothing tests it.
struct Between<'a> {
    of: &'a mut VulkanRasterizer,
    /// What the core finds out about a draw is passed on.
    hints: bool,
    keeps_results: bool,
    /// Draws of one colour for all of the viewport.
    constant: u32,
}
impl Rasterizer for Between<'_> {
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        if hints.overwrites_colour {
            self.constant += u32::from(constant_colour(&pica.regs.internal, hints, true).is_ok());
        }
        let none = DrawHints::default();
        self.of.draw_accelerated(pica, indexed, if self.hints { hints } else { &none })
    }
    fn draw_triangles(&mut self, _: &mut PicaState, _: &[OutputVertex], _: &DrawHints) {
        panic!("a draw was left to the CPU");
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
    fn flush(&mut self, addr: PAddr, len: u32) {
        self.of.flush(addr, len);
    }
    fn invalidate(&mut self, addr: PAddr, len: u32) {
        self.of.invalidate(addr, len);
    }
    fn flush_all(&mut self) {
        self.of.flush_all();
    }
    fn clear_all(&mut self, flush: bool) {
        self.of.clear_all(flush);
    }
    fn list_results(&mut self) -> Option<&mut dyn ListResults> {
        if self.keeps_results { self.of.list_results() } else { None }
    }
}

/// The fields go in this order.
pub(crate) struct Bench {
    pub gpu: VulkanRasterizer,
    pub core: PicaCore,
    memory: Arc<GuestMemory>,
    pub hints: bool,
    pub keeps_results: bool,
    pub constant: u32,
    _alone: parking_lot::MutexGuard<'static, ()>,
}
impl Bench {
    /// `None` where there is no Vulkan. One at a time.
    pub fn new(mode: Mode, scale: f32) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let alone = ONE_BLIT_HELPER.lock();
        let device = kept_device()?;
        let settings = Arc::new(Settings {
            async_shader_compilation: false,
            stand_in_shaders: StandInShaders::Off,
            use_disk_shader_cache: false,
            resolution_factor: scale,
            ..Default::default()
        });
        // Nothing is written there.
        let name = format!("cal3ds-policies-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
        let dirs = Arc::new(UserDirs::new(std::env::temp_dir().join(name)));
        let memory = GuestMemory::new(false).unwrap();
        let mut gfx = Gfx::new(device);
        gfx.depth_first.forced = Some(mode);
        let runtime = TextureRuntime::new(gfx, &settings, 2);
        let gpu = VulkanRasterizer::new(runtime, memory.clone(), Arc::default(), dirs, &settings, 1);
        let mut core = PicaCore::new(memory.clone());
        set_up(&mut core.state);
        Some(Self { gpu, core, memory, hints: true, keeps_results: false, constant: 0, _alone: alone })
    }
    pub fn regs(&mut self) -> &mut RegsInternal {
        self.core.state.dirty = DirtyRegs::ALL;
        &mut self.core.state.regs.internal
    }
    /// The CPU writes.
    pub fn put(&mut self, addr: PAddr, bytes: &[u8]) {
        self.gpu.invalidate(addr, bytes.len() as u32);
        assert!(self.memory.write_phys(addr, bytes));
    }
    pub fn read(&mut self, addr: PAddr) -> Vec<u8> {
        let config = self.core.state.regs.internal.framebuffer.framebuffer();
        let mut bytes = vec![0; (config.width() * config.height() * 4) as usize];
        self.gpu.flush(addr, bytes.len() as u32);
        assert!(self.memory.phys(addr, bytes.len() as u32).unwrap().copy_to(0, &mut bytes));
        bytes
    }
    pub fn pictures(&mut self) -> [Vec<u8>; 2] {
        [self.read(TARGET), self.read(DEPTH)]
    }
    pub fn put_quad(&mut self, quad: &[[f32; 8]; 6], at: u32) {
        self.put(VERTICES.offset(at * size_of_val(quad) as u32), bytemuck::cast_slice(quad));
        let pipeline = &mut self.regs().pipeline;
        pipeline.set_num_vertices(6);
        pipeline.set_vertex_offset(at * 6);
    }
    pub fn send(&mut self, list: &[u32]) {
        let bytes = bytemuck::cast_slice(list);
        assert!(self.memory.write_phys(LIST, bytes));
        let mut between =
            Between { of: &mut self.gpu, hints: self.hints, keeps_results: self.keeps_results, constant: 0 };
        let mut cx = ListContext {
            rasterizer: &mut between,
            judge: &mut NoJudge,
            interrupts: &mut Vec::new(),
            list_copy: None,
            called: &[],
            called_bytes: &[],
        };
        self.core.process_list(LIST, bytes.len() as u32, false, &mut cx);
        self.constant += between.constant;
        assert_eq!(self.gpu.draws_not_drawn(), 0);
    }
    pub fn draw(&mut self) {
        self.send(&DRAW);
    }
    pub fn draw_quad(&mut self, area: [u32; 4], depth: f32, colour: [f32; 4]) {
        let config = self.core.state.regs.internal.framebuffer.framebuffer();
        let quad = quad(area, (config.width(), config.height()), depth, colour);
        self.put_quad(&quad, 0);
        self.draw();
    }
    /// Draws the GPU got, since the last call.
    pub fn take_draws(&mut self) -> u32 {
        self.gpu.runtime.gfx.end_pass();
        self.gpu.runtime.gfx.take_switch_counts().draws
    }
    pub fn tick(&mut self) {
        self.gpu.runtime.gfx.flush(None, None);
        self.gpu.tick_frame(&self.core.state.regs.screens);
    }
    pub fn finish(self) {
        drop(self);
        assert_no_misuse();
    }
}
/// A list that starts a draw.
pub(crate) const DRAW: [u32; 2] = [1, (base::PIPELINE + 0x2E) | 0xF << 16];

/// Left, bottom, right, top in pixels.
pub(crate) fn quad(
    [left, bottom, right, top]: [u32; 4],
    (width, height): (u32, u32),
    depth: f32,
    [r, g, b, a]: [f32; 4],
) -> [[f32; 8]; 6] {
    let corner = |x: u32, y: u32| {
        [x as f32 / width as f32 * 2.0 - 1.0, y as f32 / height as f32 * 2.0 - 1.0, -depth, 1.0, r, g, b, a]
    };
    let corners = [corner(left, bottom), corner(right, bottom), corner(right, top), corner(left, top)];
    [0, 1, 2, 0, 2, 3].map(|n| corners[n])
}
pub(crate) const ALL: [u32; 4] = [0, 0, WIDTH, HEIGHT];

/// The vertex shader passes position and colour on.
fn set_up(state: &mut PicaState) {
    let moves: [u32; 2] = std::array::from_fn(|n| 0x13 << 26 | (n as u32) << 21 | (n as u32) << 12);
    state.vs.write_program(0, &moves);
    state.vs.write_program(2, &[0x22 << 26]);
    state.vs.write_swizzles(0, &[0x1B << 5 | 0xF]);
    let regs = &mut state.regs.internal;
    regs.vs.set_input_buffer_config(0xA000_0001);
    regs.vs.set_input_attribute_to_register_map_low(0x7654_3210);
    regs.vs.set_output_mask(3);
    let words = regs.words_mut();
    words[0x04F] = 2;
    words[0x050..0x052].copy_from_slice(&[0x0302_0100, 0x0B0A_0908]);
    let arrays = regs.pipeline.vertex_attributes_mut();
    arrays.set_base_address(VERTICES.0 / 16);
    arrays.set_max_attribute_index(1);
    let loader = &mut arrays.attribute_loaders_mut()[0];
    loader.set_byte_count(32);
    loader.set_component_count(2);
    (0..2).for_each(|n| loader.set_component(n as usize, n));
    (0..2).for_each(|n| arrays.set_format(n, VertexAttributeFormat::FLOAT, 4));
    regs.pipeline.set_triangle_topology(TriangleTopology::LIST);

    let target = regs.framebuffer.framebuffer_mut();
    target.set_width(WIDTH);
    target.set_height_minus_1(HEIGHT - 1);
    target.set_flip(true);
    target.set_color_buffer_address(TARGET.0 / 8);
    target.set_depth_buffer_address(DEPTH.0 / 8);
    target.set_color_format(ColorFormat::RGBA8);
    target.set_depth_format(DepthFormat::D24S8);
    target.set_allow_color_write(0xF);
    target.set_allow_depth_stencil_write(3);
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_depth_color_mask(0xF00);
    merger.set_depth_test_func(CompareFunc::ALWAYS);
    merger.set_logic_op(LogicOp::COPY);
    let rasterizer = &mut regs.rasterizer;
    rasterizer.set_viewport_size_x(raw(WIDTH as f32 / 2.0));
    rasterizer.set_viewport_size_y(raw(HEIGHT as f32 / 2.0));
    rasterizer.set_depthmap_enable(DepthBuffering::Z_BUFFERING);
    rasterizer.set_viewport_depth_range(raw(-1.0));
    regs.lighting.set_disable(true);
    combine(regs, false);
}
/// The colour of the vertex, or a constant, that the other stages pass on.
fn combine(regs: &mut RegsInternal, constant: bool) {
    for stage in [0xC0, 0xC8, 0xD0, 0xD8, 0xF0, 0xF8] {
        let source = if stage != 0xC0 {
            0xF
        } else if constant {
            0xE
        } else {
            0
        };
        regs.words_mut()[stage..stage + 5].copy_from_slice(&[source | source << 16, 0, 0, 0, 0]);
    }
    regs.words_mut()[0xE0] = 0;
}
/// Depth test and write as in a scene, or neither.
pub(crate) fn set_depth(regs: &mut RegsInternal, func: Option<CompareFunc>) {
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_depth_test_enable(func.is_some());
    merger.set_depth_write_enable(func.is_some());
    merger.set_depth_test_func(func.unwrap_or(CompareFunc::ALWAYS));
}

fn plain_registers() -> RegsInternal {
    use cal3ds_api::Zeroable;
    let mut regs = RegsInternal::zeroed();
    regs.framebuffer.framebuffer_mut().set_allow_color_write(1);
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_depth_color_mask(0xF00);
    merger.set_logic_op(LogicOp::COPY);
    combine(&mut regs, true);
    regs.words_mut()[0xC3] = 0xFF60_4020;
    regs
}

/// The test of the C++.
#[test]
fn a_constant_passed_through() {
    let mut regs = plain_registers();
    let hints = DrawHints::default();
    assert_eq!(constant_colour(&regs, &hints, false), Ok([0x20, 0x40, 0x60, 0xFF]));
    regs.framebuffer.output_merger_mut().set_depth_write_enable(true);
    assert_eq!(constant_colour(&regs, &hints, false), Err(5));
    assert!(constant_colour(&regs, &hints, true).is_ok());
}

#[test]
fn why_a_draw_has_no_one_colour() {
    let hints = DrawHints::default();
    let coloured = DrawHints { vertex_colour: Some([1, 2, 3, 4]), ..Default::default() };
    let why = |change: &dyn Fn(&mut RegsInternal)| {
        let mut regs = plain_registers();
        change(&mut regs);
        [&hints, &coloured].map(|hints| constant_colour(&regs, hints, false).err().unwrap_or(0))
    };
    type Change = &'static dyn Fn(&mut RegsInternal);
    let all: [(Change, u32); 13] = [
        (&|r| r.framebuffer.output_merger_mut().set_fragment_operation_mode(FragmentOperationMode(1)), 1),
        (&|r| r.texturing.set_fog_mode(FogMode::FOG), 1),
        (&|r| r.framebuffer.output_merger_mut().alpha_test_mut().set_enable(true), 2),
        (&|r| r.framebuffer.output_merger_mut().stencil_test_mut().set_enable(true), 3),
        (&|r| r.framebuffer.output_merger_mut().set_depth_test_enable(true), 4),
        (&|r| r.framebuffer.output_merger_mut().set_green_enable(false), 6),
        (&|r| r.framebuffer.framebuffer_mut().set_allow_color_write(0), 6),
        (&|r| r.rasterizer.scissor_test_mut().set_mode(ScissorMode::EXCLUDE), 7),
        (&|r| r.framebuffer.output_merger_mut().set_alphablend_enable(true), 8),
        (&|r| r.framebuffer.output_merger_mut().set_logic_op(LogicOp::CLEAR), 9),
        (&|r| r.texturing.tev_stage4_mut().set_color_op(TevOperation::MODULATE), 10),
        (&|r| r.texturing.tev_stage1_mut().set_alpha_source1(TevSource::TEXTURE3), 12),
        (&|r| r.texturing.tev_stage1_mut().set_color_source1(TevSource::PRIMARY_FRAGMENT_COLOR), 13),
    ];
    for (number, (change, want)) in all.into_iter().enumerate() {
        assert_eq!(why(change), [want; 2], "{number}");
    }
    assert_eq!(why(&|r| r.texturing.tev_stage2_mut().set_color_source1(TevSource::PRIMARY_COLOR)), [11, 0]);
    // A modifier that there is not, and the second operand's reason before the first's.
    assert_eq!(why(&|r| r.texturing.tev_stage0_mut().set_color_modifier1(ColorModifier(6))), [11; 2]);
    let two = |r: &mut RegsInternal| {
        let stage = r.texturing.tev_stage1_mut();
        stage.set_color_op(TevOperation::ADD);
        stage.set_color_source1(TevSource::TEXTURE0);
        stage.set_color_source2(TevSource::SECONDARY_FRAGMENT_COLOR);
    };
    assert_eq!(why(&two), [13; 2]);
    // Blending that keeps the source is none.
    let blends = |r: &mut RegsInternal| {
        let merger = r.framebuffer.output_merger_mut();
        merger.set_alphablend_enable(true);
        merger.set_logic_op(LogicOp::CLEAR);
        merger.alpha_blending_mut().0[0] = 0x0101_0000;
    };
    assert_eq!(why(&blends), [0; 2]);
}

/// Both parts together are the area, without overlap, and the pass's part is in whole granules.
#[test]
fn an_area_is_split_at_granules() {
    let size = (45, 30);
    let mut random = Random(3);
    let mut fell_back = 0;
    for _ in 0..3000 {
        let (left, bottom) = (random.below(size.0), random.below(size.1));
        let area = Rect {
            left,
            bottom,
            right: left + 1 + random.below(size.0 - left),
            top: bottom + 1 + random.below(size.1 - bottom),
        };
        let granule = random.of(&[(1, 1), (16, 4), (8, 8), (32, 32)]);
        let (core, strips) = split(area, granule, size);
        let mut covered = [[0u32; 45]; 30];
        for part in strips.iter().chain([&core]) {
            (part.bottom..part.top)
                .for_each(|y| (part.left..part.right).for_each(|x| covered[y as usize][x as usize] += 1));
        }
        for (y, row) in covered.iter().enumerate() {
            for (x, times) in row.iter().enumerate() {
                let is_in =
                    (area.left..area.right).contains(&(x as u32)) && (area.bottom..area.top).contains(&(y as u32));
                assert_eq!(*times, u32::from(is_in), "{area:?} {granule:?}");
            }
        }
        let is_whole = core.left % granule.0 == 0
            && core.bottom % granule.1 == 0
            && (core.right % granule.0 == 0 || core.right == size.0)
            && (core.top % granule.1 == 0 || core.top == size.1);
        assert!(is_whole || core == area && strips.is_empty());
        fell_back += u32::from(!is_whole);
        assert!(granule != (1, 1) || strips.is_empty());
    }
    assert!((300..2700).contains(&fell_back), "{fell_back}");
}

/// A combiner at random, of what a draw can have one colour from.
fn combine_at_random(regs: &mut RegsInternal, random: &mut Random) {
    let sources = |random: &mut Random| {
        (0..6).fold(0, |all, n| all | random.of(&[0u32, 13, 14, 14, 15, 15]) << [0, 4, 8, 16, 20, 24][n])
    };
    for stage in [0xC0, 0xC8, 0xD0, 0xD8, 0xF0, 0xF8] {
        let words = if random.one_in(3) {
            [0xF | 0xF << 16, 0, 0, 0, 0]
        } else {
            let colour = (0..3).fold(0, |all, n| all | random.of(&[0u32, 1, 2, 3, 4, 5, 8, 9, 12, 13]) << (4 * n));
            let alpha = (0..3).fold(0, |all, n| all | random.below(8) << (12 + 4 * n));
            let ops = random.of(&[0u32, 2, 5]) | random.of(&[0u32, 2, 5]) << 16;
            let constant = random.below(1 << 16) | random.below(1 << 16) << 16;
            [sources(random), colour | alpha, ops, constant, random.below(3) | random.below(3) << 16]
        };
        regs.words_mut()[stage..stage + 5].copy_from_slice(&words);
    }
    regs.words_mut()[0xE0] = random.below(256) << 8;
    regs.words_mut()[0xFD] = random.below(1 << 16) | random.below(1 << 16) << 16;
}

fn whole_viewport(regs: &mut RegsInternal) {
    regs.rasterizer.set_viewport_size_x(raw(WIDTH as f32 / 2.0));
    regs.rasterizer.set_viewport_size_y(raw(HEIGHT as f32 / 2.0));
    let corner = regs.rasterizer.viewport_corner_mut();
    corner.set_x(0);
    corner.set_y(0);
    regs.rasterizer.scissor_test_mut().set_mode(ScissorMode::DISABLED);
}

/// Scenes that begin with a draw over all of a viewport, which mostly is a clear, and go on with small ones.
fn scenes(bench: &mut Bench) -> Vec<[Vec<u8>; 2]> {
    let mut random = Random(11);
    let mut pictures = Vec::new();
    for _ in 0..150 {
        if random.one_in(2) {
            let noise: Vec<u8> = (0..2 * WIDTH * HEIGHT * 4).map(|_| random.below(256) as u8).collect();
            let (colour, depth) = noise.split_at(noise.len() / 2);
            bench.put(TARGET, colour);
            bench.put(DEPTH, depth);
            // The images get it all. For a draw that overwrites its viewport nothing would be brought of what lies beside
            // that in memory.
            whole_viewport(bench.regs());
            set_depth(bench.regs(), Some(CompareFunc::LESS_THAN));
            bench.draw_quad([0, 0, 1, 1], 0.5, [1.0; 4]);
        }
        for begins in [true, false, false, true, false] {
            let regs = bench.regs();
            let size = random.of(&[(WIDTH, HEIGHT), (WIDTH / 2, HEIGHT), (24, 20)]);
            regs.rasterizer.set_viewport_size_x(raw(size.0 as f32 / 2.0));
            regs.rasterizer.set_viewport_size_y(raw(size.1 as f32 / 2.0));
            let corner = regs.rasterizer.viewport_corner_mut();
            corner.set_x(random.below(WIDTH - size.0 + 1) as i32);
            corner.set_y(random.below(HEIGHT - size.1 + 1) as i32);
            let scissor = regs.rasterizer.scissor_test_mut();
            scissor.set_mode(if random.one_in(3) { ScissorMode::INCLUDE } else { ScissorMode::DISABLED });
            let (x, y) = (random.below(WIDTH - 1), random.below(HEIGHT - 1));
            scissor.set_x1(x);
            scissor.set_y1(y);
            scissor.set_x2(x + random.below(WIDTH - x));
            scissor.set_y2(y + random.below(HEIGHT - y));
            combine_at_random(regs, &mut random);
            let func = if begins { CompareFunc::ALWAYS } else { CompareFunc::LESS_THAN };
            set_depth(regs, (!random.one_in(3)).then_some(func));
            let merger = regs.framebuffer.output_merger_mut();
            merger.set_depth_color_mask(merger.depth_color_mask() & !0xF00 | if random.one_in(5) { 0 } else { 0xF00 });
            let stencil = merger.stencil_test_mut();
            stencil.set_enable(random.one_in(2));
            stencil.set_func(CompareFunc::ALWAYS);
            stencil.set_reference_value(random.below(256));
            stencil.set_write_mask(0xFF);
            stencil.set_action_depth_pass(if random.one_in(5) { StencilAction::KEEP } else { StencilAction::REPLACE });
            let area = if begins { ALL } else { [8, 8, 40, 24] };
            // One that begins the scene has a depth that every way of working it out holds exactly.
            let depth = if begins { random.below(2) as f32 } else { random.below(1 << 12) as f32 / 4096.0 };
            bench.draw_quad(area, depth, random.colour());
        }
        pictures.push(bench.pictures());
    }
    pictures
}

/// The shader works out the colour where the draw is drawn.
#[test]
fn a_clear_leaves_what_the_draw_would() {
    for scale in [1.0, 3.0] {
        let Some(mut bench) = Bench::new(Mode::Never, scale) else { return };
        bench.hints = false;
        let want = scenes(&mut bench);
        let (all, constant) = (bench.take_draws(), bench.constant);
        bench.finish();
        let mut bench = Bench::new(Mode::Never, scale).unwrap();
        let got = scenes(&mut bench);
        let drawn = bench.take_draws();
        bench.finish();
        for (case, (got, want)) in got.iter().zip(&want).enumerate() {
            assert!(got[0] == want[0], "colour of case {case} at {scale}");
            for (at, (got, want)) in got[1].as_chunks::<4>().0.iter().zip(want[1].as_chunks::<4>().0).enumerate() {
                let [got, want] = [*got, *want].map(u32::from_le_bytes);
                assert_eq!(got >> 24, want >> 24, "stencil of case {case} at {scale} pixel {at} {got:X} {want:X}");
                assert!((got & 0xFF_FFFF).abs_diff(want & 0xFF_FFFF) <= 1, "depth {got:X} {want:X} of case {case}");
            }
        }
        assert!(all > 750);
        assert!(constant > 120 && drawn < all - 35, "{constant} of one colour, {drawn} of {all} drawn");
    }
}

/// Depth and stencil, with a colour and without, are what a pass begins with.
#[test]
fn a_quad_before_a_scene_is_not_drawn() {
    let Some(mut bench) = Bench::new(Mode::Never, 2.0) else { return };
    let views =
        [Rect::<u32> { left: 0, top: 32, right: 64, bottom: 0 }, Rect { left: 8, top: 24, right: 40, bottom: 5 }];
    bench.draw_quad(ALL, 0.5, [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(bench.take_draws(), 0, "one colour");
    for (n, inside) in (1u8..).zip(views.iter().cycle().take(6)) {
        let with_colour = n > 2;
        let regs = bench.regs();
        set_depth(regs, Some(CompareFunc::ALWAYS));
        regs.rasterizer.set_viewport_size_x(raw(inside.width() as f32 / 2.0));
        regs.rasterizer.set_viewport_size_y(raw(inside.height() as f32 / 2.0));
        let corner = regs.rasterizer.viewport_corner_mut();
        corner.set_x(inside.left as i32);
        corner.set_y(inside.bottom as i32);
        let merger = regs.framebuffer.output_merger_mut();
        merger.set_depth_color_mask(merger.depth_color_mask() & !0xF00 | if with_colour { 0xF00 } else { 0 });
        let stencil = merger.stencil_test_mut();
        stencil.set_enable(true);
        stencil.set_func(CompareFunc::ALWAYS);
        stencil.set_reference_value(n.into());
        stencil.set_write_mask(0xFF);
        stencil.set_action_depth_pass(StencilAction::REPLACE);
        let before = bench.pictures();
        bench.draw_quad(ALL, 1.0, [1.0, f32::from(n) / 255.0, 0.0, 1.0]);
        assert_eq!(bench.take_draws(), 0, "{n}");
        let after = bench.pictures();
        let count = |bytes: &[u8], value: [u8; 4]| bytes.as_chunks::<4>().0.iter().filter(|it| **it == value).count();
        let area = (inside.width() * inside.height()) as usize;
        assert_eq!(count(&after[1], [0xFF, 0xFF, 0xFF, n]), area);
        assert_eq!(count(&after[0], [255, 0, n, 255]), if with_colour { area } else { 0 });
        let changed = |n: usize| {
            let pixels = before[n].as_chunks::<4>().0.iter().zip(after[n].as_chunks::<4>().0);
            pixels.filter(|(before, after)| before != after).count()
        };
        assert!(changed(0) <= area && changed(1) <= area);
    }
    bench.finish();
}

/// Most GPUs of computers have granules of one pixel.
#[test]
fn a_clear_in_parts() {
    let Some(mut bench) = Bench::new(Mode::Never, 1.0) else { return };
    let cases = [([3, 5, 50, 27], (16, 8)), ([0, 0, 64, 30], (16, 16)), ([1, 1, 9, 9], (32, 32))];
    for (stencil, (area, granule)) in (0x5A..).zip(cases) {
        bench.draw_quad(ALL, 0.25, [1.0, 0.0, 0.0, 1.0]);
        let regs = bench.core.state.regs.internal;
        let gpu = &mut bench.gpu;
        let target = gpu.cache.draw_target(&mut gpu.runtime, &regs, (true, true), (false, false)).unwrap();
        let [left, bottom, right, top] = area;
        let clear =
            DepthClear { area: Rect { left, top, right, bottom }, depth: 0.5, stencil, colour: Some([0, 255, 0, 128]) };
        gpu.runtime.gfx.set_clear_deferral(true);
        let framebuffer = &gpu.cache.framebuffers[target.framebuffer];
        assert!(gpu.cache.surfaces[framebuffer.params.depth].base().params.width >= WIDTH);
        clear_in_granules(&mut gpu.runtime, &mut gpu.cache.surfaces, framebuffer, &clear, granule);
        gpu.runtime.gfx.set_clear_deferral(false);
        gpu.cache.finish_draw(&mut gpu.runtime, &target, true, true);
        let [colour, depth] = bench.pictures();
        let count = |bytes: &[u8], value: [u8; 4]| bytes.as_chunks::<4>().0.iter().filter(|it| **it == value).count();
        let inside = ((right - left) * (top - bottom)) as usize;
        assert_eq!(count(&colour, [128, 0, 255, 0]), inside);
        assert_eq!(count(&colour, [255, 0, 0, 255]), (WIDTH * HEIGHT) as usize - inside);
        assert_eq!(depth.as_chunks::<4>().0.iter().filter(|it| it[3] == stencil).count(), inside);
    }
    bench.finish();
}
