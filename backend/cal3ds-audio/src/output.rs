// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: Output stage: CSND mix, FIFO, OutputPacer, time stretch, host sinks and microphone inputs.
//!
//! From the DSP's frames to the speaker: CSND mix, FIFO, pacer, volume, time stretch, streams. Also the
//! microphone. Android uses AAudio; elsewhere nothing takes the sound, as with the null sink of the C++.
//!
//! The emulation thread holds [`Output`]. The device calls [`Player::fill`] on a thread of its own. They share the
//! queue, a few atomics, and [`Production`] behind the one lock that whoever makes sound holds.

#[cfg(target_os = "android")]
mod aaudio;
mod microphone;
mod pacer;
#[cfg(test)]
mod pacer_tests;
mod recorder;
mod stretch;
#[cfg(test)]
mod tests;

pub use microphone::{MicFormat, Microphone};

use cal3ds_api::Settings;
use cal3ds_api::dsp::{SAMPLE_RATE, SAMPLES_PER_FRAME, StereoFrame};
use cal3ds_api::pacing::{Gauge, Pacing};
use cal3ds_api::settings::SinkType;
use cal3ds_common::logging::experiments::Experiment;
use cal3ds_common::logging::trace_markers::trace_counter;
use pacer::{Fifo, OutputPacer};
use parking_lot::{Mutex, MutexGuard};
use recorder::Recorder;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use stretch::TimeStretcher;

/// CSND frames to wait before they are played on their own because the DSP makes no sound.
const CSND_FRAMES_BEFORE_DSP_IDLE: u32 = 2;
/// Most samples of CSND that wait for the DSP.
const MOST_CSND_PENDING: usize = SAMPLES_PER_FRAME * 4;
/// Samples (about 1 ms) over which sound fades back in after a Run-Ahead replay, so that a seam where the effects differ
/// does not click.
const UNMUTE_CROSSFADE: u32 = 32;
/// No more spare frames than a quarter of a second: a count that grew while the emulation stood still is not to be
/// worked off when it runs again.
const MOST_SPARE: u32 = 50;

/// Makes one more frame on the audio thread when the emulation is late. `false` if it cannot now.
///
/// Sound is mixed as emulated time passes, so an emulation that is held up, by a pipeline that has to be built or by
/// anything else the host makes it wait for, leaves the device without sound for as long as that takes. The real DSP is
/// a processor of its own that goes on playing what it was given while the application is busy, and this is what lets
/// ours do the same.
///
/// Called with the lock of the output held, so it must not call [`Output`]. To lock what the emulation thread mixes
/// from, use [`lock_briefly`].
pub trait MixAhead: Send + Sync {
    fn mix_ahead(&self, out: &mut StereoFrame) -> bool;
}

/// Locks for the audio thread. The emulation thread holds such a lock for as long as it takes to mix one frame, so it is
/// worth a short wait. Not a long one.
pub fn lock_briefly<T: ?Sized>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    for _ in 0..200 {
        if let Some(guard) = mutex.try_lock() {
            return Some(guard);
        }
        std::thread::yield_now();
    }
    mutex.try_lock()
}

/// What the output did when the device asked it for sound, in frames. `NoteAudioOutput` of the C++ hitch tracker.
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

static REPORT: OnceLock<fn(&OutputReport)> = OnceLock::new();

/// Who hears of each request of the device: the hitch tracker. Called on the audio thread, so it must not block. Only
/// the first call has an effect.
pub fn on_report(report: fn(&OutputReport)) {
    let _ = REPORT.set(report);
}

/// Takes the sound of a video that is recorded. Called on the emulation thread.
pub type Record = Box<dyn FnMut(&[[i16; 2]]) + Send>;

/// What makes sound, and the writing end of the queue.
struct Production {
    source: Option<Arc<dyn MixAhead>>,
    csnd_pending: VecDeque<[i16; 2]>,
    dsp_samples_since_csnd_frame: usize,
    csnd_frames_without_dsp: u32,
    last_emitted: [i16; 2],
    crossfade_remaining: u32,
    /// Gets what the game makes, without frames mixed ahead.
    recording: Option<Record>,
}

