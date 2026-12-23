// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: fills, display transfers and texture copies of the emulated GPU, done on the host's.

use super::lookup::Want;
use super::validate::How;
use super::*;
use crate::policies::TiledCopy;
use crate::surface::{SplitTiledTexCopy, TextureBlit, length};
use cal3ds_pica::regs::ScalingMode;

/// A surface that a copy takes from or goes to, with the level.
#[derive(Clone, Copy)]
struct End {
    id: SlotId,
    level: u32,
}

impl<R: Runtime> RasterizerCache<R> {
    pub(super) fn fill_memory(&mut self, runtime: &mut R, config: &MemoryFillConfig) -> bool {
        let (addr, end) = (config.start_address(), config.end_address());
        if addr.is_null() || end <= addr {
            return false;
        }
        let params = SurfaceParams {
            addr,
            end,
            size: end.0 - addr.0,
            kind: SurfaceType::Fill,
            // A match for every scale.
            scale: SurfaceScale { scale: ResolutionScale::from_steps(u16::MAX.into()), ..Default::default() },
            ..Default::default()
        };
        let size = match (config.fill_32bit(), config.fill_24bit()) {
            (true, _) => 4,
            (_, true) => 3,
            _ => 2,
        };
        let mut surface = runtime.create_surface(&params, 0);
        surface.base_mut().fill = Some((config.value_32bit().to_le_bytes(), size));
        let id = self.surfaces.insert(surface);
        self.register(id);
        self.invalidate(runtime, addr, params.size, id);
        true
    }

    pub(super) fn transfer(&mut self, runtime: &mut R, config: &DisplayTransferConfig) -> bool {
        let halves = (config.scaling() != ScalingMode::NO_SCALE, config.scaling() == ScalingMode::SCALE_XY);
        let formats = [config.input_format(), config.output_format()].map(|format| PixelFormat::of_gpu(format.0));
        let (width, height) = (config.output_width(), config.output_height());
        let half = |size: u32, is_halved| if is_halved { size / 2 } else { size };
        if formats.contains(&PixelFormat::Invalid) || half(width, halves.0) == 0 || half(height, halves.1) == 0 {
            return false;
        }

        if width > config.input_width() {
            // The rows run on into the next ones. (The C++ takes what is beside the image.)
            return false;
        }

        let mut source = SurfaceParams {
            addr: config.physical_input_address(),
            width,
            stride: config.input_width(),
            height,
            is_tiled: !config.input_linear(),
            format: formats[0],
            ..Default::default()
        };
        source.update();
        self.note_transfer_source(&source, halves);

        let mut dest = SurfaceParams {
            addr: config.physical_output_address(),
            width: half(width, halves.0),
            height: half(height, halves.1),
            is_tiled: config.input_linear() != config.dont_swizzle(),
            format: formats[1],
            ..Default::default()
        };
        dest.update();
        // Flipping and cropping at once gives a skewed picture on the console, and some games need that to look right.
        if config.flip_vertically() && config.crop_input_lines() {
            let skipped = config.input_width().wrapping_sub(width).wrapping_mul(height - 1);
            dest.addr = dest.addr.offset(skipped.wrapping_mul(config.output_format().bytes_per_pixel()));
        }

        let (source_id, mut src_rect) = self.surface_sub_rect(runtime, &source, ScaleMatch::Ignore, true);
        if !source_id.is_some() {
            return false;
        }
        dest.scale.scale = self.params(source_id).scale.scale;
        dest.samples = self.params(source_id).samples;

        let screen = self.screen_of(&(dest.addr..dest.addr.offset(dest.size)));
        let scale_match = self.match_for_copy(&source.interval(), screen);
        let (dest_id, dst_rect) = self.surface_sub_rect(runtime, &dest, scale_match, false);
        if !dest_id.is_some() {
            return false;
        }
        let (from, to) = (self.params(source_id), self.params(dest_id));
        if (from.is_tiled != to.is_tiled) != config.flip_vertically() {
            std::mem::swap(&mut src_rect.top, &mut src_rect.bottom);
        }
        if !from.format.is_blittable_to(to.format) {
            return false;
        }

        // A transfer that halves a picture averages the pixels it merges, two or four of them. (The host's blit took one of
        // them: a game that draws at twice the size to smooth its edges had them back, and what a game shrinks to blur came
        // out grainy.)
        let averages = halves.0;
        // One that halves a picture both ways into the memory right behind it makes the next level of a texture's mipmaps,
        // which is how a game gets small pictures of the scene it has drawn to blur it with (Fire Emblem: Awakening for its
        // depth of field: three levels below a copy of the top screen, then sampled a few texels apart). What reads such a
        // level counts on a picture of that many pixels. At a resolution scale the level has that many times the pixels
        // each way, and halved from the level above it has that much more detail too: the few samples of the game's blur
        // then stand apart, as copies of the scene's outlines beside them (at 6x, pale doubles of the characters some
        // twenty pixels off). So the level is given the picture the console would have there, in however many pixels.
        let is_next_level = halves.1 && dest.addr == source.end && source.format == dest.format;
        // The same goes for a small picture that a filter then steps through by its texels, wherever it lies: a blur that takes
        // each texel and the ones beside it counts on texels as large as its steps. (The Legend of Zelda: Majora's Mask 3D
        // marks what glows, shrinks that to 64x128 with a draw and to 32x64 with a transfer that lands 128 bytes behind its
        // source, then blurs it four times each way with taps one texel apart and adds it over the scene. At 7x the taps
        // were seven sharp pixels apart: every bright thing stood beside itself as a grid of copies.)
        let has_console_detail = is_next_level || averages && self.is_texel_stepped(&dest);
        let blit = TextureBlit {
            src_level: from.level_of(source.addr),
            dst_level: to.level_of(dest.addr),
            src_rect,
            dst_rect,
            averages,
            detail: if has_console_detail { (dest.width, dest.height) } else { (0, 0) },
            ..Default::default()
        };
        self.blit(runtime, source_id, dest_id, &blit);
        self.invalidate(runtime, dest.addr, dest.size, dest_id);
        true
    }

