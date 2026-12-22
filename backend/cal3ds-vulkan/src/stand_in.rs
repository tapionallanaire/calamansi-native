// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-stand-in`: Stand-in uber-shader drawn while the real pipeline builds.
//!
//! One large shader that draws any fragment configuration from uniforms, while the real one is built.

use crate::Gfx;
use crate::disk_cache::FragmentOptions;
use crate::pipelines::Shader;
use bytemuck::{Pod, Zeroable};
use cal3ds_pica::fs_config::FsConfig;
use cal3ds_pica::shader_gen::FsUniforms;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct StandInStage {
    pub inputs: [[i32; 4]; 4],
    pub color_sign: [f32; 4],
    pub color_add: [f32; 4],
    pub alpha_sign: [f32; 4],
    pub alpha_add: [f32; 4],
}
/// Uniform block after [`FsUniforms`]. The layout is that of `shaders/stand_in.frag`.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct StandInConfig {
    pub frame: [i32; 4],
    pub units: [[i32; 4]; 3],
    pub lighting: [i32; 4],
    pub shadow: [i32; 4],
    pub luts: [[i32; 4]; 7],
    pub lut_values: [[f32; 4]; 7],
    pub lights: [[i32; 4]; 8],
    pub stage_count: [i32; 4],
    pub stages: [StandInStage; 6],
    pub proctex0: [i32; 4],
    pub proctex1: [i32; 4],
    pub proctex2: [f32; 4],
    pub blend: [i32; 4],
}
const _: () = assert!(size_of::<StandInConfig>() == 1296);

#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct StandInUniforms {
    pub fs: FsUniforms,
    pub config: StandInConfig,
}

pub const VARIANTS: u32 = 26;
/// Uniforms and shader variant for a configuration. `Err` says what the stand-in does not know.
pub fn configure(
    config: &FsConfig,
    options: &FragmentOptions,
    unit0_type: u32,
    rate_log2: u32,
) -> Result<(StandInConfig, u32), &'static str> {
    todo!("vulkan-stand-in")
}

pub struct StandIn {
    /// Time of shading vertices on the CPU that is left in this frame.
    pub cpu_budget: Duration,
}
impl StandIn {
    pub fn new(gfx: &mut Gfx, fast: bool) -> Self {
        todo!("vulkan-stand-in")
    }
    pub fn shader(&self, variant: u32) -> Arc<Shader> {
        todo!("vulkan-stand-in")
    }
    /// Builds the pipelines for the usual render states before they are needed.
    pub fn warm(&mut self, gfx: &mut Gfx, rate_log2: u32, wide: bool) {
        todo!("vulkan-stand-in")
    }
    /// Whether this draw's vertices may be shaded on the CPU, so that no vertex shader is missing.
    pub fn shades_on_cpu(&mut self, vertices: u32) -> bool {
        todo!("vulkan-stand-in")
    }
    pub fn end_frame(&mut self) {
        todo!("vulkan-stand-in")
    }
}
