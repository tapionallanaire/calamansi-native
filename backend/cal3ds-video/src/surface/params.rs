// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-surface-model`: where a surface lies in guest memory, and which rectangle of it a range is.
//!
//! Rectangles have their y axis upwards, `top` above `bottom`. Tiled surfaces are stored from the top row of tiles,
//! linear ones from the bottom row.
//!
//! Sizes come from registers of the game, so the sums wrap as in the C++ instead of ending the program.

use super::regions::contains;
use super::{Interval, MAX_LEVELS, PixelFormat, SurfaceScale, SurfaceType};
use crate::custom_textures::CustomFormat;
use cal3ds_api::PAddr;
use cal3ds_common::math::Rect;

#[derive(Clone, Debug)]
pub struct SurfaceParams {
    pub addr: PAddr,
    pub end: PAddr,
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub levels: u32,
    /// An axis is halved for render targets that the guest shrinks to half size in that direction when it displays
    /// them (its form of anti-aliasing), where the full scale would render samples that never reach the screen.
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
        Self {
            addr: PAddr(0),
            end: PAddr(0),
            size: 0,
            width: 0,
            height: 0,
            stride: 0,
            levels: 1,
            scale: SurfaceScale::default(),
            samples: 1,
            is_tiled: false,
            is_cube: false,
            format: PixelFormat::Invalid,
            custom_format: None,
            kind: SurfaceType::Invalid,
            level_offsets: [0; MAX_LEVELS],
        }
    }
}

/// The same guest surface. Scale and samples of the host's image do not count.
impl PartialEq for SurfaceParams {
    fn eq(&self, other: &Self) -> bool {
        let key = |p: &Self| {
            (p.addr, p.end, p.width, p.height, p.stride, p.levels, p.is_tiled, p.is_cube, p.format, p.custom_format)
        };
        key(self) == key(other)
    }
}
impl Eq for SurfaceParams {}

/// A contiguous copy out of a tiled surface that starts in the middle of a row of tiles, as two exact strips: the
/// right side of the rows from the first on is the left side of the destination, and the left side of the rows one
/// further down is its right side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SplitTiledTexCopy {
    pub level: u32,
    pub copy_width: u32,
    pub copy_height: u32,
    /// Right strip of the source, left strip of the destination.
    pub src_left_strip: Rect<u32>,
    /// Left strip of the source, right strip of the destination.
    pub src_right_strip: Rect<u32>,
    /// Width of the first strip in the destination.
    pub dst_left_width: u32,
}

fn align_down(value: u32, size: u32) -> u32 {
    value - value % size
}
fn align_up(value: u32, size: u32) -> u32 {
    match value % size {
        0 => value,
        rest => (value - rest).wrapping_add(size),
    }
}

impl SurfaceParams {
    /// Works out size, end, type and level offsets from the rest.
    ///
    /// Panics without a format, and for levels of a surface with a gap between its rows.
    pub fn update(&mut self) {
        if self.stride == 0 {
            self.stride = self.width;
        }
        self.kind = self.format.surface_type();
        self.level_offsets[0] = self.addr.0;
        if self.levels != 1 {
            assert!(self.levels as usize <= MAX_LEVELS && self.stride == self.width);
            let mut offset = self.addr.0;
            for level in 0..self.levels {
                self.level_offsets[level as usize] = offset;
                let pixels = (self.width >> level).wrapping_mul(self.height >> level);
                offset = offset.wrapping_add(self.bytes_in_pixels(pixels));
            }
            self.size = offset.wrapping_sub(self.addr.0);
        } else {
            // The last row ends with its last pixel, not with the stride.
            let (rows, row_height) = if self.is_tiled { (self.height / 8, 8) } else { (self.height, 1) };
            let pixels = (self.stride * row_height).wrapping_mul(rows.wrapping_sub(1));
            self.size = self.bytes_in_pixels(pixels.wrapping_add(self.width * row_height));
        }
        self.end = self.addr.offset(self.size);
    }

