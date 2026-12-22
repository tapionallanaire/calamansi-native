// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: command lists drawn by the GPU of this computer, against the software rasterizer.
//!
//! The hints that need `clear_substitution` are kept from the renderer (see [`Plain`]).

mod one_list;

use super::vertices::upload_size;
use super::*;
use crate::Gfx;
use crate::pipelines::{VertexAttribute, VertexBinding};
use crate::scheduler::tests::{ONE_BLIT_HELPER, assert_no_misuse, kept_device};
use cal3ds_pica::accelerated::VertexArrayInfo;
use cal3ds_pica::core::ListContext;
use cal3ds_pica::facts::NoJudge;
use cal3ds_pica::regs::{
    BlendEquation, BlendFactor, ColorFormat, CompareFunc, CullMode, DepthBuffering, DepthFormat, IndexFormat, LogicOp,
    PixelFormat as ScreenFormat, RegsInternal, ScissorMode, StencilAction, TextureFilter, TextureFormat,
    TriangleTopology, VertexAttributeFormat, base,
};
use cal3ds_pica::software::SoftwareRasterizer;
use cal3ds_pica::{F24, PicaCore};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const LIST: PAddr = PAddr(0x2000_0000);
const VERTICES: PAddr = PAddr(0x1800_0000);
/// From `VERTICES`.
const COLOURS: u32 = 0x1_0000;
const INDICES: u32 = 0x2_0000;
const TARGET: PAddr = PAddr(0x1820_0000);
const DEPTH: PAddr = PAddr(0x1824_0000);
const TEXTURE: PAddr = PAddr(0x1828_0000);
const COPY: PAddr = PAddr(0x182C_0000);
const WIDTH: u32 = 64;
const HEIGHT: u32 = 32;
const BYTES: u32 = WIDTH * HEIGHT * 4;

struct Random(u64);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % u64::from(end)) as u32
    }
    fn one_in(&mut self, times: u32) -> bool {
        self.below(times) == 0
    }
    fn unit(&mut self) -> f32 {
        self.below(256) as f32 / 255.0
    }
    fn bytes(&mut self, count: u32) -> Vec<u8> {
        (0..count).map(|_| self.below(256) as u8).collect()
    }
}
/// Raw float24.
fn raw(value: f32) -> u32 {
    let bits = value.to_bits();
    if value == 0.0 { 0 } else { bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF }
}

/// Passes draws on without the hints of the core, and none at all to `list_results`.
struct Plain<'a> {
    of: &'a mut VulkanRasterizer,
    /// Who shades the vertices.
    on_gpu: bool,
    culled: u64,
    accelerated: u32,
    shaded: u32,
}
impl Plain<'_> {
    fn hints(&self) -> DrawHints {
        DrawHints { subpixel_cull_mask: self.culled, ..Default::default() }
    }
}
impl Rasterizer for Plain<'_> {
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, _: &DrawHints) -> bool {
        let hints = self.hints();
        let taken = self.on_gpu && self.of.draw_accelerated(pica, indexed, &hints);
        self.accelerated += u32::from(taken);
        taken
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], _: &DrawHints) {
        self.shaded += u32::from(!triangles.is_empty());
        self.of.draw_triangles(pica, triangles, &DrawHints::default());
    }
    fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        self.of.fill(config)
    }
    fn display_transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        self.of.display_transfer(config)
    }
    fn texture_copy(&mut self, config: &DisplayTransferConfig) -> bool {
        self.of.texture_copy(config)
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
}

