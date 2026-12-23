// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: what the random cases leave out.

use super::framebuffer::{blend, logic_op, stencil_action};
use super::texturing::{combine_color, wrap};
use super::*;
use bytemuck::Zeroable;
use cal3ds_mem::{ArmRequest, GpuUse, WriteLog};
use std::sync::Mutex;

fn fill(start: PAddr, end: PAddr, control: u32, value: u32) -> MemoryFillConfig {
    let mut config = MemoryFillConfig::default();
    config.set_address_start(start.0 / 8);
    config.set_address_end(end.0 / 8);
    config.set_value_32bit(value);
    config.set_control(control);
    config
}

#[test]
fn fills_end_with_their_region() {
    let memory = memory(1);
    let blitter = Blitter::new(memory.clone());
    let mut calls = Recorder::default();
    let end = PAddr(VRAM_PADDR_END);
    let start = PAddr(VRAM_PADDR_END - 8);
    // 9 bytes for a range of 8.
    blitter.fill(&fill(start, end, 1 << 8, 0x33_2211), &mut calls);
    assert_eq!(dump(&memory, start, 8), [0x11, 0x22, 0x33, 0x11, 0x22, 0x33, 0x11, 0x22]);
    assert_eq!(calls.0, [('i', start.0, 8)]);

    // Longer than one part, and not a byte further.
    blitter.fill(&fill(BASE, BASE.offset(0x2008), 2 << 8, 0x4433_2211), &mut calls);
    let bytes = dump(&memory, BASE, 0x2010);
    assert!(bytes[..0x2008].chunks(4).all(|value| value == [0x11, 0x22, 0x33, 0x44]));
    assert_ne!(bytes[0x2008..0x200C], [0x11, 0x22, 0x33, 0x44]);
}

/// A page that the game keeps writing is read as it was when the command came.
#[test]
fn copies_read_the_page_that_came_with_the_command() {
    let memory = memory(6);
    let request = ArmRequest {
        serial: 2,
        for_list: true,
        for_transfer: false,
        queued_before: 1,
        done: 0,
        source: None,
        written: &[],
        narrow: false,
    };
    memory.guard.track_references(true);
    memory.guard.set_reader_is_transfer(false);
    memory.guard.note_gpu_read(BASE, 64, GpuUse::Other);
    memory.guard.arm(&request);
    memory.guard.disarm_range(BASE, 64, true);
    let given = dump(&memory, BASE, 0x1000);
    let snapshot = memory.guard.arm(&ArmRequest { serial: 3, queued_before: 2, done: 1, ..request }).snapshot;
    assert!(snapshot.is_some());
    assert!(memory.write_phys_from_gpu(BASE, &[0; 0x2000]));
    memory.guard.use_snapshot(snapshot);

    let blitter = Blitter::new(memory.clone());
    let mut config = DisplayTransferConfig::default();
    config.set_input_address(BASE.0 / 8);
    config.set_output_address((BASE.0 + 0x10000) / 8);
    config.texture_copy_mut().set_size(0x1800);
    blitter.texture_copy(&config, &mut Recorder::default());
    let output = dump(&memory, BASE.offset(0x10000), 0x1800);
    // The second page is not volatile.
    assert!(output[..0x1000] == given && output[0x1000..] == [0; 0x800]);

    let mut config = DisplayTransferConfig::default();
    config.set_input_address(BASE.0 / 8);
    config.set_output_address((BASE.0 + 0x10000) / 8);
    config.set_input_width(32);
    config.set_input_height(32);
    config.set_output_width(32);
    config.set_output_height(32);
    config.set_dont_swizzle(true);
    blitter.display_transfer(&config, &mut Recorder::default());
    assert!(dump(&memory, BASE.offset(0x10000), 0x1000) == given);
}

#[test]
fn bad_ranges_do_nothing() {
    let memory = memory(2);
    let before = dump(&memory, BASE, SIZE);
    let blitter = Blitter::new(memory.clone());
    let mut calls = Recorder::default();
    blitter.fill(&fill(BASE.offset(8), BASE, 0, 0), &mut calls);
    blitter.fill(&fill(BASE, BASE, 0, 0), &mut calls);
    blitter.fill(&fill(PAddr(0), BASE, 0, 0), &mut calls);
    let mut transfer = DisplayTransferConfig::default();
    transfer.set_input_address(BASE.0 / 8);
    transfer.set_output_address(BASE.0 / 8);
    // Sizes of 0.
    blitter.display_transfer(&transfer, &mut calls);
    blitter.texture_copy(&transfer, &mut calls);
    transfer.set_input_width(8);
    transfer.set_input_height(8);
    transfer.set_output_width(8);
    transfer.set_output_height(8);
    // A format that does not exist.
    transfer.set_input_format(PixelFormat(7));
    blitter.display_transfer(&transfer, &mut calls);
    assert!(dump(&memory, BASE, SIZE) == before);
}

