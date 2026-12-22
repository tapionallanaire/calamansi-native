// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-gpu`: commands of a game on the software renderer, decoded in each of the three ways.

use super::*;
use crate::renderer::FrameSource;
use cal3ds_api::gpu::FillUnit;
use cal3ds_api::regions::{FCRAM_PADDR, LINEAR_HEAP_VADDR, PAGE_SIZE, VRAM_PADDR, VRAM_VADDR};
use cal3ds_common::logging::checked::{Role, set_role};
use cal3ds_mem::memory::{AddressSpace, PageTable};
use cal3ds_pica::regs::{BlendFactor, FramebufferConfig, LogicOp, RegsInternal, Semantic, base, id, shader_id};
use cal3ds_pica::regs::{DisplayTransferConfig, MemoryFillConfig};
use cal3ds_pica::{DrawHints, OutputVertex, PicaState, Rasterizer};
use commands::INVALID_GPU_BUFFER;

const WAYS: [Decoder; 3] = [Decoder::Off, Decoder::On, Decoder::Early];
/// Of the linear heap and of VRAM, for the game.
const MAPPED: u32 = 0x20_0000;
const FRAME: i64 = FRAME_TICKS as i64;

fn ram(offset: u32) -> VAddr {
    VAddr(LINEAR_HEAP_VADDR + offset)
}
fn vram(offset: u32) -> VAddr {
    VAddr(VRAM_VADDR + offset)
}

struct Bench {
    memory: Arc<GuestMemory>,
    /// The game's.
    space: AddressSpace,
    gpu: Arc<Gpu>,
    now: i64,
}
impl Bench {
    fn new(decoder: Decoder) -> Self {
        set_role(Role::Emulation);
        let memory = GuestMemory::new(false).unwrap();
        let settings = Arc::<Settings>::default();
        let renderer = software_renderer(memory.clone(), &settings);
        let gpu =
            Gpu::with_decoder(memory.clone(), renderer, settings, Default::default(), 0, decoder, Default::default());
        memory.bind_rasterizer(gpu.hooks());
        let table = PageTable::new();
        memory.register_table(&table);
        let space = memory.space(&table);
        space.map(ram(0), MAPPED, PAddr(FCRAM_PADDR));
        space.map(vram(0), MAPPED, PAddr(VRAM_PADDR));
        Self { memory, space, gpu, now: 0 }
    }
    fn submit(&mut self, command: GxCommand) -> KResult {
        self.now += 1000;
        self.gpu.submit(self.now, &command)
    }
    fn vblank(&mut self) {
        self.now = (self.now / FRAME + 1) * FRAME;
        self.gpu.vblank(self.now);
        self.gpu.end_frame();
    }
    fn taken(&self) -> Vec<RaisedInterrupt> {
        let mut out = Vec::new();
        self.gpu.take_interrupts(&mut out);
        out
    }
    fn told(&self) -> Vec<GspInterrupt> {
        self.taken().into_iter().map(|raised| raised.id).collect()
    }
    /// As a game does: there is one interrupt for each command. It may be held for the VBlank.
    fn wait_until_told(&self) -> Vec<GspInterrupt> {
        let told = self.told();
        if told.is_empty() { self.raised() } else { told }
    }
    /// All there will be of what was handed over.
    fn raised(&self) -> Vec<GspInterrupt> {
        self.gpu.wait_idle(GpuWait::Other);
        self.told()
    }
    /// What the console's memory has, for who does not go through the page table.
    fn bytes(&self, addr: VAddr, len: u32) -> Vec<u8> {
        self.gpu.wait_idle(GpuWait::Other);
        let addr = ranges::translate(&self.memory, addr, len).unwrap();
        let mut out = vec![0; len as usize];
        self.memory.phys(addr, len).unwrap().copy_to(0, &mut out);
        out
    }
    fn swap(&self, screen: u32, left: VAddr) {
        let info = FramebufferInfo { left, stride: 720, format: 1, ..Default::default() };
        self.gpu.set_buffer_swap(screen, &info);
    }
}

fn unit(start: VAddr, len: u32, value: u32) -> FillUnit {
    FillUnit { start, end: VAddr(start.0 + len), value, control: 0x201 }
}
fn fill(start: VAddr, len: u32, value: u32) -> GxCommand {
    GxCommand::Fill([unit(start, len, value), FillUnit::default()])
}
fn copy(src: VAddr, dst: VAddr, len: u32) -> GxCommand {
    GxCommand::TextureCopy { src, dst, len, src_gap: 0, dst_gap: 0, flags: 8 }
}
/// RGBA8 to RGB8.
fn transfer(src: VAddr, dst: VAddr, width: u32, height: u32) -> GxCommand {
    let size = height << 16 | width;
    GxCommand::DisplayTransfer { src, dst, src_dim: size, dst_dim: size, flags: 1 << 12 }
}

