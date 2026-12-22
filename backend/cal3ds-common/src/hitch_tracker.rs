// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: Frame hitch tracker and performance counters.
//!
//! Says where the time of a late frame went, for the overlay and for profiling builds.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Category {
    /// Emulated CPU and services: the rest of the thread's CPU time.
    Guest,
    GpuEmulation,
    TextureUpload,
    ShaderCompile,
    Compose,
    GpuReadback,
    GpuWait,
    /// Waiting for the GPU to finish earlier frames.
    GpuBehind,
    RenderThread,
    PresentQueue,
    Limiter,
    LimiterOvershoot,
    /// Not running for no known reason: preempted, or blocked on I/O or a lock.
    OffCpu,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScopeMode {
    /// Nested scopes account for themselves.
    #[default]
    Exclusive,
    /// Everything inside counts for this scope.
    Absorb,
    /// Also counted on other threads, where it stands for time they are stalled.
    AnyThread,
}

/// Accounts the time until it is dropped. Costs one atomic load while tracking is off.
#[must_use]
pub struct HitchScope(());
pub fn hitch_scope(category: Category, mode: ScopeMode) -> HitchScope {
    todo!("common-hitch-tracker")
}
pub fn set_enabled(enabled: bool) {
    todo!("common-hitch-tracker")
}
/// Emulation thread: moves time of the current VBlank period to another category.
pub fn move_time(from: Category, to: Category, time: Duration) {
    todo!("common-hitch-tracker")
}
/// Emulation thread: a core ran a guest thread, or nothing, for `ticks`.
pub fn note_guest_slice(core: usize, idle: bool, thread: u32, priority: u32, ticks: u64) {
    todo!("common-hitch-tracker")
}
pub fn note_command_list_done(thread: u32) {
    todo!("common-hitch-tracker")
}
/// Emulation thread, at each VBlank.
pub fn end_period() {
    todo!("common-hitch-tracker")
}
/// Lines for the overlay about the last late frame.
pub fn take_report() -> Option<String> {
    todo!("common-hitch-tracker")
}
