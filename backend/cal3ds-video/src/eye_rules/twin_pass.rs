// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: the second pass of a scene that is drawn twice a part of a pixel apart.
//!
//! Some games smooth edges by drawing their scene twice into the same target, a part of a pixel apart, and blending the
//! two images (the "MT Framework" games do while the 3D effect is off; in Monster Hunter 4 Ultimate it is a quarter of a
//! frame's GPU time). Above the console's resolution the host's pixels are smaller than that shift, and the second image
//! only costs. At the console's it smooths the edges, for the price of the scene once more: left out there too, so that
//! a slow GPU has the scene to draw once at every resolution. So this pattern is watched for: a run of draws to a
//! target, a quad that copies the target elsewhere, a second run to the target, and a quad that blends the copy over it.
//! Where it is seen the draws of the second run are compared with those of the first, place by place. A twin goes by the
//! same registers, the same vertex shader and the same float uniforms but for a slight difference in a few of them (the
//! shifted projection). After some frames in which every draw of the second run was a twin, twins are voted out as they
//! come, and if all of them were, the blending as well: the target then holds the first image, which is what blending two
//! images that are all but the same comes to. A draw that is no twin is drawn, and all after it.
//!
//! With the second pass and the blending left out nobody reads the image the copy between the passes keeps, and the copy
//! is a pass over the whole target for nothing. So it is put off, where it is nothing but a copy
//! ([`DrawFacts::copies_pixels`]): the target holds the first image as long as only twins come, and the copy is carried
//! out after all, giving what it would have given, before the first thing that is not a twin left out: a draw that is
//! drawn (one of the second pass, the blending, any other), a fill, a transfer, the result of a list put back, the end of
//! the frame. If the blending is left out the copy is dropped, and what the game keeps there is older than the game has
//! it. What else reads it is watched at every draw and transfer, with the copy carried out for some frames first, row of
//! tiles by row of tiles: the rows something else reads are copied where the game has it and only the others are put off.
//! (Monster Hunter 4 gives its buffers as 512 rows where they are 400, so that the scene's buffer taken whole as a
//! texture, which is how the game shrinks it for its glow, has the kept image's last 112 rows in it.)
//!
//! Votes `Redundant`, though the picture is not quite the same for it: so its check ([`RuleVerify::apart`]) gives no
//! verdict. Now and then, where the second pass would be left out, it and the blending are drawn after all, and how far
//! the image they give is from the first pass's alone is written to the log.
//!
//! [`RuleVerify::apart`]: crate::work_rules::RuleVerify::apart

use super::{FRAMES_ALIKE, MOST_FRAMES, PixelCopier, Verify, source_of};
use crate::draw_record::{DrawRecord, Reused, UniformDifference, colour_buffer, max, min};
use crate::work_rules::WorkRule;
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_pica::F16;
use cal3ds_pica::draw_facts::used_of_light;
use cal3ds_pica::facts::{DrawFacts, DrawPixelCopy, FillFacts, FrameFacts, TransferFacts, Vote};
use cal3ds_pica::regs::{BlendFactor, RegsInternal, TextureConfig, TextureFormat, TextureType, UseGs};
use std::fmt::Write;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Draws of a pass at the least. (Those of Monster Hunter 4 have 50 to 200.)
const MIN_DRAWS: usize = 4;
/// Draws of a pass that are recorded.
const MAX_DRAWS: usize = 1024;
/// Float uniforms of a twin that may differ.
const MAX_DIFFERING: u32 = 12;
/// How far a float uniform may be off, as a share of the largest value in the registers around it (the rows of its
/// matrix).
const MAX_SHIFT: f32 = 0.02;
/// Draws of the first pass of which the registers are kept, to say why one of the second is no twin.
const KEPT_REGISTERS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// A run of draws to one target is under way.
    First,
    /// The quad that copies the target elsewhere came after it.
    Copied,
    /// The second run to the target is under way.
    Second,
}

