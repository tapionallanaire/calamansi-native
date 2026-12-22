// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-liveness`: FrameLiveness and WorkRules: leaving out GPU work nobody sees.
//!
//! The rule that leaves out work whose result nobody gets to see, and the watch over what was left out wrongly.
//!
//! A game in stereoscopic mode renders the top screen twice. With one eye on display, half of that is for nothing, as is
//! anything else it renders and does not use. Which work that is cannot be told from the buffers it goes to: games pass
//! the image of one eye through the buffer of the other. It can be told from where the results end up.
//!
//! - Every draw, copy, transfer and fill is noted with the memory it reads and writes (`steps`). When a frame ends, the
//!   last two are gone through backwards, starting from what was put on display or read by the game
//!   ([`Solver`]). Frames repeat, so what comes after the last one is taken to be those two again.
//! - Not all that is not needed is work for an image nobody sees. A game draws a shadow map that nothing in a menu
//!   samples: it is made for the next scene, and that comes in the very frame that would find it left out. Such draws and
//!   fills are carried out. Left out are those that go into an image that is not shown or are made from one, a fill that
//!   is filled over before anything else, and the copies and transfers nothing reads.
//! - Work that was not needed for a while is left out from then on ([`Trust`]). It is recognized by what it reads and
//!   writes and by which copy, transfer or fill came before it, not by its position in the frame, so that a scene with
//!   more objects in it remains the same frame. Copies, transfers and fills that come up more than once are counted from
//!   the last time an image was put in a place for display, not from where the frame began: a frame ends at the VBlank
//!   that takes up the swap, which is not always at the same point of what the game does.
//! - The memory it would have written counts as stale, and so does what other work makes from it. Should anything stale
//!   get on display or to the game, the guess was wrong: everything is rendered again, for longer each time.
//! - A game may keep both eyes in one buffer and process the two with one draw over all of it. So what is needed of a
//!   draw is followed by rows, also through textures whose coordinates go with the rows in a straight line. The reach of
//!   a filter beyond those is not followed: where two images meet in a buffer, a game's filter takes in a row of the
//!   other one, and that row is not kept as it was.
//!
//! The same steps feed [`RunAheadSkip`], which leaves work out of the frames that Run-Ahead does not show. What that
//! leaves stale is watched apart, so that its wrong guesses cost only its own trust.

mod explain;
mod steps;
#[cfg(test)]
mod tests;

use crate::liveness::{
    ColumnUseTracker, DepthUseTracker, Leaving, MemoryRange, MemoryRanges, RunAheadSkip, ShownPlace, Solver, Step,
    StepKind, Trust, mix_hash,
};
use crate::work_rules::WorkRule;
use cal3ds_api::settings::{MonoRenderOption, StereoRenderOption, StereoWhichDisplay};
use cal3ds_api::{PAddr, Settings};
use cal3ds_common::logging::{Experiment, PROFILING};
use cal3ds_pica::facts::{DrawFacts, FillFacts, FrameFacts, TransferFacts, Vote};
use cal3ds_pica::regs::FramebufferConfig;
use explain::Diagnostics;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use steps::DrawMemo;

/// A frame with more steps than this is not looked at.
const MAX_STEPS: usize = 4096;
/// Places for display that are remembered.
const MAX_SHOWN_PLACES: usize = 16;
/// Times the same copy, transfer or fill is told apart between two images put up for display.
const MAX_OCCURRENCES: u32 = 255;

/// Shared by the rule in `WorkRules`, the GPU and the surface cache.
///
/// All of it but [`Self::skips_suppressed_handover`] is for who holds `GpuCore`. The lock in here is the innermost one,
/// and is not held while the facts of a draw are worked out: that may read memory and come back in here.
#[derive(Default)]
pub struct FrameLiveness {
    state: Mutex<State>,
    skip_suppressed_handover: AtomicBool,
}
impl FrameLiveness {
    /// To be given to [`WorkRules::add`](crate::work_rules::WorkRules::add), once.
    pub fn rule(self: &Arc<Self>) -> Box<dyn WorkRule> {
        Box::new(Rule(self.clone()))
    }

