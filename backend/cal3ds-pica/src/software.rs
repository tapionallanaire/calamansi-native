// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: Software renderer, blitter and texture decoding.
//!
//! The software renderer, and the fills and transfers in memory that every renderer falls back to.

use crate::core::PicaState;
use crate::rasterizer::{DrawHints, Rasterizer};
use crate::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig};
use crate::shader::OutputVertex;
use cal3ds_api::PAddr;
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

/// Fills and transfers. Flushes and invalidates what the rasterizer holds.
pub struct Blitter {
    memory: Arc<GuestMemory>,
}
impl Blitter {
    pub fn new(memory: Arc<GuestMemory>) -> Self {
        Self { memory }
    }
    pub fn fill(&self, config: &MemoryFillConfig, rasterizer: &mut dyn Rasterizer) {
        todo!("pica-software-renderer")
    }
    pub fn display_transfer(&self, config: &DisplayTransferConfig, rasterizer: &mut dyn Rasterizer) {
        todo!("pica-software-renderer")
    }
    pub fn texture_copy(&self, config: &DisplayTransferConfig, rasterizer: &mut dyn Rasterizer) {
        todo!("pica-software-renderer")
    }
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
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        false
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], hints: &DrawHints) {
        todo!("pica-software-renderer")
    }
    fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        false
    }
    fn display_transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        false
    }
    fn texture_copy(&mut self, config: &DisplayTransferConfig) -> bool {
        false
    }
    // Nothing is cached.
    fn flush(&mut self, addr: PAddr, len: u32) {}
    fn invalidate(&mut self, addr: PAddr, len: u32) {}
    fn flush_all(&mut self) {}
    fn clear_all(&mut self, flush: bool) {}
}

/// Picture of a screen as RGBA with its width and height, from guest memory.
pub fn read_screen(memory: &GuestMemory, config: &FramebufferConfig, right_eye: bool) -> (u32, u32, Vec<u8>) {
    todo!("pica-software-renderer")
}