/// Where the lights that are on are and where they point, as far as the fragments of a draw go by that. (Nothing else of
/// the draw's is in the camera's space, which is not quite the same.)
#[derive(Clone, Copy, Debug, Default)]
struct Lights {
    count: usize,
    of: [[f32; 6]; 8],
}
impl Lights {
    fn of(regs: &RegsInternal) -> Self {
        let mut lights = Self::default();
        let lighting = &regs.lighting;
        if lighting.disable() {
            return lights;
        }
        lights.count = lighting.max_light_index() as usize + 1;
        for (slot, values) in lights.of[..lights.count].iter_mut().enumerate() {
            let light = &lighting.light()[lighting.light_enable().num(slot as u32) as usize];
            let used = used_of_light(lighting, slot as u32);
            if used.vector {
                let place = [light.x(), light.y(), light.z()].map(|raw| F16::from_raw(raw).get());
                values[..3].copy_from_slice(&place);
            }
            if used.spot {
                let direction = [light.spot_x(), light.spot_y(), light.spot_z()].map(|raw| raw as f32 / 2047.0);
                values[3..].copy_from_slice(&direction);
            }
        }
        lights
    }
    /// How far these are off, told as of uniforms.
    fn shift(&self, now: &Self) -> f32 {
        if self.count != now.count {
            return f32::INFINITY;
        }
        let mut largest = 0.0;
        for (before, now) in self.of.iter().zip(&now.of).take(self.count) {
            // Where it is, and where it points.
            for (before, now) in before.chunks(3).zip(now.chunks(3)) {
                if before.iter().chain(now).any(|value| value.is_nan()) {
                    return f32::INFINITY;
                }
                let scale = before.iter().fold(1e-4, |scale, value| max(scale, value.abs()));
                let apart = before.iter().zip(now).fold(0.0, |apart, (before, now)| max(apart, (now - before).abs()));
                largest = max(largest, apart / scale);
            }
        }
        largest
    }
}

/// A draw of the first pass.
#[derive(Default)]
struct FirstDraw {
    draw: DrawRecord,
    lights: Lights,
}
impl FirstDraw {
    fn set(&mut self, facts: &mut dyn DrawFacts, clears: bool) {
        let state = state_of(facts, clears);
        self.draw.set(facts, state, clears);
        self.lights = if clears { Lights::default() } else { Lights::of(facts.regs()) };
    }
    /// How the uniforms of its twin differ. `None` if the draw is not that.
    fn twin(&self, clears: bool, facts: &mut dyn DrawFacts) -> Option<UniformDifference> {
        if self.draw.clear != clears || self.draw.state_hash != state_of(facts, clears) {
            return None;
        }
        if clears {
            return Some(UniformDifference::default());
        }
        if self.lights.shift(&Lights::of(facts.regs())) > MAX_SHIFT {
            return None;
        }
        let difference = self.draw.compare_uniforms(facts, MAX_DIFFERING, MAX_SHIFT);
        (difference.differing <= MAX_DIFFERING && difference.largest_shift <= MAX_SHIFT).then_some(difference)
    }
}
fn state_of(facts: &mut dyn DrawFacts, clears: bool) -> u64 {
    if clears { facts.state_hash(true) } else { facts.state_hash_but_light_vectors() }
}
/// Whether the draw overwrites all of its viewport (a clear done with a quad). Asked only where a draw is recorded or
/// compared: it may shade the vertices.
fn clears(facts: &mut dyn DrawFacts) -> bool {
    facts.may_overwrite_colour() && facts.covers_viewport()
}

/// What the registers of a draw say of its part in the pattern.
struct Seen {
    colour: PAddr,
    /// The texture of a quad that samples one: what copies an image, or blends one over another. Null for others.
    sampled: PAddr,
    /// Nothing of what the target held is left.
    replaces: bool,
}
impl Seen {
    fn of(regs: &RegsInternal) -> Self {
        let (texturing, merger) = (&regs.texturing, regs.framebuffer.output_merger());
        let quad = regs.pipeline.num_vertices() == 4 && regs.pipeline.use_gs() == UseGs::NO;
        let blending = merger.alpha_blending();
        Self {
            colour: regs.framebuffer.framebuffer().color_buffer_physical_address(),
            sampled: if quad && texturing.main_config().texture0_enable() {
                texturing.texture0().physical_address()
            } else {
                PAddr(0)
            },
            replaces: !merger.alphablend_enable()
                || (blending.factor_source_rgb() == BlendFactor::ONE
                    && blending.factor_dest_rgb() == BlendFactor::ZERO),
        }
    }
    fn samples(&self, image: PAddr) -> bool {
        self.sampled == image && !self.sampled.is_null()
    }
}

/// From the first byte to the last that a copy writes, and reads.
fn span(copy: &DrawPixelCopy) -> u32 {
    if copy.rows == 0 { 0 } else { (copy.rows - 1) * copy.stride_bytes + copy.row_bytes }
}

