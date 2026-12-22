// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: which surface matches a request, and how surfaces come and go.

use super::*;
use crate::codec::mip_levels;
use crate::surface::{TextureBlit, TextureCopy, contains, flag, length};
use cal3ds_common::logging::Experiment;

/// Surfaces by page of guest memory. A list for each page the 32 address bits have is less than 400 KiB.
pub(super) struct PageTable(Vec<Vec<SlotId>>);
impl PageTable {
    const BITS: u32 = 18;

    fn pages(addr: PAddr, size: u32) -> std::ops::Range<usize> {
        if size == 0 {
            return 0..0;
        }
        let end = (u64::from(addr.0) + u64::from(size)).min(1 << 32);
        (addr.0 >> Self::BITS) as usize..((end - 1) >> Self::BITS) as usize + 1
    }
}
impl Default for PageTable {
    fn default() -> Self {
        Self(vec![Vec::new(); 1 << (32 - Self::BITS)])
    }
}

/// A surface that was taken out of the cache. It stays until the GPU is done with what used it and a few frames longer,
/// and in that time a surface asked for with the same parameters takes it over, images and all. A game that draws both
/// screens into the same memory has its targets taken out and asked for again every frame: Shinobi 3D made 200 images a
/// second that way.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sentenced {
    pub surface: SlotId,
    last_used: u64,
    frame: u64,
}

/// For the log.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Figures {
    pub taken_over: u32,
    /// Of those, before the GPU was through with them.
    pub taken_over_early: u32,
    pub made_new: u32,
    /// Of those, while one like it was given up.
    made_new_waiting: u32,
    /// Ranges that count as valid although not all of their newest contents were brought.
    #[cfg(test)]
    pub inexact: u32,
}

