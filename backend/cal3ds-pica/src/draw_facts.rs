// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-draw-facts`: Draw analysis (DrawFacts), coverage and texture-use policies, 16:9 widescreen.
//!
//! Works the facts of a draw out, and the hints for the rasterizer.

use crate::core::PicaState;
use crate::facts::DrawFacts;
use crate::policies::{BlurTapDetector, SubpixelCull};
use crate::program_analysis::ProgramAnalysis;
use crate::rasterizer::{DrawHints, LeftOutDraw};
use crate::regs::RegsInternal;
use crate::shader::{Interpreter, OutputVertex};
use cal3ds_mem::GuestMemory;

/// Kept between draws: coverage by index and vertex data, detectors.
#[derive(Default)]
pub struct FactCaches {
    pub blur: BlurTapDetector,
    pub cull: SubpixelCull,
    interpreter: Interpreter,
}

/// Bounds of a small draw in normalized device coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawBox {
    pub left: f32,
    pub right: f32,
    pub bottom: f32,
    pub top: f32,
    pub max_abs_ndc: f32,
    pub min_w: f32,
    pub max_w: f32,
    pub min_z: f32,
    pub max_z: f32,
}

/// Facts of the draw that the registers describe now. `immediate` holds its vertices if they came
/// through registers.
pub fn facts<'a>(
    memory: &'a GuestMemory,
    pica: &'a mut PicaState,
    caches: &'a mut FactCaches,
    programs: &'a mut ProgramAnalysis,
    indexed: bool,
    immediate: Option<&'a [OutputVertex]>,
) -> Box<dyn DrawFacts + 'a> {
    todo!("pica-draw-facts")
}
pub fn hints(
    memory: &GuestMemory,
    pica: &mut PicaState,
    caches: &mut FactCaches,
    programs: &mut ProgramAnalysis,
    indexed: bool,
    upscaled: bool,
) -> DrawHints {
    todo!("pica-draw-facts")
}
/// `None` if the draw is not small or its position is not known.
pub fn small_draw_box(memory: &GuestMemory, pica: &mut PicaState, indexed: bool, wide: bool) -> Option<DrawBox> {
    todo!("pica-draw-facts")
}
/// For profiling: says what a draw would have covered that the rasterizer left out because its pipeline was not ready, if
/// `debug.azahar.left_out` asks for it.
pub fn log_left_out_draw(memory: &GuestMemory, pica: &mut PicaState, indexed: bool, left: &LeftOutDraw) {
    todo!("pica-draw-facts")
}
/// Bit per texture unit that the TEV stages read.
pub fn sampled_units(regs: &RegsInternal) -> u32 {
    todo!("pica-draw-facts")
}
pub fn uses_fragment_lighting(regs: &RegsInternal) -> bool {
    todo!("pica-draw-facts")
}
