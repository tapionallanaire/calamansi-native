//! The game's speed: what paces it, fast forward and the speed limit, pictures in between, and the measurements of
//! all of it. `NativeTitleSession::step_frame` tells `Performance` what each frame did; the frontend's loop asks it
//! when the next one is due.

use crate::gates::ResolvedProfileEnv;
use crate::pacing::{
    console_frame, next_deadline, percentiles, FastForwardSkip, Lateness, PanelRate, PanelWatch, TwinRest,
};
use serde::Serialize;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use zakuro_core::System;

/// The player's choices, from the frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaceSettings {
    /// Percent of the console's speed, 0 for as fast as the device can.
    pub speed: u32,
    /// Pictures shown a second at most.
    pub frame_cap: u32,
    pub interpolate: bool,
}

impl Default for PaceSettings {
    fn default() -> Self {
        Self { speed: 100, frame_cap: 60, interpolate: false }
    }
}

impl PaceSettings {
    pub fn clamped(self) -> Self {
        Self {
            speed: if self.speed == 0 { 0 } else { self.speed.clamp(25, 400) },
            frame_cap: self.frame_cap.clamp(10, 60),
            ..self
        }
    }

    /// The time one of the game's frames has, none without a limit.
    pub fn interval(self) -> Duration {
        if self.speed == 0 { Duration::ZERO } else { console_frame() * 100 / self.speed }
    }

    /// The fast forward level that may leave pictures undrawn. Without a limit there is no speed to miss, so all
    /// are drawn.
    fn level(self) -> u32 {
        self.speed / 100
    }

    fn normal(self) -> bool {
        self.speed == 100 && self.frame_cap == 60
    }
}

/// When the next frame starts.
#[derive(Debug, Clone, Copy)]
pub struct Due {
    pub at: Instant,
    /// Hit `at` closely, giving the core away in between, as nothing else (vsync) aligns the frame.
    pub exact: bool,
}

impl Due {
    pub fn wait(self) {
        let margin = if self.exact { Duration::from_micros(1_500) } else { Duration::ZERO };
        let left = self.at.saturating_duration_since(Instant::now());
        // shorter sleeps than half a millisecond overshoot more than they wait
        if left > margin + Duration::from_micros(500) {
            std::thread::sleep(left - margin);
        }
        while self.exact && Instant::now() < self.at {
            std::thread::yield_now();
        }
    }
}

/// The last second, for the performance display.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct PerfStats {
    /// Percent of the console's speed, from the console's own clock.
    pub speed_pct: f32,
    /// Pictures the game itself drew (30 in a 30 fps game), and the different ones that went up.
    pub game_fps: f32,
    pub distinct_fps: f32,
    pub shown_fps: f32,
    pub worst_ms: f32,
    pub slow_frames: u32,
    /// Shader programs and pipelines compiled.
    pub compiles: u32,
    /// The game thread's own processor time per frame.
    pub cpu_ms: f32,
    /// p50, p95 and p99 of the last 300 frames.
    pub frame_ms: [f32; 3],
    /// Screens read back to the CPU in the last 300 frames, top and bottom.
    pub cpu_screens: [u32; 2],
    pub skipped_per_drawn: u32,
    pub interpolating: bool,
    pub display_paced: bool,
}

impl PerfStats {
    /// Different pictures a second; the game's own count while the CPU draws the screens, which the engine does not
    /// tell apart.
    pub fn picture_fps(&self) -> f32 {
        if self.distinct_fps > 0.0 { self.distinct_fps } else { self.game_fps }
    }
}

/// Times between the game's pictures in microseconds, a ring the display reads without the session's lock.
const RING: usize = 256;
static PICTURE_TIMES: [AtomicU32; RING] = [const { AtomicU32::new(0) }; RING];
static PICTURES: AtomicU32 = AtomicU32::new(0);

