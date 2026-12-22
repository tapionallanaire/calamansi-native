// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: brings a surface up to date from other surfaces, the texture pack or guest memory.

use super::lookup::Want;
use super::*;
use crate::codec;
use crate::custom_textures::Material;
use crate::surface::{Regions, TextureBlit, TextureCopy, TextureRelayout, contains, flag, overlap};
use cal3ds_common::hitch_tracker::{Category, ScopeMode};
use cal3ds_common::logging::trace_markers::{Counter, trace, trace_count, trace_detail};
use cal3ds_common::math::city_hash64;
use cal3ds_mem::GpuUse;
use cal3ds_pica::frame_state;

/// How a range is made valid.
#[derive(Clone, Copy, Debug)]
pub(super) struct How {
    /// Another surface may be read back from the GPU. Without this the work stops there, and what was validated up to that
    /// point stays valid.
    pub download: bool,
    /// Without this the caller overwrites the range before anything reads it: it counts as valid and nothing is brought
    /// to it.
    pub contents: bool,
    /// The surface is a screen's image of a buffer that the other screen has an image of as well, at that screen's scale.
    /// What the other image holds is the other screen's picture and stays where it is.
    pub own_screen: bool,
}
impl Default for How {
    fn default() -> Self {
        Self { download: true, contents: true, own_screen: false }
    }
}

/// A picture of a texture pack that goes into a surface when it is decoded, some frames later.
#[derive(Clone, Debug)]
pub(super) struct CustomUpload {
    surface: SlotId,
    /// The surface as it was.
    expected: SurfaceParams,
    /// The guest pixels, and their hash.
    part: SurfaceParams,
    hash: u64,
    level: u32,
}

fn has_same_size(a: &Rect<u32>, b: &Rect<u32>) -> bool {
    (a.width(), a.height()) == (b.width(), b.height())
}

