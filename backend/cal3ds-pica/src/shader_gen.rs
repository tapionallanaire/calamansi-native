// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: VS/GS shader configs, uniform blocks and SPIR-V vertex and geometry generation.
//!
//! What a generated vertex or geometry shader depends on, the uniform blocks, and the device profile.
//! Disk caches store these structs: new fields change their version.

use crate::core::PicaState;
use bytemuck::{Pod, Zeroable};

/// Vertex attribute locations of [`crate::accelerated::HardwareVertex`].
pub mod attribute {
    pub const POSITION: u32 = 0;
    pub const COLOUR: u32 = 1;
    pub const TEXCOORD0: u32 = 2;
    pub const TEXCOORD1: u32 = 3;
    pub const TEXCOORD2: u32 = 4;
    pub const TEXCOORD0_W: u32 = 5;
    pub const NORMQUAT: u32 = 6;
    pub const VIEW: u32 = 7;
    pub const W_DEPTH: u32 = 8;
    pub const TANGENT: u32 = 9;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct GsConfig {
    pub vs_outputs: u32,
    pub gs_outputs: u32,
    pub vs_output_total: u32,
    pub output_attributes: [u32; 7],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct VsConfig {
    pub program_hash: u64,
    pub swizzle_hash: u64,
    pub entry: u32,
    pub outputs: u32,
    pub output_map: [u32; 16],
    pub bool_mask: u16,
    pub bool_values: u16,
    pub lighting_disable: u8,
    pub wide_top_screen: u8,
    pub used_attributes: u8,
    pub padding: u8,
    /// Location, type, size, padding.
    pub attributes: [[u8; 4]; 16],
    pub gs: GsConfig,
}
impl GsConfig {
    pub fn new(pica: &PicaState) -> Self {
        todo!("pica-vs-spirv")
    }
}
impl VsConfig {
    pub fn new(pica: &mut PicaState) -> Self {
        todo!("pica-vs-spirv")
    }
}
/// How an attribute reaches the shader: 1 float, 2 signed, 4 unsigned, 8 with w = 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VsExtra {
    pub clip_planes: bool,
    pub geometry_shader: bool,
    pub accurate_mul: bool,
    pub tangent_basis: bool,
    pub load_flags: [u8; 16],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FormatTraits {
    pub transfer: bool,
    pub blit: bool,
    pub attachment: bool,
    pub storage: bool,
    pub needs_conversion: bool,
    pub needs_emulation: bool,
    pub usage: u32,
    pub aspect: u32,
    pub format: i32,
}
/// What the host can do, as far as shaders depend on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Profile {
    pub accurate_mul: bool,
    pub clip_planes: bool,
    pub geometry_shader: bool,
    pub custom_border_color: bool,
    pub shader_interlock: bool,
    pub shader_barycentric: bool,
    pub blend_minmax_factor: bool,
    pub logic_op: bool,
    pub disable_spirv_optimizer: bool,
    pub use_spirv_generator: bool,
    /// Of vertex attributes: type * 4 + components - 1.
    pub formats: [FormatTraits; 16],
}

/// std140, with vec3 in 16 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct LightSource {
    pub specular0: [f32; 4],
    pub specular1: [f32; 4],
    pub diffuse: [f32; 4],
    pub ambient: [f32; 4],
    /// `w` is the length.
    pub position: [f32; 4],
    pub spot_direction: [f32; 3],
    pub distance_bias: f32,
    pub distance_scale: f32,
    pub padding: [f32; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct FsUniforms {
    pub framebuffer_scale: i32,
    pub alphatest_ref: i32,
    pub depth_scale: f32,
    pub depth_offset: f32,
    pub shadow_bias_constant: f32,
    pub shadow_bias_linear: f32,
    pub scissor: [i32; 4],
    pub fog_lut_offset: i32,
    pub proctex_noise_lut_offset: i32,
    pub proctex_color_map_offset: i32,
    pub proctex_alpha_map_offset: i32,
    pub proctex_lut_offset: i32,
    pub proctex_diff_lut_offset: i32,
    pub proctex_bias: f32,
    pub shadow_texture_bias: i32,
    pub padding0: [i32; 2],
    pub lighting_lut_offset: [[i32; 4]; 6],
    pub fog_color: [f32; 4],
    pub proctex_noise_f: [f32; 2],
    pub proctex_noise_a: [f32; 2],
    pub proctex_noise_p: [f32; 2],
    pub padding1: [f32; 2],
    pub global_ambient: [f32; 4],
    pub lights: [LightSource; 8],
    pub const_color: [[f32; 4]; 6],
    pub combiner_buffer_color: [f32; 4],
    pub lod_bias: [f32; 4],
    pub border_color: [[f32; 4]; 3],
    pub blend_color: [f32; 4],
    pub texture_size: [[f32; 4]; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct VsUniforms {
    pub enable_clip1: u32,
    pub flip_viewport: u32,
    pub depth_scale: f32,
    pub depth_offset: f32,
    pub clip_coef: [f32; 4],
    pub free_camera: [[f32; 4]; 4],
    pub free_camera_skip_2d: u32,
    pub padding: [u32; 3],
    pub wide: [f32; 4],
}
/// Uniforms of the game's own vertex shader.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct VsPicaUniforms {
    pub bools: u32,
    pub padding: [u32; 3],
    pub ints: [[u32; 4]; 4],
    pub floats: [[f32; 4]; 97],
}
const _: () = {
    assert!(size_of::<FsUniforms>() == 0x560);
    assert!(size_of::<VsUniforms>() == 128);
    assert!(size_of::<VsPicaUniforms>() == 1632);
};