    /// Takes over what the user set. Leaving work out starts or stops with the next frame.
    pub fn apply_settings(&self, settings: &Settings) {
        let stereo_shown = settings.render_3d != StereoRenderOption::Off
            && settings.render_3d_which_display != StereoWhichDisplay::None;
        self.with(|state| {
            state.options.one_eye_only = settings.disable_right_eye_render && !stereo_shown;
            state.options.shows_right_eye = settings.mono_render_option == MonoRenderOption::RightEye;
            state.options.run_ahead = settings.run_ahead_frames > 0;
        });
    }
    /// Titles that are known not to cope with a missing right eye are left alone.
    pub fn set_allowed(&self, allowed: bool) {
        self.with(|state| state.options.allowed = allowed);
    }

    /// The CPU reads what the GPU drew: that work is needed.
    pub fn note_guest_read(&self, addr: PAddr, len: u32) {
        self.with(|state| state.note_guest_read(addr, len));
    }
    /// The registers of the two screens changed. [`Self::note_suppressed_vblank`] and the end of a frame go by the last
    /// ones they were told of, here or by [`Self::note_display`].
    pub fn note_screens(&self, screens: &[FramebufferConfig; 2]) {
        self.with(|state| state.screens = *screens);
    }
    /// For each VBlank, before the screens are put together.
    pub fn note_display(&self, screens: &[FramebufferConfig; 2]) {
        self.with(|state| {
            state.screens = *screens;
            state.note_vblank(true);
        });
    }
    /// For each VBlank of a frame that Run-Ahead does not show.
    pub fn note_suppressed_vblank(&self) {
        self.with(|state| state.note_vblank(false));
    }
    /// Whether the commands that come now belong to a frame that Run-Ahead does not show.
    pub fn set_run_ahead_suppressed(&self, on: bool) {
        self.with(|state| {
            if state.run_ahead_suppressed != on {
                state.run_ahead_suppressed = on;
                state.events += 1;
            }
        });
    }
    /// Forgets what was learned for Run-Ahead: another title, or a state was loaded that is not one of its own.
    pub fn reset_run_ahead_skip(&self) {
        self.with(State::reset_run_ahead_skip);
    }
    /// The whole hand-over of a suppressed frame may be left out. Takes no lock: the emulation thread asks this.
    pub fn skips_suppressed_handover(&self) -> bool {
        self.skip_suppressed_handover.load(Ordering::Acquire)
    }
    /// Text of `frame_liveness_explain`: why each step of the last frame was kept.
    pub fn explain(&self) -> String {
        self.with(|state| state.explain(&state.older, &state.previous)).join("\n")
    }

    /// Whatever changes the state may change what the emulation thread may do.
    fn with<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.state.lock();
        let result = change(&mut state);
        self.skip_suppressed_handover.store(state.run_ahead_skip.may_skip_all(), Ordering::Release);
        result
    }
}

struct Rule(Arc<FrameLiveness>);
impl WorkRule for Rule {
    fn name(&self) -> &'static str {
        "unseen work"
    }
    fn why(&self) -> &'static str {
        "nobody sees its result"
    }
    fn on_draw(&mut self, facts: &mut dyn DrawFacts) -> Vote {
        let Some(asked) = self.0.with(|state| state.ask_about_draw(facts.regs(), facts.is_immediate())) else {
            return Vote::Carry;
        };
        let found = asked.answer(facts);
        self.0.with(|state| state.note_draw(facts, &asked, &found))
    }
    fn on_fill(&mut self, facts: &FillFacts<'_>) -> Vote {
        vote(self.0.with(|state| state.carries_out_fill(facts.config)))
    }
    fn on_transfer(&mut self, facts: &TransferFacts<'_>) -> Vote {
        vote(self.0.with(|state| state.carries_out_transfer(facts.config)))
    }
    fn on_done(&mut self) {
        self.0.with(State::note_done);
    }
    fn on_frame_end(&mut self, facts: &FrameFacts<'_>) {
        self.0.with(|state| {
            state.screens[0] = *facts.top_screen;
            state.end_frame();
        });
    }
}
fn vote(carries_out: bool) -> Vote {
    if carries_out { Vote::Carry } else { Vote::Unseen }
}