impl<R: Runtime> RasterizerCache<R> {
    pub(super) fn validate(&mut self, runtime: &mut R, id: SlotId, addr: PAddr, size: u32) -> bool {
        self.validate_as(runtime, id, addr, size, How::default())
    }
    /// `false` if it stopped, see [`How::download`].
    pub(super) fn validate_as(&mut self, runtime: &mut R, id: SlotId, addr: PAddr, size: u32, how: How) -> bool {
        let range = addr..addr.offset(size);
        let base = self.base(id);
        if size == 0 || base.is_valid(&range) {
            return true;
        }
        debug_assert!(base.params.kind != SurfaceType::Fill, "a fill is always valid where it is asked for");
        let missing = base.invalid.clipped(&range);
        if !how.contents
            && let Some(cleared) = self.clear_never_given(runtime, id, &missing)
        {
            // What the range holds is replaced before anything reads it: a draw that covers its viewport and writes depth
            // and stencil anew in every pixel. So nothing is brought to it, not from another surface and not from guest
            // memory, which would first have every surface that holds newer bytes of the range read back from the GPU. A
            // game that renders small colour targets into the memory of its depth buffer between frames paid five such
            // readbacks a frame, two thirds of the frame's time on a slow GPU, for depth values that no pixel ever saw.
            // The draw then makes this surface the owner of the range, and the others lose it without being read.
            //
            // The range is whole rows. Of a viewport narrower than the surface, the pixels beside it keep what the image
            // had there, where the long way round would have put what the range's bytes mean in this format. Nothing reads
            // those either until a draw with a wider viewport comes, which finds old depth values there.
            frame_state::line(|| {
                format!(
                    "cache takes {} @{:08X} +{size:X} without what it held: all of it is about to be overwritten{}",
                    self.params(id).format.name(),
                    addr.0,
                    if cleared { "; what the image never held anything for is cleared" } else { "" }
                )
            });
            self.mark_valid(id, range);
            return true;
        }

        runtime.begin_scope("RasterizerCache::validate");
        let done = self.bring_all(runtime, id, addr, missing, how);
        runtime.end_scope();
        done
    }
    fn bring_all(&mut self, runtime: &mut R, id: SlotId, addr: PAddr, mut missing: Regions, how: How) -> bool {
        let mut level = self.params(id).level_of(addr);
        while let Some(first) = missing.iter().next() {
            // One level after the other.
            let part = overlap(first, &self.params(id).level_interval(level));
            if part.is_empty() {
                level += 1;
                continue;
            }
            let Some(brought) = self.bring(runtime, id, part, how) else { return false };
            self.mark_valid(id, brought.clone());
            missing.remove(brought);
        }

        // Filtered levels often look really bad. They are better made from the first one.
        if level != 0 && !self.params(id).scale.scale.is_native() {
            runtime.generate_mipmaps(&mut self.surfaces[id]);
        }
        true
    }
    /// Brings some of the range to the surface and tells what. `None` for what takes a readback that is not wanted.
    fn bring(&mut self, runtime: &mut R, id: SlotId, range: Interval, how: How) -> Option<Interval> {
        let part = self.params(id).from_interval(range.clone());
        let source = self.find_match(&part, ScaleMatch::Ignore, Want::Copy(&range));
        if source.is_some()
            && source != id
            && let Some(copyable) = self.base(source).copyable(&part)
        {
            if how.own_screen
                && self.is_other_screens(source, id)
                && self.clear_never_given(runtime, id, &copyable.clone().into()).is_some()
            {
                frame_state::line(|| {
                    let (to, from) = (self.params(id), self.params(source));
                    format!(
                        "cache leaves {} @{:08X} s{} [{:08X}-{:08X}] as it is: what the image at s{} holds there is the \
                         other screen's picture",
                        to.format.name(),
                        to.addr.0,
                        to.scale.scale,
                        copyable.start.0,
                        copyable.end.0,
                        from.scale.scale
                    )
                });
            } else {
                self.copy_surface(runtime, source, id, &copyable);
            }
            return Some(copyable);
        }

        // A surface of another format with the same bits.
        if self.bring_by_reinterpretation(runtime, id, &part, &range) {
            frame_state::line(|| {
                format!(
                    "cache reinterpret -> {} {}x{} @{:08X}",
                    part.format.name(),
                    part.width,
                    part.height,
                    part.addr.0
                )
            });
            return Some(range);
        }
        // Games use memory again for surfaces of another shape, so the newest contents can be in surfaces that lay the same
        // bytes out differently. They are converted on the GPU. Not for a caller that can do without the old contents (a
        // texture copy with gaps): the conversion goes through the whole range, most of which that caller is about to
        // write.
        let whole = part.interval();
        if how.download && self.bring_by_relayout(runtime, id, &whole) {
            return Some(whole);
        }

        // At last from guest memory. If another surface has the newest of it, that goes there first, for which the CPU has
        // to wait until the GPU is done with everything so far.
        if !how.download
            && self.dirty.overlapping(&whole).any(|(_, owner)| self.params(owner).kind != SurfaceType::Fill)
        {
            return None;
        }
        frame_state::line(|| {
            let to = self.params(id);
            format!(
                "cache load-from-guest-memory {} {}x{} s{} @{:08X} tiled {} stride {} levels {} (surface {}x{} @{:08X})",
                part.format.name(),
                part.width,
                part.height,
                to.scale.scale,
                part.addr.0,
                to.is_tiled,
                to.stride,
                to.levels,
                to.width,
                to.height,
                to.addr.0
            )
        });
        // (The draw or copy this is for has been noted with what it reads.)
        self.write_back(runtime, whole.start, part.size);
        if !(self.uses_pack && self.load_custom(runtime, id, &part)) {
            self.upload(runtime, id, &part);
        }
        Some(whole)
    }

