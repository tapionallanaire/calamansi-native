// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: accounts of the emulation thread, and which of its frames were late.

use super::audio::AudioRing;
use super::counters::{self, Counters, Counts, READERS, Reader};
use super::host::Reading;
use super::presents::Screen;
use super::{Category, DisplayPacing, HostGpu, ScopeMode};
use crate::logging::trace_counter;
use log::Level;
use parking_lot::Mutex;
use std::cmp::Reverse;
use std::collections::VecDeque;
use std::fmt::Write;
use std::mem::take;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};

pub const MS: i64 = 1_000_000;
pub const SECOND: i64 = 1000 * MS;
/// A VBlank period or an image on screen that lasts longer is a pause, not a hitch.
pub const DISCONTINUITY: i64 = 500 * MS;
/// Frames looked at to tell what is usual, and how many of them are needed to judge.
pub const USUAL_WINDOW: usize = 64;
pub const MIN_HISTORY: usize = 16;
const SUMMARY_INTERVAL: i64 = 5 * SECOND;
const MOST_LOGGED_PER_SECOND: u32 = 8;

/// Cores of the emulated system whose load is told apart.
pub const GUEST_CORES: usize = 4;
/// Ticks of the emulated system's clock in a millisecond of its time.
const GUEST_TICKS_PER_MS: f64 = 268111.856;
const MOST_THREADS: usize = 12;
/// Scopes inside each other. Deeper ones count for the one around them.
const MOST_SCOPES: usize = 12;

pub const CATEGORIES: [Category; 13] = [
    Category::Guest,
    Category::GpuEmulation,
    Category::TextureUpload,
    Category::ShaderCompile,
    Category::Compose,
    Category::GpuReadback,
    Category::GpuWait,
    Category::GpuBehind,
    Category::RenderThread,
    Category::PresentQueue,
    Category::Limiter,
    Category::LimiterOvershoot,
    Category::OffCpu,
];
/// Nanoseconds by category. One can be negative for a moment, after [`ThreadState::move_time`].
pub type Times = [i64; CATEGORIES.len()];
type Ticks = [u64; GUEST_CORES];

impl Category {
    /// The thread is expected not to run in it.
    fn is_wait(self) -> bool {
        use Category::*;
        matches!(self, GpuReadback | GpuWait | GpuBehind | RenderThread | PresentQueue | Limiter | LimiterOvershoot)
    }
    fn short_name(self) -> &'static str {
        match self {
            Self::Guest => "cpu",
            Self::GpuEmulation => "gpu emu",
            Self::TextureUpload => "textures",
            Self::ShaderCompile => "shaders",
            Self::Compose => "compose",
            Self::GpuReadback => "readback",
            Self::GpuWait => "gpu wait",
            Self::GpuBehind => "gpu late",
            Self::RenderThread => "render thr",
            Self::PresentQueue => "present queue",
            Self::Limiter => "sleep",
            Self::LimiterOvershoot => "oversleep",
            Self::OffCpu => "off cpu",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Category(Category),
    /// More VBlanks of emulated time than usual.
    Game,
    /// The render thread waited for a pipeline.
    Pipeline,
    /// Handed over on time, and then the next image replaced it in the queue.
    Replaced,
    /// Handed over on time, and then the display took it later than usual.
    ShownLate,
    Unknown,
}
impl Cause {
    pub const COUNT: usize = CATEGORIES.len() + 5;
    pub fn index(self) -> usize {
        match self {
            Self::Category(category) => category as usize,
            Self::Game => CATEGORIES.len(),
            Self::Pipeline => CATEGORIES.len() + 1,
            Self::Replaced => CATEGORIES.len() + 2,
            Self::ShownLate => CATEGORIES.len() + 3,
            Self::Unknown => CATEGORIES.len() + 4,
        }
    }
    pub fn name(self) -> &'static str {
        Self::NAMES[self.index()]
    }
    pub const NAMES: [&'static str; Self::COUNT] = [
        "emulated cpu",
        "gpu emulation",
        "texture upload",
        "shader compile",
        "screen compose",
        "gpu readback",
        "gpu wait",
        "gpu behind",
        "render thread",
        "present queue",
        "sleep",
        "oversleep",
        "off cpu",
        "game frame time",
        "pipeline compile",
        "image replaced",
        "shown late",
        "unknown",
    ];
    /// Neither the emulation's fault nor the game's.
    pub fn is_presentation(self) -> bool {
        matches!(self, Self::Replaced | Self::ShownLate)
    }
}

