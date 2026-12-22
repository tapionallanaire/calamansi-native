// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/video_core/renderer_software/renderer_software.h and .cpp. Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `pica-software-renderer`: the renderer that needs no host GPU.
//!
//! In the C++ a window fetches the pictures of the screens and paints them. Here there is no such window: this puts them
//! together for screenshots and videos.

use crate::layout::FramebufferLayout;
use crate::renderer::{FrameSource, Renderer};
use cal3ds_api::Settings;
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_common::math::Rect;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::software::{SoftwareRasterizer, read_screens};
use cal3ds_pica::{PicaState, Rasterizer};
use std::sync::Arc;

/// Draws with `cal3ds_pica::software` and shows nothing but screenshots. For tests without a GPU.
pub fn software_renderer(memory: Arc<GuestMemory>, settings: &Arc<Settings>) -> Box<dyn Renderer> {
    Box::new(SoftwareRenderer {
        rasterizer: SoftwareRasterizer::new(memory),
        settings: settings.clone(),
        screens: Default::default(),
        sink: None,
    })
}

struct SoftwareRenderer {
    rasterizer: SoftwareRasterizer,
    settings: Arc<Settings>,
    /// Width, height and RGBA of the frame that was shown last: top left, top right, bottom.
    screens: [(u32, u32, Vec<u8>); 3],
    sink: Option<Box<dyn FnMut(Screenshot) + Send>>,
}

impl SoftwareRenderer {
    /// What a window with this layout shows. Pixels are the nearest ones, and nothing is transparent.
    fn compose(&self, layout: &FramebufferLayout) -> Screenshot {
        let (width, height) = (layout.width, layout.height);
        let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let settings = &self.settings;
        let background = [byte(settings.bg_red), byte(settings.bg_green), byte(settings.bg_blue), 255];
        let mut shot = Screenshot { width, height, rgba: background.repeat(width as usize * height as usize) };
        let [top, _, bottom] = &self.screens;
        if let Some((area, is_bottom)) = &layout.additional {
            put(&mut shot, area, if *is_bottom { bottom } else { top }, layout.is_rotated);
        }
        for (area, screen) in [(&layout.top, top), (&layout.bottom, bottom)] {
            if let Some(area) = area {
                put(&mut shot, area, screen, layout.is_rotated);
            }
        }
        shot
    }
}

/// Scales a screen into its part of the picture. If the layout is not the usual way round, the console is held upright, and
/// the right edge of the screen is at the top.
fn put(shot: &mut Screenshot, area: &Rect<u32>, screen: &(u32, u32, Vec<u8>), usual: bool) {
    let (columns, rows, pixels) = (screen.0 as usize, screen.1 as usize, &screen.2);
    if columns == 0 || rows == 0 {
        return;
    }
    let (left, right) = (area.left as usize, area.right as usize);
    let (top, bottom) = (area.top as usize, area.bottom as usize);
    for y in top..bottom.min(shot.height as usize) {
        for x in left..right.min(shot.width as usize) {
            let at = |position: usize, length: usize, size: usize| position * size / length;
            let (column, row) = if usual {
                (at(x - left, right - left, columns), at(y - top, bottom - top, rows))
            } else {
                (columns - 1 - at(y - top, bottom - top, columns), at(x - left, right - left, rows))
            };
            let (from, to) = ((row * columns + column) * 4, (y * shot.width as usize + x) * 4);
            shot.rgba[to..to + 4].copy_from_slice(&pixels[from..from + 4]);
        }
    }
}

