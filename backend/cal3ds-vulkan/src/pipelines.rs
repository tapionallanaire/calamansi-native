// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-pipelines`: Graphics pipelines, pipeline cache, build workers, shader compile helper.
//!
//! Shaders and graphics pipelines, built on worker threads.

mod glsl;
mod spirv;

use crate::Gfx;
use crate::device::Device;
use crate::disk_cache::DiskCache;
use crate::render_pass::PassKey;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::Settings;
use cal3ds_common::files::UserDirs;
use cal3ds_pica::rasterizer::LoadProgress;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// State that is part of a pipeline. Registers' values, not Vulkan's, so that it can go to disk.
/// Its bytes are the key, hence `Pod`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct StaticPipelineState {
    /// Hashes of vertex, geometry and fragment shader. 0 for none.
    pub shaders: [u64; 3],
    /// `cal3ds_video::surface::PixelFormat` of colour and depth.
    pub attachments: [u32; 2],
    /// Topology 0..2, cull mode 4..6, flipped viewport 6.
    pub rasterization: u32,
    /// `DepthStencilState` of the C++.
    pub depth_stencil: u32,
    pub blend_enable: u32,
    pub color_write_mask: u32,
    pub logic_op: u32,
    /// Factors and equations, with a bit each for emulated colour and alpha blending.
    pub blend: u32,
    pub vertex: VertexLayout,
    pub samples: u32,
    pub colour_input: u32,
    /// 0, so that there are no bytes without a value.
    pub padding: u32,
}
/// State that is set in the command buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DynamicState {
    pub blend_color: u32,
    pub stencil_reference: u8,
    pub stencil_compare_mask: u8,
    pub stencil_write_mask: u8,
    pub viewport: [f32; 4],
    pub scissor: [i32; 4],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct VertexLayout {
    pub bindings: [u16; 13],
    pub binding_count: u8,
    pub attribute_count: u8,
    /// Binding 0..4, location 4..8, type 8..11, size 11..14, offset 14..25.
    pub attributes: [u32; 16],
}

/// Ready once `module` is set; `Err` if it did not compile.
pub struct Shader {
    pub hash: u64,
    pub stage: vk::ShaderStageFlags,
    module: std::sync::OnceLock<Result<vk::ShaderModule, String>>,
}
impl Shader {
    pub fn is_ready(&self) -> bool {
        self.module.get().is_some()
    }
}
pub struct Pipeline {
    pub state: StaticPipelineState,
    handle: std::sync::OnceLock<Option<vk::Pipeline>>,
}
impl Pipeline {
    pub fn is_ready(&self) -> bool {
        self.handle.get().is_some()
    }
}

/// How long the caller can wait for a pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildFor {
    /// A draw that must show: builds on this thread if no worker has begun.
    WaitingDraw,
    /// A draw that can be left out or shown by the stand-in.
    Draw,
    Background,
}

/// Sets and dynamic offsets of a draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bindings {
    pub sets: [vk::DescriptorSet; 3],
    pub offsets: [u32; 3],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum SetKind {
    Buffer,
    Texture,
    Utility,
}

pub struct PipelineCache {
    pub disk: DiskCache,
    pub bindings: Bindings,
}
impl PipelineCache {
    pub fn new(gfx: &mut Gfx, dirs: Arc<UserDirs>, settings: &Arc<Settings>, title_id: u64) -> Self {
        todo!("vulkan-pipelines")
    }
    pub fn load(&mut self, gfx: &mut Gfx, stop: &AtomicBool, progress: LoadProgress<'_>) {
        todo!("vulkan-pipelines")
    }
    pub fn switch_title(&mut self, gfx: &mut Gfx, title_id: u64) {
        todo!("vulkan-pipelines")
    }
    /// The driver crashed while it read this title's cache the last time.
    pub fn load_crashed(&self, title_id: u64) -> bool {
        todo!("vulkan-pipelines")
    }
    pub fn acquire_set(&mut self, kind: SetKind) -> vk::DescriptorSet {
        todo!("vulkan-pipelines")
    }
    /// `None` while it is being built.
    pub fn find(
        &mut self,
        gfx: &mut Gfx,
        state: &StaticPipelineState,
        pass: &PassKey,
        build: BuildFor,
    ) -> Option<Arc<Pipeline>> {
        todo!("vulkan-pipelines")
    }
    pub fn bind(&mut self, gfx: &mut Gfx, pipeline: &Arc<Pipeline>, dynamic: &DynamicState, bindings: &Bindings) {
        todo!("vulkan-pipelines")
    }
    /// From SPIR-V of the generators or of the disk cache.
    pub fn shader(&mut self, hash: u64, stage: vk::ShaderStageFlags, spirv: Vec<u32>) -> Arc<Shader> {
        todo!("vulkan-pipelines")
    }
    /// The source is made on the worker as well.
    pub fn shader_in_background(
        &mut self,
        hash: u64,
        stage: vk::ShaderStageFlags,
        generate: Box<dyn FnOnce() -> Option<Vec<u32>> + Send>,
    ) -> Arc<Shader> {
        todo!("vulkan-pipelines")
    }
}
/// Compiles GLSL on the device: fragment shaders that the SPIR-V generator leaves out, and the user's
/// post-processing shaders. Our own shaders are compiled before the build; see `shaders/README.md`.
///
/// naga has no combined image samplers, so `sampler2D` uniforms are rewritten to a texture and a sampler
/// at the same binding. Vulkan lets both read one combined descriptor.
pub fn compile_glsl(source: &str, stage: vk::ShaderStageFlags, defines: &[(&str, &str)]) -> Result<Vec<u32>, String> {
    glsl::compile(source, stage, defines)
}
pub fn shader_module(device: &Device, spirv: &[u32]) -> Result<vk::ShaderModule, vk::Result> {
    todo!("vulkan-pipelines")
}
