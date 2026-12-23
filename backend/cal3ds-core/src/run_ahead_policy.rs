// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/heuristics/run_ahead_policy.h. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-run-ahead`: Run-Ahead: input policy, RAM undo log, checkpoints and controller.
//!
//! Whether to run ahead, and what to do at a frame boundary. Pure: tests feed it frames.
//!
//! The frame that is shown is one of the future, played with the input of now. If the input is still the same at the
//! next frame, which it is in 85 to 95 % of them, that frame was right and stays: no extra work. Otherwise memory and
//! state go back, the real frame is played unseen with the real input, and one or two are played ahead again.
//!
//! Small movements of a stick or a pen do not count as input, a device that is too slow gets one frame instead of two
//! or none, and the frame pacing hears how much time a rollback needs.

/// Games show their input after one or two frames. Beyond that a wrong guess is seen as a jump, and a rollback does not
/// fit in the time of a frame.
pub const MAX_FRAMES: u32 = 2;

/// Step of a stick's axis, of 154, that counts as a change: sensors move by 1 or 2 at rest.
const ANALOG_STEP: i16 = 3;
/// Below this an axis counts as centred.
const ANALOG_DEADZONE: i16 = 6;
/// Pixels that a resting pen may move.
const TOUCH_TOLERANCE: u16 = 2;

/// Share of the frame's time, in percent, beyond which a frame counts as too slow. A rollback of 14 to 16 ms at 60 Hz
/// still fits.
const OVERLOAD_PCT: i64 = 96;
/// Slow frames in a row until something is done: one scene change or shader is no reason.
const OVERLOAD_FRAMES: u32 = 6;
/// Frames without Run-Ahead after that.
const OVERLOAD_COOLDOWN: u32 = 90;
/// A frame has to be this fast when a waiting time ends, or it goes on for half as long again.
const RECOVERY_PCT: i64 = 60;

/// What a rollback takes until one was measured: memory, the real frame, checkpoint and the frame ahead.
const ROLLBACK_SEED_US: [i64; 2] = [11_500, 13_500];
/// Room on top of what was measured, for the pacing to wake up early enough.
const ROLLBACK_MARGIN_US: i64 = 1_500;
/// At most this much of a frame is kept free for a rollback, so that at least 1.3 ms are left to sleep in at 60 Hz.
const ROLLBACK_BUDGET_PCT: i64 = 92;
/// What was measured goes down by 1/32 with each faster rollback, to not move the time of waking up in jumps.
const ROLLBACK_DECAY_SHIFT: u32 = 5;
/// Frames before the first one ahead in which the pacing keeps that room already.
const PREWARM_FRAMES: u32 = 1;

/// Frames, 3 s, at one frame ahead after two were too much.
const STEP_DOWN_COOLDOWN: u32 = 180;
/// The time doubles each time it happens again, up to 24 s: a scene at the limit settles at one frame.
const MAX_BACKOFF: u32 = 3;
/// Frames, 10 s, at full depth after which it starts at 3 s again.
const BACKOFF_RESET: u32 = 600;
/// With a rollback of one frame slower than this, two would be too much at once.
const STEP_UP_ROLLBACK_PCT: i64 = 75;

/// Frames, 3 s, after a rollback in which the scheduler of the device is told of more work than there is: it would
/// slow the core down between two movements of a stick.
const FLOOR_HOLD: u32 = 180;
/// Only if a rollback takes more than this. Lighter games need no higher clock.
const FLOOR_TRIGGER_PCT: i64 = 65;
const FLOOR_MAX_PCT: i64 = 78;

/// Rollbacks in a row from which on the checkpoint between the two frames is left out: as long as the input changes it
/// is not used, and takes 2.3 ms.
const DEFER_AFTER: u32 = 2;

/// Two values that count as the same input give the same replay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputSnapshot {
    pub buttons: u32,
    pub circle: (i16, i16),
    pub c_stick: (i16, i16),
    pub touch: Option<(u16, u16)>,
}

