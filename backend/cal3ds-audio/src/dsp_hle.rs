// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/hle.{h,cpp}. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-hle-core`: DSP HLE state machine, pipes, final mixer, delay effect and AAC binary pipe.
//!
//! The DSP firmware in Rust: state machine, pipes, and frames that the output asks for ahead of time.

#[cfg(test)]
mod tests;

use crate::aac::{AacDecoder, CODEC_DECODE_AAC};
use crate::dsp_memory::{DspConfig, MixBuffers, REGIONS, Region, SOURCES, SourceConfig, SourceStatus};
use crate::mixers::Mixers;
use crate::output::{MixAhead, Output, lock_briefly};
use crate::source::{QuadFrame, Source, WaitOutcome};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::dsp::{DspEvent, DspInterrupt, DspPipe, DspPort, Record, SAMPLES_PER_FRAME, StereoFrame};
use cal3ds_api::regions::{DSP_RAM_PADDR, DSP_RAM_SIZE};
use cal3ds_api::{PAddr, Settings, State, StateError, StateMode, StateReader, StateWriter};
use cal3ds_common::logging::PROFILING;
use cal3ds_common::logging::experiments::Experiment;
use cal3ds_common::math::city_hash64;
use cal3ds_mem::GuestMemory;
use parking_lot::Mutex;
use std::mem::offset_of;
use std::sync::Arc;

/// Cycles of the ARM11 per frame: a sample is 4096 cycles of the DSP, and one of those is 2 of the ARM11. Checked
/// against a rough test on hardware, and against the firmware.
const FRAME_CYCLES: u32 = SAMPLES_PER_FRAME as u32 * 4096 * 2;

/// Frames the audio thread may mix between two ticks of the emulation: half a second of them. An emulation that stands
/// still for longer than that is paused, or loading a state, and sound that goes on by itself would be out of place.
const MOST_FRAMES_AHEAD: u32 = 100;
/// The last of them, over which the sound goes down rather than be cut off at the end.
const FADING_FRAMES_AHEAD: u32 = 30;
/// How much of it comes back with each frame once the emulation ticks again.
const GAIN_BACK_PER_FRAME: f32 = 0.25;

