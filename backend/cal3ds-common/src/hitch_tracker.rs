// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: Frame hitch tracker and performance counters.
//!
//! Tracks hitches: game frames that take longer than the frames around them, on the emulation thread or on the screen,
//! each with the most likely cause.
//!
//! The emulation thread accounts the wall time of every VBlank period to a [`Category`] through scopes placed where it
//! works or waits. A game frame that takes clearly longer than the usual one is a hitch, and its cause is the category
//! that grew the most, or the game itself if the frame only took more VBlanks of emulated time.
//!
//! Where the presenter can tell when an image really reached the display, the time each game frame stayed on screen is
//! tracked as well. That catches frames that were ready on time but shown late.
//!
//! Tracking is off, and costs one atomic load per call, until [`set_enabled`]. Profiling builds always track.
//!
//! Points in time are signed nanoseconds of [`now_ns`], the clock that displays report in.
//!
//! Where this differs from the C++: the overlay and the log each count from their own last summary. There a summary set
//! the counters back, so the overlay took from the log what it had counted, and the other way round.

mod audio;
mod counters;
mod host;
mod presents;
mod summary;
#[cfg(test)]
mod tests;
mod tracker;

use crate::logging::{Experiment, PROFILING, diagnostics};
use counters::Reader;
use host::Reading;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering::Relaxed};
use std::time::Duration;
use tracker::{Open, ThreadState, Tracker};

pub use host::now_ns;

/// Where the emulation thread spends the wall time of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Category {
    /// Emulated CPU and services: the rest of the thread's CPU time.
    Guest,
    GpuEmulation,
    /// Decoding guest textures and uploading them.
    TextureUpload,
    /// Generating and compiling shaders and pipelines.
    ShaderCompile,
    /// Composing the screens at VBlank.
    Compose,
    /// Reading surfaces back from the GPU.
    GpuReadback,
    /// Other waits for the GPU.
    GpuWait,
    /// Waiting for the GPU to finish earlier frames.
    GpuBehind,
    RenderThread,
    /// Waiting for a free presentation frame.
    PresentQueue,
    Limiter,
    /// The frame limiter slept for longer than it asked for.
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

static TRACKER: Tracker = Tracker::new(PROFILING);
thread_local! {
    static THREAD: RefCell<ThreadState> = RefCell::default();
}

/// Accounts the time until it is dropped. Costs one atomic load while tracking is off.
///
/// Scopes of a thread are dropped in the opposite order they were made in, and stay on their thread.
#[must_use]
pub struct HitchScope {
    open: Open,
    not_send: PhantomData<*const ()>,
}
/// Nested scopes take their time away from the enclosing one. Does nothing on threads other than the emulation thread,
/// unless made with [`ScopeMode::AnyThread`].
#[inline]
pub fn hitch_scope(category: Category, mode: ScopeMode) -> HitchScope {
    let open = if is_enabled() {
        THREAD.with_borrow_mut(|thread| thread.open(category, mode, now_ns()))
    } else {
        Open::Untracked
    };
    HitchScope { open, not_send: PhantomData }
}
impl Drop for HitchScope {
    #[inline]
    fn drop(&mut self) {
        if self.open != Open::Untracked {
            let now = now_ns();
            THREAD.with_borrow_mut(|thread| thread.close(self.open, now, &TRACKER.foreign_stall));
        }
    }
}

/// Turns tracking on for the overlay. A profiling build tracks all the time, whatever is said here.
pub fn set_enabled(enabled: bool) {
    if enabled {
        // The first text is about what comes now.
        TRACKER.forget_counts(Reader::Overlay);
    }
    TRACKER.enabled.store(enabled || PROFILING, Relaxed);
}
/// Whether anyone wants the figures. The renderer measures the time of the GPU for it.
#[inline]
pub fn is_enabled() -> bool {
    TRACKER.enabled.load(Relaxed)
}
fn on_emulation_thread(note: impl FnOnce(&mut ThreadState)) {
    if is_enabled() {
        THREAD.with_borrow_mut(|thread| {
            if thread.tracked {
                note(thread);
            }
        });
    }
}

