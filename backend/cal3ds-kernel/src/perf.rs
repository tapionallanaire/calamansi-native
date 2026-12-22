// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-timing-pacing`: Event scheduler, CPU clock governor, frame limiter and performance statistics.
//!
//! Frame statistics, the frame limiter, and the policies that set clock and frame delay from them.

use cal3ds_api::pacing::Pacing;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PerfResults {
    pub system_fps: f64,
    pub game_fps: f64,
    pub run_ahead_replay_fps: f64,
    pub run_ahead_depth: u32,
    pub time_vblank_interval: f64,
    pub time_svc: f64,
    pub time_ipc: f64,
    pub time_gpu: f64,
    pub time_swap: f64,
    pub time_remaining: f64,
    pub emulation_speed: f64,
    pub artic_transmitted: f64,
    /// Bits of `PerfArticEventBits`.
    pub artic_events: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfSpan {
    Svc,
    Ipc,
    Gpu,
    Swap,
}

pub struct PerfStats {
    pacing: Arc<Pacing>,
}

impl PerfStats {
    pub fn new(title_id: u64, pacing: Arc<Pacing>) -> Self {
        Self { pacing }
    }
    pub fn begin(&mut self, span: PerfSpan) {
        todo!("core-root-timing-pacing")
    }
    pub fn end(&mut self, span: PerfSpan) {
        todo!("core-root-timing-pacing")
    }
    pub fn begin_system_frame(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// Updates the frame time scales in [`Pacing`].
    pub fn end_system_frame(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// The game swapped buffers.
    pub fn end_game_frame(&mut self) {
        todo!("core-root-timing-pacing")
    }
    pub fn end_replay_frame(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// Averages since the last call.
    pub fn take(&mut self, emulated_us: i64) -> PerfResults {
        todo!("core-root-timing-pacing")
    }
    pub fn last(&self) -> PerfResults {
        todo!("core-root-timing-pacing")
    }
    pub fn add_artic_traffic(&mut self, bytes: u32) {
        todo!("core-root-timing-pacing")
    }
    pub fn set_artic_event(&mut self, bit: u32, on: bool) {
        todo!("core-root-timing-pacing")
    }
}

/// Holds the emulation at the speed of the settings. Runs on the emulation thread after each frame.
pub struct FrameLimiter {
    pacing: Arc<Pacing>,
}

impl FrameLimiter {
    pub fn new(pacing: Arc<Pacing>) -> Self {
        Self { pacing }
    }
    /// Sleeps until the frame that ended at `emulated_us` is due. `percent` 0 means no limit.
    pub fn limit(&mut self, emulated_us: i64, percent: f64) {
        todo!("core-root-timing-pacing")
    }
    /// Emulated and real time are in step again, after a pause or a loaded state.
    pub fn sync(&mut self, emulated_us: i64) {
        todo!("core-root-timing-pacing")
    }
    /// Called instead of the sleep, so that work can be done meanwhile.
    pub fn set_wait_callback(&mut self, wait: Option<Box<dyn FnMut(Instant) + Send>>) {
        todo!("core-root-timing-pacing")
    }
    pub fn set_frame_advancing(&mut self, on: bool) {
        todo!("core-root-timing-pacing")
    }
    pub fn advance_frame(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// Time the replay frames of Run-Ahead will need, which the limiter leaves free.
    pub fn set_run_ahead_budget(&mut self, budget: Duration) {
        todo!("core-root-timing-pacing")
    }
    pub fn align_run_ahead_handover(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// Emulated time, work and CPU time of the last interval.
    pub fn last_interval(&self) -> (Duration, Duration, Duration) {
        todo!("core-root-timing-pacing")
    }
}

/// `ClockGovernorPolicy`: raises the emulated clock while a game misses its frames for lack of CPU.
pub struct ClockGovernor {
    _private: (),
}
impl ClockGovernor {
    pub fn new(base_percent: u32) -> Self {
        todo!("core-root-timing-pacing")
    }
    /// Per VBlank; returns the percentage to use.
    pub fn vblank(&mut self, game_frame: bool, idle_share: f32) -> u32 {
        todo!("core-root-timing-pacing")
    }
}

/// `AutoFrameDelayPolicy`: how late input may be read in a frame without missing it.
pub struct AutoFrameDelay {
    _private: (),
}
impl AutoFrameDelay {
    pub fn new() -> Self {
        todo!("core-root-timing-pacing")
    }
    pub fn frame(&mut self, work: Duration, missed: bool) -> Duration {
        todo!("core-root-timing-pacing")
    }
}