/// A folder, gone at the end.
struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// The fields go in this order.
struct Bench {
    gpu: VulkanRasterizer,
    core: PicaCore,
    memory: Arc<GuestMemory>,
    _folder: Folder,
    _alone: parking_lot::MutexGuard<'static, ()>,
}
impl Bench {
    fn new() -> Option<Self> {
        Self::with(Settings { async_shader_compilation: false, ..Default::default() })
    }
    fn with(settings: Settings) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let alone = ONE_BLIT_HELPER.lock();
        let device = kept_device()?;
        let name = format!("cal3ds-rasterizer-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
        let folder = Folder(std::env::temp_dir().join(name));
        std::fs::create_dir_all(&folder.0).unwrap();
        let stand_in_shaders = match settings.stand_in_shaders {
            StandInShaders::On => StandInShaders::On,
            _ => StandInShaders::Off,
        };
        let settings = Arc::new(Settings { stand_in_shaders, use_disk_shader_cache: false, ..settings });
        let memory = GuestMemory::new(false).unwrap();
        let runtime = TextureRuntime::new(Gfx::new(device), &settings, 2);
        let dirs = Arc::new(UserDirs::new(folder.0.clone()));
        let gpu = VulkanRasterizer::new(runtime, memory.clone(), Arc::default(), dirs, &settings, 1);
        let mut core = PicaCore::new(memory.clone());
        set_up(&mut core.state);
        Some(Self { gpu, core, memory, _folder: folder, _alone: alone })
    }
    fn regs(&mut self) -> &mut RegsInternal {
        self.core.state.dirty = cal3ds_pica::regs::DirtyRegs::ALL;
        &mut self.core.state.regs.internal
    }
    /// The CPU writes.
    fn put(&mut self, addr: PAddr, bytes: &[u8]) {
        self.gpu.invalidate(addr, bytes.len() as u32);
        assert!(self.memory.write_phys(addr, bytes));
    }
    fn bytes(&self, addr: PAddr, len: u32) -> Vec<u8> {
        let mut bytes = vec![0; len as usize];
        assert!(self.memory.phys(addr, len).unwrap().copy_to(0, &mut bytes));
        bytes
    }
    fn read(&mut self, addr: PAddr, len: u32) -> Vec<u8> {
        self.gpu.flush(addr, len);
        self.bytes(addr, len)
    }
    fn put_vertices(&mut self, vertices: &[Vertex]) {
        let positions: Vec<_> = vertices.iter().map(|vertex| vertex.position).collect();
        let rest: Vec<_> = vertices.iter().map(|vertex| (vertex.colour, vertex.texel, 7.0f32)).collect();
        let rest: Vec<[f32; 7]> = rest.into_iter().map(|([r, g, b, a], [u, v], gap)| [r, g, b, a, gap, u, v]).collect();
        self.put(VERTICES, bytemuck::cast_slice(&positions));
        self.put(VERTICES.offset(COLOURS), bytemuck::cast_slice(&rest));
        self.regs().pipeline.set_num_vertices(vertices.len() as u32);
    }
    fn put_indices(&mut self, indices: &[u16], format: IndexFormat) {
        let bytes: Vec<u8> = match format {
            IndexFormat::BYTE => indices.iter().map(|index| *index as u8).collect(),
            _ => bytemuck::cast_slice(indices).to_vec(),
        };
        self.put(VERTICES.offset(INDICES), &bytes);
        let regs = &mut self.regs().pipeline;
        regs.set_num_vertices(indices.len() as u32);
        regs.index_array_mut().set_format(format);
    }
    /// Runs a list that only starts the draw.
    fn draw(&mut self, indexed: bool, on_gpu: bool, culled: u64) -> (u32, u32) {
        let mut plain = Plain { of: &mut self.gpu, on_gpu, culled, accelerated: 0, shaded: 0 };
        let left_out = plain.of.draws_not_drawn();
        trigger(&mut self.core, &self.memory, &mut plain, indexed);
        let may_leave_out = plain.of.asynchronous || culled != 0;
        assert!(may_leave_out || plain.of.draws_not_drawn() == left_out, "a draw was left out");
        (plain.accelerated, plain.shaded)
    }
    /// The same in software, into memory.
    fn draw_in_software(&mut self, indexed: bool) {
        trigger(&mut self.core, &self.memory, &mut SoftwareRasterizer::new(self.memory.clone()), indexed);
    }
    fn finish(self) {
        drop(self);
        assert_no_misuse();
    }
}
fn trigger(core: &mut PicaCore, memory: &GuestMemory, rasterizer: &mut dyn Rasterizer, indexed: bool) {
    let list: [u32; 2] = [1, (base::PIPELINE + if indexed { 0x2F } else { 0x2E }) | (0xF << 16)];
    assert!(memory.write_phys(LIST, bytemuck::cast_slice(&list)));
    let mut cx = ListContext {
        rasterizer,
        judge: &mut NoJudge,
        interrupts: &mut Vec::new(),
        list_copy: None,
        called: &[],
        called_bytes: &[],
    };
    core.process_list(LIST, 8, false, &mut cx);
}

#[derive(Clone, Copy, Debug)]
struct Vertex {
    position: [f32; 4],
    colour: [f32; 4],
    texel: [f32; 2],
}
/// Pixels from the left and from below.
fn at(x: f32, y: f32, z: f32, colour: [f32; 4]) -> Vertex {
    let (u, v) = (x / WIDTH as f32, y / HEIGHT as f32);
    Vertex { position: [u * 2.0 - 1.0, v * 2.0 - 1.0, z, 1.0], colour, texel: [u, v] }
}
/// Left, bottom, right, top in pixels.
fn quad([left, bottom, right, top]: [u32; 4], z: f32, colour: [f32; 4]) -> [Vertex; 6] {
    let [left, bottom, right, top] = [left, bottom, right, top].map(|value| value as f32);
    let corner = |x, y| at(x, y, z, colour);
    let (a, b, c, d) = (corner(left, bottom), corner(right, bottom), corner(right, top), corner(left, top));
    [a, b, c, a, c, d]
}
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
/// Bytes of a pixel.
const RED_PIXEL: [u8; 4] = [255, 0, 0, 255];
const GREEN_PIXEL: [u8; 4] = [0, 255, 0, 255];

/// A shader that passes position, colour and coordinates on. They come from two arrays, the colour and the coordinates
/// interleaved with a gap between.
fn set_up(state: &mut PicaState) {
    let moves: [u32; 3] = std::array::from_fn(|n| 0x13 << 26 | (n as u32) << 21 | (n as u32) << 12);
    state.vs.write_program(0, &moves);
    state.vs.write_program(3, &[0x22 << 26]);
    state.vs.write_swizzles(0, &[0x1B << 5 | 0xF]);
    let regs = &mut state.regs.internal;
    regs.vs.set_input_buffer_config(0xA000_0002);
    regs.vs.set_input_attribute_to_register_map_low(0x7654_3210);
    regs.vs.set_output_mask(7);
    let words = regs.words_mut();
    words[0x04F] = 3;
    words[0x050..0x053].copy_from_slice(&[0x0302_0100, 0x0B0A_0908, 0x1F1F_0D0C]);
    let arrays = regs.pipeline.vertex_attributes_mut();
    arrays.set_base_address(VERTICES.0 / 16);
    arrays.set_max_attribute_index(2);
    let [first, second, ..] = arrays.attribute_loaders_mut();
    first.set_byte_count(16);
    first.set_component_count(1);
    first.set_component(0, 0);
    second.set_data_offset(COLOURS);
    second.set_byte_count(28);
    second.set_component_count(3);
    [1, 12, 2].into_iter().enumerate().for_each(|(n, attribute)| second.set_component(n, attribute));
    for (attribute, elements) in [(0, 4), (1, 4), (2, 2)] {
        arrays.set_format(attribute, VertexAttributeFormat::FLOAT, elements);
    }
    regs.pipeline.index_array_mut().set_offset(INDICES);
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
    // The first stage gives the colour of the vertex, the others pass it on.
    for (stage, sources) in [(0xC0, 0), (0xC8, 0xF), (0xD0, 0xF), (0xD8, 0xF), (0xF0, 0xF), (0xF8, 0xF)] {
        regs.words_mut()[stage] = sources | sources << 16;
    }
    state.dirty = cal3ds_pica::regs::DirtyRegs::ALL;
}
fn sample_texture(regs: &mut RegsInternal, addr: PAddr, (width, height): (u32, u32)) {
    regs.texturing.main_config_mut().set_texture0_enable(true);
    regs.texturing.set_texture0_format(TextureFormat::RGBA8);
    let texture = regs.texturing.texture0_mut();
    texture.set_width(width);
    texture.set_height(height);
    texture.set_address(addr.0 / 8);
    texture.set_mag_filter(TextureFilter::NEAREST);
    texture.set_min_filter(TextureFilter::NEAREST);
    regs.words_mut()[0xC0] = 0x0003_0003;
}

