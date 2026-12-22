// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: which work Run-Ahead can leave out of the frames it does not show.
//!
//! After a rollback Run-Ahead runs a frame again without showing it. Its work must still be done where a later
//! frame reads it: a screen that stands still, motion blur, shadow maps, a buffer cleared only in part, reads by
//! the game. The rest is drawn for nobody, and leaving it out brings 2 or 3 times the GPU work back to 1.
//!
//! - Only for games that draw a new picture every VBlank. In a 30 fps game the frame that is shown may be the
//!   picture of the suppressed one before it.
//! - Only keys that no following frame needed, directly or through other steps, for `REQUIRED_SAFE_FRAMES`.
//! - `frame_liveness` watches the memory that was left out. If anything reads it, `note_mispredicted` turns this
//!   off for a while. That distrust is apart from the one of [`super::Trust`].

use super::KeyMap;
use super::memory_ranges::{MemoryRange, MemoryRanges};
use super::solver::{Step, StepKind};
use super::trust::Distrust;

#[derive(Clone, Copy, Debug, Default)]
struct Verdict {
    safe_streak: u16,
    last_frame: u32,
}

/// What was left out since the last `reset_stats`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkipStats {
    pub skipped_draws: u64,
    pub skipped_fills: u64,
    /// Transfers and copies.
    pub skipped_transfers: u64,
    pub mispredictions: u64,
}

/// `run_ahead_gpu_skip_policy`: which work of a suppressed frame no following frame reads.
#[derive(Debug, Default)]
pub struct RunAheadSkip {
    verdicts: KeyMap<Verdict>,
    live: MemoryRanges,
    /// Keys of the frame that is looked at, and whether any step with it was needed.
    outcomes: KeyMap<bool>,
    full_rate_streak: u32,
    distrust: Distrust,
    skipped_draws: u64,
    stats: SkipStats,
}
impl RunAheadSkip {
    /// VBlanks in a row with a new picture on the top screen, about half a second.
    pub const REQUIRED_FULL_RATE_VBLANKS: u32 = 30;
    /// Frames in a row that must not need a key before it is left out.
    pub const REQUIRED_SAFE_FRAMES: u16 = 15;
    pub const DISTRUST_FRAMES: u32 = Distrust::FRAMES;
    pub const MAX_DISTRUST_DOUBLINGS: u32 = Distrust::MAX_DOUBLINGS;
    pub const CALM_MULTIPLIER: u64 = Distrust::CALM_MULTIPLIER;
    /// Frames without the key before it is forgotten.
    pub const FORGET_AFTER: u32 = 600;
    /// Most keys known. The one not seen for longest makes room.
    pub const MAX_VERDICT_ENTRIES: usize = 2048;
    /// Frames with more steps are not looked at, and nothing is left out after one.
    pub const MAX_STEPS_PER_FRAME: usize = 1024;
    /// Draws left out before the emulation thread may use the short hand-over for suppressed frames, without
    /// draw tracking, copies of vertex pages and the check for rewritten lists.
    pub const MIN_SKIPPED_DRAWS_FOR_HANDOVER_OPT: u64 = 16;

    /// End of a VBlank: whether the game swapped the buffers of the top screen in it.
    pub fn note_vblank(&mut self, swapped_top: bool) {
        self.full_rate_streak = if swapped_top { self.full_rate_streak.saturating_add(1) } else { 0 };
    }
    pub fn is_full_rate(&self) -> bool {
        self.full_rate_streak >= Self::REQUIRED_FULL_RATE_VBLANKS
    }

