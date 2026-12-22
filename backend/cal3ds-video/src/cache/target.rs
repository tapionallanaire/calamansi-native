// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-core`: the surfaces a draw goes into, and at which scale.

use super::validate::How;
use super::*;
use crate::policies::Screen;
use crate::surface::{flag, length, overlap};
use cal3ds_api::regions::{FCRAM_N3DS_PADDR_END, FCRAM_PADDR, VRAM_PADDR_END};
use cal3ds_common::logging::Experiment;

/// VBlanks for which another use of a buffer is remembered.
const BUFFER_MEMORY_VBLANKS: u64 = 8;

/// Makes room for one more.
fn push_bounded<T>(list: &mut Vec<T>, max: usize, value: T) {
    if list.len() == max {
        list.remove(0);
    }
    list.push(value);
}

/// What a draw asked for and found. A game draws many times into one target, and finding it was 4% of the emulation thread
/// in one game: the next draw that asks for the same takes this, if no surface came or went and nothing changed of what
/// is valid of any.
#[derive(Clone, Debug)]
pub(super) struct LastTarget {
    asked: Asked,
    /// Without the images, which are looked at anew.
    found: FramebufferParams,
    surfaces: Rect<u32>,
    colour_scale: ResolutionScale,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Asked {
    addrs: [PAddr; 2],
    formats: [PixelFormat; 2],
    size: (u32, u32),
    viewport: Rect<i32>,
    uses: (bool, bool),
    shadow_rendering: bool,
    scale: ResolutionScale,
    samples: u8,
    validity_epoch: u64,
}
impl LastTarget {
    /// The scale of the colour surface, if it is at the address.
    pub fn scale_of_colour_at(&self, addr: PAddr) -> Option<ResolutionScale> {
        let has_colour = self.asked.uses.0 && self.found.colour.is_some() && !self.asked.shadow_rendering;
        (has_colour && self.asked.addrs[0] == addr).then_some(self.colour_scale)
    }
}

/// A colour buffer that a shadow map was rendered into.
#[derive(Clone, Copy, Debug)]
pub(super) struct ShadowMapTarget {
    addr: PAddr,
    /// Drawn to together with a depth buffer, which has the resolution scale.
    with_depth: bool,
}

/// A colour target that is drawn at half the scale because the depth it was tested against is.
#[derive(Clone, Copy, Debug)]
pub(super) struct HalfScaleFollower {
    addr: PAddr,
    size: (u32, u32),
    format: PixelFormat,
    halves: (bool, bool),
    seen: u64,
}

/// Buffers with the most rows each was used with of late, at the same address and with rows of the same width.
#[derive(Debug, Default)]
pub(super) struct BufferShapes(Vec<BufferShape>);
#[derive(Clone, Copy, Debug)]
struct BufferShape {
    addr: PAddr,
    width: u32,
    format: PixelFormat,
    rows: u32,
    seen: u64,
}
impl BufferShapes {
    const MAX: usize = 16;

