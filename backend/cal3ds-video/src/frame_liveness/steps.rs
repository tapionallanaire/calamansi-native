// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: what draws, transfers and fills read and write, from their registers.

use super::{State, is_in, vote};
use crate::liveness::{
    DrawKey, Edge, LayoutKind, LinePattern, Link, MemoryLayout, MemoryRange, Solver, Step, StepKind, make_layout,
    mix_hash,
};
use cal3ds_api::PAddr;
use cal3ds_pica::F24;
#[cfg(not(test))]
use cal3ds_pica::draw_facts::sampled_units;
use cal3ds_pica::facts::{DrawFacts, DrawTextureRows, Vote};
use cal3ds_pica::regs::{
    BlendEquation, BlendFactor, ColorFormat, CubeFace, DepthFormat, DisplayTransferConfig, FragmentOperationMode,
    LogicOp, MemoryFillConfig, PixelFormat, RasterizerRegs, RegsInternal, ScalingMode, ScissorMode, TextureConfig,
    TextureFormat, TextureType, WrapMode,
};
use std::cmp::Ordering;

// The one of `pica-draw-facts` is a stub so far.
#[cfg(test)]
use super::tests::sampled_units;

/// Bits a pixel of a texture takes.
fn texture_bits(format: TextureFormat) -> u32 {
    match format {
        TextureFormat::RGB8 => 24,
        TextureFormat::RGB5A1
        | TextureFormat::RGB565
        | TextureFormat::RGBA4
        | TextureFormat::IA8
        | TextureFormat::RG8 => 16,
        TextureFormat::I8 | TextureFormat::A8 | TextureFormat::IA4 | TextureFormat::ETC1A4 => 8,
        TextureFormat::I4 | TextureFormat::A4 | TextureFormat::ETC1 => 4,
        // RGBA8, and the most there can be for a format that is not known
        _ => 32,
    }
}
/// Bytes of a texture with all of its levels, which stop at tiles of 8x8 pixels.
pub(super) fn texture_bytes(width: u32, height: u32, bits_per_pixel: u32, max_level: u32) -> u32 {
    let (mut width, mut height) = (width, height);
    let mut total = 0;
    for _ in 0..=max_level {
        total += width * height * bits_per_pixel / 8;
        if width <= 8 || height <= 8 {
            break;
        }
        width >>= 1;
        height >>= 1;
    }
    total
}
/// The C++ ends the program at a format that does not exist. Here it counts as the largest one.
fn depth_bytes(format: DepthFormat) -> u32 {
    if [DepthFormat::D16, DepthFormat::D24, DepthFormat::D24S8].contains(&format) {
        format.bytes_per_pixel()
    } else {
        4
    }
}
/// The same. (`bytes_per_pixel` gives 0 for one: the draw would write nothing, and might be left out.)
fn colour_bytes(format: ColorFormat) -> u32 {
    if format.0 <= ColorFormat::RGBA4.0 { format.bytes_per_pixel() } else { 4 }
}
/// The same.
fn pixel_bytes(format: PixelFormat) -> u32 {
    if format.0 <= PixelFormat::RGBA4.0 { format.bytes_per_pixel() } else { 4 }
}

// `f32::min` and `max` drop a NaN, which a game can write into the viewport. These hand it on, as `std::min` and
// `std::max` do with one in the first place: nothing is known of the rows then.
fn min(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}
fn max(a: f32, b: f32) -> f32 {
    if a < b { b } else { a }
}
/// Width or height of the viewport, of which the registers hold half.
fn viewport_size(raw: u32) -> f32 {
    F24::from_raw(raw).get() * 2.0
}
fn viewport_right(rasterizer: &RasterizerRegs) -> f32 {
    rasterizer.viewport_corner().x() as f32 + viewport_size(rasterizer.viewport_size_x())
}
fn bytes_from(start: PAddr, bytes: u32, layout: MemoryLayout) -> MemoryRange {
    MemoryRange::new(start, start.offset(bytes), layout)
}

/// What a draw reads and writes as a colour, depth or stencil buffer.
struct Buffer {
    start: PAddr,
    row_bytes: u32,
    layout: MemoryLayout,
}
impl Buffer {
    fn colour(regs: &RegsInternal) -> Self {
        let target = regs.framebuffer.framebuffer();
        let bytes = colour_bytes(target.color_format());
        Self::new(target.color_buffer_physical_address(), LayoutKind::Colour, target.width(), bytes)
    }
    fn depth(regs: &RegsInternal, kind: LayoutKind) -> Self {
        let target = regs.framebuffer.framebuffer();
        Self::new(target.depth_buffer_physical_address(), kind, target.width(), depth_bytes(target.depth_format()))
    }
    fn new(start: PAddr, kind: LayoutKind, width: u32, bytes: u32) -> Self {
        Self { start, row_bytes: width * bytes, layout: make_layout(kind, width, bytes * 8) }
    }
    fn range(&self, height: u32) -> MemoryRange {
        bytes_from(self.start, self.row_bytes * height, self.layout)
    }
}

