// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-rasterizer-base`: Rasterizer trait, shared draw-state uniforms, PICA float types, Morton helpers and the frame text dump.
//!
//! `RasterizerAccelerated`: the parts of a hardware rasterizer that do not depend on its API: uniform
//! blocks that follow the registers, and vertex array layout.

use crate::core::PicaState;
use crate::regs::PipelineRegs;
use crate::shader_gen::{FsUniforms, VsUniforms};
use cal3ds_api::PAddr;
use cal3ds_mem::GuestMemory;

/// Vertices that a draw reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VertexArrayInfo {
    pub min: u32,
    pub max: u32,
    /// Bytes that all arrays take for them.
    pub input_size: u32,
}
pub fn vertex_array_info(memory: &GuestMemory, regs: &PipelineRegs, indexed: bool) -> Option<VertexArrayInfo> {
    todo!("video-root-rasterizer-base")
}
/// Address and length of the index data.
pub fn index_range(regs: &PipelineRegs) -> (PAddr, u32) {
    todo!("video-root-rasterizer-base")
}

pub struct UniformSync {
    pub fs: FsUniforms,
    pub vs: VsUniforms,
    pub fs_dirty: bool,
    pub vs_dirty: bool,
}
impl UniformSync {
    pub fn new() -> Self {
        todo!("video-root-rasterizer-base")
    }
    /// Takes over the registers in `pica.dirty` and clears those bits. `scale` is the resolution scale.
    pub fn sync(&mut self, pica: &mut PicaState, scale: u32) {
        todo!("video-root-rasterizer-base")
    }
    pub fn set_free_camera(&mut self, matrix: &[f32; 16], skip_2d: bool) {
        todo!("video-root-rasterizer-base")
    }
}
/// Morton index of a pixel in an 8x8 tile (`utils.h`).
pub fn morton(x: u32, y: u32) -> u32 {
    todo!("video-root-rasterizer-base")
}
