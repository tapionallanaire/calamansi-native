// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: the right eye's run of draws where it repeats the left eye's.
//!
//! A game in stereoscopic mode draws the top screen twice into one target, each time from a clear, and has each image
//! taken out of it by a display transfer. With the depth of the 3D effect at nothing the two are the same image: the
//! second run of draws repeats the first, register for register and uniform for uniform. What a run of draws makes of a
//! target it has just cleared depends on nothing that was there before, so the second run leaves the target as it finds
//! it, and need not be made. (The Legend of Zelda: A Link Between Worlds: 43 of the 138 draws of a frame, more than a
//! fifth of its GPU time. Its bottom screen is then drawn into the same buffer, blended over what is there, which is why
//! following the results to the screen cannot tell that this image is never seen: see `FrameLiveness`.)
//!
//! So this is watched for, within one frame: a draw that clears colour, depth and stencil in all of the viewport, a run
//! of draws to that target and viewport, a transfer that takes the image to a buffer the top screen showed the left eye,
//! and then the same again, ending in a transfer to a buffer it showed the right eye. After some frames in which every
//! draw of the second run was the one at its place in the first, such draws are voted out as they come. A draw that is
//! not is drawn, and all after it. What is not compared is what the game's memory holds at the addresses the draws name:
//! their vertices and textures are taken not to change between the two runs of one frame.
//!
//! The clear may be a backdrop: a mesh drawn with the depth test at always that covers the viewport and resets colour,
//! depth and stencil (Mario Kart 7 begins each eye with its sky, 192 vertices, and has one buffer for both eyes and the
//! bottom screen: 180 of its 450 draws a frame are the right eye's). Whether a mesh covers the viewport takes shading
//! its vertices, so it is asked of the first run's backdrop only, in one frame of sixteen until a frame has shown the two
//! runs to be alike and in every frame from then on; the second run's backdrop is known by having the registers of the
//! first.
//!
//! A game need not begin an eye with a clear at all. Captain Toad: Treasure Tracker begins each with a backdrop of two
//! meshes that cover the viewport between them, New Super Mario Bros. 2 in its levels with a clear of the depth alone,
//! and both go on to draw over all of the picture. So a run is also followed from the first draw to a target after an
//! image was taken out of it, once the game has been seen to do this within a frame: draw to a target, have its image
//! taken to a buffer of the left eye, draw to it again through the same viewport, have it taken to a buffer of the right
//! eye. Such a second run is compared like any other. Why it leaves the target as it finds it, with nothing cleared: it
//! is one buffer for both eyes, and what one eye left in it is nothing the other could use (with the 3D effect on it is
//! the other eye's picture), so a game draws all of an eye's image anew, and what the same draws make of that is the
//! same image. Captain Toad shows the second image on the bottom screen as well: a copy takes it to a texture right after
//! its last draw, before the transfer to the right eye's buffer. A copy that reads the target after the second run's last
//! draw finds the first run's image there, which is the same; one that came before a draw of the run would not, so a
//! second run with such a copy is not taken for a repetition. (Captain Toad: 305 of its 693 draws a frame are the second
//! eye's; New Super Mario Bros. 2: 30 of 91.)
//!
//! Runs that begin with a fill and not with a clear that is drawn, and that draw to several targets, are those of
//! `repeated_run`.
//!
//! Follows nothing while work for a second eye may not be left out ([`FrameFacts::second_eye_rules`]).

use super::{FRAMES_ALIKE, HELD_AFTER_CHECK, MOST_FRAMES, Verify, dest_of, most_lines, source_of};
use crate::draw_record::{
    DrawRecord, Reused, ShownBuffers, UniformDifference, colour_buffer, differing_registers, keep_state_registers,
    overlap,
};
use crate::work_rules::WorkRule;
use cal3ds_api::PAddr;
use cal3ds_common::logging::Experiment;
use cal3ds_pica::facts::{DrawFacts, FillFacts, FrameFacts, TransferFacts, Vote};
use cal3ds_pica::frame_state;
use cal3ds_pica::regs::RegsInternal;
use std::ops::Range;