/// Where a pixel is in a tiled buffer. `y` from below.
fn place(x: u32, y: u32) -> usize {
    let spread = |value: u32| (0..3).map(|bit| (value >> bit & 1) << (2 * bit)).sum::<u32>();
    let row = HEIGHT - 1 - y;
    (((row / 8 * (WIDTH / 8) + x / 8) * 64 + spread(x % 8) + spread(row % 8) * 2) * 4) as usize
}
fn pixel(target: &[u8], x: u32, y: u32) -> [u8; 4] {
    // Bytes in memory are A, B, G, R.
    let [a, b, g, r] = target[place(x, y)..][..4].try_into().unwrap();
    [r, g, b, a]
}

#[test]
fn every_way_a_draw_can_come_gives_the_same_picture() {
    let Some(mut bench) = Bench::new() else { return };
    assert_eq!(size_of::<HardwareVertex>(), 88);
    let empty = vec![0; BYTES as usize];
    let vertices = [quad([8, 4, 24, 20], -0.5, RED), quad([32, 8, 48, 24], -0.5, GREEN)].concat();
    let wants = |x: u32, y: u32| match (x, y) {
        (8..24, 4..20) => RED_PIXEL,
        (32..48, 8..24) => GREEN_PIXEL,
        _ => [0; 4],
    };
    let check = |bench: &mut Bench, what: &str| {
        let picture = bench.read(TARGET, BYTES);
        for (x, y) in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y))) {
            assert_eq!(pixel(&picture, x, y), wants(x, y), "{what}: {x}, {y}");
        }
        bench.put(TARGET, &empty);
    };
    bench.put(TARGET, &empty);
    bench.put_vertices(&vertices);
    assert_eq!(bench.draw(false, true, 0), (1, 0));
    check(&mut bench, "vertices");
    assert_eq!(bench.draw(false, false, 0), (0, 1));
    check(&mut bench, "vertices that the CPU shaded");

    let indices: Vec<u16> = (0..12).rev().collect();
    for format in [IndexFormat::BYTE, IndexFormat(1)] {
        bench.put_indices(&indices, format);
        for turn in 0..3 {
            assert_eq!(bench.draw(true, true, 0), (1, 0));
            check(&mut bench, &format!("indices, {format:?}, turn {turn}"));
        }
    }

    // Two more triangles that are not to be seen: the culled ones.
    let more = [&quad([0, 0, 64, 32], -0.5, [1.0; 4])[..], &vertices].concat();
    bench.put_vertices(&more);
    assert_eq!(bench.draw(false, true, 0b11), (1, 0));
    check(&mut bench, "without the first two triangles");
    // From another first vertex.
    bench.regs().pipeline.set_vertex_offset(3);
    bench.regs().pipeline.set_num_vertices(15);
    assert_eq!(bench.draw(false, true, 1), (1, 0));
    check(&mut bench, "without the first triangle, from vertex 3");
    bench.regs().pipeline.set_vertex_offset(6);
    bench.regs().pipeline.set_num_vertices(12);
    assert_eq!(bench.draw(false, true, 0), (1, 0));
    check(&mut bench, "from vertex 6");
    bench.regs().pipeline.set_vertex_offset(0);
    for format in [IndexFormat::BYTE, IndexFormat(1)] {
        bench.put_indices(&(0..18).collect::<Vec<_>>(), format);
        assert_eq!(bench.draw(true, true, 0b11), (1, 0));
        check(&mut bench, "indices without the first two triangles");
    }
    // Nothing is left.
    let before = bench.gpu.draws_not_drawn();
    assert_eq!(bench.draw(true, true, 0x3F), (1, 0));
    assert_eq!(bench.gpu.draws_not_drawn(), before + 1);
    assert!(bench.read(TARGET, BYTES) == empty);
    bench.finish();
}

