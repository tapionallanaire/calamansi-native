// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-present`: Swapchain, present window and thread, Android front buffer.
//!
//! Shows frames through an Android `ASurfaceControl` front buffer, ahead of the compositor's queue.

use crate::Gfx;
use crate::present::Frame;
use cal3ds_api::Settings;
use cal3ds_video::frame_output::FramePacer;
use std::sync::Arc;

pub struct FrontBuffer {
    _private: (),
}
impl FrontBuffer {
    /// `None` where the platform or the display cannot.
    pub fn new(gfx: &Gfx, settings: &Settings) -> Option<Self> {
        todo!("vulkan-present")
    }
    /// `false` if this frame must go through the swapchain.
    pub fn present(&mut self, gfx: &mut Gfx, frame: &Frame, pacer: &Arc<FramePacer>) -> bool {
        todo!("vulkan-present")
    }
    pub fn hide(&mut self) {
        todo!("vulkan-present")
    }
}
/// Active and highest refresh rate of a display, from the Android activity.
pub fn set_display_rates(active: f32, highest: f32, secondary: bool) {
    todo!("vulkan-present")
}