/// Emulation thread: moves time of the current VBlank period to another category.
pub fn move_time(from: Category, to: Category, time: Duration) {
    on_emulation_thread(|thread| thread.move_time(from, to, time.as_nanos() as i64));
}
/// Emulation thread: a core ran a guest thread, or nothing, for `ticks`.
///
/// A game that takes more VBlanks for a frame with one of its cores busy all the time has run out of emulated CPU time,
/// which no speed of the host makes up for.
#[inline]
pub fn note_guest_slice(core: usize, idle: bool, thread: u32, priority: u32, ticks: u64) {
    on_emulation_thread(|state| state.note_guest_slice(core, idle, thread, priority, ticks));
}
/// Emulation thread: a guest thread began to wait, for something other than the reply to a call of a service. The kernel
/// calls it through `Scheduler::on_thread_waits`.
#[inline]
pub fn note_guest_thread_waits(thread: u32) {
    on_emulation_thread(|state| state.note_guest_thread_waits(thread));
}
/// Emulation thread: a guest thread handed the GPU a list of commands, which has now been worked through.
///
/// From here until that thread next waits ([`note_guest_thread_waits`]) the emulated time that runs is counted: it is the
/// work of the game that a GPU emulated on a thread of its own could be done alongside.
#[inline]
pub fn note_command_list_done(thread: u32) {
    on_emulation_thread(|state| state.note_command_list_done(thread));
}
/// Emulation thread: the game submitted a frame (it swapped the buffers of the top screen).
pub fn note_game_frame() {
    TRACKER.game_frame.fetch_add(1, Relaxed);
    FRAME_TIMES.note(now_ns());
}

/// The times between the last frames of the game, for a graph. Kept while tracking is off, too.
struct FrameTimes {
    /// Microseconds, a ring.
    times: [AtomicU32; FrameTimes::MOST],
    count: AtomicU32,
    /// When the last frame was, 0 if the next one has nothing to be measured from.
    last: AtomicI64,
}
static FRAME_TIMES: FrameTimes = FrameTimes::new();

impl FrameTimes {
    const MOST: usize = 256;

    const fn new() -> Self {
        Self { times: [const { AtomicU32::new(0) }; Self::MOST], count: AtomicU32::new(0), last: AtomicI64::new(0) }
    }
    fn note(&self, now: i64) {
        let last = self.last.swap(now, Relaxed);
        if last != 0 {
            let count = self.count.load(Relaxed);
            self.times[count as usize % Self::MOST]
                .store(((now - last) / 1000).clamp(0, u32::MAX.into()) as u32, Relaxed);
            self.count.store(count.wrapping_add(1), Relaxed);
        }
    }
    fn last(&self, count: usize) -> Vec<u32> {
        let end = self.count.load(Relaxed);
        let start = end - (count.min(Self::MOST) as u32).min(end);
        (start..end).map(|at| self.times[at as usize % Self::MOST].load(Relaxed)).collect()
    }
}