/// Memory a texture unit samples: one piece, or the six sides of a cube.
fn sampled_pieces(
    regs: &RegsInternal,
    unit: usize,
    config: &TextureConfig,
    format: TextureFormat,
) -> impl Iterator<Item = MemoryRange> {
    let bits = texture_bits(format);
    let bytes = texture_bytes(config.width(), config.height(), bits, config.lod().max_level());
    let layout = make_layout(LayoutKind::Texture, config.width(), bits);
    let kind = texture_kind(unit, config);
    let sides = match kind {
        TextureType::DISABLED => 0,
        TextureType::TEXTURE_CUBE | TextureType::SHADOW_CUBE => 6,
        _ => 1,
    };
    CubeFace::ALL.into_iter().take(sides).map(move |face| {
        let start = if sides == 6 { regs.texturing.cube_physical_address(face) } else { config.physical_address() };
        bytes_from(start, bytes, layout)
    })
}
/// Only unit 0 can have anything but plain textures.
fn texture_kind(unit: usize, config: &TextureConfig) -> TextureType {
    if unit == 0 { config.texture_type() } else { TextureType::TEXTURE_2D }
}

/// What the registers of a draw tell on their own, and so what is worth asking of its [`DrawFacts`].
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AskedDraw {
    /// Its depth buffer was drawn with more than one colour buffer lately.
    shared_depth: bool,
    may_replace_target: bool,
    wants_texture_rows: bool,
    /// Its viewport is as wide as what is in use of the buffer.
    spans_colour_in_use: bool,
    spans_depth_in_use: bool,
}
/// What the facts say.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FoundOfDraw {
    pub replaces_target: bool,
    pub texture_rows: Option<DrawTextureRows>,
    /// It writes every pixel of the rows it is confined to anew, whatever those held: a clear done by drawing, also a
    /// backdrop that writes depth with the test at always and leaves the stencil alone.
    pub overwrites_colour: bool,
    pub overwrites_depth: bool,
    pub overwrites_stencil: bool,
}
impl AskedDraw {
    pub fn answer(&self, facts: &mut dyn DrawFacts) -> FoundOfDraw {
        // Whether the triangles cover the viewport has their vertices shaded. Of a mesh that costs a few tenths of a
        // millisecond, and has made a difference only where two colour buffers take turns with one depth buffer, the two
        // eyes of a game, and a backdrop resets the depth before each: asked there only. (Kirby: Planet Robobot draws
        // its flat layers as meshes of a few hundred vertices with the depth test off, twice a frame, for one eye.)
        let may_ask = !facts.cover_test_is_costly() || self.shared_depth || facts.may_overwrite_colour();
        let covers = |facts: &mut dyn DrawFacts| may_ask && facts.covers_viewport();

        let replaces_target = self.may_replace_target && covers(facts);
        let texture_rows = if self.wants_texture_rows { facts.texture_rows() } else { None };
        let overwrites_colour = facts.may_overwrite_colour()
            && (self.spans_colour_in_use || facts.viewport_spans_target())
            && covers(facts);
        // A draw that overwrites depth without touching stencil replaces only the depth values, and leaves alone what
        // else is read of the same memory.
        let spans_depth = self.spans_depth_in_use || facts.viewport_spans_target();
        let overwrites_stencil = spans_depth && facts.may_overwrite_depth() && covers(facts);
        let overwrites_depth = overwrites_stencil || spans_depth && facts.may_overwrite_depth_values() && covers(facts);
        FoundOfDraw { replaces_target, texture_rows, overwrites_colour, overwrites_depth, overwrites_stencil }
    }
}