fn one(id: u32, value: u32) -> [u32; 2] {
    [value, id | 0xF << 16]
}
fn float24(value: f32) -> u32 {
    let bits = value.to_bits();
    if value == 0.0 { 0 } else { bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF }
}
/// Draws one triangle with position and colour from `vertices` over all of a target of 64x64 in RGBA8.
fn drawing(target: PAddr, vertices: PAddr) -> Vec<u32> {
    let mut regs = <RegsInternal as cal3ds_api::Zeroable>::zeroed();
    let rasterizer = &mut regs.rasterizer;
    rasterizer.set_viewport_size_x(float24(32.0));
    rasterizer.set_viewport_size_y(float24(32.0));
    rasterizer.set_vs_output_total(2);
    let [position, colour, ..] = rasterizer.vs_output_attributes_mut();
    position.set_raw(0x0302_0100);
    colour.set_raw(0x0B0A_0908);
    assert_eq!(colour.map_w(), Semantic::COLOR_A);
    regs.lighting.set_disable(true);
    let framebuffer = &mut regs.framebuffer;
    framebuffer.output_merger_mut().set_depth_color_mask(0xF00);
    framebuffer.output_merger_mut().set_alphablend_enable(true);
    let blending = framebuffer.output_merger_mut().alpha_blending_mut();
    blending.set_factor_source_rgb(BlendFactor::ONE);
    blending.set_factor_source_a(BlendFactor::ONE);
    framebuffer.output_merger_mut().set_logic_op(LogicOp::COPY);
    let buffer = framebuffer.framebuffer_mut();
    buffer.set_allow_color_write(0xF);
    buffer.set_color_buffer_address(target.0 / 8);
    buffer.set_width(64);
    buffer.set_height_minus_1(63);
    let arrays = regs.pipeline.vertex_attributes_mut();
    arrays.set_base_address(vertices.0 / 16);
    arrays.set_max_attribute_index(1);
    for attribute in 0..2 {
        arrays.set_format(attribute, cal3ds_pica::regs::VertexAttributeFormat::FLOAT, 4);
    }
    let loader = &mut arrays.attribute_loaders_mut()[0];
    loader.0[1] = 0x10;
    loader.set_byte_count(32);
    loader.set_component_count(2);
    regs.pipeline.set_max_input_attrib_index(1);
    regs.pipeline.set_vs_outmap_total_minus_1_a(1);
    regs.pipeline.set_vs_outmap_total_minus_1_b(1);

    let triggers = [id::TRIGGER_DRAW, id::TRIGGER_DRAW_INDEXED];
    let mut list: Vec<u32> = (0x40..base::PIPELINE + 0x60)
        .filter(|id| !triggers.contains(id) && !(0x232..0x240).contains(id))
        .flat_map(|id| one(id, regs.words()[id as usize]))
        .collect();
    let vs = |id| base::VS + id;
    list.extend(one(vs(shader_id::PROGRAM), 0));
    // mov o0, v0; mov o1, v1; end
    for word in [0x13 << 26, 0x13 << 26 | 1 << 21 | 1 << 12, 0x22 << 26] {
        list.extend(one(vs(shader_id::PROGRAM_WORD), word));
    }
    list.extend(one(vs(shader_id::SWIZZLE_PATTERNS), 0));
    list.extend(one(vs(shader_id::SWIZZLE_WORD), 0x1B << 5 | 0xF));
    list.extend(one(vs(shader_id::OUTPUT_MASK), 3));
    list.extend(one(vs(0x09), 0xA000_0001));
    list.extend(one(vs(0x0A), 0));
    list.extend(one(vs(0x0B), 0x7654_3210));
    list.extend([one(0x228, 3), one(0x22A, 0), one(id::TRIGGER_DRAW, 1)].concat());
    list
}
fn triangle(colour: [f32; 4]) -> Vec<f32> {
    [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
        .iter()
        .flat_map(|&[x, y]| [&[x, y, -0.5, 1.0][..], &colour].concat())
        .collect()
}
fn with_end(mut list: Vec<u32>) -> Vec<u32> {
    list.extend(one(id::IRQ_REQUEST, 0x1234_5678));
    list
}
fn list_command(addr: VAddr, words: usize) -> GxCommand {
    GxCommand::CommandList { addr, len: words as u32 * 4, flags: 0, flush: false }
}
fn put(bench: &Bench, addr: VAddr, words: &[u32]) {
    bench.space.write_block(addr, bytemuck::cast_slice(words));
}

#[test]
fn a_fill_of_both_halves_is_told_once() {
    for way in WAYS {
        let mut bench = Bench::new(way);
        bench.submit(GxCommand::Fill([unit(vram(0), 0x100, 0x1122_3344), unit(ram(0x1000), 0x40, 7)])).unwrap();
        assert_eq!(bench.raised(), [GspInterrupt::Psc0], "{way:?}");
        assert_eq!(bench.bytes(vram(0xFC), 8), [0x44, 0x33, 0x22, 0x11, 0, 0, 0, 0]);
        assert_eq!(bench.bytes(ram(0x103C), 8), [7, 0, 0, 0, 0, 0, 0, 0]);
        bench.submit(fill(vram(0), 0x10, 1)).unwrap();
        assert_eq!(bench.raised(), [GspInterrupt::Psc0]);
        bench.submit(GxCommand::Fill([FillUnit::default(), unit(vram(0), 0x10, 1)])).unwrap();
        assert_eq!(bench.raised(), [GspInterrupt::Psc1]);
        bench.submit(GxCommand::Fill([FillUnit::default(); 2])).unwrap();
        assert_eq!(bench.raised(), []);
        // Finished, and no longer triggered.
        assert_eq!(bench.gpu.read_reg(VAddr(0x1EF0_002C)) & 3, 2);
    }
}

#[test]
fn a_fill_of_no_memory_is_refused() {
    assert_eq!(INVALID_GPU_BUFFER.0, 0xE0E0_2BF5);
    for way in WAYS {
        let mut bench = Bench::new(way);
        let bad = [
            unit(VAddr(0x0800_0000), 0x100, 1),
            FillUnit { end: vram(0), ..unit(vram(0x10), 0, 1) },
            FillUnit { end: vram(0x10), ..unit(vram(0x10), 0, 1) },
        ];
        for bad in bad {
            assert_eq!(bench.submit(GxCommand::Fill([bad, FillUnit::default()])), Err(INVALID_GPU_BUFFER));
            assert_eq!(bench.raised(), []);
        }
        // What comes before the fault is done, and nothing is told: both were asked for.
        assert_eq!(bench.submit(GxCommand::Fill([unit(vram(0), 0x10, 5), bad[0]])), Err(INVALID_GPU_BUFFER));
        assert_eq!((bench.raised(), bench.bytes(vram(0), 4)), (vec![], vec![5, 0, 0, 0]), "{way:?}");
    }
}

#[test]
fn a_swap_goes_into_the_registers() {
    let bench = Bench::new(Decoder::Off);
    let screens = || bench.gpu.with_core(|core| core.pica.state.regs.screens);
    let format = |screens: [FramebufferConfig; 2]| screens[0].format();
    bench.gpu.with_core(|core| core.pica.state.regs.screens[0].set_format(0xABCD_1234));
    let info = FramebufferInfo {
        active: 1,
        left: vram(0x1000),
        right: vram(0x9000),
        stride: 720,
        format: 0x5_0021,
        shown: 0x101,
        unknown: 0,
    };
    bench.gpu.set_buffer_swap(0, &info);
    let top = screens()[0];
    assert_eq!((top.address_left2(), top.address_right2()), (PAddr(0x1800_1000), PAddr(0x1800_9000)));
    assert_eq!((top.stride(), format(screens()), top.active_fb()), (720, 0xABCD_0021, 1));
    // Not stereoscopic: the left one is for both.
    bench.gpu.set_buffer_swap(0, &FramebufferInfo { active: 0, format: 0x41, ..info });
    assert_eq!((screens()[0].address_left1(), screens()[0].address_right1()), (PAddr(0x1800_1000), PAddr(0x1800_1000)));
    // The bottom screen has no right buffer.
    let before = screens()[1].address_right1();
    bench.gpu.set_buffer_swap(1, &FramebufferInfo { active: 0, ..info });
    assert_eq!((screens()[1].address_left1(), screens()[1].address_right1()), (PAddr(0x1800_1000), before));
    // Outside of the memory the GPU sees: ignored.
    let before = screens()[0];
    bench.gpu.set_buffer_swap(0, &FramebufferInfo { left: VAddr(0x0800_0000), stride: 1, ..info });
    assert_eq!(screens()[0].0, before.0);

    bench.gpu.set_color_fill(0x01AB_CDEF);
    assert_eq!([0x1ED0_2204, 0x1ED0_2A04].map(|addr| bench.gpu.read_reg(VAddr(addr))), [0x01AB_CDEF; 2]);
}

#[test]
fn writes_to_triggers_start_work() {
    for way in WAYS {
        let bench = Bench::new(way);
        let write = |offset: u32, value| bench.gpu.write_reg(VAddr(0x1EF0_0000 + offset), value);
        for (offset, value) in [(0x20, 0x1800_0000 / 8), (0x24, 0x1800_0010 / 8), (0x28, 0x99), (0x2C, 0x201)] {
            write(offset, value);
        }
        assert_eq!((bench.raised(), bench.bytes(vram(12), 5)), (vec![GspInterrupt::Psc1], vec![0x99, 0, 0, 0, 0]));
        for (offset, value) in [(0xC00, 0x1800_0000 / 8), (0xC04, 0x1800_0100 / 8), (0xC10, 8), (0xC20, 16), (0xC18, 1)]
        {
            write(offset, value);
        }
        assert_eq!((bench.raised(), bench.bytes(vram(0x10C), 1)), (vec![GspInterrupt::Ppf], vec![0x99]));
        assert_eq!(bench.gpu.read_reg(VAddr(0x1EF0_0C18)), 0);
        // Without the trigger bit, and where nothing is.
        write(0x1C, 0x200);
        for addr in [0x1EF0_2000, 0x1ED0_3000, 0x1EF0_0001] {
            bench.gpu.write_reg(VAddr(addr), 1);
            assert_eq!(bench.gpu.read_reg(VAddr(addr)), 0);
        }
        assert_eq!(bench.raised(), []);
        // A list of the second channel.
        put(&bench, ram(0), &with_end(one(0x101, 5).to_vec()));
        for (offset, value) in [(0x18E4, 16 / 8), (0x18EC, FCRAM_PADDR / 8), (0x18F4, 1)] {
            write(offset, value);
        }
        assert_eq!(bench.raised(), [GspInterrupt::P3d], "{way:?}");
        assert_eq!(bench.gpu.read_reg(VAddr(0x1EF0_1404)), 5);
    }
}

#[test]
fn a_list_outside_of_memory_only_ends() {
    for way in WAYS {
        let mut bench = Bench::new(way);
        bench.submit(list_command(VAddr(0x0800_0000), 4)).unwrap();
        assert_eq!(bench.raised(), [GspInterrupt::P3d], "{way:?}");
    }
}

#[test]
fn a_list_draws_with_what_the_game_had_there() {
    for way in WAYS {
        let mut bench = Bench::new(way);
        let (list_at, vertices, target) = (ram(0x1_0000), ram(0x2_0000), vram(0x1_0000));
        let physical = |addr: VAddr| ranges::translate(&bench.memory, addr, 0).unwrap();
        let list = with_end(drawing(physical(target), physical(vertices)));
        for round in 0..20 {
            let red = round % 2 == 0;
            let colour = if red { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] };
            put(&bench, list_at, &list);
            bench.space.write_block(vertices, bytemuck::cast_slice(&triangle(colour)));
            bench.submit(list_command(list_at, list.len())).unwrap();
            // It waits to be told, and goes on in the same buffers.
            let told = bench.wait_until_told();
            if way == Decoder::Early {
                bench.space.zero_block(list_at, list.len() as u32 * 4);
                bench.space.write_block(vertices, bytemuck::cast_slice(&triangle([0.0, 1.0, 0.0, 1.0])));
            }
            let mut pixels = vec![0; 64 * 64 * 4];
            // Also the game's reads wait for it, once they are known to be of what the GPU writes.
            bench.gpu.wait_idle(GpuWait::Other);
            bench.space.read_block(target, &mut pixels);
            let expected: [u8; 4] = if red { [255, 0, 0, 255] } else { [255, 255, 0, 0] };
            assert!(pixels.chunks(4).all(|pixel| pixel == expected), "{way:?} {round}: {:?}", &pixels[..4]);
            assert_eq!((told, bench.raised()), (vec![GspInterrupt::P3d], vec![]), "{way:?} {round}");
        }
    }
}