/// Draws of a run that are recorded.
const MAX_DRAWS: usize = 1024;
/// Texture addresses of a run that are looked after.
const MAX_SAMPLED: usize = 256;
/// Frames between two looks for a backdrop, while no frame has shown the runs to be alike.
const MESH_ASKED_EVERY: u32 = 16;
/// Frames for which a backdrop that covered the viewport is taken to cover it.
const MESH_TRUSTED_FOR: u32 = 8;
/// Frames for which runs with no clear are followed after a frame showed the game to draw a target twice, once for each
/// eye.
const TWICE_FOLLOWED_FOR: u32 = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// A run of draws to a target is under way and on record.
    First,
    /// A transfer that reads the target came after it.
    Closed,
    /// A second run to the target, begun like the first, is under way.
    Second,
}

/// A colour buffer, and the viewport it is drawn to through: its size both ways and its corner.
#[derive(Clone, Debug)]
struct Target {
    memory: Range<PAddr>,
    viewport: [u32; 3],
}
impl Default for Target {
    fn default() -> Self {
        Self { memory: PAddr(0)..PAddr(0), viewport: [0; 3] }
    }
}
impl Target {
    fn of(regs: &RegsInternal) -> Self {
        Self { memory: colour_buffer(regs), viewport: [0x41, 0x43, 0x68].map(|id| regs.words()[id]) }
    }
    fn start(&self) -> PAddr {
        self.memory.start
    }
    fn is(&self, other: &Self) -> bool {
        (self.start(), self.viewport) == (other.start(), other.viewport)
    }
}

/// How a draw clears its target.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Clear {
    No,
    /// With a few vertices.
    Exact,
    /// With a backdrop.
    Mesh,
}

/// The first run of draws, for the left eye.
#[derive(Default)]
struct Run {
    target: Target,
    draws: Reused<DrawRecord>,
    /// With `ExplainScenePasses`: the registers each of them went by.
    registers: Vec<Vec<u32>>,
    /// Begun with a backdrop.
    is_mesh: bool,
    /// Begun with no clear at all: with the first draw to the target after an image was taken out of it.
    unclear: bool,
    /// Begun with a clear of a few vertices that is not lit: the hash over the registers a clear goes by, for a second
    /// run whose clear has other registers of the vertex shader and puts out the same.
    clear_state: Option<u64>,
    sampled: Vec<PAddr>,
    too_many_sampled: bool,
    /// Where its image was transferred to.
    went_to: PAddr,
}
impl Run {
    fn begin(&mut self, target: Target, clear: Clear, facts: &mut dyn DrawFacts) {
        self.target = target;
        self.draws.clear();
        self.registers.clear();
        self.is_mesh = clear == Clear::Mesh;
        self.unclear = clear == Clear::No;
        let plain = clear == Clear::Exact && facts.regs().lighting.disable();
        self.clear_state = plain.then(|| facts.state_hash(true));
        self.sampled.clear();
        self.too_many_sampled = false;
        self.record(facts);
        // What the clear puts out is kept: see where the second run is compared.
        self.draws[0].output_hash = facts.output_hash();
    }
    fn record(&mut self, facts: &mut dyn DrawFacts) {
        let state = facts.state_hash(false);
        self.draws.push().set(facts, state, false);
        if Experiment::ExplainScenePasses.on() {
            let mut kept = Vec::new();
            keep_state_registers(facts, &mut kept);
            self.registers.push(kept);
        }
        for texture in facts.regs().texturing.textures() {
            let address = texture.config.physical_address();
            if !texture.enabled || self.sampled.contains(&address) {
                continue;
            }
            if self.sampled.len() < MAX_SAMPLED {
                self.sampled.push(address);
            } else {
                self.too_many_sampled = true;
            }
        }
    }

    /// What keeps the draw from being the one at this place, if anything does.
    fn difference(&self, at: usize, facts: &mut dyn DrawFacts, clear: Clear) -> Option<Difference> {
        let Some(first) = self.draws.get(at) else {
            return Some(Difference::NoMore);
        };
        if first.state_hash == facts.state_hash(false) {
            return first.visible_difference(facts).map(Difference::Uniforms);
        }
        // The clear a run begins with, a few vertices that are not lit: what its vertex shader puts out and what its
        // fragments go by say all there is to it, whatever else the shader's registers hold. (The Legend of Zelda: A
        // Link Between Worlds, indoors: an int uniform of the shader, by which the clear's program counts no loop, holds
        // 2 before the first run, left by the bottom screen's last draw, and 1 before the second, left by the scene's.)
        let same_clear = at == 0
            && clear == Clear::Exact
            && first.output_hash.is_some()
            && facts.regs().lighting.disable()
            && self.clear_state == Some(facts.state_hash(true))
            && first.output_hash == facts.output_hash();
        (!same_clear).then_some(Difference::State)
    }
    fn describe(&self, at: usize, facts: &dyn DrawFacts, difference: &Difference) -> String {
        match difference {
            Difference::NoMore => "the first run had no more draws".into(),
            Difference::Uniforms(uniforms) if self.draws[at].output_hash.is_some() => {
                format!("{uniforms}, and it does not put out the same either")
            }
            Difference::Uniforms(uniforms) => uniforms.to_string(),
            Difference::State => match self.registers.get(at) {
                Some(registers) => differing_registers(facts, registers),
                None => "registers or the vertex shader differ".into(),
            },
        }
    }
}
enum Difference {
    NoMore,
    State,
    Uniforms(UniformDifference),
}

