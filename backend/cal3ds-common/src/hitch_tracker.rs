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
/// Whether anyone wants the figures. The renderer measures the time of the GPU for it.
pub fn is_enabled() -> bool {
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
/// Emulation thread: a guest thread began to wait. The kernel calls it through `Scheduler::on_thread_waits`.
pub fn note_guest_thread_waits(thread: u32) {
    todo!("common-hitch-tracker")
}
/// What the audio output did when the device asked it for sound, in frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OutputReport {
    pub sample_rate: u32,
    /// The device asked for.
    pub wanted: u32,
    /// Of those, that were not there to give.
    pub missing: u32,
    /// Were waiting when it asked.
    pub buffered: u32,
    /// The source has to leave out to shorten the delay.
    pub dropped: u32,
    /// Mixed ahead of the emulation, which was late with them.
    pub ahead: u32,
    /// The output aims to have left at the least. 0 if it has no aim.
    pub margin: u32,
    /// Speed the sound was played at, relative to the nominal one.
    pub rate: f32,
}
/// Audio thread, each time the device asks for sound: must not block. The output calls it through `output::on_report`.
pub fn note_audio_output(report: &OutputReport) {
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