pub fn to_ms(time: i64) -> f64 {
    time as f64 / MS as f64
}

/// The last `N` of something. The first is the newest.
pub struct Recent<T, const N: usize>(pub VecDeque<T>);
impl<T, const N: usize> Recent<T, N> {
    pub const fn new() -> Self {
        Self(VecDeque::new())
    }
    pub fn push(&mut self, item: T) {
        self.0.truncate(N - 1);
        self.0.push_front(item);
    }
}

/// The middle one of the first [`USUAL_WINDOW`] values, and how many of them there were.
pub fn median<T: Ord + Copy + Default>(values: impl Iterator<Item = T>) -> Option<(T, usize)> {
    let mut window = [T::default(); USUAL_WINDOW];
    let mut count = 0;
    for (place, value) in window.iter_mut().zip(values) {
        *place = value;
        count += 1;
    }
    (count != 0).then(|| (*window[..count].select_nth_unstable(count / 2).1, count))
}

/// A period between two VBlanks.
pub struct VBlank {
    pub wall: i64,
    pub times: Times,
    /// Share of the period each emulated core was running a thread, in percent.
    pub guest_load: [u8; GUEST_CORES],
    /// Of the emulated time threads ran for: the share that ran after a thread had handed the GPU a command list and
    /// before that thread next waited, by that thread alone and by all threads, in percent.
    pub after_list_own: u8,
    pub after_list_all: u8,
}
/// A frame of the game.
#[derive(Clone, Copy)]
pub struct Frame {
    pub id: u32,
    pub finished: i64,
    pub interval: i64,
    pub vblanks: u32,
    /// Why it was late, if it was.
    pub hitch: Option<Cause>,
}
pub struct Hitch {
    pub when: i64,
    pub on_screen: bool,
    pub cause: Cause,
    pub duration: i64,
    /// Over the usual frame.
    pub excess: i64,
    /// Share of the excess explained by the cause, or 0 if that is not known.
    pub cause_time: i64,
    /// VBlanks of a hitch of the emulation, refreshes of one on screen.
    pub periods: u32,
}

/// Where a reader of the counters was at its last summary.
pub struct Seen {
    pub counts: Counts,
    pub vblanks: u64,
}

pub struct State {
    pub vblanks: Recent<VBlank, 128>,
    /// All so far.
    pub vblank_count: u64,
    pub seen: [Seen; READERS],
    pub frames: Recent<Frame, 256>,
    pub hitches: Recent<Hitch, 256>,
    pub screen: Screen,
    pub pacing: DisplayPacing,
    pub host_gpu: HostGpu,
    log_window: Option<i64>,
    logged: u32,
    last_summary: i64,
}
impl State {
    /// Not more than a few lines a second.
    pub fn may_log(&mut self, now: i64) -> bool {
        if self.log_window.is_none_or(|start| now - start >= SECOND) {
            self.log_window = Some(now);
            self.logged = 0;
        }
        self.logged += 1;
        self.logged <= MOST_LOGGED_PER_SECOND
    }
    /// The interval and the VBlanks of a usual frame.
    fn usual_frame(&self) -> Option<(i64, u32)> {
        let (interval, count) = median(self.frames.0.iter().map(|frame| frame.interval))?;
        let (vblanks, _) = median(self.frames.0.iter().map(|frame| frame.vblanks))?;
        (count >= MIN_HISTORY).then_some((interval, vblanks))
    }
}

pub struct Tracker {
    pub enabled: AtomicBool,
    pub counters: Counters,
    pub audio: AudioRing,
    pub state: Mutex<State>,
    pub game_frame: AtomicU32,
    /// Time other threads waited in [`ScopeMode::AnyThread`] scopes since the last VBlank.
    pub foreign_stall: AtomicI64,
    /// The app has the emulation paused, and it let it go on since the last VBlank.
    paused: AtomicBool,
    resumed: AtomicBool,
}