/// Where the 15 structures are in a region, in the order the firmware tells them to the application.
const STRUCTURES: [usize; 15] = [
    offset_of!(Region, frame_counter),
    offset_of!(Region, source_config),
    offset_of!(Region, source_status),
    offset_of!(Region, adpcm_coefficients),
    offset_of!(Region, dsp_config),
    offset_of!(Region, dsp_status),
    offset_of!(Region, final_samples),
    offset_of!(Region, mix),
    offset_of!(Region, compressor),
    offset_of!(Region, dsp_debug),
    offset_of!(Region, unknown1),
    offset_of!(Region, unknown2),
    offset_of!(Region, unknown3),
    offset_of!(Region, unknown4),
    offset_of!(Region, unknown5),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum DspState {
    Off,
    On,
    Sleeping,
}

/// The order of locks is [`Output`], then `inner`.
pub struct DspHle {
    inner: Arc<Mutex<Inner>>,
    output: Output,
    pipes: [Vec<u8>; 4],
    events: Vec<DspEvent>,
    aac: AacDecoder,

    // On hardware the firmware goes to sleep at its next frame, only then sends the reply and its interrupt, and sets
    // reply register 0 two frames later. NSMB2 races with it: when the reply comes at once, opening the HOME menu ends
    // in a fatal error.
    sleep_pending: bool,
    sleep_reply_frames: u32,

    in_run_ahead: bool,
    realtime: bool,
}

/// Shared with the audio thread, which mixes ahead when the emulation is late. It uses `try_lock`.
struct Inner {
    memory: Arc<GuestMemory>,
    state: DspState,
    sources: [Source; SOURCES],
    mixers: Mixers,
    /// DSP memory as it was when the DSP went to sleep.
    asleep: Option<Vec<u8>>,
    /// Frames the audio thread mixed since the last tick of the emulation.
    frames_ahead: u32,
    /// What the last frame was multiplied by at its end: 1, except around the limit of frames mixed ahead.
    output_gain: f32,
    report: Report,
}

/// For the log of a profiling build: what happened since it was last written.
#[derive(Default)]
struct Report {
    ticks: u32,
    left_out: u32,
    ahead: u32,
    /// Of the frames mixed ahead, those in which a source waited for more.
    waits: u32,
    went_on: u32,
    ended: u32,
    /// The most sources that played in a frame mixed ahead, and the most of them that had nothing more queued.
    playing: usize,
    unqueued: usize,
    /// The fewest frames one of those had left before the frame was mixed.
    closest: Option<u32>,
}

impl DspHle {
    pub fn new(memory: Arc<GuestMemory>, mut output: Output) -> Self {
        let inner = Inner {
            memory,
            state: DspState::Off,
            sources: std::array::from_fn(Source::new),
            mixers: Mixers::new(),
            asleep: None,
            frames_ahead: 0,
            output_gain: 1.0,
            report: Report::default(),
        };
        inner.write(0, &vec![0u8; DSP_RAM_SIZE as usize]);
        let inner = Arc::new(Mutex::new(inner));
        output.set_mix_ahead(Some(inner.clone()));
        Self {
            inner,
            output,
            pipes: Default::default(),
            events: Vec::new(),
            aac: AacDecoder::new(),
            sleep_pending: false,
            sleep_reply_frames: 0,
            in_run_ahead: false,
            realtime: true,
        }
    }

    fn raise(&mut self, kind: DspInterrupt, pipe: DspPipe) {
        self.events.push(DspEvent { kind, pipe });
    }

    /// The application changes the state of the DSP. Which parts of it the firmware resets and keeps is not known; this
    /// is close enough.
    ///
    /// Waking up garbles some of the structures in memory on hardware, which this does not do. Applications keep their
    /// state before they put the DSP to sleep, and put it back.
    fn change_state(&mut self, change: u8) {
        self.finish_pending_sleep();
        self.sleep_reply_frames = 0;
        match change {
            0 => {
                log::info!("the application initializes the DSP");
                self.start(Inner::initialize);
            }
            1 => {
                log::info!("the application shuts the DSP down");
                self.inner.lock().state = DspState::Off;
            }
            2 => {
                log::info!("the application wakes the DSP");
                self.start(Inner::wake);
            }
            3 => {
                log::info!("the application puts the DSP to sleep");
                self.sleep_pending = true;
            }
            _ => {
                log::error!("the application asks for the unknown DSP state {change}");
                self.inner.lock().state = DspState::Off;
            }
        }
    }
    fn start(&mut self, prepare: fn(&mut Inner)) {
        {
            let mut inner = self.inner.lock();
            prepare(&mut inner);
            inner.state = DspState::On;
        }
        self.aac.reset();
        self.pipes.iter_mut().for_each(Vec::clear);
        self.send_structure_addresses();
    }
    fn finish_pending_sleep(&mut self) {
        if std::mem::take(&mut self.sleep_pending) {
            self.inner.lock().sleep();
            self.send_structure_addresses();
        }
    }
    /// Their number, and where they are in the data memory of the DSP, which counts 16-bit words.
    fn send_structure_addresses(&mut self) {
        let addresses = STRUCTURES.map(|offset| 0x8000 + (offset / 2) as u16);
        let words = std::iter::once(addresses.len() as u16).chain(addresses);
        self.pipes[DspPipe::Audio as usize].extend(words.flat_map(u16::to_le_bytes));
        self.raise(DspInterrupt::Pipe, DspPipe::Audio);
    }

    fn is_on(&self) -> bool {
        self.inner.lock().state == DspState::On
    }
}

fn check_register(register: u32) {
    if register != 0 {
        log::error!("unknown register {register} of the DSP");
    }
}

impl Inner {
    fn read<T: Pod>(&self, offset: usize) -> T {
        let at = PAddr(DSP_RAM_PADDR + offset as u32);
        self.memory.phys(at, size_of::<T>() as u32).and_then(|memory| memory.read(0)).expect("inside of DSP memory")
    }
    fn write<T: Pod>(&self, offset: usize, data: &[T]) {
        let written = self.memory.write_phys(PAddr(DSP_RAM_PADDR + offset as u32), bytemuck::cast_slice(data));
        debug_assert!(written);
    }

    fn initialize(&mut self) {
        self.write(0, &vec![0u8; DSP_RAM_SIZE as usize]);
        self.mixers.reset();
        self.sources.iter_mut().for_each(Source::reset);
    }
    fn sleep(&mut self) {
        let mut kept = vec![0; DSP_RAM_SIZE as usize];
        self.memory.phys(PAddr(DSP_RAM_PADDR), DSP_RAM_SIZE).expect("DSP memory").copy_to(0, &mut kept);
        self.asleep = Some(kept);
        self.mixers.sleep();
        self.sources.iter_mut().for_each(Source::sleep);
        self.state = DspState::Sleeping;
    }
    /// Without a sleep before it, this is as [`Self::initialize`].
    fn wake(&mut self) {
        let kept = self.asleep.take().unwrap_or_else(|| vec![0; DSP_RAM_SIZE as usize]);
        self.write(0, &kept);
        self.mixers.wake();
        self.sources.iter_mut().for_each(Source::wake);
    }

    /// The regions that the DSP reads and writes: it reads the one with the higher frame counter, unless that wrapped
    /// around.
    fn regions(&self) -> [usize; 2] {
        let [first, second] = REGIONS;
        let [a, b] = REGIONS.map(|region| self.read::<u16>(region + offset_of!(Region, frame_counter)));
        let reads_first = match (a, b) {
            (0xFFFF, b) if b != 0xFFFE => false,
            (a, 0xFFFF) if a != 0xFFFE => true,
            _ => a > b,
        };
        if reads_first { [first, second] } else { [second, first] }
    }

    /// Hears and answers the application, and makes its frame unless that is left out.
    ///
    /// The semaphore, with which the application says that it is done writing, is not looked at.
    fn run(&mut self, leave_out: bool) -> Option<StereoFrame> {
        let [read, write] = self.regions();
        let coefficients: [[i16; 16]; SOURCES] = self.read(read + offset_of!(Region, adpcm_coefficients));
        let mut statuses = [SourceStatus::default(); SOURCES];
        let mut mixes: [QuadFrame; 3] = [[[0; 4]; SAMPLES_PER_FRAME]; 3];
        for i in 0..SOURCES {
            let at = read + offset_of!(Region, source_config) + i * size_of::<SourceConfig>();
            let mut config: SourceConfig = self.read(at);
            let is_dirty = config.dirty.get() != 0;
            let source = &mut self.sources[i];
            if leave_out {
                statuses[i] = source.tick_without_frame(&self.memory, &mut config, &coefficients[i]);
            } else {
                statuses[i] = source.tick(&self.memory, &mut config, &coefficients[i]);
                mixes.iter_mut().enumerate().for_each(|(mix, out)| source.mix_into(mix, out));
            }
            if is_dirty {
                self.write(at, &[config]);
            }
        }
        self.write(write + offset_of!(Region, source_status), &statuses);

        let at = read + offset_of!(Region, dsp_config);
        let mut config: DspConfig = self.read(at);
        let is_dirty = config.dirty.get() != 0;
        if leave_out {
            self.mixers.tick_without_frame(&mut config);
        } else {
            let sent: MixBuffers = self.read(read + offset_of!(Region, mix));
            let mut returned = MixBuffers::zeroed();
            self.mixers.tick(&mut config, &sent, &mut returned, &mixes);
            for (bus, samples) in returned.iter().enumerate() {
                if self.mixers.aux_enabled()[bus] {
                    self.write(write + offset_of!(Region, mix) + bus * size_of_val(samples), samples);
                }
            }
            self.write(write + offset_of!(Region, final_samples), self.mixers.output());
        }
        if is_dirty {
            self.write(at, &[config]);
        }
        // Unknown, and dropped frames
        self.write(write + offset_of!(Region, dsp_status), &[0u16; 2]);
        (!leave_out).then(|| *self.mixers.output())
    }

    /// Emulation thread, once per frame while the DSP is on.
    fn tick(&mut self, leave_out: bool) -> Option<StereoFrame> {
        self.frames_ahead = 0;
        if PROFILING {
            self.note_tick(leave_out);
        }
        let mut frame = self.run(leave_out)?;
        self.apply_gain(&mut frame, (self.output_gain + GAIN_BACK_PER_FRAME).min(1.0));
        Some(frame)
    }

    /// Takes a frame from the gain the last one ended at to another.
    fn apply_gain(&mut self, frame: &mut StereoFrame, target: f32) {
        if self.output_gain == 1.0 && target == 1.0 {
            return;
        }
        let step = (target - self.output_gain) / SAMPLES_PER_FRAME as f32;
        let mut gain = self.output_gain;
        for sample in frame {
            gain += step;
            *sample = sample.map(|s| (f32::from(s) * gain) as i16);
        }
        self.output_gain = target;
    }

    fn note_tick(&mut self, left_out: bool) {
        let report = &mut self.report;
        report.ticks += 1;
        if report.ticks >= 1024 {
            // Every five seconds or so
            let Report { left_out, ahead, waits, went_on, ended, playing, unqueued, closest, .. } = *report;
            if left_out != 0 {
                log::info!("{left_out} frames left out: the device had more than enough");
            }
            if ahead != 0 {
                log::info!(
                    "{ahead} frames mixed ahead of the emulation, with a source waiting for more in {waits}; of the \
                     sources that waited {went_on} went on with more and {ended} ended; up to {playing} sources played, \
                     up to {unqueued} of them with nothing more queued, the closest to its end {closest:?} frames from it"
                );
            }
            *report = Report::default();
        }
        report.left_out += u32::from(left_out);
        for source in &mut self.sources {
            match source.take_wait_outcome() {
                WaitOutcome::None => {}
                WaitOutcome::WentOn => report.went_on += 1,
                WaitOutcome::Ended => report.ended += 1,
            }
        }
    }
}

impl MixAhead for Mutex<Inner> {
    /// As [`Inner::run`], without the application: its configuration is as the last tick left it, and what it is told
    /// about the sources it reads at the next one.
    fn mix_ahead(&self, out: &mut StereoFrame) -> bool {
        let Some(mut inner) = lock_briefly(self) else { return false };
        let inner = &mut *inner;
        if inner.state != DspState::On || inner.frames_ahead >= MOST_FRAMES_AHEAD {
            return false;
        }
        inner.frames_ahead += 1;
        if PROFILING {
            let report = &mut inner.report;
            let left = inner.sources.iter().filter_map(Source::frames_left);
            report.playing = report.playing.max(inner.sources.iter().filter(|source| source.is_enabled()).count());
            report.unqueued = report.unqueued.max(left.clone().count());
            report.closest = report.closest.into_iter().chain(left).min();
        }

        let mut mixes: [QuadFrame; 3] = [[[0; 4]; SAMPLES_PER_FRAME]; 3];
        for source in &mut inner.sources {
            source.tick_ahead(&inner.memory);
            mixes.iter_mut().enumerate().for_each(|(mix, out)| source.mix_into(mix, out));
        }
        inner.mixers.tick_ahead(&mixes);
        inner.report.ahead += 1;
        inner.report.waits += u32::from(inner.sources.iter().any(Source::is_waiting));

        // Down to nothing over the last frames before this stops
        let left = (MOST_FRAMES_AHEAD - inner.frames_ahead) as f32;
        *out = *inner.mixers.output();
        inner.apply_gain(out, (left / FADING_FRAMES_AHEAD as f32).min(1.0));
        true
    }
}

impl DspPort for DspHle {
    /// The firmware is not run. Only its hashes are logged.
    fn load_component(&mut self, program: &[u8]) {
        log::info!("firmware hash: {:#018x}", city_hash64(program));
        // Some versions of the firmware have the places of the structures here.
        if program.len() > 0x37C {
            log::info!("structures hash: {:#018x}", city_hash64(&program[0x340..][..60]));
        }
    }
    fn unload_component(&mut self) {}

    fn recv_ready(&self, register: u32) -> bool {
        check_register(register);
        !self.sleep_pending && self.sleep_reply_frames == 0
    }
    /// The application reads this after it asked the DSP to shut down or sleep, to see that it did. While it goes to
    /// sleep, this is what the reply will be.
    fn recv(&mut self, register: u32) -> u16 {
        check_register(register);
        (!self.recv_ready(0) || !self.is_on()).into()
    }
    fn set_semaphore(&mut self, _value: u16) {}

    fn pipe_read(&mut self, pipe: DspPipe, len: usize) -> Vec<u8> {
        if len > usize::from(u16::MAX) {
            log::error!("cannot read {len} bytes from a pipe at once");
            return Vec::new();
        }
        let data = &mut self.pipes[pipe as usize];
        if len > data.len() {
            log::warn!("{len} bytes were asked for from pipe {pipe:?}, which has {}", data.len());
        }
        data.drain(..len.min(data.len())).collect()
    }
    fn pipe_readable(&self, pipe: DspPipe) -> usize {
        self.pipes[pipe as usize].len()
    }
    fn pipe_write(&mut self, pipe: DspPipe, data: &[u8]) {
        match pipe {
            DspPipe::Audio => match data {
                &[change, _, _, _] => self.change_state(change),
                _ => log::error!("{} bytes were written to the audio pipe", data.len()),
            },
            DspPipe::Binary => {
                let Ok(request) = <&[u8; 32]>::try_from(data) else {
                    log::error!("{} bytes were written to the binary pipe", data.len());
                    return;
                };
                let codec = u16::from_le_bytes([request[0], request[1]]);
                if codec != CODEC_DECODE_AAC {
                    log::error!("unknown codec {codec} on the binary pipe");
                    return;
                }
                // Hardware takes its time for this. Here the reply is there at once.
                let memory = self.inner.lock().memory.clone();
                let reply = if self.in_run_ahead {
                    self.aac.request_in_run_ahead(&memory, request)
                } else {
                    self.aac.request(&memory, request)
                };
                self.pipes[DspPipe::Binary as usize] = reply.into();
                self.raise(DspInterrupt::Pipe, DspPipe::Binary);
            }
            DspPipe::Debug | DspPipe::Dma => log::error!("nothing reads the pipe {pipe:?}"),
        }
    }

    /// `frame_time_scale` is `Pacing::stable_frame_time_scale`. It counts only with real-time sound, which is made in
    /// step with real time however slowly the game runs.
    fn tick(&mut self, frame_time_scale: f64) -> i64 {
        if self.sleep_pending {
            self.finish_pending_sleep();
            self.sleep_reply_frames = 2;
        } else if self.sleep_reply_frames > 0 {
            self.sleep_reply_frames -= 1;
            if self.sleep_reply_frames == 0 {
                self.raise(DspInterrupt::Zero, DspPipe::Debug);
            }
        }
        if self.is_on() {
            self.output.produce(|leave_out| self.inner.lock().tick(leave_out));
            self.raise(DspInterrupt::Pipe, DspPipe::Audio);
        }
        let realtime = self.realtime || Experiment::RealtimeAudio.on();
        // The limit is arbitrary, and keeps the scale from going towards 0.
        let scale = if realtime { frame_time_scale.max(0.01) } else { 1.0 };
        (f64::from(FRAME_CYCLES) / scale) as i64
    }
    fn take_events(&mut self, out: &mut Vec<DspEvent>) {
        out.append(&mut self.events);
    }

    fn output_csnd_frame(&mut self, frame: &StereoFrame) {
        self.output.csnd_frame(frame);
    }
    fn set_run_ahead(&mut self, muted: bool, depth: u32) {
        self.in_run_ahead = depth > 0;
        self.output.set_run_ahead(muted, depth);
    }
    fn allow_mix_ahead(&mut self, allowed: bool) {
        self.output.allow_mix_ahead(allowed);
    }
    fn set_recording(&mut self, record: Option<Record>) {
        self.output.set_recording(record);
    }
    fn apply_settings(&mut self, settings: &Settings) {
        self.realtime = settings.enable_realtime_audio;
        self.output.apply_settings(settings);
    }
    fn pause(&mut self, on: bool) {
        self.output.pause(on);
    }
}

/// The stream to the device stays open while a state is loaded. The AAC decoder is not part of a state. After a save
/// state it starts over; for Run-Ahead it stays as it is, with the overlap of its last frame, and what it decoded is
/// kept for the replay.
///
/// Sources read guest memory on the audio thread. So whoever loads a save state calls `allow_mix_ahead(false)` before
/// guest memory is replaced, and allows it again after all is loaded.
impl State for DspHle {
    fn save(&self, w: &mut StateWriter<'_>) {
        let inner = self.inner.lock();
        w.section(*b"DSPh", 1, |w| {
            w.pod(&(inner.state as u8));
            self.pipes.iter().for_each(|pipe| w.slice(pipe));
            w.flag(self.sleep_pending);
            w.pod(&self.sleep_reply_frames);
            inner.sources.iter().for_each(|source| source.save(w));
            inner.mixers.save(w);
            w.flag(inner.asleep.is_some());
            if let Some(memory) = &inner.asleep {
                w.bytes(memory);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        if r.mode() == StateMode::SaveState {
            self.aac.reset();
        }
        self.events.clear();
        let mut inner = self.inner.lock();
        // What it stays at if the state is bad
        inner.state = DspState::Off;
        inner.frames_ahead = 0;
        inner.output_gain = 1.0;
        r.section(*b"DSPh", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let state = match r.pod::<u8>()? {
                0 => DspState::Off,
                1 => DspState::On,
                2 => DspState::Sleeping,
                _ => return Err(StateError::Invalid("unknown state of the DSP")),
            };
            for pipe in &mut self.pipes {
                *pipe = r.vec()?;
            }
            self.sleep_pending = r.flag()?;
            self.sleep_reply_frames = r.pod()?;
            for source in &mut inner.sources {
                source.load(r)?;
            }
            inner.mixers.load(r)?;
            inner.asleep = if r.flag()? { Some(r.bytes(DSP_RAM_SIZE as usize)?.to_vec()) } else { None };
            inner.state = state;
            Ok(())
        })
    }
}