struct Options {
    /// The title copes with a missing right eye.
    allowed: bool,
    /// Only with one eye on display is there an image nobody sees for certain.
    one_eye_only: bool,
    /// The right eye is the one on display.
    shows_right_eye: bool,
    run_ahead: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self { allowed: true, one_eye_only: true, shows_right_eye: false, run_ahead: false }
    }
}

/// Counts of the frame under way, by [`StepKind`].
type KindCounts = [u32; 5];

/// Memory that does not hold what it should: what work left out would have written, and what was made from that.
#[derive(Default)]
struct StaleWatch {
    stale: MemoryRanges,
    /// What it was before the step just left out, in case another rule finds its result to be there already.
    before: MemoryRanges,
    just_left_out: bool,
}
/// What carrying a step out made of what is stale.
enum CarriedOut {
    Fine,
    /// It read this stale memory, and what it wrote is stale now.
    OverStale(MemoryRange),
    /// It read this stale memory and is on display.
    Mispredicted(MemoryRange),
}
impl StaleWatch {
    fn clear(&mut self) {
        self.stale.clear();
        self.before.clear();
        self.just_left_out = false;
    }
    fn leave_out(&mut self, step: &Step) {
        self.before.clone_from(&self.stale);
        self.just_left_out = true;
        for write in &step.writes {
            self.stale.add(*write);
        }
    }
    /// The step just left out was done after all. False if none was.
    fn restore(&mut self) -> bool {
        if !std::mem::take(&mut self.just_left_out) {
            return false;
        }
        std::mem::swap(&mut self.stale, &mut self.before);
        true
    }
    fn carry_out(&mut self, step: &Step, shown: bool, places: &[ShownPlace]) -> CarriedOut {
        if self.stale.is_empty() {
            return CarriedOut::Fine;
        }
        if step.follows_rows() {
            // Only the rows made from stale memory come out stale.
            let Some(rows) = step.stale_rows(&self.stale) else {
                self.renew(step);
                return CarriedOut::Fine;
            };
            let read = *rows.read;
            let (first, last) = (rows.first, rows.last);
            // Of a transfer, those are on display only where they lie in a place that is.
            if shown && (step.kind != StepKind::Transfer || is_in(places, &step.rows_of(0, first, last))) {
                return CarriedOut::Mispredicted(read);
            }
            self.renew(step);
            for (buffer, write) in step.writes.iter().enumerate() {
                if !write.is_empty() {
                    self.stale.add(step.rows_of(buffer, first, last));
                }
            }
            return CarriedOut::OverStale(read);
        }
        let Some(&(read, _)) = step.reads.iter().find(|(read, _)| self.stale.intersects(read)) else {
            self.renew(step);
            return CarriedOut::Fine;
        };
        if shown {
            return CarriedOut::Mispredicted(read);
        }
        // New work for an image nobody sees does this until it is found not to be needed either.
        for write in &step.writes {
            self.stale.add(*write);
        }
        CarriedOut::OverStale(read)
    }
    fn renew(&mut self, step: &Step) {
        if step.renews {
            self.stale.remove(&step.writes[0]);
        }
        if step.follows_rows() {
            step.remove_replaced_depth(&mut self.stale);
        }
    }
}

/// All memory the GPU was seen writing.
struct Written {
    ranges: MemoryRanges,
    /// A bit for each 64 KiB of memory that any of it is in: two words to look at for most textures.
    coarse: Box<[u64]>,
}
impl Default for Written {
    fn default() -> Self {
        Self { ranges: MemoryRanges::default(), coarse: vec![0; (1 << (32 - Self::COARSE_SHIFT)) / 64].into() }
    }
}
impl Written {
    const COARSE_SHIFT: u32 = 16;

