// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-work-rules`: the right eye's fills and draws where they repeat the left eye's, whatever they go to.
//!
//! `repeated_eye` follows a run of draws to one target from a clear that is drawn. A game may as well clear with fills
//! and draw an image by way of several buffers: Metal Gear Solid: Snake Eater 3D fills colour and depth, draws the scene,
//! makes smaller images of it in another buffer and draws with those, for each eye, 218 draws and 6 fills in its opening
//! scene. With the depth of the 3D effect at nothing the second run is the first once more, register for register.
//!
//! A run is all that comes between a transfer and the next one: it begins with a fill that is the first thing done after
//! a transfer, and ends with the transfer of its image to a buffer the top screen showed the left eye. What follows it,
//! from a fill that is the same as its first, to a transfer of the same memory to a buffer it showed the right eye, is
//! compared with it piece by piece. Is the one the other, in as many frames as it takes to be believed, such fills and
//! draws are voted out as they come; one that is not the one at its place is carried out, and all after it.
//!
//! Why memory is afterwards as if the second run had been made: it would have made the same of what the first made from.
//! That holds of all it fills or clears. A buffer the run draws to and does not clear holds what the run before left
//! there, and what is drawn may go by that. But it is the same buffer for both eyes, and with the 3D effect on, what one
//! eye left in it is nothing the other could use: games keep nothing in such a buffer from one run to the next, they put
//! things down in it and take them up again (those smaller images). A run that blends into such a colour buffer or
//! samples it is not followed all the same: there the first run's state goes into the second (the buffer at 1808CA00 of
//! the same game). What is not compared is what the game's memory holds at the addresses the draws name, as in
//! `repeated_eye`.
//!
//! Following every draw of every game this way would cost more than it gains in the games whose eyes are no repetition,
//! or that draw only one. So a run is first followed by a hash over a few registers of each draw; only where the second
//! run had the same is a run put on record.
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
use cal3ds_pica::regs::{DepthFormat, RegsInternal};
use std::ops::Range;

/// Fills and draws of a run that are recorded. (Those of Metal Gear Solid are 100 to 300.)
const MAX_PIECES: usize = 1024;
/// Ranges of memory a run fills and draws to that are looked after.
const MAX_MEMORY: usize = 24;
/// Texture addresses of a run that are looked after.
const MAX_SAMPLED: usize = 256;
/// Each time a run was left out in part, four times as many frames have to be alike the next time, up to this.
const MOST_FRAMES_ALIKE: u32 = 256;
/// Frames without a repetition, after which what was learned is forgotten (a frame ends where the game's swap is taken
/// up, which may be between the two runs).
const FRAMES_WITHOUT: u32 = 3;
/// Frames for which runs are put on record after two were alike by their hash.
const RECORD_FOR: u32 = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// A run begun with a fill is under way.
    First,
    /// Its image was transferred to a buffer of the left eye.
    Closed,
    /// A second run begun with the same fill is under way.
    Second,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fill {
    memory: Range<PAddr>,
    value: u32,
    /// How wide the value is.
    control: u32,
}
#[derive(Default)]
struct Piece {
    /// Otherwise it is the draw.
    fill: Option<Fill>,
    draw: DrawRecord,
    /// With `ExplainScenePasses`: the registers the draw went by.
    registers: Vec<u32>,
}

/// Tells runs apart by a few registers of each draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QuickHash(u64);
impl QuickHash {
    fn mix(self, value: u64) -> Self {
        let mut hash = self.0;
        hash ^= value.wrapping_add(0x9E37_79B9_7F4A_7C15).wrapping_add(hash << 12).wrapping_add(hash >> 4);
        hash = hash.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        Self(hash ^ (hash >> 31))
    }
    fn fill(self, fill: &Fill) -> Self {
        self.mix(pair(fill.memory.start.0, fill.memory.end.0)).mix(fill.value.into())
    }
    /// The target, the viewport, the first texture, how many vertices and where the program begins.
    fn draw(self, regs: &RegsInternal) -> Self {
        [(0x11D, 0x11C), (0x041, 0x043), (0x085, 0x228), (0x2BA, 0x101)]
            .into_iter()
            .fold(self, |hash, (high, low)| hash.mix(pair(regs.words()[high], regs.words()[low])))
    }
}
fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