/// What [`Tracker::end_vblank`] has to say.
#[derive(Default)]
pub struct Report {
    pub lines: Vec<(Level, String)>,
    pub summary: Option<String>,
}

impl Tracker {
    pub const fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            counters: Counters::new(),
            audio: AudioRing::new(),
            state: Mutex::new(State {
                vblanks: Recent::new(),
                vblank_count: 0,
                seen: [const { Seen { counts: counters::NONE, vblanks: 0 } }; READERS],
                frames: Recent::new(),
                hitches: Recent::new(),
                screen: Screen::new(),
                pacing: DisplayPacing {
                    active: false,
                    locked: false,
                    overloaded: false,
                    speed: 0.0,
                    lead_ms: 0.0,
                    target_ms: 0.0,
                    work_ms: 0.0,
                    ready_ms: 0.0,
                    slips: 0,
                    misses: 0,
                },
                host_gpu: HostGpu { load: None, waited: 0.0, scale: 0.0, asked_scale: 0.0 },
                log_window: None,
                logged: 0,
                last_summary: 0,
            }),
            game_frame: AtomicU32::new(0),
            foreign_stall: AtomicI64::new(0),
            paused: AtomicBool::new(false),
            resumed: AtomicBool::new(false),
        }
    }

    pub fn note_paused(&self, paused: bool) {
        self.paused.store(paused, Relaxed);
        if !paused {
            self.resumed.store(true, Relaxed);
        }
    }

    /// Starts tracking on the calling thread, which becomes the emulation thread.
    fn begin_session(&self, thread: &mut ThreadState, reading: &Reading) {
        let mut state = self.state.lock();
        state.vblanks.0.clear();
        state.frames.0.clear();
        state.hitches.0.clear();
        state.screen.clear();
        state.last_summary = reading.now;
        drop(state);
        self.foreign_stall.store(0, Relaxed);

        thread.tracked = true;
        thread.last = *reading;
        thread.period = Period::default();
        thread.last_game_frame = self.game_frame.load(Relaxed);
        thread.skip_frame = true;
        thread.usual_times = None;
        thread.frame = FrameInProgress::default();
    }

    pub fn end_vblank(&self, thread: &mut ThreadState, reading: &Reading) -> Report {
        let mut report = Report::default();
        if !thread.tracked {
            self.begin_session(thread, reading);
            return report;
        }
        let now = reading.now;
        thread.flush_open_scopes(now);

        let last = std::mem::replace(&mut thread.last, *reading);
        let wall = now - last.now;
        let cpu_used = reading.cpu.zip(last.cpu).map(|(now, before)| now - before);
        if let Some((now, before)) = reading.run_delay.zip(last.run_delay) {
            thread.frame.run_delay += now - before;
        }
        let Period { mut times, guest_busy, guest_idle, after_list_own, after_list_all } = take(&mut thread.period);
        let pipeline_stall = self.foreign_stall.swap(0, Relaxed);
        let game_frame = self.game_frame.load(Relaxed);
        let by_the_app = self.resumed.swap(false, Relaxed) || self.paused.load(Relaxed);

        if wall >= DISCONTINUITY {
            report.lines.push(standstill(wall, cpu_used, by_the_app));
            thread.frame = FrameInProgress::default();
            thread.last_game_frame = game_frame;
            thread.skip_frame = true;
            return report;
        }

        // What the scopes do not cover is the emulated system, as far as the thread was running.
        let scoped: i64 = times.iter().sum();
        let waits: i64 = CATEGORIES.iter().filter(|category| category.is_wait()).map(|&at| times[at as usize]).sum();
        let off_cpu = cpu_used.map_or(0, |used| (wall - used - waits).clamp(0, wall));
        times[Category::OffCpu as usize] = off_cpu;
        times[Category::Guest as usize] = (wall - scoped - off_cpu).max(0);

        let frame = &mut thread.frame;
        for (sum, time) in frame.times.iter_mut().zip(times) {
            *sum += time;
        }
        for core in 0..GUEST_CORES {
            frame.guest_busy[core] += guest_busy[core];
            frame.guest_idle[core] += guest_idle[core];
        }
        frame.wall += wall;
        frame.longest_vblank = frame.longest_vblank.max(wall);
        frame.pipeline_stall += pipeline_stall;
        frame.vblanks += 1;
        if let Some(core) = reading.core {
            frame.cores |= 1 << (core & 31);
        }

        let all_busy: u64 = guest_busy.iter().sum();
        let share_of_busy = |ticks: u64| (ticks * 100).checked_div(all_busy).unwrap_or(0).min(100) as u8;
        let mut state = self.state.lock();
        state.vblank_count += 1;
        state.vblanks.push(VBlank {
            wall,
            times,
            guest_load: guest_load(&guest_busy, &guest_idle),
            after_list_own: share_of_busy(after_list_own),
            after_list_all: share_of_busy(after_list_all),
        });
        if game_frame != thread.last_game_frame {
            thread.last_game_frame = game_frame;
            let line = thread.finish_frame(&mut state, game_frame, now);
            report.lines.extend(line.map(|line| (Level::Info, line)));
        }
        if now - state.last_summary >= SUMMARY_INTERVAL {
            state.last_summary = now;
            report.summary = Some(self.summarize(&mut state, Reader::Log, now));
        }
        report
    }
}