#[test]
fn attributes_without_an_array() {
    let Some(mut bench) = Bench::new() else { return };
    bench.put(TARGET, &vec![0; BYTES as usize]);
    bench.put_vertices(&quad([0, 0, 16, 16], -0.5, RED));
    // The colour is the same for all.
    bench.core.state.default_attributes[1] = [0.0, 1.0, 0.2, 1.0].map(F24::new);
    let arrays = bench.regs().pipeline.vertex_attributes_mut();
    arrays.set_attribute_mask(0b110);
    arrays.attribute_loaders_mut()[1].set_component_count(0);
    assert_eq!(bench.draw(false, true, 0), (1, 0));
    let picture = bench.read(TARGET, BYTES);
    assert_eq!((pixel(&picture, 3, 3), pixel(&picture, 16, 3)), ([0, 255, 51, 255], [0; 4]));

    let layout = bench.gpu.draw.state.vertex;
    assert_eq!((layout.binding_count, layout.attribute_count), (2, 16));
    let fixed = VertexBinding(layout.bindings[1]);
    // The value for attributes that nobody set, and those of attributes 1 and 2. Attributes 12 to 15 come after others for
    // their register.
    assert_eq!((fixed.fixed(), fixed.binding(), u32::from(fixed.byte_count())), (1, 1, 3 * 16));
    let attributes = layout.attributes.map(VertexAttribute);
    assert_eq!((attributes[0].binding(), attributes[0].size(), attributes[0].offset()), (0, 4, 0));
    assert_eq!((attributes[1].binding(), attributes[1].location(), attributes[1].offset()), (1, 1, 16));
    assert_eq!((attributes[2].binding(), attributes[2].offset()), (1, 32));
    assert_eq!((attributes[3].binding(), attributes[3].offset()), (1, 0));
    bench.finish();
}

/// The software rasterizer knows no targets upside down.
#[test]
fn a_target_upside_down() {
    let Some(mut bench) = Bench::new() else { return };
    let empty = vec![0; BYTES as usize];
    bench.put_vertices(&[quad([8, 4, 24, 20], -0.5, RED), quad([32, 4, 48, 20], -0.5, GREEN)].concat());
    bench.regs().rasterizer.set_cull_mode(CullMode(1));
    for flip in [true, false] {
        bench.regs().framebuffer.framebuffer_mut().set_flip(flip);
        let mut seen = [true, false].map(|on_gpu| {
            bench.put(TARGET, &empty);
            bench.draw(false, on_gpu, 0);
            bench.read(TARGET, BYTES)
        });
        assert!(seen[0] == seen[1]);
        bench.regs().rasterizer.set_cull_mode(CullMode(2));
        bench.put(TARGET, &empty);
        bench.draw(false, true, 0);
        let other = bench.read(TARGET, BYTES);
        bench.regs().rasterizer.set_cull_mode(CullMode(1));
        // One of the two ways to cull leaves both quads, the other none, whichever way up the target is.
        assert!((seen[0] == empty) != (other == empty));
        if seen[0] == empty {
            seen[0] = other;
        }
        let row = |y: u32| if flip { y } else { HEIGHT - 1 - y };
        for (x, y) in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y))) {
            let want = match (x, y) {
                (8..24, 4..20) => RED_PIXEL,
                (32..48, 4..20) => GREEN_PIXEL,
                _ => [0; 4],
            };
            assert_eq!(pixel(&seen[0], x, row(y)), want, "{x}, {y}, {flip}");
        }
    }
    bench.finish();
}

/// Registers and vertices of a draw at random. Its edges are on those of pixels, so that every pixel is known.
fn at_random(bench: &mut Bench, random: &mut Random) {
    // Minimum and maximum are done in the shader, with a copy of the target from before the draw. The alpha that comes of
    // it is then the source alpha of the colour, if the host blends that.
    let mut equations = [0; 2].map(|_: u32| random.below(5));
    if equations[1] > 2 {
        equations[0] = 3 + random.below(2);
    }
    let quads = if equations.iter().any(|equation| *equation > 2) { 1 } else { 1 + random.below(3) };
    let vertices: Vec<_> = (0..quads)
        .flat_map(|_| {
            let (x, y) = (random.below(WIDTH - 1), random.below(HEIGHT - 1));
            let right = x + 1 + random.below(WIDTH - x);
            let top = y + 1 + random.below(HEIGHT - y);
            let colour = [random.unit(), random.unit(), random.unit(), random.unit()];
            // Depths that are the same only where both have them exactly.
            let depth =
                if random.one_in(3) { random.below(2) as f32 } else { random.below(1 << 20) as f32 / 1048583.0 };
            let mut quad = quad([x, y, right, top], -depth, colour);
            if random.one_in(3) {
                quad.reverse();
            }
            quad
        })
        .collect();
    bench.put_vertices(&vertices);
    let func = |random: &mut Random| CompareFunc(random.below(8));
    let is_textured = random.one_in(2);
    let regs = bench.regs();
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_depth_color_mask(if random.one_in(3) { random.below(16) << 8 } else { 0xF00 });
    merger.set_depth_test_enable(random.one_in(2));
    merger.set_depth_write_enable(random.one_in(2));
    merger.set_depth_test_func(func(random));
    merger.set_alphablend_enable(random.one_in(2));
    merger.set_logic_op(if random.one_in(2) { LogicOp::COPY } else { LogicOp(random.below(16)) });
    merger.blend_const_mut().0[0] = random.below(0xFFFF) << 16 | random.below(0xFFFF);
    let blending = merger.alpha_blending_mut();
    // Azahar's shaders, which do minimum and maximum, have no `SOURCE_ALPHA_SATURATE`: the last factor.
    let [rgb, alpha] = equations;
    let factor = |random: &mut Random, equation: u32| BlendFactor(random.below(if equation < 3 { 15 } else { 14 }));
    blending.set_blend_equation_rgb(BlendEquation(rgb));
    blending.set_blend_equation_a(BlendEquation(alpha));
    blending.set_factor_source_rgb(factor(random, rgb));
    blending.set_factor_dest_rgb(factor(random, rgb));
    blending.set_factor_source_a(factor(random, alpha));
    blending.set_factor_dest_a(factor(random, alpha));
    let alpha = merger.alpha_test_mut();
    alpha.set_enable(random.one_in(4));
    alpha.set_func(func(random));
    alpha.set_reference(random.below(256));
    let stencil = merger.stencil_test_mut();
    stencil.set_enable(random.one_in(3));
    stencil.set_func(func(random));
    stencil.set_reference_value(random.below(256));
    stencil.set_input_mask(random.below(256));
    stencil.set_write_mask(random.below(256));
    stencil.set_action_stencil_fail(StencilAction(random.below(8)));
    stencil.set_action_depth_fail(StencilAction(random.below(8)));
    stencil.set_action_depth_pass(StencilAction(random.below(8)));
    let rasterizer = &mut regs.rasterizer;
    rasterizer.set_cull_mode(if random.one_in(3) { CullMode(1 + random.below(2)) } else { CullMode::KEEP_ALL });
    let scissor = rasterizer.scissor_test_mut();
    scissor.set_mode([ScissorMode::DISABLED, ScissorMode::EXCLUDE, ScissorMode::INCLUDE][random.below(3) as usize]);
    let (x, y) = (random.below(WIDTH), random.below(HEIGHT));
    scissor.set_x1(x);
    scissor.set_y1(y);
    scissor.set_x2(x + random.below(WIDTH - x));
    scissor.set_y2(y + random.below(HEIGHT - y));
    if is_textured {
        sample_texture(regs, TEXTURE, (WIDTH, HEIGHT));
    } else {
        regs.texturing.main_config_mut().set_texture0_enable(false);
        regs.words_mut()[0xC0] = 0;
    }
}