struct Random(u32);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}
/// A game that uses the same few buffers for everything and goes on the moment it is told that a command is done. All it reads
/// and all that is there in the end is returned.
///
/// No buffer is written by the game, written by the GPU and read by the GPU. A page that the game keeps writing is copied
/// at hand-over, as in the C++, and if a command before that is still to write there, the copy is without it. And all that
/// the GPU reads is read once before: see `what_the_game_writes_after_a_command_stays`.
fn a_random_game(way: Decoder, seed: u32) -> (Vec<u8>, [usize; 7]) {
    const BUFFER: u32 = 0x2000;
    let mut random = Random(seed);
    let mut bench = Bench::new(way);
    let mut read = Vec::new();
    let mut told = [0; 7];
    let mut count = |ids: Vec<GspInterrupt>| ids.into_iter().for_each(|id| told[id as usize] += 1);
    let place = |random: &mut Random, buffers: [u32; 4]| {
        let offset = buffers[random.below(4) as usize] * BUFFER + random.below(4) * 0x400;
        if random.below(2) == 0 { ram(offset) } else { vram(offset) }
    };
    for buffer in [0, 2, 3, 4].map(|buffer| buffer * BUFFER) {
        for from in [ram(buffer), vram(buffer)] {
            bench.submit(copy(from, vram(3 * BUFFER), BUFFER + 0x1000)).unwrap();
            count(bench.wait_until_told());
        }
    }
    for step in 0..1500 {
        // 0 to 2 are for the game to write and the GPU to read, 3 to 5 for the GPU, and both write to 6 and 7.
        let (from, to) = (place(&mut random, [0, 2, 3, 4]), place(&mut random, [3, 5, 6, 7]));
        let (game_from, game_to) = (place(&mut random, [1, 4, 6, 7]), place(&mut random, [0, 1, 6, 7]));
        let len = (1 + random.below(0x40)) * 0x10;
        let mut submitted = true;
        match random.below(12) {
            // Onto itself: what it reads of its own output depends on how much is read at once, and on whether it reads
            // a copy made at hand-over.
            2..=4 if from.0.abs_diff(to.0) < BUFFER => submitted = false,
            0 | 1 => bench.submit(fill(to, len, random.next())).unwrap(),
            2 | 3 => bench.submit(copy(from, to, len)).unwrap(),
            4 => bench.submit(transfer(from, to, 64, 8 + random.below(3) * 8)).unwrap(),
            5 => {
                // Leaves its number in a register, by way of a list it jumps to.
                let (outer, inner) = (ram(0x2_0000), ram(0x2_2000 + random.below(3) * 0x1000));
                let inner_list = with_end(one(0x101, step).to_vec());
                put(&bench, inner, &inner_list);
                let at = ranges::translate(&bench.memory, inner, 0).unwrap();
                let jump = [one(0x238, inner_list.len() as u32 / 2), one(0x23A, at.0 / 8), one(0x23C, 1)].concat();
                put(&bench, outer, &jump);
                bench.submit(list_command(outer, jump.len())).unwrap();
            }
            6..=8 => {
                let data: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
                bench.space.write_block(game_to, &data);
                submitted = false;
            }
            9 => {
                bench.space.write(game_to, random.next());
                submitted = false;
            }
            10 => {
                submitted = false;
                let mut out = vec![0; len as usize];
                bench.space.read_block(game_from, &mut out);
                read.extend(out);
            }
            _ if random.below(4) == 0 => {
                submitted = false;
                bench.vblank();
                count(bench.told());
                bench.swap(random.below(2), to);
            }
            _ => {
                submitted = false;
                read.extend(bench.gpu.read_reg(VAddr(0x1EF0_1404)).to_le_bytes());
            }
        }
        if submitted {
            count(bench.wait_until_told());
        }
    }
    bench.vblank();
    count(bench.raised());
    read.extend(bench.bytes(ram(0), 0x3_0000));
    read.extend(bench.bytes(vram(0), 0x2_0000));
    (read, told)
}
#[test]
fn a_game_sees_the_same_however_it_is_decoded() {
    for seed in 1..=8 {
        let [off, on, early] = WAYS.map(|way| a_random_game(way, seed));
        assert!(off.1[0] > 100 && off.1[4] > 100 && off.1[5] > 50, "{:?}", off.1);
        for (way, other) in [("on", on), ("early", early)] {
            assert_eq!(off.1, other.1, "{way}, seed {seed}");
            let differs = off.0.iter().zip(&other.0).position(|(a, b)| a != b);
            assert_eq!((off.0.len(), None), (other.0.len(), differs), "{way}, seed {seed}");
        }
    }
}

