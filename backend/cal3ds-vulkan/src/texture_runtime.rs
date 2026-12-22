// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: Texture runtime: images, surfaces, framebuffers, samplers, uploads, copies and blits.
//!
//! Images of cached surfaces, and the copies and blits between them. Implements the cache's `Runtime`.

use crate::blit_helper::BlitHelper;
use crate::{Device, Gfx};
use ash::vk;
use cal3ds_api::Settings;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_video::custom_textures::{CustomFormat, Material};
use cal3ds_video::runtime::{CachedSurface, Runtime, Staging};
use cal3ds_video::surface::{
    BufferTextureCopy, FramebufferParams, SamplerParams, SurfaceBase, SurfaceParams, TextureBlit, TextureClear,
    TextureCopy, TextureRelayout,
};
use std::sync::Arc;

/// Which image of a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Slot {
    /// The scaled one if there is one, else the base.
    Current,
    Base,
    Scaled,
    MultiSampled,
    Custom,
    /// A copy of the render target, for draws that read it.
    Copy,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum View {
    Sample,
    Mip0,
    Storage,
    Depth,
    Stencil,
    /// Alpha reads as 1.
    Opaque,
}

pub struct Surface {
    base: SurfaceBase,
}
impl Surface {
    pub fn image(&self, slot: Slot) -> vk::Image {
        todo!("vulkan-texture-runtime")
    }
    /// Made when it is first asked for.
    pub fn view(&mut self, device: &Device, view: View, slot: Slot) -> vk::ImageView {
        todo!("vulkan-texture-runtime")
    }
    pub fn framebuffer(&mut self, gfx: &mut Gfx) -> vk::Framebuffer {
        todo!("vulkan-texture-runtime")
    }
    pub fn aspect(&self) -> vk::ImageAspectFlags {
        todo!("vulkan-texture-runtime")
    }
    pub fn access(&self) -> vk::AccessFlags {
        todo!("vulkan-texture-runtime")
    }
    pub fn stages(&self) -> vk::PipelineStageFlags {
        todo!("vulkan-texture-runtime")
    }
    pub fn note_storage_use(&mut self) {
        todo!("vulkan-texture-runtime")
    }
    pub fn note_stencil_use(&mut self) {
        todo!("vulkan-texture-runtime")
    }
}
impl CachedSurface for Surface {
    fn base(&self) -> &SurfaceBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut SurfaceBase {
        &mut self.base
    }
    fn internal_bytes_per_pixel(&self) -> u32 {
        todo!("vulkan-texture-runtime")
    }
}

pub struct Sampler {
    pub handle: vk::Sampler,
}
pub struct Framebuffer {
    pub params: FramebufferParams,
    pub handle: vk::Framebuffer,
    pub pass: crate::render_pass::PassKey,
    pub images: [vk::Image; 2],
    pub views: [vk::ImageView; 2],
    pub width: u32,
    pub height: u32,
    pub scale: ResolutionScale,
}

/// Owns `Gfx`; see the crate's documentation.
pub struct TextureRuntime {
    /// First, because it waits for the GPU when it is dropped, and the GPU may be using the rest.
    pub gfx: Gfx,
    pub blits: BlitHelper,
}
impl TextureRuntime {
    pub fn new(gfx: Gfx, settings: &Arc<Settings>, frames: u32) -> Self {
        todo!("vulkan-texture-runtime")
    }
    pub fn apply_settings(&mut self, settings: &Arc<Settings>) {
        todo!("vulkan-texture-runtime")
    }
    /// The screen can sample the source of a held blit instead of its result. Gives the view and the part.
    pub fn shown_through_blit(&mut self, surface: &Surface, rect: &Rect<u32>) -> Option<(vk::ImageView, Rect<u32>)> {
        todo!("vulkan-texture-runtime")
    }
    /// A view of a surface that is drawn at a higher scale, averaged for a draw at the console's.
    pub fn averaged_view(&mut self, surface: &mut Surface) -> Option<vk::ImageView> {
        todo!("vulkan-texture-runtime")
    }
}
impl Runtime for TextureRuntime {
    type Surface = Surface;
    type Sampler = Sampler;
    type Framebuffer = Framebuffer;