    /// For a range that is taken as valid without anything being brought to it. The parts that nothing was ever written to
    /// are not old values but memory as the image was made with, and the GPU must not be handed that to load or to draw
    /// into beside. They are cleared, which a render pass does as it begins and costs next to nothing.
    ///
    /// New Super Mario Bros. 2 draws its map into a target of 256x416 through a viewport of 240x400, from a clear that is
    /// drawn. The depth image, new with the scene, went to its first render pass with nothing in it, and the whole device
    /// reset, on an Adreno 650 with Turnip, three times out of three.
    ///
    /// `None`, and nothing done, if such a part is not whole rows. Else whether anything was cleared.
    fn clear_never_given(&mut self, runtime: &mut R, id: SlotId, regions: &Regions) -> Option<bool> {
        let base = self.base(id);
        let mut never_given = regions.clone();
        never_given.remove_all(&base.given);
        let params = &base.params;
        let is_depth = matches!(params.kind, SurfaceType::Depth | SurfaceType::DepthStencil);
        let clears: Vec<_> = never_given
            .iter()
            .map(|piece| {
                let rows = params.from_interval(piece.clone());
                (rows.interval() == *piece).then(|| TextureClear {
                    level: params.level_of(piece.start),
                    layer: 0,
                    rect: params.scaled_sub_rect(&rows),
                    value: if is_depth { ClearValue::Depth(1.0, 0) } else { ClearValue::Colour([0.0; 4]) },
                })
            })
            .collect::<Option<_>>()?;
        for clear in &clears {
            runtime.clear(&mut self.surfaces[id], clear);
        }
        Some(!clears.is_empty())
    }

    /// Whether the two are the images that the screens have of one buffer, each at the scale of its screen.
    ///
    /// What the draws of one screen find to bring into theirs is then the other screen's picture, which has been shown. It is
    /// not brought: each screen's draws make the whole of their viewport anew, as they have to on the console, where the
    /// other screen's picture would show through wherever they did not. This image keeps its own screen's picture of the
    /// frame before. (Games that do not begin a screen with a clear had the other screen's picture made seven times as
    /// large each way, or as small, once a frame: Captain Toad, Fire Emblem: Awakening, Kirby: Planet Robobot, Captain
    /// America, New Super Mario Bros. 2 and Mario Kart 7, 1 to 4 million pixels each time with the top screen at 7x and
    /// the bottom screen at 1x.)
    fn is_other_screens(&self, other: SlotId, own: SlotId) -> bool {
        let (from, to) = (self.base(other), self.params(own));
        let key = |params: &SurfaceParams| (params.kind, params.addr, params.stride, params.format, params.samples);
        let is_a_screens = |scale| scale == self.scales.top || scale == self.scales.bottom;
        key(&from.params) == key(to)
            && from.params.scale.scale != to.scale.scale
            && is_a_screens(from.params.scale.scale)
            && is_a_screens(to.scale.scale)
            && from.flags & flag::RENDER_TARGET != 0
    }
    /// Whether a surface stays at its scale when it is filled from one of a higher scale. Else it takes that on.
    ///
    /// Shadow maps and small blur targets are kept small on purpose. A render target, where the screens have scales of
    /// their own, has the scale of the screen it is drawn for, and what the other screen left in its memory comes to it at
    /// that scale.
    fn is_kept_small(&self, id: SlotId) -> bool {
        let params = self.params(id);
        params.scale.scale.is_native() && (self.is_native_shadow_map(params) || self.is_native_blur_target(params))
    }
    fn is_of_a_screen(&self, id: SlotId, samples: u8) -> bool {
        let base = self.base(id);
        self.screens_differ() && samples <= base.params.samples && base.flags & flag::RENDER_TARGET != 0
    }

