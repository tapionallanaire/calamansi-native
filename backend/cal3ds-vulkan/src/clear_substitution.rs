// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer-policies`: Clear substitution, depth-first draws, reused command list results.
//!
//! Draws that give one colour or one depth to a rectangle become clears.

use crate::Gfx;
use crate::texture_runtime::{Framebuffer, Surface, TextureRuntime};
use cal3ds_common::host::SlotVector;
use cal3ds_common::math::Rect;
use cal3ds_pica::rasterizer::DrawHints;
use cal3ds_pica::regs::RegsInternal;

/// Colour of every pixel of the draw. `Err` is the reason for the statistics.
pub fn constant_colour(regs: &RegsInternal, hints: &DrawHints, depth_stencil_cleared: bool) -> Result<[u8; 4], u32> {
    todo!("vulkan-rasterizer-policies")
}
/// `draw` is what the draw is confined to, for the pass that begins with it, and `area` what is cleared.
pub fn draw_as_clear(gfx: &mut Gfx, target: &Framebuffer, draw: Rect<u32>, area: Rect<u32>, colour: [u8; 4]) {
    todo!("vulkan-rasterizer-policies")
}
/// What a draw leaves in all of `area`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthClear {
    pub area: Rect<u32>,
    pub depth: f32,
    /// 0 if the target has none.
    pub stencil: u8,
    /// `None` if the draw writes none. The target has a colour surface otherwise.
    pub colour: Option<[u8; 4]>,
}
/// As the clears that a pass begins with. The rasterizer has seen to it that the draw does no more than this, that the
/// target has a depth surface, one sample and no levels in use but the first, and that its pass is not open.
pub fn draw_as_depth_clear(
    runtime: &mut TextureRuntime,
    surfaces: &mut SlotVector<Surface>,
    target: &Framebuffer,
    clear: &DepthClear,
) {
    todo!("vulkan-rasterizer-policies")
}
