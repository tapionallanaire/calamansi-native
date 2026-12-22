// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-blit-helper`: Blit helper: format reinterpretation, relayout, depth copies, texture filters.
//!
//! Blits and conversions that need a shader. Its GLSL files go to `shaders/`, next to their SPIR-V.
//! All return `false` if this device or format cannot do it.

use crate::Gfx;
use crate::texture_runtime::Surface;
use ash::vk;
use cal3ds_api::settings::TextureFilter;
use cal3ds_video::surface::{BufferTextureCopy, TextureBlit, TextureCopy, TextureRelayout};

/// Conversions between formats that share memory in the console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversion {
    D24S8ToRgba8,
    D16ToRg8,
    Rg8ToD16,
    Rgba8ToD24S8,
    Rgba4ToRgb5A1,
}

pub struct BlitHelper {
    _private: (),
}
impl BlitHelper {
    pub fn new(gfx: &mut Gfx) -> Self {
        todo!("vulkan-blit-helper")
    }
    /// Scales an upload with one of the texture filters, from the base to the scaled image.
    pub fn filter(&mut self, gfx: &mut Gfx, surface: &mut Surface, filter: TextureFilter, blit: &TextureBlit) -> bool {
        todo!("vulkan-blit-helper")
    }
    pub fn blit_depth_stencil(
        &mut self,
        gfx: &mut Gfx,
        from: &mut Surface,
        to: &mut Surface,
        blit: &TextureBlit,
    ) -> bool {
        todo!("vulkan-blit-helper")
    }
    pub fn convert(
        &mut self,
        gfx: &mut Gfx,
        conversion: Conversion,
        from: &mut Surface,
        to: &mut Surface,
        copy: &TextureCopy,
    ) -> bool {
        todo!("vulkan-blit-helper")
    }
    pub fn relayout(
        &mut self,
        gfx: &mut Gfx,
        from: &mut Surface,
        to: &mut Surface,
        relayout: &TextureRelayout,
    ) -> bool {
        todo!("vulkan-blit-helper")
    }
    pub fn depth_to_buffer(
        &mut self,
        gfx: &mut Gfx,
        from: &mut Surface,
        to: vk::Buffer,
        copy: &BufferTextureCopy,
    ) -> bool {
        todo!("vulkan-blit-helper")
    }
    /// Multisampled to scaled image.
    pub fn resolve(&mut self, gfx: &mut Gfx, surface: &mut Surface) {
        todo!("vulkan-blit-helper")
    }
}
