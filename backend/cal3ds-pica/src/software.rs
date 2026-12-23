// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: Software renderer, blitter and texture decoding.
//!
//! The software renderer, and the fills and transfers in memory that every renderer falls back to.

use crate::core::PicaState;
use crate::rasterizer::{DrawHints, Rasterizer};
use crate::regs::{ColorFill, DisplayTransferConfig, FramebufferConfig, LcdRegs, MemoryFillConfig, PixelFormat};
use crate::shader::OutputVertex;
use crate::texture::{Source, load_pixel};
use cal3ds_api::PAddr;
use cal3ds_common::math::color;
use cal3ds_mem::{GuestMemory, GuestSlice};
use std::sync::Arc;

mod blitter;
mod clipper;
mod framebuffer;
mod lighting;
mod proctex;
#[cfg(test)]
mod tests;
mod texturing;
mod triangle;

pub use blitter::Blitter;

/// For what the C++ logs at every pixel.
macro_rules! error_once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| log::error!($($arg)*));
    }};
}
pub(crate) use error_once;

/// `std::max` and `std::min`: unlike those of Rust they give the first value if either is not a number, and lighting
/// has such values where a vector has no length.
fn std_max(a: f32, b: f32) -> f32 {
    if a < b { b } else { a }
}
fn std_min(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// Physical memory from an address to the end of its region. Registers of a game may point anywhere, so reads past it
/// give 0 and writes past it are dropped. The C++ goes on into the next region or crashes.
#[derive(Clone, Copy)]
struct Window<'a>(Option<GuestSlice<'a>>);
// SAFETY: `GuestSlice` is `Send` and `Copy`, so threads that share it have no more than threads with a copy each.
unsafe impl Sync for Window<'_> {}

impl<'a> Window<'a> {
    fn new(memory: &'a GuestMemory, addr: PAddr) -> Self {
        // `phys` logs an address that is not memory, which is too much for each pixel.
        let len = memory.phys_len_from(addr);
        Self(if len == 0 { None } else { memory.phys(addr, len) })
    }
    fn len(&self) -> usize {
        self.0.map_or(0, |memory| memory.len())
    }
    /// The caller has told the Run-Ahead log.
    fn write(&self, at: usize, data: &[u8]) {
        if let Some(to) = self.0.and_then(|memory| memory.sub(at, data.len())) {
            // SAFETY: `sub` checked the range, guest memory is mapped writable, and `data` is host memory.
            unsafe { to.as_ptr().cast_mut().copy_from_nonoverlapping(data.as_ptr(), data.len()) }
        }
    }
    fn store_pixel(&self, at: usize, format: PixelFormat, rgba: [u8; 4]) {
        match format {
            PixelFormat::RGBA8 => self.write(at, &color::encode_rgba8(rgba)),
            PixelFormat::RGB8 => self.write(at, &color::encode_rgb8(rgba)),
            PixelFormat::RGB565 => self.write(at, &color::encode_rgb565(rgba).to_le_bytes()),
            PixelFormat::RGB5A1 => self.write(at, &color::encode_rgb5a1(rgba).to_le_bytes()),
            PixelFormat::RGBA4 => self.write(at, &color::encode_rgba4(rgba).to_le_bytes()),
            _ => {}
        }
    }
}
impl Source for Window<'_> {
    fn bytes<const N: usize>(&self, at: usize) -> [u8; N] {
        let mut bytes = [0; N];
        if let Some(memory) = self.0 {
            memory.copy_to(at, &mut bytes);
        }
        bytes
    }
}

/// `None` for a format that does not exist, for which [`PixelFormat::bytes_per_pixel`] panics.
fn pixel_size(format: PixelFormat) -> Option<u32> {
    (format.0 <= PixelFormat::RGBA4.0).then(|| format.bytes_per_pixel())
}

pub struct SoftwareRasterizer {
    memory: Arc<GuestMemory>,
}
impl SoftwareRasterizer {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        Self { memory }
    }
}
impl Rasterizer for SoftwareRasterizer {
    fn draw_accelerated(&mut self, _pica: &mut PicaState, _indexed: bool, _hints: &DrawHints) -> bool {
        false
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], _hints: &DrawHints) {
        triangle::draw(&self.memory, &pica.regs.internal, &pica.luts, triangles);
    }
    fn fill(&mut self, _config: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, _config: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, _config: &DisplayTransferConfig) -> bool {
        false
    }
    // Nothing is cached.
    fn flush(&mut self, _addr: PAddr, _len: u32) {}
    fn invalidate(&mut self, _addr: PAddr, _len: u32) {}
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, _flush: bool) {}
}

/// Picture of a screen as RGBA with its width and height, from guest memory.
///
/// Upright, so its width is the height in the registers: the screens of the console are turned by 90 degrees.
pub fn read_screen(memory: &GuestMemory, config: &FramebufferConfig, right_eye: bool) -> (u32, u32, Vec<u8>) {
    let addr = match (right_eye, config.active_fb() == 0) {
        (false, true) => config.address_left1(),
        (false, false) => config.address_left2(),
        (true, true) => config.address_right1(),
        (true, false) => config.address_right2(),
    };
    load_screen(memory, config, addr, &ColorFill::default())
}

/// `RendererSoftware::PrepareRenderTarget`: top left, top right and bottom, with the colour fill of the LCD controller.
/// The top right one shows the left eye too, as in the C++.
pub fn read_screens(memory: &GuestMemory, screens: &[FramebufferConfig; 2], lcd: &LcdRegs) -> [(u32, u32, Vec<u8>); 3] {
    [(0, lcd.color_fill_top()), (0, lcd.color_fill_top()), (1, lcd.color_fill_bottom())].map(|(screen, fill)| {
        let config = &screens[screen];
        let addr = if config.active_fb() == 0 { config.address_left1() } else { config.address_left2() };
        load_screen(memory, config, addr, fill)
    })
}

fn load_screen(memory: &GuestMemory, config: &FramebufferConfig, addr: PAddr, fill: &ColorFill) -> (u32, u32, Vec<u8>) {
    let format = config.color_format();
    let Some(bytes) = pixel_size(format) else {
        log::error!("Unknown framebuffer format {:#x}", format.0);
        return (0, 0, Vec::new());
    };
    let (width, height) = (config.height(), config.stride() / bytes);
    // More than all memory: registers that are not set up yet.
    if u64::from(width) * u64::from(height) > 1 << 28 {
        log::error!("a screen of {width}x{height} pixels");
        return (0, 0, Vec::new());
    }
    let pixels = Window::new(memory, addr);
    let mut picture = Vec::with_capacity(width as usize * height as usize * 4);
    for x in 0..height as usize {
        for y in 0..width as usize {
            picture.extend(if fill.is_enabled() {
                let [r, g, b] = fill.to_rgb();
                [r, g, b, 255]
            } else {
                // The first column is one pixel past the row, as in the C++.
                let pixel = y * height as usize + height as usize - x;
                load_pixel(&pixels, pixel * bytes as usize, format)
            });
        }
    }
    (width, height, picture)
}