/// Microseconds between the last `count` frames of the game, 256 at most, the newest last.
pub fn game_frame_times(count: usize) -> Vec<u32> {
    FRAME_TIMES.last(count)
}
/// For another title.
pub fn forget_game_frame_times() {
    FRAME_TIMES.count.store(0, Relaxed);
    FRAME_TIMES.last.store(0, Relaxed);
}
/// Number of the last frame the game submitted. Counts while tracking is off, too.
pub fn current_game_frame() -> u32 {
    TRACKER.game_frame.load(Relaxed)
}
/// Emulation thread, once per VBlank, when the work of the period is over and its image was handed to the presenter.
/// This is how the thread is recognised.
pub fn end_period() {
    let report = THREAD.with_borrow_mut(|thread| {
        if !is_enabled() {
            thread.tracked = false;
            return Default::default();
        }
        TRACKER.end_vblank(thread, &Reading::take())
    });
    for (level, line) in report.lines {
        log::log!(target: "Common", level, "{line}");
    }
    if let Some(summary) = report.summary {
        for line in summary.lines() {
            log::info!(target: "Common", "Hitch summary: {line}");
        }
        // What the system was doing meanwhile: a clock held down or a hot device explains a slow stretch that nothing in
        // the emulator does.
        let system = diagnostics::system_line();
        if !system.is_empty() {
            log::info!(target: "Common", "Hitch summary: {system}");
        }
    }
}
/// Any thread: the app paused the emulation, or let it go on. The log says of every standstill whether the app asked
/// for it.
pub fn note_paused(paused: bool) {
    TRACKER.note_paused(paused);
    FRAME_TIMES.last.store(0, Relaxed);
}
/// Lines for the overlay about recent hitches, their causes, and what the counters say of the time since the last call.
/// `None` while tracking is off.
pub fn take_report() -> Option<String> {
    is_enabled().then(|| TRACKER.overlay_text(now_ns()))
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
/// Audio thread, each time the device asks for sound: does not block. The output calls it through `output::on_report`.
/// Only one thread at a time may.
pub fn note_audio_output(report: &OutputReport) {
    if is_enabled() {
        TRACKER.audio.push(report, now_ns());
    }
}

/// How images are being given their place on the display, for the summary.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayPacing {
    /// Each image is given a time to be displayed at.
    pub active: bool,
    /// Emulated VBlanks are kept in step with the refreshes of the display.
    pub locked: bool,
    /// Images keep coming too late for their refresh: shown as they come.
    pub overloaded: bool,
    /// Emulation speed asked for, relative to the nominal one.
    pub speed: f64,
    /// How long before its refresh an image is handed over, on average.
    pub lead_ms: f64,
    /// The lead aimed for.
    pub target_ms: f64,
    /// Of it, the time allowed for an image to get through the GPU.
    pub work_ms: f64,
    /// How early the least ready of the recent images was, as reported.
    pub ready_ms: f64,
    /// Images handed over too late for their refresh.
    pub slips: u32,
    /// Images handed over in time and still shown late.
    pub misses: u32,
}
pub fn set_pacing(pacing: DisplayPacing) {
    TRACKER.state.lock().pacing = pacing;
}
/// Whether the presenter reports when images reached the display, the refresh period of that display, and how images are
/// queued for it (to be shown).
pub fn set_display_timing(available: bool, refresh_period: Duration, present_mode: &'static str) {
    TRACKER.set_display_timing(available, refresh_period.as_nanos() as i64, present_mode);
}
/// How busy the GPU of the host was over the last stretch of time, and the scale the renderer draws at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostGpu {
    /// Share of the time it worked on what was sent to it, if known.
    pub load: Option<f32>,
    /// Share of the time the emulation waited for it to finish a frame.
    pub waited: f32,
    /// Resolution scale in use.
    pub scale: f32,
    /// Resolution scale of the settings.
    pub asked_scale: f32,
}
pub fn set_host_gpu(gpu: HostGpu) {
    TRACKER.state.lock().host_gpu = gpu;
}
/// The image `present_id` (0 for none) of a game frame, handed over by the emulation thread at `submitted`, is being
/// queued for display, to be shown at `desired`, or as soon as possible.
pub fn note_present_queued(present_id: u32, game_frame: u32, submitted: i64, desired: Option<i64>) {
    if is_enabled() && present_id != 0 {
        TRACKER.present_queued(present_id, game_frame, submitted, desired, now_ns());
    }
}
/// A queued image reached the display at `displayed`, having been ready `margin` before the display had to take it.
/// Images queued before it that were never reported are taken as dropped.
pub fn note_present_shown(present_id: u32, displayed: i64, margin: Duration) {
    if is_enabled() {
        let margin = margin.as_nanos() as i64;
        let log_presents = Experiment::LogPresents.on();
        for line in TRACKER.present_shown(present_id, displayed, margin, now_ns(), log_presents) {
            log::info!(target: "Common", "{line}");
        }
    }
}

