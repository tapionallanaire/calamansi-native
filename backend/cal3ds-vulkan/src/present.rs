// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: Swapchain, present window and thread, Android front buffer.
//!
//! Swapchain and the thread that presents.

use crate::Gfx;
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_api::host::{Display, NativeWindow};
use cal3ds_api::pacing::Pacing;
use std::sync::Arc;
use std::time::Duration;

/// Where the renderer draws: a swapchain image, or an image of our own that is copied to it.
pub struct Frame {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub framebuffer: vk::Framebuffer,
    pub pass: vk::RenderPass,
    pub extent: vk::Extent2D,
    /// Turns the picture by this many quarters, so that the display controller need not.
    pub pre_rotation: u32,
    pub index: usize,
}

pub struct PresentWindow {
    _private: (),
}
impl PresentWindow {
    pub fn new(
        gfx: &mut Gfx,
        display: Display,
        window: NativeWindow,
        settings: &Arc<Settings>,
        pacing: Arc<Pacing>,
    ) -> Result<Self, vk::Result> {
        todo!("vulkan-present")
    }
    pub fn resize(&mut self, width: u32, height: u32) {
        todo!("vulkan-present")
    }
    /// Blocks while every frame is in use. `None` if the window cannot show anything now.
    pub fn acquire(&mut self, gfx: &mut Gfx) -> Option<Frame> {
        todo!("vulkan-present")
    }
    pub fn present(&mut self, gfx: &mut Gfx, frame: Frame, vblank: u64) {
        todo!("vulkan-present")
    }
    pub fn wait_idle(&mut self) {
        todo!("vulkan-present")
    }
    pub fn extent(&self) -> vk::Extent2D {
        todo!("vulkan-present")
    }
    pub fn format(&self) -> vk::Format {
        todo!("vulkan-present")
    }
    pub fn image_count(&self) -> u32 {
        todo!("vulkan-present")
    }
    pub fn refresh_period(&self) -> Duration {
        todo!("vulkan-present")
    }
    pub fn set_image_period(&mut self, period: Duration) {
        todo!("vulkan-present")
    }
    /// Draws at this many output pixels per console pixel and lets the display scale it up.
    pub fn set_native_scale(&mut self, scale: f32) {
        todo!("vulkan-present")
    }
}
impl Drop for PresentWindow {
    fn drop(&mut self) {
        todo!("vulkan-present")
    }
}