/// Several draws in a row over the same target, with every test and every way to blend.
#[test]
fn draws_at_random_give_what_the_software_rasterizer_gives() {
    let Some(mut bench) = Bench::new() else { return };
    let mut random = Random(5);
    let mut drawn = 0;
    for case in 0..250 {
        let (colour, depth) = (random.bytes(BYTES), random.bytes(BYTES));
        let texture = random.bytes(BYTES);
        bench.put(TEXTURE, &texture);
        // Drawing by drawing, so that what is off by one does not add up: the next begins with what the software left.
        let (mut colour, mut depth) = (colour, depth);
        for draw in 0..3 {
            at_random(&mut bench, &mut random);
            bench.put(TARGET, &colour);
            bench.put(DEPTH, &depth);
            let on_gpu = !random.one_in(3);
            let (accelerated, shaded) = bench.draw(false, on_gpu, 0);
            assert_eq!(accelerated, u32::from(on_gpu));
            drawn += accelerated + shaded;
            let got = [bench.read(TARGET, BYTES), bench.read(DEPTH, BYTES)];

            bench.put(TARGET, &colour);
            bench.put(DEPTH, &depth);
            bench.draw_in_software(false);
            (colour, depth) = (bench.bytes(TARGET, BYTES), bench.bytes(DEPTH, BYTES));
            let regs = bench.core.state.regs.internal;
            // Each quad that blends over another rounds again.
            let most = (2 * regs.pipeline.num_vertices() / 6) as u8;
            let stencil = regs.framebuffer.output_merger().stencil_test();
            let text = || {
                let words = &regs.words()[0x100..0x120];
                format!("case {case}, draw {draw}, GPU {on_gpu}, {words:X?}, stencil {:X?}", stencil)
            };
            for (at, (got, want)) in got[0].iter().zip(&colour).enumerate() {
                assert!(got.abs_diff(*want) <= most, "colour byte {at}: {got} for {want}, {}", text());
            }
            for (got, want) in got[1].as_chunks::<4>().0.iter().zip(depth.as_chunks::<4>().0) {
                let [got, want] = [*got, *want].map(u32::from_le_bytes);
                assert_eq!(got >> 24, want >> 24, "stencil {got:X} {want:X}, {}", text());
                assert!((got & 0xFF_FFFF).abs_diff(want & 0xFF_FFFF) <= 2, "depth {got:X} {want:X}, {}", text());
            }
        }
    }
    assert!(drawn > 600);
    bench.finish();
}

/// The picture of the draw before is sampled, then a target samples itself.
#[test]
fn what_was_drawn_can_be_sampled() {
    let Some(mut bench) = Bench::new() else { return };
    bench.put(TARGET, &vec![0; BYTES as usize]);
    bench.put(COPY, &vec![0; BYTES as usize]);
    let gradient: Vec<_> = (0..8).flat_map(|n| quad([n * 8, 0, n * 8 + 8, 32], -0.5, [n as f32 / 8.0; 4])).collect();
    bench.put_vertices(&gradient);
    bench.draw(false, true, 0);
    let drawn = bench.read(TARGET, BYTES);
    assert_eq!([pixel(&drawn, 0, 9), pixel(&drawn, 32, 9)], [[0; 4], [128; 4]]);

    sample_texture(bench.regs(), TARGET, (WIDTH, HEIGHT));
    bench.regs().framebuffer.framebuffer_mut().set_color_buffer_address(COPY.0 / 8);
    bench.put_vertices(&quad([0, 0, 64, 32], -0.5, RED));
    bench.draw(false, true, 0);
    assert!(bench.read(COPY, BYTES) == drawn);
    assert!(bench.gpu.last_textures.is_some());
    let set = bench.gpu.pipelines.bindings.sets[1];
    bench.draw(false, true, 0);
    assert_eq!(bench.gpu.runtime.gfx.scheduler.ticks().current(), bench.gpu.last_textures.as_ref().unwrap().tick());
    let again = bench.gpu.pipelines.bindings.sets[1];
    bench.draw(false, true, 0);
    assert_eq!(bench.gpu.pipelines.bindings.sets[1], again, "the set of the draw before");
    assert_ne!(set, vk::DescriptorSet::null());

    // The right half is drawn with the left one, in place.
    let mut half = quad([32, 0, 64, 32], -0.5, RED);
    half.iter_mut().for_each(|vertex| vertex.texel[0] -= 0.5);
    bench.put_vertices(&half);
    bench.regs().texturing.texture0_mut().set_address(COPY.0 / 8);
    bench.draw(false, true, 0);
    let picture = bench.read(COPY, BYTES);
    for (x, y) in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y))) {
        assert_eq!(pixel(&picture, x, y), pixel(&drawn, x % 32, y), "{x}, {y}");
    }
    assert!(bench.gpu.last_textures.is_none());
    bench.finish();
}