fn record_picture(time: Duration) {
    let at = PICTURES.load(Relaxed);
    PICTURE_TIMES[at as usize % RING].store(time.as_micros().min(u128::from(u32::MAX)) as u32, Relaxed);
    PICTURES.store(at.wrapping_add(1), Relaxed);
}

/// The newest `count` times between the game's pictures, oldest first, in microseconds.
pub fn picture_times(count: usize) -> Vec<u32> {
    let end = PICTURES.load(Relaxed);
    let count = (count.min(RING) as u32).min(end);
    (end - count..end).map(|at| PICTURE_TIMES[at as usize % RING].load(Relaxed)).collect()
}

/// The calling thread and the workers it waits on, for Android's performance hints. Call it on the thread that
/// steps the game; the worker pool starts here when it hasn't yet.
pub fn work_threads() -> Vec<i32> {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        extern "C" {
            fn gettid() -> i32;
        }
        // SAFETY: gettid has no preconditions, here and on each worker
        let own = unsafe { gettid() };
        let workers = rayon::broadcast(|_| unsafe { gettid() });
        std::iter::once(own).chain(workers.into_iter().filter(|&worker| worker != own)).collect()
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    Vec::new()
}

/// The calling thread's processor time, context switches and page faults: a long frame with little processor time
/// waited, was preempted (involuntary switches) or paged in (major faults) rather than worked.
#[derive(Clone, Copy, Default)]
struct ThreadUsage {
    cpu: Duration,
    voluntary: i64,
    involuntary: i64,
    major_faults: i64,
}

impl ThreadUsage {
    #[cfg(all(any(target_os = "android", target_os = "linux"), target_pointer_width = "64"))]
    fn now() -> Self {
        #[repr(C)]
        #[derive(Default)]
        struct Timeval {
            seconds: i64,
            micros: i64,
        }
        /// struct rusage on 64-bit Linux
        #[repr(C)]
        #[derive(Default)]
        struct Rusage {
            user: Timeval,
            system: Timeval,
            counts: [i64; 14],
        }
        extern "C" {
            fn getrusage(who: i32, usage: *mut Rusage) -> i32;
        }
        const RUSAGE_THREAD: i32 = 1;
        let mut usage = Rusage::default();
        // SAFETY: getrusage only writes the struct it is given, laid out as the kernel's
        if unsafe { getrusage(RUSAGE_THREAD, &mut usage) } != 0 {
            return Self::default();
        }
        let time = |t: &Timeval| Duration::from_micros((t.seconds * 1_000_000 + t.micros).max(0) as u64);
        // counts: maxrss ixrss idrss isrss minflt majflt nswap inblock oublock msgsnd msgrcv nsignals nvcsw nivcsw
        Self {
            cpu: time(&usage.user) + time(&usage.system),
            major_faults: usage.counts[5],
            voluntary: usage.counts[12],
            involuntary: usage.counts[13],
        }
    }

    #[cfg(not(all(any(target_os = "android", target_os = "linux"), target_pointer_width = "64")))]
    fn now() -> Self {
        Self::default()
    }

    fn since(self, before: Self) -> Self {
        Self {
            cpu: self.cpu.saturating_sub(before.cpu),
            voluntary: self.voluntary - before.voluntary,
            involuntary: self.involuntary - before.involuntary,
            major_faults: self.major_faults - before.major_faults,
        }
    }
}

/// Counters that only go up, read at the start of each second.
#[derive(Clone, Copy)]
struct Counters {
    cycles: u64,
    game: u64,
    distinct: u64,
    compiles: [u32; 2],
}

impl Counters {
    fn now(cycles: u64) -> Self {
        Self {
            cycles,
            game: zakuro_core::GAME_FRAMES.load(Relaxed),
            distinct: zakuro_core::DISTINCT_PICTURES.load(Relaxed),
            compiles: compiles(),
        }
    }
}

fn compiles() -> [u32; 2] {
    [zakuro_gpu::PIPELINES_COMPILED.load(Relaxed), zakuro_gpu::PROGRAMS_COMPILED.load(Relaxed)]
}