    fn position(&self, params: &SurfaceParams) -> Option<usize> {
        self.0
            .iter()
            .position(|shape| (shape.addr, shape.width, shape.format) == (params.addr, params.width, params.format))
    }
    /// A target or the destination of a texture copy makes a buffer known. A texture's shape counts only for one that is.
    /// `true` if a target may be another surface from now on.
    fn note(&mut self, params: &SurfaceParams, is_maker: bool, frame: u64) -> bool {
        if params.levels != 1 || params.width != params.stride || !params.is_tiled {
            return false;
        }
        let Some(index) = self.position(params) else {
            if is_maker {
                let &SurfaceParams { addr, width, format, height: rows, .. } = params;
                push_bounded(&mut self.0, Self::MAX, BufferShape { addr, width, format, rows, seen: frame });
            }
            return false;
        };
        let shape = &mut self.0[index];
        if params.height < shape.rows && frame - shape.seen <= BUFFER_MEMORY_VBLANKS {
            return false;
        }
        shape.seen = frame;
        std::mem::replace(&mut shape.rows, params.height) != params.height
    }
    /// The rows of the taller shape that the buffer was used with of late.
    fn taller(&self, params: &SurfaceParams, frame: u64) -> Option<u32> {
        if params.width != params.stride {
            return None;
        }
        let shape = &self.0[self.position(params)?];
        (shape.rows > params.height && frame - shape.seen <= BUFFER_MEMORY_VBLANKS).then_some(shape.rows)
    }
}

impl<R: Runtime> RasterizerCache<R> {
    pub(super) fn find_target(
        &mut self,
        runtime: &mut R,
        regs: &RegsInternal,
        uses: (bool, bool),
        overwrites: (bool, bool),
    ) -> Option<DrawTarget> {
        let config = regs.framebuffer.framebuffer();
        let (uses_colour, uses_depth) = uses;
        let addrs = [config.color_buffer_physical_address(), config.depth_buffer_physical_address()];
        self.target_addr = addrs[0];

        let mut formats = [
            PixelFormat::of_colour_buffer(config.color_format().0),
            PixelFormat::of_depth_buffer(config.depth_format().0),
        ];
        for ((format, is_used), other) in
            formats.iter_mut().zip([uses_colour, uses_depth]).zip([PixelFormat::Rgba8, PixelFormat::D24S8])
        {
            if *format == PixelFormat::Invalid {
                if is_used {
                    log::error!("A draw into a buffer of an unknown format is left out");
                    return None;
                }
                // Nobody looks at it.
                *format = other;
            }
        }

        let (width, height) = (config.width(), config.height());
        let viewport = regs.rasterizer.viewport_rect();
        let clamped = clamp_rect(viewport, width, height);
        let shadow_rendering = regs.framebuffer.is_shadow_rendering();
        let is_flipped = config.is_flipped();

        // The scale of the screen this use of the buffer is for. Uses are followed where the screens have scales of their
        // own, and in builds that log what is found.
        let mut target_scale = self.scales.top;
        if (PROFILING || self.screens_differ()) && uses_colour && !shadow_rendering {
            target_scale = self.scale_of_use(regs, addrs[0], formats[0], (width, height));
        }
        let mut asked = Asked {
            addrs,
            formats,
            size: (width, height),
            viewport,
            uses,
            shadow_rendering,
            scale: target_scale,
            samples: self.scales.samples,
            validity_epoch: self.validity_epoch,
        };
        if let Some(last) = &self.last_target
            && last.asked == asked
        {
            let (found, surfaces) = (last.found, last.surfaces);
            return Some(self.target_of(runtime, regs, found, surfaces, is_flipped));
        }
        self.last_target = None;

        let [mut colour, mut depth] = [0, 1].map(|index| SurfaceParams {
            addr: addrs[index],
            format: formats[index],
            width,
            height,
            is_tiled: true,
            scale: SurfaceScale { scale: target_scale, ..Default::default() },
            samples: self.scales.samples,
            ..Default::default()
        });
        if uses_colour && self.is_upscaled() && self.is_kept_native(&colour, shadow_rendering, uses_depth) {
            colour.scale.scale = ResolutionScale::ONE;
        }
        colour.update();
        depth.update();

        self.halve_shrunk_target(runtime, &mut colour, &mut depth, &clamped);
        if uses_colour && !shadow_rendering && !colour.scale.half_x && !colour.scale.half_y {
            self.follow_half_scale_depth(&mut colour, &mut depth, &clamped, uses_depth && !overwrites.1);
        }
        let tall = if shadow_rendering { None } else { self.make_taller(runtime, &colour, &depth, uses) };

        let mut found = |cache: &mut Self, params: &SurfaceParams, is_used: bool, tall: Option<SlotId>| match tall {
            Some(id) => (id, cache.params(id).scaled_sub_rect(params)),
            None if is_used => cache.surface_sub_rect(runtime, params, ScaleMatch::Exact, false),
            None => (SlotId::NONE, Rect::default()),
        };
        let (mut colour_id, colour_rect) = found(self, &colour, uses_colour, tall.map(|ids| ids.0));
        let (mut depth_id, depth_rect) = found(self, &depth, uses_depth, tall.map(|ids| ids.1));
        let mut surfaces = if colour_id.is_some() { colour_rect } else { depth_rect };
        if colour_id.is_some() && depth_id.is_some() && colour_rect != depth_rect {
            // They have to lie at the same place of images of the same size.
            colour_id = self.surface(runtime, &colour, ScaleMatch::Exact, false);
            depth_id = self.surface(runtime, &depth, ScaleMatch::Exact, false);
            surfaces = self.params(colour_id).scaled_rect(0);
        }

        // Where the draw goes in a picture that is upside down. (The C++ brings what lies at the mirrored place, and the draw
        // then goes into what was not brought.)
        let drawn = if is_flipped { clamped.vertical_mirror(height) } else { clamped };
        let own_screen = self.screens_differ() && !shadow_rendering;
        let mut levels = [0; 2];
        if colour_id.is_some() {
            let reach = colour.interval_of_rect(&drawn, 0);
            // Where the screens have scales of their own, a buffer both are drawn into has an image at each, and what one
            // screen's draws find in theirs to bring up to date is the other screen's picture, from the other image. A game
            // begins each screen by clearing its part of the buffer with a draw: the picture brought for that was drawn over
            // at once. (Monster Hunter 4 Ultimate with the top screen at 7x and the bottom screen at 1x: the bottom screen's
            // picture made seven times as large each way for the top screen's clear, 4 million pixels a frame, more than
            // drawing the bottom screen at 7x costs.)
            let replaced =
                overwrites.0 && (self.screens_differ() || self.is_held_in_another_shape(colour_id, &colour, &reach));
            levels[0] = self.prepare(
                runtime,
                colour_id,
                &colour,
                &reach,
                How { contents: !replaced, own_screen, download: true },
            );
        }
        if depth_id.is_some() {
            // The other screen's depth is no more this screen's than its picture.
            let reach = depth.interval_of_rect(&drawn, 0);
            let how = How { contents: !overwrites.1, own_screen, download: true };
            levels[1] = self.prepare(runtime, depth_id, &depth, &reach, how);
        }

        let found = FramebufferParams {
            colour: colour_id,
            depth: depth_id,
            colour_level: levels[0],
            depth_level: levels[1],
            shadow_rendering,
            colour_swapped: false,
            colour_input: false,
            colour_slot: 0,
            colour_generation: 0,
            depth_generation: 0,
        };
        // For the next draw that asks for the same. The cache as it is now, after what the looking up itself made and
        // validated, is what has to stand still until then.
        asked.validity_epoch = self.validity_epoch;
        let colour_scale = if colour_id.is_some() { self.params(colour_id).scale.scale } else { target_scale };
        self.last_target = Some(LastTarget { asked, found, surfaces, colour_scale });
        Some(self.target_of(runtime, regs, found, surfaces, is_flipped))
    }
    /// Makes an attachment ready for the draw. Gives its level.
    fn prepare(&mut self, runtime: &mut R, id: SlotId, params: &SurfaceParams, reach: &Interval, how: How) -> u32 {
        let base = self.surfaces[id].base_mut();
        base.flags |= flag::RENDER_TARGET;
        let level = base.params.level_of(params.addr);
        self.validate_as(runtime, id, reach.start, length(reach), how);
        level
    }
    fn target_of(
        &mut self,
        runtime: &mut R,
        regs: &RegsInternal,
        found: FramebufferParams,
        surfaces: Rect<u32>,
        is_flipped: bool,
    ) -> DrawTarget {
        let framebuffer = self.framebuffer_of(runtime, found);
        let areas = DrawAreas::new(&regs.rasterizer, &self.scale_of_target(&found), surfaces, is_flipped);
        DrawTarget { framebuffer, areas }
    }

