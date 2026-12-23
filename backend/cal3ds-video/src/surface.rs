// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-surface-model`: Surface parameters, pixel formats, scales, intervals and surface base.
//!
//! Guest surfaces: size, tiling, formats, scales, which parts are valid.

mod params;
mod regions;
#[cfg(test)]
mod tests;

pub use params::{SplitTiledTexCopy, SurfaceParams};
pub use regions::{RegionMap, Regions, contains, length, overlap};

use crate::custom_textures::Material;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::PAddr;
use cal3ds_common::host::SlotId;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_pica::regs::{ColorFormat, DepthFormat, PixelFormat as GpuFormat, RasterizerRegs};
use cal3ds_pica::texture::{TextureInfo, lookup};
use std::ops::Range;
use std::sync::Arc;

/// Stands in for a texture that is missing. The cache makes these first, so they have the first ids.
pub const NULL_SURFACE: SlotId = SlotId(0);
pub const NULL_SURFACE_CUBE: SlotId = SlotId(1);
pub const NULL_SAMPLER: SlotId = SlotId(0);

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
    /// In the order of the texture registers.
    const TEXTURES: [Self; 14] = [
        Self::Rgba8,
        Self::Rgb8,
        Self::Rgb5A1,
        Self::Rgb565,
        Self::Rgba4,
        Self::Ia8,
        Self::Rg8,
        Self::I8,
        Self::A8,
        Self::Ia4,
        Self::I4,
        Self::A4,
        Self::Etc1,
        Self::Etc1A4,
    ];

    /// These give `Invalid` for a value that does not exist.
    pub fn of_texture(format: u32) -> Self {
        Self::TEXTURES.get(format as usize).copied().unwrap_or(Self::Invalid)
    }
    pub fn of_colour_buffer(format: u32) -> Self {
        match ColorFormat(format) {
            ColorFormat::RGBA8 => Self::Rgba8,
            ColorFormat::RGB8 => Self::Rgb8,
            ColorFormat::RGB5A1 => Self::Rgb5A1,
            ColorFormat::RGB565 => Self::Rgb565,
            ColorFormat::RGBA4 => Self::Rgba4,
            _ => Self::Invalid,
        }
    }
    pub fn of_depth_buffer(format: u32) -> Self {
        match DepthFormat(format) {
            DepthFormat::D16 => Self::D16,
            DepthFormat::D24 => Self::D24,
            DepthFormat::D24S8 => Self::D24S8,
            _ => Self::Invalid,
        }
    }
    /// Format of a screen or transfer. RGB565 and RGB5A1 are the other way round than in the other registers.
    pub fn of_gpu(format: u32) -> Self {
        match GpuFormat(format) {
            GpuFormat::RGBA8 => Self::Rgba8,
            GpuFormat::RGB8 => Self::Rgb8,
            GpuFormat::RGB565 => Self::Rgb565,
            GpuFormat::RGB5A1 => Self::Rgb5A1,
            GpuFormat::RGBA4 => Self::Rgba4,
            _ => Self::Invalid,
        }
    }

    /// Type, bits per guest pixel, bytes per host pixel. Panics for `Invalid`, as the C++ does.
    const fn info(self) -> (SurfaceType, u32, u32) {
        use SurfaceType::*;
        match self {
            Self::Rgba8 => (Colour, 32, 4),
            Self::Rgb8 => (Colour, 24, 3),
            Self::Rgb5A1 | Self::Rgb565 | Self::Rgba4 => (Colour, 16, 2),
            // Texture formats are turned into RGBA8.
            Self::Ia8 | Self::Rg8 => (Texture, 16, 4),
            Self::I8 | Self::A8 | Self::Ia4 | Self::Etc1A4 => (Texture, 8, 4),
            Self::I4 | Self::A4 | Self::Etc1 => (Texture, 4, 4),
            Self::D16 => (Depth, 16, 2),
            // GPUs of today want D24 aligned to 4 bytes.
            Self::D24 => (Depth, 24, 4),
            Self::D24S8 => (DepthStencil, 32, 4),
            Self::Invalid => panic!("a surface without a pixel format"),
        }
    }
    /// Bits per pixel in guest memory.
    pub const fn bits(self) -> u32 {
        self.info().1
    }
    pub const fn bytes_per_pixel(self) -> u32 {
        self.info().2
    }
    pub const fn surface_type(self) -> SurfaceType {
        self.info().0
    }
    /// Whether an image of this format can be blitted to one of `dest`.
    pub fn is_blittable_to(self, dest: Self) -> bool {
        use SurfaceType::*;
        let blittable = matches!(
            (self.surface_type(), dest.surface_type()),
            (Colour | Texture, Colour | Texture) | (Depth, Depth) | (DepthStencil, DepthStencil)
        );
        if !blittable {
            log::warn!("Unblittable format pair detected {} and {}", self.name(), dest.name());
        }
        blittable
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rgba8 => "RGBA8",
            Self::Rgb8 => "RGB8",
            Self::Rgb5A1 => "RGB5A1",
            Self::Rgb565 => "RGB565",
            Self::Rgba4 => "RGBA4",
            Self::Ia8 => "IA8",
            Self::Rg8 => "RG8",
            Self::I8 => "I8",
            Self::A8 => "A8",
            Self::Ia4 => "IA4",
            Self::I4 => "I4",
            Self::A4 => "A4",
            Self::Etc1 => "ETC1",
            Self::Etc1A4 => "ETC1A4",
            Self::D16 => "D16",
            Self::D24 => "D24",
            Self::D24S8 => "D24S8",
            Self::Invalid => "NotReal",
        }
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