/// Paused, the app was in the background, a state was loaded, or something on the host held the thread. Not a hitch to
/// count, but said: a standstill nobody asked for has to be found in the log, and how long the thread ran tells waiting
/// from working.
fn standstill(wall: i64, cpu_used: Option<i64>, by_the_app: bool) -> (Level, String) {
    let seconds = wall as f64 / 1e9;
    let ran = to_ms(cpu_used.unwrap_or(0));
    if by_the_app {
        (Level::Info, format!("Emulation stood still for {seconds:.1} s, paused by the app"))
    } else if cpu_used.is_some_and(|used| used >= wall / 2) {
        // Loading a state, as a rule.
        let line = format!(
            "Emulation stood still for {seconds:.1} s without the app pausing it, its thread at work for {ran:.0} ms of \
             that"
        );
        (Level::Info, line)
    } else {
        let line = format!(
            "Emulation stood still for {seconds:.1} s without the app pausing it: its thread ran for {ran:.0} ms of that \
             and waited for the rest"
        );
        (Level::Warn, line)
    }
}

/// Share of its time each emulated core was running a thread, in percent.
fn guest_load(busy: &Ticks, idle: &Ticks) -> [u8; GUEST_CORES] {
    std::array::from_fn(|core| (busy[core] * 100).checked_div(busy[core] + idle[core]).unwrap_or(0) as u8)
}

/// The categories that count, as `cpu 9.1, sleep 5.0`.
pub fn breakdown(times: &Times, divisor: f64) -> String {
    let mut text = String::new();
    for category in CATEGORIES {
        let ms = to_ms(times[category as usize]) / divisor;
        if ms >= 0.25 {
            let comma = if text.is_empty() { "" } else { ", " };
            let _ = write!(text, "{comma}{} {ms:.1}", category.short_name());
        }
    }
    text
}

/// What a scope has to do when it ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    Untracked,
    Tracked,
    Absorbing,
    /// On another thread than the emulation's, since then.
    Foreign(i64),
}

#[derive(Clone, Copy)]
struct OpenScope {
    category: Category,
    start: i64,
    children: i64,
}

/// A thread of the game and the emulated time it ran for in a game frame.
#[derive(Clone, Copy, Default)]
struct GuestThread {
    id: u32,
    priority: u32,
    core: usize,
    ticks: u64,
}

/// The VBlank period in progress.
#[derive(Default)]
struct Period {
    times: Times,
    /// Emulated time each core of the emulated system ran threads for, and had none to run.
    guest_busy: Ticks,
    guest_idle: Ticks,
    /// Emulated time that the thread of the last command list, and all threads, ran for while it had not waited yet.
    after_list_own: u64,
    after_list_all: u64,
}

/// The game frame in progress.
#[derive(Default)]
struct FrameInProgress {
    guest_busy: Ticks,
    guest_idle: Ticks,
    threads: [GuestThread; MOST_THREADS],
    thread_count: usize,
    times: Times,
    wall: i64,
    longest_vblank: i64,
    pipeline_stall: i64,
    run_delay: i64,
    vblanks: u32,
    /// Those of the host that the thread was seen on.
    cores: u32,
}
impl FrameInProgress {
    /// The threads of the game that ran for the longest, in emulated time.
    fn guest_threads(&self) -> String {
        let mut threads = self.threads;
        let threads = &mut threads[..self.thread_count];
        threads.sort_by_key(|thread| Reverse(thread.ticks));
        let line = |thread: &GuestThread| {
            let ms = thread.ticks as f64 / GUEST_TICKS_PER_MS;
            format!("{} (priority {}, core {}) {ms:.1} ms", thread.id, thread.priority, thread.core)
        };
        threads.iter().take(4).map(line).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Default)]
