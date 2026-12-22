// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-liveness`: when a kind of work has been unneeded for long enough to leave it out.

use super::KeyMap;
use super::solver::Outcome;

/// Frames in which everything is carried out after a wrong guess, more of them for guesses in a row.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Distrust {
    pub frames_left: u32,
    doublings: u32,
    last: u32,
    since_wrong_guess: u64,
}
impl Distrust {
    /// Kid Icarus: 600 lost 180 s over 4 scene changes. 150 bounds the cost and still catches repeated ones.
    pub const FRAMES: u32 = 150;
    /// 150 * 2^5 = 4800 frames.
    pub const MAX_DOUBLINGS: u32 = 5;
    /// This many times the last distrust without a wrong guess, and the next one starts from `FRAMES` again.
    pub const CALM_MULTIPLIER: u64 = 8;

    pub fn wrong_guess(&mut self) -> u32 {
        if self.since_wrong_guess >= u64::from(self.last) * Self::CALM_MULTIPLIER {
            self.doublings = 0;
        }
        self.frames_left = Self::FRAMES << self.doublings.min(Self::MAX_DOUBLINGS);
        self.doublings += 1;
        self.last = self.frames_left;
        self.since_wrong_guess = 0;
        self.frames_left
    }
    pub fn tick(&mut self) {
        self.frames_left = self.frames_left.saturating_sub(1);
        self.since_wrong_guess = self.since_wrong_guess.saturating_add(1);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Verdict {
    unneeded_streak: u16,
    last_frame: u32,
    kept_for_later: bool,
}

/// What is known of a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Judgement {
    pub leave_out: bool,
    /// In the last look it was kept only because a later frame may read it.
    pub kept_for_later: bool,
}

/// Leaving work out started or stopped, for good enough to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leaving {
    Started,
    Stopped,
}

/// How long a key must have been unneeded before it is left out, and what it costs to be wrong.
#[derive(Debug, Default)]
pub struct Trust {
    verdicts: KeyMap<Verdict>,
    distrust: Distrust,
    wrong_guesses: u32,
    leaving_out: bool,
    leaving_out_changing: u32,
}
impl Trust {
    /// Looks in a row that find a key unneeded before it is left out.
    pub const REQUIRED_UNNEEDED: u16 = 30;
    pub const DISTRUST_FRAMES: u32 = Distrust::FRAMES;
    pub const MAX_DISTRUST_DOUBLINGS: u32 = Distrust::MAX_DOUBLINGS;
    pub const CALM_MULTIPLIER: u64 = Distrust::CALM_MULTIPLIER;
    /// Frames without the key before it is forgotten.
    pub const FORGET_AFTER: u32 = 600;
    /// Frames a change must last before `note_frame_omissions` tells of it.
    pub const CHANGE_HELD_FOR: u32 = 60;

    /// Whether the key was unneeded for long enough, distrust or not.
    pub fn has_reached_unneeded(&self, key: u64) -> bool {
        self.verdicts.get(&key).is_some_and(|verdict| verdict.unneeded_streak >= Self::REQUIRED_UNNEEDED)
    }
    pub fn judge(&self, key: u64) -> Judgement {
        self.verdicts.get(&key).map_or_else(Judgement::default, |verdict| Judgement {
            leave_out: self.distrust.frames_left == 0 && verdict.unneeded_streak >= Self::REQUIRED_UNNEEDED,
            kept_for_later: verdict.kept_for_later,
        })
    }
    /// Takes over what a look that settled found.
    pub fn apply_outcomes(&mut self, frame: u32, outcomes: &[Outcome]) {
        for outcome in outcomes {
            let verdict = self.verdicts.entry(outcome.key).or_default();
            verdict.last_frame = frame;
            verdict.kept_for_later = outcome.kept_for_later;
            verdict.unneeded_streak = if outcome.needed { 0 } else { verdict.unneeded_streak.saturating_add(1) };
        }
    }
    /// For a frame with too many steps, or a look that did not settle.
    pub fn reset_streaks(&mut self) {
        for verdict in self.verdicts.values_mut() {
            verdict.unneeded_streak = 0;
        }
    }
    /// Something left out was needed after all. Returns for how many frames nothing is left out now.
    pub fn note_mispredicted(&mut self) -> u32 {
        self.wrong_guesses += 1;
        self.reset_streaks();
        self.distrust.wrong_guess()
    }
    /// Whether the frame that just ended left anything out. Tells of a change once it has lasted.
    pub fn note_frame_omissions(&mut self, any_left_out: bool) -> Option<Leaving> {
        if any_left_out == self.leaving_out {
            self.leaving_out_changing = self.leaving_out_changing.saturating_sub(1);
            return None;
        }
        self.leaving_out_changing += 1;
        if self.leaving_out_changing < Self::CHANGE_HELD_FOR {
            return None;
        }
        self.leaving_out_changing = 0;
        self.leaving_out = any_left_out;
        Some(if any_left_out { Leaving::Started } else { Leaving::Stopped })
    }
    /// End of a frame.
    pub fn tick_frame(&mut self) {
        self.distrust.tick();
    }
    pub fn evict_stale(&mut self, frame: u32) {
        self.verdicts.retain(|_, verdict| frame.wrapping_sub(verdict.last_frame) <= Self::FORGET_AFTER);
    }
    /// The rule was switched off or on: what was learned goes, how often it was wrong stays.
    pub fn forget(&mut self) {
        self.verdicts.clear();
        self.distrust.frames_left = 0;
        self.leaving_out = false;
        self.leaving_out_changing = 0;
    }
    /// As new, but for the count of wrong guesses.
    pub fn reset(&mut self) {
        self.forget();
        self.distrust = Distrust::default();
    }