/// What the step of a draw is made from, short of its textures. What is read for a step and missing here would make two
/// different draws one: the comparison that is made now and then is what would show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DrawSignature {
    colour: PAddr,
    depth: PAddr,
    size: (u32, u32),
    formats: (u32, u32),
    viewport_y: (i32, u32),
    scissor: (u32, u32, u32),
    flags: [bool; 15],
}
impl DrawSignature {
    fn of(regs: &RegsInternal, found: &FoundOfDraw, may_leave_out: bool) -> Self {
        let target = regs.framebuffer.framebuffer();
        let merger = regs.framebuffer.output_merger();
        let rasterizer = &regs.rasterizer;
        let scissor = rasterizer.scissor_test();
        Self {
            colour: target.color_buffer_physical_address(),
            depth: target.depth_buffer_physical_address(),
            size: (target.width(), target.height()),
            formats: (target.color_format().0, target.depth_format().0),
            viewport_y: (rasterizer.viewport_corner().y(), rasterizer.viewport_size_y()),
            scissor: (scissor.mode().0, scissor.y1(), scissor.y2()),
            flags: [
                target.allow_color_write() != 0,
                target.allow_depth_stencil_write() != 0,
                regs.framebuffer.is_shadow_rendering(),
                merger.stencil_test().enable(),
                merger.red_enable(),
                merger.green_enable(),
                merger.blue_enable(),
                merger.alpha_enable(),
                merger.depth_write_enable(),
                merger.depth_test_enable(),
                found.replaces_target,
                found.overwrites_colour,
                found.overwrites_depth,
                found.overwrites_stencil,
                may_leave_out,
            ],
        }
    }
}

/// The last draw that went the long way, if it sampled nothing the GPU wrote. A draw with the same signature that
/// samples nothing of that either, with nothing else noted in between, is the same step once more, and noting that twice
/// changes nothing but the counts. Games draw dozens of things one after the other into one target with textures of their
/// own, which is all that differs between them here.
#[derive(Debug, Default)]
pub(super) struct DrawMemo {
    valid: bool,
    signature: DrawSignature,
    events: u64,
    key: u64,
    carried_out: bool,
    kept_for_later: bool,
    left_out_of_replay: bool,
}

const DRAW: usize = StepKind::Draw as usize;

impl State {
    /// Notes what buffers a draw uses. `None` if it is carried out in any case.
    pub fn ask_about_draw(&mut self, regs: &RegsInternal, immediate: bool) -> Option<AskedDraw> {
        self.unseen.just_left_out = false;
        self.replay.just_left_out = false;
        if !self.active {
            return None;
        }
        let target = regs.framebuffer.framebuffer();
        let colour = target.color_buffer_physical_address();
        let shared_depth = self.depth_uses.note_pairing(target.depth_buffer_physical_address(), colour, self.frame);
        self.note_columns(regs);
        if immediate {
            // Its vertices are with the rasterizer already.
            self.carries_out_draw(regs, &FoundOfDraw::default(), false);
            return None;
        }
        let rasterizer = &regs.rasterizer;
        let spans = |buffer: Buffer| {
            let (left, right) = (rasterizer.viewport_corner().x(), viewport_right(rasterizer));
            self.columns.viewport_spans_columns_in_use(buffer.start, buffer.layout, left, right, self.frame)
        };
        Some(AskedDraw {
            shared_depth,
            may_replace_target: may_replace_target(regs),
            wants_texture_rows: self.wants_texture_rows(regs),
            spans_colour_in_use: spans(Buffer::colour(regs)),
            spans_depth_in_use: spans(Buffer::depth(regs, LayoutKind::Depth)),
        })
    }
    pub fn note_draw(&mut self, facts: &mut dyn DrawFacts, asked: &AskedDraw, found: &FoundOfDraw) -> Vote {
        if asked.shared_depth {
            self.log.note_shared_depth(facts, found.overwrites_depth);
        }
        vote(self.carries_out_draw(facts.regs(), found, true))
    }

    /// Notes how far a draw reaches into its buffers.
    fn note_columns(&mut self, regs: &RegsInternal) {
        let target = regs.framebuffer.framebuffer();
        let merger = regs.framebuffer.output_merger();
        let scissor = regs.rasterizer.scissor_test();
        let mut right = viewport_right(&regs.rasterizer);
        if scissor.mode() == ScissorMode::INCLUDE {
            right = min(right, scissor.x2() as f32 + 1.0);
        }
        let (width, height) = (target.width(), target.height());
        let writes_depth_stencil = target.allow_depth_stencil_write() != 0
            && (merger.depth_write_enable() || (regs.framebuffer.has_stencil() && merger.stencil_test().enable()));
        let uses_depth =
            !regs.framebuffer.is_shadow_rendering() && (merger.depth_test_enable() || writes_depth_stencil);

        let used = |uses: bool, buffer: Buffer| {
            if uses && !buffer.start.is_null() { buffer.range(height) } else { MemoryRange::default() }
        };
        let colour_buffer = used(target.allow_color_write() != 0, Buffer::colour(regs));
        let depth_buffer = used(uses_depth, Buffer::depth(regs, LayoutKind::Depth));
        let draw = DrawKey {
            colour: colour_buffer.start,
            depth: depth_buffer.start,
            size: (width << 16) | height,
            formats: (target.color_format().0 << 8) | target.depth_format().0,
            right: (right.ceil() as u32).min(width),
            frame: self.frame,
        };
        self.columns.note_draw(&draw, &colour_buffer, &depth_buffer);
    }