impl Renderer for SoftwareRenderer {
    fn rasterizer(&mut self) -> &mut dyn Rasterizer {
        &mut self.rasterizer
    }
    fn present(&mut self, memory: &GuestMemory, _: &PicaState, source: &FrameSource) {
        self.screens = read_screens(memory, &source.screens, &source.lcd);
        if let Some(mut sink) = self.sink.take() {
            sink(self.compose(&FramebufferLayout::from_scale(1, false, false, &self.settings)));
            self.sink = Some(sink);
        }
    }
    fn set_window(&mut self, _: Display, _: Option<NativeWindow>) {}
    fn resize(&mut self, _: Display, _: u32, _: u32, _: bool) {}
    /// At once, of the frame that was shown last.
    fn screenshot(&mut self, width: u32, height: u32, done: Box<dyn FnOnce(Screenshot) + Send>) {
        done(self.compose(&FramebufferLayout::from_settings(Display::Primary, width, height, false, &self.settings)));
    }
    fn set_frame_sink(&mut self, sink: Option<Box<dyn FnMut(Screenshot) + Send>>) {
        self.sink = sink;
    }
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        self.settings = settings.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;
    use cal3ds_api::PAddr;
    use cal3ds_api::regions::VRAM_PADDR;
    use cal3ds_common::math::hash_128_to_64;
    use cal3ds_pica::regs::{DisplayTransferConfig, LcdRegs, LogicOp, PixelFormat, TevSource, TexturingRegs};
    use cal3ds_pica::software::Blitter;
    use cal3ds_pica::{DrawHints, F24, OutputVertex, PicaCore};
    use std::sync::mpsc;

    /// 120.0, 200.0 and -1.0 as 24-bit floats: a sign, 7 bits of exponent and 16 of the rest.
    const HALF_WIDTH: u32 = 0x45_E000;
    const HALF_HEIGHT: u32 = 0x46_9000;
    const MINUS_ONE: u32 = 0xBF_0000;
    const TARGET: PAddr = PAddr(VRAM_PADDR);
    const SCREEN: PAddr = PAddr(VRAM_PADDR + 0x10_0000);