    /// These with the images that the surfaces have now.
    pub(super) fn with_current_images(&self, mut params: FramebufferParams) -> FramebufferParams {
        if params.colour.is_some() {
            let base = self.base(params.colour);
            params.colour_swapped = base.swapped;
            params.colour_input = base.read_in_place && !params.shadow_rendering;
            params.colour_slot = base.image_slot;
            params.colour_generation = base.image_generation;
        }
        if params.depth.is_some() {
            params.depth_generation = self.base(params.depth).image_generation;
        }
        params
    }
    /// The framebuffer of these surfaces with the images they have now.
    pub(super) fn framebuffer_of(&mut self, runtime: &mut R, params: FramebufferParams) -> SlotId {
        let params = self.with_current_images(params);
        if let Some(id) = self.framebuffer_ids.get(&params) {
            return *id;
        }
        let (colour, depth) = match self.surfaces.pair_mut(params.colour, params.depth) {
            Some((colour, depth)) => (Some(colour), Some(depth)),
            None if params.colour.is_some() => (self.surfaces.get_mut(params.colour), None),
            None => (None, self.surfaces.get_mut(params.depth)),
        };
        let id = self.framebuffers.insert(runtime.create_framebuffer(&params, colour, depth));
        self.framebuffer_ids.insert(params, id);
        id
    }