    fn copy_surface(&mut self, runtime: &mut R, source: SlotId, dest: SlotId, range: &Interval) {
        let _trace = trace_detail("Surface::Copy");
        trace_count(Counter::SurfaceCopies, 1);
        let (from, to) = (self.params(source).clone(), self.params(dest).clone());
        frame_state::line(|| {
            let text = |params: &SurfaceParams| {
                let SurfaceParams { width, height, kind, addr, .. } = params;
                let format = if *kind == SurfaceType::Fill { "fill" } else { params.format.name() };
                format!("{format} {width}x{height} s{} t{} @{:08X}", params.scale.scale, *kind as u32, addr.0)
            };
            format!("cache copy {} -> {} [{:08X}-{:08X}]", text(&from), text(&to), range.start.0, range.end.0)
        });
        let part = to.from_interval(range.clone());
        debug_assert_eq!(part.interval(), *range);
        let (src_level, dst_level) = (from.level_of(range.start), to.level_of(range.start));

        if from.kind == SurfaceType::Fill {
            let value = self.base(source).clear_value(range.start, to.format);
            let clear = TextureClear { level: dst_level, layer: 0, rect: to.scaled_sub_rect(&part), value };
            runtime.clear(&mut self.surfaces[dest], &clear);
            return;
        }

        // Another surface takes its contents from this one. Unless that is the same guest surface at a different scale, the
        // contents are used for something other than being shrunk. The same buffer with more or fewer rows is not another
        // use by itself either: what counts is what the surface of that shape is then used for (`find_texture`).
        let key = |params: &SurfaceParams| (params.addr, params.stride, params.width, params.format);
        if key(&from) != key(&to) {
            self.note_full_size_use(&from);
        }

        let scale = from.scale.scale;
        let is_kept = self.is_kept_small(dest) || self.is_of_a_screen(dest, from.samples);
        if (scale > to.scale.scale || from.samples > to.samples) && !is_kept {
            runtime.scale_up(&mut self.surfaces[dest], scale, from.samples);
        }
        let src_rect = from.scaled_sub_rect(&part);
        let dst_rect = self.params(dest).scaled_sub_rect(&part);
        if scale != self.params(dest).scale.scale {
            self.screen_scales.note_pixels_between_scales(u64::from(dst_rect.width()) * u64::from(dst_rect.height()));
        }
        // The C++ compares with the scale from before it was raised: a surface that takes on another scale is blitted into,
        // which comes to the same picture.
        if from.scale == to.scale && has_same_size(&src_rect, &dst_rect) {
            self.copy_rect(runtime, (source, src_level, src_rect), (dest, dst_level, dst_rect));
        } else {
            let blit = TextureBlit { src_level, dst_level, src_rect, dst_rect, ..Default::default() };
            self.blit(runtime, source, dest, &blit);
        }
    }

    /// Copies a rectangle of host pixels to one of the same size.
    pub(super) fn copy_rect(
        &mut self,
        runtime: &mut R,
        (source, src_level, src): (SlotId, u32, Rect<u32>),
        (dest, dst_level, dst): (SlotId, u32, Rect<u32>),
    ) {
        let copy = TextureCopy {
            src_level,
            dst_level,
            src_offset: (src.left, src.bottom),
            dst_offset: (dst.left, dst.bottom),
            extent: (src.width(), src.height()),
            ..Default::default()
        };
        if let Some((from, to)) = self.surfaces.pair_mut(source, dest) {
            runtime.copy(from, to, &[copy]);
        } else {
            runtime.copy_within(&mut self.surfaces[source], &[copy]);
        }
    }
    pub(super) fn blit(&mut self, runtime: &mut R, source: SlotId, dest: SlotId, blit: &TextureBlit) {
        if let Some((from, to)) = self.surfaces.pair_mut(source, dest) {
            runtime.blit(from, to, blit);
            return;
        }
        // Within one surface, as for a level that is made from the one above. The runtime has no blit for that, so the level
        // goes through another surface.
        let params = SurfaceParams { custom_format: None, ..self.params(source).clone() };
        let extent = (params.scaled_width() >> blit.src_level, params.scaled_height() >> blit.src_level);
        let level = TextureCopy { src_level: blit.src_level, dst_level: blit.src_level, extent, ..Default::default() };
        let between = self.create(runtime, &params, 0);
        if let Some((from, between)) = self.surfaces.pair_mut(source, between) {
            runtime.copy(from, between, &[level]);
        }
        if let Some((between, to)) = self.surfaces.pair_mut(between, dest) {
            runtime.blit(between, to, blit);
        }
        self.sentence(runtime, between);
    }

