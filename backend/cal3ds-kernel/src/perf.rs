// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-timing-pacing`: Event scheduler, CPU clock governor, frame limiter and performance statistics.
//!
//! Frame statistics, the frame limiter, and the policies that set clock and frame delay from them.

use crate::timing::REFRESH_HZ;
use cal3ds_api::Settings;
use cal3ds_api::pacing::Pacing;
use cal3ds_common::logging::Experiment;
pub(crate) use host::absorb_as_limiter;
use host::{now, overslept, sleep, thread_cpu_us};
use parking_lot::{Condvar, Mutex};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What the limiter needs of the host. The tests have a clock of their own.
#[cfg(not(test))]
mod host {
    use cal3ds_common::hitch_tracker::{Category, HitchScope, ScopeMode, hitch_scope, move_time};
    use std::time::{Duration, Instant};

    pub fn now() -> Instant {
        Instant::now()
    }
    pub fn sleep(time: Duration) {
        std::thread::sleep(time);
    }
    pub fn overslept(time: Duration) {
        move_time(Category::Limiter, Category::LimiterOvershoot, time);
    }
    pub fn absorb_as_limiter() -> HitchScope {
        hitch_scope(Category::Limiter, ScopeMode::Absorb)
    }
    /// Processor time that the calling thread has used so far, or 0 where the system does not say.
    pub fn thread_cpu_us() -> i64 {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::ffi::{c_int, c_long};
            #[repr(C)]
            struct TimeSpec {
                seconds: c_long,
                nanoseconds: c_long,
            }
            unsafe extern "C" {
                fn clock_gettime(clock: c_int, time: *mut TimeSpec) -> c_int;
            }
            const CLOCK_THREAD_CPUTIME_ID: c_int = 3;
            let mut time = TimeSpec { seconds: 0, nanoseconds: 0 };
            // SAFETY: `time` is a `timespec` of this ABI, and libc is always linked here.
            if unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut time) } == 0 {
                return time.seconds as i64 * 1_000_000 + time.nanoseconds as i64 / 1000;
            }
        }
        0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PerfResults {
    /// VBlanks per second.
    pub system_fps: f64,
    /// Frames the game submitted per second.
    pub game_fps: f64,
    /// Frames that Run-Ahead replayed without showing them.
    pub run_ahead_replay_fps: f64,
    /// Filled in by the owner of Run-Ahead. 0 is off.
    pub run_ahead_depth: u32,
    /// Seconds per VBlank, without the limiter. The next five are parts of it.
    pub time_vblank_interval: f64,
    /// Without IPC and GPU.
    pub time_svc: f64,
    /// Without GPU.
    pub time_ipc: f64,
    pub time_gpu: f64,
    /// Includes waits for the host GPU.
    pub time_swap: f64,
    pub time_remaining: f64,
    pub emulation_speed: f64,
    /// Bytes per second.
    pub artic_transmitted: f64,
    /// Bits of `PerfArticEventBits`.
    pub artic_events: u32,
}

/// `PerfArticEventBits`, for [`PerfStats::set_artic_event`].
pub mod artic_event {
    pub const SAVE_DATA: u32 = 1 << 0;
    pub const EXT_DATA: u32 = 1 << 1;
    pub const BOSS_EXT_DATA: u32 = 1 << 2;
    pub const SHARED_EXT_DATA: u32 = 1 << 3;
    pub const SYSTEM_SAVE_DATA: u32 = 1 << 4;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfSpan {
    Svc,
    Ipc,
    Gpu,
    Swap,
}

/// Counted since the last [`PerfStats::take`].
#[derive(Default)]
struct Counters {
    frame_time: Duration,
    system_frames: u32,
    game_frames: u32,
    replay_frames: u32,
    /// Of the calls that were timed.
    svc: Duration,
    ipc: Duration,
    gpu_in_timed_svc: Duration,
    gpu: Duration,
    swap: Duration,
    artic_bytes: u32,
}

pub struct PerfStats {
    pacing: Arc<Pacing>,
    title_id: u64,
    record_dir: Option<PathBuf>,
    /// Milliseconds of each frame, for an hour at most.
    history: Vec<f64>,

    reset_at: Instant,
    reset_emulated_us: i64,
    count: Counters,
    total_game_frames: u64,
    new_game_frame: bool,
    presented_us: i64,
    artic_events: u32,
    previous_artic_events: u32,

    frame_begin: Instant,
    previous_frame_end: Instant,
    last_frame_time: Duration,
    /// Of the last two frames, waits included. The last one comes first.
    frame_lengths: [Duration; 2],

    svc_count: u32,
    svc_timed: bool,
    /// By `PerfSpan`.
    span_begin: [Instant; 4],

    time_scale_updated: Instant,
    run_ahead_audio: bool,
    last: PerfResults,
}

impl PerfStats {
    /// One system call in this many is timed and stands for the others.
    ///
    /// A game makes tens of thousands of them a second, and reading the clock at both ends of each took 4% of all CPU
    /// time (Xenoblade Chronicles 3D on a Snapdragon 865, where reading the clock is a system call of the host).
    /// One in sixteen still cost 0.6% of the emulation thread, at 88,000 calls a second. The few calls that
    /// process GPU commands are far longer than the rest and would make the estimate jump: that part is timed
    /// every time, and kept out of what is scaled up.
    const SVC_SAMPLE_INTERVAL: u32 = 64;
    /// Booting has overhead that should not count.
    const IGNORED_FRAMES: usize = 5;
    const HISTORY_FRAMES: usize = 216_000;

