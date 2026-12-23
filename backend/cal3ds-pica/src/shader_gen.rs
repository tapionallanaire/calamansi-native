// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: VS/GS shader configs, uniform blocks and SPIR-V vertex and geometry generation.
//!
//! What a generated vertex or geometry shader depends on, the uniform blocks, and the device profile.
//! Disk caches store these structs: new fields change their version.

use crate::core::PicaState;
use crate::regs::{RasterizerRegs, RegsInternal, Semantic, VsOutputAttributes};
use crate::shader::ShaderSetup;
use bytemuck::{Pod, Zeroable};
use cal3ds_common::logging::Experiment;

#[cfg(test)]
mod tests;

/// Vertex attribute locations of [`crate::accelerated::HardwareVertex`], and those of what a vertex shader puts out.
pub mod attribute {
    pub const POSITION: u32 = 0;
    pub const COLOUR: u32 = 1;
    pub const TEXCOORD0: u32 = 2;
    pub const TEXCOORD1: u32 = 3;
    pub const TEXCOORD2: u32 = 4;
    pub const TEXCOORD0_W: u32 = 5;
    pub const NORMQUAT: u32 = 6;
    pub const VIEW: u32 = 7;
    /// Output only: the depth of the PICA with W-buffering at the vertex, `z * scale + offset * w`. As every output it
    /// is interpolated with perspective, so it is that depth at the fragment, which the fragment shader would otherwise
    /// work out from the rasterizer's depth with a division for every fragment.
    pub const W_DEPTH: u32 = 8;
    /// Output only: the first vector of the rotated basis, beside the rotated normal in [`NORMQUAT`], where neither
    /// geometry shaders nor barycentric coordinates are to be had. The basis is the same for q and -q, so interpolation
    /// never changes to the other hemisphere.
    pub const TANGENT: u32 = 9;
}

/// Bits of [`VsExtra::load_flags`]: how an attribute reaches the shader.
pub mod load {
    pub const FLOAT: u8 = 1;
    pub const SIGNED: u8 = 2;
    pub const UNSIGNED: u8 = 4;
    /// Its w is 0, whatever the host puts there.
    pub const ZERO_W: u8 = 8;
}

