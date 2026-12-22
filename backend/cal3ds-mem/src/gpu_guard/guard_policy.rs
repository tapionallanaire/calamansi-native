// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/memory/guard_policy.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-gpu-guard`: thresholds and predictions of the guard, apart from its locks and marks.

/// Most volatile pages at one time.
pub(crate) const MAX_VOLATILE_PAGES: usize = 1024;
/// VBlanks between checks of whether a volatile page has gone quiet. (Resident Evil: Revelations copied
/// 1.9 to 9 MB a VBlank after room loads before quiet pages were armed again.)
pub(crate) const LOOK_EVERY: u64 = 16;
/// Most quiet looks in a row before a page that went volatile again and again is armed again.
pub(crate) const MOST_LOOKS: u32 = 64;
/// Quiet VBlanks after which one look is enough again.
pub(crate) const CALM_AFTER: u64 = 900;
/// VBlanks without the decoder reading a volatile page's copy before it is forgotten. (Kid Icarus:
/// Uprising left 192 of 387 pages unused after a state was loaded.)
pub(crate) const FORGET_AFTER: u64 = 900;
/// VBlanks for which a page read without a copy is copied for every list.
pub(crate) const ALWAYS_COPIED_FOR: u64 = 600;
/// Lists after which it is judged whether following draws pays.
pub(crate) const FOLLOW_WINDOW: u32 = 64;
/// Draws that following may cost for each page left uncopied.
pub(crate) const DRAWS_A_PAGE: u64 = 4;
/// VBlanks of the first pause of following, and of the longest.
pub(crate) const FOLLOW_PAUSE_FIRST: u64 = 300;
pub(crate) const FOLLOW_PAUSE_MOST: u64 = 1800;
/// VBlanks after which pages the GPU writes are noted anew, so that stale ones can go back to the game.
pub(crate) const WRITTEN_NOTED_EVERY: u64 = 120;
/// VBlanks without a GPU write after which a page the game writes is the game's again.
pub(crate) const WRITTEN_FOR: u64 = 240;

/// Quiet looks that a page needs which was armed again and then written again.
pub(crate) fn looks_needed_on_repromotion(previous: u8, quiet_vblanks: u64) -> u32 {
    if quiet_vblanks > CALM_AFTER { 1 } else { (u32::from(previous) * 2).min(MOST_LOOKS) }
}

pub(crate) fn should_give_back_written(age_vblanks: u64) -> bool {
    age_vblanks > WRITTEN_FOR
}

/// Whether to follow the draws of a list, to copy only the pages they read. Following costs something for
/// every draw and saves something for every page left uncopied; where it loses it is paused, longer each
/// time.
#[derive(Debug)]
pub(crate) struct FollowPolicy {
    lists: u32,
    draws: u64,
    saved: u64,
    pause: u64,
    paused_until: u64,
}

impl Default for FollowPolicy {
    fn default() -> Self {
        Self { lists: 0, draws: 0, saved: 0, pause: FOLLOW_PAUSE_FIRST, paused_until: 0 }
    }
}

impl FollowPolicy {
    pub fn is_active(&self, vblank: u64) -> bool {
        vblank >= self.paused_until
    }

    pub fn note_saved_copy(&mut self) {
        self.saved += 1;
    }

    /// Once for each list that was followed.
    pub fn note_draws(&mut self, draws: u32, vblank: u64) {
        self.draws += u64::from(draws);
        self.lists += 1;
        if self.lists < FOLLOW_WINDOW {
            return;
        }
        if self.saved * DRAWS_A_PAGE < self.draws {
            self.paused_until = vblank + self.pause;
            self.pause = (self.pause * 2).min(FOLLOW_PAUSE_MOST);
        } else {
            self.pause = FOLLOW_PAUSE_FIRST;
        }
        self.draws = 0;
        self.saved = 0;
        self.lists = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repromotion_doubles_and_calms_down() {
        assert_eq!(looks_needed_on_repromotion(1, 10), 2);
        assert_eq!(looks_needed_on_repromotion(32, 10), MOST_LOOKS);
        assert_eq!(looks_needed_on_repromotion(64, 10), MOST_LOOKS);
        assert_eq!(looks_needed_on_repromotion(64, CALM_AFTER), MOST_LOOKS);
        assert_eq!(looks_needed_on_repromotion(64, CALM_AFTER + 1), 1);
        assert!(!should_give_back_written(WRITTEN_FOR));
        assert!(should_give_back_written(WRITTEN_FOR + 1));
    }

    #[test]
    fn unprofitable_windows_pause_longer_each_time() {
        let mut policy = FollowPolicy::default();
        assert!(policy.is_active(0));
        let window = |policy: &mut FollowPolicy, draws, saved, vblank| {
            for _ in 0..FOLLOW_WINDOW {
                (0..saved).for_each(|_| policy.note_saved_copy());
                policy.note_draws(draws, vblank);
            }
        };
        window(&mut policy, 10, 0, 100);
        assert!(!policy.is_active(100 + FOLLOW_PAUSE_FIRST - 1));
        assert!(policy.is_active(100 + FOLLOW_PAUSE_FIRST));
        for (vblank, pause) in [(500, 600), (2000, 1200), (4000, 1800), (6000, 1800)] {
            window(&mut policy, 10, 0, vblank);
            assert_eq!(policy.paused_until, vblank + pause);
        }
        // Breaking even is enough, and the next pause is the first one again.
        window(&mut policy, 4, 1, 9000);
        assert!(policy.is_active(9000));
        window(&mut policy, 5, 1, 9000);
        assert_eq!(policy.paused_until, 9000 + FOLLOW_PAUSE_FIRST);
    }
}
