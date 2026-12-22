// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: VS/GS shader configs, uniform blocks and SPIR-V vertex and geometry generation.
//!
//! SPIR-V vertex and geometry shaders, written with `rspirv`.

use crate::shader::ShaderSetup;
use crate::shader_gen::{GsConfig, VsConfig, VsExtra};

/// The game's shader. `None` if it uses something that only the GLSL path or the CPU can do.
pub fn vertex(setup: &ShaderSetup, config: &VsConfig, extra: &VsExtra) -> Option<Vec<u32>> {
    todo!("pica-vs-spirv")
}
/// Passes [`crate::OutputVertex`] on.
pub fn trivial_vertex(clip_planes: bool, wide: bool, tangent_basis: bool) -> Vec<u32> {
    todo!("pica-vs-spirv")
}
/// Fixes the quaternions of a triangle.
pub fn fixed_geometry(config: &GsConfig, clip_planes: bool) -> Vec<u32> {
    todo!("pica-vs-spirv")
}
