// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-disk-cache`: Shader and pipeline disk cache, vertex/fragment/geometry shader lookup.
//!
//! Finds or makes the shaders of a draw, and keeps shaders and pipelines on disk. The file format is a
//! new one with a version: files of the C++ emulator are not read.

use crate::Gfx;
use crate::pipelines::{Shader, StaticPipelineState, VertexLayout};
use cal3ds_common::files::UserDirs;
use cal3ds_pica::PicaState;
use cal3ds_pica::rasterizer::LoadProgress;
use cal3ds_pica::regs::RegsInternal;
use cal3ds_pica::shader_gen::Profile;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Clone)]
pub enum VertexShader {
    Ready(Arc<Shader>),
    /// Its source is made on a worker. Shade on the CPU, or leave the draw out.
    Pending,
    /// Shade on the CPU.
    Unusable,
}
/// What a draw adds to the registers for its fragment shader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FragmentOptions {
    pub custom_normal: bool,
    pub depth_from_viewport: bool,
    pub host_scissor: bool,
    pub color_unused: bool,
    pub rows_from_top: u32,
    /// Lighting tables that are 0, and those that are 1, everywhere.
    pub flat_zero: u32,
    pub flat_one: u32,
    /// Texture units that read the pixel being drawn.
    pub own_pixel: u32,
}

pub struct DiskCache {
    title_id: u64,
}
impl DiskCache {
    pub fn new(dirs: Arc<UserDirs>, title_id: u64, profile: Profile) -> Self {
        todo!("vulkan-shader-disk-cache")
    }
    /// Loads shaders and builds the pipelines that the game used before.
    pub fn load(&mut self, gfx: &mut Gfx, stop: &AtomicBool, progress: LoadProgress<'_>) {
        todo!("vulkan-shader-disk-cache")
    }
    pub fn vertex_shader(
        &mut self,
        pica: &mut PicaState,
        layout: &VertexLayout,
        wide: bool,
        in_background: bool,
    ) -> VertexShader {
        todo!("vulkan-shader-disk-cache")
    }
    pub fn fragment_shader(&mut self, regs: &RegsInternal, options: &FragmentOptions) -> Arc<Shader> {
        todo!("vulkan-shader-disk-cache")
    }
    /// `None` if the draw needs none.
    pub fn geometry_shader(&mut self, regs: &RegsInternal) -> Option<Arc<Shader>> {
        todo!("vulkan-shader-disk-cache")
    }
    pub fn trivial_vertex_shader(&mut self, wide: bool) -> Arc<Shader> {
        todo!("vulkan-shader-disk-cache")
    }
    pub fn note_pipeline(&mut self, state: &StaticPipelineState) {
        todo!("vulkan-shader-disk-cache")
    }
}