/// A triangle over the whole of a target of 16x16 in one colour.
fn one_color(rgba: [f32; 4]) -> (RegsInternal, [OutputVertex; 3]) {
    let mut regs = RegsInternal::zeroed();
    regs.rasterizer.set_viewport_size_x(raw24(8.0));
    regs.rasterizer.set_viewport_size_y(raw24(8.0));
    regs.rasterizer.set_viewport_depth_range(raw24(-1.0));
    regs.rasterizer.set_depthmap_enable(DepthBuffering::Z_BUFFERING);
    regs.lighting.set_disable(true);
    let target = regs.framebuffer.framebuffer_mut();
    target.set_width(16);
    target.set_height_minus_1(15);
    target.set_color_buffer_address(BASE.0 / 8);
    target.set_depth_buffer_address(BASE.0 / 8 + 0x200);
    target.set_depth_format(DepthFormat::D24S8);
    target.set_allow_color_write(0xF);
    target.set_allow_depth_stencil_write(3);
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_logic_op(LogicOp::COPY);
    merger.set_red_enable(true);
    merger.set_green_enable(true);
    merger.set_blue_enable(true);
    merger.set_alpha_enable(true);
    merger.set_depth_write_enable(true);
    // All stages but the first one hand on what they get.
    regs.texturing.tev_stage1_mut().set_color_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage1_mut().set_alpha_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage2_mut().set_color_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage2_mut().set_alpha_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage3_mut().set_color_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage3_mut().set_alpha_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage4_mut().set_color_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage4_mut().set_alpha_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage5_mut().set_color_source1(TevSource::PREVIOUS);
    regs.texturing.tev_stage5_mut().set_alpha_source1(TevSource::PREVIOUS);
    let vertices = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]].map(|[x, y]| {
        let mut vertex = OutputVertex::zeroed();
        vertex.position = [x, y, -0.5, 1.0].map(F24::new);
        vertex.colour = rgba.map(F24::new);
        vertex
    });
    (regs, vertices)
}

#[derive(Default)]
struct Written(Mutex<Vec<(u32, u32)>>);
impl WriteLog for Written {
    fn view_made_writable(&self, _: *const u8, _: *mut u8, _: usize, _: usize) {}
    fn before_write(&self, addr: PAddr, len: u32) {
        self.0.lock().unwrap().push((addr.0, len));
    }
}

#[test]
fn a_triangle_covers_the_target() {
    let memory = memory(3);
    let before = dump(&memory, BASE, SIZE);
    let log = Arc::new(Written::default());
    memory.set_write_log(Some(log.clone()));
    let (regs, vertices) = one_color([1.0, 0.5, 0.0, 0.25]);
    triangle::draw(&memory, &regs, &Luts::default(), &vertices);
    let after = dump(&memory, BASE, SIZE);
    // RGBA8 has red in the last byte.
    assert!(after[..0x400].chunks(4).all(|pixel| pixel == [64, 0, 128, 255]));
    // Half depth, and the stencil values as they were.
    for (new, old) in after[0x1000..0x1400].chunks(4).zip(before[0x1000..0x1400].chunks(4)) {
        assert_eq!(new, [0xFF, 0xFF, 0x7F, old[3]]);
    }
    assert!(after[0x400..0x1000] == before[0x400..0x1000] && after[0x1400..] == before[0x1400..]);
    // Run-Ahead knows of both buffers.
    assert_eq!(*log.0.lock().unwrap(), [(BASE.0, 0x400), (BASE.0 + 0x1000, 0x400)]);
}

#[test]
fn draws_outside_of_memory_are_harmless() {
    let memory = memory(4);
    let (mut regs, vertices) = one_color([1.0; 4]);
    // The last tile of the video memory, nothing, and a texture that is nowhere.
    for address in [VRAM_PADDR_END - 0x100, 0, 0x1000] {
        regs.framebuffer.framebuffer_mut().set_color_buffer_address(address / 8);
        regs.framebuffer.framebuffer_mut().set_depth_buffer_address(address / 8);
        regs.texturing.main_config_mut().set_texture0_enable(true);
        regs.texturing.texture0_mut().set_address(1);
        regs.texturing.texture0_mut().set_width(8);
        triangle::draw(&memory, &regs, &Luts::default(), &vertices);
    }
    // Formats that do not exist.
    regs.framebuffer.framebuffer_mut().set_color_buffer_address(BASE.0 / 8);
    regs.framebuffer.framebuffer_mut().set_color_format(ColorFormat(7));
    regs.framebuffer.framebuffer_mut().set_depth_format(DepthFormat(1));
    let before = dump(&memory, BASE, SIZE);
    triangle::draw(&memory, &regs, &Luts::default(), &vertices);
    triangle::draw(&memory, &regs, &Luts::default(), &vertices[..2]);
    assert!(dump(&memory, BASE, SIZE) == before);
}

