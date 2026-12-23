//! Android AAudio + WSOLA adaptive time-stretching audio output with live sync telemetry.
//!
//! Uses `libaaudio.so` via `libloading` so zero extra NDK static links are required, opens at
//! the device's native sample rate (e.g. 48 kHz) with linear resampling from 3DS's 32728 Hz,
//! and applies a WSOLA pacer with a +/-50 ms deadzone (1:1 bit-exact PCM at locked full speed,
//! smooth pitch-preserving stretch or catch-up drop if a spike occurs). `CALAMANSI_AUDIO_QUEUE=1`
//! adds what 3comp's queue does: a rate trim too small to hear that holds the queue on its target,
//! a fade when it runs dry, and piece matching that follows on from the last piece.
//!
//! An output that is lost (headphones or Bluetooth changing) is opened again.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use zakuro_core::AUDIO_SAMPLE_RATE;

#[derive(Debug, Clone, Default, Serialize)]
pub struct AudioTelemetry {
    pub active: bool,
    pub sample_rate: u32,
    pub behind_ms: f32,
    pub stretch_ratio: f32,
    pub underruns: i32,
    pub dropped_ms: u64,
    pub packets_played: u64,
    /// Times the queue ran out while the game was running (`CALAMANSI_AUDIO_QUEUE=1` only).
    pub ran_dry: u32,
    /// Android granted the low-latency output.
    pub low_latency: bool,
}

/// What the player can change while the game runs.
struct Controls {
    volume_percent: AtomicU32,
    low_latency: AtomicBool,
}

#[derive(Default)]
struct SharedTelemetry {
    ran_dry: AtomicU32,
    low_latency: AtomicBool,
    active: AtomicBool,
    sample_rate: AtomicU32,
    behind_tenths_ms: AtomicI32,
    ratio_milli: AtomicU32,
    underruns: AtomicI32,
    dropped_ms: AtomicU64,
    packets_played: AtomicU64,
    /// The game's speed in thousandths, 0 before it is set (AudioEngine::set_speed).
    speed_milli: AtomicU32,
}

impl SharedTelemetry {
    fn snapshot(&self) -> AudioTelemetry {
        AudioTelemetry {
            active: self.active.load(Ordering::Relaxed),
            sample_rate: self.sample_rate.load(Ordering::Relaxed),
            behind_ms: self.behind_tenths_ms.load(Ordering::Relaxed) as f32 * 0.1,
            stretch_ratio: self.ratio_milli.load(Ordering::Relaxed) as f32 * 0.001,
            underruns: self.underruns.load(Ordering::Relaxed),
            dropped_ms: self.dropped_ms.load(Ordering::Relaxed),
            packets_played: self.packets_played.load(Ordering::Relaxed),
            ran_dry: self.ran_dry.load(Ordering::Relaxed),
            low_latency: self.low_latency.load(Ordering::Relaxed),
        }
    }
}

pub struct AudioEngine {
    tx: Option<mpsc::Sender<Vec<[i16; 2]>>>,
    thread: Option<JoinHandle<()>>,
    telemetry: Arc<SharedTelemetry>,
    controls: Arc<Controls>,
}

impl AudioEngine {
    /// `managed`: hold the queue on its target and fade when it runs dry (`CALAMANSI_AUDIO_QUEUE`).
    pub fn start(managed: bool) -> Self {
        let (tx, rx) = mpsc::channel::<Vec<[i16; 2]>>();
        let telemetry = Arc::new(SharedTelemetry::default());
        let t = telemetry.clone();
        let controls = Arc::new(Controls {
            volume_percent: AtomicU32::new(100),
            low_latency: AtomicBool::new(false),
        });
        let c = controls.clone();
        let thread = std::thread::Builder::new()
            .name("calamansi-audio".into())
            .spawn(move || run_audio_thread(rx, t, c, managed))
            .ok();
        Self {
            tx: Some(tx),
            thread,
            telemetry,
            controls,
        }
    }

    /// 0 (muted) to 100.
    pub fn set_volume(&self, percent: u32) {
        self.controls.volume_percent.store(percent.min(100), Ordering::Relaxed);
    }

    /// Reopens the output when it changes.
    pub fn set_low_latency(&self, on: bool) {
        self.controls.low_latency.store(on, Ordering::Relaxed);
    }

    pub fn push(&self, samples: Vec<[i16; 2]>) {
        if samples.is_empty() {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(samples);
        }
    }

    /// Sound plays this many times faster at the same pitch, as the game does (fast forward, the speed limit).
    pub fn set_speed(&self, speed: f64) {
        self.telemetry.speed_milli.store((speed * 1000.0) as u32, Ordering::Relaxed);
    }

