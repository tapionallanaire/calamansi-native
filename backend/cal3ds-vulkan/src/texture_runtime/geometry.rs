// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-texture-runtime`: rectangles of images: what is left of one, what a blit reads, where two images differ.

use cal3ds_common::math::Rect;
use cal3ds_video::surface::{TextureBlit, TextureCopy};

/// Pixels of an image. Empty unless `x0 < x1` and `y0 < y1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Area {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}
/// What cutting one area off another leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cut {
    Untouched,
    Gone,
    Shrunk(Area),
    /// It is no rectangle.
    Ragged,
}
impl Area {
    /// Whichever way round its edges are.
    pub fn of(rect: &Rect<u32>) -> Self {
        Self {
            x0: rect.left.min(rect.right),
            y0: rect.bottom.min(rect.top),
            x1: rect.left.max(rect.right),
            y1: rect.bottom.max(rect.top),
        }
    }
    pub fn whole((width, height): (u32, u32)) -> Self {
        Self { x0: 0, y0: 0, x1: width, y1: height }
    }
    pub fn within(self, (width, height): (u32, u32)) -> Self {
        Self { x0: self.x0.min(width), y0: self.y0.min(height), x1: self.x1.min(width), y1: self.y1.min(height) }
    }
    pub fn rect(self) -> Rect<u32> {
        Rect { left: self.x0, top: self.y1, right: self.x1, bottom: self.y0 }
    }
    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    pub fn size(&self) -> (u32, u32) {
        (self.x1.saturating_sub(self.x0), self.y1.saturating_sub(self.y0))
    }
    pub fn pixels(&self) -> u64 {
        let (width, height) = self.size();
        u64::from(width) * u64::from(height)
    }
    pub fn touches(&self, other: &Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }
    pub fn holds(&self, other: &Self) -> bool {
        self.x0 <= other.x0 && self.y0 <= other.y0 && self.x1 >= other.x1 && self.y1 >= other.y1
    }
    fn with(self, other: &Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }
    pub fn without(self, cut: &Self) -> Cut {
        if !self.touches(cut) {
            return Cut::Untouched;
        }
        if cut.holds(&self) {
            return Cut::Gone;
        }
        if cut.x0 <= self.x0 && cut.x1 >= self.x1 {
            if cut.y0 <= self.y0 {
                return Cut::Shrunk(Self { y0: cut.y1, ..self });
            }
            if cut.y1 >= self.y1 {
                return Cut::Shrunk(Self { y1: cut.y0, ..self });
            }
        }
        if cut.y0 <= self.y0 && cut.y1 >= self.y1 {
            if cut.x0 <= self.x0 {
                return Cut::Shrunk(Self { x0: cut.x1, ..self });
            }
            if cut.x1 >= self.x1 {
                return Cut::Shrunk(Self { x1: cut.x0, ..self });
            }
        }
        Cut::Ragged
    }
    /// What of this lies outside `hole`, in up to four pieces: below, above, left and right.
    pub fn around(self, hole: &Self) -> impl Iterator<Item = Self> {
        let Self { x0, y0, x1, y1 } = self;
        let (low, high) = (hole.y0.max(y0), hole.y1.min(y1));
        let pieces = [
            Self { x0, y0, x1, y1: hole.y0.min(y1) },
            Self { x0, y0: hole.y1.max(y0), x1, y1 },
            Self { x0, y0: low, x1: hole.x0.min(x1), y1: high },
            Self { x0: hole.x1.max(x0), y0: low, x1, y1: high },
        ];
        pieces.into_iter().filter(|piece| !piece.is_empty())
    }
    /// What of an image lies outside this, in up to four pieces: the strips beside it over all the rows, and what is
    /// below and above it between them. The same pieces each time a game overwrites the same area.
    pub fn strips_beside(self, (width, height): (u32, u32)) -> impl Iterator<Item = Self> {
        let Self { x0, y0, x1, y1 } = self;
        let pieces = [
            Self { x0: 0, y0: 0, x1: x0, y1: height },
            Self { x0: x1, y0: 0, x1: width, y1: height },
            Self { x0, y0: 0, x1, y1: y0 },
            Self { x0, y0: y1, x1, y1: height },
        ];
        pieces.into_iter().filter(|piece| !piece.is_empty())
    }
}

/// Where the second image of a surface may differ from the one the surface is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Differs {
    /// Also while there is no second image.
    Everywhere,
    /// Nowhere, if that is empty.
    Within(Area),
}
impl Differs {
    pub const NOWHERE: Self = Self::Within(Area { x0: 0, y0: 0, x1: 0, y1: 0 });