    /// Whether a draw samples something the GPU drew in a way that makes it worth finding out how its texture
    /// coordinates go with the rows of its target.
    fn wants_texture_rows(&self, regs: &RegsInternal) -> bool {
        if regs.pipeline.num_vertices() > 6 {
            return false;
        }
        self.any_sampled(regs, |unit, config, piece| {
            config.lod().max_level() == 0
                && texture_kind(unit, config) == TextureType::TEXTURE_2D
                && self.written.intersects(piece)
        })
    }
    /// Whether a draw samples memory the GPU wrote: exactly when its step gets a read for a texture.
    fn samples_written(&self, regs: &RegsInternal) -> bool {
        self.any_sampled(regs, |_, _, piece| self.written.intersects(piece))
    }
    fn any_sampled(&self, regs: &RegsInternal, is_one: impl Fn(usize, &TextureConfig, &MemoryRange) -> bool) -> bool {
        let units = sampled_units(regs);
        units != 0
            && regs.texturing.textures().iter().enumerate().any(|(unit, texture)| {
                units >> unit & 1 != 0
                    && sampled_pieces(regs, unit, texture.config, texture.format)
                        .any(|piece| is_one(unit, texture.config, &piece))
            })
    }

    /// Notes a draw. False if it is to be left out.
    pub fn carries_out_draw(&mut self, regs: &RegsInternal, found: &FoundOfDraw, may_leave_out: bool) -> bool {
        // The draw before once more, as far as anything here goes: the same answer
        let signature = DrawSignature::of(regs, found, may_leave_out);
        let plain = !self.samples_written(regs);
        self.log.draws_asked += 1;
        // (`events` also counts whenever `run_ahead_suppressed` changes)
        let known = plain && self.memo.valid && self.memo.events == self.events && self.memo.signature == signature;
        // One in 64 of them goes the long way all the same and is compared.
        let compare = known && self.log.compares_next_memo();
        if known && !compare {
            self.log.draws_repeated += 1;
            self.seen[DRAW] += 1;
            if self.memo.left_out_of_replay {
                self.run_ahead_skip.note_skipped(StepKind::Draw);
            } else if !self.memo.carried_out {
                self.left_out[DRAW] += 1;
            } else if self.memo.kept_for_later {
                self.kept_for_later[DRAW] += 1;
            }
            self.last_carried_out = self.memo.carried_out;
            return self.memo.carried_out;
        }
        if !known {
            self.log.note_unlike_memo(plain, self.memo.valid, self.memo.events == self.events);
        }

        let step = self.draw_step(regs, found, may_leave_out);
        let key = step.key;
        let kept_before = self.kept_for_later[DRAW];
        let carried_out = self.submit(step);
        if compare && (key, carried_out) != (self.memo.key, self.memo.carried_out) {
            self.log.note_memo_difference((key, carried_out), (self.memo.key, self.memo.carried_out));
        }
        self.memo = DrawMemo {
            valid: plain,
            signature,
            events: self.events,
            key,
            carried_out,
            kept_for_later: self.kept_for_later[DRAW] != kept_before,
            left_out_of_replay: self.replay.just_left_out,
        };
        carried_out
    }