    fn clear(&mut self) {
        self.ranges.clear();
        self.coarse.fill(0);
    }
    /// The word and the bit of each piece the range touches.
    fn pieces(range: &MemoryRange) -> impl Iterator<Item = (usize, u64)> + use<> {
        let pieces = if range.is_empty() {
            0..0
        } else {
            range.start.0 >> Self::COARSE_SHIFT..((range.end.0 - 1) >> Self::COARSE_SHIFT) + 1
        };
        pieces.map(|piece| ((piece >> 6) as usize, 1 << (piece & 63)))
    }
    /// As plain bytes: whatever it is written as.
    fn add(&mut self, range: &MemoryRange) {
        for (word, bit) in Self::pieces(range) {
            self.coarse[word] |= bit;
        }
        self.ranges.add(MemoryRange { layout: 0, ..*range });
    }
    fn intersects(&self, range: &MemoryRange) -> bool {
        Self::pieces(range).any(|(word, bit)| self.coarse[word] & bit != 0) && self.ranges.intersects(range)
    }
}

fn is_in(places: &[ShownPlace], range: &MemoryRange) -> bool {
    !range.is_empty() && places.iter().any(|(place, _)| place.overlaps(range))
}
fn note_place(places: &mut Vec<ShownPlace>, place: MemoryRange, frame: u32) {
    if let Some(known) = places.iter_mut().find(|(known, _)| *known == place) {
        known.1 = frame;
    } else if places.len() < MAX_SHOWN_PLACES {
        places.push((place, frame));
    } else if let Some(oldest) = places.iter_mut().min_by_key(|(_, last_frame)| *last_frame) {
        *oldest = (place, frame);
    }
}

#[derive(Default)]
struct State {
    options: Options,
    screens: [FramebufferConfig; 2],
    active: bool,
    right_eye_active: bool,
    run_ahead_active: bool,
    run_ahead_suppressed: bool,
    swapped_top_this_vblank: bool,

    /// Counts frames, for ageing.
    frame: u32,
    /// The steps of the frame under way, of the one before, and of the one before that (for [`FrameLiveness::explain`]).
    current: Vec<Step>,
    previous: Vec<Step>,
    older: Vec<Step>,
    previous_hash: u64,
    too_many_steps: bool,
    previous_too_many_steps: bool,
    /// Whether the last step noted was carried out.
    last_carried_out: bool,

    solver: Solver,
    trust: Trust,
    run_ahead_skip: RunAheadSkip,
    columns: ColumnUseTracker,
    depth_uses: DepthUseTracker,

    /// The last copy, transfer or fill, which the draws after it go with.
    anchor: u64,
    /// The copy or transfer that last put an image in a place for display.
    stretch: u64,
    stretch_began_in_frame: bool,
    /// How often each copy, transfer and fill came up again since then.
    occurrences: Vec<(u64, u32)>,

    written: Written,
    unseen: StaleWatch,
    /// The same for what was left out of frames that Run-Ahead does not show.
    replay: StaleWatch,

    /// Framebuffers that were on display lately, and those of the eye that is not.
    shown_places: Vec<ShownPlace>,
    unseen_places: Vec<ShownPlace>,

    /// Counts everything that changes what a step is made into or what is made of it.
    events: u64,
    memo: DrawMemo,

    seen: KindCounts,
    left_out: KindCounts,
    /// Steps that nothing reads and that go into no image, carried out.
    kept_for_later: KindCounts,
    log: Diagnostics,
}

impl State {
    fn update_active(&mut self) {
        let had_run_ahead = self.run_ahead_active;
        self.right_eye_active = self.options.allowed && self.options.one_eye_only;
        self.run_ahead_active = self.options.run_ahead;
        let wanted = self.right_eye_active || self.run_ahead_active;
        if wanted != self.active {
            self.active = wanted;
            self.forget();
        } else if had_run_ahead && !self.run_ahead_active {
            self.reset_run_ahead_skip();
        }
    }
    fn reset_run_ahead_skip(&mut self) {
        self.replay.clear();
        self.swapped_top_this_vblank = false;
        self.run_ahead_skip.reset();
    }
    fn forget(&mut self) {
        self.current.clear();
        self.previous.clear();
        self.older.clear();
        self.previous_hash = 0;
        self.too_many_steps = false;
        self.start_counting_over();
        self.stretch_began_in_frame = false;
        self.trust.forget();
        self.written.clear();
        self.unseen.clear();
        self.reset_run_ahead_skip();
        self.shown_places.clear();
        self.unseen_places.clear();
        self.columns.clear();
        self.depth_uses.clear();
        self.events += 1;
        self.memo = DrawMemo::default();
        self.solver.reset();
        self.clear_counts();
        self.log.forget_frames();
    }
    fn start_counting_over(&mut self) {
        self.anchor = 0;
        self.stretch = 0;
        self.occurrences.clear();
    }
    fn clear_counts(&mut self) {
        self.seen = [0; 5];
        self.left_out = [0; 5];
        self.kept_for_later = [0; 5];
    }