#[test]
fn the_game_is_told_at_hand_over_what_was_learnt() {
    let mut bench = Bench::new(Decoder::Early);
    // Nothing is known of a fill yet: the decoder tells.
    bench.submit(fill(vram(0), 0x1_0000, 1)).unwrap();
    assert_eq!(bench.raised(), [GspInterrupt::Psc0]);
    let core = bench.gpu.front.core.lock();
    bench.now += 1000;
    bench.gpu.submit(bench.now, &fill(vram(0), 0x10, 2)).unwrap();
    assert!(bench.gpu.has_pending());
    let told = bench.taken();
    assert_eq!(told, [RaisedInterrupt { id: GspInterrupt::Psc0, submitted: 2000, delay_ns: 11574 }]);
    // Nor does it wait for a swap, which comes behind the fill.
    bench.swap(0, vram(0x1000));
    assert_ne!(core.pica.state.regs.screens[0].address_left1(), PAddr(VRAM_PADDR + 0x1000));
    drop(core);
    assert_eq!(bench.raised(), [], "it is not told twice");
    assert_eq!(bench.gpu.read_reg(VAddr(0x1EF0_0468)), VRAM_PADDR + 0x1000);
}

#[test]
fn what_the_game_writes_after_a_command_stays() {
    let mut bench = Bench::new(Decoder::Early);
    for (from, to) in [(ram(0x3000), ram(0x5000)), (vram(0x3000), vram(0x5000))] {
        // The guard, as that of the C++, takes a write to a page for one beside what is read there until the decoder has
        // read there once.
        bench.submit(copy(from, vram(0), 0x10)).unwrap();
        bench.wait_until_told();
        put(&bench, from, &[1, 2, 3, 4]);
        let (busy, is_busy) = mpsc::channel();
        let gpu = bench.gpu.clone();
        let other = std::thread::spawn(move || {
            let _core = gpu.front.core.lock();
            busy.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        is_busy.recv().unwrap();
        // The GPU has not written there before.
        bench.submit(copy(from, to, 0x10)).unwrap();
        assert_eq!(bench.told(), [GspInterrupt::Ppf]);
        put(&bench, from, &[8; 4]);
        bench.space.write(to, 9u32);
        other.join().unwrap();
        assert_eq!([from, to].map(|at| [0, 4].map(|n| bench.bytes(VAddr(at.0 + n), 1)[0])), [[8, 8], [9, 2]]);
    }
}

/// The command alone says that a transfer reads there: only a list has before, and a page is held for the kind of work
/// that is known to read it.
#[test]
fn what_a_transfer_reads_is_held_from_its_hand_over_on() {
    let mut bench = Bench::new(Decoder::Early);
    let (list_at, vertices, to) = (ram(0x1_0000), ram(0x2_0000), vram(0x8000));
    bench.submit(copy(vram(0), to, 0x10)).unwrap();
    assert_eq!(bench.raised(), [GspInterrupt::Ppf]);
    let physical = |addr: VAddr| ranges::translate(&bench.memory, addr, 0).unwrap();
    let list = with_end(drawing(physical(vram(0x1_0000)), physical(vertices)));
    put(&bench, list_at, &list);
    bench.space.write_block(vertices, bytemuck::cast_slice(&triangle([1.0; 4])));
    bench.submit(list_command(list_at, list.len())).unwrap();
    assert_eq!(bench.raised(), [GspInterrupt::P3d]);

    put(&bench, vertices, &[1; 4]);
    let gpu = bench.gpu.clone();
    let (busy, is_busy) = mpsc::channel();
    let other = std::thread::spawn(move || {
        let _core = gpu.front.core.lock();
        busy.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
    });
    is_busy.recv().unwrap();
    bench.submit(copy(vertices, to, 0x10)).unwrap();
    assert_eq!(bench.told(), [GspInterrupt::Ppf]);
    put(&bench, vertices, &[8; 4]);
    other.join().unwrap();
    assert_eq!([vertices, to].map(|at| bench.bytes(at, 1)[0]), [8, 1]);
}

#[test]
fn what_the_game_ran_through_is_gone_from_a_delay() {
    let bench = Bench::new(Decoder::Off);
    let front = &bench.gpu.front;
    front.now.store(268_112, Relaxed); // a millisecond
    front.deliver((GspInterrupt::Dma, 5_000_000), 0);
    front.deliver((GspInterrupt::Dma, 900_000), 0);
    let delays: Vec<u64> = bench.taken().iter().map(|raised| raised.delay_ns).collect();
    assert_eq!(delays, [4_000_000, 0]);
}

#[test]
fn a_completion_does_not_run_past_the_vblank() {
    let bench = Bench::new(Decoder::Off);
    let front = &bench.gpu.front;
    let ms = |ms: f64| (ms * 268_111.856) as i64;
    front.next_vblank.store(ms(16.0), Relaxed);
    let pace = |id, delay, at| front.pace_completion(id, delay, ms(at)).div_ceil(10_000);
    assert_eq!(pace(GspInterrupt::P3d, 5_000_000, 1.0), 500);
    assert_eq!(pace(GspInterrupt::P3d, 13_600_000, 1.0), 1350, "1.5 ms before it");
    assert_eq!(pace(GspInterrupt::Ppf, 5_000_000, 15.0), 0);
    assert_eq!(pace(GspInterrupt::Dma, 5_000_000, 15.0), 500);
    assert_eq!(pace(GspInterrupt::Psc1, 5_000_000, 16.5), 500, "it is over");
}

#[test]
fn a_second_image_within_a_vblank_completes_at_it() {
    for way in WAYS {
        let mut bench = Bench::new(way);
        // 240 pixels of RGB8 a row, 400 rows; the game takes turns with three buffers.
        let buffers = [0, 0x5_0000, 0xA_0000].map(vram);
        for buffer in buffers {
            bench.swap(0, buffer);
        }
        let image = |to| transfer(ram(0), to, 240, 400);
        // A game that does so once is not slowed down.
        for _ in 0..RenderPacing::PERIODS_AHEAD {
            for buffer in &buffers[..2] {
                bench.submit(image(*buffer)).unwrap();
                assert_eq!(bench.raised(), [GspInterrupt::Ppf], "{way:?}");
            }
            bench.vblank();
            assert_eq!(bench.raised(), [GspInterrupt::Pdc0, GspInterrupt::Pdc1]);
        }
        bench.submit(image(buffers[0])).unwrap();
        assert_eq!(bench.raised(), [GspInterrupt::Ppf], "{way:?}");
        bench.submit(image(buffers[1])).unwrap();
        assert_eq!(bench.raised(), [], "{way:?}: held");
        bench.vblank();
        assert_eq!(bench.raised(), [GspInterrupt::Pdc0, GspInterrupt::Pdc1, GspInterrupt::Ppf], "{way:?}");
        // Held when a state is made: it is in there.
        bench.submit(image(buffers[2])).unwrap();
        assert_eq!(bench.raised(), [], "{way:?}: that one was the first of this period");
        let mut state = Vec::new();
        bench.gpu.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
        assert_eq!(bench.raised(), [GspInterrupt::Ppf]);
        bench.gpu.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
        assert_eq!(bench.raised(), [GspInterrupt::Ppf], "{way:?}");
    }
}

#[test]
fn a_state_brings_registers_and_interrupts_back() {
    for (way, mode) in WAYS.iter().flat_map(|&way| [(way, StateMode::SaveState), (way, StateMode::RunAhead)]) {
        let mut bench = Bench::new(way);
        bench.submit(fill(vram(0), 0x100, 3)).unwrap();
        bench.gpu.write_reg(VAddr(0x1EF0_1404), 77);
        let mut state = Vec::new();
        bench.gpu.save(&mut StateWriter::new(&mut state, mode));
        let told = bench.taken();
        assert_eq!(told.len(), 1);

        bench.gpu.write_reg(VAddr(0x1EF0_1404), 78);
        bench.submit(copy(vram(0), vram(0x1000), 0x40)).unwrap();
        bench.vblank();
        bench.gpu.load(&mut StateReader::new(&state, mode)).unwrap();
        bench.gpu.sync_next_vblank(FRAME);
        assert_eq!(bench.gpu.read_reg(VAddr(0x1EF0_1404)), 77);
        assert_eq!(bench.taken(), told, "{way:?} {mode:?}");
        assert_eq!(bench.gpu.front.next_vblank.load(Relaxed), FRAME);
        // And it goes on.
        bench.submit(copy(vram(0), vram(0x2000), 0x40)).unwrap();
        assert_eq!((bench.raised(), bench.bytes(vram(0x2000), 1)), (vec![GspInterrupt::Ppf], vec![3]));

        state[4] ^= 0xFF;
        let cut = state.len() / 2;
        assert!(bench.gpu.load(&mut StateReader::new(&state[..cut], mode)).is_err());
    }
}

/// Calls that a test looks at.
#[derive(Default)]
struct Seen {
    presented: Vec<u64>,
    ended: Vec<u64>,
    invalidated: Vec<(PAddr, u32)>,
    submits: usize,
    period: Duration,
}
impl Seen {
    /// Presented, and ended.
    fn images(&self) -> (Vec<u64>, Vec<u64>) {
        (self.presented.clone(), self.ended.clone())
    }
}
struct Watched(Arc<Mutex<Seen>>);
impl Rasterizer for Watched {
    fn draw_accelerated(&mut self, _: &mut PicaState, _: bool, _: &DrawHints) -> bool {
        true
    }
    fn draw_triangles(&mut self, _: &mut PicaState, _: &[OutputVertex], _: &DrawHints) {}
    fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        assert_ne!(config.value_32bit(), 0xDEAD, "a fill that a test wants to fail");
        false
    }
    fn display_transfer(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _: &DisplayTransferConfig) -> bool {
        false
    }
    fn flush(&mut self, _: PAddr, _: u32) {}
    fn invalidate(&mut self, addr: PAddr, len: u32) {
        self.0.lock().invalidated.push((addr, len));
    }
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _: bool) {}
    fn submit_pending(&mut self) {
        self.0.lock().submits += 1;
    }
}
impl Renderer for Watched {
    fn rasterizer(&mut self) -> &mut dyn Rasterizer {
        self
    }
    fn present(&mut self, _: &GuestMemory, _: &PicaState, source: &FrameSource) {
        self.0.lock().presented.push(source.vblank);
    }
    fn end_frame(&mut self, vblank: u64, _: &EmulationTimes) {
        self.0.lock().ended.push(vblank);
    }
    fn set_window(&mut self, _: Display, _: Option<NativeWindow>) {}
    fn resize(&mut self, _: Display, _: u32, _: u32, _: bool) {}
    fn screenshot(&mut self, _: u32, _: u32, _: Box<dyn FnOnce(Screenshot) + Send>) {}
    fn apply_settings(&mut self, _: &Arc<Settings>) {}
    fn refresh_period(&self) -> Duration {
        Duration::from_secs(1) / 60
    }
    fn set_image_period(&mut self, period: Duration) {
        self.0.lock().period = period;
    }
}
fn watched(decoder: Decoder) -> (Bench, Arc<Mutex<Seen>>) {
    let bench = Bench::new(decoder);
    let seen = Arc::<Mutex<Seen>>::default();
    bench.gpu.replace_renderer(|_| Box::new(Watched(seen.clone())));
    *seen.lock() = Seen::default();
    (bench, seen)
}