/// A few ranges of memory, each once.
#[derive(Debug, Default)]
struct Memory(Vec<Range<PAddr>>);
impl Memory {
    /// False if there is no room for it.
    fn note(&mut self, range: Range<PAddr>) -> bool {
        if range.is_empty() || self.0.contains(&range) {
            return true;
        }
        let has_room = self.0.len() < MAX_MEMORY;
        if has_room {
            self.0.push(range);
        }
        has_room
    }
}

/// The memory a run on record goes by.
#[derive(Default)]
struct Uses {
    /// What it fills and draws to.
    touched: Memory,
    /// Buffers that a fill of the run, or a draw over all of the viewport, brought to a known state.
    initialized: Memory,
    /// Colour buffers it drew to without that, and whether it blended into one.
    uninitialized: Memory,
    uninitialized_blended: bool,
    sampled: Vec<PAddr>,
    /// Bits for the addresses in `sampled`, to find that one is new without searching for it.
    sampled_bits: [u64; 16],
    /// The targets of the draw noted last.
    last_targets: [u32; 4],
    too_much: bool,
}
impl Uses {
    fn clear(&mut self) {
        self.touched.0.clear();
        self.initialized.0.clear();
        self.uninitialized.0.clear();
        self.uninitialized_blended = false;
        self.sampled.clear();
        self.sampled_bits = [0; 16];
        self.last_targets = [0; 4];
        self.too_much = false;
    }
    fn touch(&mut self, range: Range<PAddr>) {
        self.too_much |= !self.touched.note(range);
    }
    fn note_fill(&mut self, fill: &Fill) {
        self.touch(fill.memory.clone());
        self.initialized.note(fill.memory.clone());
    }
    fn note_draw(&mut self, facts: &mut dyn DrawFacts) {
        let words = facts.regs().words();
        let targets = [words[0x11C], words[0x11D], words[0x11E], words[0x116] << 16 ^ words[0x117]];
        let colour = colour_buffer(facts.regs());
        if targets != self.last_targets {
            self.last_targets = targets;
            if !colour.start.is_null() {
                self.touch(colour.clone());
            }
            let depth = depth_buffer(facts.regs());
            if !depth.start.is_null() {
                self.touch(depth);
            }
        }
        // Blending into a buffer that was never cleared inside this run, or sampling it, carries what the first run left
        // into the second.
        let is_known = |known: &Range<PAddr>| known.start <= colour.start && known.end >= colour.end;
        if !colour.start.is_null() && colour.end != colour.start && !self.initialized.0.iter().any(is_known) {
            if facts.may_overwrite_colour() && facts.covers_viewport_exactly() {
                self.initialized.note(colour);
            } else {
                self.uninitialized.note(colour);
                self.uninitialized_blended |= facts.regs().framebuffer.output_merger().alphablend_enable();
            }
        }
        let regs = facts.regs();
        for (texture, register) in regs.texturing.textures().iter().zip([0x085, 0x095, 0x09D]) {
            if texture.enabled {
                self.sample(regs.words()[register]);
            }
        }
    }
    fn sample(&mut self, register: u32) {
        let address = PAddr(register.wrapping_mul(8));
        let bit = register.wrapping_mul(0x9E37_79B1) >> 22;
        let (bits, mask) = (&mut self.sampled_bits[bit as usize / 64], 1 << (bit % 64));
        if *bits & mask != 0 && self.sampled.contains(&address) {
            return;
        }
        *bits |= mask;
        if self.sampled.len() < MAX_SAMPLED {
            self.sampled.push(address);
        } else {
            self.too_much = true;
        }
    }