struct Shared {
    production: Mutex<Production>,
    fifo: Fifo,
    pacing: Arc<Pacing>,
    /// Frames may be mixed ahead of the emulation, as the emulation thread last found.
    ahead_allowed: AtomicBool,
    /// Samples the output has too many of, in frames of the DSP, for the source to leave out.
    spare_frames: AtomicU32,
    muted: AtomicBool,
    run_ahead_depth: AtomicU32,
    // Settings
    stretching: AtomicBool,
    full_speed: AtomicBool,
    /// 0 to 1.
    volume: Gauge,
    recorder: Recorder,
}

impl Shared {
    fn apply(&self, settings: &Settings) {
        self.stretching.store(settings.enable_audio_stretching, Relaxed);
        self.full_speed.store(settings.frame_limit == 100.0, Relaxed);
        self.volume.set(if settings.audio_muted { 0.0 } else { settings.volume.clamp(0.0, 1.0) as f64 });
    }

    /// Mixes CSND into samples of the DSP. On hardware the two reach the codec chip on separate I2S lines and the codec
    /// mixes them.
    fn mix_csnd(&self, production: &mut Production, samples: &mut [[i16; 2]]) {
        production.dsp_samples_since_csnd_frame += samples.len();
        let count = samples.len().min(production.csnd_pending.len());
        for (sample, csnd) in samples.iter_mut().zip(production.csnd_pending.drain(..count)) {
            *sample = [sample[0].saturating_add(csnd[0]), sample[1].saturating_add(csnd[1])];
        }
    }

    /// Queues samples of the emulation thread.
    fn push(&self, production: &mut Production, samples: &[[i16; 2]]) {
        let Some(&last) = samples.last() else { return };
        if self.muted.load(Relaxed) {
            return;
        }
        let blend = samples.len().min(production.crossfade_remaining as usize);
        if blend != 0 {
            const LENGTH: i32 = UNMUTE_CROSSFADE as i32;
            let done = LENGTH - production.crossfade_remaining as i32;
            let mut blended = [[0; 2]; UNMUTE_CROSSFADE as usize];
            for (i, (out, new)) in blended.iter_mut().zip(&samples[..blend]).enumerate() {
                let weight = done + i as i32 + 1;
                *out = std::array::from_fn(|c| {
                    let old = production.last_emitted[c] as i32;
                    ((old * (LENGTH - weight) + new[c] as i32 * weight) / LENGTH) as i16
                });
            }
            production.crossfade_remaining -= blend as u32;
            self.fifo.push(&blended[..blend]);
            production.last_emitted = last;
        } else if self.run_ahead_depth.load(Relaxed) > 0 {
            production.last_emitted = last;
        }
        self.fifo.push(&samples[blend..]);

        self.recorder.poll();
        if let Some(record) = &mut production.recording {
            record(samples);
        }
    }

    /// Has one more frame mixed and queues it. Audio thread.
    fn queue_frame_ahead(&self) -> bool {
        let Some(mut production) = lock_briefly(&self.production) else { return false };
        // With the lock: once the emulation thread has forbidden it, or muted a replay, no frame may change what it mixes
        // from. The C++ looks first and then waits for the lock.
        if Experiment::NoAudioAhead.on()
            || !self.ahead_allowed.load(Relaxed)
            || self.run_ahead_depth.load(Relaxed) > 0
            || self.muted.load(Relaxed)
        {
            return false;
        }
        let mut frame = [[0; 2]; SAMPLES_PER_FRAME];
        if !production.source.as_ref().is_some_and(|source| source.mix_ahead(&mut frame)) {
            return false;
        }
        self.mix_csnd(&mut production, &mut frame);
        self.fifo.push(&frame);
        // Frames that were to be left out are not, now that some are missing
        self.spare_frames.store(0, Relaxed);
        true
    }
}

/// The side of the audio thread.
struct Player {
    shared: Arc<Shared>,
    pacer: OutputPacer,
    stretcher: TimeStretcher,
    stretching: bool,
    last_frame: [i16; 2],
    /// Takes all of the queue when it is stretched.
    popped: Box<[[i16; 2]]>,
}