    fn create_surface(&mut self, params: &SurfaceParams, flags: u32) -> Self::Surface {
        todo!("vulkan-texture-runtime")
    }
    fn create_custom_surface(&mut self, like: &SurfaceBase, material: &Arc<Material>) -> Self::Surface {
        todo!("vulkan-texture-runtime")
    }
    fn retire(&mut self, surface: Self::Surface) {
        todo!("vulkan-texture-runtime")
    }
    fn retire_framebuffer(&mut self, framebuffer: Self::Framebuffer) {
        todo!("vulkan-texture-runtime")
    }
    fn free_retired(&mut self) {
        todo!("vulkan-texture-runtime")
    }
    fn create_sampler(&mut self, params: &SamplerParams) -> Self::Sampler {
        todo!("vulkan-texture-runtime")
    }
    fn create_framebuffer(
        &mut self,
        params: &FramebufferParams,
        colour: Option<&mut Self::Surface>,
        depth: Option<&mut Self::Surface>,
    ) -> Self::Framebuffer {
        todo!("vulkan-texture-runtime")
    }
    fn framebuffer_params<'a>(&self, framebuffer: &'a Self::Framebuffer) -> &'a FramebufferParams {
        todo!("vulkan-texture-runtime")
    }
    fn resource_tick(&self) -> u64 {
        todo!("vulkan-texture-runtime")
    }
    fn resource_free_tick(&self) -> u64 {
        todo!("vulkan-texture-runtime")
    }
    fn submit(&mut self) {
        todo!("vulkan-texture-runtime")
    }
    fn find_staging(&mut self, size: u32, upload: bool) -> Staging {
        todo!("vulkan-texture-runtime")
    }
    fn staging(&mut self, staging: Staging) -> &mut [u8] {
        todo!("vulkan-texture-runtime")
    }
    fn invalidate_staging(&mut self, staging: Staging) {
        todo!("vulkan-texture-runtime")
    }
    fn upload(&mut self, surface: &mut Self::Surface, copy: &BufferTextureCopy, from: Staging) {
        todo!("vulkan-texture-runtime")
    }
    fn upload_custom(&mut self, surface: &mut Self::Surface, material: &Material, level: u32) {
        todo!("vulkan-texture-runtime")
    }
    fn download(&mut self, surface: &mut Self::Surface, copy: &BufferTextureCopy, to: Staging, wait: bool) {
        todo!("vulkan-texture-runtime")
    }
    fn scale_up(&mut self, surface: &mut Self::Surface, scale: ResolutionScale, samples: u8) {
        todo!("vulkan-texture-runtime")
    }
    fn clear(&mut self, surface: &mut Self::Surface, clear: &TextureClear) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn copy(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copies: &[TextureCopy]) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn copy_within(&mut self, surface: &mut Self::Surface, copies: &[TextureCopy]) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn blit(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, blit: &TextureBlit) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn blit_within(&mut self, surface: &mut Self::Surface, blit: &TextureBlit) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn reinterpret(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copy: &TextureCopy) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn relayout(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, relayout: &TextureRelayout) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn can_relayout(&self, from: &Self::Surface, to: &Self::Surface) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn copy_when_used(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copy: &TextureCopy) {
        todo!("vulkan-texture-runtime")
    }
    fn generate_mipmaps(&mut self, surface: &mut Self::Surface) {
        todo!("vulkan-texture-runtime")
    }
    fn needs_conversion(&self, surface: &Self::Surface) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn supports_half_scale_targets(&self) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn supports_custom_format(&self, format: CustomFormat) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn has_pending_blits(&self) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn carry_out_blits_into(&mut self, surface: &mut Self::Surface) {
        todo!("vulkan-texture-runtime")
    }
    fn carry_out_blits_from(&mut self, surface: &mut Self::Surface) {
        todo!("vulkan-texture-runtime")
    }
    fn note_overwritten(&mut self, surface: &mut Self::Surface, area: &Rect<u32>) {
        todo!("vulkan-texture-runtime")
    }
    fn note_removed(&mut self, surface: &mut Self::Surface) {
        todo!("vulkan-texture-runtime")
    }
    fn still_needed(&mut self, surface: &mut Self::Surface) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn may_take_over_now(&self, surface: &Self::Surface) -> bool {
        todo!("vulkan-texture-runtime")
    }
    fn note_read(&mut self, surface: &Self::Surface, within: Option<&Rect<u32>>) {
        todo!("vulkan-texture-runtime")
    }
    fn begin_scope(&mut self, name: impl FnOnce() -> String) {
        todo!("vulkan-texture-runtime")
    }
    fn end_scope(&mut self) {
        todo!("vulkan-texture-runtime")
    }
}