/// What the geometry shader for a draw without one of its own depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct GsConfig {
    pub vs_outputs: u32,
    pub gs_outputs: u32,
    /// How many of `output_attributes` are in use. The others are 0.
    pub vs_output_total: u32,
    /// [`VsOutputAttributes`].
    pub output_attributes: [u32; 7],
}
/// What the host's version of a game's vertex shader depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct VsConfig {
    /// Of the program as far as a run from `entry` can come. See [`crate::shader::Reached`].
    pub program_hash: u64,
    pub swizzle_hash: u64,
    pub entry: u32,
    pub outputs: u32,
    /// From output register to output, 16 for those that the mask leaves out.
    pub output_map: [u32; 16],
    /// Bool uniforms that are compiled into the shader instead of read at run time, and their values.
    /// See [`ShaderSetup::bool_specialization`].
    pub bool_mask: u16,
    pub bool_values: u16,
    pub lighting_disable: u8,
    /// For a top screen that is shown at another shape than the console's ([`VsUniforms::wide`]). Who draws sets it.
    pub wide_top_screen: u8,
    /// This and `attributes` come from the vertex layout of the draw, which the rasterizer knows.
    pub used_attributes: u8,
    pub padding: u8,
    /// Location, type, size, padding.
    pub attributes: [[u8; 4]; 16],
    pub gs: GsConfig,
}
impl GsConfig {
    pub fn new(pica: &PicaState) -> Self {
        Self::from_regs(&pica.regs.internal)
    }
    pub fn from_regs(regs: &RegsInternal) -> Self {
        let outputs = regs.vs.output_mask().count_ones();
        let total = regs.rasterizer.vs_output_total();
        let mut output_attributes = [0; 7];
        for (to, from) in output_attributes.iter_mut().zip(used_outputs(&regs.rasterizer)) {
            *to = from.raw();
        }
        Self { vs_outputs: outputs, gs_outputs: outputs, vs_output_total: total, output_attributes }
    }
    /// Which output, and which component of it, has each semantic. If several have one, the last counts.
    pub fn semantic_map(&self) -> [Option<(u32, u32)>; 24] {
        let mut map = [None; 24];
        let used = self.output_attributes.iter().take(self.vs_output_total as usize);
        for (output, &raw) in used.enumerate() {
            for (component, semantic) in VsOutputAttributes([raw]).semantics().into_iter().enumerate() {
                if let Some(to) = map.get_mut(semantic.0 as usize) {
                    *to = Some((output as u32, component as u32));
                } else if semantic != Semantic::INVALID {
                    log::error!("Invalid/unknown semantic id: {}", semantic.0);
                }
            }
        }
        map
    }
}
fn used_outputs(regs: &RasterizerRegs) -> &[VsOutputAttributes] {
    // The count has three bits, so it is 7 at most.
    &regs.vs_output_attributes()[..regs.vs_output_total() as usize]
}
impl VsConfig {
    pub fn new(pica: &mut PicaState) -> Self {
        Self::from_regs(&pica.regs.internal, &mut pica.vs)
    }
    pub fn from_regs(regs: &RegsInternal, setup: &mut ShaderSetup) -> Self {
        let entry = regs.vs.main_offset();
        // The program as far as a run from its entry point can come, not all that its memory holds: what an earlier,
        // longer program left behind this one is none of this shader.
        let reached = setup.reached(entry);
        let (bool_mask, bool_values) = if Experiment::GenericVertexShaders.on() {
            (0, 0)
        } else {
            setup.bool_specialization(regs.vs.bool_uniforms() as u16, entry)
        };

        let mask = regs.vs.output_mask();
        let mut outputs = 0;
        let mut output_map = [16; 16];
        for (_, to) in output_map.iter_mut().enumerate().filter(|(register, _)| mask >> register & 1 != 0) {
            *to = outputs;
            outputs += 1;
        }
        Self {
            program_hash: reached.code_hash,
            swizzle_hash: reached.swizzle_hash,
            entry,
            outputs,
            output_map,
            bool_mask,
            bool_values,
            lighting_disable: regs.lighting.disable().into(),
            gs: GsConfig::from_regs(regs),
            ..Self::default()
        }
    }
}
/// What a vertex shader depends on besides the state of the PICA: the host and the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct VsExtra {
    pub clip_planes: bool,
    /// A geometry shader comes after it, so it hands on the outputs of the program as they are.
    pub geometry_shader: bool,
    pub accurate_mul: bool,
    /// Puts out a rotated normal and tangent instead of the quaternion: [`attribute::TANGENT`].
    pub tangent_basis: bool,
    /// Of each input register, from [`load`]. 0 counts as a float.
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
    /// Where the light is. For a directional light the direction to it, of length one, with the length it had in `w`:
    /// that is the same for every fragment, so it is worked out when the light is set.
    pub position: [f32; 4],
    /// Negated.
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
    /// Width and height of the host texture of each unit in x and y, for the level of detail and for looking up a
    /// shadow map, and one divided by them in z and w. The GLSL shaders ask the texture and do not declare it.
    pub texture_size: [[f32; 4]; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct VsUniforms {
    pub enable_clip1: u32,
    pub flip_viewport: u32,
    /// The depth mapping of the PICA, for [`attribute::W_DEPTH`].
    pub depth_scale: f32,
    pub depth_offset: f32,
    pub clip_coef: [f32; 4],
    /// Columns. Applied to the position in clip space.
    pub free_camera: [[f32; 4]; 4],
    /// Leaves out what is drawn without perspective, with w = 1.
    pub free_camera_skip_2d: u32,
    pub padding: [u32; 3],
    /// For a top screen shown at another shape than the console's 5:3: what the clip coordinates of a vertex are
    /// multiplied by, x and y for one with perspective, z (applied to y) for one without. w is half the height of the
    /// host's viewport, for moving the y of squeezed flat drawings to whole pixels of the host; 0 turns that off.
    /// Last, because only the shaders made for that have it.
    pub wide: [f32; 4],
}
/// Uniforms of the game's own vertex shader.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct VsPicaUniforms {
    pub bools: u32,
    pub padding: [u32; 3],
    pub ints: [[u32; 4]; 4],
    /// The 96 uniforms and then ones: what a read relative to an address register gives where it comes to no uniform. A
    /// shader then takes the lower of the index and 96, where it would compare and pick each component.
    pub floats: [[f32; 4]; 97],
}
impl VsPicaUniforms {
    pub fn new(setup: &ShaderSetup) -> Self {
        let uniforms = &setup.uniforms;
        let mut floats = [[1.0; 4]; 97];
        for (to, from) in floats.iter_mut().zip(&uniforms.f) {
            *to = from.map(crate::F24::get);
        }
        Self {
            bools: uniforms.b.iter().enumerate().fold(0, |bits, (i, &bool)| bits | u32::from(bool) << i),
            padding: [0; 3],
            ints: uniforms.i.map(|int| int.map(u32::from)),
            floats,
        }
    }
}
const _: () = {
    assert!(size_of::<FsUniforms>() == 0x560);
    assert!(size_of::<VsUniforms>() == 128);
    assert!(size_of::<VsPicaUniforms>() == 1632);
};