    pub fn interval(&self) -> Interval {
        self.addr..self.end
    }
    pub fn pixels_in_bytes(&self, bytes: u32) -> u32 {
        bytes.wrapping_mul(8) / self.format.bits()
    }
    pub fn bytes_in_pixels(&self, pixels: u32) -> u32 {
        pixels.wrapping_mul(self.format.bits()) / 8
    }
    /// Bytes of a tile, or of a pixel of a linear surface.
    fn block_bytes(&self) -> u32 {
        self.bytes_in_pixels(if self.is_tiled { 64 } else { 1 })
    }

    pub fn matches_exactly(&self, other: &Self) -> bool {
        let key = |p: &Self| (p.addr, p.width, p.height, p.stride, p.format, p.is_tiled);
        key(self) == key(other) && self.format != PixelFormat::Invalid && self.levels >= other.levels
    }
    /// Whether `sub` lies in one level of this surface as a rectangle of whole tiles or pixels. The C++ also takes one that
    /// goes on into the next level, or over the edge of a smaller one.
    pub fn can_sub_rect(&self, sub: &Self) -> bool {
        let level = self.level_of(sub.addr);
        sub.addr >= self.addr
            && sub.end <= self.end
            && sub.format == self.format
            && self.format != PixelFormat::Invalid
            && sub.is_tiled == self.is_tiled
            && (sub.addr.0 - self.level_offsets[level as usize]).is_multiple_of(self.block_bytes())
            && (sub.stride == self.stride >> level || sub.height <= if self.is_tiled { 8 } else { 1 })
            && self.fits_in_level(sub)
    }
    fn fits_in_level(&self, sub: &Self) -> bool {
        let level = self.level_of(sub.addr);
        contains(&self.level_interval(level), &sub.level_interval(0))
            && self.sub_rect(sub).right <= self.stride >> level
    }
    pub fn can_reinterpret(&self, other: &Self) -> bool {
        other.addr >= self.addr
            && other.end <= self.end
            && self.format != PixelFormat::Invalid
            && self.format != other.format
            && self.format.bits() == other.format.bits()
            && other.is_tiled == self.is_tiled
            && other.stride == self.stride
            && (other.addr.0 - self.addr.0).is_multiple_of(self.block_bytes())
            && self.fits_in_level(other)
    }
    /// Width and stride of `copy` are in bytes, and its height is the number of pieces. Pieces with gaps go by the rows of
    /// the first level, so they have to lie in that; the C++ does not look.
    pub fn can_tex_copy(&self, copy: &Self) -> bool {
        if self.format == PixelFormat::Invalid || self.addr > copy.addr || self.end < copy.end {
            return false;
        }
        let interval = copy.interval();

        if copy.width != copy.stride {
            let row_bytes = self.bytes_in_pixels(self.stride * if self.is_tiled { 8 } else { 1 });
            let offset = copy.addr.0 - self.addr.0;
            return contains(&self.level_interval(0), &interval)
                && offset.is_multiple_of(self.block_bytes())
                && copy.width.is_multiple_of(self.block_bytes())
                && (copy.height == 1 || copy.stride == row_bytes)
                && (offset % row_bytes).wrapping_add(copy.width) <= row_bytes;
        }

        contains(&self.level_interval(self.level_of(copy.addr)), &interval)
            && self.from_interval(interval.clone()).interval() == interval
    }