    fn draw_step(&mut self, regs: &RegsInternal, found: &FoundOfDraw, may_leave_out: bool) -> Step {
        let target = regs.framebuffer.framebuffer();
        let merger = regs.framebuffer.output_merger();
        let height = target.height();
        let shadow = regs.framebuffer.is_shadow_rendering();
        let stencil = regs.framebuffer.has_stencil() && merger.stencil_test().enable();

        let (rows, rows_exact) = rows_of_draw(regs, found.texture_rows.as_ref());
        let overwrites = |overwrites: bool| overwrites && rows_exact && !shadow;
        let mut step = Step {
            kind: StepKind::Draw,
            rows,
            // What cannot be left out is carried out, and that is all: it is needed only if what it writes is, as any
            // draw. It used to count as on display, and with it everything it reads: Castlevania: Lords of Shadow -
            // Mirror of Fate has a draw given vertex by vertex in its HUD in some scenes, into each eye, and where it is
            // there none of the frame's 1,500 draws was left out. Should such a draw read what was left out and
            // something shown read what it wrote, that is caught there, as with any step carried out over stale memory.
            always_carried_out: !may_leave_out,
            ..Step::default()
        };

        let writes_colour = target.color_buffer_address() != 0
            && target.allow_color_write() != 0
            && (shadow
                || merger.red_enable()
                || merger.green_enable()
                || merger.blue_enable()
                || merger.alpha_enable());
        if writes_colour {
            self.put_buffer(&mut step, 0, &Buffer::colour(regs), true);
            step.replaces = found.replaces_target || overwrites(found.overwrites_colour);
            step.renews = step.replaces;
        }

        let has_depth = target.depth_buffer_address() != 0 && !shadow;
        let may_write = target.allow_depth_stencil_write() != 0;
        let writes_depth = merger.depth_write_enable() && may_write;
        let uses_depth = has_depth && (merger.depth_test_enable() || writes_depth);
        let uses_stencil = has_depth && stencil;
        let writes_stencil = uses_stencil && may_write;
        if uses_depth {
            self.put_buffer(&mut step, 1, &Buffer::depth(regs, LayoutKind::Depth), writes_depth);
            // A clear done by drawing: games whose two eyes share a depth buffer clear it this way before each (Star Fox
            // 64 3D, Nintendogs + Cats), and what the other eye left in it is then no part of this one. Without stencil
            // bits that is all of the buffer.
            step.replaces_depth = writes_depth && overwrites(found.overwrites_depth);
            step.replaces_stencil = step.replaces_depth && !regs.framebuffer.has_stencil();
        }
        if uses_stencil {
            self.put_buffer(&mut step, 2, &Buffer::depth(regs, LayoutKind::Stencil), writes_stencil);
            step.replaces_stencil = writes_stencil && overwrites(found.overwrites_stencil);
        }

        // What the target holds goes into the result, unless all of it is replaced. That is what was drawn there as a
        // surface with rows of this length: the same memory is another image as anything else, and no game shows that.
        let held = [
            writes_colour && !step.replaces,
            uses_depth && !step.replaces_depth,
            uses_stencil && !step.replaces_stencil,
        ];
        for (buffer, _) in held.into_iter().enumerate().filter(|(_, held)| *held) {
            let range = step.rows_of(buffer, rows.0, rows.1);
            self.add_read(&mut step, range, Link::Rows { buffer: buffer as u8 });
        }
        if step.writes.iter().all(MemoryRange::is_empty) {
            // Nothing to go by rows with
            step.rows = (0, 0);
        }
        self.add_textures(&mut step, regs, found.texture_rows.as_ref(), height);

        let depth = if uses_depth { 1 } else { 2 };
        let depth_start = step.rows_of(depth, rows.0, rows.1).start;
        step.key = draw_key(
            &step,
            self.anchor,
            (u64::from(depth_start.0) << 2) | u64::from(writes_depth) | u64::from(writes_stencil) << 1,
            stencil,
        );
        step
    }
    fn put_buffer(&mut self, step: &mut Step, index: usize, buffer: &Buffer, writes: bool) {
        step.buffer_start[index] = buffer.start;
        step.row_bytes[index] = buffer.row_bytes;
        step.buffer_layout[index] = buffer.layout;
        if writes {
            step.writes[index] = step.rows_of(index, step.rows.0, step.rows.1);
            self.written.add(&step.writes[index]);
        }
    }
    /// Memory the GPU never wrote holds what the game put there, which is always as it should be.
    fn add_read(&self, step: &mut Step, range: MemoryRange, link: Link) {
        if self.written.intersects(&range) {
            step.reads.push((range, Some(link)));
        }
    }
    fn add_textures(
        &mut self,
        step: &mut Step,
        regs: &RegsInternal,
        rows: Option<&DrawTextureRows>,
        target_height: u32,
    ) {
        let units = sampled_units(regs);
        for (unit, texture) in regs.texturing.textures().iter().enumerate().filter(|(unit, _)| units >> unit & 1 != 0) {
            let config = texture.config;
            let set = if unit == 2 && regs.texturing.main_config().texture2_use_coord1() { 1 } else { unit };
            let link = rows
                .and_then(|rows| rows.units[set])
                .filter(|_| texture_kind(unit, config) == TextureType::TEXTURE_2D && step.follows_rows())
                .and_then(|line| texture_link(config, texture.format, line, target_height, step.rows));
            if let Some(link) = &link {
                self.log.note_past_edge(step, link, config);
            }
            for piece in sampled_pieces(regs, unit, config, texture.format) {
                self.add_read(step, piece, link.unwrap_or(Link::Whole));
            }
        }
    }

