// SPDX-License-Identifier: GPL-3.0-or-later
//! A command list as a game writes it, with fills, a transfer and a texture copy around it, handed to two consoles: one draws
//! with the software renderer, the other on the GPU of this computer. The game then reads the same pictures.

use super::*;
use cal3ds_api::VAddr;
use cal3ds_api::gpu::{FillUnit, GpuPort, GpuWait, GxCommand, RasterizerHooks, Screenshot};
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::regions::{FCRAM_PADDR, LINEAR_HEAP_VADDR, VRAM_PADDR, VRAM_VADDR};
use cal3ds_mem::memory::{AddressSpace, PageTable};
use cal3ds_pica::regs::{id, shader_id};
use cal3ds_video::frame_output::software_renderer;
use cal3ds_video::gpu::{Decoder, Gpu};
use cal3ds_video::renderer::{FrameSource, Renderer};

const DRAWS: u32 = 60;
/// A target, a depth buffer and a texture of its own for each draw, one behind the other.
const PICTURES: u32 = 0x10_0000;
const MAPPED: u32 = 0x40_0000;
/// In the linear heap: vertices of each draw, and the list.
const PER_DRAW: u32 = 0x1000;
const LISTS: u32 = 0x20_0000;

/// Shows nothing.
struct Canvas(VulkanRasterizer);
impl Renderer for Canvas {
    fn rasterizer(&mut self) -> &mut dyn Rasterizer {
        &mut self.0
    }
    fn present(&mut self, _: &GuestMemory, _: &PicaState, _: &FrameSource) {}
    fn set_window(&mut self, _: Display, _: Option<NativeWindow>) {}
    fn resize(&mut self, _: Display, _: u32, _: u32, _: bool) {}
    fn screenshot(&mut self, _: u32, _: u32, _: Box<dyn FnOnce(Screenshot) + Send>) {}
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        self.0.apply_settings(settings);
    }
}

/// The memory of a game, and what draws into it.
struct Console {
    space: AddressSpace,
    gpu: Arc<Gpu>,
    now: i64,
}
impl Console {
    fn new(
        decoder: Decoder,
        renderer: impl FnOnce(&Arc<GuestMemory>, &Arc<FrameLiveness>, &Arc<Settings>) -> Box<dyn Renderer>,
    ) -> Self {
        let memory = GuestMemory::new(false).unwrap();
        let (liveness, settings) = (Arc::default(), quick());
        let renderer = renderer(&memory, &liveness, &settings);
        let gpu = Gpu::with_decoder(memory.clone(), renderer, settings, Arc::default(), 0, decoder, liveness);
        memory.bind_rasterizer(gpu.hooks());
        let table = PageTable::new();
        memory.register_table(&table);
        let space = memory.space(&table);
        space.map(VAddr(LINEAR_HEAP_VADDR), MAPPED, PAddr(FCRAM_PADDR));
        space.map(VAddr(VRAM_VADDR), MAPPED, PAddr(VRAM_PADDR));
        Self { space, gpu, now: 0 }
    }
    fn submit(&mut self, command: &GxCommand) {
        self.now += 1000;
        self.gpu.submit(self.now, command).unwrap();
    }
    /// As the game reads it, with nothing said to the GPU.
    fn read(&self, addr: VAddr, len: u32) -> Vec<u8> {
        let mut bytes = vec![0; len as usize];
        self.space.read_block(addr, &mut bytes);
        bytes
    }
}
fn quick() -> Arc<Settings> {
    let off = StandInShaders::Off;
    Arc::new(Settings {
        async_shader_compilation: false,
        use_disk_shader_cache: false,
        stand_in_shaders: off,
        ..Default::default()
    })
}

fn picture(draw: u32, which: u32) -> u32 {
    PICTURES + (draw * 3 + which) * BYTES
}
fn vram(offset: u32) -> VAddr {
    VAddr(VRAM_VADDR + offset)
}
fn heap(offset: u32) -> VAddr {
    VAddr(LINEAR_HEAP_VADDR + offset)
}

/// What the game writes, by address, and what it hands over.
#[derive(Default)]
struct Recording {
    writes: Vec<(VAddr, Vec<u8>)>,
    commands: Vec<GxCommand>,
    /// How far each draw may be off, in a channel of the colour.
    most: Vec<u8>,
}

/// All registers, then the draw. The shader is the one of [`set_up`].
fn write_draw(list: &mut Vec<u32>, regs: &RegsInternal) {
    let mut one = |id: u32, value: u32| list.extend([value, id | 0xF << 16]);
    // Not the triggers, the attributes without an array and the data ports.
    let ports = [0x0B0..0x0B8, 0x0E8..0x0F0, 0x1C8..0x1D0, 0x22E..0x240];
    for id in (base::RASTERIZER..base::GS).filter(|id| !ports.iter().any(|ports| ports.contains(id))) {
        one(id, regs.words()[id as usize]);
    }
    let vs = |id| base::VS + id;
    one(vs(shader_id::PROGRAM), 0);
    for n in 0..3 {
        one(vs(shader_id::PROGRAM_WORD), 0x13 << 26 | n << 21 | n << 12);
    }
    one(vs(shader_id::PROGRAM_WORD), 0x22 << 26);
    one(vs(shader_id::SWIZZLE_PATTERNS), 0);
    one(vs(shader_id::SWIZZLE_WORD), 0x1B << 5 | 0xF);
    for id in [shader_id::OUTPUT_MASK, 0x09, 0x0A, 0x0B] {
        one(vs(id), regs.words()[vs(id) as usize]);
    }
    one(id::TRIGGER_DRAW, 1);
    // What was drawn is to be seen by the draws behind it.
    one(0x111, 1);
    one(0x110, 1);
}

