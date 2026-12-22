// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: Fragment config and SPIR-V fragment shader generator.
//!
//! What a fragment shader depends on. Same config, same shader.

use crate::regs::RegsInternal;
use crate::shader_gen::Profile;
use bytemuck::{Pod, Zeroable};

/// Packed as in `pica_fs_config.h`; its bit fields become accessors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct FsConfig {
    pub framebuffer: FramebufferFsConfig,
    pub texture: TextureFsConfig,
    pub lighting: LightingFsConfig,
    pub proctex: ProcTexFsConfig,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct FramebufferFsConfig {
    pub raw: u32,
    /// Equation, source and destination factor for the shader to do.
    pub rgb_blend: [u32; 3],
    pub alpha_blend: [u32; 3],
    pub logic_op: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct TextureFsConfig {
    pub raw: u32,
    pub borders: [u32; 3],
    /// Sources, modifiers, operations, scales of a TEV stage.
    pub stages: [[u32; 4]; 6],
    pub wrap: [[u32; 2]; 3],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct LightingFsConfig {
    pub raw: u32,
    /// Flags and scale of D0, D1, SP, FR, RR, RG, RB.
    pub luts: [[u32; 2]; 7],
    pub lights: [u16; 8],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct ProcTexFsConfig {
    pub raw: u32,
    pub lut_width: i32,
    pub lut_offsets: [i32; 4],
    pub lod_min: u16,
    pub lod_max: u16,
}

impl FsConfig {
    pub fn new(regs: &RegsInternal) -> Self {
        todo!("pica-fs-spirv")
    }
    /// Drops what the host does itself.
    pub fn apply_profile(&mut self, profile: &Profile) {
        todo!("pica-fs-spirv")
    }
    pub fn keep_depth_only(&mut self) {
        todo!("pica-fs-spirv")
    }
    /// Shadow rendering, shadow cubes and emulated min/max blending exist only in GLSL.
    pub fn needs_glsl(&self) -> bool {
        todo!("pica-fs-spirv")
    }
    pub fn hash64(&self) -> u64 {
        cal3ds_common::math::hash64(bytemuck::bytes_of(self))
    }
}
/// Minimum and maximum depth if the viewport can do the depth map.
pub fn viewport_depth_range(regs: &RegsInternal) -> Option<(f32, f32)> {
    todo!("pica-fs-spirv")
}