/// What a surface has to be good for.
#[derive(Clone, Copy, Debug)]
pub(super) enum Want<'a> {
    Exact,
    SubRect,
    /// The source of a texture copy, whose parameters are in bytes.
    TexCopy,
    /// Something of the range can be copied from it.
    Copy(&'a Interval),
    /// The same with its pixels taken for another format.
    Reinterpret(&'a Interval),
}

/// Whether the first level of `sub` is a rectangle in one level of the surface. The C++ does not look at that: it takes a
/// surface with levels for what ends in the next level, or is wider than the level, and copies from beside its image.
fn fits_in_level(surface: &SurfaceParams, sub: &SurfaceParams) -> bool {
    let level = surface.level_of(sub.addr);
    surface.levels == 1
        || contains(&surface.level_interval(level), &sub.level_interval(0))
            && surface.sub_rect(sub).right <= surface.stride >> level
}

impl<R: Runtime> RasterizerCache<R> {
    /// Surfaces with memory in the range, each once, in the order they came to a page.
    pub(super) fn surfaces_in(&self, addr: PAddr, size: u32) -> Vec<SlotId> {
        let pages = PageTable::pages(addr, size);
        let mut found = Vec::new();
        for page in pages.clone() {
            found.extend(self.pages.0[page].iter().copied().filter(|&id| {
                let base = self.base(id);
                // One in several pages counts in the first.
                let first = (base.params.addr.0 >> PageTable::BITS) as usize;
                first.max(pages.start) == page && base.overlaps(addr, size)
            }));
        }
        found
    }

    /// The best match: the one of the highest scale and most samples, then one that is valid, then the largest.
    pub(super) fn find_match(&self, params: &SurfaceParams, scale: ScaleMatch, want: Want) -> SlotId {
        // Where the screens have scales of their own a buffer can have an image at each, of which one holds what was drawn
        // last: that one is the match for whoever takes any scale. The larger one would first have to be brought what the
        // other holds.
        let valid_first = scale == ScaleMatch::Ignore
            && (self.screens_differ() || self.is_native_blur_target(params) || self.is_texel_stepped(params));
        let whole = params.interval();
        let part = match want {
            Want::Copy(range) | Want::Reinterpret(range) => Some(params.from_interval(range.clone())),
            _ => None,
        };

        let mut best = (SlotId::NONE, None);
        for id in self.surfaces_in(params.addr, params.size) {
            let base = self.base(id);
            let own = &base.params;
            let copyable = |range: &Interval| {
                base.copyable(part.as_ref()?).filter(|found| !crate::surface::overlap(found, range).is_empty())
            };
            let reach = match want {
                Want::Exact => own.matches_exactly(params).then(|| own.interval()),
                Want::SubRect => (own.can_sub_rect(params) && fits_in_level(own, params)).then(|| own.interval()),
                // Pieces with gaps go by the rows of the first level, so they have to lie in that. (The C++ does not look.)
                Want::TexCopy => (own.can_tex_copy(params)
                    && (params.width == params.stride || contains(&own.level_interval(0), &whole)))
                .then(|| own.interval()),
                // A fill does not come to one colour in blocks. (The C++ looks at ETC1 only, and not at ETC1A4.)
                Want::Copy(_) if own.kind == SurfaceType::Fill && params.format == PixelFormat::Etc1A4 => None,
                Want::Copy(range) => copyable(range).filter(|found| {
                    base.can_copy(params, found) && fits_in_level(own, &params.from_interval(found.clone()))
                }),
                Want::Reinterpret(range) => {
                    copyable(range).filter(|_| own.can_reinterpret(params) && fits_in_level(own, params))
                }
            };
            let Some(reach) = reach else { continue };

            let (asked, has) = (&params.scale, &own.scale);
            // A surface with half the scale along an axis only stands in for a request that asks for that as well.
            let is_enough = match scale {
                ScaleMatch::Ignore => true,
                ScaleMatch::Exact => asked == has && params.samples == own.samples,
                ScaleMatch::Upscale => {
                    asked.scale <= has.scale
                        && (asked.half_x || !has.half_x)
                        && (asked.half_y || !has.half_y)
                        && params.samples <= own.samples
                }
            };
            if !is_enough && own.kind != SurfaceType::Fill {
                continue;
            }

            let valid = match want {
                Want::Copy(_) => true,
                Want::Reinterpret(range) => base.is_valid(range),
                _ => base.is_valid(&whole),
            };
            let rank = Some((valid_first && valid, has.scale, own.samples, valid, length(&reach)));
            if rank > best.1 {
                best = (id, rank);
            }
        }
        best.0
    }

    pub(super) fn surface_with(
        &mut self,
        runtime: &mut R,
        params: &SurfaceParams,
        scale: ScaleMatch,
        load: bool,
        new_flags: u32,
    ) -> SlotId {
        if params.addr.is_null() || params.width == 0 || params.height == 0 {
            return SlotId::NONE;
        }
        let is_whole = params.width == params.stride
            && (!params.is_tiled || params.width.is_multiple_of(8) && params.height.is_multiple_of(8));
        if !is_whole {
            // No surface can be like that. One that has it is made. (The C++ ends the program.)
            return self.sub_rect_with(runtime, params, scale, load, new_flags).0;
        }
        let mut id = self.find_match(params, scale, Want::Exact);
        if !id.is_some() {
            id = self.create(runtime, params, new_flags);
            self.register(id);
        }
        if load {
            self.validate(runtime, id, params.addr, params.size);
        }
        id
    }

    pub(super) fn sub_rect_with(
        &mut self,
        runtime: &mut R,
        params: &SurfaceParams,
        scale: ScaleMatch,
        load: bool,
        new_flags: u32,
    ) -> (SlotId, Rect<u32>) {
        if params.addr.is_null() || params.width == 0 || params.height == 0 {
            return (SlotId::NONE, Rect::default());
        }
        let mut id = self.find_match(params, scale, Want::SubRect);

        // If only the scale is in the way, a new surface gets the shape of the one that is there, so that this one is not
        // used again.
        if !id.is_some() && scale != ScaleMatch::Ignore {
            let like = self.find_match(params, ScaleMatch::Ignore, Want::SubRect);
            if like.is_some() {
                // Guest pixels go into it, also if the other has a pack's picture. (The C++ keeps the format, and can then be
                // given such a picture that was given up.)
                let new = SurfaceParams {
                    scale: params.scale,
                    samples: params.samples,
                    custom_format: None,
                    ..self.params(like).clone()
                };
                id = self.create(runtime, &new, new_flags);
                self.register(id);
            }
        }

        let mut aligned = params.clone();
        if params.is_tiled {
            aligned.width = params.width.next_multiple_of(8);
            aligned.height = params.height.next_multiple_of(8);
            aligned.stride = params.stride.next_multiple_of(8);
            aligned.update();
        }
        if !id.is_some() {
            // A surface has no gaps.
            aligned.width = aligned.stride;
            aligned.update();
            id = self.surface_with(runtime, &aligned, scale, load, new_flags);
        } else if load {
            self.validate(runtime, id, aligned.addr, aligned.size);
        }
        (id, self.params(id).scaled_sub_rect(params))
    }

    /// See [`Self::texture`], which remembers what this finds.
    pub(super) fn find_texture(&mut self, runtime: &mut R, info: &TextureInfo, max_level: u32) -> SlotId {
        let format = PixelFormat::of_texture(info.format);
        if info.addr.is_null() || format == PixelFormat::Invalid || info.width == 0 || info.height == 0 {
            // The console takes the last rendered colour for a texture without an address. That would be impractical, and
            // a clear texture, which leaves the geometry out, is the next best. Pokemon X/Y draws such squares on the
            // face of the male character, which would be black otherwise.
            return NULL_SURFACE;
        }
        let mut params = SurfaceParams {
            addr: info.addr,
            width: info.width,
            height: info.height,
            levels: max_level + 1,
            is_tiled: true,
            format,
            ..Default::default()
        };
        if self.filter != TextureFilter::NoFilter {
            params.scale.scale = self.scales.top;
        }
        let new_flags = if info.is_shadow_source { flag::SHADOW_SOURCE } else { 0 };
        params.update();
        // A draw that samples the buffer it draws into puts what it reads back where it came from (a filter over the
        // picture): that shows nothing of it at another size than the buffer is shown at. Any other texture of a
        // target's memory does.
        if info.addr != self.target_addr {
            self.note_full_size_use(&params);
        }
        // A buffer that is drawn to, or copied into, and sampled with more rows is one surface.
        self.note_shape_sampled(&params);

        let (min_width, min_height) = (info.width >> max_level, info.height >> max_level);
        if !min_width.is_multiple_of(8) || !min_height.is_multiple_of(8) {
            if !min_width.is_multiple_of(4) || !min_height.is_multiple_of(4) {
                cal3ds_common::log_critical!(
                    target: "HW.GPU",
                    "Texture size ({min_width}x{min_height}) is not multiple of 4"
                );
                return NULL_SURFACE;
            }
            let (source, src_rect) = self.sub_rect_with(runtime, &params, ScaleMatch::Ignore, true, new_flags);
            params.scale.scale = self.params(source).scale.scale;
            // For this one use.
            let made = self.create(runtime, &params, new_flags);
            self.sentence(runtime, made);
            let blit = TextureBlit {
                src_level: self.params(source).level_of(params.addr),
                src_rect,
                dst_rect: self.params(made).scaled_rect(0),
                ..Default::default()
            };
            self.blit(runtime, source, made, &blit);
            return made;
        }
        if (info.width, info.height) != (min_width << max_level, min_height << max_level) {
            cal3ds_common::log_critical!(
                target: "HW.GPU",
                "Texture size ({}x{}) does not support required mipmap level ({max_level})",
                info.width,
                info.height
            );
            return NULL_SURFACE;
        }

        // Where the screens have scales of their own, a buffer both are drawn into has an image at each. A draw that
        // samples the buffer it draws into reads the image it draws into, as it does where there is one: the largest image,
        // which any other texture of the buffer's memory takes, would first be brought what the draw's own holds, and the
        // draw would not be known to read its own target. (Monster Hunter 4 Ultimate runs a filter in place over the
        // bottom screen right after clearing it: with the bottom screen at 1x and the top screen at 7x the cleared picture
        // was made seven times as large each way for that draw to sample, 4.1 million pixels a frame.)
        if self.screens_differ()
            && let Some(own_scale) = self.last_target.as_ref().and_then(|last| last.scale_of_colour_at(params.addr))
        {
            let mut own = params.clone();
            own.scale.scale = own_scale;
            let id = self.find_match(&own, ScaleMatch::Exact, Want::Exact);
            if id.is_some() {
                let how = validate::How { own_screen: true, ..Default::default() };
                self.validate_as(runtime, id, params.addr, params.size, how);
                return id;
            }
        }
        self.surface_with(runtime, &params, ScaleMatch::Ignore, true, new_flags)
    }

    pub(super) fn cube(&mut self, runtime: &mut R, config: &TextureCubeConfig) -> SlotId {
        let format = PixelFormat::of_texture(config.format);
        if config.width == 0 || format == PixelFormat::Invalid {
            return NULL_SURFACE_CUBE;
        }
        // No more levels than the faces can have. (The C++ ends the program.)
        let levels = mip_levels(config.width, config.width, config.levels.saturating_sub(1));

        let mut cube = match self.cubes.get(config) {
            Some(cube) => *cube,
            None => {
                let mut cube = TextureCube::default();
                let mut scale = ResolutionScale::ONE;
                for (face, &addr) in cube.faces.iter_mut().zip(&config.faces) {
                    if addr.is_null() {
                        continue;
                    }
                    let info = TextureInfo {
                        addr,
                        width: config.width,
                        height: config.width,
                        stride: cal3ds_pica::texture::tile_size(config.format) as i32 * (config.width / 8) as i32,
                        format: config.format,
                        is_shadow_source: false,
                    };
                    *face = self.find_texture(runtime, &info, levels - 1);
                    if *face == NULL_SURFACE {
                        // Of a size that no texture has.
                        return NULL_SURFACE_CUBE;
                    }
                    let base = self.surfaces[*face].base_mut();
                    base.flags |= flag::TRACKED;
                    scale = scale.max(base.params.scale.scale);
                }
                let mut params = SurfaceParams {
                    addr: config.faces[0],
                    width: config.width,
                    height: config.width,
                    stride: config.width,
                    levels,
                    scale: SurfaceScale { scale, ..Default::default() },
                    is_cube: true,
                    format,
                    ..Default::default()
                };
                params.update();
                cube.surface = self.create(runtime, &params, 0);
                cube
            }
        };
        for (layer, (&face, tick)) in cube.faces.iter().zip(&mut cube.ticks).enumerate() {
            if !face.is_some() || *tick == self.base(face).modification_tick {
                continue;
            }
            *tick = self.base(face).modification_tick;
            let width = self.params(face).scaled_width();
            let copies: Vec<_> = (0..levels)
                .map(|level| TextureCopy {
                    src_level: level,
                    dst_level: level,
                    dst_layer: layer as u32,
                    extent: (width >> level, width >> level),
                    ..Default::default()
                })
                .collect();
            if let Some((from, to)) = self.surfaces.pair_mut(face, cube.surface) {
                runtime.copy(from, to, &copies);
            }
        }
        self.cubes.insert(*config, cube);
        cube.surface
    }

    /// A surface that is not registered yet and has nothing valid.
    pub(super) fn create(&mut self, runtime: &mut R, params: &SurfaceParams, flags: u32) -> SlotId {
        self.last_target = None;
        self.set_epoch += 1;

        let id = self.take_over(runtime, params).unwrap_or_else(|| {
            let mut surface = runtime.create_surface(params);
            surface.base_mut().flags |= flags;
            self.surfaces.insert(surface)
        });
        let has = self.params(id);
        if params.scale.scale > has.scale.scale || params.samples > has.samples {
            // Its images change.
            self.remove_framebuffers(id);
            runtime.scale_up(&mut self.surfaces[id], params.scale.scale, params.samples);
        }
        let whole = self.params(id).interval();
        self.mark_invalid(id, whole);
        id
    }
    /// One that was given up and can be this one.
    fn take_over(&mut self, runtime: &mut R, params: &SurfaceParams) -> Option<SlotId> {
        let free_tick = runtime.resource_free_tick();
        let is_like = |entry: &Sentenced| {
            let has = self.params(entry.surface);
            has == params
                && has.scale.scale <= params.scale.scale
                && (has.scale.half_x, has.scale.half_y) == (params.scale.half_x, params.scale.half_y)
                && has.samples <= params.samples
        };
        // One that the GPU is through with. Otherwise the one that was given up first and has exactly the images that are
        // needed, although the GPU is not through with it. A game that fills its targets' memory gives each of them up
        // every frame, and a GPU that is kept busy is through with nothing of that for a frame or two: at a high
        // resolution a new image for every target of those frames was hundreds of megabytes.
        let free = self.sentenced.iter().position(|entry| free_tick > entry.last_used && is_like(entry));
        let found = free.or_else(|| {
            self.sentenced.iter().position(|entry| {
                let has = self.params(entry.surface);
                is_like(entry)
                    && (has.scale.scale, has.samples) == (params.scale.scale, params.samples)
                    && runtime.may_take_over_now(&self.surfaces[entry.surface])
            })
        });
        let Some(index) = found else {
            if params.kind != SurfaceType::Texture {
                let is_waiting = self.sentenced.iter().any(is_like);
                self.figures.made_new_waiting += u32::from(is_waiting);
                self.figures.made_new += 1;
            }
            return None;
        };
        self.figures.taken_over += 1;
        self.figures.taken_over_early += u32::from(free.is_none());
        let entry = self.sentenced.remove(index);
        self.remove_from_cubes(runtime, entry.surface);
        if Experiment::PassLog.on() {
            log::info!(
                target: "HW.GPU",
                "PassLog: a surface @{:08X} {}x{} takes over one given up at tick {} (the GPU is through with ticks below \
                 {free_tick})",
                params.addr.0,
                params.width,
                params.height,
                entry.last_used
            );
        }
        Some(entry.surface)
    }

    pub(super) fn register(&mut self, id: SlotId) {
        self.last_target = None;
        self.set_epoch += 1;
        let base = self.surfaces[id].base_mut();
        debug_assert!(base.flags & flag::REGISTERED == 0, "a surface that is registered already");
        base.flags |= flag::REGISTERED;
        let (addr, size) = (base.params.addr, base.params.size);
        self.count_cached_pages(addr, size, 1);
        self.memory.guard.set_surface_cells(addr, size, true);
        for page in PageTable::pages(addr, size) {
            self.pages.0[page].push(id);
        }
    }
    pub(super) fn unregister(&mut self, runtime: &mut R, id: SlotId) {
        self.last_target = None;
        self.set_epoch += 1;
        let surface = &mut self.surfaces[id];
        let is_fill = surface.base().params.kind == SurfaceType::Fill;
        if !is_fill {
            runtime.note_removed(surface);
        }
        let base = surface.base_mut();
        debug_assert!(base.flags & flag::REGISTERED != 0, "a surface that is not registered");
        base.flags &= !flag::REGISTERED;
        let (addr, size) = (base.params.addr, base.params.size);
        self.count_cached_pages(addr, size, -1);
        for page in PageTable::pages(addr, size) {
            self.pages.0[page].retain(|&other| other != id);
        }

        // What it covered is free for the game to write without a word, but for what the surfaces that are left still cover
        // of it.
        self.memory.guard.set_surface_cells(addr, size, false);
        for other in self.surfaces_in(addr, size) {
            let other = self.params(other);
            self.memory.guard.set_surface_cells(other.addr, other.size, true);
        }

        if is_fill {
            // It has no image.
            if let Some(surface) = self.surfaces.remove(id) {
                runtime.retire(surface);
            }
        } else {
            self.remove_from_cubes(runtime, id);
            self.sentence(runtime, id);
        }
    }
    pub(super) fn unregister_all(&mut self, runtime: &mut R) {
        for page in 0..self.pages.0.len() {
            while let Some(&id) = self.pages.0[page].last() {
                self.unregister(runtime, id);
            }
        }
    }
    /// For changed settings: writes everything back and starts anew.
    pub(super) fn drop_all(&mut self, runtime: &mut R) {
        self.flush_all(runtime);
        self.unregister_all(runtime);
        runtime.finish();
        self.collect_garbage(runtime, true);
    }

    pub(super) fn sentence(&mut self, runtime: &R, surface: SlotId) {
        self.sentenced.push(Sentenced { surface, last_used: runtime.resource_tick(), frame: self.frame });
    }
    /// Frees what the GPU is done with: all of it with `at_once`, else what was given up some frames ago.
    pub(super) fn collect_garbage(&mut self, runtime: &mut R, at_once: bool) {
        /// Ticks that a surface is kept to be taken over: a game at 15 fps asks for a target again four VBlanks after it
        /// gave it up.
        const KEPT_FRAMES: u64 = 8;
        let free_tick = runtime.resource_free_tick();
        for entry in std::mem::take(&mut self.sentenced) {
            if free_tick <= entry.last_used
                || !at_once && self.frame - entry.frame < KEPT_FRAMES
                || runtime.still_needed(&mut self.surfaces[entry.surface])
            {
                self.sentenced.push(entry);
                continue;
            }
            self.remove_framebuffers(entry.surface);
            // A cube can have a face that was made for one use and never registered. (The C++ goes on with the id.)
            self.remove_from_cubes(runtime, entry.surface);
            if let Some(surface) = self.surfaces.remove(entry.surface) {
                runtime.retire(surface);
            }
        }
        runtime.free_retired();
    }
    fn remove_framebuffers(&mut self, surface: SlotId) {
        self.framebuffer_ids.retain(|params, framebuffer| {
            let stays = params.colour != surface && params.depth != surface;
            if !stays {
                self.framebuffers.remove(*framebuffer);
            }
            stays
        });
    }
    fn remove_from_cubes(&mut self, runtime: &R, surface: SlotId) {
        if self.base(surface).flags & flag::TRACKED == 0 {
            return;
        }
        let mut without_faces = Vec::new();
        self.cubes.retain(|_, cube| {
            for face in cube.faces.iter_mut().filter(|face| **face == surface) {
                *face = SlotId::NONE;
            }
            let stays = cube.faces.iter().any(|face| face.is_some());
            if !stays {
                without_faces.push(cube.surface);
            }
            stays
        });
        for cube in without_faces {
            self.sentence(runtime, cube);
        }
    }

    pub(super) fn mark_valid(&mut self, id: SlotId, range: Interval) {
        self.validity_epoch += 1;
        self.surfaces[id].base_mut().mark_valid(range);
    }
    pub(super) fn mark_invalid(&mut self, id: SlotId, range: Interval) {
        self.validity_epoch += 1;
        self.surfaces[id].base_mut().mark_invalid(range);
    }

    pub(super) fn log_figures(&mut self) {
        let Figures { taken_over, taken_over_early, made_new, made_new_waiting, .. } =
            std::mem::take(&mut self.figures);
        log::info!(
            target: "HW.GPU",
            "Surfaces in 300 VBlanks: {taken_over} taken over, {taken_over_early} of which the GPU was not through with, \
             {made_new} targets made new ({made_new_waiting} of them while one like it was given up), {} given up and kept",
            self.sentenced.len()
        );
    }
    #[cfg(test)]
    pub(super) fn sentenced_surfaces(&self) -> Vec<SlotId> {
        self.sentenced.iter().map(|entry| entry.surface).collect()
    }
}