impl Player {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            popped: vec![[0; 2]; shared.fifo.capacity()].into(),
            shared,
            pacer: OutputPacer::new(),
            stretcher: TimeStretcher::new(),
            stretching: false,
            last_frame: [0; 2],
        }
    }

    /// The device asks for sound. Runs on its thread: no allocation, no log, no long wait.
    fn fill(&mut self, out: &mut [[i16; 2]]) {
        let wanted = out.len();
        let was_stretching = std::mem::replace(&mut self.stretching, self.shared.stretching.load(Relaxed));
        let mut report =
            OutputReport { sample_rate: SAMPLE_RATE, wanted: wanted as u32, rate: 1.0, ..Default::default() };
        if self.stretching {
            report.buffered = self.shared.fifo.len() as u32;
            let count = self.shared.fifo.pop(&mut self.popped);
            let written = self.stretcher.process(&self.popped[..count], out);
            report.missing = (wanted - written) as u32;
            if written > 0 {
                self.last_frame = out[written - 1];
            }
            // Holding the last frame prevents popping
            out[written..].fill(self.last_frame);
        } else {
            let mut written = 0;
            if was_stretching {
                self.stretcher.flush();
                written = self.stretcher.process(&[], out);
                // What did not fit must not bleed into the next time the stretcher is used
                self.stretcher.clear();
            }
            self.play_paced(&mut out[written..], &mut report);
            if let Some(&last) = out.last() {
                self.last_frame = last;
            }
        }
        if let Some(note) = REPORT.get() {
            note(&report);
        }
        trace_counter("azahar.audio_waiting_ms", (report.buffered * 1000 / SAMPLE_RATE) as i64);
        trace_counter("azahar.audio_missing_frames", report.missing as i64);
        trace_counter("azahar.audio_rate_permille", (report.rate * 1000.0) as i64);

        // The volume slider of the console. A cubic curve approximates a linear change in perceived loudness.
        let volume = self.shared.volume.get() as f32;
        if volume != 1.0 {
            let scale = volume * volume * volume;
            for sample in out.as_flattened_mut() {
                *sample = (*sample as f32 * scale) as i16;
            }
        }
        self.shared.recorder.write(out);
    }

    /// Plays at the speed the sound is made at, with a margin for when it comes late.
    fn play_paced(&mut self, out: &mut [[i16; 2]], report: &mut OutputReport) {
        // Sound is made as emulated time passes, or more often than that to keep it in step with real time. Where frames
        // can be mixed ahead of the emulation and left out, the speed is held at what the emulation is meant to run at:
        // full speed but for what keeps it in step with the display. Not while it is told to run at another speed: sound
        // that kept its own pace then would hold up a game that waits for it to end.
        let shared = &*self.shared;
        let depth = shared.run_ahead_depth.load(Relaxed);
        let steady = depth == 0
            && shared.ahead_allowed.load(Relaxed)
            && shared.full_speed.load(Relaxed)
            && !Experiment::NoAudioAhead.on();
        let speed = if steady { &shared.pacing.pacing_scale } else { &shared.pacing.audio_production_speed }.get();
        // The pacer would never get rid of a value that is not a number
        let speed = if speed.is_finite() { speed } else { 1.0 };
        let mut queue = || shared.queue_frame_ahead();
        let rendered = self.pacer.render(&shared.fifo, out, speed, if steady { Some(&mut queue) } else { None }, depth);
        if rendered.spare != 0 {
            let more = (rendered.spare / SAMPLES_PER_FRAME) as u32;
            let before = shared.spare_frames.load(Relaxed);
            shared.spare_frames.store((before + more).min(MOST_SPARE), Relaxed);
        }
        *report = OutputReport {
            missing: rendered.silent as u32,
            buffered: rendered.waiting as u32,
            dropped: rendered.spare as u32,
            ahead: rendered.ahead as u32,
            margin: rendered.margin as u32,
            rate: rendered.rate as f32,
            ..*report
        };
    }
}

pub struct Output {
    shared: Arc<Shared>,
    player: Arc<Mutex<Player>>,
    /// What the stream was made for, to tell whether settings that were applied anew ask for another one.
    device: (SinkType, String),
    #[cfg(target_os = "android")]
    stream: Option<aaudio::Stream>,
    /// Frames may be mixed ahead for all the owner knows.
    mix_ahead_allowed: bool,
}