    /// Notes a display transfer or texture copy. False if it is to be left out; the game is told it is done as usual.
    pub fn carries_out_transfer(&mut self, config: &DisplayTransferConfig) -> bool {
        self.unseen.just_left_out = false;
        self.replay.just_left_out = false;
        if !self.active {
            return true;
        }
        let (mut step, source, link) = if config.is_texture_copy() { copy_step(config) } else { transfer_step(config) };
        let destination = step.writes[0];
        if destination.is_empty() {
            return true;
        }
        self.written.add(&destination);
        self.columns.note_whole_write(&destination, self.frame, None);
        self.add_read(&mut step, source, link);
        if step.reads.is_empty() {
            // Nothing the GPU wrote is read: nothing to go by rows with
            step.rows = (0, 0);
        }

        let places =
            (u64::from(config.physical_input_address().0) << 32) | u64::from(config.physical_output_address().0);
        let base = mix_hash(step.kind as u64, places);
        let base = mix_hash(base, (u64::from(destination.end.0) << 1) | u64::from(step.replaces));
        step.key = self.next_occurrence(base);
        self.anchor = step.key;
        // A copy with gaps leaves alone what is between the lines of an image, which is no part of the image.
        step.renews = true;
        let shown = is_in(&self.shown_places, &destination);
        let carried_out = self.submit(step);
        if shown {
            // An image, or a part of one, is where it gets displayed from: what follows is counted from here.
            self.stretch = base;
            self.stretch_began_in_frame = true;
            self.occurrences.clear();
        }
        carried_out
    }

    /// Notes a memory fill. False if it is to be left out.
    pub fn carries_out_fill(&mut self, config: &MemoryFillConfig) -> bool {
        self.unseen.just_left_out = false;
        self.replay.just_left_out = false;
        let range = MemoryRange::new(config.start_address(), config.end_address(), 0);
        if !self.active || range.is_empty() {
            return true;
        }
        self.written.add(&range);
        self.columns.note_whole_write(&range, self.frame, None);
        let base = mix_hash(StepKind::Fill as u64, (u64::from(range.start.0) << 32) | u64::from(range.end.0));
        let key = self.next_occurrence(base);
        self.anchor = key;
        let writes = [range, MemoryRange::default(), MemoryRange::default()];
        self.submit(Step { kind: StepKind::Fill, key, writes, replaces: true, renews: true, ..Step::default() })
    }
}

/// Whether a draw replaces all its target holds, if its triangles cover the viewport.
fn may_replace_target(regs: &RegsInternal) -> bool {
    let target = regs.framebuffer.framebuffer();
    let merger = regs.framebuffer.output_merger();
    // Two triangles at the most. Whether they face the way that is drawn is looked at with their vertices.
    if regs.pipeline.num_vertices() > 6 {
        return false;
    }
    // No pixel is kept from being written
    if merger.alpha_test().enable()
        || merger.depth_test_enable()
        || merger.stencil_test().enable()
        || merger.fragment_operation_mode() != FragmentOperationMode::DEFAULT
    {
        return false;
    }
    // All of each pixel is written, and nothing of what it held goes into the result
    let writes_all = target.allow_color_write() != 0
        && merger.red_enable()
        && merger.green_enable()
        && merger.blue_enable()
        && merger.alpha_enable();
    let blending = merger.alpha_blending();
    let takes_source = if merger.alphablend_enable() {
        [blending.factor_source_rgb(), blending.factor_source_a()] == [BlendFactor::ONE; 2]
            && [blending.factor_dest_rgb(), blending.factor_dest_a()] == [BlendFactor::ZERO; 2]
            && [blending.blend_equation_rgb(), blending.blend_equation_a()] == [BlendEquation::ADD; 2]
    } else {
        merger.logic_op() == LogicOp::COPY
    };
    if !writes_all || !takes_source {
        return false;
    }
    // The viewport is all of the target
    let rasterizer = &regs.rasterizer;
    let corner = rasterizer.viewport_corner();
    rasterizer.scissor_test().mode() == ScissorMode::DISABLED
        && corner.x() <= 0
        && corner.y() <= 0
        && viewport_right(rasterizer) >= target.width() as f32
        && corner.y() as f32 + viewport_size(rasterizer.viewport_size_y()) >= target.height() as f32
}