    pub(super) fn copy_texture(&mut self, runtime: &mut R, config: &DisplayTransferConfig) -> bool {
        let sizes = config.texture_copy();
        let copy_size = sizes.size() & !15;
        let Some((input_width, input_gap)) = rows_of(copy_size, sizes.input_width(), sizes.input_gap()) else {
            return false;
        };
        let Some((output_width, output_gap)) = rows_of(copy_size, sizes.output_width(), sizes.output_gap()) else {
            return false;
        };

        // In bytes.
        let mut source = SurfaceParams {
            addr: config.physical_input_address(),
            stride: input_width + input_gap,
            width: input_width,
            height: copy_size / input_width,
            ..Default::default()
        };
        source.size = (source.height - 1).wrapping_mul(source.stride).wrapping_add(source.width);
        source.end = source.addr.offset(source.size);
        if source.end < source.addr {
            return false;
        }

        let mut split = None;
        let (mut source_id, src_rect) = self.copy_source(runtime, &source);
        if !source_id.is_some()
            && input_gap == 0
            && output_gap == 0
            && let Some((id, strips)) = self.split_source(&source)
        {
            self.validate(runtime, id, source.addr, source.size);
            (source_id, split) = (id, Some(strips));
        }
        if !source_id.is_some() {
            return false;
        }

        let from = self.params(source_id).clone();
        self.note_full_size_use(&from);
        let (width, height) =
            split.map_or((src_rect.width(), src_rect.height()), |strips| (strips.copy_width, strips.copy_height));
        let (row_height, block) = if from.is_tiled { (8, 64) } else { (1, 1) };
        if output_gap != 0
            && (output_width != from.bytes_in_pixels(width) * row_height
                || !output_gap.is_multiple_of(from.bytes_in_pixels(block)))
        {
            return false;
        }

        let mut dest = SurfaceParams { custom_format: None, ..from.clone() };
        dest.addr = config.physical_output_address();
        dest.width = width;
        dest.height = height;
        dest.stride = width + from.pixels_in_bytes(output_gap / row_height);
        // One level is copied. (The C++ gives the destination as many as the source has, unless it is in two strips, and then
        // takes the memory behind the copy for levels that it has the newest of, although nothing was written to them.)
        dest.levels = 1;
        let is_shrunk = self.texel_stepped.averages(
            &TiledCopy {
                target: buffer_of(&dest),
                target_is_tiled: dest.is_tiled,
                target_levels: dest.levels,
                output_gap,
                source_is_native: from.scale.scale.is_native(),
            },
            self.frame,
        );
        if is_shrunk {
            dest.scale.scale = ResolutionScale::ONE;
        }
        dest.update();

        let tall = if is_shrunk { None } else { self.taller_destination(runtime, &dest) };
        let screen = self.screen_of(&dest.interval());
        let mut scale_match = self.match_for_copy(&source.interval(), screen);
        if is_shrunk {
            scale_match = ScaleMatch::Exact;
        }
        let mut dest_id = match tall {
            Some(id) => id,
            None => self.surface_sub_rect(runtime, &dest, scale_match, false).0,
        };
        if !dest_id.is_some() {
            return false;
        }
        if output_gap != 0 {
            dest_id = self.first_of_columns(dest_id, &dest, row_height);
        }

        // A copy with an output gap writes rows of the destination and leaves the bytes between them as they are. To hand
        // the whole range over to the destination afterwards is simple, but then it has to have what is in the gaps. If that
        // would mean to read another surface back from the GPU, the gaps stay with who has them and only the rows change
        // hands. Games put images together out of columns with such copies, where nobody ever looks at what was there.
        let output_stride = output_width + output_gap;
        let output_rows = copy_size / output_width;
        let has_gaps = |cache: &Self| {
            (1..output_rows).all(|row| {
                let end = dest.addr.offset(row * output_stride);
                cache.base(dest_id).is_valid(&(PAddr(end.0 - output_gap)..end))
            })
        };
        let only_rows = output_gap != 0 && !has_gaps(self) && {
            let how = How { download: false, ..Default::default() };
            !self.validate_as(runtime, dest_id, dest.addr, dest.size, how)
        };

        // What was brought can have raised the scale. (The C++ goes on with the rectangle of before, and writes to the wrong
        // place.) Pixels of two scales are not copied: the caller then does without the GPU.
        let dst_rect = self.params(dest_id).scaled_sub_rect(&dest);
        let (now, to) = (self.params(source_id), self.params(dest_id));
        let src_rect = now.scale.rect(&src_rect);
        if to.kind == SurfaceType::Texture || !now.format.is_blittable_to(to.format) {
            return false;
        }
        let ends = (
            End { id: source_id, level: split.map_or_else(|| now.level_of(source.addr), |strips| strips.level) },
            End { id: dest_id, level: to.level_of(dest.addr) },
        );
        if let Some(strips) = split {
            if !self.copy_strips(runtime, ends, &strips, &dest, is_shrunk) {
                return false;
            }
        } else if !self.copy_part(runtime, ends, (src_rect, dst_rect), (width, height), is_shrunk) {
            return false;
        }

        if only_rows {
            self.invalidate_rows(runtime, dest.addr, (output_width, output_stride, output_rows), dest_id);
        } else {
            self.invalidate(runtime, dest.addr, dest.size, dest_id);
        }
        true
    }

