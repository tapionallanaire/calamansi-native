// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: Draw analysis (DrawFacts), coverage and texture-use policies, 16:9 widescreen.
//!
//! Widening of the 3D view, and its per-title `[Patch]` file.

use crate::core::PicaState;
use crate::rasterizer::Rasterizer;
use crate::shader::OutputVertex;
use cal3ds_mem::GuestMemory;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WideScales {
    pub x: f32,
    pub y: f32,
    pub flat: f32,
    pub snap_flat: bool,
}
impl Default for WideScales {
    fn default() -> Self {
        Self { x: 1.0, y: 1.0, flat: 1.0, snap_flat: false }
    }
}

pub struct WideScreen {
    pub factor: f32,
    pub enabled: bool,
}
impl Default for WideScreen {
    fn default() -> Self {
        Self { factor: 1.0, enabled: true }
    }
}
impl WideScreen {
    /// What is known of the title, and then its file if there is one.
    pub fn load_patch(&mut self, title_id: u64, file: &Path) {
        todo!("pica-draw-facts")
    }
    /// Scales for the draw that is about to be made. What shades vertices (`draw_facts::small_draw_box`, whether it is
    /// several quads that fill the screen) comes last, and so does asking the rasterizer whether it `holds_newer`.
    pub fn scales(
        &mut self,
        memory: &GuestMemory,
        pica: &mut PicaState,
        rasterizer: &dyn Rasterizer,
        indexed: bool,
    ) -> WideScales {
        todo!("pica-draw-facts")
    }
}
pub fn widen(scales: &WideScales, vertex: &mut OutputVertex, flat_snap_half_height: f32) {
    todo!("pica-draw-facts")
}