/// What the game's side asks of the emulated GPU in the course of a frame. Each is a point where the two meet.
///
/// With the GPU emulated on a thread of its own, the commands are handed over and the game goes on. For a register it
/// reads, and for memory the GPU keeps a newer state of (read) or has in use (written), it has to wait until that thread
/// has worked off what it was handed before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuCall {
    CommandList,
    Fill,
    /// Display transfers and texture copies.
    Transfer,
    OtherCommand,
    RegisterRead,
    MemoryRead,
    MemoryWrite,
    /// Of the reads: those of memory the host GPU holds a newer state of, which has to be fetched first.
    MemoryReadNewer,
    /// Of the writes: those into what a cached surface covers.
    MemoryWriteSurface,
}
/// Any thread: counted for the summary, as so many a VBlank.
#[inline]
pub fn note_gpu_calls(call: GpuCall, count: u32) {
    if is_enabled() {
        TRACKER.counters.gpu_calls(call, count);
    }
}

/// Host pixels written without being drawn: what the game's transfers and copies, and the renderer's own bookkeeping of
/// surfaces, come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelMove {
    /// A transfer or copy that scales or converts.
    Blit,
    /// A plain copy between two images.
    Copy,
    /// The same bytes read as rows of another length.
    Relayout,
    /// Bringing the second image of a surface up to date.
    SecondImage,
    Clear,
    /// Not moved after all: a blit that waited and was given up.
    Spared,
}
/// Any thread: one move of so many pixels.
#[inline]
pub fn note_pixels_moved(kind: PixelMove, pixels: u64) {
    if is_enabled() {
        TRACKER.counters.pixels_moved(kind, pixels);
    }
}

/// How alike command lists are to those of a frame earlier: how much of the decoding decodes what was decoded before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListWords {
    /// 32-bit words of all lists.
    pub words: u32,
    /// Of them, as in the list last sent from the same address, in the same place.
    pub same_words: u32,
    pub lists: u32,
    /// Lists that are the same throughout.
    pub identical_lists: u32,
}
/// Any thread: lists the game sent.
pub fn note_command_lists(lists: ListWords) {
    if is_enabled() {
        TRACKER.counters.command_lists(lists);
    }
}
/// Any thread: lists that a command list calls into. A game may have built such a buffer once and call it every frame.
pub fn note_called_lists(lists: ListWords) {
    if is_enabled() {
        TRACKER.counters.called_lists(lists);
    }
}
/// Any thread: draws by the place in the command lists they are issued from (`ListMeasures` of `cal3ds-pica`).
///
/// `same` draws found every register as the last draw from that place, `fresh` ones come from a new place. The others
/// differ in registers of the rasterizer, texturing, framebuffer, lighting, geometry, geometry shader or vertex shader,
/// possibly in several.
pub fn note_draw_sites(draws: u32, same: u32, fresh: u32, differ: [u32; 7]) {
    if is_enabled() {
        TRACKER.counters.draw_sites(draws, same, fresh, differ);
    }
}
/// A draw samples a texture: what the texture caches of the host have to hold, by guest format.
///
/// `format` is below 32 and always has the same `name`. The sizes are those of the texture as the host's GPU holds it and
/// as the console does. `sampled_in` belongs to the texture (`Surface::sampled_in_summary`, at first `u32::MAX`): it keeps
/// the numbers of the summaries it was last counted in, so that each summary counts it once.
#[inline]
pub fn note_texture_sampled(
    format: usize,
    name: &'static str,
    host_bytes: u64,
    guest_bytes: u64,
    sampled_in: &mut u32,
) {
    if is_enabled() {
        TRACKER.counters.texture_sampled(format, name, host_bytes, guest_bytes, sampled_in);
    }
}
/// A draw with lighting on: how many lights it has, and how many of them have no colour at all (ambient, diffuse and both
/// speculars 0), which add nothing to the colour and still cost the shader their lookups.
#[inline]
pub fn note_lit_draw(lights: u32, colourless: u32) {
    if is_enabled() {
        TRACKER.counters.lit_draw(lights, colourless);
    }
}
/// A draw that only filled its area with one colour was done as a clear of so many host pixels.
#[inline]
pub fn note_draw_as_clear(pixels: u64) {
    if is_enabled() {
        TRACKER.counters.draw_as_clear(pixels);
    }
}
/// A draw that covers all of its area in colour, and why it is not taken for a clear: an index into the reasons that
/// `summary.rs` names, 0 if it is.
#[inline]
pub fn note_full_area_draw(why: u32) {
    if is_enabled() {
        TRACKER.counters.full_area_draw(why);
    }
}
