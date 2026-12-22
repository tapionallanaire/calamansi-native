//! Android AAudio + WSOLA adaptive time-stretching audio output with live sync telemetry.
//!
//! Uses `libaaudio.so` via `libloading` so zero extra NDK static links are required, opens at
//! the device's native sample rate (e.g. 48 kHz) with linear resampling from 3DS's 32728 Hz,
//! and applies a WSOLA pacer with a +/-50 ms deadzone (1:1 bit-exact PCM at locked full speed,
//! smooth pitch-preserving stretch or catch-up drop if a spike occurs).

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
}

#[derive(Default)]
struct SharedTelemetry {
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
        }
    }
}

pub struct AudioEngine {
    tx: Option<mpsc::Sender<Vec<[i16; 2]>>>,
    thread: Option<JoinHandle<()>>,
    telemetry: Arc<SharedTelemetry>,
}

impl AudioEngine {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<Vec<[i16; 2]>>();
        let telemetry = Arc::new(SharedTelemetry::default());
        let t = telemetry.clone();
        let thread = std::thread::Builder::new()
            .name("calamansi-audio".into())
            .spawn(move || run_audio_thread(rx, t))
            .ok();
        Self {
            tx: Some(tx),
            thread,
            telemetry,
        }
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
    fn write_source_frames(&mut self, frames: &[[i16; 2]]);
    fn target_seconds(&self) -> f64 {
        0.10
    }
    fn underruns(&self) -> i32 {
        0
    }
    fn set_idle(&mut self, _idle: bool) {}
}