    /// Learns which keys of `previous` nothing in `current` needs. `displayed`: what is on the screens now.
    pub fn analyze_frame(&mut self, frame: u32, previous: &[Step], current: &[Step], displayed: &[MemoryRange]) {
        let fits = 1..=Self::MAX_STEPS_PER_FRAME;
        if !fits.contains(&previous.len()) || !fits.contains(&current.len()) {
            self.reset_streaks();
            return;
        }
        // Backwards through the current frame, to what it reads of what was there before.
        self.live.clear();
        for range in displayed {
            self.live.add(*range);
        }
        for step in current.iter().rev() {
            Self::go_back_over(step, &mut self.live);
        }
        // Then through the one before. A key is safe only if none of its steps is needed.
        self.outcomes.clear();
        for step in previous.iter().rev() {
            let needed = step.kind == StepKind::GuestRead
                || step.always_carried_out
                || (0..3).any(|buffer| !step.writes[buffer].is_empty() && step.write_is_in(buffer, &self.live));
            if needed {
                Self::go_back_over(step, &mut self.live);
            }
            *self.outcomes.entry(step.key).or_default() |= needed;
        }
        for (&key, &needed) in &self.outcomes {
            if self.verdicts.len() >= Self::MAX_VERDICT_ENTRIES && !self.verdicts.contains_key(&key) {
                let oldest = self.verdicts.iter().min_by_key(|(key, verdict)| (verdict.last_frame, **key));
                if let Some((&oldest, _)) = oldest {
                    self.verdicts.remove(&oldest);
                }
            }
            let verdict = self.verdicts.entry(key).or_default();
            verdict.last_frame = frame;
            verdict.safe_streak = if needed { 0 } else { verdict.safe_streak.saturating_add(1) };
        }
    }
    fn go_back_over(step: &Step, live: &mut MemoryRanges) {
        step.remove_replaced_colour(live);
        if step.follows_rows() {
            step.remove_replaced_depth(live);
        }
        step.add_reads(live);
    }