pub struct ThreadState {
    /// This is the emulation thread, and tracking is on.
    pub tracked: bool,
    absorbing: bool,
    scopes: [Option<OpenScope>; MOST_SCOPES],
    depth: usize,
    /// At the last VBlank.
    last: Reading,
    period: Period,
    /// The thread that last handed the GPU a command list, as long as it has run on since without waiting.
    list_thread: Option<u32>,
    frame: FrameInProgress,
    last_game_frame: u32,
    /// The frame in progress was not seen from its start.
    skip_frame: bool,
    /// Usual time per category of a game frame.
    usual_times: Option<Times>,
}

impl ThreadState {
    pub fn open(&mut self, category: Category, mode: ScopeMode, now: i64) -> Open {
        if !self.tracked {
            return if mode == ScopeMode::AnyThread { Open::Foreign(now) } else { Open::Untracked };
        }
        if self.absorbing || self.depth == MOST_SCOPES {
            return Open::Untracked;
        }
        self.scopes[self.depth] = Some(OpenScope { category, start: now, children: 0 });
        self.depth += 1;
        self.absorbing = mode == ScopeMode::Absorb;
        if self.absorbing { Open::Absorbing } else { Open::Tracked }
    }

    pub fn close(&mut self, open: Open, now: i64, foreign_stall: &AtomicI64) {
        match open {
            Open::Untracked => return,
            Open::Foreign(start) => {
                foreign_stall.fetch_add(now - start, Relaxed);
                return;
            }
            Open::Tracked => {}
            Open::Absorbing => self.absorbing = false,
        }
        self.depth -= 1;
        self.account(self.depth, now);
    }

    /// Puts down the time of a scope so far. The one around it does not have that time.
    fn account(&mut self, index: usize, now: i64) {
        let Some(scope) = &mut self.scopes[index] else { return };
        let elapsed = now - scope.start;
        self.period.times[scope.category as usize] += elapsed - scope.children;
        (scope.start, scope.children) = (now, 0);
        if let Some(Some(around)) = index.checked_sub(1).map(|around| &mut self.scopes[around]) {
            around.children += elapsed;
        }
    }

    /// Accounts the time of the scopes that are still open, as if they ended and started again.
    fn flush_open_scopes(&mut self, now: i64) {
        for index in (0..self.depth).rev() {
            self.account(index, now);
        }
    }

    pub fn move_time(&mut self, from: Category, to: Category, time: i64) {
        self.period.times[from as usize] -= time;
        self.period.times[to as usize] += time;
    }

    pub fn note_command_list_done(&mut self, thread: u32) {
        self.list_thread = Some(thread);
    }
    pub fn note_guest_thread_waits(&mut self, thread: u32) {
        if self.list_thread == Some(thread) {
            self.list_thread = None;
        }
    }
    pub fn note_guest_slice(&mut self, core: usize, idle: bool, id: u32, priority: u32, ticks: u64) {
        if core >= GUEST_CORES {
            return;
        }
        if idle {
            self.period.guest_idle[core] += ticks;
            return;
        }
        self.period.guest_busy[core] += ticks;
        if let Some(list_thread) = self.list_thread {
            self.period.after_list_all += ticks;
            if list_thread == id {
                self.period.after_list_own += ticks;
            }
        }
        let frame = &mut self.frame;
        if let Some(known) = frame.threads[..frame.thread_count].iter_mut().find(|thread| thread.id == id) {
            known.ticks += ticks;
        } else if let Some(free) = frame.threads.get_mut(frame.thread_count) {
            *free = GuestThread { id, priority, core, ticks };
            frame.thread_count += 1;
        }
    }