    /// Whether what a copy, transfer or fill puts there is the image of a screen.
    fn is_image(&self, kind: StepKind, range: &MemoryRange) -> bool {
        if range.is_empty() || kind == StepKind::Draw {
            return false;
        }
        // A game need not say where the image of the other eye goes while it is not asked for.
        let bytes = |range: &MemoryRange| range.end.0 - range.start.0;
        kind == StepKind::Transfer && self.shown_places.iter().any(|(place, _)| bytes(place) == bytes(range))
            || is_in(&self.unseen_places, range)
    }

    /// The key of a copy, transfer or fill, which tells apart the times it comes up since an image was last put in a
    /// place for display. Past [`MAX_OCCURRENCES`] they are one, and count as needed if one of them is.
    fn next_occurrence(&mut self, base: u64) -> u64 {
        let count = match self.occurrences.iter_mut().find(|(key, _)| *key == base) {
            Some((_, count)) => {
                *count = (*count + 1).min(MAX_OCCURRENCES);
                *count
            }
            None => {
                self.occurrences.push((base, 0));
                0
            }
        };
        mix_hash(mix_hash(base, count.into()), self.stretch)
    }

    /// Finishes a step, decides whether it is carried out and notes it.
    fn submit(&mut self, mut step: Step) -> bool {
        self.events += 1;
        let kind = step.kind as usize;
        step.shown = step.shown || is_in(&self.shown_places, &step.writes[0]);
        step.is_image = step.shown || self.is_image(step.kind, &step.writes[0]);

        let mut leave_out = false;
        if self.right_eye_active && !step.shown && !step.always_carried_out {
            let judgement = self.trust.judge(step.key);
            leave_out = judgement.leave_out;
            self.kept_for_later[kind] += u32::from(judgement.kept_for_later);
        }
        let leave_out_of_replay = !leave_out && self.run_ahead_suppressed && self.run_ahead_skip.may_skip(&step);

        self.seen[kind] += 1;
        if leave_out {
            self.left_out[kind] += 1;
            self.unseen.leave_out(&step);
            self.log.note_left_out(&step, MemoryRange::default(), self.frame, self.current.len());
        } else if leave_out_of_replay {
            self.run_ahead_skip.note_skipped(step.kind);
            self.replay.leave_out(&step);
        } else {
            self.carry_out(&step);
        }
        let carried_out = !leave_out && !leave_out_of_replay;
        self.last_carried_out = carried_out;

        // The same step again changes nothing about what is needed.
        if self.current.last().is_some_and(|last| last.key == step.key && last.shown == step.shown) {
            return carried_out;
        }
        if self.current.len() < MAX_STEPS {
            self.current.push(step);
            self.log.note_step(!carried_out);
        } else {
            self.too_many_steps = true;
        }
        carried_out
    }

    /// What a step that is carried out makes of what is stale.
    fn carry_out(&mut self, step: &Step) {
        let shown_now = step.shown && !self.run_ahead_suppressed;
        if let CarriedOut::Mispredicted(read) = self.replay.carry_out(step, shown_now, &self.shown_places) {
            self.replay_mispredicted(reader_name(step.kind), &read);
        }
        match self.unseen.carry_out(step, step.shown, &self.shown_places) {
            CarriedOut::Fine => {}
            CarriedOut::OverStale(read) => self.log.note_left_out(step, read, self.frame, self.current.len()),
            CarriedOut::Mispredicted(read) => self.mispredicted(reader_name(step.kind), &read),
        }
    }
    /// Another rule found the result of the last step to be there already: memory is as if it had been carried out.
    fn note_done(&mut self) {
        if !self.active || self.too_many_steps || !(self.unseen.just_left_out || self.replay.just_left_out) {
            return;
        }
        let Some(step) = self.current.last().cloned() else {
            return;
        };
        self.unseen.restore();
        self.replay.restore();
        self.last_carried_out = true;
        // The C++ does not count this. A draw like this one that comes next, and that no other rule finds done, was
        // then left out without its target becoming stale.
        self.events += 1;
        self.carry_out(&step);
    }