#[test]
fn the_cpu_can_write_vertices_that_were_drawn_from() {
    let Some(mut bench) = Bench::new() else { return };
    bench.put(TARGET, &vec![0; BYTES as usize]);
    let mut left_in_place = 0;
    for turn in 0..40u32 {
        // The game leaves the first quad alone for a while, and then writes over it right after it has drawn it.
        let colour = if turn < 20 { RED } else { GREEN };
        if turn == 0 || turn >= 20 {
            bench.put_vertices(&quad([0, 0, 32, 32], -0.5, colour));
        }
        bench.draw(false, true, 0);
        left_in_place += u32::from(bench.gpu.in_place_tick == bench.gpu.runtime.gfx.scheduler.ticks().current());
        bench.put_vertices(&quad([32, 0, 64, 32], -0.5, [1.0; 4]));
        bench.put_vertices(&quad([0, 0, 32, 32], -0.5, colour));
        let picture = bench.read(TARGET, BYTES);
        let want = if turn < 20 { RED_PIXEL } else { GREEN_PIXEL };
        assert_eq!((pixel(&picture, 5, 5), pixel(&picture, 40, 5)), (want, [0; 4]), "turn {turn}");
        bench.gpu.tick_frame(&bench.core.state.regs.screens);
    }
    // Drawn for long without a write, they are read in place where the device can.
    for _ in 0..200 {
        bench.draw(false, true, 0);
        left_in_place += u32::from(bench.gpu.in_place_tick == bench.gpu.runtime.gfx.scheduler.ticks().current());
        bench.gpu.runtime.gfx.flush(None, None);
        bench.gpu.tick_frame(&bench.core.state.regs.screens);
    }
    assert_eq!(left_in_place > 0, bench.gpu.guest.is_some());
    bench.put_vertices(&quad([32, 0, 64, 32], -0.5, [1.0; 4]));
    let picture = bench.read(TARGET, BYTES);
    assert_eq!((pixel(&picture, 5, 5), pixel(&picture, 40, 5)), (GREEN_PIXEL, [0; 4]));
    bench.finish();
}

/// A quad that is read in place from now on, if the device can.
fn draw_until_in_place(bench: &mut Bench) {
    bench.put(TARGET, &vec![0; BYTES as usize]);
    bench.put_vertices(&quad([0, 0, 32, 32], -0.5, RED));
    for _ in 0..40 {
        bench.draw(false, true, 0);
        bench.gpu.tick_frame(&bench.core.state.regs.screens);
    }
    bench.draw(false, true, 0);
    assert_eq!(!bench.gpu.draw.in_place.is_empty(), bench.gpu.guest.is_some());
}
#[test]
fn a_fill_waits_for_draws_that_read_there() {
    let Some(mut bench) = Bench::new() else { return };
    draw_until_in_place(&mut bench);
    let mut fill = MemoryFillConfig::default();
    fill.set_address_start(VERTICES.0 / 8);
    fill.set_address_end((VERTICES.0 + 0x1000) / 8);
    fill.set_fill_32bit(true);
    let tick = bench.gpu.runtime.gfx.scheduler.ticks().current();
    assert!(bench.gpu.fill(&fill));
    if bench.gpu.guest.is_some() {
        assert!(bench.gpu.runtime.gfx.scheduler.ticks().known() >= tick);
    }
    assert_eq!(bench.read(VERTICES, 64), [0; 64]);
    assert_eq!(pixel(&bench.read(TARGET, BYTES), 5, 5), RED_PIXEL);
    bench.finish();
}
#[test]
fn a_submission_while_a_draw_is_put_together() {
    let Some(mut bench) = Bench::new() else { return };
    draw_until_in_place(&mut bench);
    let gpu = &mut bench.gpu;
    gpu.runtime.gfx.flush(None, None);
    gpu.renew_in_place();
    let tick = gpu.runtime.gfx.scheduler.ticks().current();
    let expected = gpu.guest.is_some().then_some(tick);
    assert_eq!(gpu.in_place.lock().on_write(VERTICES, 4), expected, "the tick that reads the vertices");
    bench.finish();
}
#[test]
fn more_vertices_than_fit_are_left_to_the_cpu() {
    let Some(mut bench) = Bench::new() else { return };
    // The bytes of both arrays are multiples of 2^32.
    for (indexed, count) in [(false, 0x4000_0000), (true, 0x8000_0000)] {
        bench.regs().pipeline.set_num_vertices(count);
        let info = VertexArrayInfo { min: 0, max: count - 1, input_size: 0 };
        assert_eq!(upload_size(&bench.regs().pipeline, &info, 1), u64::from(count) * 44);
        let taken = bench.gpu.draw_accelerated(&mut bench.core.state, indexed, &DrawHints::default());
        // There is no memory for that many indices, and so nothing to draw.
        assert_eq!(taken, indexed);
    }
    bench.finish();
}