/// Number of host pixels per guest pixel along each axis of a surface: `scale`, or half of that along a halved axis.
///
/// That need not be a whole number. A host pixel belongs to the guest pixel its centre lies in, which is also what the
/// host goes by when it decides whether a triangle covers it: guest rectangles that touch come out as host rectangles
/// that touch, and a viewport of so many guest pixels draws to the host pixels that belong to them, not one more and
/// not one less. Host pixels with their centre right on the border between two guest pixels belong to the second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceScale {
    pub scale: ResolutionScale,
    pub half_x: bool,
    pub half_y: bool,
}
impl SurfaceScale {
    /// Host pixels per guest pixel in eighths.
    pub const fn eighths_x(&self) -> u32 {
        self.eighths(self.half_x)
    }
    pub const fn eighths_y(&self) -> u32 {
        self.eighths(self.half_y)
    }
    const fn eighths(&self, half: bool) -> u32 {
        const { assert!(ResolutionScale::STEPS == 4) };
        if half { self.scale.steps() } else { self.scale.steps() * 2 }
    }

    /// The first host pixel of a guest pixel.
    pub const fn x(&self, value: i32) -> i32 {
        first_of(value, self.eighths_x())
    }
    pub const fn y(&self, value: i32) -> i32 {
        first_of(value, self.eighths_y())
    }
    /// Where the border of a guest pixel lies, which may be inside a host pixel.
    pub const fn border_x(&self, value: i32) -> f32 {
        border(value, self.eighths_x())
    }
    pub const fn border_y(&self, value: i32) -> f32 {
        border(value, self.eighths_y())
    }
    pub fn rect(&self, rect: &Rect<u32>) -> Rect<u32> {
        let (x, y) = (|edge| self.x(edge as i32) as u32, |edge| self.y(edge as i32) as u32);
        Rect { left: x(rect.left), top: y(rect.top), right: x(rect.right), bottom: y(rect.bottom) }
    }