    /// Draws a triangle over the lower right half of the top screen, red, green and blue at its corners, by way of the
    /// registers, a display transfer and the screen.
    fn draw_and_show(memory: &Arc<GuestMemory>, renderer: &mut dyn Renderer) {
        let mut pica = PicaCore::new(memory.clone());
        let regs = &mut pica.state.regs.internal;
        regs.rasterizer.set_viewport_size_x(HALF_WIDTH);
        regs.rasterizer.set_viewport_size_y(HALF_HEIGHT);
        regs.rasterizer.set_viewport_depth_range(MINUS_ONE);
        regs.lighting.set_disable(true);
        let target = regs.framebuffer.framebuffer_mut();
        target.set_width(240);
        target.set_height_minus_1(399);
        target.set_color_buffer_address(TARGET.0 / 8);
        target.set_allow_color_write(0xF);
        let merger = regs.framebuffer.output_merger_mut();
        merger.set_logic_op(LogicOp::COPY);
        merger.set_red_enable(true);
        merger.set_green_enable(true);
        merger.set_blue_enable(true);
        merger.set_alpha_enable(true);
        // The first stage takes the colour of the vertices, the others what they get.
        let texturing = &mut regs.texturing;
        for stage in [
            TexturingRegs::tev_stage1_mut,
            TexturingRegs::tev_stage2_mut,
            TexturingRegs::tev_stage3_mut,
            TexturingRegs::tev_stage4_mut,
            TexturingRegs::tev_stage5_mut,
        ] {
            stage(texturing).set_color_source1(TevSource::PREVIOUS);
            stage(texturing).set_alpha_source1(TevSource::PREVIOUS);
        }
        let corners = [([-1.0, -1.0], [1.0, 0.0, 0.0]), ([1.0, -1.0], [0.0, 1.0, 0.0]), ([-1.0, 1.0], [0.0, 0.0, 1.0])];
        let triangle = corners.map(|([x, y], [r, g, b])| {
            let mut vertex = OutputVertex::zeroed();
            vertex.position = [x, y, -0.5, 1.0].map(F24::new);
            vertex.colour = [r, g, b, 1.0].map(F24::new);
            vertex
        });
        let rasterizer = renderer.rasterizer();
        // As for a draw without triangles.
        rasterizer.draw_triangles(&mut pica.state, &[], &DrawHints::default());
        rasterizer.draw_triangles(&mut pica.state, &triangle, &DrawHints::default());

        let mut transfer = DisplayTransferConfig::default();
        transfer.set_input_address(TARGET.0 / 8);
        transfer.set_output_address(SCREEN.0 / 8);
        transfer.set_input_width(240);
        transfer.set_input_height(400);
        transfer.set_output_width(240);
        transfer.set_output_height(400);
        transfer.set_output_format(PixelFormat::RGB8);
        Blitter::new(memory.clone()).display_transfer(&transfer, rasterizer);

        let mut screens = pica.state.regs.screens;
        screens[0].set_address_left1(SCREEN);
        let mut lcd = LcdRegs::default();
        lcd.color_fill_bottom_mut().set_raw(0x100_0000 | 0x33_2211);
        renderer.present(memory, &pica.state, &FrameSource { screens, lcd, vblank: 1 });
    }
    fn screenshot(renderer: &mut dyn Renderer, width: u32, height: u32) -> Screenshot {
        let (send, shot) = mpsc::channel();
        renderer.screenshot(width, height, Box::new(move |shot| send.send(shot).unwrap()));
        shot.recv().unwrap()
    }
    fn pixel(shot: &Screenshot, x: u32, y: u32) -> [u8; 4] {
        let at = (y * shot.width + x) as usize * 4;
        shot.rgba[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn a_triangle_from_the_registers_to_the_picture() {
        let memory = GuestMemory::new(false).unwrap();
        let mut renderer = software_renderer(memory.clone(), &Arc::default());
        let (send, frames) = mpsc::channel();
        renderer.set_frame_sink(Some(Box::new(move |frame| send.send(frame).unwrap())));
        draw_and_show(&memory, &mut *renderer);

        let shot = screenshot(&mut *renderer, 400, 480);
        assert_eq!((shot.width, shot.height), (400, 480));
        // A frame for a video has the same layout at this size.
        assert!(frames.recv().unwrap() == shot);
        // The console's X goes up on the screen and its Y to the left, which is why games draw turned by a quarter.
        let near = |[r, g, b, a]: [u8; 4], wanted: [u8; 3]| {
            a == 255 && [r, g, b].iter().zip(wanted).all(|(&found, wanted)| found.abs_diff(wanted) < 8)
        };
        for (x, y, wanted) in [(397, 237, [255, 0, 0]), (397, 4, [0, 255, 0]), (4, 238, [0, 0, 255])] {
            assert!(near(pixel(&shot, x, y), wanted), "{x} {y}: {:?}", pixel(&shot, x, y));
        }
        assert_eq!(pixel(&shot, 100, 60), [0, 0, 0, 255]);
        // The bottom screen is 320 wide and below, in the colour of its fill.
        assert_eq!((pixel(&shot, 40, 479), pixel(&shot, 39, 479)), ([0x11, 0x22, 0x33, 255], [0, 0, 0, 255]));

        let hash = shot.rgba.as_chunks().0.iter().fold(0, |hash, word| hash_128_to_64(hash, u64::from_le_bytes(*word)));
        assert_eq!(hash, 0xAA3B_20E5_9213_1E4C, "{hash:#018X}");
    }

    #[test]
    fn a_console_held_upright() {
        let memory = GuestMemory::new(false).unwrap();
        let settings = Settings { upright_screen: true, ..Settings::default() };
        let mut renderer = software_renderer(memory.clone(), &Arc::new(Settings::default()));
        draw_and_show(&memory, &mut *renderer);
        let usual = screenshot(&mut *renderer, 400, 480);
        renderer.apply_settings(&Arc::new(settings));
        let upright = screenshot(&mut *renderer, 480, 400);
        // A quarter to the left.
        let turned = |x: u32, y: u32| pixel(&usual, 399 - y, x);
        assert!((0..400).all(|y| (0..480).all(|x| pixel(&upright, x, y) == turned(x, y))));
    }
}
