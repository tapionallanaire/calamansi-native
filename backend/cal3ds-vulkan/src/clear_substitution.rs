// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Draws that give one colour or one depth to a rectangle become clears.

use crate::Gfx;
use crate::texture_runtime::Framebuffer;
use cal3ds_common::math::Rect;
use cal3ds_pica::rasterizer::DrawHints;
use cal3ds_pica::regs::RegsInternal;

/// Colour of every pixel of the draw. `Err` is the reason for the statistics.
pub fn constant_colour(regs: &RegsInternal, hints: &DrawHints, depth_stencil_cleared: bool) -> Result<[u8; 4], u32> {
    todo!("vulkan-rasterizer-policies")
}
pub fn draw_as_clear(gfx: &mut Gfx, target: &Framebuffer, area: Rect<u32>, colour: [u8; 4]) {
    todo!("vulkan-rasterizer-policies")
}
/// `false` if the draw does more than set depth and stencil.
pub fn draw_as_depth_clear(
    gfx: &mut Gfx,
    target: &Framebuffer,
    area: Rect<u32>,
    regs: &RegsInternal,
    hints: &DrawHints,
) -> bool {
    todo!("vulkan-rasterizer-policies")
}