#[test]
fn images_are_presented_as_often_as_the_host_shows_them() {
    for way in WAYS {
        let (mut bench, seen) = watched(way);
        (0..3).for_each(|_| bench.vblank());
        bench.gpu.wait_idle(GpuWait::Other);
        assert_eq!(seen.lock().images(), ([0, 1, 2].into(), [0, 1, 2].into()), "{way:?}");
        assert_eq!(bench.gpu.vblank_period(), FRAME);

        // Twice as many VBlanks on a display of 60 Hz: every other one is shown.
        bench.gpu.set_refresh_multiplier(2);
        (0..4).for_each(|_| bench.vblank());
        bench.gpu.wait_idle(GpuWait::Other);
        assert_eq!((bench.gpu.vblank_period(), seen.lock().presented.len()), (FRAME / 2, 5), "{way:?}");
        assert!((seen.lock().period.as_secs_f64() * 59.83 - 1.0).abs() < 1e-3);
        assert_eq!(bench.gpu.front.next_vblank.load(Relaxed), bench.now + FRAME / 2);
        // A renderer that comes later has to hear of it too.
        let later = Arc::<Mutex<Seen>>::default();
        bench.gpu.replace_renderer(|_| Box::new(Watched(later.clone())));
        bench.vblank();
        assert_eq!(later.lock().period, seen.lock().period, "{way:?}");
    }
}

