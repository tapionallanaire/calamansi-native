// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: Draw analysis (DrawFacts), coverage and texture-use policies, 16:9 widescreen.
//!
//! Widening of the 3D view, and its per-title `[Patch]` file.

use crate::draw_facts::DrawBox;
use crate::regs::RegsInternal;
use crate::shader::{OutputVertex, Uniforms};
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

#[derive(Default)]
pub struct WideScreen {
    pub factor: f32,
    pub enabled: bool,
}
impl WideScreen {
    pub fn load_patch(&mut self, file: &Path) {
        todo!("pica-draw-facts")
    }
    /// Scales for the draw with these registers and uniforms.
    pub fn scales(&mut self, regs: &RegsInternal, uniforms: &Uniforms, area: Option<&DrawBox>) -> WideScales {
        todo!("pica-draw-facts")
    }
}
pub fn widen(scales: &WideScales, vertex: &mut OutputVertex, flat_snap_half_height: f32) {
    todo!("pica-draw-facts")
}