    /// Number of guest pixels, counted from the first one, that so many host pixels belong to.
    pub const fn guest_x(&self, value: u32) -> u32 {
        guest_end(value, self.eighths_x())
    }
    pub const fn guest_y(&self, value: u32) -> u32 {
        guest_end(value, self.eighths_y())
    }
    /// The guest pixels that the host pixels of a rectangle belong to.
    pub fn guest_rect(&self, rect: &Rect<u32>) -> Rect<u32> {
        let (x, y) = (self.eighths_x(), self.eighths_y());
        let (top, bottom) = if rect.top >= rect.bottom {
            (guest_end(rect.top, y), guest_of(rect.bottom, y))
        } else {
            (guest_of(rect.top, y), guest_end(rect.bottom, y))
        };
        Rect { left: guest_of(rect.left, x), top, right: guest_end(rect.right, x), bottom }
    }
}
/// The first host pixel with its centre at or past the border at `value` guest pixels: the border less half a host
/// pixel, rounded up. The shift rounds down below zero as well.
const fn first_of(value: i32, eighths: u32) -> i32 {
    value.wrapping_mul(eighths as i32).wrapping_mul(2).wrapping_add(7) >> 4
}
const fn border(value: i32, eighths: u32) -> f32 {
    value.wrapping_mul(eighths as i32) as f32 / 8.0
}
/// The guest pixel a host pixel belongs to: the one with its centre in it.
const fn guest_of(value: u32, eighths: u32) -> u32 {
    value.wrapping_mul(8).wrapping_add(4) / eighths
}
/// One past the guest pixel that the host pixel before `value` belongs to.
const fn guest_end(value: u32, eighths: u32) -> u32 {
    match value {
        0 => 0,
        _ => guest_of(value - 1, eighths) + 1,
    }
}

pub const MAX_LEVELS: usize = 8;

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
#[derive(Clone, Debug)]
pub struct SurfaceBase {
    pub params: SurfaceParams,
    pub flags: u32,
    /// Names it for held blits. 0 until something needs it.
    pub serial: u64,
    /// Which of its images the surface is in, for a renderer that has a surface change images (one that hands the
    /// image a picture was drawn into over to whoever shows it and goes on in another): what was made for one of them,
    /// a framebuffer for one, is not for the others.
    pub image_slot: u8,
    /// Counts the times the surface was given other images than the ones it was in: what was made for the old ones,
    /// which are destroyed as soon as the GPU is done with them, is not for these. A framebuffer for one, and that
    /// goes for either of its surfaces.
    pub image_generation: u32,
    /// Renderers that keep a second image of a surface, to draw into while the first is sampled, flip this when the
    /// two change places: what was made for one image is not for the other.
    pub swapped: bool,
    /// A render target that draws into it take as a texture at the pixel each fragment is written to. A renderer that
    /// has such a draw read the framebuffer has what it draws this target with made for that (its render passes, the
    /// pipelines of all draws into it), from the first such draw until none has come for a while.
    pub read_in_place: bool,
    /// The frame of the last such draw.
    pub read_in_place_frame: u32,
    /// The hitch summary in which a draw last sampled the surface, to count each texture once a summary.
    pub sampled_in_summary: u32,
    /// An ETC1 texture whose image holds the guest's blocks, for the GPU to decode when it samples them, and not the
    /// pixels they decode to: an eighth of the memory, and of what is read for every sample. Its rows are stored from
    /// the top, the other way up to those of every other surface (a block cannot be turned over exactly: the second
    /// colour of one in differential mode is not always the first's plus a difference that fits), so its uploads and
    /// copies count rows from the other end and the fragment shader turns the coordinate over. Set by the backend that
    /// can.
    pub keeps_etc_blocks: bool,
    pub material: Option<Arc<Material>>,
    /// Whoever changes this by hand also adds to `given` what is valid now, and counts `modification_tick`.
    pub invalid: Regions,
    /// What of the surface was valid at some time: the part its image on the host has been given contents for, by a
    /// load, a copy, a clear or a draw. The rest of the image is as it was made, with nothing ever written to it, and
    /// must not be handed to the GPU to read or to draw into like that. (A device reset in New Super Mario Bros. 2 on
    /// Adreno 650 came from it.)
    pub given: Regions,
    /// A surface made by a memory fill: bytes of the pattern.
    pub fill: Option<([u8; 4], u32)>,
    pub modification_tick: u64,
}
impl Default for SurfaceBase {
    fn default() -> Self {
        Self::new(SurfaceParams::default(), 0)
    }
}
impl SurfaceBase {
    pub fn new(params: SurfaceParams, flags: u32) -> Self {
        Self {
            params,
            flags,
            serial: 0,
            image_slot: 0,
            image_generation: 0,
            swapped: false,
            read_in_place: false,
            read_in_place_frame: 0,
            sampled_in_summary: u32::MAX,
            keeps_etc_blocks: false,
            material: None,
            invalid: Regions::default(),
            given: Regions::default(),
            fill: None,
            modification_tick: 1,
        }
    }