    pub fn note(&mut self, written: Area) {
        if let Self::Within(area) = self {
            *area = if area.is_empty() { written } else { area.with(&written) };
        }
    }
    pub fn area(&self, size: (u32, u32)) -> Area {
        match self {
            Self::Everywhere => Area::whole(size),
            Self::Within(area) => area.within(size),
        }
    }
}

/// Whether a pixel of the destination is a pixel of the source, turned over or not.
pub(super) fn is_one_to_one(blit: &TextureBlit) -> bool {
    let (src, dst) = (&blit.src_rect, &blit.dst_rect);
    (blit.src_level, blit.dst_level, blit.src_layer, blit.dst_layer) == (0, 0, 0, 0)
        && src.left.abs_diff(src.right) == dst.left.abs_diff(dst.right)
        && src.top.abs_diff(src.bottom) == dst.top.abs_diff(dst.bottom)
}
/// Where in the source of a one-to-one blit a rectangle of its destination comes from. Left and right, or top and
/// bottom, come out the other way round where the blit turns over.
pub(super) fn source_of(blit: &TextureBlit, rect: &Rect<u32>) -> Rect<u32> {
    let map = |value: u32, dst: (u32, u32), src: (u32, u32)| {
        let offset = value.wrapping_sub(dst.0);
        if (dst.1 >= dst.0) == (src.1 >= src.0) { src.0.wrapping_add(offset) } else { src.0.wrapping_sub(offset) }
    };
    let (src, dst) = (&blit.src_rect, &blit.dst_rect);
    let x = |value| map(value, (dst.left, dst.right), (src.left, src.right));
    let y = |value| map(value, (dst.bottom, dst.top), (src.bottom, src.top));
    Rect { left: x(rect.left), top: y(rect.top), right: x(rect.right), bottom: y(rect.bottom) }
}
pub(super) fn pixels_of(blit: &TextureBlit) -> u64 {
    u64::from(blit.dst_rect.width()) * u64::from(blit.dst_rect.height())
}

fn at((x, y): (u32, u32), (width, height): (u32, u32)) -> Rect<u32> {
    Rect { left: x, top: y + height, right: x + width, bottom: y }
}
pub(super) fn copied_from(copy: &TextureCopy) -> Rect<u32> {
    at(copy.src_offset, copy.extent)
}
pub(super) fn copied_to(copy: &TextureCopy) -> Rect<u32> {
    at(copy.dst_offset, copy.extent)
}
/// A blit between rectangles of the same size as a copy.
pub(super) fn as_copy(blit: &TextureBlit) -> TextureCopy {
    let (src, dst) = (Area::of(&blit.src_rect), Area::of(&blit.dst_rect));
    TextureCopy {
        src_level: blit.src_level,
        dst_level: blit.dst_level,
        src_layer: blit.src_layer,
        dst_layer: blit.dst_layer,
        src_offset: (src.x0, src.y0),
        dst_offset: (dst.x0, dst.y0),
        extent: (blit.src_rect.width(), blit.src_rect.height()),
    }
}

/// The first row of a rectangle in an image whose rows go from the top, for one counted from the bottom.
pub(super) fn row_from_top(height: u32, level: u32, bottom: u32, rows: u32) -> u32 {
    (height >> level).max(1).wrapping_sub(bottom).wrapping_sub(rows)
}

/// The sizes that a picture is halved to, down from `size`, so long as at least `detail` is left, and at most `levels` of
/// them.
pub(super) fn halvings(size: (u32, u32), detail: (u32, u32), levels: u32) -> impl Iterator<Item = (u32, u32)> {
    let next = move |&(width, height): &(u32, u32)| {
        let half = (width / 2, height / 2);
        (half.0 >= detail.0 && half.1 >= detail.1).then_some(half)
    };
    std::iter::successors(Some(size), next).take(levels as usize)
}

/// Takes the pixels of depth and stencil apart, in place: 4 bytes of depth each, and behind all of them a byte of stencil
/// each, for which there is a fifth byte a pixel. Gives the offset of the stencil.
pub(super) fn unpack_depth_stencil(data: &mut [u8], as_float: bool) -> u32 {
    let end = data.len() / 5 * 4;
    let (depth, stencil) = data.split_at_mut(end);
    for (pixel, stencil) in depth.as_chunks_mut::<4>().0.iter_mut().zip(stencil) {
        let value = u32::from_le_bytes(*pixel);
        *stencil = value as u8;
        let depth = value >> 8;
        *pixel = if as_float { (depth as f32 / 16777215.0).to_le_bytes() } else { depth.to_le_bytes() };
    }
    end as u32
}