#[test]
fn coordinates_wrap() {
    let wrapped = |mode, values: [i32; 6]| values.map(|value| wrap(mode, value, 8));
    let values = [-9, -1, 0, 7, 8, 17];
    assert_eq!(wrapped(WrapMode::CLAMP_TO_EDGE, values), [0, 0, 0, 7, 7, 7]);
    assert_eq!(wrapped(WrapMode::CLAMP_TO_EDGE2, values), [7, 7, 0, 7, 7, 7]);
    assert_eq!(wrapped(WrapMode::REPEAT, values), [7, 7, 0, 7, 0, 1]);
    assert_eq!(wrapped(WrapMode::MIRRORED_REPEAT, values), [7, 0, 0, 7, 7, 1]);
    for mode in (0..8).map(WrapMode) {
        wrap(mode, i32::MIN, 0);
    }
}

#[test]
fn output_operations() {
    let after = |old| std::array::from_fn::<_, 8, _>(|i| stencil_action(StencilAction(i as u32), old, 9));
    // Keep, zero, replace, up, down, invert, up and down with wrapping.
    assert_eq!(after(0), [0, 0, 9, 1, 0, 255, 1, 255]);
    assert_eq!(after(255), [255, 0, 9, 255, 254, 0, 0, 254]);

    assert_eq!(blend(BlendEquation::ADD, 200, 255, 100, 255), 255);
    assert_eq!(blend(BlendEquation::SUBTRACT, 100, 255, 200, 255), 0);
    assert_eq!(blend(BlendEquation::REVERSE_SUBTRACT, 100, 255, 200, 128), 0);
    assert_eq!(blend(BlendEquation::MIN, 200, 0, 100, 255), 0);
    assert_eq!(blend(BlendEquation::MAX, 200, 128, 100, 255), 100);

    let all: [u8; 16] = std::array::from_fn(|i| logic_op(LogicOp(i as u32), 0b1100, 0b1010) & 0xF);
    let expected = [
        0, 0b1000, 0b0100, 0b1100, 15, 0b0011, 0b1010, 0b0101, 0b0111, 0b1110, 0b0001, 0b0110, 0b1001, 0b0010, 0b1101,
        0b1011,
    ];
    assert_eq!(all, expected);

    let dot = |a, b| combine_color(TevOperation::DOT3_RGB, [a, b, [0; 3]]);
    assert_eq!(dot([255, 128, 128], [255, 128, 128]), [254; 3]);
    assert_eq!(dot([0, 128, 128], [255, 128, 128]), [0; 3]);
}

#[test]
fn screens_are_upright() {
    let memory = memory(5);
    // 2 columns of 3 pixels in RGB565, which the console shows as 3 rows of 2.
    let mut config = FramebufferConfig::zeroed();
    config.set_width(3);
    config.set_height(2);
    config.set_stride(6);
    config.set_format(PixelFormat::RGB565.0);
    config.set_address_left1(BASE);
    config.set_address_left2(BASE.offset(0x100));
    config.set_address_right1(BASE.offset(0x200));
    let red: Vec<u8> = (0..7u16).flat_map(|red| (red << 11).to_le_bytes()).collect();
    assert!(memory.write_phys_from_gpu(BASE, &red) && memory.write_phys_from_gpu(BASE.offset(0x100), &[0; 14]));
    let reds = |(width, height, picture): &(u32, u32, Vec<u8>)| {
        assert_eq!((*width, *height, picture.len()), (2, 3, 24));
        picture.chunks(4).map(|pixel| pixel[0] >> 3).collect::<Vec<_>>()
    };
    assert_eq!(reds(&read_screen(&memory, &config, false)), [3, 6, 2, 5, 1, 4]);
    assert_ne!(reds(&read_screen(&memory, &config, true)), [3, 6, 2, 5, 1, 4]);

    let mut lcd = LcdRegs::zeroed();
    lcd.color_fill_bottom_mut().set_raw(0x103_0201);
    let [left, right, bottom] = read_screens(&memory, &[config, config], &lcd);
    assert_eq!(reds(&left), [3, 6, 2, 5, 1, 4]);
    assert!(left == right);
    assert!(bottom.2.chunks(4).all(|pixel| pixel == [1, 2, 3, 255]));

    config.set_active_fb(1);
    assert_eq!(reds(&read_screen(&memory, &config, false)), [0; 6]);
    config.set_format(7);
    assert_eq!(read_screen(&memory, &config, false), (0, 0, Vec::new()));
}