    fn mispredicted(&mut self, reader: &str, range: &MemoryRange) {
        let frames = self.trust.note_mispredicted();
        log::warn!(
            target: "HW.GPU",
            "Work that was left out turned out to be needed: {reader} reads {:08X}-{:08X}. Rendering everything for \
             {frames} frames",
            range.start.0, range.end.0
        );
        self.log_what_was_needed(range);
        self.unseen.stale.clear();
        self.events += 1;
    }
    fn replay_mispredicted(&mut self, reader: &str, range: &MemoryRange) {
        let frames = self.run_ahead_skip.note_mispredicted();
        log::warn!(
            target: "HW.GPU",
            "[RUNAHEAD-GPU] Replay-skipped work was needed: {reader} reads {:08X}-{:08X}. Rendering suppressed frames \
             in full for {frames} frames",
            range.start.0, range.end.0
        );
        self.replay.stale.clear();
        self.events += 1;
    }
    /// The memory is read by something else than a step.
    fn check_read(&mut self, reader: &str, range: &MemoryRange) {
        if self.unseen.stale.intersects(range) {
            self.mispredicted(reader, range);
        }
        if self.replay.stale.intersects(range) {
            self.replay_mispredicted(reader, range);
        }
    }

    fn note_guest_read(&mut self, addr: PAddr, len: u32) {
        if !self.active || len == 0 {
            return;
        }
        let range = MemoryRange::new(addr, PAddr(addr.0.saturating_add(len)), 0);
        self.check_read(reader_name(StepKind::GuestRead), &range);
        if !self.written.intersects(&range) {
            return;
        }
        if let Some(last) = self.current.last() {
            let known = if last.kind == StepKind::GuestRead {
                // The same read again
                last.reads[0].0 == range
            } else {
                // The step under way fetching what it reads, as a texture that is brought in from guest memory: that is
                // noted with the step.
                self.last_carried_out && last.reads.iter().any(|(read, _)| read.overlaps(&range))
            };
            if known {
                return;
            }
        }
        self.events += 1;
        self.seen[StepKind::GuestRead as usize] += 1;
        if self.current.len() >= MAX_STEPS {
            self.too_many_steps = true;
            return;
        }
        self.current.push(Step {
            kind: StepKind::GuestRead,
            key: mix_hash(StepKind::GuestRead as u64, 0),
            reads: vec![(range, None)],
            shown: true,
            is_image: true,
            ..Step::default()
        });
        self.log.note_step(false);
    }

    /// Where a screen gets its image from, and for the top one where the image of the other eye is, if it has one.
    fn screen_places(&self, screen: usize) -> Option<(MemoryRange, Option<MemoryRange>)> {
        let config = &self.screens[screen];
        let rights = [config.address_right1(), config.address_right2()];
        let lefts = [config.address_left1(), config.address_left2()];
        let shows_right = screen == 0 && self.options.shows_right_eye && rights.iter().all(|right| !right.is_null());
        let (shown, other) = if shows_right { (rights, lefts) } else { (lefts, rights) };
        let active = usize::from(config.active_fb() != 0);
        let bytes = config.stride().wrapping_mul(config.height());
        let place = |start: PAddr| {
            Some(MemoryRange::new(start, start.offset(bytes), 0)).filter(|place| !start.is_null() && !place.is_empty())
        };
        let shown = place(shown[active])?;
        let other = place(other[active]).filter(|other| screen == 0 && other.start != shown.start);
        Some((shown, other))
    }

    fn note_vblank(&mut self, presented: bool) {
        if !self.active {
            return;
        }
        self.events += 1;
        for screen in 0..2 {
            let Some((place, other)) = self.screen_places(screen) else {
                continue;
            };
            if presented {
                self.check_read("the display", &place);
            }
            // Games swap between a few framebuffers: what goes into any of them is for display.
            note_place(&mut self.shown_places, place, self.frame);
            if let Some(other) = other {
                note_place(&mut self.unseen_places, other, self.frame);
            }
        }
        let swapped = std::mem::take(&mut self.swapped_top_this_vblank);
        if self.run_ahead_active {
            self.run_ahead_skip.note_vblank(swapped);
        }
    }