/// The second being measured.
struct Second {
    since: Instant,
    from: Counters,
    frames: u32,
    shown: u32,
    slow: u32,
    worst: Duration,
    cpu: Duration,
}

impl Second {
    fn new(since: Instant, from: Counters) -> Self {
        Self { since, from, frames: 0, shown: 0, slow: 0, worst: Duration::ZERO, cpu: Duration::ZERO }
    }
}

pub struct Performance {
    settings: PaceSettings,
    lateness: Lateness,
    exact: bool,
    /// Let vsync pace the game at its normal speed (CALAMANSI_DISPLAY_PACE).
    display_pace: bool,
    hints: bool,
    /// Frame generation shows pictures of its own between the game's.
    generating: bool,
    panel: PanelWatch,
    deadline: Instant,
    next_present: Instant,
    /// The last present was left out or failed, so no vsync wait paced that frame.
    unpaced: bool,
    due: Due,
    skip: FastForwardSkip,
    twins: TwinRest,
    /// This frame's start and measurements.
    started: Instant,
    usage: ThreadUsage,
    work: Duration,
    last_frame: Duration,
    vsync_waited: bool,
    /// The game's last picture, for `record_picture`.
    pictures: u64,
    picture_at: Instant,
    /// The console's clock after the last frame.
    cycles: u64,
    second: Second,
    /// The game's speed in the last second, unknown right after a change of the one asked for.
    measured_speed: Option<f64>,
    /// Whole frames and their emulation alone, as vsync's wait hides in the first.
    samples: Vec<f32>,
    work_samples: Vec<f32>,
    cpu_screens: [u32; 2],
    hitch_at: Option<Instant>,
    hitch_compiles: [u32; 2],
    stats: PerfStats,
}

impl Performance {
    const SAMPLES: usize = 300;

    pub fn new(env: &ResolvedProfileEnv) -> Self {
        let is = |key: &str, value: &str| env.active_switches.iter().any(|s| s.key == key && s.value == value);
        // a present mode named for this run or game goes before the display's pace
        let present_mode_chosen = env.active_switches.iter().any(|s| {
            s.key == "ZAKURO_PRESENT_MODE" && s.value != "fifo" && matches!(s.source.as_str(), "explicit" | "profile")
        });
        let exact = env.frame_pace == "hybrid";
        let now = Instant::now();
        PICTURES.store(0, Relaxed);
        Self {
            settings: PaceSettings::default(),
            lateness: if is("CALAMANSI_PACE_DEBT", "1") {
                Lateness::KeepOneStep
            } else {
                Lateness::RestartAfter(if exact { 1 } else { 2 })
            },
            exact,
            display_pace: is("CALAMANSI_DISPLAY_PACE", "1") && !present_mode_chosen,
            hints: is("CALAMANSI_PERF_HINTS", "1"),
            generating: false,
            panel: PanelWatch::new(now),
            deadline: now,
            next_present: now,
            unpaced: false,
            due: Due { at: now, exact },
            skip: FastForwardSkip::default(),
            twins: TwinRest::new(console_frame()),
            started: now,
            usage: ThreadUsage::default(),
            work: Duration::ZERO,
            last_frame: Duration::ZERO,
            vsync_waited: false,
            pictures: zakuro_core::GAME_FRAMES.load(Relaxed),
            picture_at: now,
            cycles: 0,
            second: Second::new(now, Counters::now(0)),
            measured_speed: None,
            samples: Vec::with_capacity(Self::SAMPLES),
            work_samples: Vec::with_capacity(Self::SAMPLES),
            cpu_screens: [0; 2],
            hitch_at: None,
            hitch_compiles: compiles(),
            stats: PerfStats::default(),
        }
    }