#[test]
fn a_replay_is_not_shown() {
    for way in WAYS {
        let (mut bench, seen) = watched(way);
        bench.gpu.set_run_ahead_suppressed(true);
        put(&bench, ram(0), &with_end(Vec::new()));
        bench.submit(list_command(ram(0), 2)).unwrap();
        bench.vblank();
        assert_eq!(bench.raised().len(), 3, "the game is told all the same");
        assert_eq!(seen.lock().images(), Default::default());
        assert_eq!(seen.lock().submits, 0);
        bench.gpu.set_run_ahead_suppressed(false);
        bench.submit(list_command(ram(0), 2)).unwrap();
        bench.vblank();
        bench.gpu.wait_idle(GpuWait::Other);
        assert_eq!(seen.lock().images(), (vec![0], vec![0]), "{way:?}");
        assert_eq!(seen.lock().submits, usize::from(way == Decoder::Early));
    }
}

#[test]
fn pages_side_by_side_are_invalidated_at_once() {
    let (bench, seen) = watched(Decoder::On);
    let page = |n: u32| PAddr(FCRAM_PADDR + n * PAGE_SIZE);
    bench.gpu.invalidate_run_ahead_pages(&[]);
    bench.gpu.invalidate_run_ahead_pages(&[page(1), page(2), page(3), PAddr(0), page(5), page(4), PAddr(0), PAddr(0)]);
    let expected = [(page(1), 3 * PAGE_SIZE), (page(5), PAGE_SIZE), (page(4), PAGE_SIZE)];
    assert_eq!(seen.lock().invalidated, expected);
}

