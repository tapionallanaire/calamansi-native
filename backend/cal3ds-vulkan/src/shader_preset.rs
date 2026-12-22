// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-shader-preset`: RetroArch shader presets through librashader.
//!
//! RetroArch shader presets (`.slangp`), run by librashader. It is loaded if it is there, as in the C++.

use crate::Gfx;
use ash::vk;
use std::path::Path;

pub struct ShaderPreset {
    _private: (),
}
impl ShaderPreset {
    pub fn load(gfx: &mut Gfx, preset: &Path, format: vk::Format) -> Result<Self, String> {
        todo!("vulkan-shader-preset")
    }
    /// Pass and framebuffer that a screen (0 to 2) is drawn to before the preset runs.
    pub fn source(
        &mut self,
        gfx: &mut Gfx,
        screen: usize,
        width: u32,
        height: u32,
    ) -> (vk::RenderPass, vk::Framebuffer) {
        todo!("vulkan-shader-preset")
    }
    /// The result at output size.
    pub fn run(&mut self, gfx: &mut Gfx, screen: usize, width: u32, height: u32) -> Option<vk::ImageView> {
        todo!("vulkan-shader-preset")
    }
    pub fn end_frame(&mut self) {
        todo!("vulkan-shader-preset")
    }
}