pub struct RepeatedEye {
    /// [`FrameFacts::second_eye_rules`] as the last frame's end had it.
    allowed: bool,
    verify: Verify,
    /// This frame's second run is drawn to be checked, and its first run's image is kept.
    verifying: bool,
    /// The frame until which nothing is left out after a check failed.
    held_until: u32,
    phase: Phase,
    first: Run,

    /// The target the game was seen to draw twice within a frame, once for each eye, and the frame until which runs to it
    /// are followed without a clear.
    twice: Target,
    twice_until: u32,
    /// An image was taken out of that target since the last draw to it.
    taken_out: bool,
    /// Watching for such a game: the target of the draw before a transfer to a buffer of the left eye, and whether it was
    /// drawn to again after it.
    watched: Option<Target>,
    watched_again: bool,
    /// The target of the draw before.
    last: Target,

    /// The place in the second run at which a copy took the image elsewhere than to a buffer of an eye.
    copied_at: Option<usize>,
    /// Only right after a copy set `copied_at`, so that it is undone if another rule leaves that copy out.
    just_set_copied: bool,
    /// The place in the second run; whether every draw of it so far repeated the first; whether those that do are left
    /// out; how many were.
    at: usize,
    repeats: bool,
    leaving_out: bool,
    left_out_now: u32,

    /// Counts frames.
    frame: u32,
    /// The backdrop last found to cover its viewport, by its registers, and in which frame.
    backdrop: Option<(u64, u32)>,
    eyes: ShownBuffers,
    /// Frames in a row in which the whole second run repeated the first, and for which target.
    frames_alike: u32,
    alike_target: PAddr,
    /// This frame had a second run that repeated the first.
    completed: bool,
    /// Lines written to say why a second run was no repetition, and where an image went that is no buffer of an eye.
    explained: u32,
    explained_eyes: u32,
}

impl RepeatedEye {
    const NAME: &str = "right eye repeats left";

    pub fn new(verify: Verify) -> Self {
        Self {
            allowed: true,
            verify,
            verifying: false,
            held_until: 0,
            phase: Phase::Idle,
            first: Run::default(),
            twice: Target::default(),
            twice_until: 0,
            taken_out: true,
            watched: None,
            watched_again: false,
            last: Target::default(),
            copied_at: None,
            just_set_copied: false,
            at: 0,
            repeats: false,
            leaving_out: false,
            left_out_now: 0,
            frame: 0,
            backdrop: None,
            eyes: ShownBuffers::default(),
            frames_alike: 0,
            alike_target: PAddr(0),
            completed: false,
            explained: 0,
            explained_eyes: 0,
        }
    }

    /// The pattern is contradicted: what was learned about it is forgotten.
    fn end_pass(&mut self, why: &str) {
        self.verifying = false;
        if matches!(self.phase, Phase::Closed | Phase::Second) {
            if self.frames_alike >= FRAMES_ALIKE {
                log::info!(
                    target: "HW.GPU",
                    "The image drawn twice at {:08X} is no longer: {why} ({} draws of the second run were left out)",
                    self.first.target.start().0, self.left_out_now
                );
            }
            self.frames_alike = 0;
        }
        self.phase = Phase::Idle;
    }
    /// Second runs to the target are left out by now, and no check has failed lately.
    fn is_believed(&self) -> bool {
        self.frames_alike >= FRAMES_ALIKE
            && self.alike_target == self.first.target.start()
            && self.frame >= self.held_until
    }