/// The copy between the passes as the game last had it, and what became of its rows of tiles, a bit each.
#[derive(Default)]
struct Kept {
    copy: DrawPixelCopy,
    /// In how many frames in a row it was that.
    frames: u32,
    /// Something other than the blending read them.
    read: u64,
    /// Put off for now, while they can still be copied (`pending`).
    held: u64,
    /// They hold an older image than the game has there: their copy was dropped.
    stale: u64,
    pending: bool,
}
impl Kept {
    /// The rows of the kept image that the stretch of memory has bytes of.
    fn rows_of(&self, memory: &Range<PAddr>) -> u64 {
        let DrawPixelCopy { dest, row_bytes, stride_bytes, rows, .. } = self.copy;
        if rows == 0 || memory.start >= dest.offset(span(&self.copy)) || memory.end <= dest {
            return 0;
        }
        let first = memory.start.0.saturating_sub(dest.0) / stride_bytes;
        let last = ((memory.end.0 - 1 - dest.0) / stride_bytes).min(rows - 1);
        (first..=last)
            .filter(|row| {
                // (What lies between two rows is not of the image)
                let start = dest.offset(row * stride_bytes);
                memory.start < start.offset(row_bytes) && memory.end > start
            })
            .fold(0, |bits, row| bits | 1 << row)
    }
    /// Those of them not yet known to be read by more than the blending.
    fn new_rows_of(&self, memory: &Range<PAddr>) -> u64 {
        self.rows_of(memory) & !self.read
    }
}

pub struct TwinPass {
    phase: Phase,
    /// The colour buffer of the run of draws under way, and how many it has.
    run_target: PAddr,
    run_draws: usize,
    /// Of the two passes; where the first image is kept; the draws of the first pass.
    target: PAddr,
    keep: PAddr,
    first_draws: usize,
    /// The place in the second pass.
    at: usize,
    /// The target the bare pattern was seen at: runs to it are recorded.
    watched_target: PAddr,
    /// The first pass of this frame was recorded; every draw of the second so far was a twin; twins are left out as they
    /// come; how many were.
    compared: bool,
    twins: bool,
    leaving_out: bool,
    left_out_now: usize,
    /// Frames in a row in which the whole second pass was twins.
    frames_alike: u32,
    first: Reused<FirstDraw>,
    /// The registers of the first few of them, of all with `ExplainScenePasses`.
    first_registers: Vec<RegsInternal>,

    /// Carries out at once what a draw that copies pixels would have done.
    copier: Option<PixelCopier>,
    verify: Verify,
    /// This frame's second pass and blending are drawn to be measured.
    verifying: bool,
    /// The blending has been voted on, so that the two images are there to be measured at the next thing the rule is told
    /// of.
    apart_pending: bool,
    kept: Kept,
    /// The draw just looked at was the blending.
    blending: bool,

    // For the log: the most float uniforms that differed and by how much, what was said, and how often.
    most_differing: u32,
    largest_shift: f32,
    explained: u32,
    last_explained: Option<Instant>,
    put_off_said: bool,
    read_said: u32,
    carried_out_late: u32,
}

impl TwinPass {
    const NAME: &str = "scene drawn twice";

    pub fn new(copier: Option<PixelCopier>, verify: Verify) -> Self {
        Self {
            phase: Phase::Idle,
            run_target: PAddr(0),
            run_draws: 0,
            target: PAddr(0),
            keep: PAddr(0),
            first_draws: 0,
            at: 0,
            watched_target: PAddr(0),
            compared: false,
            twins: false,
            leaving_out: false,
            left_out_now: 0,
            frames_alike: 0,
            first: Reused::default(),
            first_registers: Vec::new(),
            copier,
            verify,
            verifying: false,
            apart_pending: false,
            kept: Kept::default(),
            blending: false,
            most_differing: 0,
            largest_shift: 0.0,
            explained: 0,
            last_explained: None,
            put_off_said: false,
            read_said: 0,
            carried_out_late: 0,
        }
    }

    /// The blending of a frame that was drawn to be measured has been drawn: measured now.
    fn measure_apart(&mut self) {
        if std::mem::take(&mut self.apart_pending)
            && let Some(verify) = &mut self.verify
        {
            verify.apart(Self::NAME, &self.kept.copy);
        }
    }