    /// Whether the step can be left out of a suppressed frame.
    pub fn may_skip(&self, step: &Step) -> bool {
        !step.always_carried_out
            && self.distrust.frames_left == 0
            && self.is_full_rate()
            && self.verdicts.get(&step.key).is_some_and(|verdict| verdict.safe_streak >= Self::REQUIRED_SAFE_FRAMES)
    }
    /// Whether the emulation thread may use the short hand-over for suppressed frames.
    pub fn may_skip_all(&self) -> bool {
        self.is_full_rate()
            && self.distrust.frames_left == 0
            && self.skipped_draws >= Self::MIN_SKIPPED_DRAWS_FOR_HANDOVER_OPT
    }
    pub fn note_skipped(&mut self, kind: StepKind) {
        match kind {
            StepKind::Draw => {
                self.stats.skipped_draws += 1;
                self.skipped_draws += 1;
            }
            StepKind::Fill => self.stats.skipped_fills += 1,
            StepKind::Copy | StepKind::Transfer => self.stats.skipped_transfers += 1,
            StepKind::GuestRead => {}
        }
    }
    /// The display, a step of a shown frame or the game read what was left out. Returns for how many frames
    /// nothing is left out now.
    pub fn note_mispredicted(&mut self) -> u32 {
        self.skipped_draws = 0;
        self.stats.mispredictions += 1;
        self.reset_streaks();
        self.distrust.wrong_guess()
    }
    /// End of a frame.
    pub fn tick_frame(&mut self) {
        self.distrust.tick();
    }
    pub fn evict_stale(&mut self, frame: u32) {
        self.verdicts.retain(|_, verdict| frame.wrapping_sub(verdict.last_frame) <= Self::FORGET_AFTER);
    }
    pub fn reset_streaks(&mut self) {
        for verdict in self.verdicts.values_mut() {
            verdict.safe_streak = 0;
        }
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Frames of distrust left.
    pub fn distrust(&self) -> u32 {
        self.distrust.frames_left
    }
    pub fn full_rate_streak(&self) -> u32 {
        self.full_rate_streak
    }
    pub fn known_count(&self) -> usize {
        self.verdicts.len()
    }
    pub fn stats(&self) -> SkipStats {
        self.stats
    }
    pub fn reset_stats(&mut self) {
        self.stats = SkipStats::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::PAddr;

    const fn range(start: u32, end: u32) -> MemoryRange {
        MemoryRange::new(PAddr(start), PAddr(end), 0)
    }
    const NONE: MemoryRange = range(0, 0);
    const COLOUR: MemoryRange = range(0x1F000000, 0x1F060000);
    const DEPTH: MemoryRange = range(0x1F060000, 0x1F0C0000);
    const TOP0: MemoryRange = range(0x1F100000, 0x1F146500);
    const TOP1: MemoryRange = range(0x1F150000, 0x1F196500);
    const BOTTOM: MemoryRange = range(0x1F200000, 0x1F238400);
    const HISTORY: MemoryRange = range(0x1F300000, 0x1F320000);
    const INTERMEDIATE: MemoryRange = range(0x1F340000, 0x1F360000);

    fn fill(key: u64, target: MemoryRange) -> Step {
        let writes = [target, NONE, NONE];
        Step { key, kind: StepKind::Fill, writes, replaces: true, renews: true, ..Default::default() }
    }
    fn draw(key: u64, colour: MemoryRange, depth: MemoryRange, reads: &[MemoryRange], replaces: bool) -> Step {
        let reads = reads.iter().map(|&read| (read, None)).collect();
        Step { key, writes: [colour, depth, NONE], reads, replaces, ..Default::default() }
    }
    fn transfer(key: u64, source: MemoryRange, target: MemoryRange) -> Step {
        let reads = vec![(source, None)];
        Step { kind: StepKind::Transfer, reads, shown: true, ..fill(key, target) }
    }
    fn full_rate() -> RunAheadSkip {
        let mut policy = RunAheadSkip::default();
        for _ in 0..RunAheadSkip::REQUIRED_FULL_RATE_VBLANKS {
            policy.note_vblank(true);
        }
        policy
    }
    fn skips(policy: &RunAheadSkip, key: u64) -> bool {
        policy.may_skip(&Step { key, ..Default::default() })
    }

    #[test]
    fn full_rate_takes_30_vblanks_in_a_row() {
        let mut policy = RunAheadSkip::default();
        for vblank in 0..120 {
            policy.note_vblank(vblank % 2 == 0);
        }
        assert!(!policy.is_full_rate());
        for _ in 0..29 {
            policy.note_vblank(true);
            assert!(!policy.is_full_rate());
        }
        policy.note_vblank(true);
        assert!(policy.is_full_rate());
    }

    #[test]
    fn leaves_out_only_what_no_later_frame_reads() {
        let mut policy = full_rate();
        let frame = |transfer_key, top| {
            vec![
                fill(101, COLOUR),
                fill(102, DEPTH),
                draw(103, COLOUR, DEPTH, &[COLOUR, DEPTH], false),
                transfer(transfer_key, COLOUR, top),
            ]
        };
        let even = frame(104, TOP0);
        let odd = frame(105, TOP1);
        let mut with_bottom = even.clone();
        with_bottom.push(draw(201, BOTTOM, NONE, &[], true));

        let mut number = 0;
        for index in 0..30 {
            number += 1;
            if index % 2 == 0 {
                policy.analyze_frame(number, &with_bottom, &odd, &[TOP1, BOTTOM]);
            } else {
                policy.analyze_frame(number, &odd, &even, &[TOP0, BOTTOM]);
            }
            // The transfers alternate, so they need twice as long
            assert_eq!(skips(&policy, 103), index >= 14);
        }
        for key in 101..=105 {
            assert!(skips(&policy, key), "{key}");
        }
        assert!(!skips(&policy, 201), "the bottom screen stands still and is on display");
        assert!(!policy.may_skip(&Step { key: 103, always_carried_out: true, ..Default::default() }));

        // What the next frame reads, and what that was made from
        let before = [
            draw(301, INTERMEDIATE, NONE, &[], true),
            draw(302, HISTORY, NONE, &[INTERMEDIATE], true),
            fill(101, COLOUR),
            draw(103, COLOUR, NONE, &[COLOUR], false),
            transfer(104, COLOUR, TOP0),
        ];
        let after =
            [fill(101, COLOUR), draw(103, COLOUR, NONE, &[COLOUR, HISTORY], false), transfer(105, COLOUR, TOP1)];
        for _ in 0..17 {
            number += 1;
            policy.analyze_frame(number, &before, &after, &[TOP1, BOTTOM]);
        }
        assert!(!skips(&policy, 301) && !skips(&policy, 302));
        assert!(skips(&policy, 103));

        // The game reads the picture of the frame before
        let mut with_read = odd.clone();
        let reads = vec![(TOP0, None)];
        with_read.insert(0, Step { key: 999, kind: StepKind::GuestRead, reads, ..Default::default() });
        policy.analyze_frame(number + 1, &even, &with_read, &[TOP1, BOTTOM]);
        assert!(!skips(&policy, 104) && !skips(&policy, 103));
    }

    #[test]
    fn distrust_room_and_the_short_hand_over() {
        let mut policy = full_rate();
        assert_eq!([(); 3].map(|()| policy.note_mispredicted()), [150, 300, 600]);
        for _ in 0..10 {
            policy.note_mispredicted();
        }
        assert_eq!(policy.distrust(), 4800);
        for _ in 0..4800 * 8 {
            policy.tick_frame();
        }
        assert_eq!(policy.distrust(), 0);
        assert_eq!(policy.note_mispredicted(), 150);

        let mut policy = full_rate();
        let target = range(0x1F000000, 0x1F001000);
        let rounds = RunAheadSkip::MAX_VERDICT_ENTRIES as u32 + 50;
        for index in 1..=rounds {
            policy.analyze_frame(index, &[fill(index.into(), target)], &[fill(999_999, target)], &[]);
        }
        assert_eq!(policy.known_count(), RunAheadSkip::MAX_VERDICT_ENTRIES);
        assert!(!policy.verdicts.contains_key(&50) && policy.verdicts.contains_key(&51), "the oldest make room");
        policy.evict_stale(rounds + RunAheadSkip::FORGET_AFTER);
        assert_eq!(policy.known_count(), 1);
        policy.evict_stale(rounds + RunAheadSkip::FORGET_AFTER + 1);
        assert_eq!(policy.known_count(), 0);

        for _ in 0..15 {
            policy.note_skipped(StepKind::Draw);
        }
        assert!(!policy.may_skip_all());
        policy.note_skipped(StepKind::Draw);
        assert!(policy.may_skip_all());
        policy.note_vblank(false);
        assert!(!policy.may_skip_all());
        for _ in 0..30 {
            policy.note_vblank(true);
        }
        assert!(policy.may_skip_all());
        policy.note_mispredicted();
        assert!(!policy.may_skip_all());

        policy.reset_stats();
        for kind in [StepKind::Draw, StepKind::Fill, StepKind::Transfer, StepKind::Copy, StepKind::GuestRead] {
            policy.note_skipped(kind);
        }
        let expected = SkipStats { skipped_draws: 1, skipped_fills: 1, skipped_transfers: 2, mispredictions: 0 };
        assert_eq!(policy.stats(), expected);
        policy.reset();
        assert!(!policy.is_full_rate() && !policy.may_skip_all());
        assert_eq!((policy.distrust(), policy.known_count(), policy.stats()), (0, 0, SkipStats::default()));
    }

    #[test]
    fn a_frame_with_too_many_steps_starts_over() {
        let mut policy = full_rate();
        let step = fill(1, COLOUR);
        for frame in 0..15 {
            policy.analyze_frame(frame, std::slice::from_ref(&step), std::slice::from_ref(&step), &[TOP0]);
        }
        assert!(skips(&policy, 1));
        policy.analyze_frame(15, std::slice::from_ref(&step), &vec![step.clone(); 1025], &[TOP0]);
        assert!(!skips(&policy, 1));
    }
}