    fn look_at_last_frames(&mut self, current_hash: u64) {
        if self.too_many_steps || self.previous_too_many_steps {
            self.trust.reset_streaks();
            self.run_ahead_skip.reset_streaks();
            return;
        }
        if self.previous.is_empty() && self.current.is_empty() {
            return;
        }
        let both = !self.previous.is_empty() && !self.current.is_empty();
        if self.run_ahead_active && both {
            let mut displayed = [MemoryRange::default(); 2];
            for (screen, displayed) in displayed.iter_mut().enumerate() {
                *displayed = self.screen_places(screen).map_or(*displayed, |(place, _)| place);
            }
            self.run_ahead_skip.analyze_frame(self.frame, &self.previous, &self.current, &displayed);
        }
        if !self.right_eye_active {
            return;
        }
        if !Experiment::ExplainUnseenWork.on() {
            self.log.explained = false;
        } else if !self.log.explained && both {
            self.log.explained = true;
            for line in self.explain(&self.previous, &self.current) {
                log::info!(target: "HW.GPU", "Unseen work, {line}");
            }
        }
        let look =
            self.solver.look(&self.previous, self.previous_hash, &self.current, current_hash, &self.shown_places);
        if PROFILING && look.is_none_or(|look| !look.from_cache) {
            self.log.note_difference(&self.previous, &self.current);
        }
        match look {
            Some(look) => self.trust.apply_outcomes(self.frame, look.outcomes),
            None => self.trust.reset_streaks(),
        }
    }

    fn end_frame(&mut self) {
        self.update_active();
        if !self.active {
            return;
        }
        self.swapped_top_this_vblank = true;
        self.frame = self.frame.wrapping_add(1);
        self.events += 1;
        let hash = Solver::hash_steps(&self.current);
        self.look_at_last_frames(hash);

        match self.trust.note_frame_omissions(self.left_out.iter().any(|&count| count != 0)) {
            Some(Leaving::Started) => log::info!(
                target: "HW.GPU", "Leaving out work nobody sees: {} in a frame", self.left_out_text()
            ),
            Some(Leaving::Stopped) => log::info!(target: "HW.GPU", "No work is left out any more"),
            None => {}
        }
        if PROFILING {
            self.log_status();
        }
        self.trust.tick_frame();
        if self.run_ahead_active {
            self.run_ahead_skip.tick_frame();
            if self.frame.is_multiple_of(300) {
                self.log_run_ahead();
            }
        }
        if self.frame.is_multiple_of(256) {
            self.trust.evict_stale(self.frame);
            if self.run_ahead_active {
                self.run_ahead_skip.evict_stale(self.frame);
            }
            for places in [&mut self.shown_places, &mut self.unseen_places] {
                places.retain(|(_, last_frame)| self.frame.wrapping_sub(*last_frame) <= Trust::FORGET_AFTER);
            }
        }

        // current -> previous -> older, whose memory the next frame gets
        std::mem::swap(&mut self.older, &mut self.previous);
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.clear();
        self.previous_hash = hash;
        self.log.end_frame();
        self.previous_too_many_steps = std::mem::take(&mut self.too_many_steps);
        self.last_carried_out = false;
        // Where a frame ends in what a game does is not fixed: a game that is late for a VBlank, or that renders without
        // waiting for them, is somewhere else in its frame each time. Counting from here would name the same work
        // differently from one frame to the next. Only a game that puts nothing in a place for display is.
        if !std::mem::take(&mut self.stretch_began_in_frame) {
            self.start_counting_over();
        }
        self.clear_counts();
    }
}

/// What reads something, if a step does.
fn reader_name(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Draw => "a draw for display",
        StepKind::Copy => "a texture copy for display",
        StepKind::Transfer => "a display transfer to a screen",
        StepKind::Fill => "a memory fill",
        StepKind::GuestRead => "the game",
    }
}