    fn copy_rows(&mut self, mut rows: u64) {
        let (Some(copier), copy) = (&mut self.copier, self.kept.copy) else { return };
        // Each stretch of rows that lie next to each other is one copy.
        while rows != 0 {
            let first = rows.trailing_zeros();
            let count = (rows >> first).trailing_ones();
            let skipped = first * copy.stride_bytes;
            copier(&DrawPixelCopy {
                source: copy.source.offset(skipped),
                dest: copy.dest.offset(skipped),
                rows: count,
                ..copy
            });
            rows &= !(u64::MAX >> (64 - count) << first);
        }
    }
    /// The copy that was put off is carried out now, if there is one.
    fn carry_out_copy(&mut self, why: &str) {
        if !std::mem::take(&mut self.kept.pending) {
            return;
        }
        let rows = std::mem::take(&mut self.kept.held);
        self.copy_rows(rows);
        self.kept.stale &= !rows;
        if self.carried_out_late < 32 {
            log::info!(
                target: "HW.GPU",
                "The scene drawn twice at {:08X}: the copy that keeps its first image at {:08X} was put off and is \
                 carried out now, {why}",
                self.target.0, self.kept.copy.dest.0
            );
        }
        self.carried_out_late = self.carried_out_late.saturating_add(1);
    }

    /// Something read the stretch of memory, which is not the blending: the rows of the kept image it has bytes of are
    /// copied where the game has it from then on.
    fn note_read(&mut self, memory: &Range<PAddr>, by: impl FnOnce() -> String) {
        let rows = self.kept.rows_of(memory);
        if rows & !self.kept.read == 0 {
            return;
        }
        let (target, dest) = (self.target.0, self.kept.copy.dest.0);
        let (from, to) = (memory.start.0, memory.end.0);
        if rows & self.kept.stale != 0 {
            // What was read is the image of an earlier frame. Not to be seen where the copy was carried out for some
            // frames before, with nothing reading those rows.
            log::warn!(
                target: "HW.GPU",
                "What the scene drawn twice at {target:08X} keeps at {dest:08X} was read ({from:08X} to {to:08X}) after \
                 the copy there was left out: an older image was read"
            );
        }
        self.kept.read |= rows;
        if self.read_said < 8 {
            self.read_said += 1;
            log::info!(
                target: "HW.GPU",
                "The scene drawn twice at {target:08X}: {} of the {} rows of tiles its first image is kept in at \
                 {dest:08X} are read by more than the blending and are copied where the game has it ({from:08X} to \
                 {to:08X} read by {})",
                self.kept.read.count_ones(), self.kept.copy.rows, by()
            );
        }
        self.put_off_said = false;
    }
    fn watch_textures(&mut self, facts: &mut dyn DrawFacts) {
        for unit in 0..3 {
            let texture = facts.regs().texturing.textures()[unit];
            if !texture.enabled {
                continue;
            }
            let (config, format) = (*texture.config, texture.format);
            let base = config.physical_address();
            let whole = base..base.offset(config.width() * config.height() * nibbles_of(format) / 2);
            if self.kept.new_rows_of(&whole) == 0 {
                continue;
            }
            // Its memory reaches into where the image is kept, which need not mean that it is read: a game gives its
            // buffers as larger than they are, and then the scene's own, taken as a texture, ends where the kept image
            // begins. So the rows the draw reads are worked out where that can be done.
            let rows = texture_rows(facts, unit, &config, format);
            let read = rows.and_then(|rows| memory_of_rows(rows, &config, format)).unwrap_or(whole);
            if self.kept.new_rows_of(&read) == 0 {
                continue;
            }
            let regs = facts.regs();
            self.note_read(&read, || {
                let rows = rows.map_or("not known".into(), |(low, high)| format!("{low:.2} to {high:.2}"));
                format!(
                    "texture {unit} ({:08X}, {}x{}, format {}, type {}) of a draw of {} vertices to {:08X}, its rows \
                     {rows}",
                    base.0,
                    config.width(),
                    config.height(),
                    format.0,
                    config.texture_type().0,
                    regs.pipeline.num_vertices(),
                    regs.framebuffer.framebuffer().color_buffer_physical_address().0
                )
            });
        }
    }

