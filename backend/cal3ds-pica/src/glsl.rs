// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: GLSL shader generators (fallback path and behaviour reference).
//!
//! GLSL generators. Vulkan uses them for what the SPIR-V generators leave out, through naga.

use crate::fs_config::FsConfig;
use crate::shader::ShaderSetup;
use crate::shader_gen::{GsConfig, Profile, VsConfig, VsExtra};

pub fn fragment(config: &FsConfig, custom_normal: bool, profile: &Profile) -> String {
    todo!("pica-glsl-gen")
}
/// `None` if the program cannot be written as structured code.
pub fn vertex(setup: &ShaderSetup, config: &VsConfig, extra: &VsExtra) -> Option<String> {
    todo!("pica-glsl-gen")
}
pub fn trivial_vertex(clip_planes: bool, wide: bool, tangent_basis: bool) -> String {
    todo!("pica-glsl-gen")
}
pub fn fixed_geometry(config: &GsConfig, clip_planes: bool) -> String {
    todo!("pica-glsl-gen")
}
