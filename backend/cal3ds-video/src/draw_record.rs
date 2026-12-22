// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: Work rules that leave out repeated eye passes and second scene passes.
//!
//! What the eye rules keep of a draw to recognize it again.

use cal3ds_api::PAddr;
use cal3ds_pica::facts::{DrawFacts, UniformSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DrawRecord {
    pub state_hash: u64,
    pub output_hash: Option<u64>,
    pub colour: PAddr,
    pub depth: PAddr,
    pub uniforms_read: UniformSet,
    pub uniforms: Vec<[u32; 4]>,
}
impl DrawRecord {
    pub fn of(facts: &mut dyn DrawFacts) -> Self {
        todo!("raster-cache-work-rules")
    }
    /// The same draw for the other eye: only the view uniforms differ.
    pub fn is_other_eye_of(&self, other: &Self) -> bool {
        todo!("raster-cache-work-rules")
    }
}

/// Buffers of the left and the right eye.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EyeBuffers {
    pub left: PAddr,
    pub right: PAddr,
    pub len: u32,
}
impl EyeBuffers {
    pub fn of(screen: &cal3ds_pica::regs::FramebufferConfig) -> Option<Self> {
        todo!("raster-cache-work-rules")
    }
}