    fn has_feedback(&self) -> bool {
        self.uninitialized_blended
            || self.uninitialized.0.iter().any(|memory| self.sampled.iter().any(|address| memory.contains(address)))
    }
    fn touches(&self, range: &Range<PAddr>) -> bool {
        self.too_much
            || self.touched.0.iter().any(|memory| overlap(memory, range))
            || self.sampled.iter().any(|address| range.contains(address))
    }
}
/// The C++ ends the program at a format that does not exist. Here it counts as the largest one.
fn depth_buffer(regs: &RegsInternal) -> Range<PAddr> {
    let target = regs.framebuffer.framebuffer();
    let bytes = match target.depth_format() {
        DepthFormat::D16 => 2,
        DepthFormat::D24 => 3,
        _ => 4,
    };
    let start = target.depth_buffer_physical_address();
    start..start.offset(target.width() * target.height() * bytes)
}

enum Difference {
    /// The two are not both fills, or not the same one.
    Fill,
    /// The first run had a fill there, or nothing.
    NoDraw,
    State,
    Uniforms(UniformDifference),
}

pub struct RepeatedRun {
    /// [`FrameFacts::second_eye_rules`] as the last frame's end had it.
    allowed: bool,
    verify: Verify,
    /// This frame's second run is carried out to be checked, and its first run's image is kept.
    verifying: bool,
    /// The frame until which nothing is left out after a check failed.
    held_until: u32,
    phase: Phase,
    /// Nothing was drawn or filled since the last transfer.
    fresh: bool,

    /// The first run: its first fill, a hash over its pieces and how many there were.
    first_fill: Fill,
    quick: QuickHash,
    count: usize,
    /// Whether it is put on record, and the record.
    recording: bool,
    first: Reused<Piece>,
    uses: Uses,
    first_draw_recorded: bool,
    /// Where its image was transferred to.
    went_to: PAddr,

    /// The second run: the place in it, whether every piece of it so far repeated the first, whether those that do are
    /// left out, and how many were.
    second_quick: QuickHash,
    at: usize,
    repeats: bool,
    leaving_out: bool,
    left_out_now: u32,

    eyes: ShownBuffers,
    frame: u32,
    /// Frames in a row with a second run that was the first, the last such frame, and how many it takes to be believed.
    frames_alike: u32,
    last_alike: u32,
    frames_needed: u32,
    /// The last frame with a second run that was the first by its hash, while runs are put on record for it.
    last_quick_alike: Option<u32>,
    /// Lines written to say why a second run was no repetition.
    explained: u32,
}

impl RepeatedRun {
    const NAME: &str = "right eye's run repeats";

    pub fn new(verify: Verify) -> Self {
        Self {
            allowed: true,
            verify,
            verifying: false,
            held_until: 0,
            phase: Phase::Idle,
            fresh: true,
            first_fill: Fill { memory: PAddr(0)..PAddr(0), value: 0, control: 0 },
            quick: QuickHash::default(),
            count: 0,
            recording: false,
            first: Reused::default(),
            uses: Uses::default(),
            first_draw_recorded: false,
            went_to: PAddr(0),
            second_quick: QuickHash::default(),
            at: 0,
            repeats: false,
            leaving_out: false,
            left_out_now: 0,
            eyes: ShownBuffers::default(),
            frame: 0,
            frames_alike: 0,
            last_alike: 0,
            frames_needed: FRAMES_ALIKE,
            last_quick_alike: None,
            explained: 0,
        }
    }

