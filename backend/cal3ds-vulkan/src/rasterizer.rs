// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-rasterizer`: RasterizerVulkan: draw orchestration, vertex paths, texture sync, accelerated transfers.
//!
//! Draws. The optional tricks are in `clear_substitution`, `depth_first`, `list_results` and `stand_in`.

use crate::list_results::KeptResults;
use crate::pipelines::PipelineCache;
use crate::stand_in::StandIn;
use crate::texture_runtime::TextureRuntime;
use ash::vk;
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::Rect;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::PicaState;
use cal3ds_pica::accelerated::UniformSync;
use cal3ds_pica::rasterizer::{DrawHints, LeftOutDraw, ListResults, LoadProgress, Rasterizer};
use cal3ds_pica::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig};
use cal3ds_pica::shader::OutputVertex;
use cal3ds_video::RasterizerCache;
use cal3ds_video::frame_liveness::FrameLiveness;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A picture for the screen: part of a cached surface, or an image uploaded from memory.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScreenImage {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub texcoords: Rect<f32>,
    pub upright: bool,
}

pub struct VulkanRasterizer {
    pub runtime: TextureRuntime,
    pub cache: RasterizerCache<TextureRuntime>,
    pub pipelines: PipelineCache,
    pub uniforms: UniformSync,
    pub stand_in: Option<StandIn>,
    pub results: KeptResults,
    memory: Arc<GuestMemory>,
}
impl VulkanRasterizer {
    pub fn new(
        runtime: TextureRuntime,
        memory: Arc<GuestMemory>,
        liveness: Arc<FrameLiveness>,
        dirs: Arc<UserDirs>,
        settings: &Arc<Settings>,
        title_id: u64,
    ) -> Self {
        todo!("vulkan-rasterizer")
    }
    /// The surface that has the framebuffer. `None` if only memory has it.
    pub fn screen_image(&mut self, config: &FramebufferConfig, addr: PAddr, stride: u32) -> Option<ScreenImage> {
        todo!("vulkan-rasterizer")
    }
    pub fn tick_frame(&mut self, screens: &[FramebufferConfig; 2]) {
        todo!("vulkan-rasterizer")
    }
}
impl Rasterizer for VulkanRasterizer {
    fn draw_accelerated(&mut self, pica: &mut PicaState, indexed: bool, hints: &DrawHints) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn draw_triangles(&mut self, pica: &mut PicaState, triangles: &[OutputVertex], hints: &DrawHints) {
        todo!("vulkan-rasterizer")
    }
    fn fill(&mut self, config: &MemoryFillConfig) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn display_transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn texture_copy(&mut self, config: &DisplayTransferConfig) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn flush(&mut self, addr: PAddr, len: u32) {
        todo!("vulkan-rasterizer")
    }
    fn invalidate(&mut self, addr: PAddr, len: u32) {
        todo!("vulkan-rasterizer")
    }
    fn flush_and_invalidate(&mut self, addr: PAddr, len: u32) {
        todo!("vulkan-rasterizer")
    }
    fn write_back_for_check(&mut self, addr: PAddr, len: u32) {
        todo!("vulkan-rasterizer")
    }
    fn flush_all(&mut self) {
        todo!("vulkan-rasterizer")
    }
    fn clear_all(&mut self, flush: bool) {
        todo!("vulkan-rasterizer")
    }
    fn submit_pending(&mut self) {
        todo!("vulkan-rasterizer")
    }
    fn is_upscaled(&self) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn reset_heuristics(&mut self) {
        todo!("vulkan-rasterizer")
    }
    fn wants_depth_resets(&self, stencil_too: bool) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn partly_left_out(&self) -> Option<(PAddr, PAddr)> {
        todo!("vulkan-rasterizer")
    }
    fn holds_newer(&self, addr: PAddr, len: u32) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn take_left_out_draw(&mut self) -> Option<LeftOutDraw> {
        todo!("vulkan-rasterizer")
    }
    fn draws_not_drawn(&self) -> u64 {
        todo!("vulkan-rasterizer")
    }
    fn list_results(&mut self) -> Option<&mut dyn ListResults> {
        todo!("vulkan-rasterizer")
    }
    fn load_disk_resources(&mut self, stop: &AtomicBool, progress: LoadProgress<'_>) {
        todo!("vulkan-rasterizer")
    }
    fn switch_disk_resources(&mut self, title_id: u64) {
        todo!("vulkan-rasterizer")
    }
    fn disk_resources_load_crashed(&self, title_id: u64) -> bool {
        todo!("vulkan-rasterizer")
    }
    fn set_free_camera(&mut self, matrix: &[f32; 16], skip_2d: bool) {
        todo!("vulkan-rasterizer")
    }
    fn set_accurate_mul(&mut self, on: bool) {
        todo!("vulkan-rasterizer")
    }
    fn apply_settings(&mut self, settings: &Settings) {
        todo!("vulkan-rasterizer")
    }
}