    /// The surface that has all of a texture copy's source, up to date, and which rectangle of guest pixels it is.
    fn copy_source(&mut self, runtime: &mut R, source: &SurfaceParams) -> (SlotId, Rect<u32>) {
        let id = self.find_match(source, ScaleMatch::Ignore, Want::TexCopy);
        if !id.is_some() {
            return (id, Rect::default());
        }
        self.validate(runtime, id, source.addr, source.size);
        let has = self.params(id);
        let part = if source.width != source.stride {
            let row_height = if has.is_tiled { 8 } else { 1 };
            SurfaceParams {
                width: has.pixels_in_bytes(source.width) / row_height,
                stride: has.pixels_in_bytes(source.stride) / row_height,
                height: source.height * row_height,
                ..source.clone()
            }
        } else {
            has.from_interval(source.interval())
        };
        (id, has.sub_rect(&part))
    }
    /// The best surface that has the source in two strips, by the order of [`Self::find_match`].
    fn split_source(&self, source: &SurfaceParams) -> Option<(SlotId, SplitTiledTexCopy)> {
        type Rank = (ResolutionScale, u8, bool, u32);
        let range = source.interval();
        let mut best: Option<(Rank, SlotId, SplitTiledTexCopy)> = None;
        for id in self.surfaces_in(source.addr, source.size) {
            let base = self.base(id);
            let has = &base.params;
            let Some(strips) = has.split_tiled_tex_copy(source.addr, source.size) else { continue };
            let rank = (has.scale.scale, has.samples, base.is_valid(&range), length(&has.interval()));
            if best.is_none_or(|(best, ..)| rank > best) {
                best = Some((rank, id, strips));
            }
        }
        best.map(|(_, id, strips)| (id, strips))
    }

    /// A game copies its finished picture of 240x400 into a texture of 256x512 and draws it back from there, pixel for
    /// pixel. A destination made for the rows that are copied is a surface of 256x400, the texture is then another one, and
    /// a texture that is no surface already is made at the console's size: a scene rendered at seven times the console's
    /// size was shown at the console's (Castlevania: Lords of Shadow - Mirror of Fate). So the destination is made with the
    /// most rows its buffer was sampled with of late, at the scale of what is copied, and the texture is that surface.
    fn taller_destination(&mut self, runtime: &mut R, dest: &SurfaceParams) -> Option<SlotId> {
        if !dest.is_tiled {
            return None;
        }
        let mut whole = SurfaceParams { width: dest.stride, ..dest.clone() };
        whole.update();
        let rows = self.note_shape_copied(&whole)?;
        if !rows.is_multiple_of(8) || !whole.width.is_multiple_of(8) {
            return None;
        }
        whole.height = rows;
        whole.update();
        let is_known = self.find_match(&whole, ScaleMatch::Upscale, Want::Exact).is_some();
        let id = self.surface(runtime, &whole, ScaleMatch::Upscale, false);
        if !id.is_some() || !self.params(id).can_sub_rect(dest) {
            return None;
        }
        if !is_known {
            log::info!(
                target: "HW.GPU",
                "A texture copy's destination at {:08X} is made with the {rows} rows of {} it is sampled with ({} rows \
                 copied), at {}x",
                whole.addr.0,
                whole.width,
                dest.height,
                whole.scale.scale
            );
        }
        Some(id)
    }