    fn leaves_out(&mut self, facts: &mut dyn DrawFacts) -> bool {
        let target = Target::of(facts.regs());
        let to_target = target.is(&self.first.target);
        // Runs with no clear: what is watched for, and whether this is the first draw after an image was taken out of the
        // target the game draws twice.
        self.last = target.clone();
        self.watched_again |= self.watched.as_ref().is_some_and(|watched| target.is(watched));
        let to_twice =
            !target.start().is_null() && target.start() == self.twice.start() && self.frame < self.twice_until;
        // (A run to another target that is on record ends with this draw: a shadow map drawn before the eye's image, from
        // a clear of its own)
        let free_to_begin = self.phase == Phase::Idle || (self.phase == Phase::First && !to_target);
        let begins_unclear = free_to_begin && to_twice && target.viewport == self.twice.viewport && self.taken_out;
        if to_twice {
            self.taken_out = false;
        }
        // Nothing is followed and this draw is no clear by its registers: nothing to do. (Whether its triangles cover the
        // viewport is asked only then, which may shade them.)
        let may_clear = facts.may_overwrite_colour() && facts.may_overwrite_depth();
        if self.phase == Phase::Idle && !may_clear && !begins_unclear {
            return false;
        }
        let clear = if !may_clear || target.start().is_null() {
            Clear::No
        } else if facts.covers_viewport_exactly() {
            Clear::Exact
        } else if facts.cover_test_is_costly() && self.is_backdrop(facts, to_target) {
            Clear::Mesh
        } else {
            Clear::No
        };

        if self.phase == Phase::Closed {
            // (A run that began with no clear is begun again by any draw to its target)
            if (clear != Clear::No || self.first.unclear) && to_target {
                self.phase = Phase::Second;
                self.at = 0;
                self.left_out_now = 0;
                self.repeats = true;
                self.copied_at = None;
                // (Not while this run is drawn to be checked)
                self.leaving_out = self.is_believed() && !self.verifying && !Experiment::KeepRepeatedPass.on();
            } else {
                // Something else is drawn once the image was taken out: no second run of it. Not a contradiction, a frame
                // of one image goes this way.
                self.phase = Phase::Idle;
            }
        }
        if self.phase == Phase::Second {
            if to_target {
                return self.follow_second(facts, clear);
            }
            self.end_pass("a draw to another target or viewport came within its second run");
        }

        // (A clear within a run that began with none is one more draw of that run)
        let within_unclear = self.phase == Phase::First && self.first.unclear && to_target;
        if (clear != Clear::No && !within_unclear) || begins_unclear {
            self.phase = Phase::First;
            self.first.begin(target, clear, facts);
        } else if self.phase == Phase::First {
            if to_target && self.first.draws.len() < MAX_DRAWS {
                self.first.record(facts);
            } else {
                self.phase = Phase::Idle;
            }
        }
        false
    }

    /// Whether a mesh that may be the clear of a run is one.
    fn is_backdrop(&mut self, facts: &mut dyn DrawFacts, to_target: bool) -> bool {
        match self.phase {
            // The first run's backdrop once more, by its registers: compared with it later like every draw of a second run.
            Phase::Closed => {
                to_target
                    && self.first.is_mesh
                    && self.first.draws.first().is_some_and(|first| first.state_hash == facts.state_hash(false))
            }
            Phase::Second => false,
            Phase::Idle | Phase::First => {
                if self.frames_alike == 0 && !self.frame.is_multiple_of(MESH_ASKED_EVERY) {
                    return false;
                }
                // The backdrop that covered the viewport a few frames ago, by its registers, is taken to cover it now (its
                // matrix moves with the camera).
                let state = facts.state_hash(false);
                if self.backdrop.is_some_and(|(known, when)| known == state && self.frame - when < MESH_TRUSTED_FOR) {
                    return true;
                }
                let covers = facts.covers_viewport();
                self.backdrop = covers.then_some((state, self.frame));
                covers
            }
        }
    }