    pub fn overlaps(&self, addr: PAddr, size: u32) -> bool {
        self.params.addr < addr.offset(size) && addr < self.params.end
    }
    /// Whether its images are those of a texture pack.
    pub fn is_custom(&self) -> bool {
        self.flags & flag::CUSTOM != 0 && self.params.custom_format.is_some()
    }
    pub fn has_normal_map(&self) -> bool {
        self.material.as_ref().is_some_and(|material| material.normal_file.is_some())
    }

    pub fn is_valid(&self, range: &Interval) -> bool {
        !self.invalid.intersects(range)
    }
    /// Invalid as a whole.
    pub fn is_fully_invalid(&self) -> bool {
        let whole = self.params.interval();
        self.invalid.first_overlapping(&whole) == Some(&whole)
    }
    // The C++ counts each of these four in a global, `validity_epoch`: what was found out about surfaces holds for as
    // long as it stands still. Here the cache owns that counter and counts it up beside each call.
    pub fn mark_valid(&mut self, range: Interval) {
        self.invalid.remove(range.clone());
        self.given.insert(range);
        self.modification_tick += 1;
    }
    pub fn mark_invalid(&mut self, range: Interval) {
        self.invalid.insert(range);
        self.modification_tick += 1;
    }
    pub fn mark_all_valid(&mut self, regions: &Regions) {
        self.invalid.remove_all(regions);
        self.given.insert_all(regions);
        self.modification_tick += 1;
    }
    pub fn mark_all_invalid(&mut self, regions: &Regions) {
        self.invalid.insert_all(regions);
        self.modification_tick += 1;
    }