fn run_audio_thread(samples: mpsc::Receiver<Vec<[i16; 2]>>, telemetry: Arc<SharedTelemetry>) {
    let Ok(first) = samples.recv() else {
        return;
    };
    let Some(mut device) = open_audio_device() else {
        for _ in samples {}
        return;
    };
    telemetry.active.store(true, Ordering::Relaxed);
    telemetry.sample_rate.store(device.sample_rate(), Ordering::Relaxed);
    telemetry.ratio_milli.store(1000, Ordering::Relaxed);

    let mut pending = Some(first);
    let target = device.target_seconds();
    let mut pacer = Pacer::new(target, (target * 4.0, target));
    let mut total_dropped_frames = 0u64;
    let mut since_log = Instant::now();

    loop {
        let chunk = match pending
            .take()
            .map(Ok)
            .unwrap_or_else(|| samples.recv_timeout(Duration::from_millis(500)))
        {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                device.set_idle(true);
                match samples.recv() {
                    Ok(c) => {
                        device.set_idle(false);
                        c
                    }
                    Err(_) => break,
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let mut input = chunk;
        for more in samples.try_iter() {
            input.extend_from_slice(&more);
        }

        pacer.speed = match telemetry.speed_milli.load(Ordering::Relaxed) {
            0 => 1.0,
            milli => f64::from(milli) / 1000.0,
        };
        let behind = pacer.take(device.as_mut(), &input);
        let behind_ms = behind / AUDIO_SAMPLE_RATE * 1000.0;
        let dropped_now = std::mem::take(&mut pacer.dropped) as u64;
        total_dropped_frames += dropped_now;
        let dropped_ms = (total_dropped_frames as f64 / AUDIO_SAMPLE_RATE * 1000.0) as u64;
        let xruns = device.underruns();

        telemetry
            .behind_tenths_ms
            .store((behind_ms * 10.0) as i32, Ordering::Relaxed);
        telemetry
            .ratio_milli
            .store((pacer.applied * 1000.0) as u32, Ordering::Relaxed);
        telemetry.underruns.store(xruns, Ordering::Relaxed);
        telemetry.dropped_ms.store(dropped_ms, Ordering::Relaxed);
        telemetry.packets_played.fetch_add(1, Ordering::Relaxed);

        if since_log.elapsed() >= Duration::from_secs(15) {
            log::info!(
                "AUDIO sound {:.1} ms behind, stretch {:.3}x (aim {:.3}x), dropped {} ms, underruns {}",
                behind_ms,
                pacer.applied,
                pacer.ratio,
                dropped_ms,
                xruns
            );
            since_log = Instant::now();
        }
    }
    telemetry.active.store(false, Ordering::Relaxed);
}

struct Pacer {
    /// How much faster than normal the game runs.
    speed: f64,
    stretch: Stretch,
    target: f64,
    over: f64,
    to: f64,
    ratio: f64,
    applied: f64,
    chunk: Vec<[i16; 2]>,
    dropped: usize,
}

impl Pacer {
    fn new(target_seconds: f64, (over, to): (f64, f64)) -> Self {
        let frames = |s: f64| AUDIO_SAMPLE_RATE * s;
        Self {
            speed: 1.0,
            stretch: Stretch::default(),
            target: frames(target_seconds),
            over: frames(over),
            to: frames(to),
            ratio: 1.0,
            applied: 1.0,
            chunk: Vec::new(),
            dropped: 0,
        }
    }

    fn take(&mut self, device: &mut dyn AudioOutput, input: &[[i16; 2]]) -> f64 {
        self.stretch.feed(input);
        let behind = device.queued_source_frames() as f64 + self.stretch.pending() as f64;
        if behind > self.over {
            self.dropped += self.stretch.skip((behind - self.to) as usize);
        }
        // a game at a quarter of its speed needs four times the sound, past the usual most
        let most = f64::max(2.5, 1.25 / self.speed);
        let wanted = ((1.0 + (self.target - behind) / self.target) / self.speed).clamp(0.75 / self.speed, most);
        self.ratio += (wanted - self.ratio) * 0.1;
        // Deadzone keeps locked-FPS gameplay bit-exact 1:1 while catching low-buffer dips before xruns.
        let low_margin = self.target * 0.30;
        let high_margin = self.target * 0.60 + (SEGMENT + SEEK) as f64;
        let ratio = if behind >= self.target - low_margin && behind <= self.target + high_margin {
            1.0 / self.speed
        } else {
            self.ratio
        };
        self.applied = ratio;
        self.chunk.clear();
        self.stretch.stretch(ratio, &mut self.chunk);
        if !self.chunk.is_empty() {
            device.write_source_frames(&self.chunk);
        }
        behind
    }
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
        frames
    }

    fn stretch(&mut self, ratio: f64, out: &mut Vec<[i16; 2]>) {
        let step = HOP as f64 / ratio;
        loop {
            let base = self.at.round() as usize;
            if base + SEEK + SEGMENT > self.input.len() {
                break;
            }
            let mut best = (f32::MIN, base);
            if self.tail.is_empty() || ratio == 1.0 {
                best.1 = base;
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
            self.at += step;
        }
        // a fast game steps past what has come in so far
        let used = (self.at as usize).saturating_sub(SEEK).min(self.input.len());
        if used > 0 {
            self.input.drain(..used);
            self.at -= used as f64;
        }
    }
}

#[cfg(target_os = "android")]
fn open_audio_device() -> Option<Box<dyn AudioOutput>> {
    android_aaudio::AAudioDevice::open().map(|d| Box::new(d) as Box<dyn AudioOutput>)
}

#[cfg(not(target_os = "android"))]
fn open_audio_device() -> Option<Box<dyn AudioOutput>> {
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
    fn write_source_frames(&mut self, _frames: &[[i16; 2]]) {}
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
    const AAUDIO_TARGET: f64 = 0.14;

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
        step: f64,
        at: f64,
        last: [f32; 2],
        out: Vec<[i16; 2]>,
    }

    unsafe impl Send for AAudioDevice {}

    impl AAudioDevice {
        pub fn open() -> Option<Self> {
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
                set_perf(builder, AAUDIO_PERFORMANCE_MODE_NONE);
                set_cap(builder, (AAUDIO_TARGET * 2.5 * 48_000.0) as i32);

                let mut stream: *mut c_void = std::ptr::null_mut();
                let res = open_stream(builder, &mut stream);
                delete_builder(builder);
                if res != 0 || stream.is_null() {
                    log::warn!("AAudio openStream failed: {res}");
                    return None;
                }

                let burst = get_burst(stream).max(64);
                let rate = get_rate(stream).max(1) as u32;
                let wanted = ((AAUDIO_TARGET * 2.0 * rate as f64) as u32)
                    .div_ceil(burst as u32)
                    .max(4) as i32
                    * burst;
                let _ = set_buf(stream, wanted);
                let actual_buf = get_buf(stream);

                // Pre-fill ~90 ms of silence before starting so hardware buffer never underruns on frame 1!
                let prefill_frames = ((0.09 * rate as f64) as i32).min(actual_buf.max(burst));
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
                    "AAudio opened at {rate} Hz, burst={burst}, buffer={actual_buf} frames"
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
            AAUDIO_TARGET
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

        fn write_source_frames(&mut self, frames: &[[i16; 2]]) {
            self.out.clear();
            for frame in frames {
                let next = frame.map(f32::from);
                while self.at < 1.0 {
                    let t = self.at as f32;
                    self.out.push([
                        (self.last[0] + (next[0] - self.last[0]) * t) as i16,
                        (self.last[1] + (next[1] - self.last[1]) * t) as i16,
                    ]);
                    self.at += self.step;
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
                if written <= 0 {
                    break;
                }
                done += written as usize;
            }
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

    /// A device that plays at its own rate while the game's sound comes in.
    struct Playing(f64);

    impl AudioOutput for Playing {
        fn sample_rate(&self) -> u32 {
            AUDIO_SAMPLE_RATE as u32
        }
        fn queued_source_frames(&mut self) -> i64 {
            self.0 as i64
        }
        fn write_source_frames(&mut self, frames: &[[i16; 2]]) {
            self.0 += frames.len() as f64;
        }
    }

    #[test]
    fn sound_keeps_up_with_the_speed_of_the_game() {
        for speed in [0.25, 0.5, 2.0, 3.0, 8.0] {
            let mut pacer = Pacer::new(0.14, (0.56, 0.14));
            pacer.speed = speed;
            let mut device = Playing(AUDIO_SAMPLE_RATE * 0.09);
            let frame = AUDIO_SAMPLE_RATE / 60.0;
            let input = vec![[1000; 2]; (frame * speed) as usize];
            let mut dry = 0;
            for _ in 0..1200 {
                pacer.take(&mut device, &input);
                device.0 -= frame;
                dry += i32::from(device.0 < 0.0);
                device.0 = device.0.max(0.0);
            }
            // at a quarter of the speed one stretched segment takes longer to come in than the first queue lasts
            let starting = if speed < 0.5 { 10 } else { 0 };
            assert!(pacer.dropped == 0 && dry <= starting, "at {speed}x: dropped {}, dry {dry}", pacer.dropped);
        }
    }
}