    /// Images are put together out of columns. The column that comes first after a save state was loaded, or after everything
    /// was dropped, makes an image that begins with that column, in the middle of the rows of the image it is a part of.
    /// Both have the column from then on: it goes into the one that begins first and has the others as well, or the columns
    /// would be in two images that can only be copied to each other row by row, and what is shown would be read back from
    /// the GPU to be loaded again.
    fn first_of_columns(&self, found: SlotId, dest: &SurfaceParams, row_height: u32) -> SlotId {
        let row_bytes = dest.bytes_in_pixels(dest.stride) * row_height;
        self.surfaces_in(dest.addr, dest.size).into_iter().fold(found, |first, id| {
            let (begins, has) = (self.params(first), self.params(id));
            let is_first = has.addr < begins.addr
                && has.levels == 1
                && has.kind != SurfaceType::Texture
                && (has.stride, has.scale, has.samples) == (begins.stride, begins.scale, begins.samples)
                && !(begins.addr.0 - has.addr.0).is_multiple_of(row_bytes)
                && has.can_sub_rect(dest);
            if is_first { id } else { first }
        })
    }

    /// `rects` are in host pixels, `detail` is the size in guest pixels.
    fn copy_part(
        &mut self,
        runtime: &mut R,
        (from, to): (End, End),
        rects: (Rect<u32>, Rect<u32>),
        detail: (u32, u32),
        is_shrunk: bool,
    ) -> bool {
        let (src, dst) = rects;
        let averages = is_shrunk && self.is_shrinking(from.id, to.id);
        let same_size = (src.width(), src.height()) == (dst.width(), dst.height());
        if averages || self.params(from.id).scale == self.params(to.id).scale && !same_size {
            let blit = TextureBlit {
                src_level: from.level,
                dst_level: to.level,
                src_rect: src,
                dst_rect: dst,
                averages,
                detail: if averages { detail } else { (0, 0) },
                ..Default::default()
            };
            self.blit(runtime, from.id, to.id, &blit);
        } else if src.width() != dst.width() {
            log::error!(
                target: "HW.GPU",
                "Surface source and destination width mismatch, skipping... src_width={}, dst_width={}",
                src.width(),
                dst.width()
            );
            return false;
        } else {
            self.copy_rect(runtime, (from.id, from.level, src), (to.id, to.level, dst));
        }
        true
    }
    fn copy_strips(
        &mut self,
        runtime: &mut R,
        ends: (End, End),
        strips: &SplitTiledTexCopy,
        dest: &SurfaceParams,
        is_shrunk: bool,
    ) -> bool {
        let (from, to) = (self.params(ends.0.id), self.params(ends.1.id));
        let whole = to.sub_rect(dest);
        let border = whole.left + strips.dst_left_width;
        let left = (from.scale.rect(&strips.src_left_strip), to.scale.rect(&Rect { right: border, ..whole }));
        let right = (from.scale.rect(&strips.src_right_strip), to.scale.rect(&Rect { left: border, ..whole }));

        // Both or none.
        let shrinks = is_shrunk && self.is_shrinking(ends.0.id, ends.1.id);
        let fits = |(src, dst): &(Rect<u32>, Rect<u32>)| {
            shrinks || from.scale == to.scale || (src.width(), src.height()) == (dst.width(), dst.height())
        };
        if !fits(&left) || !fits(&right) || !shrinks && from.samples != to.samples {
            return false;
        }
        let height = strips.copy_height;
        self.copy_part(runtime, ends, left, (strips.dst_left_width, height), is_shrunk);
        self.copy_part(runtime, ends, right, (strips.copy_width - strips.dst_left_width, height), is_shrunk);
        true
    }
    fn is_shrinking(&self, from: SlotId, to: SlotId) -> bool {
        self.params(to).scale.scale.is_native() && !self.params(from).scale.scale.is_native()
    }
}

/// Bytes of a row and of the gap behind it, from the registers with units of 16 bytes. `None` for what is no copy.
fn rows_of(copy_size: u32, width: u32, gap: u32) -> Option<(u32, u32)> {
    let (width, gap) = (width * 16, gap * 16);
    if copy_size == 0 || width == 0 && gap != 0 {
        return None;
    }
    if gap == 0 || width >= copy_size {
        return Some((copy_size, 0));
    }
    copy_size.is_multiple_of(width).then_some((width, gap))
}
