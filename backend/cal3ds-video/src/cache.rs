// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: Rasterizer cache core: lookup, validation, copies, fills, flush and invalidate.
//!
//! The surface cache. Private parts go into `cache/`.

use crate::custom_textures::TexturePack;
use crate::frame_liveness::FrameLiveness;
use crate::runtime::Runtime;
use crate::surface::{DrawAreas, Interval, SamplerParams, SurfaceParams, TextureCubeConfig};
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::host::{SlotId, SlotVector};
use cal3ds_common::math::Rect;
use cal3ds_mem::GuestMemory;
use cal3ds_pica::regs::{DisplayTransferConfig, FramebufferConfig, MemoryFillConfig, RegsInternal};
use cal3ds_pica::texture::TextureInfo;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleMatch {
    Exact,
    Upscale,
    Ignore,
}

/// What a draw renders to. The caller gives it back to `finish_draw` with what it wrote, instead of the
/// C++ `FramebufferHelper` that does it in its destructor.
#[derive(Clone, Copy, Debug)]
pub struct DrawTarget {
    pub framebuffer: SlotId,
    pub areas: DrawAreas,
}

/// The runtime is an argument, because the rasterizer uses it between calls as well.
pub struct RasterizerCache<R: Runtime> {
    pub surfaces: SlotVector<R::Surface>,
    pub samplers: SlotVector<R::Sampler>,
    pub framebuffers: SlotVector<R::Framebuffer>,
    memory: Arc<GuestMemory>,
}

impl<R: Runtime> RasterizerCache<R> {
    pub fn new(memory: Arc<GuestMemory>, runtime: &mut R, settings: &Arc<Settings>) -> Self {
        todo!("raster-cache-core")
    }
    pub fn apply_settings(&mut self, runtime: &mut R, settings: &Arc<Settings>) {
        todo!("raster-cache-core")
    }
    pub fn set_texture_pack(&mut self, pack: Option<Arc<TexturePack>>) {
        todo!("raster-cache-core")
    }
    /// End of a frame: frees what was not used for long.
    pub fn tick_frame(&mut self, runtime: &mut R, screens: &[FramebufferConfig; 2]) {
        todo!("raster-cache-core")
    }

    pub fn fill(&mut self, runtime: &mut R, config: &MemoryFillConfig) -> bool {
        todo!("raster-cache-core")
    }
    pub fn display_transfer(&mut self, runtime: &mut R, config: &DisplayTransferConfig) -> bool {
        todo!("raster-cache-core")
    }
    pub fn texture_copy(&mut self, runtime: &mut R, config: &DisplayTransferConfig) -> bool {
        todo!("raster-cache-core")
    }

    /// Without `create` only an existing one. `SlotId::NONE` if there is none.
    pub fn surface(&mut self, runtime: &mut R, params: &SurfaceParams, scale: ScaleMatch, load: bool) -> SlotId {
        todo!("raster-cache-core")
    }
    pub fn surface_sub_rect(
        &mut self,
        runtime: &mut R,
        params: &SurfaceParams,
        scale: ScaleMatch,
        load: bool,
    ) -> (SlotId, Rect<u32>) {
        todo!("raster-cache-core")
    }
    pub fn texture(&mut self, runtime: &mut R, info: &TextureInfo, max_level: u32) -> SlotId {
        todo!("raster-cache-core")
    }
    pub fn texture_cube(&mut self, runtime: &mut R, config: &TextureCubeConfig) -> SlotId {
        todo!("raster-cache-core")
    }
    pub fn sampler(&mut self, runtime: &mut R, params: &SamplerParams) -> SlotId {
        todo!("raster-cache-core")
    }
    /// `overwrites` says that the draw covers colour and depth, so old contents need not be loaded.
    pub fn draw_target(
        &mut self,
        runtime: &mut R,
        regs: &RegsInternal,
        uses: (bool, bool),
        overwrites: (bool, bool),
    ) -> Option<DrawTarget> {
        todo!("raster-cache-core")
    }
    /// After an attachment got another image during the draw.
    pub fn refresh_target(&mut self, runtime: &mut R, target: &mut DrawTarget) {
        todo!("raster-cache-core")
    }
    pub fn finish_draw(&mut self, runtime: &mut R, target: &DrawTarget, wrote_colour: bool, wrote_depth: bool) {
        todo!("raster-cache-core")
    }

    pub fn flush(&mut self, runtime: &mut R, addr: PAddr, len: u32) {
        todo!("raster-cache-core")
    }
    pub fn write_back(&mut self, runtime: &mut R, addr: PAddr, len: u32) {
        todo!("raster-cache-core")
    }
    /// `owner` stays valid; it is the surface that was written.
    pub fn invalidate(&mut self, runtime: &mut R, addr: PAddr, len: u32, owner: SlotId) {
        todo!("raster-cache-core")
    }
    pub fn flush_all(&mut self, runtime: &mut R) {
        todo!("raster-cache-core")
    }
    pub fn clear_all(&mut self, runtime: &mut R, flush: bool) {
        todo!("raster-cache-core")
    }
    pub fn holds_newer(&self, addr: PAddr, len: u32) -> bool {
        todo!("raster-cache-core")
    }
    pub fn touches_surface(&self, addr: PAddr, len: u32) -> bool {
        todo!("raster-cache-core")
    }
    /// The CPU is about to read: counts for the readbacks that are done late.
    pub fn note_cpu_read(&mut self, runtime: &mut R, liveness: Option<&FrameLiveness>, addr: PAddr, len: u32) {
        todo!("raster-cache-core")
    }
    pub fn serve_late_readbacks(&mut self, runtime: &mut R) {
        todo!("raster-cache-core")
    }

    pub fn note_texel_stepped(&mut self, addr: PAddr, width: u32, height: u32) {
        todo!("raster-cache-core")
    }
    pub fn note_native_blur_target(&mut self, source: (PAddr, u32, u32), dest: (PAddr, u32, u32)) {
        todo!("raster-cache-core")
    }
    pub fn is_upscaled(&self) -> bool {
        todo!("raster-cache-core")
    }
    /// Guest memory whose surfaces exist, for tests.
    pub fn cached(&self) -> Vec<Interval> {
        todo!("raster-cache-core")
    }
}