    fn bring_by_reinterpretation(
        &mut self,
        runtime: &mut R,
        id: SlotId,
        part: &SurfaceParams,
        range: &Interval,
    ) -> bool {
        let source = self.find_match(part, ScaleMatch::Ignore, Want::Reinterpret(range));
        if source.is_some()
            && let Some(copyable) = self.base(source).copyable(part)
        {
            // What the source does not have of the range counts as valid too, as in the C++.
            #[cfg(test)]
            (self.figures.inexact += u32::from(!contains(&copyable, range)));
            let from = self.params(source).clone();
            let (scale, samples) = (from.scale.scale, from.samples);
            let own = self.params(id).scale.scale;
            if scale > own && self.is_kept_small(id) {
                return false;
            }
            let is_kept = self.is_of_a_screen(id, samples);
            if (scale > own || samples > self.params(id).samples) && !is_kept {
                runtime.scale_up(&mut self.surfaces[id], scale, samples);
            }
            if is_kept && scale != self.params(id).scale.scale {
                // Texel for texel only: between two scales the bits of one pixel have no place.
                self.screen_scales.note_reinterpret_between_scales();
                return false;
            }
            let to = self.params(id);
            if (from.scale.half_x, from.scale.half_y) != (to.scale.half_x, to.scale.half_y) {
                return false;
            }
            let part = to.from_interval(copyable);
            let (src, dst) = (from.scaled_sub_rect(&part), to.scaled_sub_rect(&part));
            let copy = TextureCopy {
                src_level: from.level_of(range.start),
                dst_level: to.level_of(range.start),
                src_offset: (src.left, src.bottom),
                dst_offset: (dst.left, dst.bottom),
                extent: (src.width().min(dst.width()), src.height().min(dst.height())),
                ..Default::default()
            };
            // Of a source at a lower scale only a part of the rectangle is written, as in the C++.
            #[cfg(test)]
            (self.figures.inexact += u32::from(!has_same_size(&src, &dst)));
            return self.surfaces.pair_mut(source, id).is_some_and(|(from, to)| runtime.reinterpret(from, to, &copy));
        }

        // What a surface with rows of another width has the newest of, if no fill is near, is taken as it is: nothing is
        // brought, and the range counts as valid.
        if self
            .surfaces_in(range.start, crate::surface::length(range))
            .into_iter()
            .any(|other| self.params(other).format == PixelFormat::Invalid)
            || !self.dirty.covers(range)
        {
            return false;
        }
        let owner = self.dirty.overlapping(range).next();
        let is_taken = owner.is_some_and(|(_, owner)| self.params(owner).stride != self.params(id).stride);
        #[cfg(test)]
        (self.figures.inexact += u32::from(is_taken));
        is_taken
    }

    /// Everything that is missing in the range has to come from surfaces that can be converted, and nothing from guest
    /// memory: an upload works in rectangles and would write over what is converted.
    fn bring_by_relayout(&mut self, runtime: &mut R, id: SlotId, range: &Interval) -> bool {
        let base = self.base(id);
        let to = base.params.clone();
        let is_plain = |params: &SurfaceParams| params.levels == 1 && params.stride == params.width && !params.is_cube;
        if !is_plain(&to) || to.scale.half_x || to.scale.half_y {
            return false;
        }
        let pixel_size = to.bytes_in_pixels(1);
        // Pixels of half a byte are not converted. (The C++ divides by 0 here.)
        if pixel_size == 0 {
            return false;
        }
        // (Below the surface the C++ goes by the remainder of a difference that wrapped round, which with pixels of three
        // bytes is another one: such a source came out with its channels moved.)
        let is_aligned = |addr: PAddr| addr.0.abs_diff(to.addr.0).is_multiple_of(pixel_size);

        let wanted = base.invalid.clipped(range);
        let mut missing = wanted.clone();
        let mut sources = Vec::new();
        for (region, owner) in self.dirty.overlapping(range) {
            let part = overlap(&region, range);
            // What the surface already has needs no source, whoever holds the newest.
            if owner == id || !wanted.intersects(&part) {
                continue;
            }
            let from = self.params(owner);
            // A fill that could not be taken as a clear: its value is no pixel of this surface, or it ends inside a row of it.
            // It has no image to convert. Its bytes are written to guest memory, without a wait for the GPU.
            if from.kind == SurfaceType::Fill {
                frame_state::line(|| {
                    format!(
                        "cache no relayout to {} {}x{} @{:08X}: [{:08X}-{:08X}] is a fill",
                        to.format.name(),
                        to.width,
                        to.height,
                        to.addr.0,
                        part.start.0,
                        part.end.0
                    )
                });
                return false;
            }
            // A source with pixels of another size is gone through by the byte, wherever it starts.
            let same_pixel_size = from.bytes_in_pixels(1) == pixel_size;
            if !is_plain(from)
                || same_pixel_size && !is_aligned(from.addr)
                || !is_aligned(part.start)
                || !is_aligned(part.end)
                || !runtime.can_relayout(&self.surfaces[owner], &self.surfaces[id])
            {
                return false;
            }
            missing.remove(part.clone());
            sources.push((part, owner));
        }
        if sources.is_empty() || !missing.is_empty() {
            return false;
        }

        for (part, owner) in sources {
            let from = self.params(owner);
            frame_state::line(|| {
                format!(
                    "cache relayout {} {}x{} @{:08X} -> {} {}x{} @{:08X} [{:08X}-{:08X}]",
                    from.format.name(),
                    from.width,
                    from.height,
                    from.addr.0,
                    to.format.name(),
                    to.width,
                    to.height,
                    to.addr.0,
                    part.start.0,
                    part.end.0
                )
            });
            let bytes = to.addr.0.wrapping_sub(from.addr.0) as i32;
            let same_pixel_size = from.bytes_in_pixels(1) == pixel_size;
            let to = self.params(id);
            let relayout = TextureRelayout {
                dst_rect: to.scaled_sub_rect(&to.from_interval(part.clone())),
                pixel_delta: if same_pixel_size { bytes / pixel_size as i32 } else { bytes },
                first_pixel: (part.start.0 - to.addr.0) / pixel_size,
                end_pixel: (part.end.0 - to.addr.0) / pixel_size,
            };
            if let Some((from, to)) = self.surfaces.pair_mut(owner, id) {
                runtime.relayout(from, to, &relayout);
            }
        }
        true
    }