    fn begin(&mut self, fill: Fill) {
        self.verifying = false;
        self.phase = Phase::First;
        self.fresh = false;
        self.quick = QuickHash(1).fill(&fill);
        self.count = 1;
        self.recording = self.last_quick_alike.is_some();
        self.first.clear();
        self.uses.clear();
        self.first_draw_recorded = false;
        if self.recording {
            self.record_fill(&fill);
        }
        self.first_fill = fill;
    }
    fn record_fill(&mut self, fill: &Fill) {
        self.first.push().fill = Some(fill.clone());
        self.uses.note_fill(fill);
    }
    fn record_draw(&mut self, facts: &mut dyn DrawFacts) {
        let state = facts.state_hash(false);
        let piece = self.first.push();
        piece.fill = None;
        piece.draw.set(facts, state, false);
        piece.registers.clear();
        if Experiment::ExplainScenePasses.on() {
            keep_state_registers(facts, &mut piece.registers);
        }
        // What the first draw puts out is kept: its shader may read uniforms the game does not set for it, and those hold
        // what the draw before the run left.
        if !std::mem::replace(&mut self.first_draw_recorded, true) {
            piece.draw.output_hash = facts.output_hash();
        }
        self.uses.note_draw(facts);
    }
    /// Counts one more piece of the first run. False if they are too many, which ends it.
    fn has_room(&mut self) -> bool {
        self.count += 1;
        if self.count > MAX_PIECES {
            self.phase = Phase::Idle;
        }
        self.count <= MAX_PIECES
    }

    /// Runs are left out by now, and no check has failed lately.
    fn is_believed(&self) -> bool {
        self.recording && self.frames_alike >= self.frames_needed && self.frame >= self.held_until
    }
    fn begin_second(&mut self) {
        self.phase = Phase::Second;
        self.second_quick = QuickHash(1);
        self.at = 0;
        self.left_out_now = 0;
        self.repeats = self.recording;
        // (Not while this run is carried out to be checked)
        self.leaving_out = self.is_believed() && !self.verifying && !Experiment::KeepRepeatedPass.on();
    }
    /// The second run is none, or no longer.
    fn end(&mut self, why: &str) {
        self.verifying = false;
        if self.phase == Phase::Second {
            if self.left_out_now != 0 {
                log::info!(
                    target: "HW.GPU",
                    "The image drawn twice from {:08X} is no longer: {why} ({} pieces of the second run were left out)",
                    self.first_fill.memory.start.0, self.left_out_now
                );
                self.frames_needed = (self.frames_needed * 4).min(MOST_FRAMES_ALIKE);
            }
            self.frames_alike = 0;
        }
        self.phase = Phase::Idle;
    }

    /// The next piece of the second run, of which it is known whether it differs from the first run's.
    fn follow_second(&mut self, difference: Option<Difference>, facts: Option<&dyn DrawFacts>) -> Vote {
        if self.repeats
            && let Some(difference) = difference
        {
            if self.explained < most_lines() {
                self.explained += 1;
                log::info!(
                    target: "HW.GPU",
                    "Second run from {:08X}: piece {} of {} does not repeat the first run: {}",
                    self.first_fill.memory.start.0, self.at, self.first.len(), self.describe(&difference, facts)
                );
            }
            self.repeats = false;
        }
        self.at += 1;
        if !(self.repeats && self.leaving_out) {
            return Vote::Carry;
        }
        self.left_out_now += 1;
        Vote::Redundant
    }
    fn describe(&self, difference: &Difference, facts: Option<&dyn DrawFacts>) -> String {
        match (difference, facts) {
            (Difference::NoDraw, _) => "the first run had a fill there or no more".into(),
            (Difference::Uniforms(uniforms), _) => uniforms.to_string(),
            (Difference::State, Some(facts)) => {
                let registers = &self.first[self.at].registers;
                let text = if registers.is_empty() {
                    "registers or the vertex shader differ".into()
                } else {
                    differing_registers(facts, registers)
                };
                format!("{text} ({} vertices)", facts.regs().pipeline.num_vertices())
            }
            (Difference::Fill | Difference::State, _) => "another fill, or none, was there".into(),
        }
    }
    fn draw_difference(&self, facts: &mut dyn DrawFacts) -> Option<Difference> {
        let Some(Piece { fill: None, draw, .. }) = self.first.get(self.at) else {
            return Some(Difference::NoDraw);
        };
        if draw.state_hash != facts.state_hash(false) {
            return Some(Difference::State);
        }
        draw.visible_difference(facts).map(Difference::Uniforms)
    }