    /// Frames of distrust left.
    pub fn distrust(&self) -> u32 {
        self.distrust.frames_left
    }
    pub fn wrong_guesses(&self) -> u32 {
        self.wrong_guesses
    }
    pub fn known_count(&self) -> usize {
        self.verdicts.len()
    }
    pub fn leaving_out(&self) -> bool {
        self.leaving_out
    }

    /// [`Self::apply_outcomes`] for one key.
    pub fn note(&mut self, key: u64, unseen: bool, frame: u64) {
        self.apply_outcomes(frame as u32, &[Outcome { key, needed: !unseen, kept_for_later: false }]);
    }
    /// [`Self::judge`] without the reason.
    pub fn may_leave_out(&self, key: u64, _frame: u64) -> bool {
        self.judge(key).leave_out
    }
    /// [`Self::note_mispredicted`]: one wrong key is a reason to distrust all of them.
    pub fn was_wrong(&mut self, _key: u64, _frame: u64) {
        self.note_mispredicted();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streak_distrust_calm_hysteresis_and_expiry() {
        let mut trust = Trust::default();
        let unneeded = [Outcome { key: 42, needed: false, kept_for_later: false }];
        let required = u32::from(Trust::REQUIRED_UNNEEDED);
        for frame in 1..required {
            trust.apply_outcomes(frame, &unneeded);
            assert!(!trust.judge(42).leave_out);
        }
        trust.apply_outcomes(required, &unneeded);
        assert_eq!(trust.judge(42), Judgement { leave_out: true, kept_for_later: false });

        assert_eq!(trust.note_mispredicted(), 150);
        assert_eq!(trust.wrong_guesses(), 1);
        assert!(!trust.judge(42).leave_out);
        assert_eq!(trust.note_mispredicted(), 300);
        assert_eq!(trust.wrong_guesses(), 2);

        // One frame short of calm the doubling goes on; at it, it starts over.
        for _ in 0..300 * 8 - 1 {
            trust.tick_frame();
        }
        assert_eq!(trust.distrust(), 0);
        assert_eq!(trust.note_mispredicted(), 600);
        for _ in 0..600 * 8 {
            trust.tick_frame();
        }
        assert_eq!(trust.note_mispredicted(), 150);

        for _ in 1..Trust::CHANGE_HELD_FOR {
            assert_eq!(trust.note_frame_omissions(true), None);
        }
        assert_eq!(trust.note_frame_omissions(true), Some(Leaving::Started));
        assert!(trust.leaving_out());

        trust.evict_stale(required + Trust::FORGET_AFTER);
        assert_eq!(trust.known_count(), 1);
        trust.evict_stale(required + Trust::FORGET_AFTER + 1);
        assert_eq!(trust.known_count(), 0);
    }

    #[test]
    fn distrust_holds_what_was_learned_back() {
        let mut trust = Trust::default();
        trust.was_wrong(7, 0);
        for frame in 0..149 {
            trust.note(7, true, frame);
            trust.tick_frame();
        }
        assert!(trust.has_reached_unneeded(7) && !trust.may_leave_out(7, 149));
        trust.tick_frame();
        assert!(trust.may_leave_out(7, 150));
        trust.note(7, false, 151);
        assert!(!trust.may_leave_out(7, 151));
        trust.forget();
        // The doubling outlives it
        assert_eq!(trust.note_mispredicted(), 300);
        trust.reset();
        assert_eq!(trust.note_mispredicted(), 150);
        assert_eq!(trust.wrong_guesses(), 3);
    }
}
