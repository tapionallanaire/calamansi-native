// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-logging-diagnostics`: trace markers for system-wide profilers (Perfetto, systrace), and the test
//! knobs that are read at the same pace.
//!
//! A profiling build ([`PROFILING`]) on Android writes ATrace sections and counters, which Perfetto shows when app
//! tracing is on for the app (`atrace_apps`). In every other build all of this does nothing.
//!
//! The property `debug.azahar.trace`, read once at the first use, sets how much is written:
//! - 0: nothing
//! - 1 (default): work per frame, such as command lists, submissions, waits, compilation and presents, and counters
//! - 2: also sections per draw, SVC and service call. That is a lot and changes the timing. Use it to see the
//!   structure, not to measure.

use super::{PROFILING, diagnostics};
use std::marker::PhantomData;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Off,
    Frame,
    Detail,
}

/// Events of one emulated frame, written as `azahar.*` counters by [`end_frame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Counter {
    /// Draws whose vertices the host GPU shades.
    HwDraws,
    /// Draws whose vertices the CPU shades.
    SwDraws,
    /// Vertices shaded on the CPU.
    SwVertices,
    /// PICA command lists.
    CommandLists,
    /// Host shader modules generated and compiled.
    ShaderCompiles,
    /// PICA shaders compiled by the shader JIT.
    ShaderJitCompiles,
    /// Host pipelines built by the driver.
    PipelineBuilds,
    /// Guest memory to host texture.
    SurfaceUploads,
    /// Host texture to guest memory.
    SurfaceDownloads,
    /// Host texture to host texture.
    SurfaceCopies,
    Submits,
    /// Times a thread waited for the GPU.
    GpuWaits,
}

const COUNTER_NAMES: [&str; 12] = [
    "azahar.draws_hw",
    "azahar.draws_sw",
    "azahar.vertices_sw",
    "azahar.command_lists",
    "azahar.shader_compiles",
    "azahar.shader_jit_compiles",
    "azahar.pipeline_builds",
    "azahar.surface_uploads",
    "azahar.surface_downloads",
    "azahar.surface_copies",
    "azahar.submits",
    "azahar.gpu_waits",
];
static COUNTERS: [AtomicU64; COUNTER_NAMES.len()] = [const { AtomicU64::new(0) }; COUNTER_NAMES.len()];

#[cfg(target_os = "android")]
mod atrace {
    use super::Level;
    use crate::logging::diagnostics::{leading_number, system_property};
    use libloading::Library;
    use std::ffi::{CString, c_char};
    use std::sync::LazyLock;

    type AsyncSection = unsafe extern "C" fn(*const c_char, i32);

    struct Functions {
        level: Level,
        is_enabled: unsafe extern "C" fn() -> bool,
        begin: unsafe extern "C" fn(*const c_char),
        end: unsafe extern "C" fn(),
        // Since Android 10.
        begin_async: Option<AsyncSection>,
        end_async: Option<AsyncSection>,
        set_counter: Option<unsafe extern "C" fn(*const c_char, i64)>,
    }

    static FUNCTIONS: LazyLock<Option<Functions>> = LazyLock::new(|| {
        let level = match system_property("debug.azahar.trace").map(|value| leading_number(&value, 10)) {
            None | Some(1) => Level::Frame,
            Some(..=0) => Level::Off,
            Some(_) => Level::Detail,
        };
        // SAFETY: a system library without side effects at loading. The signatures are those of `android/trace.h`.
        // The library is never unloaded, so the pointers stay valid.
        unsafe {
            let library = Box::leak(Box::new(Library::new("libandroid.so").ok()?));
            Some(Functions {
                level,
                is_enabled: *library.get(b"ATrace_isEnabled\0").ok()?,
                begin: *library.get(b"ATrace_beginSection\0").ok()?,
                end: *library.get(b"ATrace_endSection\0").ok()?,
                begin_async: library.get(b"ATrace_beginAsyncSection\0").ok().map(|f| *f),
                end_async: library.get(b"ATrace_endAsyncSection\0").ok().map(|f| *f),
                set_counter: library.get(b"ATrace_setCounter\0").ok().map(|f| *f),
            })
        }
    });