#[test]
fn a_screenshot_has_the_last_image_or_none_is_made() {
    let mut bench = Bench::new(Decoder::Early);
    bench.vblank();
    bench.gpu.wait_idle(GpuWait::Other);
    let shot = bench.gpu.screenshot().unwrap();
    assert_eq!((shot.width, shot.height, shot.rgba.len()), (400, 480, 400 * 480 * 4));
    assert_eq!(watched(Decoder::Off).0.gpu.screenshot(), None);
}

#[test]
fn a_gpu_goes_with_its_thread_and_the_memory_with_it() {
    for way in WAYS {
        let mut bench = Bench::new(way);
        (0..100).for_each(|_| bench.submit(fill(vram(0), 0x100, 9)).unwrap());
        let Bench { memory, space, gpu, .. } = bench;
        let front = Arc::downgrade(&gpu.front);
        drop(gpu);
        assert!(front.upgrade().is_none(), "{way:?}");
        let mut out = [0];
        memory.phys(PAddr(VRAM_PADDR), 1).unwrap().copy_to(0, &mut out);
        assert_eq!(out, [9], "what was handed over is done");
        // The hooks are still bound, to nothing.
        space.write(vram(0), 1u32);
        drop(space);
        assert_eq!(Arc::strong_count(&memory), 1, "{way:?}");
    }
}