    /// Guest memory to the surface. `part` is a rectangle of it.
    fn upload(&mut self, runtime: &mut R, id: SlotId, part: &SurfaceParams) {
        // A surface with a texture pack's picture takes no guest pixels: its image has the pack's size and format. (It comes
        // here while the pack's picture for what the game wrote is still being read, and when that one cannot be used: it
        // keeps the picture it has.)
        let base = self.base(id);
        if base.is_custom() {
            return;
        }
        let _trace = trace("Surface::Upload");
        let _stall = memory::stalled(Category::TextureUpload, ScopeMode::Exclusive);
        trace_count(Counter::SurfaceUploads, 1);
        debug_assert!(contains(&base.params.interval(), &part.interval()));
        frame_state::line(|| {
            format!(
                "cache upload {} {}x{} s{} @{:08X}",
                part.format.name(),
                part.width,
                part.height,
                base.params.scale.scale,
                part.addr.0
            )
        });

        let is_guests = base.flags & (flag::CUSTOM | flag::RENDER_TARGET) == 0;
        let (keeps_blocks, level) = (base.keeps_etc_blocks, base.params.level_of(part.addr));
        let Some(bytes) = self.read_texture(part) else { return };
        let (staging, copy) = self.staging_for(runtime, id, part, true);
        let convert = runtime.needs_conversion(&self.surfaces[id]);
        let pixels = runtime.staging(staging);
        if keeps_blocks {
            codec::transcode_etc1(part, &bytes, pixels);
        } else {
            codec::decode(part, part.interval(), &bytes, pixels, convert);
        }
        if self.settings.dump_textures
            && is_guests
            && let Some(pack) = &self.pack
        {
            pack.dump(part, level, &bytes, texture_hash(pack, part, &bytes));
        }
        runtime.upload(&mut self.surfaces[id], &copy, staging);
    }
    /// What a command reads, which may be decoded after the game was told that it is done: from the snapshot, if there is
    /// one.
    fn read_texture(&self, part: &SurfaceParams) -> Option<Vec<u8>> {
        self.read_guest(&part.interval(), |memory, addr, size| memory.gpu_read(addr, size, GpuUse::Texture))
    }