    /// The quad between the passes: whether it is put off.
    fn puts_off_copy(&mut self, facts: &mut dyn DrawFacts) -> bool {
        // (Not reached as frames go: a copy is carried out or dropped before the next one)
        self.carry_out_copy("another copy comes");
        let Some(copy) = facts.copies_pixels().filter(|copy| copy.rows <= 64) else {
            self.kept = Kept::default();
            return false;
        };
        if copy != self.kept.copy {
            self.kept = Kept { copy, ..Kept::default() };
        }
        self.kept.frames = (self.kept.frames + 1).min(MOST_FRAMES);
        // Only once the second pass is left out, and only the rows that nothing but the blending has read in the frames
        // it took to find that out.
        let all = u64::MAX.checked_shr(64 - copy.rows).unwrap_or(0);
        let held = all & !self.kept.read;
        let puts_off = self.compared
            && self.frames_alike >= FRAMES_ALIKE
            && self.kept.frames > FRAMES_ALIKE
            && held != 0
            && !self.verifying
            && self.copier.is_some()
            && !Experiment::KeepSecondScenePass.on()
            && !Experiment::KeepSceneCopy.on();
        if !puts_off {
            return false;
        }
        if !std::mem::replace(&mut self.put_off_said, true) {
            log::info!(
                target: "HW.GPU",
                "The scene drawn twice at {:08X}: the copy that keeps its first image at {:08X} is put off from here on \
                 for {} of its {} rows of tiles ({} bytes each), which nothing but the blending reads",
                self.target.0, copy.dest.0, held.count_ones(), copy.rows, copy.row_bytes
            );
        }
        // What is read elsewhere is copied where the game has it.
        self.copy_rows(self.kept.read & all);
        self.kept.stale &= !self.kept.read;
        self.kept.held = held;
        self.kept.pending = true;
        true
    }

    /// A fill or a transfer is carried out: what runs of draws were under way are over.
    fn end_runs(&mut self) {
        if matches!(self.phase, Phase::Copied | Phase::Second) {
            // Not the pattern: nothing but draws lies between the copy and the blending.
            self.forget_alike("a fill or a transfer came within its second pass");
        }
        self.phase = Phase::Idle;
        self.verifying = false;
        self.run_target = PAddr(0);
        self.run_draws = 0;
    }
    fn forget_alike(&mut self, why: &str) {
        if self.frames_alike >= FRAMES_ALIKE {
            log::info!(
                target: "HW.GPU",
                "The scene drawn twice at {:08X} is no longer: {why} ({} draws of it were left out)",
                self.target.0, self.left_out_now
            );
        }
        self.frames_alike = 0;
    }