impl InputSnapshot {
    /// Whether the difference is one that a game is to see.
    pub fn differs_from(&self, other: &Self) -> bool {
        let axis = |value: i16| if value.unsigned_abs() < ANALOG_DEADZONE as u16 { 0 } else { value / ANALOG_STEP };
        let stick = |(x, y)| (axis(x), axis(y));
        let far = |a: u16, b: u16| a.abs_diff(b) > TOUCH_TOLERANCE;
        self.buttons != other.buttons
            || stick(self.circle) != stick(other.circle)
            || stick(self.c_stick) != stick(other.c_stick)
            || match (self.touch, other.touch) {
                (Some(a), Some(b)) => far(a.0, b.0) || far(a.1, b.1),
                (a, b) => a.is_some() != b.is_some(),
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Action {
    /// Plays on as without Run-Ahead.
    #[default]
    Bypass,
    /// The same, after frames were played ahead: they are taken back, if one was aborted, or kept.
    DisengageAndBypass,
    /// Takes a checkpoint and plays the first frame ahead.
    Prime,
    /// The oldest frame was right. Takes a checkpoint and plays one more ahead.
    CommitAndStep,
    /// Goes back to the oldest checkpoint, plays the real frame unseen, and from there ahead again.
    RollbackAndReplay,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInput {
    /// 0 is off. More than [`MAX_FRAMES`] count as that.
    pub configured_frames: u32,
    /// Everything that the game uses can be taken back.
    pub eligible: bool,
    /// The last frame ahead did something that cannot, or wrote too much memory.
    pub aborted: bool,
    pub input: InputSnapshot,
    /// Of the last interval, checkpoints and rollbacks included.
    pub last_work_us: i64,
    pub frame_budget_us: i64,
    /// The last two frames ahead have one checkpoint between them, see [`Decision::defer_intermediate`].
    pub intermediate_deferred: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub input_changed: bool,
    pub auto_disengaged: bool,
    /// Frames to be ahead.
    pub depth: u32,
    /// Leave out the checkpoint between the two frames ahead. They are taken back together then.
    pub defer_intermediate: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub primed: u64,
    pub committed: u64,
    pub rolled_back: u64,
    pub aborted: u64,
    pub overloads: u64,
    pub step_downs: u64,
    pub deferred: u64,
}

pub struct RunAheadPolicy {
    /// Frames ahead, 0 while there are none.
    depth: u32,
    configured: u32,
    /// The input that the frames ahead were played with.
    input: InputSnapshot,
    /// What the pacing keeps free counts for this depth before the first frame ahead.
    prewarm_depth: u32,
    prewarmed: u32,

    slow_frames: u32,
    cooldown: u32,
    step_down_cooldown: u32,
    backoff: u32,
    frames_at_full_depth: u32,

    /// The work of the next interval is that of a rollback.
    rolling_back: bool,
    rollbacks_in_a_row: u32,
    frames_since_rollback: u32,
    rollback_us: i64,

    floor_frames: u32,
    floor_us: i64,
    /// For [`Self::work_floor_us`].
    budget_us: i64,
    stats: Stats,
}

impl Default for RunAheadPolicy {
    fn default() -> Self {
        Self {
            depth: 0,
            configured: 0,
            input: InputSnapshot::default(),
            prewarm_depth: 0,
            prewarmed: 0,
            slow_frames: 0,
            cooldown: 0,
            step_down_cooldown: 0,
            backoff: 0,
            frames_at_full_depth: 0,
            rolling_back: false,
            rollbacks_in_a_row: 0,
            // Long ago.
            frames_since_rollback: STEP_DOWN_COOLDOWN,
            rollback_us: 0,
            floor_frames: 0,
            floor_us: 0,
            budget_us: 0,
            stats: Stats::default(),
        }
    }
}

/// Up at once, down slowly.
fn follow_peak(peak: &mut i64, value: i64) {
    *peak = if value >= *peak { value } else { *peak - ((*peak - value) >> ROLLBACK_DECAY_SHIFT) };
}

impl RunAheadPolicy {
    pub fn decide(&mut self, frame: &FrameInput) -> Decision {
        let wanted = frame.configured_frames.min(MAX_FRAMES);
        self.budget_us = frame.frame_budget_us;
        self.learn_rollback_work(wanted, frame.last_work_us);
        if frame.frame_budget_us > 0 && frame.last_work_us > 0 {
            self.watch_load(wanted, frame.last_work_us, frame.frame_budget_us);
        }

        if wanted <= 1 {
            (self.step_down_cooldown, self.backoff, self.frames_at_full_depth) = (0, 0, 0);
        } else if self.depth >= wanted && self.step_down_cooldown == 0 {
            self.frames_at_full_depth = (self.frames_at_full_depth + 1).min(BACKOFF_RESET);
            if self.frames_at_full_depth == BACKOFF_RESET {
                self.backoff = 0;
            }
        }
        let wanted = if self.step_down_cooldown > 0 { wanted.min(1) } else { wanted };
        let auto_disengaged = self.cooldown > 0;

        if wanted == 0 || !frame.eligible || auto_disengaged {
            // At the last frame of the waiting time the pacing makes room already.
            let soon = frame.eligible && auto_disengaged && self.cooldown <= PREWARM_FRAMES;
            let (was_ahead, input) = (self.is_speculating(), self.input);
            self.disengage();
            self.prewarm_depth = if soon { wanted } else { 0 };
            return if was_ahead {
                Decision {
                    action: Action::DisengageAndBypass,
                    input_changed: input.differs_from(&frame.input),
                    auto_disengaged,
                    ..Decision::default()
                }
            } else {
                Decision { auto_disengaged, ..Decision::default() }
            };
        }

        if !self.is_speculating() {
            if self.prewarmed < PREWARM_FRAMES {
                self.prewarmed += 1;
                self.prewarm_depth = wanted;
                return Decision::default();
            }
            self.disengage();
            // One frame first, also for two: more than one frame in the time of one would be a jump, and leave more
            // sound than time. The second one comes with the next calm frame.
            self.depth = 1;
            self.input = frame.input;
            self.stats.primed += 1;
            return Decision { action: Action::Prime, depth: 1, ..Decision::default() };
        }

        // Down at once, up with the next calm frame.
        if wanted < self.depth {
            self.depth = wanted;
            self.rollback_us = 0;
        }
        let input_changed = self.input.differs_from(&frame.input);
        self.input = frame.input;

        if frame.aborted {
            self.stats.aborted += 1;
            self.rollbacks_in_a_row = 0;
            return self.roll_back(input_changed, false);
        }
        if input_changed {
            self.stats.rolled_back += 1;
            self.rollbacks_in_a_row = self.rollbacks_in_a_row.saturating_add(1);
            let defer = self.depth >= 2 && self.rollbacks_in_a_row >= DEFER_AFTER;
            self.stats.deferred += u64::from(defer);
            return self.roll_back(true, defer);
        }
        self.rollbacks_in_a_row = 0;
        if frame.intermediate_deferred {
            // The input has come to rest: once more, to have both checkpoints again.
            self.stats.rolled_back += 1;
            return self.roll_back(false, false);
        }
        self.frames_since_rollback = self.frames_since_rollback.saturating_add(1);
        if wanted > self.depth {
            self.depth += 1;
            self.rollback_us = 0;
            self.frames_at_full_depth = 0;
        }
        self.stats.committed += 1;
        Decision { action: Action::CommitAndStep, depth: self.depth, ..Decision::default() }
    }

    fn roll_back(&mut self, input_changed: bool, defer_intermediate: bool) -> Decision {
        self.frames_since_rollback = 0;
        self.rolling_back = true;
        Decision {
            action: Action::RollbackAndReplay,
            input_changed,
            auto_disengaged: false,
            depth: self.depth,
            defer_intermediate,
        }
    }

    fn learn_rollback_work(&mut self, wanted: u32, work_us: i64) {
        if std::mem::take(&mut self.rolling_back) && self.is_speculating() && work_us > 0 {
            follow_peak(&mut self.rollback_us, work_us);
            if wanted >= 2 {
                follow_peak(&mut self.floor_us, work_us);
                self.floor_frames = FLOOR_HOLD;
            }
        }
        self.configured = wanted;
        self.floor_frames = if wanted < 2 { 0 } else { self.floor_frames.saturating_sub(1) };
        if self.floor_frames == 0 {
            self.floor_us = 0;
        }
    }

    /// Fewer frames, or none for a while, if the device is too slow.
    fn watch_load(&mut self, wanted: u32, work_us: i64, budget_us: i64) {
        let is_over = |percent: i64| work_us > budget_us * percent / 100;
        let is_slow = self.is_speculating() && is_over(OVERLOAD_PCT);

        if self.cooldown > 0 {
            self.cooldown -= 1;
            if self.cooldown == 0 && is_over(RECOVERY_PCT) {
                self.cooldown = OVERLOAD_COOLDOWN / 2;
            }
            return;
        }
        let stepped_down = self.step_down_cooldown > 0;
        if stepped_down {
            self.step_down_cooldown = if wanted <= 1 { 0 } else { self.step_down_cooldown - 1 };
            let is_rollback_heavy = self.frames_since_rollback < STEP_DOWN_COOLDOWN
                && self.rollback_us > budget_us * STEP_UP_ROLLBACK_PCT / 100;
            if wanted > 1 && self.step_down_cooldown == 0 && (is_over(RECOVERY_PCT) || is_rollback_heavy) {
                self.step_down_cooldown = STEP_DOWN_COOLDOWN / 2;
            }
        }
        self.slow_frames = if is_slow { self.slow_frames + 1 } else { 0 };
        if self.slow_frames < OVERLOAD_FRAMES {
            return;
        }
        self.slow_frames = 0;
        if self.depth > 1 && !stepped_down {
            self.step_down_cooldown = STEP_DOWN_COOLDOWN << self.backoff;
            self.backoff = (self.backoff + 1).min(MAX_BACKOFF);
            self.frames_at_full_depth = 0;
            self.stats.step_downs += 1;
        } else {
            self.cooldown = OVERLOAD_COOLDOWN;
            self.step_down_cooldown = 0;
            self.stats.overloads += 1;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
    /// The caller has stopped by himself. Waiting times and counts stay.
    pub fn disengage(&mut self) {
        self.depth = 0;
        self.rollbacks_in_a_row = 0;
        (self.prewarmed, self.prewarm_depth) = (0, 0);
        self.rolling_back = false;
        self.rollback_us = 0;
        (self.floor_frames, self.floor_us) = (0, 0);
        self.frames_since_rollback = STEP_DOWN_COOLDOWN;
    }
    /// The frames ahead are played with this instead of what [`Self::decide`] was given.
    pub fn set_input(&mut self, input: InputSnapshot) {
        self.input = input;
    }

    pub fn is_speculating(&self) -> bool {
        self.depth > 0
    }
    /// Frames ahead.
    pub fn depth(&self) -> u32 {
        self.depth
    }
    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Time that the frame pacing is to keep free for the emulation, so that a rollback is done before the image is due.
    /// 0 without Run-Ahead.
    pub fn work_budget_us(&self, frame_budget_us: i64) -> i64 {
        let depth = if self.is_speculating() { self.depth } else { self.prewarm_depth };
        if depth == 0 || frame_budget_us <= 0 {
            return 0;
        }
        // Nothing was measured while there is no frame ahead.
        let work = ROLLBACK_SEED_US[depth as usize - 1].max(self.rollback_us);
        (work + ROLLBACK_MARGIN_US).min(frame_budget_us * ROLLBACK_BUDGET_PCT / 100)
    }
    /// Smallest work time to tell the scheduler of the device, so that a rollback finds the cores fast.
    pub fn work_floor_us(&self) -> i64 {
        let of_budget = |percent: i64| self.budget_us * percent / 100;
        if !self.is_speculating()
            || self.configured < 2
            || self.budget_us <= 0
            || self.floor_us <= of_budget(FLOOR_TRIGGER_PCT)
        {
            return 0;
        }
        self.floor_us.min(of_budget(FLOOR_MAX_PCT))
    }
}

#[cfg(test)]
mod tests;