impl Output {
    pub fn new(settings: &Settings, pacing: Arc<Pacing>) -> Self {
        let shared = Arc::new(Shared {
            production: Mutex::new(Production {
                source: None,
                csnd_pending: VecDeque::with_capacity(MOST_CSND_PENDING + SAMPLES_PER_FRAME),
                dsp_samples_since_csnd_frame: 0,
                csnd_frames_without_dsp: 0,
                last_emitted: [0; 2],
                crossfade_remaining: 0,
                recording: None,
            }),
            fifo: Fifo::new(),
            pacing,
            ahead_allowed: AtomicBool::new(false),
            spare_frames: AtomicU32::new(0),
            muted: AtomicBool::new(false),
            run_ahead_depth: AtomicU32::new(0),
            stretching: AtomicBool::new(false),
            full_speed: AtomicBool::new(false),
            volume: Gauge::new(1.0),
            recorder: Recorder::default(),
        });
        shared.apply(settings);
        let mut output = Self {
            player: Arc::new(Mutex::new(Player::new(shared.clone()))),
            shared,
            device: (settings.output_type, settings.output_device.clone()),
            #[cfg(target_os = "android")]
            stream: None,
            mix_ahead_allowed: true,
        };
        output.open();
        output
    }

    /// Opens what `device` says. AAudio stands for cubeb and OpenAL. It has no names for devices, so a named one is the
    /// default one, as for cubeb where it cannot list them.
    #[cfg(target_os = "android")]
    fn open(&mut self) {
        // The one before goes first, for they may contend for the device
        self.stream = None;
        if self.device.0 != SinkType::Null {
            let player = self.player.clone();
            self.stream = Some(aaudio::Stream::output(move |out| match player.try_lock() {
                Some(mut player) => player.fill(out),
                // A stream that is being closed still plays
                None => out.fill([0; 2]),
            }));
        }
    }
    #[cfg(not(target_os = "android"))]
    fn open(&mut self) {}

    /// Returns once the audio thread has let go of the last source.
    pub fn set_mix_ahead(&mut self, source: Option<Arc<dyn MixAhead>>) {
        let last = std::mem::replace(&mut self.shared.production.lock().source, source);
        // Without the lock: this may free the DSP
        drop(last);
    }

    /// Keeps the stream open if type and device stay the same.
    ///
    /// Settings are applied anew whenever one of them changes, the layout of the screens for one. Closing the device and
    /// opening it again each time cuts the sound for as long as that takes and leaves the pacer to find its footing
    /// again.
    ///
    /// `frame_limit` must be the limit in force. While a turbo speed replaces it for a time, apply settings that hold
    /// that one: at 100 the sound keeps its own pace, and holds up a game that waits for it to end.
    pub fn apply_settings(&mut self, settings: &Settings) {
        self.shared.apply(settings);
        if self.device.0 != settings.output_type || self.device.1 != settings.output_device {
            self.device = (settings.output_type, settings.output_device.clone());
            self.open();
        }
    }

    fn queue(&self, production: &mut Production, samples: &mut [[i16; 2]]) {
        self.shared.mix_csnd(production, samples);
        self.push(production, samples);
    }

    fn push(&self, production: &mut Production, samples: &[[i16; 2]]) {
        self.shared.push(production, samples);
        if !self.shared.muted.load(Relaxed) && !samples.is_empty() {
            // Frames mixed ahead depend on how the host happens to run. A recording of the game's sound, and a movie that
            // has to play back the same way each time, do without them.
            let allowed = self.mix_ahead_allowed && production.recording.is_none();
            self.shared.ahead_allowed.store(allowed, Relaxed);
        }
    }

    /// Mixes the frame that is due and queues it, in one go for the audio thread. A source that can mix ahead uses this,
    /// not [`frame`](Self::frame): in between, the audio thread could mix the next frame and queue it first.
    ///
    /// `mix` is told whether to leave the frame out, as [`take_spare_frame`](Self::take_spare_frame) says. The game is
    /// heard and answered then, and the sound stays where it is. It must not call this output, but may lock what
    /// [`MixAhead`] locks.
    pub fn produce(&mut self, mix: impl FnOnce(bool) -> Option<StereoFrame>) {
        let shared = self.shared.clone();
        let mut production = shared.production.lock();
        if let Some(mut frame) = mix(self.take_spare_frame()) {
            self.queue(&mut production, &mut frame);
        }
    }