    fn leaves_out(&mut self, facts: &mut dyn DrawFacts) -> bool {
        let seen = Seen::of(facts.regs());
        if self.phase == Phase::Copied {
            if seen.colour == self.target {
                self.phase = Phase::Second;
                self.at = 0;
                self.left_out_now = 0;
                self.twins = self.compared;
                self.leaving_out = self.compared
                    && self.frames_alike >= FRAMES_ALIKE
                    && !self.verifying
                    && !Experiment::KeepSecondScenePass.on();
            } else {
                self.phase = Phase::Idle;
            }
        }
        if self.phase == Phase::Second {
            if seen.colour == self.target {
                return if seen.samples(self.keep) && !seen.replaces {
                    self.blend()
                } else {
                    self.follow_second(facts)
                };
            }
            self.forget_alike("its second pass ended without the blending");
            self.phase = Phase::Idle;
            self.run_target = PAddr(0);
        }

        if seen.colour != self.run_target {
            if self.phase == Phase::First
                && seen.samples(self.run_target)
                && seen.replaces
                && self.run_draws >= MIN_DRAWS
            {
                return self.keep_first_image(facts, seen.colour);
            }
            self.phase = Phase::First;
            self.run_target = seen.colour;
            self.run_draws = 0;
            self.first.clear();
            self.first_registers.clear();
        }
        if self.phase == Phase::First {
            if seen.colour == self.watched_target && self.first.len() == self.run_draws && self.run_draws < MAX_DRAWS {
                let clears = clears(facts);
                self.first.push().set(facts, clears);
                if self.first_registers.len() < KEPT_REGISTERS || Experiment::ExplainScenePasses.on() {
                    self.first_registers.push(*facts.regs());
                }
            }
            self.run_draws += 1;
        }
        false
    }
    /// The quad that copies what the first run drew to `keep`: whether it is put off.
    fn keep_first_image(&mut self, facts: &mut dyn DrawFacts, keep: PAddr) -> bool {
        self.target = self.run_target;
        self.keep = keep;
        self.first_draws = self.run_draws;
        self.compared = self.first.len() == self.run_draws;
        // Now and then, where the second pass would be left out: it and the blending are drawn after all, the copy
        // between the passes is not put off, and the two images are measured against each other.
        let watched = self.watched_target == self.target;
        self.verifying = watched
            && self.compared
            && self.frames_alike >= FRAMES_ALIKE
            && self.verify.as_mut().is_some_and(|verify| verify.due());
        let put_off = watched && self.puts_off_copy(facts);
        if self.verifying {
            let (source, bytes) = (self.kept.copy.source, span(&self.kept.copy));
            self.verifying =
                bytes != 0 && self.verify.as_mut().is_some_and(|verify| verify.keep(source, source.offset(bytes)));
        }
        if !put_off {
            // The draw makes all of it anew.
            self.kept.stale = 0;
        }
        self.phase = Phase::Copied;
        self.run_target = keep;
        self.run_draws = 1;
        put_off
    }
    /// A draw of the second pass.
    fn follow_second(&mut self, facts: &mut dyn DrawFacts) -> bool {
        if self.twins {
            let clears = clears(facts);
            match self.first.get(self.at).and_then(|first| first.twin(clears, facts)) {
                Some(difference) => {
                    self.largest_shift = max(self.largest_shift, difference.largest_shift);
                    self.most_differing = self.most_differing.max(difference.differing);
                }
                None => {
                    // (Why a pass that was left out is not any more is always said)
                    if self.frames_alike >= FRAMES_ALIKE || Experiment::ExplainScenePasses.on() {
                        self.explain_no_twin(clears, facts);
                    }
                    self.twins = false;
                }
            }
        }
        self.at += 1;
        let leaves_out = self.twins && self.leaving_out;
        self.left_out_now += usize::from(leaves_out);
        leaves_out
    }
    /// The quad that blends the first image over the second.
    fn blend(&mut self) -> bool {
        let whole = self.at == self.first_draws;
        if self.at.abs_diff(self.first_draws) <= self.first_draws / 8 {
            // The bare pattern: worth comparing draw by draw from the next frame on.
            if self.watched_target != self.target {
                log::info!(
                    target: "HW.GPU",
                    "A scene that may be drawn twice: runs of {} and {} draws to {:08X} with a copy to {:08X} between them \
                     and a blend of it after",
                    self.first_draws, self.at, self.target.0, self.keep.0
                );
            }
            self.watched_target = self.target;
        }
        if self.compared {
            self.count_frame(self.twins && whole);
        }
        self.blending = true;
        if std::mem::take(&mut self.verifying) {
            // Both passes were drawn and the blending is about to be: measured at the next thing the rule is told of,
            // where every draw of the second pass was a twin (the frame is one the rule would have left the pass out of)
            // and the copy between the passes is nothing but a copy.
            self.apart_pending = self.twins && whole && self.kept.copy.rows != 0;
        }
        let leaves_out = self.leaving_out && whole && self.left_out_now == self.at;
        if leaves_out && std::mem::take(&mut self.kept.pending) {
            // Nobody reads what the copy would have kept.
            self.kept.stale |= std::mem::take(&mut self.kept.held);
        }
        self.phase = Phase::Idle;
        self.run_target = self.target;
        self.run_draws = 1;
        leaves_out
    }
    fn count_frame(&mut self, alike: bool) {
        if alike {
            self.frames_alike = (self.frames_alike + 1).min(MOST_FRAMES);
            if self.frames_alike == FRAMES_ALIKE {
                log::info!(
                    target: "HW.GPU",
                    "The game draws its scene twice at {:08X} and blends the two images (kept at {:08X}): {} draws each, \
                     every one of the second pass like the one at its place in the first but for {} float uniforms at the \
                     most, off by {:.4} of what is around them at the most. The second pass is left out from here on.",
                    self.target.0, self.keep.0, self.first_draws, self.most_differing, self.largest_shift
                );
            }
        } else {
            if self.frames_alike >= FRAMES_ALIKE {
                log::info!(
                    target: "HW.GPU",
                    "The scene drawn twice at {:08X}: the second pass was not like the first this time ({} draws against \
                     {}, {} left out)",
                    self.target.0, self.at, self.first_draws, self.left_out_now
                );
            }
            self.frames_alike = 0;
        }
    }

    fn explain_no_twin(&mut self, clears: bool, facts: &mut dyn DrawFacts) {
        // One of them a second is enough.
        let now = Instant::now();
        let lately = self.last_explained.is_some_and(|last| now - last < Duration::from_secs(1));
        if self.explained >= 300 || lately {
            return;
        }
        self.explained += 1;
        self.last_explained = Some(now);
        let why = match self.first.get(self.at) {
            None => format!("the first pass has only {} draws on record", self.first.len()),
            Some(first) => why_no_twin(first, self.first_registers.get(self.at), clears, facts),
        };
        log::info!(
            target: "HW.GPU",
            "Second pass at {:08X}: draw {} of {} ({} vertices) is no twin: {why}",
            self.target.0, self.at, self.first_draws, facts.regs().pipeline.num_vertices()
        );
    }
}