    pub fn telemetry(&self) -> AudioTelemetry {
        self.telemetry.snapshot()
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

trait AudioOutput {
    fn sample_rate(&self) -> u32;
    fn queued_source_frames(&mut self) -> i64;
    /// Plays `frames` at `rate` times their speed. False once the output is lost.
    fn write_source_frames(&mut self, frames: &[[i16; 2]], rate: f64) -> bool;
    /// How much the output takes from its queue at a time.
    fn burst_source_frames(&self) -> f64 {
        0.0
    }
    fn target_seconds(&self) -> f64 {
        0.10
    }
    fn low_latency(&self) -> bool {
        false
    }
    fn underruns(&self) -> i32 {
        0
    }
    fn set_idle(&mut self, _idle: bool) {}
}

/// How long to wait before trying to open an output again.
const RETRY: Duration = Duration::from_secs(2);
/// No sound for this long means the game is stopped.
const IDLE_AFTER: Duration = Duration::from_millis(500);

/// The output while there is one, and when to try for one again.
#[derive(Default)]
struct Output {
    device: Option<Box<dyn AudioOutput>>,
    retry_at: Option<Instant>,
    low_latency: bool,
    low_latency_refused: bool,
    /// Underruns of the outputs already closed.
    past_underruns: i32,
}

impl Output {
    /// Opens the output if there is none and it is time to. True when it was opened just now.
    fn ensure(
        &mut self,
        low_latency: bool,
        now: Instant,
        open: &mut dyn FnMut(bool) -> Option<Box<dyn AudioOutput>>,
    ) -> bool {
        if low_latency != self.low_latency {
            self.close();
            self.low_latency = low_latency;
            self.low_latency_refused = false;
            self.retry_at = None;
        }
        if self.device.is_some() || self.retry_at.is_some_and(|at| now < at) {
            return false;
        }
        self.retry_at = Some(now + RETRY);
        if low_latency && !self.low_latency_refused {
            self.device = open(true);
            if self.device.is_none() {
                log::warn!("AUDIO low-latency output refused, using the normal one");
                self.low_latency_refused = true;
            }
        }
        if self.device.is_none() {
            self.device = open(false);
        }
        self.device.is_some()
    }

    fn close(&mut self) {
        self.past_underruns = self.underruns();
        self.device = None;
    }

    fn underruns(&self) -> i32 {
        self.past_underruns + self.device.as_ref().map_or(0, |d| d.underruns())
    }
}

fn run_audio_thread(
    samples: mpsc::Receiver<Vec<[i16; 2]>>,
    telemetry: Arc<SharedTelemetry>,
    controls: Arc<Controls>,
    managed: bool,
) {
    let mut output = Output::default();
    let mut pacer = Pacer::new(managed);
    let mut total_dropped_frames = 0u64;
    let mut since_log = Instant::now();
    let mut last_input = Instant::now();

    loop {
        let wait = output
            .device
            .as_mut()
            .map_or(IDLE_AFTER, |d| pacer.patience(d.as_mut()));
        let mut input = match samples.recv_timeout(wait) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let Some(device) = output.device.as_mut() else {
                    continue;
                };
                if last_input.elapsed() < IDLE_AFTER {
                    if !pacer.fade_if_dry(device.as_mut()) {
                        output.close();
                    }
                    continue;
                }
                pacer.hold(device.as_mut());
                match samples.recv() {
                    Ok(c) => c,
                    Err(_) => break,
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        for more in samples.try_iter() {
            input.extend_from_slice(&more);
        }
        last_input = Instant::now();

        let low_latency = controls.low_latency.load(Ordering::Relaxed);
        let opened = output.ensure(low_latency, last_input, &mut open_audio_device);
        let playing = match output.device.as_mut() {
            Some(device) => {
                if opened {
                    pacer.start(device.as_ref());
                    telemetry.sample_rate.store(device.sample_rate(), Ordering::Relaxed);
                    telemetry.low_latency.store(device.low_latency(), Ordering::Relaxed);
                }
                pacer.speed = match telemetry.speed_milli.load(Ordering::Relaxed) {
                    0 => 1.0,
                    milli => f64::from(milli) / 1000.0,
                };
                let volume = controls.volume_percent.load(Ordering::Relaxed) as f32 / 100.0;
                pacer.take(device.as_mut(), &input, volume)
            }
            None => {
                pacer.keep_newest(&input);
                false
            }
        };
        if !playing {
            output.close();
        }
        telemetry.active.store(playing, Ordering::Relaxed);

        let behind_ms = pacer.behind / AUDIO_SAMPLE_RATE * 1000.0;
        let dropped_now = std::mem::take(&mut pacer.dropped) as u64;
        total_dropped_frames += dropped_now;
        let dropped_ms = (total_dropped_frames as f64 / AUDIO_SAMPLE_RATE * 1000.0) as u64;
        let xruns = output.underruns();

        telemetry
            .behind_tenths_ms
            .store((behind_ms * 10.0) as i32, Ordering::Relaxed);
        telemetry
            .ratio_milli
            .store((pacer.applied * 1000.0) as u32, Ordering::Relaxed);
        telemetry.underruns.store(xruns, Ordering::Relaxed);
        telemetry.ran_dry.store(pacer.ran_dry, Ordering::Relaxed);
        telemetry.dropped_ms.store(dropped_ms, Ordering::Relaxed);
        telemetry.packets_played.fetch_add(1, Ordering::Relaxed);

        if since_log.elapsed() >= Duration::from_secs(15) {
            log::info!(
                "AUDIO sound {:.1} ms behind, stretch {:.3}x (aim {:.3}x), trim {:+.3}%, dropped {} ms, underruns {}, ran dry {}",
                behind_ms,
                pacer.applied,
                pacer.ratio,
                pacer.trim * 100.0,
                dropped_ms,
                xruns,
                pacer.ran_dry
            );
            since_log = Instant::now();
        }
    }
    telemetry.active.store(false, Ordering::Relaxed);
}

/// How much faster or slower than the rates say playback may go to keep the queue near its
/// target, too little to hear.
const DRIFT: f64 = 0.005;
/// How fast the trim learns a steady difference between the rates, per packet and per target off.
const TRIM_GAIN: f64 = 3e-5;
/// How much sound to keep while there is no output to play it.
const KEEP_SECONDS: f64 = 0.05;
/// The longest a frame may take without the queue running dry at its shortest.
const UNEVEN_FRAME: f64 = 0.025;
/// How far above that least the target stays, so holding the queue there takes no stretching.
const SLACK: f64 = 0.01;

struct Pacer {
    /// How much faster than normal the game runs.
    speed: f64,
    stretch: Stretch,
    managed: bool,
    target: f64,
    /// Below this the queue may run dry before the next sound comes, so sound is stretched.
    least: f64,
    ratio: f64,
    applied: f64,
    /// A steady difference between the rates, learned from how far the queue sits off its target:
    /// a game paced by a 60.00 Hz display runs 0.3% fast.
    trim: f64,
    behind: f64,
    /// Ran dry or was stopped, and waits for this many frames before it plays again.
    refill: Option<usize>,
    idle: bool,
    /// The volume the last chunk ended on, which the next one starts from.
    gain: f32,
    chunk: Vec<[i16; 2]>,
    dropped: usize,
    ran_dry: u32,
}

impl Pacer {
    fn new(managed: bool) -> Self {
        Self {
            speed: 1.0,
            stretch: Stretch { matched: managed, ..Stretch::default() },
            managed,
            target: 0.0,
            least: 0.0,
            ratio: 1.0,
            applied: 1.0,
            trim: 0.0,
            behind: 0.0,
            refill: None,
            idle: false,
            gain: 0.0,
            chunk: Vec::new(),
            dropped: 0,
            ran_dry: 0,
        }
    }

    /// Starts on an output opened just now.
    fn start(&mut self, device: &dyn AudioOutput) {
        self.target = AUDIO_SAMPLE_RATE * device.target_seconds();
        self.least = 0.0;
        if self.managed {
            self.least = Self::enough(device);
            self.target = self.target.max(self.least + AUDIO_SAMPLE_RATE * SLACK);
        }
        self.ratio = 1.0;
        self.trim = 0.0;
        self.refill = None;
        self.idle = false;
        self.gain = 0.0;
    }

    /// Takes sound in while there is no output, holding on to the last of it only.
    fn keep_newest(&mut self, input: &[[i16; 2]]) {
        self.stretch.feed(input);
        let keep = (AUDIO_SAMPLE_RATE * KEEP_SECONDS) as usize;
        self.stretch.skip(self.stretch.pending().saturating_sub(keep));
        self.behind = self.stretch.pending() as f64;
    }

    /// The queue length below which the output's next burst finds too little.
    fn dry(device: &dyn AudioOutput) -> f64 {
        device.burst_source_frames() + AUDIO_SAMPLE_RATE * 0.005
    }

    /// The least sound that keeps the queue from running dry: what the output takes at once, an
    /// uneven frame, and what the stretcher holds back.
    fn enough(device: &dyn AudioOutput) -> f64 {
        Self::dry(device) + AUDIO_SAMPLE_RATE * UNEVEN_FRAME + (SEGMENT + SEEK) as f64
    }

    /// How long the next sound may take before the queue has to be looked at.
    fn patience(&self, device: &mut dyn AudioOutput) -> Duration {
        if !self.managed || self.refill.is_some() {
            return IDLE_AFTER;
        }
        let spare = device.queued_source_frames() as f64 - Self::dry(device);
        Duration::from_secs_f64((spare / AUDIO_SAMPLE_RATE).max(0.005)).min(IDLE_AFTER)
    }

    /// Plays what is left fading out, rather than stopping short, when the queue is about to run
    /// dry. False once the output is lost.
    fn fade_if_dry(&mut self, device: &mut dyn AudioOutput) -> bool {
        if !self.managed
            || self.refill.is_some()
            || device.queued_source_frames() as f64 > Self::dry(device)
        {
            return true;
        }
        self.ran_dry += 1;
        self.refill = Some((self.least + AUDIO_SAMPLE_RATE * SLACK) as usize);
        self.chunk.clear();
        self.stretch.flush(&mut self.chunk);
        ramp(&mut self.chunk, &mut self.gain, 0.0);
        self.chunk.is_empty() || device.write_source_frames(&self.chunk, 1.0)
    }

    /// Pauses the output while the game is stopped.
    fn hold(&mut self, device: &mut dyn AudioOutput) {
        device.set_idle(true);
        if self.managed {
            // It ran dry because the game stopped
            if !self.idle && self.refill.is_some() {
                self.ran_dry -= 1;
            }
            self.refill = Some(self.target as usize);
            self.gain = 0.0;
        }
        self.idle = true;
    }

    /// Queues `input`. False once the output is lost.
    fn take(&mut self, device: &mut dyn AudioOutput, input: &[[i16; 2]], volume: f32) -> bool {
        self.stretch.feed(input);
        let behind = device.queued_source_frames() as f64 + self.stretch.pending() as f64;
        self.behind = behind;
        if behind > self.target * 4.0 {
            self.dropped += self.stretch.skip((behind - self.target) as usize);
        }
        if self.refill.is_some_and(|frames| self.stretch.pending() < frames) {
            return true;
        }
        self.refill = None;
        if std::mem::take(&mut self.idle) {
            device.set_idle(false);
        }
        let error = (behind - self.target) / self.target;
        // a game at a quarter of its speed needs four times the sound, past the usual most
        let most = f64::max(2.5, 1.25 / self.speed);
        let wanted = ((1.0 - error) / self.speed).clamp(0.75 / self.speed, most);
        self.ratio += (wanted - self.ratio) * 0.1;
        // Deadzone keeps locked-FPS gameplay free of splices while catching low-buffer dips before xruns.
        let low_margin = (self.target * 0.30).min(self.target - self.least);
        let high_margin = self.target * 0.60 + (SEGMENT + SEEK) as f64;
        let ratio = if behind >= self.target - low_margin && behind <= self.target + high_margin {
            1.0 / self.speed
        } else {
            self.ratio
        };
        self.applied = ratio;
        let mut rate = 1.0;
        if self.managed {
            let error = error.clamp(-1.0, 1.0);
            // at another speed the queue says nothing about the rates
            if self.speed == 1.0 {
                self.trim = (self.trim + error * TRIM_GAIN).clamp(-DRIFT, DRIFT);
            }
            rate += error * DRIFT + self.trim;
        }
        self.chunk.clear();
        self.stretch.stretch(ratio, &mut self.chunk);
        ramp(&mut self.chunk, &mut self.gain, volume);
        self.chunk.is_empty() || device.write_source_frames(&self.chunk, rate)
    }
}

/// Scales `frames`, moving evenly from the volume the last ones ended on to `to`, so a change
/// makes no click.
fn ramp(frames: &mut [[i16; 2]], gain: &mut f32, to: f32) {
    if frames.is_empty() || (*gain == 1.0 && to == 1.0) {
        return;
    }
    let step = (to - *gain) / frames.len() as f32;
    for (i, frame) in frames.iter_mut().enumerate() {
        let g = *gain + step * (i + 1) as f32;
        *frame = frame.map(|v| (f32::from(v) * g).round() as i16);
    }
    *gain = to;
}

const SEGMENT: usize = 1024;
const OVERLAP: usize = 256;
const SEEK: usize = 192;
const HOP: usize = SEGMENT - OVERLAP;

#[derive(Default)]
struct Stretch {
    input: Vec<[f32; 2]>,
    at: f64,
    tail: Vec<[f32; 2]>,
    /// Where in `input` the last piece carries on, which is where `tail` came from.
    natural: Option<usize>,
    /// Compare pieces by shape rather than loudness, and follow on from the last piece when not
    /// stretching.
    matched: bool,
}

impl Stretch {
    fn feed(&mut self, samples: &[[i16; 2]]) {
        self.input
            .extend(samples.iter().map(|&[l, r]| [l as f32, r as f32]));
    }

    fn pending(&self) -> usize {
        self.input.len().saturating_sub(self.at as usize)
    }

    fn skip(&mut self, frames: usize) -> usize {
        let frames = frames.min(self.pending());
        self.at += frames as f64;
        if frames > 0 {
            self.natural = None;
            self.forget();
        }
        frames
    }

    /// Hands out what is left as it is, and starts over.
    fn flush(&mut self, out: &mut Vec<[i16; 2]>) {
        let from = self.natural.unwrap_or(self.at as usize).min(self.input.len());
        out.extend(self.input[from..].iter().map(|s| s.map(|v| v as i16)));
        self.input.clear();
        self.tail.clear();
        self.at = 0.0;
        self.natural = None;
    }

    /// Drops the input no piece can reach any more.
    fn forget(&mut self) {
        let used = (self.at as usize)
            .saturating_sub(SEEK)
            .min(self.natural.unwrap_or(usize::MAX))
            // a fast game steps past what has come in so far
            .min(self.input.len());
        if used > 0 {
            self.input.drain(..used);
            self.at -= used as f64;
            self.natural = self.natural.map(|n| n - used);
        }
    }

    /// The piece around `base` that most looks like the last one's continuation. Dividing by its
    /// own loudness keeps a louder piece from winning over a better match; a tie, as in silence,
    /// goes to the one nearest the continuation itself.
    fn best_match(&self, base: usize) -> usize {
        let natural = self.natural.unwrap_or(base);
        if natural == base && self.natural.is_some() {
            return base;
        }
        let score = |start: usize| {
            let (mut dot, mut energy) = (0.0f32, 1e-9f32);
            for (a, b) in self.input[start..start + OVERLAP].iter().zip(&self.tail) {
                let (a, b) = (a[0] + a[1], b[0] + b[1]);
                dot += a * b;
                energy += a * a;
            }
            dot / energy.sqrt()
        };
        (base.saturating_sub(SEEK)..=base + SEEK)
            .map(|start| (score(start), start))
            .max_by(|(a, x), (b, y)| {
                a.total_cmp(b)
                    .then(natural.abs_diff(*y).cmp(&natural.abs_diff(*x)))
            })
            .map_or(base, |(_, start)| start)
    }

    fn stretch(&mut self, ratio: f64, out: &mut Vec<[i16; 2]>) {
        let step = HOP as f64 / ratio;
        loop {
            if self.matched && ratio == 1.0 {
                self.at = self.natural.map_or(self.at, |n| n as f64);
            }
            let base = self.at.round() as usize;
            if base + SEEK + SEGMENT > self.input.len() {
                break;
            }
            let mut best = (f32::MIN, base);
            if self.tail.is_empty() || (ratio == 1.0 && !self.matched) {
                best.1 = base;
            } else if self.matched {
                best.1 = self.best_match(base);
            } else {
                for start in (base.saturating_sub(SEEK)..=base + SEEK).step_by(4) {
                    let score: f32 = (0..OVERLAP)
                        .step_by(2)
                        .map(|i| {
                            let (a, b) = (self.tail[i], self.input[start + i]);
                            (a[0] + a[1]) * (b[0] + b[1])
                        })
                        .sum();
                    if score > best.0 {
                        best = (score, start);
                    }
                }
            }
            let start = best.1;
            for i in 0..HOP {
                let sample = self.input[start + i];
                let mixed = if i < OVERLAP && !self.tail.is_empty() {
                    let w = i as f32 / OVERLAP as f32;
                    [
                        self.tail[i][0] * (1.0 - w) + sample[0] * w,
                        self.tail[i][1] * (1.0 - w) + sample[1] * w,
                    ]
                } else {
                    sample
                };
                out.push(mixed.map(|v| v.clamp(-32768.0, 32767.0) as i16));
            }
            self.tail = self.input[start + HOP..start + SEGMENT].to_vec();
            self.natural = self.matched.then_some(start + HOP);
            self.at += step;
        }
        self.forget();
    }
}

#[cfg(target_os = "android")]
fn open_audio_device(low_latency: bool) -> Option<Box<dyn AudioOutput>> {
    android_aaudio::AAudioDevice::open(low_latency).map(|d| Box::new(d) as Box<dyn AudioOutput>)
}

#[cfg(not(target_os = "android"))]
fn open_audio_device(_low_latency: bool) -> Option<Box<dyn AudioOutput>> {
    Some(Box::new(NullAudioOutput))
}

#[cfg(not(target_os = "android"))]
struct NullAudioOutput;

#[cfg(not(target_os = "android"))]
impl AudioOutput for NullAudioOutput {
    fn sample_rate(&self) -> u32 {
        AUDIO_SAMPLE_RATE.round() as u32
    }
    fn queued_source_frames(&mut self) -> i64 {
        (AUDIO_SAMPLE_RATE * 0.10) as i64
    }
    fn write_source_frames(&mut self, _frames: &[[i16; 2]], _rate: f64) -> bool {
        true
    }
}

#[cfg(target_os = "android")]
mod android_aaudio {
    use super::AudioOutput;
    use libloading::Library;
    use std::ffi::c_void;
    use zakuro_core::AUDIO_SAMPLE_RATE;

    const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
    const AAUDIO_FORMAT_PCM_I16: i32 = 1;
    const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
    const AAUDIO_PERFORMANCE_MODE_NONE: i32 = 10;
    const AAUDIO_PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
    const AAUDIO_USAGE_GAME: i32 = 14;
    const AAUDIO_SESSION_ID_ALLOCATE: i32 = 0;
    /// Seconds of sound to keep queued, and of silence to start with.
    const NORMAL: (f64, f64) = (0.14, 0.09);
    const LOW_LATENCY: (f64, f64) = (0.07, 0.06);
    /// The most sound a mixer takes at once, in seconds. Without the fast track AAudio gives half
    /// the capacity as the burst (175 ms on the AYN Thor, whose mixer takes 40 ms), and the queue
    /// then seemed about to run dry with plenty left.
    const MIXER_READ: f64 = 0.04;
    /// Writes in a row that may time out, 100 ms each, before the output counts as lost.
    const MOST_STALLS: u32 = 10;

    type FnCreateBuilder = unsafe extern "C" fn(*mut *mut c_void) -> i32;
    type FnBuilderSetI32 = unsafe extern "C" fn(*mut c_void, i32);
    type FnBuilderOpen = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
    type FnBuilderDelete = unsafe extern "C" fn(*mut c_void) -> i32;
    type FnStreamCmd = unsafe extern "C" fn(*mut c_void) -> i32;
    type FnStreamGetI32 = unsafe extern "C" fn(*mut c_void) -> i32;
    type FnStreamGetI64 = unsafe extern "C" fn(*mut c_void) -> i64;
    type FnStreamSetBuf = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type FnStreamWrite = unsafe extern "C" fn(*mut c_void, *const c_void, i32, i64) -> i32;

    pub struct AAudioDevice {
        _lib: Library,
        stream: *mut c_void,
        close: FnStreamCmd,
        start: FnStreamCmd,
        pause: FnStreamCmd,
        write: FnStreamWrite,
        frames_written: FnStreamGetI64,
        frames_read: FnStreamGetI64,
        xrun_count: FnStreamGetI32,
        rate: u32,
        burst: i32,
        target: f64,
        low_latency: bool,
        stalls: u32,
        step: f64,
        at: f64,
        last: [f32; 2],
        out: Vec<[i16; 2]>,
    }

    unsafe impl Send for AAudioDevice {}

    impl AAudioDevice {
        pub fn open(low_latency: bool) -> Option<Self> {
            let (target, prefill) = if low_latency { LOW_LATENCY } else { NORMAL };
            unsafe {
                let lib = Library::new("libaaudio.so").ok()?;
                let create_builder: FnCreateBuilder = *lib.get(b"AAudio_createStreamBuilder\0").ok()?;
                let set_dir: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setDirection\0").ok()?;
                let set_fmt: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setFormat\0").ok()?;
                let set_ch: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setChannelCount\0").ok()?;
                let set_share: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setSharingMode\0").ok()?;
                let set_perf: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setPerformanceMode\0").ok()?;
                let set_cap: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setBufferCapacityInFrames\0").ok()?;
                let open_stream: FnBuilderOpen = *lib.get(b"AAudioStreamBuilder_openStream\0").ok()?;
                let delete_builder: FnBuilderDelete = *lib.get(b"AAudioStreamBuilder_delete\0").ok()?;

                let close: FnStreamCmd = *lib.get(b"AAudioStream_close\0").ok()?;
                let start: FnStreamCmd = *lib.get(b"AAudioStream_requestStart\0").ok()?;
                let pause: FnStreamCmd = *lib.get(b"AAudioStream_requestPause\0").ok()?;
                let write: FnStreamWrite = *lib.get(b"AAudioStream_write\0").ok()?;
                let get_rate: FnStreamGetI32 = *lib.get(b"AAudioStream_getSampleRate\0").ok()?;
                let get_perf: FnStreamGetI32 = *lib.get(b"AAudioStream_getPerformanceMode\0").ok()?;
                let set_usage: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setUsage\0").ok()?;
                let set_session: FnBuilderSetI32 = *lib.get(b"AAudioStreamBuilder_setSessionId\0").ok()?;
                let get_burst: FnStreamGetI32 = *lib.get(b"AAudioStream_getFramesPerBurst\0").ok()?;
                let set_buf: FnStreamSetBuf = *lib.get(b"AAudioStream_setBufferSizeInFrames\0").ok()?;
                let get_buf: FnStreamGetI32 = *lib.get(b"AAudioStream_getBufferSizeInFrames\0").ok()?;
                let frames_written: FnStreamGetI64 = *lib.get(b"AAudioStream_getFramesWritten\0").ok()?;
                let frames_read: FnStreamGetI64 = *lib.get(b"AAudioStream_getFramesRead\0").ok()?;
                let xrun_count: FnStreamGetI32 = *lib.get(b"AAudioStream_getXRunCount\0").ok()?;

                let mut builder: *mut c_void = std::ptr::null_mut();
                if create_builder(&mut builder) != 0 || builder.is_null() {
                    return None;
                }
                set_dir(builder, AAUDIO_DIRECTION_OUTPUT);
                set_fmt(builder, AAUDIO_FORMAT_PCM_I16);
                set_ch(builder, 2);
                set_share(builder, AAUDIO_SHARING_MODE_SHARED);
                if low_latency {
                    set_perf(builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
                    // With no session AAudio asks for FAST and RAW together, which an output that
                    // has only FAST refuses altogether; a session of its own drops RAW
                    set_session(builder, AAUDIO_SESSION_ID_ALLOCATE);
                    set_usage(builder, AAUDIO_USAGE_GAME);
                } else {
                    set_perf(builder, AAUDIO_PERFORMANCE_MODE_NONE);
                }
                set_cap(builder, (target * 2.5 * 48_000.0) as i32);

                let mut stream: *mut c_void = std::ptr::null_mut();
                let res = open_stream(builder, &mut stream);
                delete_builder(builder);
                if res != 0 || stream.is_null() {
                    log::warn!("AAudio openStream failed: {res}");
                    return None;
                }

                let burst = get_burst(stream).max(64);
                let rate = get_rate(stream).max(1) as u32;
                let wanted = ((target * 2.0 * rate as f64) as u32)
                    .div_ceil(burst as u32)
                    .max(4) as i32
                    * burst;
                let _ = set_buf(stream, wanted);
                let actual_buf = get_buf(stream);
                // Without the fast track, or room for the target, it would only run dry
                if low_latency
                    && (get_perf(stream) != AAUDIO_PERFORMANCE_MODE_LOW_LATENCY
                        || (actual_buf as f64) < target * rate as f64)
                {
                    log::warn!(
                        "AAudio low latency: got mode {}, buffer={actual_buf} frames at {rate} Hz",
                        get_perf(stream)
                    );
                    close(stream);
                    return None;
                }

                // Pre-fill silence (~90 ms) before starting so hardware buffer never underruns on frame 1!
                let prefill_frames = ((prefill * rate as f64) as i32).min(actual_buf.max(burst));
                if prefill_frames > 0 {
                    let silence = vec![[0i16; 2]; prefill_frames as usize];
                    let _ = write(stream, silence.as_ptr().cast(), prefill_frames, 0);
                }

                let start_res = start(stream);
                if start_res != 0 {
                    log::warn!("AAudio requestStart failed: {start_res}");
                    close(stream);
                    return None;
                }
                log::info!(
                    "AAudio opened at {rate} Hz, burst={burst}, buffer={actual_buf} frames, low latency={low_latency}"
                );
                Some(Self {
                    _lib: lib,
                    stream,
                    close,
                    start,
                    pause,
                    write,
                    frames_written,
                    frames_read,
                    xrun_count,
                    rate,
                    burst,
                    target,
                    low_latency,
                    stalls: 0,
                    step: AUDIO_SAMPLE_RATE / rate as f64,
                    at: 0.0,
                    last: [0.0; 2],
                    out: Vec::new(),
                })
            }
        }
    }

    impl AudioOutput for AAudioDevice {
        fn sample_rate(&self) -> u32 {
            self.rate
        }

        fn queued_source_frames(&mut self) -> i64 {
            let dev_queued = unsafe { (self.frames_written)(self.stream) - (self.frames_read)(self.stream) }.max(0);
            (dev_queued as f64 * self.step) as i64
        }

        fn target_seconds(&self) -> f64 {
            self.target
        }

        fn burst_source_frames(&self) -> f64 {
            (self.burst as f64).min(self.rate as f64 * MIXER_READ) * self.step
        }

        fn low_latency(&self) -> bool {
            self.low_latency
        }

        fn underruns(&self) -> i32 {
            unsafe { (self.xrun_count)(self.stream) }
        }

        fn set_idle(&mut self, idle: bool) {
            unsafe {
                if idle {
                    let _ = (self.pause)(self.stream);
                } else {
                    let _ = (self.start)(self.stream);
                }
            }
        }

        fn write_source_frames(&mut self, frames: &[[i16; 2]], rate: f64) -> bool {
            let step = self.step * rate;
            self.out.clear();
            for frame in frames {
                let next = frame.map(f32::from);
                while self.at < 1.0 {
                    let t = self.at as f32;
                    self.out.push([
                        (self.last[0] + (next[0] - self.last[0]) * t) as i16,
                        (self.last[1] + (next[1] - self.last[1]) * t) as i16,
                    ]);
                    self.at += step;
                }
                self.at -= 1.0;
                self.last = next;
            }
            let mut done = 0usize;
            while done < self.out.len() {
                let written = unsafe {
                    (self.write)(
                        self.stream,
                        self.out[done..].as_ptr().cast(),
                        (self.out.len() - done) as i32,
                        100_000_000,
                    )
                };
                if written < 0 {
                    log::warn!("AAudio write failed: {written}");
                    return false;
                }
                if written == 0 {
                    self.stalls += 1;
                    return self.stalls < MOST_STALLS;
                }
                self.stalls = 0;
                done += written as usize;
            }
            true
        }
    }

    impl Drop for AAudioDevice {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.close)(self.stream);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsola_passthrough_is_bit_exact_at_unity() {
        let square: Vec<[i16; 2]> = (0..48_000)
            .map(|i| if (i / 37) % 2 == 0 { [6000; 2] } else { [-6000; 2] })
            .collect();
        let mut s = Stretch::default();
        let mut out = Vec::new();
        for chunk in square.chunks(547) {
            s.feed(chunk);
            s.stretch(1.0, &mut out);
        }
        assert!(out.len() > 40_000);
        assert_eq!(out, square[..out.len()]);
    }

    /// An output that plays only when told to.
    struct Speaker {
        queued: f64,
        burst: f64,
        target: f64,
        played: Vec<[i16; 2]>,
        lost: bool,
    }

    impl Default for Speaker {
        fn default() -> Self {
            Self { queued: 0.0, burst: 0.0, target: 0.14, played: Vec::new(), lost: false }
        }
    }

    impl AudioOutput for Speaker {
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn queued_source_frames(&mut self) -> i64 {
            self.queued as i64
        }
        fn write_source_frames(&mut self, frames: &[[i16; 2]], rate: f64) -> bool {
            self.queued += frames.len() as f64 / rate;
            self.played.extend_from_slice(frames);
            !self.lost
        }
        fn target_seconds(&self) -> f64 {
            self.target
        }
        fn burst_source_frames(&self) -> f64 {
            self.burst
        }
    }

    impl Speaker {
        fn play(&mut self, seconds: f64) {
            self.queued = (self.queued - AUDIO_SAMPLE_RATE * seconds).max(0.0);
        }
    }

    /// Sound that repeats nowhere, so where any piece of it came from is clear.
    fn noise(count: usize) -> Vec<[i16; 2]> {
        let mut x = 1u32;
        (0..count)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                [((x >> 16) as u16 as i16) / 2; 2]
            })
            .collect()
    }

    fn tone(count: usize) -> Vec<[i16; 2]> {
        (0..count)
            .map(|i| [((std::f64::consts::TAU * 440.0 * i as f64 / AUDIO_SAMPLE_RATE).sin() * 9000.0) as i16; 2])
            .collect()
    }

    #[test]
    fn a_lost_output_is_tried_again_every_two_seconds() {
        let start = Instant::now();
        let mut output = Output::default();
        let tries = std::cell::Cell::new(0);
        let mut none = |_: bool| {
            tries.set(tries.get() + 1);
            None
        };
        assert!(!output.ensure(false, start, &mut none));
        assert!(!output.ensure(false, start + Duration::from_millis(1999), &mut none));
        assert_eq!(tries.get(), 1);
        let mut some = |_: bool| Some(Box::new(Speaker::default()) as Box<dyn AudioOutput>);
        assert!(output.ensure(false, start + RETRY, &mut some));
        assert!(!output.ensure(false, start + RETRY * 5, &mut none), "it is open");
        output.close();
        assert!(output.ensure(false, start + RETRY * 5, &mut some));
    }

    #[test]
    fn a_refused_low_latency_output_falls_back_until_asked_again() {
        let start = Instant::now();
        let mut output = Output::default();
        let mut asked = Vec::new();
        let mut open = |low: bool| {
            asked.push(low);
            (!low).then(|| Box::new(Speaker::default()) as Box<dyn AudioOutput>)
        };
        assert!(output.ensure(true, start, &mut open));
        output.close();
        assert!(output.ensure(true, start + RETRY, &mut open));
        assert!(output.ensure(false, start + RETRY, &mut open), "a change reopens at once");
        assert!(output.ensure(true, start + RETRY, &mut open));
        assert_eq!(asked, [true, false, false, false, true, false]);
    }

    #[test]
    fn sound_kept_without_an_output_stays_bounded() {
        for managed in [false, true] {
            let mut pacer = Pacer::new(managed);
            for chunk in noise(200_000).chunks(547) {
                pacer.keep_newest(chunk);
            }
            assert!(pacer.behind <= AUDIO_SAMPLE_RATE * KEEP_SECONDS);
            assert!(pacer.stretch.input.len() < 3000);
            let mut speaker = Speaker { lost: true, ..Speaker::default() };
            pacer.start(&speaker);
            assert!(!pacer.take(&mut speaker, &noise(1500), 1.0), "a lost output is reported");
        }
    }

    /// A game paced by a 60.00 Hz display makes 0.3% more sound than the output plays; the queue
    /// still settles on its target, with no splice.
    #[test]
    fn a_game_running_a_little_fast_stays_near_the_target() {
        for speed in [1.003, 0.997] {
            let mut speaker = Speaker { queued: AUDIO_SAMPLE_RATE * 0.09, ..Speaker::default() };
            let mut pacer = Pacer::new(true);
            pacer.start(&speaker);
            let (mut made, mut at) = (0.0, 0);
            for frame in 0..60 * 240 {
                made += AUDIO_SAMPLE_RATE * speed / 60.0;
                let count = made as usize - at;
                at += count;
                assert!(pacer.take(&mut speaker, &vec![[1000; 2]; count], 1.0));
                speaker.play(1.0 / 60.0);
                assert!(speaker.queued > 0.0, "ran dry at frame {frame}");
                if frame > 60 * 30 {
                    assert_eq!(pacer.applied, 1.0, "stretched at frame {frame}");
                }
            }
            let behind_ms = pacer.behind / AUDIO_SAMPLE_RATE * 1000.0;
            assert!((behind_ms - 140.0).abs() < 20.0, "{speed}: {behind_ms:.0} ms behind");
            assert_eq!(pacer.dropped, 0);
        }
    }

    #[test]
    fn a_queue_that_ran_dry_fades_out_and_waits_to_fill_up() {
        let mut speaker = Speaker { queued: AUDIO_SAMPLE_RATE * 0.09, ..Speaker::default() };
        let mut pacer = Pacer::new(true);
        pacer.start(&speaker);
        let steady = [[8000i16; 2]; 547];
        for _ in 0..20 {
            assert!(pacer.take(&mut speaker, &steady, 1.0));
        }
        assert!(pacer.fade_if_dry(&mut speaker));
        assert_eq!(pacer.ran_dry, 0, "there is plenty left");

        speaker.queued = 0.0;
        assert!(pacer.fade_if_dry(&mut speaker) && pacer.fade_if_dry(&mut speaker));
        assert_eq!(pacer.ran_dry, 1);
        assert_eq!(*speaker.played.last().unwrap(), [0; 2]);
        assert!(speaker.played.windows(2).skip(1).all(|w| w[0][0].abs_diff(w[1][0]) < 100), "no click");

        let faded = speaker.played.len();
        assert!(pacer.take(&mut speaker, &steady, 1.0));
        assert_eq!(speaker.played.len(), faded, "one frame is not enough to start again on");
        for _ in 0..6 {
            assert!(pacer.take(&mut speaker, &steady, 1.0));
        }
        assert!(speaker.played.len() > faded);
        assert!(speaker.played[faded][0] < 100, "it fades in");
        assert_eq!(*speaker.played.last().unwrap(), [8000; 2]);
    }

    /// Plays a game at full speed for a while after its queue ran dry, looking at the queue as the
    /// audio thread does. Starting again on too little would run it dry over and over.
    #[test]
    fn a_queue_that_ran_dry_does_so_only_once() {
        for (target, burst_ms) in [(0.07, 4.0), (0.07, 10.0), (0.14, 4.0), (0.14, 20.0), (0.14, 40.0)] {
            let mut speaker = Speaker { target, burst: AUDIO_SAMPLE_RATE * burst_ms / 1000.0, ..Speaker::default() };
            let mut pacer = Pacer::new(true);
            pacer.start(&speaker);
            assert!(pacer.fade_if_dry(&mut speaker));
            for frame in 0..60 * 30 {
                assert!(pacer.take(&mut speaker, &[[1000; 2]; 546], 1.0));
                // frames are never quite even
                let mut left = if frame % 2 == 0 { 0.0127 } else { 0.0207 };
                loop {
                    let wait = pacer.patience(&mut speaker).as_secs_f64();
                    speaker.play(wait.min(left));
                    if wait >= left {
                        break;
                    }
                    left -= wait;
                    assert!(pacer.fade_if_dry(&mut speaker));
                }
            }
            assert_eq!(pacer.ran_dry, 1, "{target} s queued, {burst_ms} ms bursts");
            // stopping the game is not running dry
            speaker.queued = 0.0;
            assert!(pacer.fade_if_dry(&mut speaker));
            pacer.hold(&mut speaker);
            pacer.hold(&mut speaker);
            assert_eq!(pacer.ran_dry, 1);
        }
    }

    #[test]
    fn stretched_sound_is_longer_at_the_same_pitch_and_stops_cleanly() {
        let mut s = Stretch { matched: true, ..Stretch::default() };
        let mut out = Vec::new();
        for chunk in tone(65_456).chunks(547) {
            s.feed(chunk);
            s.stretch(1.5, &mut out);
        }
        let ratio = out.len() as f64 / 65_456.0;
        assert!((1.4..1.55).contains(&ratio), "stretched by {ratio}");
        let rises = out.windows(2).filter(|w| w[0][0] < 0 && w[1][0] >= 0).count();
        let pitch = rises as f64 / out.len() as f64 * AUDIO_SAMPLE_RATE;
        assert!((pitch - 440.0).abs() < 5.0, "pitch {pitch}");

        // back at full speed the sound follows on as it came in, with no splice
        let input = noise(60_000);
        let mut s = Stretch { matched: true, ..Stretch::default() };
        let mut out = Vec::new();
        let mut spliced = 0;
        for (i, chunk) in input.chunks(547).enumerate() {
            s.feed(chunk);
            s.stretch(if i < 40 { 1.3 } else { 1.0 }, &mut out);
            if i < 40 {
                spliced = out.len();
            }
        }
        let end = &out[spliced..];
        let from = input.windows(64).position(|w| *w == end[..64]).expect("the end is in the input");
        assert_eq!(*end, input[from..from + end.len()]);
    }

    #[test]
    fn a_quiet_match_beats_a_loud_mismatch() {
        // the continuation is quiet, and a loud unlike sound sits within reach of it
        let mut input: Vec<[f32; 2]> = tone(4000).iter().map(|s| s.map(|v| f32::from(v) * 0.05)).collect();
        let tail = input[1500..1500 + OVERLAP].to_vec();
        for (i, s) in input[1650..].iter_mut().enumerate() {
            *s = [if i % 90 < 45 { 30_000.0 } else { -30_000.0 }; 2];
        }
        input.splice(1400..1400, tail.clone());
        let s = Stretch { input, tail, matched: true, ..Stretch::default() };
        assert_eq!(s.best_match(1450), 1400);
    }

    #[test]
    fn volume_moves_evenly_and_leaves_full_sound_alone() {
        let mut gain = 1.0;
        let mut frames = noise(1000);
        ramp(&mut frames, &mut gain, 1.0);
        assert_eq!(frames, noise(1000));
        let mut frames = vec![[-32768i16, 32767]; 1000];
        ramp(&mut frames, &mut gain, 0.0);
        assert_eq!(frames[999], [0, 0]);
        assert!(frames.windows(2).all(|w| w[0][1] - w[1][1] < 40 && w[0][1] >= w[1][1]));
        ramp(&mut frames, &mut gain, 0.0);
        assert!(frames.iter().all(|f| *f == [0, 0]));
    }

    #[test]
    fn sound_keeps_up_with_the_speed_of_the_game() {
        for (speed, managed) in [0.25, 0.5, 2.0, 3.0, 8.0].into_iter().flat_map(|s| [(s, false), (s, true)]) {
            let mut speaker = Speaker { queued: AUDIO_SAMPLE_RATE * 0.09, ..Speaker::default() };
            let mut pacer = Pacer::new(managed);
            pacer.start(&speaker);
            pacer.speed = speed;
            let input = vec![[1000; 2]; (AUDIO_SAMPLE_RATE / 60.0 * speed) as usize];
            let mut dry = 0;
            for _ in 0..1200 {
                assert!(pacer.take(&mut speaker, &input, 1.0));
                dry += i32::from(speaker.queued < AUDIO_SAMPLE_RATE / 60.0);
                speaker.play(1.0 / 60.0);
            }
            // at a quarter of the speed one stretched segment takes longer to come in than the first queue lasts
            let starting = if speed < 0.5 { 10 } else { 0 };
            assert!(pacer.dropped == 0 && dry <= starting, "at {speed}x, managed {managed}: dropped {}, dry {dry}", pacer.dropped);
        }
    }
}