    /// Whether this fill comes to one colour of `dest` in all of `range`.
    pub fn can_fill(&self, dest: &SurfaceParams, range: &Interval) -> bool {
        // A fill does not come to one colour in ETC1 blocks, and an image of the blocks themselves cannot be cleared
        // (`keeps_etc_blocks`): the filled bytes are written to guest memory and the texture is taken from there,
        // block by block. (The C++ looks at ETC1 only, and not at ETC1A4.)
        if matches!(dest.format, PixelFormat::Etc1 | PixelFormat::Etc1A4) || self.params.kind != SurfaceType::Fill {
            return false;
        }
        let Some((pattern, size)) = self.fill else { return false };
        if !self.is_valid(range)
            || range.start < self.params.addr
            || range.end > self.params.end
            // It has to be a rectangle of `dest`.
            || dest.from_interval(range.clone()).interval() != *range
        {
            return false;
        }
        let bits = dest.format.bits();
        if size * 8 == bits {
            return true;
        }
        // The same bytes for each pixel, until pattern and pixels start together again?
        let pixel = (bits / 8).max(1);
        let byte = |at: u32| pattern[(at % size) as usize];
        (0..size * pixel).all(|at| byte(at) == byte(at % pixel)) && (bits != 4 || byte(0) & 0xF == byte(0) >> 4)
    }
    /// Whether this surface can make `range` of `dest` valid.
    pub fn can_copy(&self, dest: &SurfaceParams, range: &Interval) -> bool {
        let part = dest.from_interval(range.clone());
        assert_eq!(part.interval(), *range);
        self.params.can_sub_rect(&part) || self.can_fill(dest, range)
    }
    /// The largest valid part that is a rectangle of `params`.
    pub fn copyable(&self, params: &SurfaceParams) -> Option<Interval> {
        let block = params.bytes_in_pixels(if params.is_tiled { 64 } else { 1 });
        let row = params.bytes_in_pixels(params.stride) * if params.is_tiled { 8 } else { 1 };
        // Whole blocks or rows, counted from the start of `params`.
        let whole = |range: &Interval, size: u32| {
            let (start, end) = (range.start.0 - params.addr.0, range.end.0 - params.addr.0);
            params.addr.offset(start.next_multiple_of(size))..params.addr.offset(end / size * size)
        };

        let mut valid = Regions::from(overlap(&params.interval(), &self.params.interval()));
        valid.remove_all(&self.invalid);
        let mut best = PAddr(0)..PAddr(0);
        for range in valid.iter() {
            let blocks = whole(range, block);
            if blocks.is_empty() {
                continue;
            }
            let mut rows = whole(&blocks, row);
            if rows.start > rows.end {
                // It lies in one row.
                rows = blocks;
            } else if rows.is_empty() {
                // Parts of two rows, which make no rectangle.
                let (first, second) = (blocks.start..rows.start, rows.start..blocks.end);
                rows = if length(&first) > length(&second) { first } else { second };
            }
            if length(&rows) > length(&best) {
                best = rows;
            }
        }
        (!best.is_empty()).then_some(best)
    }

    /// The value that a clear needs to do what this fill does to a surface of `format`, from `addr` on.
    pub fn clear_value(&self, addr: PAddr, format: PixelFormat) -> ClearValue {
        let bytes = self.fill_bytes(addr);
        let [a, b, c, d, ..] = bytes;
        match format {
            PixelFormat::D16 => ClearValue::Depth(u16::from_le_bytes([a, b]) as f32 / 65535.0, 0),
            PixelFormat::D24 => ClearValue::Depth(u32::from_le_bytes([a, b, c, 0]) as f32 / 16777215.0, 0),
            PixelFormat::D24S8 => ClearValue::Depth(u32::from_le_bytes([a, b, c, 0]) as f32 / 16777215.0, d),
            PixelFormat::Invalid => unreachable!("Invalid surface type!"),
            _ => {
                let info = TextureInfo { format: format as u32, ..Default::default() };
                ClearValue::Colour(lookup(&bytes, 0, 0, &info, false).map(|channel| channel as f32 / 255.0))
            }
        }
    }
    /// What the fill writes from `addr` on. As much as one block of ETC1A4, the largest thing a pixel is read from;
    /// the C++ has 4 bytes and reads past them there.
    fn fill_bytes(&self, addr: PAddr) -> [u8; 16] {
        let (pattern, size) = self.fill.expect("only a fill has a clear value");
        let first = addr.0.wrapping_sub(self.params.addr.0) % size;
        std::array::from_fn(|at| pattern[((first + at as u32) % size) as usize])
    }