/// Half bytes a pixel of a texture takes.
fn nibbles_of(format: TextureFormat) -> u32 {
    match format {
        TextureFormat::ETC1 => 1,
        TextureFormat::ETC1A4 => 2,
        known if known.0 <= TextureFormat::A4.0 => known.nibbles_per_pixel(),
        _ => 8,
    }
}

/// The rows of a texture that a draw reads, as texels from the bottom: known of a draw of two triangles at the most whose
/// coordinates go in a straight line with its rows.
fn texture_rows(
    facts: &mut dyn DrawFacts,
    unit: usize,
    config: &TextureConfig,
    format: TextureFormat,
) -> Option<(f32, f32)> {
    let in_tiles = format != TextureFormat::ETC1
        && format != TextureFormat::ETC1A4
        && (unit != 0 || config.texture_type() == TextureType::TEXTURE_2D)
        && config.height().is_multiple_of(8);
    if !in_tiles || facts.regs().pipeline.num_vertices() > 6 {
        return None;
    }
    let shares_set_1 = unit == 2 && facts.regs().texturing.main_config().texture2_use_coord1();
    let (scale, offset) = facts.texture_rows()?.units[if shares_set_1 { 1 } else { unit }]?;
    let viewport = facts.regs().rasterizer.viewport_rect();
    let tall = config.height() as f32;
    let [one, other] = [viewport.bottom, viewport.top].map(|row| scale * row as f32 + offset);
    // Pixels take their texels from their middles, half a row of the target in from its edges, and filtering reaches half
    // a texel around that: beyond the rows the edges come to only where a texel is spread over more than a row of the
    // target.
    let texels_a_row = scale.abs() * tall;
    let beyond = max(0.0, 0.5 * (1.0 - texels_a_row)) + 1.0 / 64.0;
    Some((min(one, other) * tall - beyond, max(one, other) * tall + beyond))
}
/// Where those rows lie. (Rows of tiles of 8x8 pixels, the topmost first.) `None` if they reach out of the texture.
fn memory_of_rows((low, high): (f32, f32), config: &TextureConfig, format: TextureFormat) -> Option<Range<PAddr>> {
    let height = config.height();
    let tall = height as f32;
    if !(low >= -1.0 && high <= tall + 1.0) {
        return None;
    }
    // (Whole texels: a sixteenth of one is how far the arithmetic may be out)
    let first = (low + 1.0 / 16.0).floor().clamp(0.0, tall) as u32;
    let last = (high - 1.0 / 16.0).ceil().clamp(0.0, tall) as u32;
    let tile_row_bytes = config.width() * 8 * nibbles_of(format) / 2;
    let base = config.physical_address();
    Some(base.offset((height - last) / 8 * tile_row_bytes)..base.offset((height - first).div_ceil(8) * tile_row_bytes))
}

/// For the log.
fn why_no_twin(first: &FirstDraw, before: Option<&RegsInternal>, clears: bool, facts: &mut dyn DrawFacts) -> String {
    let record = &first.draw;
    if record.clear != clears {
        let [now, then] = [(clears, "overwrites", "does not overwrite"), (record.clear, "does", "does not")]
            .map(|(clears, yes, no)| if clears { yes } else { no });
        return format!("it {now} all of its viewport, its counterpart {then}");
    }
    if record.state_hash != state_of(facts, clears) {
        let mut changes = String::new();
        let mut listed = 0;
        if let Some(before) = before {
            let now = facts.regs().words();
            facts.for_state_registers(clears, &mut |from, to| {
                for id in from..to {
                    let (was, is) = (before.words()[id as usize], now[id as usize]);
                    if was != is && listed < 24 {
                        let _ = write!(changes, " {id:03X}: {was:08X}->{is:08X}");
                        listed += 1;
                    }
                }
            });
        }
        if listed == 0 {
            changes = " none of those that are compared now, so the vertex shader's program, the fog table or which \
                       registers are in use"
                .into();
        }
        return format!("registers differ:{changes}");
    }
    let now = Lights::of(facts.regs());
    let shift = first.lights.shift(&now);
    if shift > MAX_SHIFT {
        return describe_lights(&first.lights, &now, shift, facts.regs());
    }
    let difference = record.compare_uniforms(facts, 96, f32::INFINITY);
    let read: u32 = facts.uniforms_read().iter().map(|bits| bits.count_ones()).sum();
    let mut text = format!(
        "of the {read} float uniforms its shader reads {} differ, by {:.4} of what is around them at the most:",
        difference.differing, difference.largest_shift
    );
    for (id, was, is) in record.changed_uniforms(facts).take(6) {
        let _ = write!(text, " c{id} ({was:.4?} -> {is:.4?})");
    }
    text
}
fn describe_lights(before: &Lights, now: &Lights, shift: f32, regs: &RegsInternal) -> String {
    let (lighting, words) = (&regs.lighting, regs.words());
    let mut text = format!(
        "its lights are off by {shift:.4} (configuration {:08X} {:08X}, inputs {:08X}, {} lights, {} before)",
        words[0x1C3], words[0x1C4], words[0x1D1], now.count, before.count
    );
    for slot in 0..before.count.min(now.count) {
        let light = lighting.light_enable().num(slot as u32);
        let place =
            if lighting.light()[light as usize].config().directional() { "directional" } else { "with a place" };
        let spot = if lighting.is_spot_atten_disabled(light) { "" } else { ", a spot" };
        let colours = &words[0x140 + light as usize * 0x10..][..4];
        let (was, is) = (before.of[slot], now.of[slot]);
        let _ = write!(
            text,
            "; light {light} {place}{spot} colours {colours:08X?}: {:.4?} spot {:.4?} -> {:.4?} spot {:.4?}",
            &was[..3],
            &was[3..],
            &is[..3],
            &is[3..]
        );
    }
    text
}

