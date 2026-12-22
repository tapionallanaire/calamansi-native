// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-timing-pacing`: Event scheduler, CPU clock governor, frame limiter and performance statistics.
//!
//! `Core::Timing`: one clock per core and one queue of events per core. Time is in cycles of the
//! 268 MHz clock; a core at 804 MHz counts its instructions faster.

use crate::Machine;
use cal3ds_api::{State, StateError, StateReader, StateWriter};

pub const CLOCK_HZ: u64 = 268_111_856;
/// 268111856 / 4481136: 59.83 Hz.
pub const REFRESH_HZ: f64 = CLOCK_HZ as f64 / 4_481_136.0;
/// Cycles that a core runs at most before the others get their turn.
pub const MAX_SLICE: i64 = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventId(pub u16);

/// `late` is how far past its time the event runs, in cycles.
pub type EventFn = fn(&mut Machine, user: u64, late: i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub event: EventId,
    pub user: u64,
    pub late: i64,
}

pub fn ns_to_cycles(ns: i64) -> i64 {
    todo!("core-root-timing-pacing")
}
pub fn us_to_cycles(us: i64) -> i64 {
    todo!("core-root-timing-pacing")
}
pub fn ms_to_cycles(ms: i64) -> i64 {
    todo!("core-root-timing-pacing")
}
pub fn cycles_to_ns(cycles: i64) -> u64 {
    todo!("core-root-timing-pacing")
}
pub fn cycles_to_us(cycles: i64) -> i64 {
    todo!("core-root-timing-pacing")
}

pub struct Timing {
    current: usize,
}

impl Timing {
    /// `base_ticks` is the start value of `svcGetSystemTick`.
    pub fn new(cores: usize, clock_percent: u32, base_ticks: i64) -> Self {
        todo!("core-root-timing-pacing")
    }
    /// Use `Machine::register_event`, which also keeps the function.
    pub(crate) fn register(&mut self, name: &'static str) -> EventId {
        todo!("core-root-timing-pacing")
    }
    /// On `core`, or on the current one. Events of equal time run in the order they were scheduled.
    pub fn schedule(&mut self, cycles: i64, event: EventId, user: u64, core: Option<usize>) {
        todo!("core-root-timing-pacing")
    }
    /// All entries of `event` with `user`, on every core.
    pub fn unschedule(&mut self, event: EventId, user: u64) {
        todo!("core-root-timing-pacing")
    }
    pub fn unschedule_all(&mut self, event: EventId) {
        todo!("core-root-timing-pacing")
    }
    /// Cycles until the first entry of `event` with `user`.
    pub fn time_left(&self, event: EventId, user: u64) -> Option<i64> {
        todo!("core-root-timing-pacing")
    }

    pub fn current_core(&self) -> usize {
        self.current
    }
    /// Time of the current core.
    pub fn ticks(&self) -> i64 {
        todo!("core-root-timing-pacing")
    }
    pub fn ticks_of(&self, core: usize) -> i64 {
        todo!("core-root-timing-pacing")
    }
    /// Time that all cores have reached.
    pub fn global_ticks(&self) -> i64 {
        todo!("core-root-timing-pacing")
    }
    pub fn global_time_us(&self) -> i64 {
        todo!("core-root-timing-pacing")
    }

    /// Makes `core` the current one and lets it run up to `max` cycles or its next event.
    pub fn begin_slice(&mut self, core: usize, max: i64) {
        todo!("core-root-timing-pacing")
    }
    /// Instructions left in the slice.
    pub fn instructions_left(&self) -> u64 {
        todo!("core-root-timing-pacing")
    }
    pub fn add_instructions(&mut self, count: u64) {
        todo!("core-root-timing-pacing")
    }
    /// The core has no thread to run: skip to the end of the slice.
    pub fn idle(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// End the slice after the current instruction.
    pub fn end_slice(&mut self) {
        todo!("core-root-timing-pacing")
    }
    /// How far the furthest core is ahead of `core`.
    pub fn behind(&self, core: usize) -> i64 {
        todo!("core-root-timing-pacing")
    }
    /// Next event of `core` whose time has come, removed from the queue.
    pub fn pop_due(&mut self, core: usize) -> Option<Due> {
        todo!("core-root-timing-pacing")
    }

    /// 100 is the console. `svcSetConfig`-style 804 MHz is a factor on top, per core.
    pub fn set_clock_percent(&mut self, percent: u32) {
        todo!("core-root-timing-pacing")
    }
    pub fn set_804mhz(&mut self, core: usize, on: bool) {
        todo!("core-root-timing-pacing")
    }

    /// For the audio thread and workers.
    pub fn remote(&self) -> TimingRemote {
        todo!("core-root-timing-pacing")
    }
}

/// Events by number and time. The functions are registered again by the new run.
impl State for Timing {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("core-root-timing-pacing")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("core-root-timing-pacing")
    }
}

/// Schedules from another thread. The entry joins the queue at the start of the core's next slice.
#[derive(Clone)]
pub struct TimingRemote {
    sender: std::sync::mpsc::Sender<(i64, EventId, u64, usize)>,
}

impl TimingRemote {
    pub fn schedule(&self, ns: i64, event: EventId, user: u64, core: usize) {
        todo!("core-root-timing-pacing")
    }
}