    fn active(level: Level) -> Option<&'static Functions> {
        // SAFETY: takes no arguments and may be called from any thread.
        FUNCTIONS.as_ref().filter(|f| level <= f.level && unsafe { (f.is_enabled)() })
    }
    fn c_name(name: &str) -> CString {
        CString::new(name.replace('\0', "")).unwrap_or_default()
    }

    pub fn enabled(level: Level) -> bool {
        active(level).is_some()
    }
    pub fn begin(name: &str) {
        if let Some(f) = &*FUNCTIONS {
            // SAFETY: the name ends with a zero and is copied by the call. The same goes for those below.
            unsafe { (f.begin)(c_name(name).as_ptr()) }
        }
    }
    pub fn end() {
        if let Some(f) = &*FUNCTIONS {
            // SAFETY: `TraceSection` calls this once for each `begin`, on the same thread.
            unsafe { (f.end)() }
        }
    }
    pub fn begin_async(name: &str, cookie: i32) {
        if let Some(call) = active(Level::Frame).and_then(|f| f.begin_async) {
            unsafe { call(c_name(name).as_ptr(), cookie) }
        }
    }
    pub fn end_async(name: &str, cookie: i32) {
        if let Some(call) = active(Level::Frame).and_then(|f| f.end_async) {
            unsafe { call(c_name(name).as_ptr(), cookie) }
        }
    }
    pub fn set_counter(name: &str, value: i64) {
        if let Some(call) = active(Level::Frame).and_then(|f| f.set_counter) {
            unsafe { call(c_name(name).as_ptr(), value) }
        }
    }
}

#[cfg(not(target_os = "android"))]
mod atrace {
    pub fn enabled(_: super::Level) -> bool {
        false
    }
    pub fn begin(_: &str) {}
    pub fn end() {}
    pub fn begin_async(_: &str, _: i32) {}
    pub fn end_async(_: &str, _: i32) {}
    pub fn set_counter(_: &str, _: i64) {}
}

/// Whether the app is being traced, with `level` included.
#[inline]
pub fn is_enabled(level: Level) -> bool {
    PROFILING && atrace::enabled(level)
}

/// Section of a system trace, until it is dropped. Stays on its thread, as ATrace keeps a stack for each.
#[must_use]
pub struct TraceSection {
    active: bool,
    _thread: PhantomData<*const ()>,
}

impl TraceSection {
    #[inline]
    fn new<N: AsRef<str>>(level: Level, name: impl FnOnce() -> N) -> Self {
        let active = is_enabled(level);
        if active {
            atrace::begin(name().as_ref());
        }
        Self { active, _thread: PhantomData }
    }
}

impl Drop for TraceSection {
    #[inline]
    fn drop(&mut self) {
        if self.active {
            atrace::end();
        }
    }
}

/// Section for work of a frame. Nearly free while nobody traces.
#[inline]
pub fn trace(name: &str) -> TraceSection {
    TraceSection::new(Level::Frame, || name)
}
/// Section for work of a draw or call, written only at level 2.
#[inline]
pub fn trace_detail(name: &str) -> TraceSection {
    TraceSection::new(Level::Detail, || name)
}
/// As [`trace`], with a name that is put together only while tracing.
#[inline]
pub fn trace_with(name: impl FnOnce() -> String) -> TraceSection {
    TraceSection::new(Level::Frame, name)
}

/// Begins a section that may end in another scope or thread. It gets a track of its own.
#[inline]
pub fn trace_async_begin(name: &str, cookie: i32) {
    if PROFILING {
        atrace::begin_async(name, cookie);
    }
}
#[inline]
pub fn trace_async_end(name: &str, cookie: i32) {
    if PROFILING {
        atrace::end_async(name, cookie);
    }
}
/// Sets a counter track to a value.
#[inline]
pub fn trace_counter(name: &str, value: i64) {
    if PROFILING {
        atrace::set_counter(name, value);
    }
}
/// Adds to a counter of the frame.
#[inline]
pub fn trace_count(counter: Counter, amount: u64) {
    if is_enabled(Level::Frame) {
        COUNTERS[counter as usize].fetch_add(amount, Relaxed);
    }
}

/// `debug.azahar.experiment`, `experiment2` and so on.
static WORDS: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
static VBLANK_MULT: AtomicU32 = AtomicU32::new(0);
static PRESENT_ALL: AtomicU32 = AtomicU32::new(0);
static STALL: AtomicU64 = AtomicU64::new(0);
static GUEST_TICKS: AtomicU64 = AtomicU64::new(0);
/// What is decided before the first VBlank (pipelines built from the disk cache while a game starts) asks for the
/// switches too, so the first question reads them.
static FIRST_READ: Once = Once::new();

/// Property `word`, from 1.
#[inline]
pub(super) fn experiment_word(word: usize) -> u32 {
    if !PROFILING {
        return 0;
    }
    FIRST_READ.call_once(read_settings);
    WORDS[word - 1].load(Relaxed)
}

fn property_number(name: &str) -> u32 {
    diagnostics::property(name).map_or(0, |value| diagnostics::leading_number(&value, 0) as u32)
}