    pub fn set(&mut self, settings: PaceSettings) {
        let settings = settings.clamped();
        if settings != self.settings {
            log::info!(
                "PACE speed={}% cap={} interpolate={}",
                settings.speed, settings.frame_cap, settings.interpolate
            );
            self.settings = settings;
            self.deadline = Instant::now();
            self.restart_second(self.deadline);
        }
    }

    /// Whether the frontend may ask the system for steady clocks (CALAMANSI_PERF_HINTS).
    pub fn wants_hints(&self) -> bool {
        self.hints
    }

    /// The last frame's emulation time. The present is left out: under vsync it holds the wait, which would read as
    /// a full frame and push the clocks up for nothing.
    pub fn work(&self) -> Duration {
        self.work
    }

    pub fn due(&self) -> Due {
        self.due
    }

    pub fn stats(&self) -> PerfStats {
        self.stats
    }

    /// The speed sound plays at: the game's real one while it isn't meant to run at the normal one, so it keeps up
    /// in fast forward and doesn't run dry when the device can't reach the speed asked for.
    pub fn audio_speed(&self) -> f64 {
        if self.settings.speed == 100 {
            return 1.0;
        }
        let asked = if self.settings.speed == 0 { 2.0 } else { f64::from(self.settings.speed) / 100.0 };
        self.measured_speed.unwrap_or(asked).clamp(0.25, 8.0)
    }

    /// The window changed, and the panel may have too.
    pub fn surface_changed(&mut self) {
        self.panel = PanelWatch::new(Instant::now());
    }

    /// Whether the presenter should let vsync pace frames. It stays on in fast forward, where fewer frames go up than
    /// the panel shows, as changing the mode costs a new swapchain. Frame generation can't do without.
    pub fn wants_vsync(&self) -> bool {
        self.generating || self.display_pace && self.panel.rate != PanelRate::Slower
    }

    /// Whether frame generation shows its pictures, which replaces those of the interpolation.
    pub fn generate(&mut self, on: bool) {
        if self.generating != on {
            self.generating = on;
            // with two pictures a frame the panel looked slower than it is
            self.surface_changed();
        }
    }

    pub fn normal(&self) -> bool {
        self.settings.normal()
    }

    fn display_paced(&self) -> bool {
        self.wants_vsync() && self.settings.normal()
    }

    /// The console's clock jumped, which says nothing about the game's speed.
    pub fn state_loaded(&mut self, cycles: u64) {
        self.cycles = cycles;
        self.restart_second(Instant::now());
    }

    fn restart_second(&mut self, now: Instant) {
        self.second = Second::new(now, Counters::now(self.cycles));
        self.measured_speed = None;
    }

    /// Before a frame's emulation.
    pub fn begin(&mut self, system: &mut System) {
        // not at other speeds: pictures in between are made from draws that the frame skip may leave out
        let interpolate = self.settings.interpolate && self.settings.normal() && !self.generating && system.gpu.shows_directly();
        if system.gpu.interpolates() != interpolate {
            system.set_interpolation(interpolate);
            system.twins_allowed = true;
            self.twins = TwinRest::new(console_frame());
        }
        for part in &zakuro_gpu::FRAME_NS {
            part.store(0, Relaxed);
        }
        self.vsync_waited = false;
        self.usage = ThreadUsage::now();
        self.started = Instant::now();
        // the loop stood still (paused), which says nothing about the game's speed
        if self.started.saturating_duration_since(self.due.at) > Duration::from_millis(500) {
            self.restart_second(self.started);
        }
    }