    pub fn new(title_id: u64, pacing: Arc<Pacing>) -> Self {
        let start = now();
        Self {
            pacing,
            title_id,
            record_dir: None,
            history: Vec::new(),
            reset_at: start,
            reset_emulated_us: 0,
            count: Counters::default(),
            total_game_frames: 0,
            new_game_frame: true,
            presented_us: 0,
            artic_events: 0,
            previous_artic_events: 0,
            frame_begin: start,
            previous_frame_end: start,
            last_frame_time: Duration::ZERO,
            frame_lengths: [Duration::ZERO; 2],
            svc_count: 0,
            svc_timed: false,
            span_begin: [start; 4],
            time_scale_updated: start,
            run_ahead_audio: false,
            last: PerfResults::default(),
        }
    }
    /// Where the frame times go when the title ends: the log folder if `record_frame_times` is set.
    pub fn record_to(&mut self, dir: Option<PathBuf>) {
        self.record_dir = dir;
    }
    pub fn begin(&mut self, span: PerfSpan) {
        if span == PerfSpan::Svc {
            self.svc_timed = self.svc_count.is_multiple_of(Self::SVC_SAMPLE_INTERVAL);
            self.svc_count = self.svc_count.wrapping_add(1);
        }
        if self.svc_timed || matches!(span, PerfSpan::Gpu | PerfSpan::Swap) {
            self.span_begin[span as usize] = now();
        }
    }
    pub fn end(&mut self, span: PerfSpan) {
        if !self.svc_timed && matches!(span, PerfSpan::Svc | PerfSpan::Ipc) {
            return;
        }
        let taken = now() - self.span_begin[span as usize];
        match span {
            PerfSpan::Svc => {
                self.count.svc += taken;
                self.svc_timed = false;
            }
            PerfSpan::Ipc => self.count.ipc += taken,
            PerfSpan::Gpu => {
                self.count.gpu += taken;
                if self.svc_timed {
                    self.count.gpu_in_timed_svc += taken;
                }
            }
            PerfSpan::Swap => self.count.swap += taken,
        }
    }
    pub fn begin_system_frame(&mut self) {
        self.frame_begin = now();
    }
    /// Updates the frame time scales in [`Pacing`].
    pub fn end_system_frame(&mut self) {
        let end = now();
        let time = end - self.frame_begin;
        if self.history.len() < Self::HISTORY_FRAMES {
            self.history.push(time.as_secs_f64() * 1000.0);
        }
        self.count.frame_time += time;
        self.count.system_frames += 1;
        self.last_frame_time = time;
        self.frame_lengths = [end - self.previous_frame_end, self.frame_lengths[0]];
        self.previous_frame_end = end;

        self.pacing.last_frame_time_scale.set(self.frame_lengths[0].as_secs_f64() * REFRESH_HZ);
        self.update_stable_time_scale(end);
    }
    /// `System::GetStableFrameTimeScale`, which the sound goes by. From the speed over the last second or so rather
    /// than the length of the last frames, which swings with every frame a game does more of its work in.
    ///
    /// Producing sound more often takes it from the game faster than the game means to give it. A game that runs a
    /// little slow copes with that; one that stood still for a moment must not have its sound drained to make up
    /// for it. So the scale has a ceiling, below which sound slows down with the game after all, and it only
    /// rises gradually: by the time it could have risen far, the pause that made the speed look low is forgotten.
    fn update_stable_time_scale(&mut self, now: Instant) {
        const HIGHEST: f64 = 1.6;
        const RISE_PER_SECOND: f64 = 0.5;
        // The C++ updates it at each tick of the DSP, by 20 ms at most. A frame has three.
        const LONGEST_STEP: f64 = 0.06;

        let elapsed = (now - self.time_scale_updated).as_secs_f64().min(LONGEST_STEP);
        self.time_scale_updated = now;
        let speed = self.pacing.emulation_speed.get();
        let scale = &self.pacing.stable_frame_time_scale;
        if self.run_ahead_audio && (0.95..=1.05).contains(&speed) {
            // Keeps the DSP in step with the VBlank while Run-Ahead runs at the rate of the display (100.45% at 120.2 Hz).
            // Otherwise the music falls behind the picture, by some 270 ms a minute.
            scale.set(1.0);
            return;
        }
        let wanted = (1.0 / speed).clamp(0.1, HIGHEST);
        scale.set(wanted.min(scale.get() + RISE_PER_SECOND * elapsed));
    }
    /// Run-Ahead plays the sound (`IsRunAheadAudioActive`) and the speed limit is 100%.
    pub fn set_run_ahead_audio(&mut self, on: bool) {
        self.run_ahead_audio = on;
    }
    /// The game swapped buffers.
    pub fn end_game_frame(&mut self) {
        self.count.game_frames += 1;
        self.total_game_frames += 1;
        self.pacing.game_frames.store(self.total_game_frames, Relaxed);
        self.new_game_frame = true;
    }
    pub fn end_replay_frame(&mut self) {
        self.count.replay_frames += 1;
    }
    /// Since the title started.
    pub fn game_frames(&self) -> u64 {
        self.total_game_frames
    }
    /// Whether the game swapped buffers since the last call: if not, the picture is the one already shown.
    pub fn take_new_game_frame(&mut self) -> bool {
        std::mem::take(&mut self.new_game_frame)
    }
    /// Emulated time at a VBlank that was shown. Unlike the clock it does not go back when Run-Ahead does, so
    /// it is what [`take`](Self::take) wants.
    pub fn note_presented(&mut self, emulated_us: i64) {
        self.presented_us = emulated_us;
    }
    /// `None` before the first.
    pub fn last_presented_us(&self) -> Option<i64> {
        (self.presented_us > 0).then_some(self.presented_us)
    }
    /// Averages since the last call.
    pub fn take(&mut self, emulated_us: i64) -> PerfResults {
        let now = now();
        let interval = (now - self.reset_at).as_secs_f64().max(1e-9);
        let count = std::mem::take(&mut self.count);
        let per_frame =
            |seconds: f64| if count.system_frames == 0 { 0.0 } else { seconds / f64::from(count.system_frames) };
        let [frame_time, gpu, swap] = [count.frame_time, count.gpu, count.swap].map(|time| time.as_secs_f64());
        // The calls that were timed stand for all of them, except for the GPU part, which is timed in every call.
        let for_all_calls = |timed: Duration| {
            (timed.as_secs_f64() - count.gpu_in_timed_svc.as_secs_f64()) * f64::from(Self::SVC_SAMPLE_INTERVAL) + gpu
        };
        let svc = for_all_calls(count.svc);
        let ipc = for_all_calls(count.ipc);

        self.last = PerfResults {
            system_fps: f64::from(count.system_frames) / interval,
            game_fps: f64::from(count.game_frames) / interval,
            run_ahead_replay_fps: f64::from(count.replay_frames) / interval,
            run_ahead_depth: 0,
            time_vblank_interval: per_frame(frame_time),
            time_svc: per_frame(svc - ipc),
            time_ipc: per_frame(ipc - gpu),
            time_gpu: per_frame(gpu),
            time_swap: per_frame(swap),
            time_remaining: per_frame(frame_time - svc - swap),
            emulation_speed: ((emulated_us - self.reset_emulated_us) as f64 / interval / 1e6).max(0.0),
            artic_transmitted: f64::from(count.artic_bytes) / interval,
            artic_events: self.artic_events | self.previous_artic_events,
        };
        self.reset_at = now;
        self.reset_emulated_us = emulated_us;
        self.previous_artic_events &= self.artic_events;
        self.last
    }
    pub fn last(&self) -> PerfResults {
        self.last
    }
    /// Milliseconds per frame over the whole run, 0 before the sixth frame.
    pub fn mean_frame_time(&self) -> f64 {
        match self.counted_history() {
            [] => 0.0,
            times => times.iter().sum::<f64>() / times.len() as f64,
        }
    }
    fn counted_history(&self) -> &[f64] {
        self.history.get(Self::IGNORED_FRAMES..).unwrap_or_default()
    }
    /// Host time of the last system frame without the limiter's wait, for the performance hint of Android.
    pub fn last_system_frame_time(&self) -> Duration {
        self.last_frame_time
    }
    /// Mean length of the last two frames over that of the console. [`Pacing::last_frame_time_scale`] is that of the
    /// last one alone.
    pub fn two_frame_time_scale(&self) -> f64 {
        (self.frame_lengths[0] + self.frame_lengths[1]).as_secs_f64() / 2.0 * REFRESH_HZ
    }
    pub fn add_artic_traffic(&mut self, bytes: u32) {
        self.count.artic_bytes = self.count.artic_bytes.wrapping_add(bytes);
    }
    /// An event that ends before the next [`take`](Self::take) is still in its result.
    pub fn set_artic_event(&mut self, bit: u32, on: bool) {
        if on {
            self.artic_events |= bit;
            self.previous_artic_events |= bit;
        } else {
            self.artic_events &= !bit;
        }
    }
}

impl Drop for PerfStats {
    fn drop(&mut self) {
        let Some(dir) = self.record_dir.take().filter(|_| self.title_id != 0) else {
            return;
        };
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
        let path = dir.join(format!("{}_{:016X}.csv", utc_minute(seconds), self.title_id));
        let lines: String = self.counted_history().iter().map(|time| format!("{time}\n")).collect();
        if let Err(error) = std::fs::write(&path, lines) {
            log::error!("Cannot write {}: {error}", path.display());
        }
    }
}

/// `2026-01-31-23-59`. The C++ takes local time, for which `std` has nothing.
fn utc_minute(unix_seconds: u64) -> String {
    let (mut days, minutes) = (unix_seconds / 86_400, unix_seconds / 60 % 1440);
    let is_leap = |year: u64| year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let mut year = 1970;
    while days >= 365 + u64::from(is_leap(year)) {
        days -= 365 + u64::from(is_leap(year));
        year += 1;
    }
    let mut month = 0;
    for length in [31, 28 + u64::from(is_leap(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        month += 1;
        if days < length {
            break;
        }
        days -= length;
    }
    format!("{year}-{month:02}-{:02}-{:02}-{:02}", days + 1, minutes / 60, minutes % 60)
}

/// Lets the emulation run one frame at a time. The limiter waits on it, so the calls come from another thread or from
/// the wait callback.
#[derive(Default)]
pub struct FrameAdvance {
    on: AtomicBool,
    step: Mutex<bool>,
    stepped: Condvar,
}

impl FrameAdvance {
    pub fn is_on(&self) -> bool {
        self.on.load(Relaxed)
    }
    /// Must be off before the session ends, or the emulation thread keeps waiting.
    pub fn set(&self, on: bool) {
        if self.on.swap(on, Relaxed) && !on {
            self.advance();
        }
    }
    pub fn advance(&self) {
        *self.step.lock() = true;
        self.stepped.notify_one();
    }
}

/// Returns at the deadline it is given, and may work until then.
pub type WaitCallback = Box<dyn FnMut(Instant) + Send>;

/// Holds the emulation at the speed of the settings. Runs on the emulation thread after each frame.
pub struct FrameLimiter {
    pacing: Arc<Pacing>,
    wait: Option<WaitCallback>,
    advance: Arc<FrameAdvance>,

    // Settings.
    low_latency: bool,
    vsync: bool,
    realtime_audio: bool,
    /// Of the last call of `limit`.
    percent: f64,
    run_ahead_budget_us: i64,

    previous_emulated_us: i64,
    previous_wall: Instant,
    previous_cpu_us: i64,
    /// How far emulated time is ahead of real time, for the standard limiter.
    ahead_us: i64,
    /// Emulated time, work and CPU time.
    interval_us: [i64; 3],
    handover_us: i64,
    was_low_latency: bool,
    frame_delay: AutoFrameDelay,
    epoch: Instant,
    speed: SpeedMeter,
}

fn to_us(time: Duration) -> i64 {
    time.as_micros() as i64
}

impl FrameLimiter {
    pub fn new(pacing: Arc<Pacing>) -> Self {
        let start = now();
        let mut limiter = Self {
            pacing,
            wait: None,
            advance: Arc::default(),
            low_latency: false,
            vsync: false,
            realtime_audio: false,
            percent: 100.0,
            run_ahead_budget_us: 0,
            previous_emulated_us: 0,
            previous_wall: start,
            previous_cpu_us: 0,
            ahead_us: 0,
            interval_us: [0; 3],
            handover_us: 0,
            was_low_latency: false,
            frame_delay: AutoFrameDelay::new(),
            epoch: start,
            speed: SpeedMeter::default(),
        };
        limiter.configure(&Settings::default());
        limiter
    }
    /// Low latency, VSync and real-time sound. At the start and whenever the settings change.
    pub fn configure(&mut self, settings: &Settings) {
        self.low_latency = settings.low_latency_pacing();
        self.vsync = settings.use_vsync;
        self.realtime_audio = settings.enable_realtime_audio;
    }

    fn wait_for(&mut self, wanted: Duration) -> Instant {
        let start = now();
        match &mut self.wait {
            Some(wait) => wait(start + wanted),
            None => sleep(wanted),
        }
        let end = now();
        if end - start > wanted {
            overslept(end - start - wanted);
        }
        end
    }
    fn wait_for_frame_advance(&mut self) {
        let advance = self.advance.clone();
        if let Some(wait) = &mut self.wait {
            // In short steps, so that it can look for the frame advance in between.
            while !*advance.step.lock() {
                wait(now() + Duration::from_millis(2));
            }
        }
        let mut step = advance.step.lock();
        advance.stepped.wait_while(&mut step, |step| !*step);
        *step = false;
    }
    /// In place of [`limit`](Self::limit) after a state was saved or loaded: waits only if frames are advanced by hand.
    pub fn wait_once(&mut self) {
        self.handover_us = 0;
        if self.advance.is_on() {
            self.wait_for_frame_advance();
        }
    }
    /// Sleeps until the frame that ended at `emulated_us` is due. `percent` 0 means no limit.
    pub fn limit(&mut self, emulated_us: i64, percent: f64) {
        self.percent = percent;
        if self.advance.is_on() {
            self.frame_delay.reset();
            self.wait_for_frame_advance();
            return;
        }

        let mut now = now();
        let emulated = emulated_us - self.previous_emulated_us;
        let passed = to_us(now - self.previous_wall);
        let work = (passed - std::mem::take(&mut self.handover_us)).max(0);
        // Of that, what the thread spent running. The rest it waited, for the GPU or for a file.
        let cpu_time = thread_cpu_us();
        let cpu = if self.previous_cpu_us > 0 && cpu_time > self.previous_cpu_us {
            (cpu_time - self.previous_cpu_us).min(work)
        } else {
            0
        };
        self.previous_cpu_us = cpu_time;
        self.interval_us = [emulated, work, cpu];
        self.pacing.emulated_us.store(emulated.max(0) as u64, Relaxed);
        self.pacing.work_us.store(work as u64, Relaxed);

        let scale = percent / 100.0 * self.pacing.pacing_scale.get();
        let mut on_schedule = false;
        if percent == 0.0 {
            self.frame_delay.reset();
        } else {
            // The most that slow frames can leave to catch up on. More than about a frame at this speed would keep the
            // limiter from holding the speed; a high value takes longer to recover after a slow frame.
            let max_lag = (25_000.0 / scale) as i64;
            if self.low_latency != self.was_low_latency {
                self.was_low_latency = self.low_latency;
                self.frame_delay.reset();
                self.ahead_us = 0;
            }
            let sleep_us = if self.low_latency {
                self.frame_delay
                    .compute_sleep(&FrameDelayInput {
                        now_us: to_us(now - self.epoch),
                        emulated_us: emulated,
                        scale,
                        work_us: work,
                        cpu_us: cpu,
                        max_lag_us: max_lag,
                        vsync: self.vsync,
                        pacing_active: self.pacing.pacing_active.load(Relaxed),
                        min_budget_us: self.run_ahead_budget_us,
                    })
                    .sleep_us
            } else {
                let due = (emulated as f64 / scale) as i64;
                self.ahead_us = (self.ahead_us + due - passed).clamp(-max_lag, max_lag);
                self.ahead_us
            };
            on_schedule = sleep_us > 0;
            if on_schedule {
                let end = self.wait_for(Duration::from_micros(sleep_us as u64));
                if !self.low_latency {
                    self.ahead_us -= to_us(end - now);
                }
                now = end;
            }
        }

        let limit = if percent == 0.0 { 0.0 } else { scale };
        if let Some(speed) = self.speed.frame(now, emulated_us, on_schedule, limit) {
            self.pacing.emulation_speed.set(speed);
        }
        // Real-time sound is made faster than the emulation runs, by the scale.
        let realtime = self.realtime_audio || Experiment::RealtimeAudio.on();
        let audio_scale = if realtime { self.pacing.stable_frame_time_scale.get() } else { 1.0 };
        self.pacing.audio_production_speed.set(self.pacing.emulation_speed.get() * audio_scale);
        self.previous_emulated_us = emulated_us;
        self.previous_wall = now;
    }
    /// After the wait callback broke off a wait and the caller waited for the rest: the next interval starts now.
    /// [`Self::last_interval`] and the pacing stay those of the frame.
    pub fn finish_wait(&mut self) {
        let now = now();
        if !self.low_latency {
            self.ahead_us -= to_us(now - self.previous_wall);
        }
        self.previous_wall = now;
        self.previous_cpu_us = thread_cpu_us();
    }
    /// The next interval starts at this emulated time: after a rollback, a loaded state, or a frame of Run-Ahead that
    /// was not shown, so that the next one counts as a single VBlank. The real time that passed still counts.
    pub fn sync(&mut self, emulated_us: i64) {
        self.previous_emulated_us = emulated_us;
    }
    /// Called instead of the sleep, so that work can be done meanwhile.
    pub fn set_wait_callback(&mut self, wait: Option<WaitCallback>) {
        self.wait = wait;
    }
    /// To control the frame advance while the limiter waits for it.
    pub fn frame_advance(&self) -> Arc<FrameAdvance> {
        self.advance.clone()
    }
    pub fn set_frame_advancing(&mut self, on: bool) {
        self.advance.set(on);
    }
    pub fn advance_frame(&mut self) {
        self.advance.advance();
    }
    /// Time the replay frames of Run-Ahead will need, which the limiter leaves free. Zero without Run-Ahead.
    pub fn set_run_ahead_budget(&mut self, budget: Duration) {
        self.run_ahead_budget_us = to_us(budget);
    }
    /// Right before the picture is queued: holds back a frame without a rollback, which is done early, until about its
    /// deadline. Frames with and without one then reach the presenter at an even pace.
    pub fn align_run_ahead_handover(&mut self) {
        self.handover_us = 0;
        if self.advance.is_on() || self.percent == 0.0 || !self.low_latency || self.run_ahead_budget_us <= 0 {
            return;
        }
        let start = now();
        let work = to_us(start - self.previous_wall);
        let align = self.frame_delay.handover_align_us(to_us(start - self.epoch), work);
        if align <= 0 {
            return;
        }
        let _scope = absorb_as_limiter();
        let end = self.wait_for(Duration::from_micros(align as u64));
        self.handover_us = to_us(end - start);
    }
    /// Emulated time, work and CPU time of the last interval. The waits of the limiter are no work. CPU time is what the
    /// thread ran of it, or zero where the system does not say.
    pub fn last_interval(&self) -> (Duration, Duration, Duration) {
        let [emulated, work, cpu] = self.interval_us.map(|us| Duration::from_micros(us.max(0) as u64));
        (emulated, work, cpu)
    }
}

/// Measures how fast emulated time passes, over a second or so and without the odd long frame: only being slow
/// most of the time counts as slow.
#[derive(Default)]
struct SpeedMeter {
    /// Real and emulated time at the start of the stretch.
    start: Option<(Instant, i64)>,
    previous_frame: Option<Instant>,
    frame_times: [f64; 8],
    frames: usize,
    stretches: [f64; 9],
    count: usize,
}

impl SpeedMeter {
    /// `limit` is the speed the emulation is held to, 0 for none. Returns a new speed after some of the frames.
    fn frame(&mut self, now: Instant, emulated_us: i64, on_schedule: bool, limit: f64) -> Option<f64> {
        const SHORTEST_STRETCH: f64 = 0.1;
        const LONGEST_STRETCH: f64 = 0.3;

        let previous_frame = self.previous_frame.replace(now);
        let (Some((start, start_us)), Some(previous_frame)) =
            (self.start.filter(|(_, start_us)| emulated_us >= *start_us), previous_frame)
        else {
            // The first frame, or emulated time started over.
            self.start = Some((now, emulated_us));
            return None;
        };

        // Games do their work in some frames and next to none in others, so the emulation falls behind and catches up all
        // the time. Where it waited for real time it is not behind at all, and after a frame no longer than most it
        // is as little behind as it gets. Between two such points the times can be compared; between any two frames the
        // comparison would be off by however much the emulation happened to be behind.
        let frame_time = (now - previous_frame).as_secs_f64();
        let mut sorted = self.frame_times;
        sorted.sort_unstable_by(f64::total_cmp);
        let short_frame = frame_time <= sorted[sorted.len() / 2];
        self.frame_times[self.frames % 8] = frame_time;
        self.frames += 1;

        let elapsed = (now - start).as_secs_f64();
        if elapsed < SHORTEST_STRETCH || (!on_schedule && !short_frame && elapsed < LONGEST_STRETCH) {
            return None;
        }
        self.start = Some((now, emulated_us));
        let size = self.stretches.len();
        self.stretches[self.count % size] = ((emulated_us - start_us) as f64 / 1e6 / elapsed).clamp(0.1, 8.0);
        self.count += 1;
        if self.count < 3 {
            return None;
        }

        // The average of the last few without the slowest two: a stretch with a long frame in it does not make the
        // emulation slow, most of them being slow does. Two fast stretches in a row make it fast again right away.
        let mut sorted = self.stretches;
        let sorted = &mut sorted[..self.count.min(size)];
        sorted.sort_unstable_by(f64::total_cmp);
        let kept = &sorted[(sorted.len() / 3).min(2)..];
        let average = kept.iter().sum::<f64>() / kept.len() as f64;
        let last = self.stretches[(self.count - 1) % size];
        let before = self.stretches[(self.count - 2) % size];
        let speed = average.max(last.min(before));
        // After falling behind the emulation runs faster than it is held to for a moment, to catch up. It cannot keep
        // that up, so it does not count.
        Some(if limit > 0.0 { speed.min(limit) } else { speed })
    }
}

/// `ClockGovernorPolicy`: how much of the processor clock a title gets, from the load of the host. It goes down when
/// the host does not reach real time and the title keeps a core busy, and up again, step by step, when there is room.
///
/// [`Timing::govern_clock`](crate::Timing::govern_clock) feeds it.
#[derive(Clone, Debug, Default)]
pub struct ClockGovernor {
    vblanks: u32,
    /// Emulated time, work and CPU time of the stretch.
    sums_us: [i64; 3],
    overloaded: u32,
    /// Ticks and idle ticks per core at the start of the stretch.
    baseline: Option<[(u64, u64); 4]>,
}

impl ClockGovernor {
    /// Work per VBlank from which it was a pause or a loaded state.
    pub const NOT_A_MEASURE_US: i64 = 250_000;
    /// About a sixth of a second.
    pub const STRETCH_VBLANKS: u32 = 10;
    /// Load above which the clock goes down.
    pub const TOO_MUCH: f64 = 0.93;
    /// Load that a new clock aims for.
    pub const AIM: f64 = 0.85;
    /// Load below which the clock may go up.
    pub const ROOM: f64 = 0.80;
    /// Share of the time that the busiest core must be active for the load to be the processor's.
    pub const ALL_OF_IT: f64 = 0.9;
    /// Most that the clock goes up per stretch.
    pub const STEP_UP: f64 = 1.1;
    /// Lowest clock, as a share of the Old 3DS clock.
    pub const LEAST: f64 = 0.4;
    /// Overloaded stretches in a row before the clock goes below that of the Old 3DS.
    pub const FOR_A_WHILE: u32 = 3;
    /// Most that it goes down per stretch there.
    pub const STEP_DOWN: f64 = 0.75;

    /// The clock after a stretch, in Old 3DS clocks. `load` is the work per emulated time, `own_load` the part of it that
    /// the thread ran. With `console_floor` the clock stays at 1 or above.
    pub fn evaluate_stretch(
        &mut self,
        granted: f64,
        asked: f64,
        load: f64,
        own_load: f64,
        busiest: f64,
        console_floor: bool,
    ) -> f64 {
        let least = if console_floor { 1.0 } else { Self::LEAST };
        let raised = |load: f64, most: f64| most.min(granted * Self::STEP_UP.min(Self::AIM / load.max(0.01)));
        let is_overload = |load: f64| load > Self::TOO_MUCH && busiest > Self::ALL_OF_IT;
        if granted < least {
            return least;
        }
        if granted > 1.0 {
            return if is_overload(load) {
                (granted * Self::AIM / load).clamp(1.0, asked)
            } else if load < Self::ROOM && granted < asked {
                raised(load, asked)
            } else {
                granted
            };
        }
        if is_overload(own_load) {
            self.overloaded += 1;
            return if self.overloaded >= Self::FOR_A_WHILE {
                (granted * Self::AIM / own_load).max(granted * Self::STEP_DOWN).clamp(least, granted)
            } else {
                granted
            };
        }
        self.overloaded = 0;
        if granted < 1.0 {
            if own_load < Self::ROOM { raised(own_load, 1.0) } else { granted }
        } else if load < Self::ROOM && granted < asked {
            raised(load, asked)
        } else {
            granted
        }
    }

    /// Adds a VBlank with its `[emulated time, work, CPU time]` in microseconds, and returns the clock to use from now on.
    /// `counters` gives ticks and idle ticks of a core, and is only called at the end of a stretch.
    #[allow(clippy::too_many_arguments)]
    pub fn step_vblank(
        &mut self,
        granted: f64,
        asked: f64,
        times_us: [i64; 3],
        speed_limit: f64,
        console_floor: bool,
        cores: usize,
        counters: impl Fn(usize) -> (u64, u64),
    ) -> f64 {
        if times_us[0] <= 0 || times_us[1] > Self::NOT_A_MEASURE_US || speed_limit <= 0.0 {
            self.reset();
            return granted;
        }
        for (sum, time) in self.sums_us.iter_mut().zip(times_us) {
            *sum += time;
        }
        self.vblanks += 1;
        if self.vblanks < Self::STRETCH_VBLANKS {
            return granted;
        }

        let mut now = [(0, 0); 4];
        for (core, counter) in now.iter_mut().enumerate().take(cores) {
            *counter = counters(core);
        }
        let [emulated, work, cpu] = self.sums_us.map(|us| us as f64);
        self.vblanks = 0;
        self.sums_us = [0; 3];
        let Some(before) = self.baseline.replace(now) else {
            return granted;
        };
        let busiest = now.iter().zip(before).fold(0.0, |busiest: f64, (now, before)| {
            let passed = now.0.wrapping_sub(before.0);
            // Wraps on purpose: the timer counts idle ticks per slice, so the difference can be negative. Then the core
            // does not count as busy, as in the C++.
            let idled = now.1.wrapping_sub(before.1);
            if passed > 0 { busiest.max(1.0 - idled as f64 / passed as f64) } else { busiest }
        });
        let [load, own_load] = [work, cpu].map(|time| time * speed_limit / emulated);
        self.evaluate_stretch(granted, asked, load, own_load, busiest, console_floor)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Last samples of a time.
#[derive(Clone, Debug, Default)]
struct Window {
    samples: [i64; AutoFrameDelay::WINDOW],
    count: usize,
}

impl Window {
    fn add(&mut self, sample: i64) {
        self.samples[self.count % AutoFrameDelay::WINDOW] = sample;
        self.count += 1;
    }
    /// 90th percentile, which leaves out single spikes.
    fn p90(&self) -> i64 {
        let len = self.count.min(AutoFrameDelay::WINDOW);
        if len == 0 {
            return 0;
        }
        let mut sorted = self.samples;
        sorted[..len].sort_unstable();
        sorted[len * 9 / 10]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameDelayInput {
    pub now_us: i64,
    /// Emulated time since the last frame.
    pub emulated_us: i64,
    /// Speed of the limiter, 1 for real time.
    pub scale: f64,
    pub work_us: i64,
    pub cpu_us: i64,
    pub max_lag_us: i64,
    pub vsync: bool,
    pub pacing_active: bool,
    /// Least time to leave for the work: a frame in which Run-Ahead rolls back needs more than the others show.
    pub min_budget_us: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameDelay {
    /// The frame is on schedule if this is above 0.
    pub sleep_us: i64,
    pub predicted_work_us: i64,
    pub vsync_delay_applied: bool,
}

/// `AutoFrameDelayPolicy`: how late input may be read in a frame without missing it.
///
/// The sleep ends at `deadline - predicted work - margin` instead of at a fixed distance from the last frame:
/// - Work is predicted per parity of the VBlank, because 30 fps games have a heavy and a light one in turn. The hand-over
///   of the frames then does not jitter.
/// - A frame that takes longer than predicted (new scene, other parity) adds to the margin for a while.
/// - If the swap waits for VSync and the presenter has no display times, nothing is left to sleep. Then the delay
///   before the input is read comes from the CPU time.
#[derive(Clone, Debug, Default)]
pub struct AutoFrameDelay {
    work: [Window; 2],
    cpu: Window,
    frames: u64,
    samples: u32,
    deadline_us: Option<i64>,
    last_predicted_us: i64,
    last_min_budget_us: i64,
    last_period_us: i64,
    last_sleep_us: i64,
    last_vsync_delay: bool,
    backoff_us: i64,
    calm_frames: u32,
    parity_distrust: u32,
}

impl AutoFrameDelay {
    /// Samples per parity.
    pub const WINDOW: usize = 16;
    /// Samples before the parities are told apart.
    pub const WARMUP_SAMPLES: u32 = 8;
    pub const SAFETY_MARGIN_US: i64 = 1200;
    /// Guards against sleeps that end late.
    pub const MIN_WORK_BUDGET_US: i64 = 500;
    /// Work above the prediction that counts as an overrun.
    pub const OVERRUN_TOLERANCE_US: i64 = 500;
    pub const OVERRUN_STEP_US: i64 = 1000;
    pub const MAX_BACKOFF_US: i64 = 4000;
    /// Frames without an overrun before the backoff goes down.
    pub const CALM_FRAMES: u32 = 60;
    pub const CALM_DECAY_US: i64 = 250;
    /// Frames after an overrun for which both parities count as the heavier one.
    pub const PARITY_DISTRUST_FRAMES: u32 = 32;
    /// Longer intervals are a pause.
    pub const MAX_CONTINUOUS_US: i64 = 100_000;
    /// Difference from which the parities count as different.
    pub const PARITY_DIFF_MIN_US: i64 = 2000;
    /// Most that the budget goes down per frame, against jumps in the sleep.
    pub const MAX_BUDGET_DECREASE_US: i64 = 250;
    pub const VSYNC_SAFETY_MARGIN_US: i64 = 2000;
    /// Share of the period, in percent, between which a frame looks blocked by VSync. Above, it missed a refresh.
    pub const VSYNC_BLOCKED_PCT: std::ops::RangeInclusive<i64> = 85..=108;
    /// CPU share of the period below which the VSync delay is safe.
    pub const VSYNC_MAX_CPU_PCT: i64 = 75;
    pub const VSYNC_MAX_DELAY_PCT: i64 = 70;
    /// The hand-over aims this much before the deadline, so that a late wake-up does not miss it.
    pub const HANDOVER_ALIGN_MARGIN_US: i64 = 500;

    pub fn new() -> Self {
        Self::default()
    }

    /// After each frame: how long to sleep before the next one starts.
    pub fn compute_sleep(&mut self, input: &FrameDelayInput) -> FrameDelay {
        let work = input.work_us;
        if input.scale <= 0.0
            || !(1..=Self::MAX_CONTINUOUS_US).contains(&input.emulated_us)
            || !(0..=Self::MAX_CONTINUOUS_US).contains(&work)
        {
            self.deadline_us = None;
            self.last_predicted_us = 0;
            return FrameDelay::default();
        }
        let period = ((input.emulated_us as f64 / input.scale).round() as i64).max(1);
        let is_vsync_miss = work * 100 > period * Self::VSYNC_BLOCKED_PCT.end();

        // Did the frame that just ended keep to its budget?
        let judged = self.last_predicted_us > 0;
        let overran = work > self.last_predicted_us + Self::OVERRUN_TOLERANCE_US;
        if judged && (overran || (self.last_vsync_delay && is_vsync_miss)) {
            self.backoff_us = (self.backoff_us + Self::OVERRUN_STEP_US).min(Self::MAX_BACKOFF_US);
            self.parity_distrust = Self::PARITY_DISTRUST_FRAMES;
            self.calm_frames = 0;
        } else {
            self.parity_distrust = self.parity_distrust.saturating_sub(1);
            if judged {
                self.calm_frames += 1;
                if self.calm_frames >= Self::CALM_FRAMES {
                    self.backoff_us = (self.backoff_us - Self::CALM_DECAY_US).max(0);
                    self.calm_frames = 0;
                }
            }
        }

        self.work[(self.frames % 2) as usize].add(work);
        if input.cpu_us > 0 {
            self.cpu.add(input.cpu_us);
        }
        self.samples = self.samples.saturating_add(1);
        self.frames += 1;

        let by_parity = self.parity_split();
        let estimate = by_parity.map_or_else(
            || self.work[0].p90().max(self.work[1].p90()),
            |by_parity| by_parity[(self.frames % 2) as usize],
        );
        let most = period.max(Self::MIN_WORK_BUDGET_US);
        let mut budget = (estimate + Self::SAFETY_MARGIN_US + self.backoff_us).clamp(Self::MIN_WORK_BUDGET_US, most);
        if judged && by_parity.is_none() {
            // One spike that has passed must not make the sleep jump by milliseconds.
            budget = budget.max(self.last_predicted_us - Self::MAX_BUDGET_DECREASE_US);
        }
        let min_budget = input.min_budget_us.clamp(0, most);
        budget = budget.max(min_budget);

        // The first frame sets the anchor.
        let now = input.now_us;
        let mut deadline = self.deadline_us.unwrap_or(now) + period;
        if deadline < now - input.max_lag_us {
            deadline = now - input.max_lag_us;
        } else if deadline > now + period + input.max_lag_us {
            deadline = now + period;
        }
        self.deadline_us = Some(deadline);

        let mut sleep = deadline - budget - now;
        let mut vsync_delay = false;
        if sleep <= 0
            && !input.pacing_active
            && input.vsync
            && work * 100 >= period * Self::VSYNC_BLOCKED_PCT.start()
            && !is_vsync_miss
            && input.cpu_us > 0
            && input.cpu_us * 100 < period * Self::VSYNC_MAX_CPU_PCT
            && self.cpu.count >= Self::WARMUP_SAMPLES as usize / 2
        {
            let cpu_budget = self.cpu.p90() + Self::VSYNC_SAFETY_MARGIN_US + self.backoff_us;
            if period > cpu_budget {
                sleep = (period - cpu_budget).min(period * Self::VSYNC_MAX_DELAY_PCT / 100);
                vsync_delay = sleep > 0;
            }
        }

        self.last_predicted_us = budget;
        self.last_min_budget_us = min_budget;
        self.last_period_us = period;
        self.last_sleep_us = sleep.max(0);
        self.last_vsync_delay = vsync_delay;
        FrameDelay { sleep_us: self.last_sleep_us, predicted_work_us: budget, vsync_delay_applied: vsync_delay }
    }

    /// Time by which to hold back a frame that is done early, if a least budget is set. Together with the sleep and
    /// `work_us`, the work since then, it is never more than a period.
    pub fn handover_align_us(&self, now_us: i64, work_us: i64) -> i64 {
        let Some(deadline) = self.deadline_us.filter(|_| self.last_min_budget_us > 0 && self.last_period_us > 0) else {
            return 0;
        };
        let most = (self.last_period_us - self.last_sleep_us - work_us.max(0)).max(0);
        (deadline - Self::HANDOVER_ALIGN_MARGIN_US - now_us).clamp(0, most)
    }

    pub fn backoff_us(&self) -> i64 {
        self.backoff_us
    }
    pub fn parity_distrust_frames(&self) -> u32 {
        self.parity_distrust
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Work per parity, if the two differ and can be trusted.
    fn parity_split(&self) -> Option<[i64; 2]> {
        if self.samples < Self::WARMUP_SAMPLES || self.parity_distrust > 0 || self.work.iter().any(|w| w.count == 0) {
            return None;
        }
        let work = [self.work[0].p90(), self.work[1].p90()];
        ((work[0] - work[1]).abs() >= Self::PARITY_DIFF_MIN_US).then_some(work)
    }
}

/// A clock that only moves when something sleeps or works.
#[cfg(test)]
mod host {
    use std::cell::Cell;
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    thread_local! {
        static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static CPU: Cell<i64> = const { Cell::new(1) };
        pub static OVERSLEPT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }
    pub fn now() -> Instant {
        *START + NOW.get()
    }
    pub fn sleep(time: Duration) {
        NOW.set(NOW.get() + time);
    }
    pub fn work(us: u64) {
        sleep(Duration::from_micros(us));
        CPU.set(CPU.get() + us as i64);
    }
    pub fn overslept(time: Duration) {
        OVERSLEPT.set(OVERSLEPT.get() + time);
    }
    pub struct Scope;
    pub fn absorb_as_limiter() -> Scope {
        Scope
    }
    pub fn thread_cpu_us() -> i64 {
        CPU.get()
    }
}

#[cfg(test)]
mod tests {
    use super::host::{OVERSLEPT, work};
    use super::*;
    use cal3ds_api::settings::LatencyMode;

    fn wait_us(us: u64) {
        sleep(Duration::from_micros(us));
    }

    #[test]
    fn governor_steps() {
        let mut policy = ClockGovernor::default();
        // New 3DS clock: an overload steps down in proportion, room steps up by a tenth at most.
        let throttled = policy.evaluate_stretch(3.0, 3.0, 1.2, 1.2, 0.95, false);
        assert_eq!(throttled, 3.0 * 0.85 / 1.2);
        let raised = policy.evaluate_stretch(throttled, 3.0, 0.5, 0.5, 0.95, false);
        assert!(raised > throttled && raised <= throttled * ClockGovernor::STEP_UP + 1e-6);
        // Not the processor's doing.
        assert_eq!(policy.evaluate_stretch(3.0, 3.0, 1.2, 1.2, 0.5, false), 3.0);

        // Old 3DS clock: only after three overloaded stretches in a row, and by a quarter at most.
        for _ in 0..2 {
            for _ in 0..2 {
                assert_eq!(policy.evaluate_stretch(1.0, 1.0, 1.3, 1.3, 0.95, false), 1.0);
            }
            assert_eq!(policy.evaluate_stretch(1.0, 1.0, 1.3, 0.9, 0.95, false), 1.0);
        }
        for _ in 0..2 {
            assert_eq!(policy.evaluate_stretch(1.0, 1.0, 1.3, 1.3, 0.95, false), 1.0);
        }
        let below = policy.evaluate_stretch(1.0, 1.0, 1.3, 1.3, 0.95, false);
        assert_eq!(below, 0.75);
        assert_eq!(policy.evaluate_stretch(0.45, 1.0, 2.0, 2.0, 0.95, false), ClockGovernor::LEAST);
        assert_eq!(policy.evaluate_stretch(below, 1.0, 1.3, 1.3, 0.95, true), 1.0);
        assert_eq!(policy.evaluate_stretch(0.95, 3.0, 0.1, 0.1, 0.95, false), 1.0);
        assert_eq!(policy.evaluate_stretch(1.0, 3.0, 0.1, 0.1, 0.95, false), 1.1);
    }

    #[test]
    fn governor_drops_a_pause() {
        let mut policy = ClockGovernor::default();
        let step = |policy: &mut ClockGovernor, work: i64, vblank: u64| {
            policy.step_vblank(2.5, 3.0, [16_667, work, 1000], 1.0, false, 1, |_| (vblank * 1000, 0))
        };
        for vblank in 0..19 {
            assert_eq!(step(&mut policy, 30_000, vblank), 2.5);
        }
        assert_eq!(step(&mut policy, ClockGovernor::NOT_A_MEASURE_US + 1, 19), 2.5);
        for vblank in 20..39 {
            assert_eq!(step(&mut policy, 30_000, vblank), 2.5);
        }
        assert!(step(&mut policy, 30_000, 39) < 2.5);
    }

    const PERIOD: i64 = 16_667;

    fn input(now_us: i64, work_us: i64, cpu_us: i64) -> FrameDelayInput {
        FrameDelayInput {
            now_us,
            emulated_us: PERIOD,
            scale: 1.0,
            work_us,
            cpu_us,
            max_lag_us: 25_000,
            vsync: true,
            pacing_active: true,
            min_budget_us: 0,
        }
    }

    #[test]
    fn frame_delay_evens_out_30_fps_and_backs_off() {
        const HEAVY: i64 = 8000;
        const LIGHT: i64 = 500;
        let mut policy = AutoFrameDelay::new();
        let mut clock = 1_000_000;
        let mut handovers = Vec::new();
        // Ends after a heavy frame, so the next one is expected to be light.
        for frame in 0..41 {
            let work = if frame % 2 == 0 { HEAVY } else { LIGHT };
            clock += work;
            handovers.push(clock);
            let delay = policy.compute_sleep(&input(clock, work, work));
            assert!(delay.sleep_us > 0 && !delay.vsync_delay_applied);
            clock += delay.sleep_us;
        }
        for pair in handovers[17..].windows(2) {
            assert!((pair[1] - pair[0] - PERIOD).abs() <= 50, "{pair:?}");
        }
        assert_eq!(policy.backoff_us(), 0);

        clock += HEAVY;
        let flipped = policy.compute_sleep(&input(clock, HEAVY, HEAVY));
        assert_eq!(policy.backoff_us(), AutoFrameDelay::OVERRUN_STEP_US);
        assert_eq!(policy.parity_distrust_frames(), AutoFrameDelay::PARITY_DISTRUST_FRAMES);
        assert_eq!(flipped.predicted_work_us, HEAVY + 1200 + 1000);

        clock += flipped.sleep_us;
        for _ in 0..AutoFrameDelay::CALM_FRAMES {
            clock += 2000;
            clock += policy.compute_sleep(&input(clock, 2000, 2000)).sleep_us;
        }
        assert_eq!(policy.backoff_us(), 750);

        assert_eq!(policy.compute_sleep(&input(clock + 500_000, 500_000, 5000)), FrameDelay::default());
        policy.reset();
        assert_eq!((policy.backoff_us(), policy.parity_distrust_frames()), (0, 0));
    }

    #[test]
    fn frame_delay_when_vsync_blocks() {
        let mut policy = AutoFrameDelay::new();
        let mut clock = 100_000;
        let mut last = FrameDelay::default();
        for _ in 0..10 {
            clock += PERIOD;
            last = policy.compute_sleep(&FrameDelayInput { pacing_active: false, ..input(clock, PERIOD, 4000) });
        }
        assert!(last.vsync_delay_applied);
        assert_eq!(last.sleep_us, PERIOD - 4000 - AutoFrameDelay::VSYNC_SAFETY_MARGIN_US);
        // A missed refresh while the delay is on backs off.
        clock += PERIOD * 11 / 10;
        let missed = FrameDelayInput { pacing_active: false, ..input(clock, PERIOD * 11 / 10, 4000) };
        assert!(!policy.compute_sleep(&missed).vsync_delay_applied);
        assert_eq!(policy.backoff_us(), AutoFrameDelay::OVERRUN_STEP_US);
        clock += PERIOD;
        assert!(!policy.compute_sleep(&input(clock, PERIOD, 4000)).vsync_delay_applied);
    }

    #[test]
    fn frame_delay_leaves_room_for_a_rollback() {
        const BUDGET: i64 = 12_000;
        let work = |frame: i32| if frame % 3 == 1 { 10_500 } else { 4500 };
        let mut policy = AutoFrameDelay::new();
        let mut clock = 100_000;
        let first = policy.compute_sleep(&input(clock, 4500, 4500));
        clock += first.sleep_us + 4500;
        assert_eq!(policy.handover_align_us(clock, 0), 0);

        let mut last_handover = clock;
        for frame in 0..12 {
            let delay = policy
                .compute_sleep(&FrameDelayInput { min_budget_us: BUDGET, ..input(clock, work(frame), work(frame)) });
            assert!(delay.predicted_work_us >= BUDGET);
            clock += delay.sleep_us + work(frame + 1);
            let align = policy.handover_align_us(clock, work(frame + 1));
            clock += align;
            if frame > 0 {
                assert!(delay.sleep_us + work(frame + 1) + align <= PERIOD);
                assert!((clock - last_handover - PERIOD).abs() <= 1000);
            }
            last_handover = clock;
        }
        assert_eq!(policy.backoff_us(), 0);
    }

    /// Random cases, and a hash over what the C++ policies answered to the same ones.
    struct Cases {
        random: u64,
        hash: u64,
    }
    impl Cases {
        fn new(random: u64) -> Self {
            Self { random, hash: 0xcbf2_9ce4_8422_2325 }
        }
        fn below(&mut self, limit: u64) -> i64 {
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            (self.random % limit) as i64
        }
        fn mix(&mut self, value: u64) {
            self.hash = (self.hash ^ value).wrapping_mul(0x100_0000_01b3);
            self.hash ^= self.hash >> 29;
        }
    }

    #[test]
    fn policies_answer_like_the_cpp() {
        let mut c = Cases::new(0x9E37_79B9_7F4A_7C15);
        let mut policy = AutoFrameDelay::new();
        let mut clock = 1_000_000;
        for i in 0..200_000 {
            let kind = i / 500 % 5;
            let work = match kind {
                0 => (if i % 2 == 1 { 9000 } else { 700 }) + c.below(300),
                1 => 16_000 + c.below(1500),
                2 => 3000 + c.below(12_000),
                3 => 4000 + c.below(200),
                _ if c.below(40) == 0 => c.below(130_000),
                _ => 2000 + c.below(500),
            };
            let emulated_us = if c.below(300) == 0 { c.below(120_000) - 100 } else { VBLANK_US };
            let scale = match kind {
                3 => 1.0045,
                _ if c.below(1000) == 0 => 0.0,
                _ => 1.0,
            };
            let cpu_us = match kind {
                1 => work / 4,
                _ if c.below(4) != 0 => work,
                _ => 0,
            };
            clock += work;
            let delay = policy.compute_sleep(&FrameDelayInput {
                now_us: clock,
                emulated_us,
                scale,
                work_us: work,
                cpu_us,
                max_lag_us: 25_000,
                vsync: kind != 2,
                pacing_active: kind != 1,
                min_budget_us: if kind == 3 { 12_000 } else { 0 },
            });
            clock += delay.sleep_us;
            c.mix(delay.sleep_us as u64);
            c.mix(delay.predicted_work_us as u64);
            c.mix(u64::from(delay.sleep_us > 0));
            c.mix(u64::from(delay.vsync_delay_applied));
            c.mix(policy.backoff_us() as u64);
            c.mix(u64::from(policy.parity_distrust_frames()));
            let now = clock + c.below(9000);
            let work = c.below(9000);
            c.mix(policy.handover_align_us(now, work) as u64);
            if c.below(20_000) == 0 {
                policy.reset();
            }
        }
        assert_eq!(c.hash, 0x04ed6572573ced5b);

        let mut c = Cases::new(c.random);
        let mut policy = ClockGovernor::default();
        let mut granted = 3.0;
        for i in 0..200_000 {
            let kind = i / 700 % 6;
            let asked = if kind < 4 { 3.0 } else { 1.0 };
            if i % 700 == 0 {
                granted = asked;
            }
            let (least, spread) =
                [(25_000, 9000), (6000, 4000), (15_000, 3000), (50_000, 9000), (30_000, 9000), (9000, 5000)][kind];
            let mut work = least + c.below(spread);
            if c.below(5000) == 0 {
                work = 260_000;
            }
            let cpu = if c.below(8) != 0 { work * 9 / 10 } else { 0 };
            let limit = if c.below(4000) == 0 { 0.0 } else { 1.0 };
            let idle = [(); 4].map(|()| c.below(if kind == 2 { 4_000_000 } else { 30_000 }) as u64);
            let cores = if i / 3000 % 2 == 1 { 4 } else { 2 };
            let floor = i / 9000 % 3 == 2;
            granted = policy.step_vblank(granted, asked, [VBLANK_US, work, cpu], limit, floor, cores, |core| {
                ((i as u64 + 1) * 4_481_136, idle[core])
            });
            c.mix(granted.to_bits());
        }
        assert_eq!(c.hash, 0xc98afdb3a29cef6e);
    }

    const VBLANK_US: i64 = 16_714;

    fn limiter(settings: &Settings) -> (FrameLimiter, Arc<Pacing>) {
        let pacing = Arc::new(Pacing::default());
        let mut limiter = FrameLimiter::new(pacing.clone());
        limiter.configure(settings);
        (limiter, pacing)
    }
    /// Real time that `frames` took.
    fn play(limiter: &mut FrameLimiter, frame: &mut i64, frames: i64, percent: f64, work_us: u64) -> i64 {
        let start = now();
        for _ in 0..frames {
            *frame += 1;
            work(work_us);
            limiter.limit(*frame * VBLANK_US, percent);
        }
        to_us(now() - start)
    }

    #[test]
    fn limiter_holds_the_speed() {
        for latency_mode in [LatencyMode::Standard, LatencyMode::LowLatency] {
            let (mut limiter, pacing) = limiter(&Settings { latency_mode, ..Default::default() });
            pacing.pacing_active.store(true, Relaxed);
            let mut frame = 0;
            play(&mut limiter, &mut frame, 40, 100.0, 5000);
            for (percent, scale) in [(100.0, 1.0), (200.0, 1.0), (50.0, 1.0), (100.0, 1.0045)] {
                pacing.pacing_scale.set(scale);
                play(&mut limiter, &mut frame, 60, percent, 5000);
                let took = play(&mut limiter, &mut frame, 60, percent, 5000);
                let expected = (60 * VBLANK_US) as f64 * 100.0 / percent / scale;
                assert!((took as f64 / expected - 1.0).abs() < 0.001, "{latency_mode:?} {percent}: {took} {expected}");
                assert!((pacing.emulation_speed.get() - percent / 100.0 * scale).abs() < 0.001);
            }
            pacing.pacing_scale.set(1.0);
            let (emulated, busy, cpu) = limiter.last_interval();
            assert_eq!(emulated, Duration::from_micros(VBLANK_US as u64));
            assert_eq!((busy, cpu), (Duration::from_millis(5), Duration::from_millis(5)));

            // No limit, no sleep.
            assert_eq!(play(&mut limiter, &mut frame, 120, 0.0, 4000), 480_000);
            assert!(pacing.emulation_speed.get() > 4.0);
        }
    }

    #[test]
    fn limiter_catches_up_a_little_only() {
        let (mut limiter, _) = limiter(&Settings::default());
        let mut frame = 0;
        play(&mut limiter, &mut frame, 10, 100.0, 5000);
        // A second is lost. 25 ms of it are made up for.
        play(&mut limiter, &mut frame, 1, 100.0, 1_000_000);
        let took = play(&mut limiter, &mut frame, 10, 100.0, 5000);
        assert!((took - (10 * VBLANK_US - 25_000)).abs() <= 1, "{took}");
        // Emulated time that was only replayed does not count.
        frame += 100;
        limiter.sync(frame * VBLANK_US);
        assert_eq!(play(&mut limiter, &mut frame, 1, 100.0, 5000), VBLANK_US);
    }

    #[test]
    fn limiter_makes_up_for_long_sleeps() {
        let (mut limiter, _) = limiter(&Settings::default());
        limiter.set_wait_callback(Some(Box::new(|until| sleep(until - now() + Duration::from_micros(300)))));
        OVERSLEPT.set(Duration::ZERO);
        let mut frame = 0;
        play(&mut limiter, &mut frame, 10, 100.0, 5000);
        assert_eq!(play(&mut limiter, &mut frame, 20, 100.0, 5000), 20 * VBLANK_US);
        assert_eq!(OVERSLEPT.get(), Duration::from_micros(30 * 300));
    }

    #[test]
    fn handover_wait_is_no_work() {
        let settings = Settings { latency_mode: LatencyMode::LowLatency, ..Default::default() };
        let (mut limiter, pacing) = limiter(&settings);
        pacing.pacing_active.store(true, Relaxed);
        limiter.align_run_ahead_handover();
        limiter.set_run_ahead_budget(Duration::from_micros(12_000));
        let mut handovers = Vec::new();
        for frame in 1..40 {
            work(if frame % 3 == 1 { 10_500 } else { 4500 });
            limiter.align_run_ahead_handover();
            handovers.push(now());
            limiter.limit(frame * VBLANK_US, 100.0);
        }
        assert_eq!(limiter.last_interval().1, Duration::from_micros(4500));
        for pair in handovers[2..].windows(2) {
            assert!((to_us(pair[1] - pair[0]) - VBLANK_US).abs() <= 1000);
        }
    }

    #[test]
    fn speed_ignores_a_long_frame_but_not_many() {
        let (mut limiter, pacing) = limiter(&Settings::default());
        let mut frame = 0;
        play(&mut limiter, &mut frame, 120, 100.0, 5000);
        play(&mut limiter, &mut frame, 1, 100.0, 80_000);
        play(&mut limiter, &mut frame, 30, 100.0, 5000);
        assert!((pacing.emulation_speed.get() - 1.0).abs() < 0.001);
        play(&mut limiter, &mut frame, 120, 100.0, 2 * VBLANK_US as u64);
        assert!((pacing.emulation_speed.get() - 0.5).abs() < 0.001);
        // Fast again after two stretches.
        play(&mut limiter, &mut frame, 20, 100.0, 5000);
        assert!(pacing.emulation_speed.get() > 0.99);
        // Emulated time starts over.
        frame = 0;
        play(&mut limiter, &mut frame, 60, 100.0, 5000);
        assert!((pacing.emulation_speed.get() - 1.0).abs() < 0.001);
    }

    #[test]
    fn frame_advance() {
        let (mut limiter, _) = limiter(&Settings::default());
        limiter.set_frame_advancing(true);
        let advance = limiter.frame_advance();
        let other = std::thread::spawn({
            let advance = advance.clone();
            move || advance.advance()
        });
        limiter.limit(VBLANK_US, 100.0);
        other.join().unwrap();

        // From the wait callback, on its third turn.
        let mut turns = 0;
        limiter.set_wait_callback(Some(Box::new({
            let advance = advance.clone();
            move |until| {
                sleep(until - now());
                turns += 1;
                if turns == 3 {
                    advance.set(false);
                }
            }
        })));
        let start = now();
        limiter.wait_once();
        assert_eq!(now() - start, Duration::from_millis(6));
        assert!(!advance.is_on());
        limiter.wait_once();
    }

    #[test]
    fn statistics() {
        let pacing = Arc::new(Pacing::default());
        let mut stats = PerfStats::new(0, pacing.clone());
        assert!(stats.take_new_game_frame());
        assert!(!stats.take_new_game_frame());
        for frame in 1..=100 {
            stats.begin_system_frame();
            for _ in 0..64 {
                stats.begin(PerfSpan::Svc);
                wait_us(10);
                stats.begin(PerfSpan::Ipc);
                wait_us(20);
                stats.end(PerfSpan::Ipc);
                stats.end(PerfSpan::Svc);
            }
            // GPU work in one of the calls that are not timed.
            stats.begin(PerfSpan::Gpu);
            wait_us(3000);
            stats.end(PerfSpan::Gpu);
            stats.begin(PerfSpan::Swap);
            wait_us(500);
            stats.end(PerfSpan::Swap);
            wait_us(580);
            stats.note_presented(frame * 10_000);
            stats.end_system_frame();
            wait_us(4000);
            if frame % 2 == 0 {
                stats.end_game_frame();
            } else {
                stats.end_replay_frame();
            }
        }
        stats.add_artic_traffic(500);
        stats.set_artic_event(artic_event::EXT_DATA, true);
        stats.set_artic_event(artic_event::EXT_DATA, false);
        assert_eq!(stats.last_presented_us(), Some(1_000_000));
        let r = stats.take(1_000_000);
        assert_eq!(r, stats.last());
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} {b}");
        close(r.system_fps, 100.0);
        close(r.game_fps, 50.0);
        close(r.run_ahead_replay_fps, 50.0);
        close(r.time_vblank_interval, 0.006);
        close(r.time_svc, 0.00064);
        close(r.time_ipc, 0.00128);
        close(r.time_gpu, 0.003);
        close(r.time_swap, 0.0005);
        close(r.time_remaining, 0.006 - 0.00192 - 0.003 - 0.0005);
        close(r.emulation_speed, 1.0);
        close(r.artic_transmitted, 500.0);
        assert_eq!(r.artic_events, artic_event::EXT_DATA);
        close(stats.mean_frame_time(), 6.0);
        close(pacing.last_frame_time_scale.get(), 0.01 * REFRESH_HZ);
        close(stats.two_frame_time_scale(), 0.01 * REFRESH_HZ);
        assert_eq!((stats.game_frames(), stats.last_system_frame_time()), (50, Duration::from_millis(6)));

        wait_us(1000);
        let empty = stats.take(1_000_000);
        assert_eq!((empty.system_fps, empty.time_svc, empty.artic_events), (0.0, 0.0, 0));
    }

    #[test]
    fn gpu_work_in_a_timed_call_is_not_scaled_up() {
        let mut stats = PerfStats::new(0, Arc::default());
        stats.begin_system_frame();
        stats.begin(PerfSpan::Svc);
        stats.begin(PerfSpan::Ipc);
        stats.begin(PerfSpan::Gpu);
        wait_us(3000);
        stats.end(PerfSpan::Gpu);
        wait_us(1);
        stats.end(PerfSpan::Ipc);
        wait_us(2);
        stats.end(PerfSpan::Svc);
        stats.end_system_frame();
        let r = stats.take(0);
        assert!((r.time_ipc - 64e-6).abs() < 1e-9 && (r.time_svc - 128e-6).abs() < 1e-9 && r.time_gpu == 0.003);
    }

    #[test]
    fn sound_scale_rises_slowly_and_falls_at_once() {
        let pacing = Arc::new(Pacing::default());
        let mut stats = PerfStats::new(0, pacing.clone());
        let mut frame = |us: u64| {
            wait_us(us);
            stats.end_system_frame();
            pacing.stable_frame_time_scale.get()
        };
        pacing.emulation_speed.set(0.5);
        assert!((frame(20_000) - 1.01).abs() < 1e-9);
        // A pause counts for a few ticks of the DSP only.
        assert!((frame(3_000_000) - 1.04).abs() < 1e-9);
        for _ in 0..100 {
            frame(20_000);
        }
        assert_eq!(frame(20_000), 1.6);
        pacing.emulation_speed.set(0.8);
        assert_eq!(frame(20_000), 1.25);
        pacing.emulation_speed.set(1.0045);
        assert_eq!(frame(20_000), 1.0 / 1.0045);
        stats.set_run_ahead_audio(true);
        wait_us(20_000);
        stats.end_system_frame();
        assert_eq!(pacing.stable_frame_time_scale.get(), 1.0);
    }

    #[test]
    fn frame_times_are_recorded() {
        let dir = std::env::temp_dir().join(format!("cal3ds-perf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut stats = PerfStats::new(0x0004_0000_1234_5678, Arc::default());
        stats.record_to(Some(dir.clone()));
        for frame in 0..7 {
            stats.begin_system_frame();
            wait_us(1000 * frame);
            stats.end_system_frame();
        }
        drop(stats);
        let file = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        assert!(file.file_name().to_string_lossy().ends_with("_0004000012345678.csv"));
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "5\n6\n");
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(utc_minute(0), "1970-01-01-00-00");
        assert_eq!(utc_minute(951_782_400), "2000-02-29-00-00");
        assert_eq!(utc_minute(1_798_761_599), "2026-12-31-23-59");
    }
}