    /// A draw of the second run: whether it is left out.
    fn follow_second(&mut self, facts: &mut dyn DrawFacts, clear: Clear) -> bool {
        let (target, draws) = (self.first.target.start().0, self.first.draws.len());
        if self.copied_at.is_some() && self.repeats {
            // A copy read the target before this draw of the run: what it would have found there was not yet the image the
            // first run made.
            if self.explained < 2 {
                self.explained += 1;
                log::info!(
                    target: "HW.GPU",
                    "Second run at {target:08X}: a copy read the target before draw {} of {draws}: no repetition that \
                     can be left out",
                    self.at
                );
            }
            self.repeats = false;
        }
        if self.repeats
            && let Some(difference) = self.first.difference(self.at, facts, clear)
        {
            if self.explained < most_lines() {
                self.explained += 1;
                log::info!(
                    target: "HW.GPU",
                    "Second run at {target:08X}: draw {} of {draws} ({} vertices) does not repeat the first run: {}",
                    self.at, facts.regs().pipeline.num_vertices(), self.first.describe(self.at, facts, &difference)
                );
            }
            self.repeats = false;
        }
        self.at += 1;
        let leaves_out = self.repeats && self.leaving_out;
        self.left_out_now += u32::from(leaves_out);
        leaves_out
    }

    /// Runs with no clear: whether an image is taken out of the target that is drawn twice, and the watch for a game that
    /// draws one twice, once for each eye.
    fn watch_for_twice(&mut self, source: &Range<PAddr>, dest: &Range<PAddr>) {
        self.taken_out |= overlap(source, &self.twice.memory);
        if self.last.start().is_null() || !overlap(source, &self.last.memory) {
            return;
        }
        if self.eyes.is_left(dest) {
            self.watched = Some(self.last.clone());
            self.watched_again = false;
        } else if self.watched_again
            && self.watched.as_ref().is_some_and(|watched| self.last.is(watched))
            && self.eyes.is_right(dest)
            && let Some(watched) = self.watched.take()
        {
            if self.frame >= self.twice_until {
                log::info!(
                    target: "HW.GPU",
                    "The game draws to {:08X} for each eye in turn: runs to it are followed from the first draw after its \
                     image is taken out",
                    watched.start().0
                );
            }
            self.twice = watched;
            self.twice_until = self.frame + TWICE_FOLLOWED_FOR;
        }
    }

    /// The image is taken out of the target. The two runs that are the same image are those of the two eyes: the first
    /// goes to a buffer the top screen shows to the left eye, the second to one it shows to the right eye.
    fn note_taken_out(&mut self, dest: &Range<PAddr>) {
        let (left, right) = (self.eyes.is_left(dest), self.eyes.is_right(dest));
        let draws = self.first.draws.len();
        if !left && !right && self.explained_eyes < 8 && Experiment::ExplainScenePasses.on() {
            self.explained_eyes += 1;
            log::info!(
                target: "HW.GPU",
                "The image of a run of {draws} draws at {:08X} is taken to {:08X}-{:08X}, which is no buffer of either \
                 eye as the rule knows them: left{}; right{}",
                self.first.target.start().0, dest.start.0, dest.end.0, self.eyes.left, self.eyes.right
            );
        }
        match self.phase {
            Phase::First if left => {
                frame_state::line(|| format!("  a run of {draws} draws from a clear made the left eye's image"));
                self.phase = Phase::Closed;
                self.first.went_to = dest.start;
                // Now and then, where the second run would be left out: it is drawn after all, and the image it leaves
                // held against the one the first run left, kept here.
                let believed = self.is_believed();
                let target = &self.first.target.memory;
                self.verifying = believed
                    && self.verify.as_mut().is_some_and(|verify| verify.due() && verify.keep(target.start, target.end));
            }
            Phase::First => {
                frame_state::line(|| {
                    format!("  a run of {draws} draws from a clear, but not for a buffer of the left eye")
                });
                self.phase = Phase::Idle;
            }
            // The image is taken elsewhere as well (a texture the bottom screen shows): it stays a second run if no draw
            // of it comes after this.
            Phase::Second if !left && !right => {
                if self.copied_at.is_none() {
                    self.copied_at = Some(self.at);
                    self.just_set_copied = true;
                }
            }
            Phase::Second => self.finish_second(dest.start != self.first.went_to && right),
            // The same image is taken out once more.
            Phase::Closed | Phase::Idle => {}
        }
    }
    fn finish_second(&mut self, to_right_eye: bool) {
        let draws = self.first.draws.len();
        frame_state::line(|| {
            format!(
                "  the second run: {} draws against {draws}, {}, {} left out, {}for a buffer of the right eye",
                self.at,
                if self.repeats { "all of them repeats" } else { "not all repeats" },
                self.left_out_now,
                if to_right_eye { "" } else { "not " }
            )
        });
        if !to_right_eye {
            return self.end_pass("its second image did not go to the right eye's buffer");
        }
        if !self.repeats || self.at != draws {
            return self.end_pass("its second run was not like the first");
        }
        let target = self.first.target.memory.clone();
        if std::mem::take(&mut self.verifying)
            && self.verify.as_mut().is_some_and(|verify| verify.differs(Self::NAME, target.start, target.end))
        {
            self.held_until = self.frame + HELD_AFTER_CHECK;
            return self.end_pass("its second run, drawn to be checked, made another image than its first");
        }
        if self.alike_target != target.start {
            self.alike_target = target.start;
            self.frames_alike = 0;
        }
        self.completed = true;
        self.frames_alike = (self.frames_alike + 1).min(MOST_FRAMES);
        if self.frames_alike == FRAMES_ALIKE && self.frame >= self.held_until {
            log::info!(
                target: "HW.GPU",
                "The game draws the image of the top screen twice at {:08X}, once for each eye, and the two are the \
                 same: {draws} draws {} each, every one of the second run with the registers and the uniforms of the one \
                 at its place in the first. The second run is left out from here on.",
                target.start.0,
                if self.first.unclear { "from the first after its image was taken out" } else { "from a clear" }
            );
        }
        self.phase = Phase::Idle;
    }
}