#[test]
fn fills_transfers_and_the_screen() {
    let Some(mut bench) = Bench::new() else { return };
    let mut fill = MemoryFillConfig::default();
    fill.set_address_start(TARGET.0 / 8);
    fill.set_address_end((TARGET.0 + BYTES) / 8);
    fill.set_value_32bit(0xFF00_00FF);
    fill.set_fill_32bit(true);
    assert!(bench.gpu.fill(&fill));
    assert!(bench.gpu.holds_newer(TARGET, BYTES));
    bench.put_vertices(&quad([0, 0, 32, 32], -0.5, GREEN));
    bench.draw(false, true, 0);

    let mut transfer = DisplayTransferConfig::default();
    transfer.set_input_address(TARGET.0 / 8);
    transfer.set_output_address(COPY.0 / 8);
    transfer.set_input_width(WIDTH);
    transfer.set_input_height(HEIGHT);
    transfer.set_output_width(WIDTH);
    transfer.set_output_height(HEIGHT);
    assert!(bench.gpu.display_transfer(&transfer));

    let mut screen = FramebufferConfig::default();
    screen.set_width(WIDTH);
    screen.set_height(HEIGHT);
    screen.set_color_format(ScreenFormat::RGBA8);
    let image = bench.gpu.screen_image(&screen, COPY, WIDTH).unwrap();
    assert_ne!((image.image, image.view), (vk::Image::null(), vk::ImageView::null()));
    assert!(!image.upright && image.width >= WIDTH && image.height >= HEIGHT);
    let Rect { left, top, right, bottom } = image.texcoords;
    assert!(top == 0.0 && bottom <= 1.0 && (left - right).abs() <= 1.0 && left != right);
    assert!(bench.gpu.screen_image(&screen, PAddr(0), WIDTH).is_none());

    let linear = bench.read(COPY, BYTES);
    let at = |x: u32, y: u32| <[u8; 4]>::try_from(&linear[((y * WIDTH + x) * 4) as usize..][..4]).unwrap();
    assert_eq!([at(3, 3), at(40, 3)], [[255, 0, 255, 0], [255, 0, 0, 255]]);
    bench.finish();
}

#[test]
fn texture_coordinates_of_a_picture_on_its_side() {
    let coordinates = texcoords(&Rect { left: 10, top: 40, right: 60, bottom: 0 }, 100, 80);
    assert_eq!(coordinates, Rect { left: 0.0, top: 0.1, right: 0.5, bottom: 0.6 });
}

