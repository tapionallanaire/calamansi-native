// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-surface-model`: Surface parameters, pixel formats, scales, intervals and surface base.
//!
//! Guest surfaces: size, tiling, formats, scales, which parts are valid.

use crate::custom_textures::{CustomFormat, Material};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;
use cal3ds_common::host::SlotId;
use cal3ds_common::math::{Rect, ResolutionScale};
use std::ops::Range;
use std::sync::Arc;

/// Values of the colour formats are those of the texture registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum PixelFormat {
    Rgba8 = 0,
    Rgb8 = 1,
    Rgb5A1 = 2,
    Rgb565 = 3,
    Rgba4 = 4,
    Ia8 = 5,
    Rg8 = 6,
    I8 = 7,
    A8 = 8,
    Ia4 = 9,
    I4 = 10,
    A4 = 11,
    Etc1 = 12,
    Etc1A4 = 13,
    D16 = 14,
    D24 = 16,
    D24S8 = 17,
    #[default]
    Invalid = u32::MAX,
}
impl PixelFormat {
    pub fn of_texture(format: u32) -> Self {
        todo!("raster-cache-surface-model")
    }
    pub fn of_colour_buffer(format: u32) -> Self {
        todo!("raster-cache-surface-model")
    }
    pub fn of_depth_buffer(format: u32) -> Self {
        todo!("raster-cache-surface-model")
    }
    pub fn of_gpu(format: u32) -> Self {
        todo!("raster-cache-surface-model")
    }
    pub fn bits(self) -> u32 {
        todo!("raster-cache-surface-model")
    }
    pub fn surface_type(self) -> SurfaceType {
        todo!("raster-cache-surface-model")
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum SurfaceType {
    Colour = 0,
    Texture = 1,
    Depth = 2,
    DepthStencil = 3,
    Fill = 4,
    #[default]
    Invalid = 5,
}

/// Physical addresses, end excluded.
pub type Interval = Range<PAddr>;

/// Sorted intervals without overlaps (`boost::icl::interval_set`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Regions(Vec<Interval>);
impl Regions {
    pub fn insert(&mut self, range: Interval) {
        todo!("raster-cache-surface-model")
    }
    pub fn remove(&mut self, range: Interval) {
        todo!("raster-cache-surface-model")
    }
    pub fn intersects(&self, range: &Interval) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn covers(&self, range: &Interval) -> bool {
        todo!("raster-cache-surface-model")
    }
    /// Parts of `range` that are in the set.
    pub fn within(&self, range: &Interval) -> Vec<Interval> {
        todo!("raster-cache-surface-model")
    }
    pub fn iter(&self) -> std::slice::Iter<'_, Interval> {
        self.0.iter()
    }
}

/// Resolution scale of a surface, with the halved axes of downscaled targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceScale {
    pub scale: ResolutionScale,
    pub half_x: bool,
    pub half_y: bool,
}
impl SurfaceScale {
    pub fn x(&self, value: i32) -> i32 {
        todo!("raster-cache-surface-model")
    }
    pub fn y(&self, value: i32) -> i32 {
        todo!("raster-cache-surface-model")
    }
    pub fn rect(&self, rect: &Rect<u32>) -> Rect<u32> {
        todo!("raster-cache-surface-model")
    }
    pub fn guest_rect(&self, rect: &Rect<u32>) -> Rect<u32> {
        todo!("raster-cache-surface-model")
    }
}

pub const MAX_LEVELS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceParams {
    pub addr: PAddr,
    pub end: PAddr,
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub levels: u32,
    pub scale: SurfaceScale,
    pub samples: u8,
    pub is_tiled: bool,
    pub is_cube: bool,
    pub format: PixelFormat,
    pub custom_format: Option<CustomFormat>,
    pub kind: SurfaceType,
    pub level_offsets: [u32; MAX_LEVELS],
}
impl Default for SurfaceParams {
    fn default() -> Self {
        todo!("raster-cache-surface-model")
    }
}
impl SurfaceParams {
    /// Works out size, end, type and level offsets from the rest.
    pub fn update(&mut self) {
        todo!("raster-cache-surface-model")
    }
    pub fn interval(&self) -> Interval {
        self.addr..self.end
    }
    pub fn matches_exactly(&self, other: &Self) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn can_sub_rect(&self, sub: &Self) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn can_reinterpret(&self, other: &Self) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn can_tex_copy(&self, copy: &Self) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn sub_rect(&self, sub: &Self) -> Rect<u32> {
        todo!("raster-cache-surface-model")
    }
    pub fn scaled_sub_rect(&self, sub: &Self) -> Rect<u32> {
        todo!("raster-cache-surface-model")
    }
    /// The smallest surface of whole tiles or rows that covers the range.
    pub fn from_interval(&self, range: Interval) -> Self {
        todo!("raster-cache-surface-model")
    }
    pub fn interval_of_rect(&self, rect: &Rect<u32>, level: u32) -> Interval {
        todo!("raster-cache-surface-model")
    }
    pub fn level_interval(&self, level: u32) -> Interval {
        todo!("raster-cache-surface-model")
    }
    pub fn level_of(&self, addr: PAddr) -> u32 {
        todo!("raster-cache-surface-model")
    }
    pub fn rect(&self, level: u32) -> Rect<u32> {
        todo!("raster-cache-surface-model")
    }
    pub fn scaled_rect(&self, level: u32) -> Rect<u32> {
        todo!("raster-cache-surface-model")
    }
    pub fn debug_name(&self) -> String {
        todo!("raster-cache-surface-model")
    }
}