    fn scale_of_use(
        &mut self,
        regs: &RegsInternal,
        addr: PAddr,
        format: PixelFormat,
        (width, height): (u32, u32),
    ) -> ResolutionScale {
        let viewport = regs.rasterizer.viewport_rect();
        let scissor = regs.rasterizer.scissor_test();
        let corners = [scissor.x1(), scissor.y1(), scissor.x2(), scissor.y2()].map(|edge| edge as i32);
        let area = ScreenScales::drawn_area(viewport, scissor.mode(), corners);
        let rows = || {
            let mut rows = SurfaceParams { addr, width, height, is_tiled: true, format, ..Default::default() };
            rows.update();
            rows.interval_of_rect(&clamp_rect(area, width, height), 0)
        };
        let target = self.screen_scales.note_use((addr, width, height, format as u32), area, viewport, rows);
        self.screen_scales.scale_of(target, self.scales.top, self.scales.bottom)
    }

    /// Whether a colour buffer is drawn at the console's size, whatever the scale.
    ///
    /// A shadow map is looked up, not looked at: every lit pixel reads four of its texels and compares depths. At the
    /// resolution scale it takes that scale squared as much memory for the same lookups, 25 times at 5x, far more than the
    /// GPU keeps at hand, so that each of them goes to main memory. The game clears it with an ordinary draw before it
    /// renders into it, which is why the buffers are remembered.
    ///
    /// Small blur and bloom buffers that several draws step through stay small so that steps of a guest texel blur smoothly
    /// and do not stamp separate copies (Stella Glow).
    ///
    /// Colour and depth have to be of one size. A buffer that is drawn to with a depth buffer has the resolution scale from
    /// then on.
    fn is_kept_native(&mut self, colour: &SurfaceParams, shadow_rendering: bool, uses_depth: bool) -> bool {
        const MAX_SHADOW_MAPS: usize = 8;
        let mut is_native = false;
        if shadow_rendering && !self.shadow_maps.iter().any(|map| map.addr == colour.addr) {
            push_bounded(
                &mut self.shadow_maps,
                MAX_SHADOW_MAPS,
                ShadowMapTarget { addr: colour.addr, with_depth: false },
            );
        }
        if let Some(map) = self.shadow_maps.iter_mut().find(|map| map.addr == colour.addr) {
            map.with_depth |= uses_depth;
            is_native = !map.with_depth && colour.samples == 1;
        }
        let buffer = buffer_of(colour);
        if !shadow_rendering
            && colour.samples == 1
            && self.blur_targets.note_framebuffer(buffer, uses_depth, self.frame)
        {
            is_native = true;
        }
        if uses_depth {
            self.texel_stepped.note_depth_use(buffer, self.frame);
        }
        is_native
    }
    /// Whether the surface is a shadow map that is kept at the size the game gave it.
    pub(super) fn is_native_shadow_map(&self, params: &SurfaceParams) -> bool {
        params.scale.scale.is_native()
            && self.is_upscaled()
            && self.shadow_maps.iter().any(|map| map.addr == params.addr && !map.with_depth)
    }

