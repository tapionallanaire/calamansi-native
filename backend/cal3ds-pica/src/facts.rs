// SPDX-License-Identifier: GPL-3.0-or-later
//! What a rule may ask of a draw before it runs, and who decides. Contract of wave 0.
//!
//! The rules live in `cal3ds-video`, above this crate. `PicaCore` reaches them through [`DrawJudge`].

use crate::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig, RegsInternal};
use crate::shader::FloatUniforms;
use cal3ds_api::PAddr;

/// Rows of the texture that a full screen draw reads, by texture unit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawTextureRows {
    /// Scale and offset from output to texture row.
    pub units: [Option<(f32, f32)>; 3],
    /// Bottom and top of what the draw covers.
    pub span: Option<(f32, f32)>,
}
/// A draw that only copies pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawPixelCopy {
    pub source: PAddr,
    pub dest: PAddr,
    pub row_bytes: u32,
    pub stride_bytes: u32,
    pub rows: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vote {
    Carry,
    /// Nobody sees the result.
    Unseen,
    /// The result is there already.
    Redundant,
}

/// Bit per float uniform.
pub type UniformSet = [u64; 2];

/// Answers are worked out when asked for, and kept for the draw.
pub trait DrawFacts {
    fn regs(&self) -> &RegsInternal;
    fn is_immediate(&self) -> bool;
    fn may_overwrite_colour(&mut self) -> bool;
    fn may_overwrite_depth(&mut self) -> bool;
    fn may_overwrite_depth_values(&mut self) -> bool;
    fn covers_viewport(&mut self) -> bool;
    fn covers_viewport_exactly(&mut self) -> bool;
    fn cover_test_is_costly(&self) -> bool;
    fn viewport_spans_target(&mut self) -> bool;
    fn texture_rows(&mut self) -> Option<DrawTextureRows>;
    fn copies_pixels(&mut self) -> Option<DrawPixelCopy>;
    fn state_hash(&mut self, as_clear: bool) -> u64;
    fn state_hash_but_light_vectors(&mut self) -> u64;
    /// Register ranges that the state hash covers.
    fn for_state_registers(&self, as_clear: bool, range: &mut dyn FnMut(u32, u32));
    fn uniforms(&self) -> &FloatUniforms;
    fn uniforms_read(&mut self) -> UniformSet;
    fn uniforms_zero_sign(&mut self) -> UniformSet;
    fn output_hash(&mut self) -> Option<u64>;
}

pub struct FillFacts<'a> {
    pub start: PAddr,
    pub end: PAddr,
    pub config: &'a MemoryFillConfig,
}
pub struct TransferFacts<'a> {
    pub source: PAddr,
    pub source_end: PAddr,
    pub dest: PAddr,
    pub dest_end: PAddr,
    pub config: &'a DisplayTransferConfig,
}
pub struct FrameFacts<'a> {
    pub top_screen: &'a FramebufferConfig,
    pub second_eye_rules: bool,
}

/// What `PicaCore` needs of `cal3ds_video::work_rules::WorkRules`.
pub trait DrawJudge {
    /// `true`: do not draw.
    fn leaves_out_draw(&mut self, facts: &mut dyn DrawFacts) -> bool;
    /// Something ran that no rule was asked about.
    fn other_work(&mut self);
}
/// Draws everything.
pub struct NoJudge;
impl DrawJudge for NoJudge {
    fn leaves_out_draw(&mut self, _: &mut dyn DrawFacts) -> bool {
        false
    }
    fn other_work(&mut self) {}
}