    /// After a frame's emulation.
    pub fn emulated(&mut self, system: &mut System) {
        self.work = self.started.elapsed();
        self.usage = ThreadUsage::now().since(self.usage);
        if system.gpu.interpolates() {
            system.twins_allowed = self.twins.refresh(self.work, self.last_frame);
        }
        let skip = self.skip.refresh(self.settings.level(), self.work, self.settings.interval());
        if skip != self.stats.skipped_per_drawn {
            self.stats.skipped_per_drawn = skip;
            system.gpu.set_frame_skip(skip);
        }
        self.stats.interpolating = system.gpu.interpolates();
        let pictures = zakuro_core::GAME_FRAMES.load(Relaxed);
        let new = pictures.wrapping_sub(self.pictures).min(8) as u32;
        if new > 0 {
            let now = Instant::now();
            // several in one frame share its time
            let each = now.duration_since(self.picture_at) / new;
            // a pause is no frame
            if each < Duration::from_secs(1) {
                (0..new).for_each(|_| record_picture(each));
            }
            (self.pictures, self.picture_at) = (pictures, now);
        }
    }

    /// Whether this frame's picture goes up: all do, up to the frame cap.
    pub fn wants_present(&mut self) -> bool {
        if self.settings.speed != 0 && self.settings.speed <= 100 && self.settings.frame_cap == 60 {
            return true;
        }
        let now = Instant::now();
        // half a frame early is on time, or jitter would leave a picture out now and then
        if now + self.settings.interval() / 2 < self.next_present {
            return false;
        }
        self.next_present = (self.next_present + Duration::from_secs(1) / self.settings.frame_cap).max(now);
        true
    }

    pub fn read_back(&mut self, screen: usize) {
        self.cpu_screens[screen] += 1;
    }

    /// The picture went up, after waiting for vsync where `waited` says so, as one of `pictures` that did.
    pub fn presented(&mut self, waited: bool, pictures: u32) {
        self.second.shown += pictures;
        self.vsync_waited = waited;
    }

    /// After the present or in its place. Works out when the next frame is due.
    pub fn end(&mut self, cycles: u64) {
        let now = Instant::now();
        self.cycles = cycles;
        let frame = now.duration_since(self.started);
        self.last_frame = frame;
        self.measure(now, frame, cycles);

        let paced = self.vsync_waited && self.display_paced();
        // a picture left out has no vsync wait: it and the one after it both take a 60 Hz refresh by the timer, as
        // a shorter step for one of them would drift against the panel
        let timed = !paced || self.unpaced;
        self.unpaced = !paced;
        let step = if paced {
            self.panel.frame(now, self.work);
            // vsync paces, and the timer only stops a faster panel from running the game faster
            let fps = if timed || self.panel.rate == PanelRate::Faster { 60.0 } else { 61.0 };
            Duration::from_secs_f64(1.0 / fps)
        } else {
            self.panel.restart(now);
            if self.display_paced() { Duration::from_secs_f64(1.0 / 60.0) } else { self.settings.interval() }
        };
        self.stats.display_paced = paced;
        self.deadline = next_deadline(self.deadline, now, step, self.lateness);
        self.due = Due {
            at: self.deadline,
            exact: self.exact && !(paced && self.panel.rate == PanelRate::Console),
        };
    }