    fn finish_first(&mut self, reads_image: bool, dest: &Range<PAddr>) {
        let (count, start) = (self.count, self.first_fill.memory.start.0);
        self.phase = Phase::Idle;
        if !reads_image || !self.eyes.is_left(dest) {
            return;
        }
        if self.recording && self.uses.has_feedback() {
            frame_state::line(|| {
                format!(
                    "  a run of {count} pieces from {start:08X} writes and reads/blends an uncleared auxiliary buffer: \
                     not repeatable"
                )
            });
            return;
        }
        frame_state::line(|| {
            let record = if self.recording { "" } else { " (not on record)" };
            format!("  a run of {count} pieces from a fill made the left eye's image{record}")
        });
        self.phase = Phase::Closed;
        self.went_to = dest.start;
        // Now and then, where the second run would be left out: it is carried out after all, and the image it leaves held
        // against the one the first run left, kept here (the buffer the run's first fill clears is the one its image is
        // taken out of).
        let (believed, image) = (self.is_believed(), &self.first_fill.memory);
        self.verifying =
            believed && self.verify.as_mut().is_some_and(|verify| verify.due() && verify.keep(image.start, image.end));
    }
    fn finish_second(&mut self, to_right_eye: bool) {
        frame_state::line(|| {
            format!(
                "  the second run from a fill: {} pieces against {}, {}, {} left out, {}for a buffer of the right eye",
                self.at,
                self.count,
                match (self.recording, self.repeats) {
                    (false, _) => "not on record",
                    (true, true) => "all of them repeats",
                    (true, false) => "not all repeats",
                },
                self.left_out_now,
                if to_right_eye { "" } else { "not " }
            )
        });
        if !to_right_eye {
            return self.end("its second image did not go to the right eye's buffer");
        }
        if self.at == self.count && self.second_quick == self.quick {
            self.last_quick_alike = Some(self.frame);
        }
        if !self.recording {
            self.phase = Phase::Idle;
            return;
        }
        if !self.repeats || self.at != self.first.len() {
            return self.end("its second run was not like the first");
        }
        let image = self.first_fill.memory.clone();
        if std::mem::take(&mut self.verifying)
            && self.verify.as_mut().is_some_and(|verify| verify.differs(Self::NAME, image.start, image.end))
        {
            self.held_until = self.frame + HELD_AFTER_CHECK;
            return self.end("its second run, carried out to be checked, made another image than its first");
        }
        self.last_alike = self.frame;
        self.frames_alike = (self.frames_alike + 1).min(MOST_FRAMES);
        if self.frames_alike == self.frames_needed && self.frame >= self.held_until {
            log::info!(
                target: "HW.GPU",
                "The game makes the image of the top screen twice from {:08X}, once for each eye, and the two are the \
                 same: {} fills and draws each, every one of the second run the one at its place in the first. The \
                 second run is left out from here on.",
                image.start.0, self.first.len()
            );
        }
        self.phase = Phase::Idle;
    }
}

