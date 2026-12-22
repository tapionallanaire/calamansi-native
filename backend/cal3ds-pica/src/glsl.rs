// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: GLSL shader generators (fallback path and behaviour reference).
//!
//! GLSL generators. Vulkan uses them for what the SPIR-V generators leave out. The sources are for `#version 450`
//! with the rules of Vulkan. They do not begin with that line: whoever compiles them puts it in front.
//!
//! - `fragment` writes the shader of a [`FsConfig`], with the fixed texts in `helpers`.
//! - `program` writes a game's vertex program.
//! - `stage` writes what goes around it, and the two shaders that have no program.
//!
//! Only what the C++ writes for Vulkan is here. Its variants for OpenGL went with that renderer. Beyond that it
//! differs in these points:
//!
//! - A loop inside of another gives the outer one its counter back, as in the interpreter, the JIT and the SPIR-V
//!   generator.
//! - The control flow comes from the analysis of the SPIR-V generator, which mends mistakes that both generators of
//!   the C++ have: a program could run on past the end of a called piece if one of its jumps leaves that piece, and a
//!   piece lost its jumps if it was part of another one.
//! - A piece counts as one that jumps back only for jumps of its own. The C++ also counts those of the blocks inside of
//!   it, which are functions of their own, and then writes a loop around a switch where none is needed.
//! - The check that keeps `rcp` and `rsq` from an infinite result is left out with the assignment it is for. In the C++
//!   it stays if nothing is written, and then decides about the next instruction.
//! - A procedural texture never asks for the level behind the last one, and one with a filter that does not exist is
//!   zero. The first reads past a table in the C++, the second is no valid GLSL there.
//! - The logic operation `COPY_INVERTED` leaves the colour as it is, as in the SPIR-V generator. The C++ writes
//!   `~color`, which GLSL does not have for floats, so such a shader was never made.
//! - A geometry shader without outputs has an array of one. In the C++ it has none, which GLSL does not have either.

use crate::fs_config::FsConfig;
use crate::shader::ShaderSetup;
use crate::shader_gen::{GsConfig, Profile, VsConfig, VsExtra};

// The analysis is private to the SPIR-V generator. Once that lends it out, this is a `use`.
#[path = "vs_spirv/control_flow.rs"]
mod control_flow;
mod fragment;
mod helpers;
mod program;
mod stage;
#[cfg(test)]
mod tests;

/// Appends formatted text to a `String`.
macro_rules! put {
    ($out:expr, $($text:tt)*) => {
        std::fmt::Write::write_fmt(&mut $out, format_args!($($text)*)).expect("a string takes everything")
    };
}
use put;

const SEPARATE_SHADERS: &str = "#extension GL_ARB_separate_shader_objects : enable\n";

/// `custom_normal`: the normals come from a texture of the user's texture pack, at binding 1 of set 2.
pub fn fragment(config: &FsConfig, custom_normal: bool, profile: &Profile) -> String {
    fragment::generate(config, custom_normal, profile)
}
/// `None` if the program cannot be written as structured code.
pub fn vertex(setup: &ShaderSetup, config: &VsConfig, extra: &VsExtra) -> Option<String> {
    stage::vertex(setup, config, extra)
        .inspect_err(|error| log::info!(target: "HW.GPU", "Shader decompilation failed: {error}"))
        .ok()
}
/// Passes [`crate::OutputVertex`] on: for vertices shaded by the CPU.
pub fn trivial_vertex(clip_planes: bool, wide: bool, tangent_basis: bool) -> String {
    stage::trivial_vertex(clip_planes, wide, tangent_basis)
}
/// Turns the quaternions of a triangle to the side of the first one. It goes with a [`vertex`] shader made for a
/// geometry shader.
pub fn fixed_geometry(config: &GsConfig, clip_planes: bool) -> String {
    stage::fixed_geometry(config, clip_planes)
}