    /// Closes the game frame the emulation thread just handed over. Returns a line to log if it was a hitch.
    fn finish_frame(&mut self, state: &mut State, id: u32, now: i64) -> Option<String> {
        let done = take(&mut self.frame);
        if take(&mut self.skip_frame) {
            return None;
        }
        let interval = done.wall;
        let mut frame = Frame { id, finished: now, interval, vblanks: done.vblanks, hitch: None };
        let usual_vblank = median(state.vblanks.0.iter().map(|vblank| vblank.wall)).map_or(0, |(wall, _)| wall);
        let mut log_line = None;
        let mut hitch_ms = 0;

        let Some(usual_times) = &mut self.usual_times else {
            self.usual_times = Some(done.times);
            state.frames.push(frame);
            trace_frame(&frame, 0);
            return None;
        };
        match state.usual_frame() {
            // Late by a good part of a VBlank period: an image is shown for a period more.
            Some((usual_interval, usual_vblanks)) if interval - usual_interval > usual_vblank * 2 / 5 => {
                let excess = interval - usual_interval;
                hitch_ms = excess / MS;
                // Part of the excess that is the game taking more VBlanks, in emulated time.
                let game_part = i64::from(done.vblanks.saturating_sub(usual_vblanks)) * usual_vblank;
                let (cause, cause_time) = find_cause(&done, usual_times, excess, game_part, usual_vblank);
                frame.hitch = Some(cause);
                state.hitches.push(Hitch {
                    when: now,
                    on_screen: false,
                    cause,
                    duration: interval,
                    excess,
                    cause_time,
                    periods: done.vblanks,
                });
                if state.may_log(now) {
                    let load = guest_load(&done.guest_busy, &done.guest_idle).map(|load| format!("{load}%")).join(" ");
                    log_line = Some(format!(
                        "Hitch: frame {id} took {:.1} ms over {} vblanks (usual {:.1} over {usual_vblanks}): {} +{:.1} \
                         ms | {} | longest vblank {:.1}, pipeline stall {:.1}, cores {:#x}, ready without a processor \
                         {:.1} | emulated cores busy {load} | threads {}",
                        to_ms(interval),
                        done.vblanks,
                        to_ms(usual_interval),
                        cause.name(),
                        to_ms(cause_time),
                        breakdown(&done.times, 1.0),
                        to_ms(done.longest_vblank),
                        to_ms(done.pipeline_stall),
                        done.cores,
                        to_ms(done.run_delay),
                        done.guest_threads()
                    ));
                }
            }
            _ => {
                for (usual, time) in usual_times.iter_mut().zip(done.times) {
                    *usual += (time - *usual) / 8;
                }
            }
        }
        state.frames.push(frame);
        trace_frame(&frame, hitch_ms);
        log_line
    }
}

fn trace_frame(frame: &Frame, hitch_ms: i64) {
    trace_counter("azahar.frame_interval_us", frame.interval / 1000);
    trace_counter("azahar.frame_vblanks", frame.vblanks.into());
    trace_counter("azahar.hitch_ms", hitch_ms);
}

/// Why a frame was late, and how much of the excess that explains.
fn find_cause(
    frame: &FrameInProgress,
    usual_times: &Times,
    excess: i64,
    game_part: i64,
    usual_vblank: i64,
) -> (Cause, i64) {
    // The other part is the host being late for its VBlanks.
    let lateness = frame.wall - i64::from(frame.vblanks) * usual_vblank;
    if game_part > 0 && game_part >= lateness {
        return (Cause::Game, game_part);
    }
    let (mut cause, mut cause_time) = (Cause::Unknown, 0);
    for category in CATEGORIES.into_iter().filter(|&category| category != Category::Limiter) {
        let grown = frame.times[category as usize] - usual_times[category as usize];
        if grown > cause_time {
            (cause, cause_time) = (Cause::Category(category), grown);
        }
    }
    if cause_time * 4 < excess {
        (cause, cause_time) = (Cause::Unknown, 0);
    }
    // A render thread that waits for a pipeline makes this thread wait for it, or for the GPU, in turn.
    let waited = match cause {
        Cause::Category(category) => category.is_wait(),
        _ => true,
    };
    if waited && frame.pipeline_stall * 2 >= excess {
        return (Cause::Pipeline, frame.pipeline_stall);
    }
    (cause, cause_time)
}