impl WorkRule for RepeatedRun {
    fn name(&self) -> &'static str {
        Self::NAME
    }
    fn why(&self) -> &'static str {
        "it repeats a piece of the run before, which made the same image for the other eye"
    }
    fn on_fill(&mut self, facts: &FillFacts<'_>) -> Vote {
        if !self.allowed {
            return Vote::Carry;
        }
        let fill = Fill {
            memory: facts.start..facts.end,
            value: facts.config.value_32bit(),
            control: facts.config.control() & 0x300,
        };
        match self.phase {
            Phase::Idle => {
                if self.fresh {
                    self.begin(fill);
                }
                return Vote::Carry;
            }
            Phase::First => {
                if self.has_room() {
                    self.quick = self.quick.fill(&fill);
                    if self.recording {
                        self.record_fill(&fill);
                    }
                }
                return Vote::Carry;
            }
            // Another image: it may be the first of two.
            Phase::Closed if fill != self.first_fill => {
                self.begin(fill);
                return Vote::Carry;
            }
            Phase::Closed => self.begin_second(),
            Phase::Second => {}
        }
        self.second_quick = self.second_quick.fill(&fill);
        let same = self.first.get(self.at).is_some_and(|piece| piece.fill == Some(fill));
        self.follow_second((!same).then_some(Difference::Fill), None)
    }
    fn on_draw(&mut self, facts: &mut dyn DrawFacts) -> Vote {
        if !self.allowed {
            return Vote::Carry;
        }
        if self.phase == Phase::Idle {
            self.fresh = false;
            return Vote::Carry;
        }
        if facts.is_immediate() {
            // A triangle that is not on record and cannot be compared.
            self.end("a triangle given vertex by vertex was drawn");
            self.fresh = false;
            return Vote::Carry;
        }
        match self.phase {
            // Something is drawn before the same fill comes: no second run.
            Phase::Idle | Phase::Closed => {
                self.phase = Phase::Idle;
                self.fresh = false;
                Vote::Carry
            }
            Phase::First => {
                if self.has_room() {
                    self.quick = self.quick.draw(facts.regs());
                    if self.recording {
                        self.record_draw(facts);
                    }
                }
                Vote::Carry
            }
            Phase::Second => {
                self.second_quick = self.second_quick.draw(facts.regs());
                let difference = if self.repeats { self.draw_difference(facts) } else { None };
                self.follow_second(difference, Some(&*facts))
            }
        }
    }
    fn on_transfer(&mut self, facts: &TransferFacts<'_>) -> Vote {
        if !self.allowed {
            return Vote::Carry;
        }
        let dest = dest_of(facts);
        let reads_image = overlap(&source_of(facts), &self.first_fill.memory);
        match self.phase {
            Phase::Idle => {}
            Phase::First => self.finish_first(reads_image, &dest),
            // Others may go by the same image. None may change what the run goes by.
            Phase::Closed => {
                if self.uses.touches(&dest) {
                    frame_state::line(|| {
                        format!(
                            "  a run of {} pieces from a fill is not followed: this writes to what it fills, draws to or \
                             samples",
                            self.count
                        )
                    });
                    self.phase = Phase::Idle;
                }
            }
            Phase::Second => {
                self.finish_second(reads_image && dest.start != self.went_to && self.eyes.is_right(&dest));
            }
        }
        self.fresh = true;
        Vote::Carry
    }
    fn on_frame_end(&mut self, facts: &FrameFacts<'_>) {
        self.eyes.remember(facts.top_screen);
        self.frame += 1;
        if self.allowed != facts.second_eye_rules {
            // While it may not leave anything out it follows nothing. A run begins with the first fill after a transfer,
            // which it sees for itself once it follows again.
            self.allowed = facts.second_eye_rules;
            self.phase = Phase::Idle;
            self.fresh = false;
        }
        if self.frames_alike != 0 && self.frame - self.last_alike > FRAMES_WITHOUT {
            if self.frames_alike >= self.frames_needed {
                log::info!(
                    target: "HW.GPU",
                    "The image drawn twice from {:08X} is no longer: {FRAMES_WITHOUT} frames went by without it",
                    self.first_fill.memory.start.0
                );
            }
            self.frames_alike = 0;
        }
        if self.last_quick_alike.is_some_and(|last| self.frame - last > RECORD_FOR) {
            self.last_quick_alike = None;
            // Its memory too.
            self.first = Reused::default();
            if std::mem::take(&mut self.recording) {
                self.phase = Phase::Idle;
            }
        }
    }
}