    /// The two strips of a contiguous copy that starts at a tile in the middle of a row and spans whole rows.
    /// `None` if it is anything else.
    pub fn split_tiled_tex_copy(&self, addr: PAddr, size: u32) -> Option<SplitTiledTexCopy> {
        if !self.is_tiled
            || self.format == PixelFormat::Invalid
            || self.kind == SurfaceType::Fill
            || self.width != self.stride
            || size == 0
            || !(self.addr..=self.end).contains(&addr)
            || size > self.end.0 - addr.0
        {
            return None;
        }
        let level = self.level_of(addr);
        if !contains(&self.level_interval(level), &(addr..addr.offset(size))) {
            return None;
        }
        let (width, height) = (self.width >> level, self.height >> level);
        if width < 16 || height < 16 || !width.is_multiple_of(8) || !height.is_multiple_of(8) {
            return None;
        }

        let tile_bytes = self.bytes_in_pixels(64);
        let row_bytes = self.bytes_in_pixels(width * 8);
        let offset = addr.0 - self.level_offsets[level as usize];
        let in_row = offset % row_bytes;
        if !offset.is_multiple_of(tile_bytes) || in_row == 0 || !size.is_multiple_of(row_bytes) {
            return None;
        }
        let first_row = offset / row_bytes;
        let rows = size / row_bytes;
        // The right strip goes one row further down.
        if first_row + rows >= height / 8 {
            return None;
        }

        let split = in_row / tile_bytes * 8;
        let edge = |row: u32| height - row * 8;
        Some(SplitTiledTexCopy {
            level,
            copy_width: width,
            copy_height: rows * 8,
            src_left_strip: Rect { left: split, top: edge(first_row), right: width, bottom: edge(first_row + rows) },
            src_right_strip: Rect {
                left: 0,
                top: edge(first_row + 1),
                right: split,
                bottom: edge(first_row + 1 + rows),
            },
            dst_left_width: width - split,
        })
    }

    /// The rectangle of `sub` in this surface, in guest pixels.
    pub fn sub_rect(&self, sub: &Self) -> Rect<u32> {
        let level = self.level_of(sub.addr);
        assert!(self.stride == self.width || level == 0);
        let first_pixel = self.pixels_in_bytes(sub.addr.0.wrapping_sub(self.level_offsets[level as usize]));
        let stride = self.stride >> level;
        if self.is_tiled {
            let row_pixels = stride * 8;
            let x = first_pixel % row_pixels / 8;
            let y = first_pixel / row_pixels * 8;
            let height = self.height >> level;
            Rect {
                left: x,
                top: height.wrapping_sub(y),
                right: x.wrapping_add(sub.width),
                bottom: height.wrapping_sub(y.wrapping_add(sub.height)),
            }
        } else {
            let (x, y) = (first_pixel % stride, first_pixel / stride);
            Rect { left: x, top: y.wrapping_add(sub.height), right: x.wrapping_add(sub.width), bottom: y }
        }
    }
    pub fn scaled_sub_rect(&self, sub: &Self) -> Rect<u32> {
        self.scale.rect(&self.sub_rect(sub))
    }

    /// The smallest surface of whole tiles or rows that covers the range, which has to lie in one level.
    pub fn from_interval(&self, range: Interval) -> Self {
        let level = self.level_of(range.start);
        assert!(
            level == self.level_of(range.end)
                || range.end == self.end
                || self.level_offsets.get(level as usize + 1) == Some(&range.end.0),
            "{range:x?} is in more than one level"
        );
        assert!(self.stride == self.width || level == 0);
        let mut params = self.clone();
        params.width >>= level;
        params.stride >>= level;

        let row_height = if self.is_tiled { 8 } else { 1 };
        let row_bytes = self.bytes_in_pixels(params.stride * row_height);
        let base = self.level_offsets[level as usize];
        let aligned = |size| {
            let start = base.wrapping_add(align_down(range.start.0.wrapping_sub(base), size));
            let end = base.wrapping_add(align_up(range.end.0.wrapping_sub(base), size));
            (start, end.wrapping_sub(start))
        };

        let (start, bytes) = aligned(row_bytes);
        if bytes > row_bytes {
            params.addr = PAddr(start);
            params.height = bytes / self.bytes_in_pixels(params.stride);
        } else {
            assert_eq!(bytes, row_bytes, "an empty range has no surface");
            let (start, bytes) = aligned(self.block_bytes());
            params.addr = PAddr(start);
            params.width = self.pixels_in_bytes(bytes) / row_height;
            params.stride = params.width;
            params.height = row_height;
        }
        params.levels = 1;
        params.update();
        params
    }

