// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-renderer`: RendererVulkan: screen composition, upscalers, layouts, screenshots.
//!
//! Composes the two screens into the window: layouts, 3D modes, scaling shaders, overlay cursor,
//! screenshots. Its shaders go to `shaders/`.

use crate::present::PresentWindow;
use crate::rasterizer::VulkanRasterizer;
use crate::shader_preset::ShaderPreset;
use cal3ds_api::gpu::Screenshot;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::pacing::Pacing;
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::files::UserDirs;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::{PicaState, Rasterizer};
use cal3ds_video::frame_liveness::FrameLiveness;
use cal3ds_video::frame_output::{EmulationTimes, FrameState};
use cal3ds_video::renderer::{FrameSource, Renderer};
use std::sync::Arc;
use std::time::Duration;

pub struct VulkanRenderer {
    rasterizer: VulkanRasterizer,
    windows: [Option<PresentWindow>; 2],
    preset: Option<ShaderPreset>,
    state: FrameState,
}
/// What the renderer is made from.
pub struct VulkanParts {
    pub memory: Arc<GuestMemory>,
    pub settings: Arc<Settings>,
    pub pacing: Arc<Pacing>,
    pub liveness: Arc<FrameLiveness>,
    pub dirs: Arc<UserDirs>,
    pub title_id: u64,
    /// `None` draws without showing anything.
    pub window: Option<NativeWindow>,
    pub driver: Option<Arc<libloading::Library>>,
}
impl VulkanRenderer {
    pub fn new(parts: VulkanParts) -> Result<Self, String> {
        todo!("vulkan-renderer")
    }
}
impl Renderer for VulkanRenderer {
    fn rasterizer(&mut self) -> &mut dyn Rasterizer {
        todo!("vulkan-renderer")
    }
    fn present(&mut self, memory: &GuestMemory, pica: &PicaState, source: &FrameSource) {
        todo!("vulkan-renderer")
    }
    fn skip_present(&mut self, source: &FrameSource) {
        todo!("vulkan-renderer")
    }
    fn end_frame(&mut self, vblank: u64, times: &EmulationTimes) {
        todo!("vulkan-renderer")
    }
    fn frame_state(&mut self) -> Option<&mut FrameState> {
        Some(&mut self.state)
    }
    fn set_window(&mut self, display: Display, window: Option<NativeWindow>) {
        todo!("vulkan-renderer")
    }
    fn resize(&mut self, display: Display, width: u32, height: u32, portrait: bool) {
        todo!("vulkan-renderer")
    }
    fn set_visible(&mut self, display: Display, visible: bool) {
        todo!("vulkan-renderer")
    }
    fn redraw(&mut self, display: Display) {
        todo!("vulkan-renderer")
    }
    fn screenshot(&mut self, width: u32, height: u32, done: Box<dyn FnOnce(Screenshot) + Send>) {
        todo!("vulkan-renderer")
    }
    fn set_frame_sink(&mut self, sink: Option<Box<dyn FnMut(Screenshot) + Send>>) {
        todo!("vulkan-renderer")
    }
    fn apply_settings(&mut self, settings: &Arc<Settings>) {
        todo!("vulkan-renderer")
    }
    fn refresh_period(&self) -> Duration {
        todo!("vulkan-renderer")
    }
    fn set_image_period(&mut self, period: Duration) {
        todo!("vulkan-renderer")
    }
    fn last_gpu_time(&self) -> Duration {
        todo!("vulkan-renderer")
    }
    fn want_gpu_time(&mut self, on: bool) {
        todo!("vulkan-renderer")
    }
    fn invalidate_pages(&mut self, pages: &[PAddr]) {
        todo!("vulkan-renderer")
    }
    fn wait_idle(&mut self) {
        todo!("vulkan-renderer")
    }
}