    /// Looks for the pack's picture of these guest pixels. `false` if they have to be uploaded themselves.
    fn load_custom(&mut self, runtime: &mut R, id: SlotId, part: &SurfaceParams) -> bool {
        let Some(pack) = self.pack.clone() else { return false };
        let Some(bytes) = self.read_texture(part) else { return false };
        let hash = texture_hash(&pack, part, &bytes);
        let base = self.surfaces[id].base_mut();
        let level = base.params.level_of(part.addr);
        let Some(material) = pack.material(hash) else { return base.is_custom() };
        if level != 0 && pack.skip_mipmaps() {
            return true;
        }
        // An upload of guest pixels does not dump a surface with this flag.
        base.flags |= flag::CUSTOM;
        let upload = CustomUpload { surface: id, expected: base.params.clone(), part: part.clone(), hash, level };
        let is_there = pack.decode(&material);
        if pack.decodes_async() {
            // On a later frame, not many at once, also if the picture is there.
            self.uploads.push(material, upload);
            return false;
        }
        is_there && self.upload_custom(runtime, &material, &upload)
    }
    /// Puts the picture into the surface, if that is still what it was: some frames may have gone by.
    pub(super) fn upload_custom(&mut self, runtime: &mut R, material: &Arc<Material>, upload: &CustomUpload) -> bool {
        let CustomUpload { surface: id, expected, part, hash, level } = upload;
        let (id, level) = (*id, *level);
        let Some(pack) = self.pack.clone() else { return false };
        let Some(Some((picture, _))) = material.images.get() else { return false };
        // The slot may hold another texture by now, or this one may have left the cache. The format of the picture is not
        // compared, because this upload is what sets it.
        let Some(surface) = self.surfaces.get(id) else { return false };
        let base = surface.base();
        let guest = SurfaceParams { custom_format: expected.custom_format, ..base.params.clone() };
        if base.flags & flag::REGISTERED == 0 || guest != *expected || !runtime.supports_custom_format(picture.format) {
            return false;
        }
        // Guest pixels can change without a new surface.
        let bytes = self.read_guest(&part.interval(), GuestMemory::phys);
        if bytes.is_none_or(|bytes| texture_hash(&pack, part, &bytes) != *hash) {
            return false;
        }

        // Each level is a material of its own, and only the first may make the image. A level that comes first would size it
        // to the level.
        let current = base.material.as_ref().filter(|_| base.is_custom());
        let is_same = current.is_some_and(|current| Arc::ptr_eq(current, material));
        if level != 0 {
            let Some(Some((first, _))) = current.and_then(|current| current.images.get()) else { return false };
            let size = ((first.width >> level).max(1), (first.height >> level).max(1));
            if !is_same
                && (Some(picture.format) != base.params.custom_format || (picture.width, picture.height) != size)
            {
                return false;
            }
        }
        let replaces = current.is_none() || level == 0 && !is_same;

        // Set before, but maybe on a surface that was here then.
        self.surfaces[id].base_mut().flags |= flag::CUSTOM;
        if replaces {
            // The new image takes the place of the old one, which the page table and others know by its id.
            let new = runtime.create_custom_surface(self.base(id), material);
            let old = self.surfaces.swap_and_insert(id, new);
            let replaced = self.surfaces[old].base_mut();
            replaced.flags &= !flag::REGISTERED;
            if !replaced.is_custom() {
                replaced.flags &= !flag::CUSTOM;
            }
            self.sentence(runtime, old);
            // What was made for the image that goes is found under the id that stays.
            self.surfaces[id].base_mut().image_generation += 1;
        }
        let surface = &mut self.surfaces[id];
        runtime.upload_custom(surface, material, level);
        if pack.skip_mipmaps() {
            runtime.generate_mipmaps(surface);
        }
        true
    }
}

/// The name of a texture in a pack.
fn texture_hash(pack: &TexturePack, part: &SurfaceParams, bytes: &[u8]) -> u64 {
    if pack.uses_new_hash() {
        return city_hash64(bytes);
    }
    let mut pixels = vec![0; (part.width * part.height * part.format.bytes_per_pixel()) as usize];
    codec::decode(part, part.interval(), bytes, &mut pixels, false);
    city_hash64(&pixels)
}