impl WorkRule for RepeatedEye {
    fn name(&self) -> &'static str {
        Self::NAME
    }
    fn why(&self) -> &'static str {
        "it repeats a draw of the run before, which made the same image for the other eye"
    }
    fn on_draw(&mut self, facts: &mut dyn DrawFacts) -> Vote {
        self.just_set_copied = false;
        if !self.allowed {
            return Vote::Carry;
        }
        if facts.is_immediate() {
            // A triangle that is not on record and cannot be compared.
            let colour = facts.regs().framebuffer.framebuffer().color_buffer_physical_address();
            if self.phase != Phase::Idle && colour == self.first.target.start() {
                self.end_pass("a triangle given vertex by vertex was drawn to its target");
            }
            return Vote::Carry;
        }
        if self.leaves_out(facts) { Vote::Redundant } else { Vote::Carry }
    }
    fn on_fill(&mut self, facts: &FillFacts<'_>) -> Vote {
        self.just_set_copied = false;
        if self.allowed && self.phase != Phase::Idle && overlap(&(facts.start..facts.end), &self.first.target.memory) {
            self.end_pass("a fill of its target came between");
        }
        Vote::Carry
    }
    fn on_transfer(&mut self, facts: &TransferFacts<'_>) -> Vote {
        self.just_set_copied = false;
        if !self.allowed {
            return Vote::Carry;
        }
        let (source, dest) = (source_of(facts), dest_of(facts));
        self.watch_for_twice(&source, &dest);
        if self.phase == Phase::Idle {
            return Vote::Carry;
        }
        if overlap(&dest, &self.first.target.memory) {
            self.end_pass("a transfer wrote to its target");
        } else if self.first.too_many_sampled || self.first.sampled.iter().any(|address| dest.contains(address)) {
            // What the draws sample has to be the same for both runs.
            frame_state::line(|| {
                format!(
                    "  a run of {} draws from a clear is not followed: {}",
                    self.first.draws.len(),
                    if self.first.too_many_sampled {
                        "it samples too many textures"
                    } else {
                        "this writes to a texture of its draws"
                    }
                )
            });
            self.end_pass("a transfer wrote to a texture of its draws");
        } else if overlap(&source, &self.first.target.memory) {
            self.note_taken_out(&dest);
        }
        Vote::Carry
    }
    fn on_unseen(&mut self) {
        if std::mem::take(&mut self.just_set_copied) {
            self.copied_at = None;
        }
    }
    fn on_frame_end(&mut self, facts: &FrameFacts<'_>) {
        self.just_set_copied = false;
        if !std::mem::take(&mut self.completed) {
            if self.frames_alike >= FRAMES_ALIKE {
                log::info!(
                    target: "HW.GPU",
                    "The image drawn twice at {:08X} is no longer: a frame went by without it", self.alike_target.0
                );
            }
            self.frames_alike = 0;
        }
        self.frame += 1;
        // Runs are not paired across frames.
        self.phase = Phase::Idle;
        self.verifying = false;
        self.watched = None;
        self.watched_again = false;
        self.eyes.remember(facts.top_screen);
        // (While it may not leave anything out it follows nothing: a frame without a second run that repeats has what was
        // learned forgotten, above)
        self.allowed = facts.second_eye_rules;
    }
}
