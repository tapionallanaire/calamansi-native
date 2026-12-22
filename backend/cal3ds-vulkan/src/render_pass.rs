// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-render-pass`: Render pass manager and tile load/store policies.
//!
//! Render passes: kept open over draws to the same target, clears that become load operations, and depth
//! that is not stored if nobody reads it.

use crate::texture_runtime::Framebuffer;
use crate::{Device, Gfx};
use ash::vk;
use cal3ds_api::PAddr;
use cal3ds_common::math::Rect;
use cal3ds_video::surface::PixelFormat;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub struct PassBegin {
    pub framebuffer: vk::Framebuffer,
    pub pass: vk::RenderPass,
    pub area: vk::Rect2D,
    pub clears: [vk::ClearValue; 2],
    pub clear_count: u32,
}
/// What a pass was made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PassKey {
    pub colour: PixelFormat,
    pub depth: PixelFormat,
    pub colour_load: vk::AttachmentLoadOp,
    pub depth_load: vk::AttachmentLoadOp,
    pub store_depth: bool,
    pub samples: u8,
    /// The draw reads the pixel it is drawn to.
    pub colour_input: bool,
}
impl PassKey {
    /// Loads and stores everything.
    pub fn new(colour: PixelFormat, depth: PixelFormat, samples: u8) -> Self {
        Self {
            colour,
            depth,
            colour_load: vk::AttachmentLoadOp::LOAD,
            depth_load: vk::AttachmentLoadOp::LOAD,
            store_depth: true,
            samples,
            colour_input: false,
        }
    }
}

/// A clear of a whole area that waits to become the load operation of the next pass.
pub struct DeferredClear {
    pub image: vk::Image,
    pub area: vk::Rect2D,
    pub value: vk::ClearValue,
    /// Does it as its own pass, if no pass takes it.
    pub carry_out: Box<dyn FnOnce(&mut Gfx) + Send>,
}

pub struct RenderPasses {
    _private: (),
}
impl RenderPasses {
    pub fn new(device: &Arc<Device>) -> Self {
        todo!("vulkan-render-pass")
    }
    /// Passes are made once and live as long as this. Any thread that builds pipelines may ask.
    pub fn get(&self, key: &PassKey) -> vk::RenderPass {
        todo!("vulkan-render-pass")
    }
    pub fn open_framebuffer(&self) -> Option<vk::Framebuffer> {
        todo!("vulkan-render-pass")
    }
    /// The next draw stays on the open target; depth it will write, for the store decision.
    pub fn note_draw_coming(&mut self, same_target: bool, depth: PAddr, overwrites_depth: bool, tests_depth: bool) {
        todo!("vulkan-render-pass")
    }
    pub fn note_draw_reads(&mut self, images: &[vk::Image]) {
        todo!("vulkan-render-pass")
    }
    /// Something reads a depth image: checks that its pass stored it.
    pub fn note_depth_read(&mut self, image: vk::Image, within: Option<vk::Rect2D>) {
        todo!("vulkan-render-pass")
    }
    pub fn depth_left_unstored(&self, image: vk::Image, within: Option<vk::Rect2D>) -> bool {
        todo!("vulkan-render-pass")
    }
    pub fn always_store_depth(&mut self, image: vk::Image) {
        todo!("vulkan-render-pass")
    }
    pub fn defers_clears(&self) -> bool {
        todo!("vulkan-render-pass")
    }
}

/// On `Gfx`, because the end of a pass records the held draws first.
impl Gfx {
    pub fn begin_pass(
        &mut self,
        target: &Framebuffer,
        area: Rect<u32>,
        overwrites_colour: bool,
        overwrites_depth: bool,
    ) {
        todo!("vulkan-render-pass")
    }
    pub fn begin_raw_pass(&mut self, begin: &PassBegin) {
        todo!("vulkan-render-pass")
    }
    pub fn end_pass(&mut self) {
        todo!("vulkan-render-pass")
    }
    pub fn defer_clear(&mut self, clear: DeferredClear) {
        todo!("vulkan-render-pass")
    }
    pub fn set_clear_deferral(&mut self, on: bool) {
        todo!("vulkan-render-pass")
    }
    pub fn color_input_barrier(&mut self) {
        todo!("vulkan-render-pass")
    }
    pub fn reset_passes(&mut self) {
        todo!("vulkan-render-pass")
    }
}