    fn measure(&mut self, now: Instant, frame: Duration, cycles: u64) {
        let ms = |d: Duration| d.as_secs_f32() * 1000.0;
        let second = &mut self.second;
        second.frames += 1;
        second.worst = second.worst.max(frame);
        second.slow += u32::from(frame > Duration::from_millis(20));
        second.cpu += self.usage.cpu;
        self.samples.push(ms(frame));
        self.work_samples.push(ms(self.work));
        if frame > Duration::from_millis(25) && self.hitch_at.is_none_or(|at| now - at >= Duration::from_secs(1)) {
            self.hitch_at = Some(now);
            self.log_hitch(frame);
        }
        let elapsed = now.duration_since(self.second.since);
        if elapsed >= Duration::from_secs(1) {
            let counters = Counters::now(cycles);
            let (second, from) = (&self.second, self.second.from);
            let per_second = |count: u64| (count as f64 / elapsed.as_secs_f64()) as f32;
            self.stats = PerfStats {
                speed_pct: per_second(cycles.saturating_sub(from.cycles)) / 268_111_856.0 * 100.0,
                game_fps: per_second(counters.game.wrapping_sub(from.game)),
                distinct_fps: per_second(counters.distinct.wrapping_sub(from.distinct)),
                shown_fps: per_second(u64::from(second.shown)),
                worst_ms: ms(second.worst),
                slow_frames: second.slow,
                compiles: new_compiles(from.compiles, counters.compiles).iter().sum(),
                cpu_ms: ms(second.cpu / second.frames),
                ..self.stats
            };
            self.measured_speed = Some(f64::from(self.stats.speed_pct) / 100.0);
            self.second = Second::new(now, counters);
        }
        if self.samples.len() == Self::SAMPLES {
            self.stats.frame_ms = percentiles(&mut self.samples);
            self.stats.cpu_screens = std::mem::take(&mut self.cpu_screens);
            self.samples.clear();
            let [emu_p50, emu_p95, emu_p99] = percentiles(&mut self.work_samples);
            self.work_samples.clear();
            let [p50, p95, p99] = self.stats.frame_ms;
            let s = &self.stats;
            let ([fence, acquire, submit, queue], presents) = zakuro_gpu::backend::vulkan::take_present_stats();
            let (waits, wait_time, reads, read_time) = zakuro_gpu::take_wait_stats();
            log::info!(
                "PERF300 speed={:.1}% game_fps={:.1} distinct_fps={:.1} shown_fps={:.1} frame_p50={p50:.2} frame_p95={p95:.2} frame_p99={p99:.2} emu_p50={emu_p50:.2} emu_p95={emu_p95:.2} emu_p99={emu_p99:.2} worst_ms={:.1} cpu_ms={:.2} compiles={} cpu_screens={}/{} undrawn={} interpolating={} twins_rested={} display_paced={} panel={:?} presents={presents} fence_ms={fence:.2} acquire_ms={acquire:.2} submit_ms={submit:.2} queue_ms={queue:.2} gpu_waits={waits}/{:.1}ms readbacks={reads}/{:.1}ms",
                s.speed_pct, s.game_fps, s.distinct_fps, s.shown_fps, s.worst_ms, s.cpu_ms, s.compiles,
                s.cpu_screens[0], s.cpu_screens[1], s.skipped_per_drawn, s.interpolating, self.twins.take_rested(),
                s.display_paced, self.panel.rate, ms(wait_time), ms(read_time),
            );
        }
    }

    /// One long frame: how it split, what compiled since the last one, and whether the thread worked or waited.
    fn log_hitch(&mut self, frame: Duration) {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let compiled = compiles();
        let [pipelines, programs] = new_compiles(self.hitch_compiles, compiled);
        self.hitch_compiles = compiled;
        let parts: Vec<String> = zakuro_gpu::FRAME_PARTS
            .iter()
            .zip(&zakuro_gpu::FRAME_NS)
            .map(|(name, ns)| format!("{name}={:.2}", ns.load(Relaxed) as f64 / 1e6))
            .collect();
        log::info!(
            "HITCH total_ms={:.2} emu_ms={:.2} present_ms={:.2} parts_ms[{}] pipelines_compiled={pipelines} programs_compiled={programs} cpu_ms={:.2} voluntary_switches={} involuntary_switches={} major_faults={}",
            ms(frame), ms(self.work), ms(frame.saturating_sub(self.work)), parts.join(" "),
            ms(self.usage.cpu), self.usage.voluntary, self.usage.involuntary, self.usage.major_faults,
        );
    }
}