/// Compiled in the background, a new pipeline leaves draws out or has them shaded on the CPU, until it is there.
#[test]
fn draws_wait_for_nobody() {
    let settings = Settings { async_shader_compilation: true, ..Default::default() };
    let Some(mut bench) = Bench::with(settings) else { return };
    let vertices = [quad([0, 0, 8, 8], -0.5, RED), quad([8, 0, 16, 8], -0.5, GREEN)].concat();
    bench.put(TARGET, &vec![0; BYTES as usize]);
    bench.put_vertices(&vertices);
    let start = Instant::now();
    let mut last = (bench.gpu.draws_not_drawn(), false);
    while !last.1 {
        assert!(start.elapsed().as_secs() < 60, "its pipeline never came");
        let (accelerated, shaded) = bench.draw(false, true, 0);
        let not_drawn = bench.gpu.draws_not_drawn();
        let told = bench.gpu.take_left_out_draw();
        assert!(bench.gpu.take_left_out_draw().is_none());
        let picture = bench.read(TARGET, BYTES);
        let is_there = pixel(&picture, 12, 4) == GREEN_PIXEL;
        assert_eq!(is_there, not_drawn == last.0, "what is not drawn is counted");
        if accelerated == 1 && !is_there {
            assert!(matches!(told, Some(LeftOutDraw { why: 1 | 2, .. })));
        }
        assert_eq!(accelerated + shaded, 1);
        last = (not_drawn, accelerated == 1 && is_there);
        bench.put(TARGET, &vec![0; BYTES as usize]);
        bench.gpu.tick_frame(&bench.core.state.regs.screens);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // A small draw into a target that is not drawn anew has to show at once.
    bench.gpu.reset_heuristics();
    bench.put_vertices(&quad([0, 0, 8, 8], -0.5, RED));
    bench.regs().framebuffer.output_merger_mut().set_alphablend_enable(true);
    let blending = bench.regs().framebuffer.output_merger_mut().alpha_blending_mut();
    blending.set_factor_source_rgb(BlendFactor::ONE);
    blending.set_factor_source_a(BlendFactor::ONE);
    bench.draw(false, true, 0);
    let picture = bench.read(TARGET, BYTES);
    assert_eq!(pixel(&picture, 4, 4), RED_PIXEL);
    bench.finish();
}

/// Once the stand-in's pipeline is there, draws whose own is not are drawn with it, and look the same.
#[test]
fn the_stand_in_draws_what_waits_for_its_shader() {
    let settings =
        Settings { async_shader_compilation: true, stand_in_shaders: StandInShaders::On, ..Default::default() };
    let Some(mut bench) = Bench::with(settings) else { return };
    if bench.gpu.stand_in.is_none() {
        return eprintln!("not tested, this GPU does not put pipelines together from parts");
    }
    bench.put_vertices(&[quad([0, 0, 8, 8], -0.5, RED), quad([8, 0, 16, 8], -0.5, GREEN)].concat());
    let start = Instant::now();
    // Each a fragment shader of its own that leaves the colour as it is: replace, modulate, add, interpolate, multiply and
    // add, add and multiply, all of it with itself.
    let ways = (0..6u32.pow(5)).map(|number| {
        std::array::from_fn::<_, 5, _>(|stage| [0, 1, 2, 4, 8, 9][(number / 6u32.pow(stage as u32) % 6) as usize])
    });
    for combiners in ways {
        assert!(start.elapsed().as_secs() < 60, "the stand-in never drew");
        for (stage, combiner) in [0xC8, 0xD0, 0xD8, 0xF0, 0xF8].into_iter().zip(combiners) {
            let words = bench.regs().words_mut();
            words[stage] = 0x0FFF_0FFF;
            words[stage + 2] = combiner | combiner << 16;
        }
        bench.put(TARGET, &vec![0; BYTES as usize]);
        let not_drawn = bench.gpu.draws_not_drawn();
        bench.draw(false, true, 0);
        let picture = bench.read(TARGET, BYTES);
        if bench.gpu.draws_not_drawn() == not_drawn {
            assert_eq!([4, 12].map(|x| pixel(&picture, x, 4)), [RED_PIXEL, GREEN_PIXEL], "{combiners:?}");
        }
        if bench.gpu.waiting.stand_in_draws() > 20 {
            return bench.finish();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("the stand-in drew {} times", bench.gpu.waiting.stand_in_draws());
}

#[test]
fn tables_go_where_the_uniforms_say() {
    let Some(mut bench) = Bench::new() else { return };
    let mut random = Random(9);
    let luts = &mut bench.core.state.luts;
    for table in &mut luts.lighting {
        *table = std::array::from_fn(|_| random.below(1 << 24));
    }
    luts.lighting[4] = [0; 256];
    luts.lighting[9] = [0xFFF; 256];
    luts.fog.iter_mut().for_each(|entry| *entry = random.below(1 << 24));
    luts.proctex_color.iter_mut().for_each(|entry| *entry = random.below(u32::MAX));
    luts.proctex_noise.iter_mut().for_each(|entry| *entry = random.below(1 << 24));
    luts.dirty = !0 >> 2;
    let pica = &mut bench.core.state;
    let gpu = &mut bench.gpu;
    // More than the buffer holds, so that it begins again.
    for turn in 0..200u32 {
        pica.luts.dirty |= [0, 1 << 3, 1 << 24, 1 << 25, 1 << 28][turn as usize % 5];
        gpu.upload_light_tables(pica);
        gpu.upload_proctex_tables(pica);
        assert_eq!(pica.luts.dirty, 0);
        let fs = gpu.uniforms.fs;
        let floats = |buffer: &mut StreamBuffer, at: i32, texel: u32| {
            bytemuck::pod_read_unaligned::<[f32; 2]>(&buffer.data(at as u32 * texel, 8)[..8])
        };
        for index in [0, 3, 23] {
            let at = fs.lighting_lut_offset[index / 4][index % 4] + 7;
            let value = pica.luts.lighting[index][7] & 0xFFF;
            assert_eq!(floats(&mut gpu.light_buffer, at, 8)[0], value as f32 / 4095.0, "turn {turn}");
        }
        let fog = pica.luts.fog[100] >> 13 & 0x7FF;
        assert_eq!(floats(&mut gpu.light_buffer, fs.fog_lut_offset + 100, 8)[0], fog as f32 / 2047.0);
        let noise = pica.luts.proctex_noise[127] & 0xFFF;
        let at = fs.proctex_noise_lut_offset + 127;
        assert_eq!(floats(&mut gpu.table_buffer, at, 8)[0], noise as f32 / 4095.0);
        let [red, green, ..] = pica.luts.proctex_color[255].to_le_bytes();
        let want = [red, green].map(|value| f32::from(value) / 255.0);
        assert_eq!(floats(&mut gpu.table_buffer, fs.proctex_lut_offset + 255, 16), want);
    }
    assert_eq!((gpu.light_tables.zero, gpu.light_tables.one), (1 << 4, 1 << 9));
    bench.finish();
}

#[test]
fn uniforms_are_uploaded_when_they_changed() {
    let Some(mut bench) = Bench::new() else { return };
    let (gpu, pica) = (&mut bench.gpu, &mut bench.core.state);
    (gpu.uniforms.vs_dirty, gpu.uniforms.fs_dirty, pica.vs.uniforms_dirty) = (true, true, true);
    gpu.upload_uniforms(pica, false);
    let first = gpu.pipelines.bindings.offsets;
    assert!(pica.vs.uniforms_dirty && !gpu.uniforms.vs_dirty && !gpu.uniforms.fs_dirty);
    assert!(first[2] > first[1]);
    gpu.upload_uniforms(pica, false);
    assert_eq!(gpu.pipelines.bindings.offsets, first, "nothing changed");
    gpu.upload_uniforms(pica, true);
    let second = gpu.pipelines.bindings.offsets;
    assert!(!pica.vs.uniforms_dirty && second[0] > first[2] && second[1..] == first[1..]);
    // Where the buffer begins again everything is written again.
    let mut last = second;
    loop {
        gpu.uniforms.fs_dirty = true;
        gpu.uniforms.fs.fog_lut_offset = last[2] as i32;
        gpu.upload_uniforms(pica, false);
        let offsets = gpu.pipelines.bindings.offsets;
        if offsets[2] < last[2] {
            assert!(offsets[1] < offsets[2] && offsets[0] > offsets[2]);
            break;
        }
        assert_eq!(offsets[..2], second[..2]);
        let written = gpu.uniform_buffer.data(offsets[2], size_of::<FsUniforms>() as u32);
        assert_eq!(bytemuck::pod_read_unaligned::<FsUniforms>(written).fog_lut_offset, last[2] as i32);
        last = offsets;
    }
    bench.finish();
}

#[test]
fn depth_resets_are_wanted_until_the_stencil_is_tested() {
    let Some(mut bench) = Bench::new() else { return };
    assert!(bench.gpu.wants_depth_resets(false));
    bench.put_vertices(&quad([0, 0, 8, 8], -0.5, RED));
    let stencil = bench.regs().framebuffer.output_merger_mut().stencil_test_mut();
    stencil.set_enable(true);
    stencil.set_func(CompareFunc::ALWAYS);
    bench.draw(false, true, 0);
    assert!(!bench.gpu.wants_depth_resets(false) && bench.gpu.wants_depth_resets(true));
    bench.gpu.frame += 601;
    assert!(bench.gpu.wants_depth_resets(false));
    bench.finish();
}