/// The rows that viewport, scissor and vertices confine a draw to, in whole tiles, and whether those are the rows of the
/// viewport exactly: only then does a draw that overwrites its viewport overwrite all of the rows it is taken to write.
///
/// Viewport and scissor count from the bottom, and the bottom row is the last one in memory.
fn rows_of_draw(regs: &RegsInternal, texture_rows: Option<&DrawTextureRows>) -> ((u32, u32), bool) {
    let height = regs.framebuffer.framebuffer().height();
    let rasterizer = &regs.rasterizer;
    let scissor = rasterizer.scissor_test();
    let viewport_bottom = rasterizer.viewport_corner().y() as f32;
    let viewport_top = viewport_bottom + viewport_size(rasterizer.viewport_size_y());
    let (mut bottom, mut top) = (viewport_bottom, viewport_top);
    if scissor.mode() == ScissorMode::INCLUDE {
        bottom = max(bottom, scissor.y1() as f32);
        top = min(top, scissor.y2() as f32 + 1.0);
    }
    // A draw of a few vertices reaches no further than they lie. A game that keeps the images of both eyes in one buffer
    // makes the smaller images its bloom is built from with a draw for each eye, into a part of a buffer each, through a
    // viewport of the whole buffer: taken to write all of that, the draw for the eye that is not shown counted as making
    // what the other eye's image is read from.
    // (By a row at the least: a draw over all of its viewport has its vertices a part of a pixel inside the edges or
    // outside of them, and is one that writes all the rows)
    if let Some((lowest, highest)) = texture_rows.and_then(|rows| rows.span) {
        if lowest >= bottom + 1.0 {
            bottom = lowest;
        }
        if highest <= top - 1.0 {
            top = highest;
        }
    }
    let whole_viewport = bottom == viewport_bottom && top == viewport_top;
    let rows = height as f32;
    let bottom = bottom.floor().clamp(0.0, rows);
    let top = top.ceil().clamp(0.0, rows);
    // (Also where one of them is not a number)
    if top.partial_cmp(&bottom) != Some(Ordering::Greater) {
        return ((0, height), false);
    }
    let first = height - top as u32;
    let last = height - bottom as u32;
    let tiles = (first - first % Solver::TILE_ROWS, last.next_multiple_of(Solver::TILE_ROWS).min(height));
    let exact = whole_viewport
        && tiles == (first, last)
        && viewport_bottom >= 0.0
        && viewport_top <= rows
        && viewport_bottom == viewport_bottom.floor()
        && viewport_top == viewport_top.floor();
    (tiles, exact)
}

/// Which rows of a texture a row of the target takes from, where the coordinates go with the rows in a straight line, as
/// rows of memory, which run from the top down in both. `None` if any of it may go into any row.
fn texture_link(
    config: &TextureConfig,
    format: TextureFormat,
    (scale, offset): (f32, f32),
    target_height: u32,
    target_rows: (u32, u32),
) -> Option<Link> {
    let row_bytes = config.width() * texture_bits(format) / 8;
    if config.lod().max_level() != 0 || row_bytes == 0 {
        return None;
    }
    let rows = config.height() as f32;
    let scale = scale * rows;
    let offset = rows - scale * target_height as f32 - offset * rows;
    // Where the coordinates run past the texture's edge within the draw, the rows of the target that stay inside it still
    // take from the rows they map to: a blur over a whole buffer takes rows a row and a half up and down from each one,
    // and counted as reading all of its source, which made both eyes' parts of a buffer that holds both needed for the
    // part of one (Batman: Arkham Origins Blackgate). Past the edge the row at the edge is taken, or none, or the rows
    // come round again, each followed as it is.
    let edge = match config.wrap_t() {
        WrapMode::REPEAT | WrapMode::REPEAT2 | WrapMode::REPEAT3 => Edge::Repeats,
        WrapMode::MIRRORED_REPEAT => Edge::Mirrors,
        _ => Edge::Stops,
    };
    let link = Link::Mapped { scale, offset, row_bytes, rows: config.height(), edge };
    // (Not past the edge with the two modes that do one thing at one edge and another at the other)
    let inside_only = matches!(config.wrap_t(), WrapMode::CLAMP_TO_EDGE2 | WrapMode::CLAMP_TO_BORDER2);
    let past_edge = link.past_edge(target_rows.0, target_rows.1);
    // Not one row for all of the target
    (scale.abs() > 1.0 / 64.0 && offset.is_finite() && !(inside_only && past_edge)).then_some(link)
}

fn draw_key(step: &Step, anchor: u64, depth: u64, stencil: bool) -> u64 {
    let colour = &step.writes[0];
    // With the stencil test on it is another kind of work: it writes what a draw without it does not, and what was
    // learned of the one says nothing of the other.
    let flags = [step.replaces, step.always_carried_out, step.replaces_depth, stencil, step.replaces_stencil];
    let flags = flags.iter().rev().fold(0, |bits, &flag| bits << 1 | u64::from(flag));
    let parts =
        [anchor, (u64::from(colour.start.0) << 32) | u64::from(colour.end.0), colour.layout.into(), depth, flags];
    let key = parts.into_iter().fold(StepKind::Draw as u64, mix_hash);
    let key = step.reads.iter().fold(key, |key, (read, _)| mix_hash(key, read.start.0.into()));
    step.reads.iter().fold(key, |key, (_, link)| match link {
        // The same draw with other texture coordinates takes from other rows
        Some(Link::Mapped { scale, offset, .. }) => {
            let key = mix_hash(key, (scale * 256.0).round() as i64 as u64);
            mix_hash(key, (offset * 4.0).round() as i64 as u64)
        }
        _ => key,
    })
}