fn read_settings() {
    for (index, word) in WORDS.iter().enumerate() {
        let name = match index {
            0 => "debug.azahar.experiment".to_owned(),
            _ => format!("debug.azahar.experiment{}", index + 1),
        };
        // With what the build's own comparison has turned on for now.
        let compared = if index == 2 { diagnostics::comparison_bits() } else { 0 };
        word.store(property_number(&name) | compared, Relaxed);
    }
    VBLANK_MULT.store(property_number("debug.azahar.vblank_mult"), Relaxed);
    PRESENT_ALL.store(property_number("debug.azahar.present_all"), Relaxed);
    let stall = diagnostics::property("debug.azahar.stall").and_then(|value| parse_stall(&value)).unwrap_or_default();
    STALL.store((stall.milliseconds as u64) << 32 | stall.every as u64, Relaxed);
}

/// Reads the switches again, as [`end_frame`] does: for what changed them before the first frame
/// ([`diagnostics::load_control_file`]).
pub fn refresh_settings() {
    if PROFILING {
        read_settings();
        // Only now, so that nobody finds the switches marked as read but still at zero.
        FIRST_READ.call_once(|| ());
    }
}

/// The end of an emulated frame: writes the counters of the frame and sets them back.
pub fn end_frame() {
    if !PROFILING {
        return;
    }
    // Each switch is a system property that is looked up by name at each read: four of them at every VBlank took
    // 15 us of the emulation thread. Twice a second is soon enough for a switch that a person or a script throws.
    static TURN: AtomicU32 = AtomicU32::new(0);
    if TURN.fetch_add(1, Relaxed).is_multiple_of(32) {
        refresh_settings();
    }
    if is_enabled(Level::Frame) {
        for (counter, name) in COUNTERS.iter().zip(COUNTER_NAMES) {
            atrace::set_counter(name, counter.swap(0, Relaxed) as i64);
        }
    }
}

/// How many times as often the emulated display refreshes, 1 to 4: `debug.azahar.vblank_mult`.
#[inline]
pub fn refresh_multiplier() -> u32 {
    if !PROFILING {
        return 1;
    }
    // Asked for before the first frame ends: the first VBlank is scheduled with it.
    FIRST_READ.call_once(read_settings);
    VBLANK_MULT.load(Relaxed).clamp(1, 4)
}

/// Presents every image of a faster emulated display at 60 Hz, so that the game runs slower: shows the images that a
/// frame rate patch draws in between. `debug.azahar.present_all`.
#[inline]
pub fn present_every_image() -> bool {
    if !PROFILING {
        return false;
    }
    FIRST_READ.call_once(read_settings);
    PRESENT_ALL.load(Relaxed) != 0
}

/// `debug.azahar.stall`, `<milliseconds>/<every so many VBlanks>`: `150/180` holds the emulation up for 150 ms every
/// three seconds, `12/1` makes a game slow all the time. Shows how the sound, above all, copes with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InjectedStall {
    /// Zero, as `every`, if none is asked for.
    pub milliseconds: u32,
    pub every: u32,
}

fn parse_stall(value: &str) -> Option<InjectedStall> {
    let (milliseconds, every) = value.split_once('/')?;
    // Only a number may come before the `/`.
    let milliseconds = milliseconds.trim_start().parse().ok()?;
    let every = diagnostics::leading_number(every, 10) as u32;
    (milliseconds != 0 && every != 0).then_some(InjectedStall { milliseconds, every })
}

#[inline]
pub fn stall() -> InjectedStall {
    if !PROFILING {
        return InjectedStall::default();
    }
    let value = STALL.load(Relaxed);
    InjectedStall { milliseconds: (value >> 32) as u32, every: value as u32 }
}

/// Emulated time that recompiled code ran, on all cores.
#[inline]
pub fn note_guest_ticks(ticks: u64) {
    if PROFILING {
        GUEST_TICKS.fetch_add(ticks, Relaxed);
    }
}
/// The sum since the start.
#[inline]
pub fn guest_ticks() -> u64 {
    GUEST_TICKS.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stall_needs_both_numbers() {
        assert_eq!(parse_stall("150/180"), Some(InjectedStall { milliseconds: 150, every: 180 }));
        assert_eq!(parse_stall("12/1 x"), Some(InjectedStall { milliseconds: 12, every: 1 }));
        for value in ["", "150", "150/", "0/5", "5/0", "/5", "12ms/3", "a/b"] {
            assert_eq!(parse_stall(value), None, "{value}");
        }
    }

    #[test]
    fn guest_ticks_add_up() {
        note_guest_ticks(5);
        note_guest_ticks(u32::MAX as u64);
        assert_eq!(guest_ticks(), 5 + u32::MAX as u64);
    }

    #[test]
    fn last_counter_has_a_name() {
        assert_eq!(COUNTER_NAMES[Counter::GpuWaits as usize], "azahar.gpu_waits");
        assert_eq!(COUNTER_NAMES[Counter::SurfaceUploads as usize], "azahar.surface_uploads");
    }
}