fn record(bench: &mut Bench) -> Recording {
    let mut random = Random(17);
    let mut recording = Recording::default();
    let mut list = Vec::new();
    for draw in 0..DRAWS {
        at_random(bench, &mut random);
        let count = bench.regs().pipeline.num_vertices();
        let vertices = draw * PER_DRAW;
        recording.writes.push((heap(vertices), bench.bytes(VERTICES, count * 16)));
        recording.writes.push((heap(vertices + 0x400), bench.bytes(VERTICES.offset(COLOURS), count * 28)));
        for which in 0..3 {
            recording.writes.push((vram(picture(draw, which)), random.bytes(BYTES)));
        }
        let regs = bench.regs();
        let arrays = regs.pipeline.vertex_attributes_mut();
        arrays.set_base_address((FCRAM_PADDR + vertices) / 16);
        arrays.attribute_loaders_mut()[1].set_data_offset(0x400);
        let target = regs.framebuffer.framebuffer_mut();
        target.set_color_buffer_address((VRAM_PADDR + picture(draw, 0)) / 8);
        target.set_depth_buffer_address((VRAM_PADDR + picture(draw, 1)) / 8);
        regs.texturing.texture0_mut().set_address((VRAM_PADDR + picture(draw, 2)) / 8);
        recording.most.push((2 * count / 6) as u8);
        write_draw(&mut list, regs);
    }
    list.extend([0x1234_5678, id::IRQ_REQUEST | 0xF << 16]);
    if !list.len().is_multiple_of(4) {
        list.extend([0, id::IRQ_REQUEST - 1 | 0xF << 16]);
    }
    let fill =
        |start: u32, len: u32, value| FillUnit { start: vram(start), end: vram(start + len), value, control: 0x201 };
    // The first two draws begin on a cleared target.
    recording
        .commands
        .push(GxCommand::Fill([fill(picture(0, 0), BYTES, 0x4080_C0FF), fill(picture(1, 0), BYTES, 0x1020_3040)]));
    let len = list.len() as u32 * 4;
    recording.writes.push((heap(LISTS), bytemuck::cast_slice(&list).to_vec()));
    recording.commands.push(GxCommand::CommandList { addr: heap(LISTS), len, flags: 0, flush: false });
    // The picture of the third for the screen, in RGB8, and the fourth where the texture of the last was.
    let size = HEIGHT << 16 | WIDTH;
    let (src, dst) = (vram(picture(2, 0)), heap(LISTS + 0x10_0000));
    recording.commands.push(GxCommand::DisplayTransfer { src, dst, src_dim: size, dst_dim: size, flags: 1 << 12 });
    let (src, dst) = (vram(picture(3, 0)), vram(picture(DRAWS, 0)));
    recording.commands.push(GxCommand::TextureCopy { src, dst, len: BYTES, src_gap: 0, dst_gap: 0, flags: 8 });
    recording
}

#[test]
fn both_renderers_draw_the_same_list() {
    let Some(mut bench) = Bench::new() else { return };
    let recording = record(&mut bench);
    for decoder in [Decoder::Off, Decoder::On, Decoder::Early] {
        let dirs = bench._folder.0.clone();
        let consoles = [
            Console::new(decoder, |memory, _, settings| software_renderer(memory.clone(), settings)),
            Console::new(decoder, |memory, liveness, settings| {
                let runtime = TextureRuntime::new(Gfx::new(kept_device().unwrap()), settings, 2);
                let dirs = Arc::new(UserDirs::new(dirs));
                Box::new(Canvas(VulkanRasterizer::new(runtime, memory.clone(), liveness.clone(), dirs, settings, 1)))
            }),
        ];
        let [software, vulkan] = consoles.map(|mut console| {
            recording.writes.iter().for_each(|(addr, bytes)| console.space.write_block(*addr, bytes));
            recording.commands.iter().for_each(|command| console.submit(command));
            console.gpu.wait_idle(GpuWait::Other);
            console
        });
        let both = |addr, len| [&vulkan, &software].map(|console| console.read(addr, len));
        let near = |what: &str, addr, len, most: u8| {
            let [got, want] = both(addr, len);
            for (at, (got, want)) in got.iter().zip(&want).enumerate() {
                assert!(got.abs_diff(*want) <= most, "{decoder:?}, {what}, byte {at}: {got} for {want}");
            }
        };
        let mut drawn = 0;
        for draw in 0..DRAWS {
            let most = recording.most[draw as usize];
            near(&format!("draw {draw}"), vram(picture(draw, 0)), BYTES, most);
            let begun = recording.writes.iter().find(|(addr, _)| *addr == vram(picture(draw, 0))).unwrap();
            drawn += u32::from(vulkan.read(begun.0, BYTES) != begun.1);
            let [got, want] = both(vram(picture(draw, 1)), BYTES);
            for (got, want) in got.as_chunks::<4>().0.iter().zip(want.as_chunks::<4>().0) {
                let [got, want] = [*got, *want].map(u32::from_le_bytes);
                assert_eq!(got >> 24, want >> 24, "{decoder:?}, draw {draw}: stencil {got:X} {want:X}");
                let apart = (got & 0xFF_FFFF).abs_diff(want & 0xFF_FFFF);
                assert!(apart <= 2, "{decoder:?}, draw {draw}: depth {got:X} {want:X}");
            }
        }
        assert!(drawn > DRAWS / 2, "{drawn} draws changed something");
        near("the transfer", heap(LISTS + 0x10_0000), WIDTH * HEIGHT * 3, recording.most[2]);
        near("the copy", vram(picture(DRAWS, 0)), BYTES, recording.most[3]);
    }
    bench.finish();
}
