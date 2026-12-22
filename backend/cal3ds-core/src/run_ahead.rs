// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-run-ahead`: Run-Ahead: input policy, RAM undo log, checkpoints and controller.
//!
//! Shows a frame of the future: runs it with the input of now, and rolls back if the input turns out different.
//! RAM comes back through `cal3ds_mem::run_ahead_ram`, the rest through a state in `StateMode::RunAhead`.

use crate::system::Backend;

/// What the controller keeps between frames.
#[derive(Default)]
pub struct RunAhead {
    _private: (),
}

impl RunAhead {
    /// The memory map changed or something else happened that a replay cannot repeat.
    pub fn abort_speculation(&mut self) {
        todo!("core-root-run-ahead")
    }
    pub fn is_active(&self) -> bool {
        todo!("core-root-run-ahead")
    }
    pub fn depth(&self) -> u32 {
        todo!("core-root-run-ahead")
    }
}

impl Backend {
    /// At a VBlank: commits, replays or stops, as the policy says.
    pub(crate) fn run_ahead_boundary(&mut self) {
        todo!("core-root-run-ahead")
    }
    /// Back to the real frame, before a state, a reset or a settings change.
    pub(crate) fn run_ahead_disengage(&mut self) {
        todo!("core-root-run-ahead")
    }
}
