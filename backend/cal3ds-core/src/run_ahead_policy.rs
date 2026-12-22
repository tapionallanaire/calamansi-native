// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-run-ahead`: Run-Ahead: input policy, RAM undo log, checkpoints and controller.
//!
//! Whether to run ahead, and what to do at a frame boundary. Pure: tests feed it frames.

/// Two values that count as the same input give the same replay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputSnapshot {
    pub buttons: u32,
    pub circle: (i16, i16),
    pub c_stick: (i16, i16),
    pub touch: Option<(u16, u16)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Action {
    #[default]
    Bypass,
    DisengageAndBypass,
    Prime,
    CommitAndStep,
    RollbackAndReplay,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInput {
    pub configured_frames: u32,
    pub eligible: bool,
    pub aborted: bool,
    pub input: InputSnapshot,
    pub last_work_us: i64,
    pub frame_budget_us: i64,
    pub intermediate_deferred: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub input_changed: bool,
    pub auto_disengaged: bool,
    pub depth: u32,
    pub defer_intermediate: bool,
}

#[derive(Default)]
pub struct RunAheadPolicy {
    _private: (),
}

impl RunAheadPolicy {
    pub fn decide(&mut self, frame: &FrameInput) -> Decision {
        todo!("core-root-run-ahead")
    }
    pub fn reset(&mut self) {
        todo!("core-root-run-ahead")
    }
    /// Smallest work time to tell the scheduler of the device, so that a rollback finds the cores fast.
    pub fn work_floor_us(&self) -> i64 {
        todo!("core-root-run-ahead")
    }
}