    /// The contents of the surface were used in a way that shows them at full size.
    pub(super) fn note_full_size_use(&mut self, params: &SurfaceParams) {
        if self.downscaled.note_full_size_use(params) {
            self.last_target = None;
            self.set_epoch += 1;
        }
    }
    pub(super) fn note_transfer_source(&mut self, params: &SurfaceParams, halves: (bool, bool)) {
        if self.downscaled.note_transfer(params, halves) {
            self.last_target = None;
            self.set_epoch += 1;
        }
    }
    /// Gives a target that is shrunk for display, and the depth used with it, the scale of what it is shrunk to.
    ///
    /// At every scale, the console's own too: the target then has fewer host pixels along that axis than the game gave it,
    /// and as many as the image the game shows. (It was from 2x up only. Below that a weak GPU, which is what runs at 1x
    /// and 1.5x, drew twice the pixels of the scene for the shrinking to drop: Luigi's Mansion, Dragon Quest VIII.)
    fn halve_shrunk_target(
        &mut self,
        runtime: &R,
        colour: &mut SurfaceParams,
        depth: &mut SurfaceParams,
        viewport: &Rect<u32>,
    ) {
        let Some(halves) = self.downscaled.halves(colour, viewport) else { return };
        let is_too_small = Experiment::HalfScaleFromDouble.on() && self.scales.top < ResolutionScale::whole(2);
        if !is_too_small && self.scales.samples == 1 && runtime.supports_half_scale_targets() {
            for params in [colour, depth] {
                (params.scale.half_x, params.scale.half_y) = halves;
            }
        }
    }
    /// Gives a colour target the scale of the depth its draw goes by, where that depth is there at half the scale only.
    ///
    /// Such a draw is what lights up where the scene does not hide it, to be put over the scene afterwards. At the full scale
    /// it needs that depth at the full scale, which is a copy of all of it that widens it, every frame, and what it draws
    /// lies on the scene's own coarser grid all the same. Only depth with rows as wide as this draw's counts (the same grid
    /// of pixels), and only depth that is there: a buffer the game cleared for an unrelated target has nothing to go by.
    ///
    /// Other draws into that colour buffer, with no depth to read, keep the scale for a while, or the buffer would go from
    /// one image to another and back within a frame.
    fn follow_half_scale_depth(
        &mut self,
        colour: &mut SurfaceParams,
        depth: &mut SurfaceParams,
        viewport: &Rect<u32>,
        reads_depth: bool,
    ) {
        const MAX_FOLLOWERS: usize = 8;
        if self.downscaled.is_empty() && self.half_scale_followers.is_empty() {
            return;
        }
        let key = (colour.addr, (colour.width, colour.height), colour.format);
        let follower = self.half_scale_followers.iter().position(|entry| (entry.addr, entry.size, entry.format) == key);

        let mut halves = (false, false);
        let mut at_full_scale = false;
        let reach = depth.interval_of_rect(viewport, 0);
        if reads_depth && colour.scale.scale == depth.scale.scale && !reach.is_empty() {
            for id in self.surfaces_in(depth.addr, depth.size) {
                let base = self.base(id);
                let has = &base.params;
                if has.kind == SurfaceType::Fill
                    || (has.format, has.scale.scale, has.stride) != (depth.format, depth.scale.scale, depth.stride)
                    || !base.is_valid(&reach)
                {
                    continue;
                }
                if has.scale.half_x || has.scale.half_y {
                    halves = (has.scale.half_x, has.scale.half_y);
                } else {
                    at_full_scale = true;
                }
            }
        }

        if at_full_scale {
            // Nothing to follow.
            if let Some(index) = follower {
                self.half_scale_followers.remove(index);
            }
            return;
        }
        if halves != (false, false) {
            let (addr, size, format) = key;
            let entry = HalfScaleFollower { addr, size, format, halves, seen: self.frame };
            match follower {
                Some(index) => self.half_scale_followers[index] = entry,
                None => push_bounded(&mut self.half_scale_followers, MAX_FOLLOWERS, entry),
            }
        } else {
            let Some(index) = follower else { return };
            let known = self.half_scale_followers[index];
            if self.frame - known.seen > BUFFER_MEMORY_VBLANKS {
                self.half_scale_followers.remove(index);
                return;
            }
            halves = known.halves;
        }
        for params in [colour, depth] {
            (params.scale.half_x, params.scale.half_y) = halves;
        }
    }