    /// From the first to the last byte of the tiles or pixels of `rect` (in guest pixels). Empty for an empty one.
    pub fn interval_of_rect(&self, rect: &Rect<u32>, level: u32) -> Interval {
        if rect.width() == 0 || rect.height() == 0 {
            return PAddr(0)..PAddr(0);
        }
        // In a tiled surface a tile is 64 pixels in a row.
        let (rect, stride) = if self.is_tiled {
            let rect = Rect {
                left: align_down(rect.left, 8).wrapping_mul(8),
                top: align_up(rect.top, 8) / 8,
                right: align_up(rect.right, 8).wrapping_mul(8),
                bottom: align_down(rect.bottom, 8) / 8,
            };
            (rect, (self.stride * 8) >> level)
        } else {
            (*rect, self.stride >> level)
        };
        // The C++ takes the height of level 0 here, so a draw into a smaller one claims the memory behind it.
        let first_row = if self.is_tiled { ((self.height >> level) / 8).wrapping_sub(rect.top) } else { rect.bottom };
        let first = stride.wrapping_mul(first_row).wrapping_add(rect.left);
        // A game can turn the viewport over. The height can then come to 0 by the rounding, and the range ends before it
        // starts, which is as good as empty.
        let pixels = rect.height().wrapping_sub(1).wrapping_mul(stride).wrapping_add(rect.width());

        let base = self.level_offsets[level as usize];
        let at = |pixel| PAddr(base.wrapping_add(self.bytes_in_pixels(pixel)));
        at(first)..at(first.wrapping_add(pixels))
    }
    pub fn level_interval(&self, level: u32) -> Interval {
        assert!(level < self.levels);
        let end = if level == self.levels - 1 { self.end } else { PAddr(self.level_offsets[level as usize + 1]) };
        PAddr(self.level_offsets[level as usize])..end
    }
    /// 0 for an address outside.
    pub fn level_of(&self, addr: PAddr) -> u32 {
        if !(self.addr..=self.end).contains(&addr) {
            return 0;
        }
        (1..self.levels).rev().find(|level| self.level_offsets[*level as usize] <= addr.0).unwrap_or(0)
    }

    pub fn rect(&self, level: u32) -> Rect<u32> {
        Rect { left: 0, top: self.height >> level, right: self.width >> level, bottom: 0 }
    }
    pub fn scaled_rect(&self, level: u32) -> Rect<u32> {
        Rect { left: 0, top: self.scaled_height() >> level, right: self.scaled_width() >> level, bottom: 0 }
    }
    pub fn scaled_width(&self) -> u32 {
        self.scale.x(self.width as i32) as u32
    }
    pub fn scaled_height(&self) -> u32 {
        self.scale.y(self.height as i32) as u32
    }
    /// Whether the host's image is of another size than the guest's: at a resolution scale, or at the console's own
    /// with half of it along an axis (fewer host pixels than guest pixels).
    pub fn is_scaled(&self) -> bool {
        self.scale != SurfaceScale::default()
    }

    /// The name of its image as it is now.
    pub fn debug_name(&self) -> String {
        self.debug_name_of(self.is_scaled(), self.custom_format.is_some(), self.samples)
    }
    /// The name of one of its images.
    pub fn debug_name_of(&self, scaled: bool, custom: bool, samples: u8) -> String {
        let (width, height) =
            if scaled { (self.scaled_width(), self.scaled_height()) } else { (self.width, self.height) };
        format!(
            "Surface: {width}x{height} {} {samples} samples {} levels from {:#x} to {:#x} ({}{})",
            self.format.name(),
            self.levels,
            self.addr.0,
            self.end.0,
            if custom { "custom," } else { "" },
            if scaled { "scaled" } else { "unscaled" },
        )
    }
}