impl WorkRule for TwinPass {
    fn name(&self) -> &'static str {
        Self::NAME
    }
    fn why(&self) -> &'static str {
        "the twin of a draw of the scene's first pass"
    }
    fn on_draw(&mut self, facts: &mut dyn DrawFacts) -> Vote {
        self.measure_apart();
        if facts.is_immediate() {
            self.carry_out_copy("a triangle given vertex by vertex is drawn");
            return Vote::Carry;
        }
        self.blending = false;
        let leaves_out = self.leaves_out(facts);
        if !leaves_out {
            self.carry_out_copy(if self.blending {
                "the blending is drawn"
            } else {
                "a draw that is no twin is drawn"
            });
        }
        if self.kept.copy.rows != 0 && !self.blending {
            self.watch_textures(facts);
            // A draw into where the image is kept, other than the copy itself, draws over what is there and may blend
            // with it: those rows are copied at their place from then on.
            let is_the_copy = self.phase == Phase::Copied && self.run_draws == 1;
            if !is_the_copy && !leaves_out {
                self.note_read(&colour_buffer(facts.regs()), || "a draw into it".into());
            }
        }
        if leaves_out { Vote::Redundant } else { Vote::Carry }
    }
    fn on_fill(&mut self, _: &FillFacts<'_>) -> Vote {
        self.measure_apart();
        self.carry_out_copy("a fill came");
        self.end_runs();
        Vote::Carry
    }
    fn on_transfer(&mut self, facts: &TransferFacts<'_>) -> Vote {
        self.measure_apart();
        self.carry_out_copy("a transfer came");
        self.note_read(&source_of(facts), || "a transfer".into());
        self.end_runs();
        Vote::Carry
    }
    fn on_other_work(&mut self) {
        self.measure_apart();
        self.carry_out_copy("the result of a command list is put back");
    }
    fn on_frame_end(&mut self, _: &FrameFacts<'_>) {
        self.measure_apart();
        self.carry_out_copy("the frame ended");
    }
    fn on_game_access(&mut self, from: PAddr, to: PAddr, write: bool) {
        self.measure_apart();
        let copy = self.kept.copy;
        if copy.rows == 0 {
            return;
        }
        // What the copy is still to be made from must not be written before it is made.
        if write && from < copy.source.offset(span(&copy)) && to > copy.source {
            self.carry_out_copy("the game writes what it is made from");
        }
        let memory = from..to;
        // And the game finds, where the image is kept, what the GPU would have left there: the rows are copied now if
        // they still can be, and at their place in the frame from here on.
        if self.kept.rows_of(&memory) & self.kept.held != 0 {
            self.carry_out_copy(if write {
                "the game writes where it is kept"
            } else {
                "the game reads where it is kept"
            });
        }
        self.note_read(&memory, || if write { "the game, writing" } else { "the game, reading" }.into());
    }
    fn on_settle(&mut self) {
        self.measure_apart();
        self.carry_out_copy("what the GPU drew is written out");
        // Surfaces are made anew after this: the copy is looked at afresh.
        self.kept = Kept::default();
    }
}
