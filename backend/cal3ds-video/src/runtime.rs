// SPDX-License-Identifier: GPL-3.0-or-later
//! What the surface cache needs of a graphics API. Contract of wave 0, from the C++ `TextureRuntime`,
//! `Surface`, `Sampler` and `Framebuffer`; `cal3ds-vulkan` implements it.
//!
//! Three things differ from the C++, where a surface keeps a reference to its runtime:
//! - Surface operations are methods of the runtime and take the surface.
//! - Operations on two surfaces take both by `&mut`; the cache gets them with `SlotVector::pair_mut`.
//! - A surface that goes away is given to `retire`. Its images live until the GPU is done with them, and
//!   held blits name surfaces by `serial`, not by reference.

use crate::custom_textures::Material;
use crate::surface::{
    BufferTextureCopy, FramebufferParams, SamplerParams, SurfaceBase, SurfaceParams, TextureBlit, TextureClear,
    TextureCopy, TextureRelayout,
};
use cal3ds_common::math::{Rect, ResolutionScale};
use std::sync::Arc;

/// Host memory for an upload or a download. Access it through the runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Staging {
    pub offset: u64,
    pub size: u32,
}

/// Host side of one cached surface.
pub trait CachedSurface {
    fn base(&self) -> &SurfaceBase;
    fn base_mut(&mut self) -> &mut SurfaceBase;
    /// Bytes per pixel in staging memory; differs from the guest's where the host has no such format.
    fn internal_bytes_per_pixel(&self) -> u32;
}

pub trait Runtime {
    type Surface: CachedSurface;
    type Sampler;
    /// Attachments of a draw. Its `params` name the surfaces.
    type Framebuffer;

    /// `flags` of [`SurfaceBase`]: `SHADOW_SOURCE` decides on the format and the uses of the image.
    fn create_surface(&mut self, params: &SurfaceParams, flags: u32) -> Self::Surface;
    /// The same guest surface with the images of a texture pack.
    fn create_custom_surface(&mut self, like: &SurfaceBase, material: &Arc<Material>) -> Self::Surface;
    /// Drops the surface once the GPU no longer reads it. Held blits into it are dropped as well.
    fn retire(&mut self, surface: Self::Surface);
    /// The same for a framebuffer: the GPU may still be drawing into it.
    fn retire_framebuffer(&mut self, framebuffer: Self::Framebuffer);
    fn free_retired(&mut self);
    fn create_sampler(&mut self, params: &SamplerParams) -> Self::Sampler;
    fn create_framebuffer(
        &mut self,
        params: &FramebufferParams,
        colour: Option<&mut Self::Surface>,
        depth: Option<&mut Self::Surface>,
    ) -> Self::Framebuffer;
    fn framebuffer_params<'a>(&self, framebuffer: &'a Self::Framebuffer) -> &'a FramebufferParams;

    /// Tick of the work recorded now, and the last tick that is done.
    fn resource_tick(&self) -> u64;
    fn resource_free_tick(&self) -> u64;
    /// Sends what is recorded to the GPU (`Finish` of the C++). Does not wait for it.
    fn submit(&mut self);

    fn find_staging(&mut self, size: u32, upload: bool) -> Staging;
    fn staging(&mut self, staging: Staging) -> &mut [u8];
    /// Before the CPU reads a download.
    fn invalidate_staging(&mut self, staging: Staging);

    fn upload(&mut self, surface: &mut Self::Surface, copy: &BufferTextureCopy, from: Staging);
    fn upload_custom(&mut self, surface: &mut Self::Surface, material: &Material, level: u32);
    /// With `wait` the data is there on return; otherwise at the tick of the recorded work.
    fn download(&mut self, surface: &mut Self::Surface, copy: &BufferTextureCopy, to: Staging, wait: bool);
    /// Gives the surface larger images with the contents of the ones it has. Sets `scale.scale` and `samples` of its
    /// parameters, and counts `image_generation`.
    fn scale_up(&mut self, surface: &mut Self::Surface, scale: ResolutionScale, samples: u8);

    /// These return `false` if the runtime cannot do it and the cache must go through memory.
    fn clear(&mut self, surface: &mut Self::Surface, clear: &TextureClear) -> bool;
    fn copy(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copies: &[TextureCopy]) -> bool;
    fn copy_within(&mut self, surface: &mut Self::Surface, copies: &[TextureCopy]) -> bool;
    fn blit(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, blit: &TextureBlit) -> bool;
    /// Between two levels of one surface.
    fn blit_within(&mut self, surface: &mut Self::Surface, blit: &TextureBlit) -> bool;
    /// `false` also if one of the two has blocks: they are no pixels, although the image may be made of the same ones.
    fn reinterpret(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copy: &TextureCopy) -> bool;
    fn relayout(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, relayout: &TextureRelayout) -> bool;
    fn can_relayout(&self, from: &Self::Surface, to: &Self::Surface) -> bool;
    /// Copies when `to` is used next, or never if it is overwritten first.
    fn copy_when_used(&mut self, from: &mut Self::Surface, to: &mut Self::Surface, copy: &TextureCopy);
    fn generate_mipmaps(&mut self, surface: &mut Self::Surface);

    fn needs_conversion(&self, surface: &Self::Surface) -> bool;
    fn supports_half_scale_targets(&self) -> bool;
    fn supports_custom_format(&self, format: crate::custom_textures::CustomFormat) -> bool;

    // Blits that the runtime holds back until something needs their result.
    fn has_pending_blits(&self) -> bool;
    fn carry_out_blits_into(&mut self, surface: &mut Self::Surface);
    fn carry_out_blits_from(&mut self, surface: &mut Self::Surface);
    fn note_overwritten(&mut self, surface: &mut Self::Surface, area: &Rect<u32>);
    /// The surface has left the cache's maps but may still be the source of a held blit.
    fn note_removed(&mut self, surface: &mut Self::Surface);
    /// Whether a held blit still reads it, so that its images may not be used again.
    fn still_needed(&mut self, surface: &mut Self::Surface) -> bool;
    fn may_take_over_now(&self, surface: &Self::Surface) -> bool;
    fn note_read(&mut self, surface: &Self::Surface, within: Option<&Rect<u32>>);

    /// Names a group of commands in a capture. Ends with `end_scope`. `name` is only called for a capture.
    fn begin_scope(&mut self, _name: impl FnOnce() -> String) {}
    fn end_scope(&mut self) {}
}