    /// Size of its images.
    pub fn extent(&self, scaled: bool) -> (u32, u32) {
        let replacement = self.material.as_ref().filter(|_| self.is_custom());
        if let Some(Some((colour, _))) = replacement.and_then(|material| material.images.get()) {
            (colour.width, colour.height)
        } else if scaled {
            (self.params.scaled_width(), self.params.scaled_height())
        } else {
            (self.params.width, self.params.height)
        }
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
/// A cube map that was put together from six surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureCube {
    pub surface: SlotId,
    pub faces: [SlotId; 6],
    /// `modification_tick` of each face when it was copied.
    pub ticks: [u64; 6],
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
impl FramebufferParams {
    /// 0 for the colour attachment, 1 for the depth attachment.
    pub fn attachment_index(kind: SurfaceType) -> usize {
        match kind {
            SurfaceType::Colour => 0,
            SurfaceType::Depth | SurfaceType::DepthStencil => 1,
            _ => {
                log::error!("Unknown surface type in framebuffer");
                0
            }
        }
    }
}
/// Areas of a draw in pixels of the host.
///
/// With [`DrawAreas::written`] this is what the C++ `FramebufferHelper` works out. What that does in its destructor is
/// the explicit `RasterizerCache::finish_draw`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawAreas {
    /// x, y, width, height. Not in whole pixels: where the scale is not a whole number, neither is the place of the
    /// viewport the game asks for.
    pub viewport: [f32; 4],
    pub scissor: Rect<i32>,
    /// What the draw can write to. Replace it if something else was put there without drawing.
    pub draw: Rect<u32>,
    /// The rectangle of the surfaces the target is, and whether it is upside down in them.
    pub surfaces: Rect<u32>,
    pub flipped: bool,
}
impl DrawAreas {
    pub fn new(regs: &RasterizerRegs, scale: &SurfaceScale, surfaces: Rect<u32>, flipped: bool) -> Self {
        let height = scale.guest_y(surfaces.height()) as i32;
        let mut areas = Self { surfaces, flipped, ..Default::default() };
        areas.draw = areas.rect_of(scale, regs.viewport_rect());

        let mut viewport = regs.viewport_rect();
        if flipped {
            viewport = viewport.vertical_mirror(height);
        }
        // Its size is what the game says, whichever way round its corners end up.
        areas.viewport = [
            surfaces.left as f32 + scale.border_x(viewport.left),
            surfaces.bottom as f32 + scale.border_y(viewport.bottom),
            scale.border_x(viewport.width() as i32),
            scale.border_y(viewport.height() as i32),
        ];

        // Scissor checks are relative to the window, not to the viewport, so they move with the rectangle of the
        // surfaces. The second corner is one further, to cover the whole of the last pixel; otherwise there are cracks
        // with scaling or multisampling.
        let test = regs.scissor_test();
        let x = |edge: u32| surfaces.left as i32 + scale.x(edge as i32);
        let y = |edge: u32| surfaces.bottom as i32 + scale.y(edge as i32);
        areas.scissor =
            Rect { left: x(test.x1()), top: y(test.y2() + 1), right: x(test.x2() + 1), bottom: y(test.y1()) };
        if flipped {
            // The C++ mirrors host pixels at the height in guest pixels.
            areas.scissor = areas.scissor.vertical_mirror(height);
        }
        areas
    }

    /// The rectangle of the surfaces an area of the target covers. `area` is in the terms of the viewport
    /// ([`RasterizerRegs::viewport_rect`]).
    pub fn rect_of(&self, scale: &SurfaceScale, mut area: Rect<i32>) -> Rect<u32> {
        let Rect { left, top, right, bottom } = self.surfaces.map(|edge| edge as i32);
        if self.flipped {
            area = area.vertical_mirror(scale.guest_y(self.surfaces.height()) as i32);
        }
        let x = |edge| left.wrapping_add(scale.x(edge)).min(right).max(left) as u32;
        let y = |edge| bottom.wrapping_add(scale.y(edge)).min(top).max(bottom) as u32;
        Rect { left: x(area.left), top: y(area.top), right: x(area.right), bottom: y(area.bottom) }
    }

    /// The memory of an attachment that a draw which wrote it has changed. An attachment that stays bound only to keep
    /// the render pass going is not written and must not be marked as modified.
    pub fn written(&self, scale: &SurfaceScale, attachment: &SurfaceParams, level: u32) -> Interval {
        attachment.interval_of_rect(&scale.guest_rect(&self.draw), level)
    }
}