fn new_compiles(before: [u32; 2], now: [u32; 2]) -> [u32; 2] {
    [now[0].wrapping_sub(before[0]), now[1].wrapping_sub(before[1])]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gates::ResolvedSwitch;

    fn env(switches: &[(&str, &str, &str)]) -> ResolvedProfileEnv {
        ResolvedProfileEnv {
            title_id_hex: String::new(),
            profile_baseline: 0,
            max_epoch: 6,
            holds: Vec::new(),
            frame_pace: "hybrid".to_owned(),
            bg_pause: true,
            driver_warning: None,
            active_switches: switches
                .iter()
                .map(|&(key, value, source)| ResolvedSwitch {
                    key: key.to_owned(),
                    value: value.to_owned(),
                    source: source.to_owned(),
                    reason: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_30_fps_game_reads_30_however_often_it_is_shown() {
        let on_gpu = PerfStats { game_fps: 30.0, distinct_fps: 30.0, shown_fps: 60.0, ..Default::default() };
        assert_eq!(on_gpu.picture_fps(), 30.0);
        let by_cpu = PerfStats { distinct_fps: 0.0, ..on_gpu };
        assert_eq!(by_cpu.picture_fps(), 30.0);
    }

    #[test]
    fn settings_are_kept_in_range_and_scale_the_interval() {
        let at = |speed, frame_cap| PaceSettings { speed, frame_cap, interpolate: false }.clamped();
        assert_eq!((at(0, 60).interval(), at(0, 60).level()), (Duration::ZERO, 0));
        assert_eq!(at(100, 60).interval(), console_frame());
        assert_eq!((at(150, 60).level(), at(200, 60).level(), at(300, 60).level()), (1, 2, 3));
        assert_eq!((at(3, 0).speed, at(9_999, 0).speed, at(100, 0).frame_cap, at(100, 500).frame_cap), (25, 400, 10, 60));
    }

    #[test]
    fn vsync_paces_only_at_the_normal_speed_and_where_no_other_mode_was_chosen() {
        let on = ("CALAMANSI_DISPLAY_PACE", "1", "default");
        let mut perf = Performance::new(&env(&[on, ("ZAKURO_PRESENT_MODE", "mailbox", "default")]));
        assert!(perf.wants_vsync() && perf.display_paced());
        perf.set(PaceSettings { speed: 200, ..Default::default() });
        assert!(perf.wants_vsync() && !perf.display_paced());
        assert!(!Performance::new(&env(&[on, ("ZAKURO_PRESENT_MODE", "mailbox", "explicit")])).wants_vsync());
        let mut perf = Performance::new(&env(&[("CALAMANSI_DISPLAY_PACE", "0", "gate")]));
        assert!(!perf.wants_vsync());
        perf.generate(true);
        assert!(perf.wants_vsync() && perf.display_paced());
    }

    #[test]
    fn a_vsync_frame_gets_a_61_hz_ceiling_and_a_left_out_one_a_60_hz_step() {
        let mut perf = Performance::new(&env(&[("CALAMANSI_DISPLAY_PACE", "1", "default"), ("CALAMANSI_PACE_DEBT", "1", "default")]));
        let mut step = |presented: bool| {
            let before = perf.deadline;
            perf.started = Instant::now();
            perf.vsync_waited = false;
            if presented {
                perf.presented(true, 1);
            }
            perf.end(0);
            (perf.deadline - before).as_secs_f64().recip().round()
        };
        assert_eq!([step(true), step(true), step(false), step(true), step(true)], [61.0, 61.0, 60.0, 60.0, 61.0]);
    }

    #[test]
    fn frame_cap_leaves_pictures_out_only_above_it() {
        let mut perf = Performance::new(&env(&[]));
        assert!((0..5).all(|_| perf.wants_present()));
        perf.set(PaceSettings { speed: 0, ..Default::default() });
        // no time passes between these, so only the first goes up
        assert_eq!((0..5).filter(|_| perf.wants_present()).count(), 1);
    }

    #[test]
    fn sound_follows_the_speed_asked_for_until_the_real_one_is_known() {
        let mut perf = Performance::new(&env(&[]));
        assert_eq!(perf.audio_speed(), 1.0);
        perf.set(PaceSettings { speed: 300, ..Default::default() });
        assert_eq!(perf.audio_speed(), 3.0);
    }
}