#[test]
#[should_panic(expected = "the GPU decoder thread has died")]
fn a_wait_for_a_thread_that_died_ends() {
    let (mut bench, _seen) = watched(Decoder::On);
    let _ = bench.submit(fill(vram(0), 0x10, 0xDEAD));
    bench.gpu.wait_idle(GpuWait::Other);
}

#[test]
fn the_picture_is_drawn_for_the_shape_it_is_shown_in() {
    let shown = |width: u32, height: u32, rotated| {
        let mut layout = FramebufferLayout::from_scale(1, false, false, &Settings::default());
        layout.top = Some(cal3ds_common::math::Rect { left: 10, top: 20, right: 10 + width, bottom: 20 + height });
        layout.is_rotated = rotated;
        Some(layout)
    };
    let factor = |wide, main, second| commands::wide_factor(wide, &[main, second]).0;
    assert_eq!(factor(true, shown(800, 480, true), None), 1.0);
    assert_eq!(factor(true, shown(801, 480, true), None), 1.0, "a layout is rounded");
    assert!((factor(true, shown(1600, 900, true), None) - 0.9375).abs() < 1e-6);
    assert!((factor(true, shown(900, 1600, false), None) - 0.9375).abs() < 1e-6);
    assert_eq!(factor(true, shown(900, 100, true), None), 0.5);
    assert_eq!(factor(false, shown(1600, 900, true), None), 1.0);
    // The main window, if it shows the screen at all.
    let mut without = shown(1, 1, true);
    without.as_mut().unwrap().top = None;
    assert!((factor(true, without, shown(1600, 900, true)) - 0.9375).abs() < 1e-6);
    assert_eq!(factor(true, shown(800, 480, true), shown(1600, 900, true)), 1.0);
    assert_eq!(factor(true, None, None), 1.0);
}

#[test]
fn a_copy_that_a_rule_put_off_is_made_in_rows() {
    let bench = Bench::new(Decoder::Off);
    let data: Vec<u8> = (0..0x100).map(|n| n as u8).collect();
    bench.space.write_block(ram(0), &data);
    let mut copy = cal3ds_pica::facts::DrawPixelCopy {
        source: PAddr(FCRAM_PADDR),
        dest: PAddr(VRAM_PADDR),
        row_bytes: 0x20,
        stride_bytes: 0x40,
        rows: 3,
    };
    let make = |copy: &_| {
        bench.gpu.with_core(|core| {
            lend(core.renderer.rasterizer(), |_| carry_out_pixel_copy(&bench.memory, &core.blitter, copy));
        });
        bench.bytes(vram(0), 0x100)
    };
    copy.row_bytes = 0x28;
    assert_eq!(make(&copy), [0; 0x100], "not of whole units");
    copy.row_bytes = 0x20;
    let expected: Vec<u8> = data.iter().map(|&n| if n & 0x20 == 0 && n < 0xC0 { n } else { 0 }).collect();
    assert_eq!(make(&copy), expected);
}

#[test]
fn a_transfer_of_no_format_does_not_stop_the_emulator() {
    for way in WAYS {
        let mut bench = Bench::new(way);
        for flags in [5 << 8, 7 << 12, 6 << 8 | 6 << 12] {
            let size = 16 << 16 | 16;
            let (src, dst) = (ram(0), vram(0));
            bench.submit(GxCommand::DisplayTransfer { src, dst, src_dim: size, dst_dim: size, flags }).unwrap();
            assert_eq!(bench.raised(), [GspInterrupt::Ppf], "{way:?} {flags:#X}");
        }
        bench.submit(list_command(ram(0), 0)).unwrap();
        assert_eq!(bench.raised(), [], "{way:?}: an empty list asks for nothing");
    }
}