/// Bits of [`SurfaceBase::flags`].
pub mod flag {
    pub const REGISTERED: u32 = 1 << 0;
    pub const PICKED: u32 = 1 << 1;
    pub const TRACKED: u32 = 1 << 2;
    pub const CUSTOM: u32 = 1 << 3;
    pub const SHADOW_SOURCE: u32 = 1 << 4;
    pub const RENDER_TARGET: u32 = 1 << 5;
}

/// A cached surface without its images.
#[derive(Clone, Debug, Default)]
pub struct SurfaceBase {
    pub params: SurfaceParams,
    pub flags: u32,
    /// Names it for held blits. 0 until something needs it.
    pub serial: u64,
    /// Images changed places with their copy, so views by the old names are stale.
    pub image_slot: u8,
    pub image_generation: u32,
    pub swapped: bool,
    pub read_in_place: bool,
    pub read_in_place_frame: u32,
    pub keeps_etc_blocks: bool,
    pub material: Option<Arc<Material>>,
    pub invalid: Regions,
    /// Parts that were valid once.
    pub given: Regions,
    /// A surface made by a memory fill: bytes of the pattern.
    pub fill: Option<([u8; 4], u32)>,
    pub modification_tick: u64,
}
impl SurfaceBase {
    pub fn new(params: SurfaceParams, flags: u32) -> Self {
        todo!("raster-cache-surface-model")
    }
    pub fn is_valid(&self, range: &Interval) -> bool {
        !self.invalid.intersects(range)
    }
    pub fn mark_valid(&mut self, range: Interval) {
        todo!("raster-cache-surface-model")
    }
    pub fn mark_invalid(&mut self, range: Interval) {
        todo!("raster-cache-surface-model")
    }
    pub fn can_fill(&self, dest: &SurfaceParams, range: &Interval) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn can_copy(&self, dest: &SurfaceParams, range: &Interval) -> bool {
        todo!("raster-cache-surface-model")
    }
    pub fn copyable(&self, params: &SurfaceParams) -> Option<Interval> {
        todo!("raster-cache-surface-model")
    }
    pub fn clear_value(&self, addr: PAddr, format: PixelFormat) -> ClearValue {
        todo!("raster-cache-surface-model")
    }
    /// Size of its images.
    pub fn extent(&self, scaled: bool) -> (u32, u32) {
        todo!("raster-cache-surface-model")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClearValue {
    Colour([f32; 4]),
    Depth(f32, u8),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextureClear {
    pub level: u32,
    pub layer: u32,
    pub rect: Rect<u32>,
    pub value: ClearValue,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureCopy {
    pub src_level: u32,
    pub dst_level: u32,
    pub src_layer: u32,
    pub dst_layer: u32,
    pub src_offset: (u32, u32),
    pub dst_offset: (u32, u32),
    pub extent: (u32, u32),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureBlit {
    pub src_level: u32,
    pub dst_level: u32,
    pub src_layer: u32,
    pub dst_layer: u32,
    pub src_rect: Rect<u32>,
    pub dst_rect: Rect<u32>,
    /// The box filter of a halving display transfer.
    pub averages: bool,
    /// Size of the part with full detail, if the source is smaller than its target.
    pub detail: (u32, u32),
}
/// Tiled memory read with another width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureRelayout {
    pub dst_rect: Rect<u32>,
    pub pixel_delta: i32,
    pub first_pixel: u32,
    pub end_pixel: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferTextureCopy {
    pub buffer_offset: u32,
    pub buffer_size: u32,
    pub rect: Rect<u32>,
    pub level: u32,
}

/// Values as in the registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct SamplerParams {
    pub mag_filter: u32,
    pub min_filter: u32,
    pub mip_filter: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub border_color: u32,
    pub lod_min: u32,
    pub lod_max: u32,
    pub lod_bias: i32,
}
/// Six faces and their size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureCubeConfig {
    pub faces: [PAddr; 6],
    pub width: u32,
    pub levels: u32,
    pub format: u32,
}

/// Key of a framebuffer. Slot and generations change when an attachment gets another image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FramebufferParams {
    pub colour: SlotId,
    pub depth: SlotId,
    pub colour_level: u32,
    pub depth_level: u32,
    pub shadow_rendering: bool,
    pub colour_swapped: bool,
    pub colour_input: bool,
    pub colour_slot: u8,
    pub colour_generation: u32,
    pub depth_generation: u32,
}
/// Areas of a draw in pixels of the host.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawAreas {
    /// x, y, width, height.
    pub viewport: [f32; 4],
    pub scissor: Rect<i32>,
    pub draw: Rect<u32>,
    pub surfaces: Rect<u32>,
    pub flipped: bool,
}