    pub fn frame(&mut self, frame: &StereoFrame) {
        let shared = self.shared.clone();
        self.queue(&mut shared.production.lock(), &mut frame.clone());
    }

    pub fn sample(&mut self, sample: [i16; 2]) {
        let shared = self.shared.clone();
        self.queue(&mut shared.production.lock(), &mut [sample]);
    }

    /// Once per period of an audio frame.
    pub fn csnd_frame(&mut self, frame: &StereoFrame) {
        let production = &mut *self.shared.production.lock();
        if self.shared.muted.load(Relaxed) {
            production.csnd_pending.clear();
            return;
        }
        if production.dsp_samples_since_csnd_frame == 0 {
            production.csnd_frames_without_dsp += 1;
        } else {
            production.csnd_frames_without_dsp = 0;
        }
        production.dsp_samples_since_csnd_frame = 0;

        production.csnd_pending.extend(frame);
        if production.csnd_frames_without_dsp >= CSND_FRAMES_BEFORE_DSP_IDLE {
            // The DSP is not running, CSND is the only output
            let mut pending = std::mem::take(&mut production.csnd_pending);
            self.push(production, pending.make_contiguous());
            pending.clear();
            production.csnd_pending = pending;
            return;
        }
        // The two clocks may drift a little: do not let CSND fall too far behind the DSP
        let excess = production.csnd_pending.len().saturating_sub(MOST_CSND_PENDING);
        production.csnd_pending.drain(..excess);
    }

    /// Whether the frame that is due should be left out: the device has more sound waiting than it needs, which happens
    /// when the emulation makes up for a hold-up that frames mixed ahead already covered, or when it makes more sound
    /// than time passes. A source that can mix ahead leaves the frame out rather than have the output play faster or cut.
    pub fn take_spare_frame(&mut self) -> bool {
        let one_less = |spare: u32| spare.checked_sub(1);
        self.shared.run_ahead_depth.load(Relaxed) == 0
            && self.shared.spare_frames.try_update(Relaxed, Relaxed, one_less).is_ok()
    }

    /// Frames mixed ahead that the DSP must leave out to be on time again. Prefer
    /// [`take_spare_frame`](Self::take_spare_frame): those not taken yet are forgotten when the sound runs short again.
    pub fn take_spare_frames(&mut self) -> u32 {
        if self.shared.run_ahead_depth.load(Relaxed) > 0 {
            return 0;
        }
        self.shared.spare_frames.swap(0, Relaxed)
    }

    /// `muted` during hidden replays, whose frames were heard already. The frame that is shown is heard, in lockstep with
    /// the picture. `depth` over 0 ends mixing ahead and has the pacer settle gently.
    pub fn set_run_ahead(&mut self, muted: bool, depth: u32) {
        let mut production = self.shared.production.lock();
        let was_muted = self.shared.muted.swap(muted, Relaxed);
        if muted {
            production.csnd_pending.clear();
        } else if was_muted {
            production.crossfade_remaining = UNMUTE_CROSSFADE;
        }
        self.shared.run_ahead_depth.store(depth, Relaxed);
        if depth > 0 {
            self.shared.spare_frames.store(0, Relaxed);
        } else {
            production.crossfade_remaining = 0;
        }
    }

    /// Off while a movie is recorded or played back: it has to go the same way each time.
    pub fn allow_mix_ahead(&mut self, allowed: bool) {
        self.mix_ahead_allowed = allowed;
        if !allowed {
            let _production = self.shared.production.lock();
            self.shared.ahead_allowed.store(false, Relaxed);
        }
    }

    /// Hands over each sample the game makes, for a video. `None` ends it.
    pub fn set_recording(&mut self, record: Option<Record>) {
        let mut production = self.shared.production.lock();
        if record.is_some() {
            self.shared.ahead_allowed.store(false, Relaxed);
        }
        production.recording = record;
    }
}

/// Names for the settings. AAudio cannot list devices.
pub fn output_devices() -> Vec<String> {
    vec!["Auto".into(), "None".into()]
}
pub fn input_devices() -> Vec<String> {
    vec!["Auto".into(), "Static Noise".into(), "None".into()]
}