/// A texture copy: lines of bytes with gaps between them, on either side. The step, what it reads and how.
fn copy_step(config: &DisplayTransferConfig) -> (Step, MemoryRange, Link) {
    let copy = config.texture_copy();
    let size = copy.size() & !15;
    let span = |start: PAddr, line: u32, gap: u32| {
        let bytes = if gap == 0 || line == 0 || size == 0 {
            size
        } else {
            let lines = size.wrapping_add(line - 1) / line;
            lines.wrapping_mul(line + gap).wrapping_sub(gap)
        };
        bytes_from(start, bytes, 0)
    };
    let output = config.physical_output_address();
    let (line, gap) = (copy.output_width() * 16, copy.output_gap() * 16);
    let source = span(config.physical_input_address(), copy.input_width() * 16, copy.input_gap() * 16);
    let replaces = gap == 0;
    // Whole lines only: of a last line that is cut short the rest is not written.
    let in_lines = !replaces && line != 0 && size.is_multiple_of(line);
    let lines = if in_lines { LinePattern { origin: output, line, gap } } else { LinePattern::default() };
    let writes = [span(output, line, gap), MemoryRange::default(), MemoryRange::default()];
    (Step { kind: StepKind::Copy, writes, replaces, lines, ..Step::default() }, source, Link::Whole)
}

/// A display transfer: the step, what it reads and how.
fn transfer_step(config: &DisplayTransferConfig) -> (Step, MemoryRange, Link) {
    let (halves_width, halves_height) =
        (config.scaling() != ScalingMode::NO_SCALE, config.scaling() == ScalingMode::SCALE_XY);
    let width = config.output_width() >> u32::from(halves_width);
    let height = config.output_height() >> u32::from(halves_height);
    // It reads rows of pixels, which is an image only as what was drawn with rows of that length. It reads as many rows
    // as it puts out (before they are halved), not as many as the game says the source has: a game takes a screen out of
    // the upper part of a buffer by starting some rows in, and the rows it says the source has then reach beyond the end
    // of the buffer, into what lies behind it. Taken as read, that made work on the buffer behind it needed that was
    // not, and where that had been left out, a wrong guess of what was none (Kid Icarus: Uprising, three times in ten
    // minutes of play, each with all work carried out for longer).
    let in_bytes = pixel_bytes(config.input_format());
    let out_bytes = pixel_bytes(config.output_format());
    let input_width = config.input_width();
    let rows_read = config.output_height();
    let pixels_read = match rows_read.checked_sub(1) {
        Some(whole) => (whole * input_width).wrapping_add(config.output_width().min(input_width)),
        None => 0,
    };
    let source = bytes_from(
        config.physical_input_address(),
        pixels_read.wrapping_mul(in_bytes),
        make_layout(LayoutKind::Colour, input_width, in_bytes * 8),
    );
    let output = config.physical_output_address();
    let destination = bytes_from(output, (width * height).wrapping_mul(out_bytes), 0);
    let mut step = Step {
        kind: StepKind::Transfer,
        writes: [destination, MemoryRange::default(), MemoryRange::default()],
        replaces: true,
        ..Step::default()
    };
    // A row of what it puts out is made from a row of what it reads (from two, where it halves the rows), so what is
    // needed of it is followed by rows. A game that keeps both eyes in one buffer sends both to the screen's memory with
    // one transfer, the image for the eye on display first and the other right behind it: taken as shown whole, it made
    // all of both eyes needed.
    let (row_bytes, in_row_bytes) = (width * out_bytes, input_width * in_bytes);
    if height == 0 || row_bytes == 0 || in_row_bytes == 0 {
        return (step, source, Link::Whole);
    }
    step.rows = (0, height);
    step.buffer_start[0] = output;
    step.row_bytes[0] = row_bytes;
    let per_row = if halves_height { 2.0 } else { 1.0 };
    let (scale, offset) = if config.flip_vertically() { (-per_row, per_row * height as f32) } else { (per_row, 0.0) };
    (step, source, Link::Mapped { scale, offset, row_bytes: in_row_bytes, rows: rows_read, edge: Edge::Stops })
}