    pub(super) fn note_shape_sampled(&mut self, params: &SurfaceParams) {
        if self.drawn_shapes.note(params, false, self.frame) | self.copied_shapes.note(params, false, self.frame) {
            self.last_target = None;
        }
    }
    /// The rows that the destination of a texture copy was sampled with of late, if those are more.
    pub(super) fn note_shape_copied(&mut self, params: &SurfaceParams) -> Option<u32> {
        if self.copied_shapes.note(params, true, self.frame) {
            self.last_target = None;
        }
        self.copied_shapes.taller(params, self.frame)
    }
    /// Makes the surfaces of a target with the most rows that its buffers were used with of late.
    ///
    /// A game can use one buffer with more rows at one time than at another: its scene's colour buffer of 512x400 as a
    /// texture of 512x512, its depth buffer with a second colour target of 512x512 (Dragon Quest VIII, every frame). A
    /// surface for each shape is two images of the same memory, and what one holds reaches the other by a copy of all of
    /// it. So the draw goes into the part of the taller surface that is its own, as it does into any surface that has more
    /// than the target. Colour and depth go together (they have to be of one size), which is why neither does where the two
    /// were both used with more rows and differ.
    ///
    /// Where one of the two was and the other never is used but as the target, the other is made with those rows too, and
    /// both are looked up as the surfaces made, which this returns: its rows beyond the target's are memory behind its
    /// buffer, which this surface is never asked to have anything for. (Batman: Arkham Origins Blackgate keeps both eyes in
    /// a colour buffer of 256x800 that its bloom reads as a texture of 256x1024, with a depth buffer of 256x800: two images
    /// of the colour buffer, and every half of the picture copied from one to the other twice a frame, 20 million pixels
    /// at 7x.)
    fn make_taller(
        &mut self,
        runtime: &mut R,
        colour: &SurfaceParams,
        depth: &SurfaceParams,
        (uses_colour, uses_depth): (bool, bool),
    ) -> Option<(SlotId, SlotId)> {
        let mut rows = [None; 2];
        for (rows, (params, is_used)) in rows.iter_mut().zip([(colour, uses_colour), (depth, uses_depth)]) {
            if is_used {
                if self.drawn_shapes.note(params, true, self.frame) {
                    self.last_target = None;
                }
                *rows = self.drawn_shapes.taller(params, self.frame);
            }
        }
        let tall_of = |params: &SurfaceParams, rows: u32| {
            let mut tall = SurfaceParams { height: rows, ..params.clone() };
            tall.update();
            tall
        };
        let mut make =
            |params: &SurfaceParams, rows: u32| self.surface(runtime, &tall_of(params, rows), ScaleMatch::Exact, false);
        match rows {
            [None, None] => None,
            [Some(of_colour), None] | [None, Some(of_colour)] if uses_colour && uses_depth => {
                let rows = of_colour;
                // Within the memory its buffer lies in.
                let fits = |params: &SurfaceParams| {
                    let end = if params.addr.0 >= FCRAM_PADDR { FCRAM_N3DS_PADDR_END } else { VRAM_PADDR_END };
                    tall_of(params, rows).end.0 <= end
                };
                if colour.width != colour.stride
                    || depth.width != depth.stride
                    || !rows.is_multiple_of(8)
                    || !fits(colour)
                    || !fits(depth)
                {
                    return None;
                }
                let ids = (make(colour, rows), make(depth, rows));
                let is_in = |id: SlotId, params| id.is_some() && self.params(id).can_sub_rect(params);
                (is_in(ids.0, colour) && is_in(ids.1, depth)).then_some(ids)
            }
            [of_colour, of_depth] => {
                if !uses_colour || !uses_depth || of_colour == of_depth {
                    if let Some(rows) = of_colour {
                        make(colour, rows);
                    }
                    if let Some(rows) = of_depth {
                        make(depth, rows);
                    }
                }
                None
            }
        }
    }

    /// Whether all that others have of the range is in surfaces with rows of another width: nothing that a draw which
    /// overwrites it could take over as it is.
    fn is_held_in_another_shape(&self, id: SlotId, params: &SurfaceParams, range: &Interval) -> bool {
        let mut others = self.surfaces_in(range.start, length(range)).into_iter().filter(|&other| {
            let base = self.base(other);
            let part = overlap(&base.params.interval(), range);
            other != id && !part.is_empty() && !base.invalid.covers(&part)
        });
        let Some(first) = others.next() else { return false };
        std::iter::once(first).chain(others).all(|other| {
            let has = self.params(other);
            has.kind != SurfaceType::Fill && has.stride != params.stride
        })
    }

    /// The screen that a copy to the range is for.
    pub(super) fn screen_of(&mut self, range: &Interval) -> Option<Screen> {
        if let Some(screens) = &self.screens {
            self.screen_scales.note_screens(screens);
        }
        self.screen_scales.screen_of(range)
    }
    /// What goes to a screen's buffer is that screen's picture, and marks the uses of the target it was drawn through.
    /// Where the bottom screen has a scale of its own, its buffer has the picture at the scale it comes at, and not in an
    /// image of the top screen's scale that was made for it before. This is for that.
    pub(super) fn match_for_copy(&mut self, source: &Interval, screen: Option<Screen>) -> ScaleMatch {
        if let Some(screen) = screen {
            self.screen_scales.note_copied_out(source, screen);
        }
        if screen == Some(Screen::Bottom) && self.screens_differ() { ScaleMatch::Exact } else { ScaleMatch::Upscale }
    }
}

fn clamp_rect(rect: Rect<i32>, width: u32, height: u32) -> Rect<u32> {
    let (x, y) = (|edge: i32| edge.clamp(0, width as i32) as u32, |edge: i32| edge.clamp(0, height as i32) as u32);
    Rect { left: x(rect.left), top: y(rect.top), right: x(rect.right), bottom: y(rect.bottom) }
}
