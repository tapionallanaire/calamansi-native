// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/csnd. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-csnd`: CSND service.
//!
//! `csnd:SND`: the old sound chip. Commands arrive here; the mixing is `cal3ds_audio::csnd`.
//!
//! A game writes lists of commands into memory that it shares with the service, and `ExecuteCommands` carries them out at
//! once. Volumes do not jump: a timer moves them in 40 steps. Another timer makes a frame of sound whenever the DSP makes
//! one, and before each access to the registers the samples up to that moment are made.

#[cfg(test)]
mod tests;

use bytemuck::{Pod, Zeroable};
use cal3ds_api::dsp::{SAMPLES_PER_FRAME, StereoFrame};
use cal3ds_api::regions::PAGE_SIZE;
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, PAddr, ResultCode, State,
    StateError, StateReader, StateWriter, VAddr,
};
use cal3ds_audio::csnd::{Csnd, Format, LOOP_ADPCM_RELOAD, capture_cnt, cnt};
use cal3ds_common::logging::experiments::Experiment;
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::OUT_OF_MEMORY;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy, Target};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::process::{RegionId, SharedMemory, perm};
use cal3ds_kernel::timing::{EventId, us_to_cycles};
use std::collections::BTreeMap;

/// 0xC8A0B7FF
const INVALID_STATE: ResultCode = ResultCode::new(
    ErrorDescription::InvalidResultValue as u32,
    ErrorModule::CSND,
    ErrorSummary::InvalidState,
    ErrorLevel::Status,
);
/// 0xE0A0183B
const ALREADY_INITIALIZED: ResultCode =
    ResultCode::new(59, ErrorModule::OS, ErrorSummary::InvalidState, ErrorLevel::Usage);
/// 0xE0E003F6. The comment of the C++ says 0xE0E3FFF6, but this is what it returns.
const INVALID_ADDRESS: ResultCode = ResultCode::new(
    ErrorDescription::InvalidPointer as u32,
    ErrorModule::Common,
    ErrorSummary::InvalidArgument,
    ErrorLevel::Usage,
);

/// Channels that `AcquireSoundChannels` gives to clients. 0 to 7 are for direct sound.
const CLIENT_CHANNELS: u32 = 0xFFFF_FF00;

/// Bytes of a command in shared memory: offset of the next one, id, a byte that is set when the list is done, parameters.
const COMMAND_SIZE: u32 = 0x20;
const COMMAND_FINISHED: u32 = 4;
const LIST_END: u32 = 0xFFFF;
/// Of what `UpdateState` writes, per acquired channel and per capture unit.
const CHANNEL_STATE_SIZE: u32 = 0xC;
const CAPTURE_STATE_SIZE: u32 = 8;

/// CSND moves a volume in 40 steps, 4 of them (200 us apart) per tick of a timer of 1.666 ms.
const FADE_STEPS: i32 = 40;
const FADE_STEPS_PER_TICK: u64 = 4;
const FADE_TICK_US: i64 = 1666;
const FADE_STEP_US: i64 = 200;
const MAX_VOLUME: i32 = 0x8000;

/// ARM11 cycles per audio frame, as for the DSP.
const AUDIO_FRAME_CYCLES: i64 = SAMPLES_PER_FRAME as i64 * 4096 * 2;

/// What a client gets from `Initialize`.
#[derive(Clone)]
struct Shared {
    mutex: KRef,
    memory: KRef,
}

/// One per session.
#[derive(Clone, Default)]
struct Client {
    shared: Option<Shared>,
    /// Where the client wants master, channel and capture state and direct sound, in its shared memory.
    offsets: [u32; 4],
    channel_mask: u32,
    /// No two clients have the same unit.
    capture_mask: u8,
}
impl Client {
    fn master_state(&self) -> u32 {
        self.offsets[0]
    }
    /// `index` counts the acquired channels only.
    fn channel_state(&self, index: u32) -> u32 {
        self.offsets[1].wrapping_add(index * CHANNEL_STATE_SIZE)
    }
    fn capture_state(&self, unit: usize) -> u32 {
        self.offsets[2].wrapping_add(unit as u32 * CAPTURE_STATE_SIZE)
    }
    /// Writes to the shared memory all of `data`, or nothing if it does not fit.
    fn write(&self, m: &Machine, offset: u32, data: &[u8]) {
        let memory = self.shared.as_ref().map(|shared| shared.memory.id());
        match memory {
            Some(memory) if u64::from(offset) + data.len() as u64 <= size_of_shared(m, memory) => {
                m.kernel.write_shared(memory, offset, data);
            }
            _ => log::error!(target: LOG, "out of bounds write size={:#X} offset={offset:#X}", data.len()),
        }
    }
}
fn size_of_shared(m: &Machine, memory: ObjId) -> u64 {
    m.kernel.get::<SharedMemory>(memory).map_or(0, |memory| memory.size.into())
}

/// Left and right.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
struct Volume {
    requested: [u16; 2],
    target: [u16; 2],
    current: [i32; 2],
    step: [i32; 2],
}

/// Channels, one bit each.
type Channels = u32;
fn each(channels: Channels) -> impl Iterator<Item = usize> {
    (0..Csnd::CHANNELS).filter(move |channel| channels >> channel & 1 != 0)
}

const LOG: &str = "Service.CSND";

pub struct CsndSnd {
    hw: Csnd,
    clients: BTreeMap<ObjId, Client>,
    volumes: [Volume; Csnd::CHANNELS],
    /// Started with command 1.
    started: Channels,
    /// On the way to their target volume.
    fading: Channels,
    /// To be stopped and to be paused once they are silent.
    stop_pending: Channels,
    pause_pending: Channels,
    fade_scheduled: bool,

    is_ticking: bool,
    /// The frame that is being made, and how much of it is.
    frame: StereoFrame,
    frame_samples: usize,
    frame_start: i64,
    /// In cycles.
    frame_length: i64,

    audio_tick_event: EventId,
    fade_event: EventId,
}
impl Module for CsndSnd {
    const NAME: &'static str = "CSND";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "csnd:SND", kind: PortKind::Service, max_sessions: 4, commands: CSND_SND }];
    /// Its timers go on without a client. The C++ leaves it out of a checkpoint without sessions: if a speculative frame
    /// then comes to `Initialize`, `is_ticking` outlives the rollback, the event does not, and there is never any sound.
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        Self {
            hw: Csnd::new(),
            clients: BTreeMap::new(),
            volumes: Zeroable::zeroed(),
            started: 0,
            fading: 0,
            stop_pending: 0,
            pause_pending: 0,
            fade_scheduled: false,
            is_ticking: false,
            frame: [[0; 2]; SAMPLES_PER_FRAME],
            frame_samples: 0,
            frame_start: 0,
            frame_length: AUDIO_FRAME_CYCLES,
            audio_tick_event: m.register_event("CSND::AudioTickCallback", |m, _, late| {
                m.with::<Self, _>(|csnd, m| csnd.audio_tick(m, late));
            }),
            fade_event: m.register_event("CSND::FadeCallback", |m, step, late| {
                m.with::<Self, _>(|csnd, m| csnd.fade(m, step, late));
            }),
        }
    }
    /// The channels play on.
    fn closed(&mut self, _m: &mut Machine, _target: Target, session: ObjId) {
        self.clients.remove(&session);
    }
}

const SECTION: [u8; 4] = *b"CSNs";
const VERSION: u16 = 1;

impl State for CsndSnd {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(SECTION, VERSION, |w| {
            self.hw.save(w);
            w.pod(&(self.clients.len() as u32));
            for (session, client) in &self.clients {
                w.pod(session);
                w.object(client.shared.as_ref().map(|shared| &shared.mutex));
                w.object(client.shared.as_ref().map(|shared| &shared.memory));
                w.pod(&client.offsets);
                w.pod(&client.channel_mask);
                w.pod(&client.capture_mask);
            }
            w.pod(&self.volumes);
            w.pod(&[self.started, self.fading, self.stop_pending, self.pause_pending]);
            w.flag(self.fade_scheduled);
            w.flag(self.is_ticking);
            w.bytes(bytemuck::cast_slice(&self.frame));
            w.pod(&(self.frame_samples as u32));
            w.pod(&[self.frame_start, self.frame_length]);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(SECTION, |r, version| {
            if version != VERSION {
                return Err(StateError::Version { found: version, want: VERSION });
            }
            self.hw.load(r)?;
            self.clients.clear();
            for _ in 0..r.pod::<u32>()? {
                let session = r.pod()?;
                let shared = match (r.object()?, r.object()?) {
                    (Some(mutex), Some(memory)) => Some(Shared { mutex, memory }),
                    _ => None,
                };
                let client = Client { shared, offsets: r.pod()?, channel_mask: r.pod()?, capture_mask: r.pod()? };
                self.clients.insert(session, client);
            }
            self.volumes = r.pod()?;
            [self.started, self.fading, self.stop_pending, self.pause_pending] = r.pod()?;
            self.fade_scheduled = r.flag()?;
            self.is_ticking = r.flag()?;
            let frame = r.bytes(size_of::<StereoFrame>())?;
            bytemuck::cast_slice_mut(&mut self.frame).copy_from_slice(frame);
            let samples = r.pod::<u32>()? as usize;
            let [start, length] = r.pod()?;
            if samples > SAMPLES_PER_FRAME || length < 1 {
                return Err(StateError::Invalid("a CSND frame that does not exist"));
            }
            (self.frame_samples, self.frame_start, self.frame_length) = (samples, start, length);
            Ok(())
        })
    }
}

// Sound and volumes.
impl CsndSnd {
    /// Makes the samples up to now, so that registers are read and written at the right place in the sound.
    fn update_hardware(&mut self, m: &Machine) {
        if !self.is_ticking {
            return;
        }
        let elapsed = m.timing.ticks() - self.frame_start;
        let samples = elapsed * SAMPLES_PER_FRAME as i64 / self.frame_length;
        self.render_to(m, samples.clamp(0, SAMPLES_PER_FRAME as i64) as usize);
    }
    fn render_to(&mut self, m: &Machine, samples: usize) {
        if samples > self.frame_samples {
            self.hw.render(&m.mem, &mut self.frame[self.frame_samples..samples]);
            self.frame_samples = samples;
        }
    }
    fn audio_tick(&mut self, m: &mut Machine, late: i64) {
        self.render_to(m, SAMPLES_PER_FRAME);
        m.dsp.output_csnd_frame(&self.frame);
        self.frame_samples = 0;

        if !self.hw.is_busy() && self.clients.values().all(|client| client.shared.is_none()) {
            self.is_ticking = false;
            return;
        }
        // In step with the frames of the DSP, see `DspPort::tick`.
        let realtime = m.settings.enable_realtime_audio || Experiment::RealtimeAudio.on();
        let scale = if realtime { m.pacing.stable_frame_time_scale.get().max(0.01) } else { 1.0 };
        self.frame_length = ((AUDIO_FRAME_CYCLES as f64 / scale) as i64).max(1);
        self.frame_start = m.timing.ticks() - late;
        m.timing.schedule(self.frame_length - late, self.audio_tick_event, 0, None);
    }
    fn start_ticking(&mut self, m: &mut Machine) {
        if self.is_ticking {
            return;
        }
        self.is_ticking = true;
        self.frame_samples = 0;
        self.frame_length = AUDIO_FRAME_CYCLES;
        self.frame_start = m.timing.ticks();
        m.timing.schedule(self.frame_length, self.audio_tick_event, 0, None);
    }

    fn change_cnt(&mut self, channel: usize, clear: u16, set: u16) {
        self.hw.set_cnt(channel, self.hw.cnt(channel) & !clear | set);
    }
    fn change_capture_cnt(&mut self, unit: usize, clear: u16, set: u16) {
        self.hw.set_capture_cnt(unit, self.hw.capture_cnt(unit) & !clear | set);
    }
    fn is_running(&self, channel: usize) -> bool {
        const RUNNING: u16 = cnt::ENABLE | cnt::RUN;
        self.hw.cnt(channel) & RUNNING == RUNNING
    }
    fn write_current_volume(&mut self, channel: usize) {
        let [left, right] = self.volumes[channel].current.map(|volume| volume as u16);
        self.hw.set_volume(channel, left, right);
    }
    /// `packed` has the left volume in its lower half.
    fn request_volume(&mut self, channel: usize, packed: u32) {
        let volume = halves(packed);
        self.volumes[channel].requested = volume;
        self.set_target_volume(channel, volume);
    }
    /// The caller starts the fade.
    fn set_target_volume(&mut self, channel: usize, target: [u16; 2]) {
        let volume = &mut self.volumes[channel];
        volume.target = target;
        for side in 0..2 {
            let target = i32::from(target[side]);
            volume.step[side] = (target - volume.current[side]) / FADE_STEPS;
            if volume.step[side] == 0 {
                volume.current[side] = target;
            }
        }
        self.fading |= 1 << channel;
    }
    fn start_fade(&mut self, m: &mut Machine) {
        if !self.fade_scheduled {
            self.fade_scheduled = true;
            // The timer of the console's module has no delay at first: its first tick comes at once.
            m.timing.schedule(0, self.fade_event, 0, None);
        }
    }
    fn to_fade(&self) -> Channels {
        (self.fading | self.stop_pending | self.pause_pending) & self.started
    }
    /// `step` counts within a tick of the timer.
    fn fade(&mut self, m: &mut Machine, step: u64, late: i64) {
        let work = self.to_fade();
        if work == 0 {
            self.fade_scheduled = false;
            return;
        }
        self.update_hardware(m);

        let fading = self.fading & self.started;
        for channel in each(fading) {
            let Volume { target, current, step, .. } = &mut self.volumes[channel];
            for side in 0..2 {
                if current[side] != i32::from(target[side]) {
                    current[side] = current[side].saturating_add(step[side]).clamp(0, MAX_VOLUME);
                }
            }
        }
        if step == FADE_STEPS_PER_TICK - 1 {
            each(work).for_each(|channel| self.finish_fade(channel));
        }
        each(fading).for_each(|channel| self.write_current_volume(channel));

        if self.to_fade() == 0 {
            self.fade_scheduled = false;
            return;
        }
        let (wait_us, next) = if step + 1 < FADE_STEPS_PER_TICK {
            (FADE_STEP_US, step + 1)
        } else {
            (FADE_TICK_US - FADE_STEP_US * (FADE_STEPS_PER_TICK as i64 - 1), 0)
        };
        m.timing.schedule(us_to_cycles(wait_us) - late, self.fade_event, next, None);
    }
    /// If both volumes are at their target or past it.
    fn finish_fade(&mut self, channel: usize) {
        let Volume { target, current, step, .. } = &mut self.volumes[channel];
        let mut reached = true;
        for side in 0..2 {
            let target = i32::from(target[side]);
            if if step[side] > 0 { current[side] >= target } else { current[side] <= target } {
                current[side] = target;
            } else {
                reached = false;
            }
        }
        if !reached {
            return;
        }
        let bit = 1 << channel;
        self.fading &= !bit;
        if self.stop_pending & bit != 0 {
            self.stop_channel(channel);
            self.stop_pending &= !bit;
            self.started &= !bit;
        }
        if self.pause_pending & bit != 0 {
            self.change_cnt(channel, cnt::RUN, 0);
            self.pause_pending &= !bit;
            self.started &= !bit;
        }
    }

    /// The console starts a short silent sound without a loop instead. Here it is enough to clear the channel.
    fn stop_channel(&mut self, channel: usize) {
        self.change_cnt(channel, cnt::ENABLE | cnt::RUN | cnt::LINEAR | cnt::HOLD, 0);
    }
    fn set_play_state_raw(&mut self, m: &mut Machine, channel: usize, play: bool) {
        if play {
            self.change_cnt(channel, 0, cnt::ENABLE);
        } else if self.is_running(channel) {
            self.stop_pending |= 1 << channel;
            self.set_target_volume(channel, [0; 2]);
            self.start_fade(m);
        } else {
            self.stop_channel(channel);
            self.volumes[channel].current = [0; 2];
            self.started &= !(1 << channel);
        }
    }
    fn set_play_state(&mut self, m: &mut Machine, channel: usize, play: bool) {
        if play {
            self.started |= 1 << channel;
            let volume = &mut self.volumes[channel];
            volume.current = volume.requested.map(i32::from);
            self.write_current_volume(channel);
            self.change_cnt(channel, 0, cnt::ENABLE | cnt::RUN);
        } else if self.is_running(channel) {
            self.pause_pending |= 1 << channel;
            self.set_target_volume(channel, [0; 2]);
            self.start_fade(m);
        } else {
            self.change_cnt(channel, cnt::RUN, 0);
            self.volumes[channel].current = [0; 2];
            self.started &= !(1 << channel);
        }
    }
}

/// Lower half first.
fn halves(value: u32) -> [u16; 2] {
    [value as u16, (value >> 16) as u16]
}
/// A period of the timer as the register has it.
fn timer(period: u32) -> u16 {
    (period as u16).wrapping_neg()
}
/// An ADPCM state as the register has it.
fn adpcm(predictor: u32, index: u32) -> u32 {
    predictor & 0xFFFF | (index & 0xFF) << 16
}

// Commands in shared memory.
impl CsndSnd {
    fn update_state(&self, m: &Machine, client: &Client) {
        let mask = self.hw.channel_mask();
        let masks = [mask & client.channel_mask, mask & u32::from(client.capture_mask)];
        client.write(m, client.master_state(), bytemuck::cast_slice(&masks));

        for (index, channel) in each(client.channel_mask).enumerate() {
            let adpcm = self.hw.adpcm(channel, false);
            let at = client.channel_state(index as u32);
            // What lies between these stays as it is.
            client.write(m, at, &[self.is_running(channel).into()]);
            client.write(m, at.wrapping_add(4), &(adpcm as u16).to_le_bytes());
            client.write(m, at.wrapping_add(6), &[(adpcm >> 16) as u8 & 0x7F]);
            client.write(m, at.wrapping_add(8), &[0; 4]);
        }
        for unit in each(client.capture_mask.into()) {
            clear_capture_unit(m, client, unit);
        }
    }

    fn execute_command(&mut self, m: &mut Machine, client: &Client, id: u16, params: &[u32; 6]) {
        /// `bits` if the value is not 0.
        fn when(value: u32, bits: u16) -> u16 {
            if value != 0 { bits } else { 0 }
        }
        // Number of a capture unit in the commands from 0x100.
        let channel = (params[0] & 0x1F) as usize;
        let value = params[1];
        match id {
            // Only for channels that the client has acquired.
            0..0x100 if client.channel_mask >> channel & 1 == 0 => return,
            0x100..0x200 if channel >= Csnd::CAPTURE_UNITS => return,
            0x100..0x200 => log::warn!(target: LOG, "capture is not emulated (command {id:#05X})"),
            _ => {}
        }
        let clear_channel_state = |m: &Machine| {
            let index = (client.channel_mask & ((1 << channel) - 1)).count_ones();
            client.write(m, client.channel_state(index).wrapping_add(8), &[0; 4]);
        };
        let clear_capture_state = |m: &Machine| client.write(m, client.capture_state(channel).wrapping_add(4), &[0; 4]);
        let is_busy = self.hw.cnt(channel) & cnt::ENABLE != 0;

        match id {
            0x000 => self.set_play_state_raw(m, channel, value != 0),
            0x001 => self.set_play_state(m, channel, value != 0),
            // Format, loop mode and linear interpolation do not change while the channel is busy.
            0x002 | 0x004 | 0x006 if is_busy => {}
            // The values of these two are not masked to their field, as on the console.
            0x002 => self.change_cnt(channel, cnt::FORMAT_MASK, ((value & 0xFF) << cnt::FORMAT_SHIFT) as u16),
            0x004 => self.change_cnt(channel, cnt::LOOP_MASK, ((value & 0xFF) << cnt::LOOP_SHIFT) as u16),
            0x006 => self.change_cnt(channel, cnt::LINEAR, when(value, cnt::LINEAR)),
            // Block to loop to
            0x003 => {
                self.hw.set_loop(channel, PAddr(value));
                self.hw.set_size(channel, params[2]);
            }
            0x005 => self.change_cnt(channel, cnt::HOLD, when(value, cnt::HOLD)),
            0x008 => self.hw.set_timer(channel, timer(value)),
            // Volumes of the channel and of the capture of it
            0x009 => {
                self.request_volume(channel, value);
                self.start_fade(m);
                let [left, right] = halves(params[2]);
                self.hw.set_capture_volume(channel, left, right);
            }
            // Block to start with
            0x00A => {
                self.hw.set_start(channel, PAddr(value));
                self.hw.set_size(channel, params[2]);
                clear_channel_state(m);
            }
            0x00B => {
                self.hw.set_adpcm(channel, false, adpcm(value, params[2]));
                self.hw.set_adpcm(channel, true, 0);
            }
            0x00C => self.hw.set_adpcm(channel, true, adpcm(value, params[2]) | LOOP_ADPCM_RELOAD),
            0x00D => {
                let state = self.hw.adpcm(channel, true) & !LOOP_ADPCM_RELOAD;
                self.hw.set_adpcm(channel, true, state | if value != 0 { LOOP_ADPCM_RELOAD } else { 0 });
            }
            // The whole channel. Interpolation, loop mode and format are in the first parameter where the register has
            // them, play is in bit 14 and the period in the upper half.
            0x00E => {
                let [flags, period] = halves(params[0]);
                self.hw.set_cnt(channel, 0);
                self.hw.set_timer(channel, timer(period.into()));
                self.hw.set_volume(channel, 0, 0);
                let [left, right] = halves(params[2]);
                self.hw.set_capture_volume(channel, left, right);
                self.hw.set_loop(channel, PAddr(params[4]));
                self.hw.set_size(channel, params[5]);
                self.hw.set_start(channel, PAddr(params[3]));
                if Format::of_cnt(flags) != Format::ImaAdpcm {
                    self.hw.set_adpcm(channel, false, 0);
                    self.hw.set_adpcm(channel, true, 0);
                }
                self.hw.set_cnt(channel, flags & (cnt::FORMAT_MASK | cnt::LOOP_MASK | cnt::LINEAR));
                self.request_volume(channel, value);
                self.set_play_state(m, channel, flags & 1 << 14 != 0);
                clear_channel_state(m);
            }
            // TODO of the C++: PSG and noise channels (duty, PSG channel, noise channel).
            0x007 | 0x00F | 0x010 => {
                log::warn!(target: LOG, "(STUBBED) PSG/noise command {id:#05X}, channel {channel}");
            }

            0x100 => self.change_capture_cnt(channel, capture_cnt::ENABLE, when(value, capture_cnt::ENABLE)),
            // Not masked either: one shot and format.
            0x101 => self.change_capture_cnt(channel, capture_cnt::ONE_SHOT, (value & 0xFF) as u16),
            0x102 => self.change_capture_cnt(channel, capture_cnt::PCM8, ((value & 0xFF) << 1) as u16),
            0x103 => self.change_capture_cnt(channel, capture_cnt::UNKNOWN2, when(value, capture_cnt::UNKNOWN2)),
            0x104 => self.hw.set_capture_timer(channel, timer(value)),
            0x105 => {
                self.hw.set_capture_address(channel, PAddr(value), params[2]);
                clear_capture_state(m);
            }
            // The whole unit
            0x106 => {
                use capture_cnt::{ENABLE, ONE_SHOT, PCM8, UNKNOWN2};
                self.hw.set_capture_cnt(channel, 0);
                self.hw.set_capture_timer(channel, timer(value >> 16));
                self.hw.set_capture_address(channel, PAddr(params[2]), params[3]);
                self.hw.set_capture_cnt(channel, value as u16 & (ENABLE | ONE_SHOT | PCM8 | UNKNOWN2));
                clear_capture_state(m);
            }

            0x200 => {
                self.hw.set_channel_mask(client.channel_mask);
                self.hw.set_capture_mask(client.capture_mask);
            }
            0x300 => self.update_state(m, client),
            _ => log::debug!(target: LOG, "unknown command {id:#X}"),
        }
    }
}

/// Capture is not emulated, so a unit never runs.
fn clear_capture_unit(m: &Machine, client: &Client, unit: usize) {
    let at = client.capture_state(unit);
    client.write(m, at, &[0]);
    client.write(m, at.wrapping_add(4), &[0; 4]);
}

static CSND_SND: &[Command<CsndSnd>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(CsndSnd::initialize) },
    Command { id: 0x0002, name: "Shutdown", run: Some(CsndSnd::shutdown) },
    Command { id: 0x0003, name: "ExecuteCommands", run: Some(CsndSnd::execute_commands) },
    Command { id: 0x0004, name: "PlaySoundDirectly", run: None },
    Command { id: 0x0005, name: "AcquireSoundChannels", run: Some(CsndSnd::acquire_sound_channels) },
    Command { id: 0x0006, name: "ReleaseSoundChannels", run: Some(CsndSnd::release_sound_channels) },
    Command { id: 0x0007, name: "AcquireCapUnit", run: Some(CsndSnd::acquire_cap_unit) },
    Command { id: 0x0008, name: "ReleaseCapUnit", run: Some(CsndSnd::release_cap_unit) },
    Command { id: 0x0009, name: "FlushDataCache", run: Some(CsndSnd::cache_operation) },
    Command { id: 0x000A, name: "StoreDataCache", run: Some(CsndSnd::cache_operation) },
    Command { id: 0x000B, name: "InvalidateDataCache", run: Some(CsndSnd::cache_operation) },
    Command { id: 0x000C, name: "Reset", run: Some(CsndSnd::reset) },
];

// Handlers of the table above.
impl CsndSnd {
    fn client(&mut self, r: &Request) -> &mut Client {
        self.clients.entry(r.session).or_default()
    }

    /// Size of the shared memory and the offsets in it. Replies with the mutex and the shared memory.
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, offsets) = (args.raw::<u32>()?, args.raw()?);
        log::debug!(target: LOG, "Initialize size={size:#010X} offsets={offsets:#010X?}");
        if self.client(r).shared.is_some() {
            // The console panics. An error is gentler.
            log::error!(target: LOG, "session already initialized");
            return Err(ALREADY_INITIALIZED);
        }
        let size = size.max(1).checked_next_multiple_of(PAGE_SIZE).ok_or(OUT_OF_MEMORY)?;
        let rw = perm::READ | perm::WRITE;
        // New shared memory is zeroed.
        let memory =
            m.kernel.create_shared_memory(None, size, rw, rw, VAddr(0), RegionId::Base, "CSND:SharedMemory")?;
        let mutex = m.kernel.create_mutex(None, "CSND:mutex");
        r.reply(ResultCode::SUCCESS, 1, 3).copy_objects(&[Some(mutex.clone()), Some(memory.clone())]);

        let client = self.client(r);
        client.shared = Some(Shared { mutex, memory });
        client.offsets = offsets;
        self.start_ticking(m);
        Ok(())
    }
    /// Channels play on and stay acquired, as on the console.
    fn shutdown(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::debug!(target: LOG, "Shutdown");
        self.client(r).shared = None;
        r.reply_ok();
        Ok(())
    }
    /// Offset of the first command. The console leaves the work to a thread.
    fn execute_commands(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let first = r.args().raw::<u32>()?;
        let client = self.client(r).clone();
        let Some(memory) = client.shared.as_ref().map(|shared| shared.memory.id()) else {
            log::error!(target: LOG, "ExecuteCommands before Initialize");
            return Err(INVALID_STATE);
        };
        self.update_hardware(m);

        let size = size_of_shared(m, memory);
        let fits = |offset: u32| u64::from(offset) + u64::from(COMMAND_SIZE) <= size;
        let mut offset = first;
        // A list that goes in circles ends after as many commands as there is room for.
        let mut left = size / u64::from(COMMAND_SIZE);
        while offset != LIST_END {
            if !fits(offset) || left == 0 {
                log::error!(target: LOG, "bad command list (offset {offset:#X})");
                break;
            }
            left -= 1;
            let mut command = [0u32; COMMAND_SIZE as usize / 4];
            m.kernel.read_shared(memory, offset, bytemuck::cast_slice_mut(&mut command));
            let [head, _finished, params @ ..] = command;
            let [next, id] = halves(head);
            self.execute_command(m, &client, id, &params);
            offset = next.into();
        }
        if fits(first) {
            m.kernel.write_shared(memory, first + COMMAND_FINISHED, &[1]);
        }
        r.reply_ok();
        Ok(())
    }
    /// Channels are not divided between clients: all get the same ones. Replies with their mask.
    fn acquire_sound_channels(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.client(r).channel_mask = CLIENT_CHANNELS;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(CLIENT_CHANNELS);
        Ok(())
    }
    fn release_sound_channels(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.client(r).channel_mask = 0;
        r.reply_ok();
        Ok(())
    }
    /// Replies with the number of the unit.
    fn acquire_cap_unit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let used = self.clients.values().fold(0, |used, client| used | client.capture_mask);
        let unit = used.trailing_ones() as usize;
        if unit >= Csnd::CAPTURE_UNITS {
            log::warn!(target: LOG, "No more capture units available");
            r.reply(INVALID_STATE, 2, 0).raw(u32::MAX);
            return Ok(());
        }
        let client = self.client(r);
        client.capture_mask |= 1 << unit;
        clear_capture_unit(m, client, unit);
        r.reply(ResultCode::SUCCESS, 2, 0).raw(unit as u32);
        Ok(())
    }
    fn release_cap_unit(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let unit = r.args().raw::<u32>()?;
        let client = self.client(r);
        if unit >= Csnd::CAPTURE_UNITS as u32 || client.capture_mask >> unit & 1 == 0 {
            log::error!(target: LOG, "capture unit {unit} not acquired");
            return Err(INVALID_STATE);
        }
        client.capture_mask &= !(1 << unit);
        r.reply_ok();
        Ok(())
    }
    /// Address, size and process. The cache of the processor is not emulated, only the check of the range is.
    fn cache_operation(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (address, size) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let _process = args.object()?;
        log::trace!(target: LOG, "cache operation address={address:#010X}, size={size:#010X}");
        let end = address.wrapping_add(size);
        let areas = [0x1400_0000..=0x1C00_0000, 0x3000_0000..=0x4000_0000];
        if !areas.iter().any(|area| area.contains(&address) && area.contains(&end)) {
            return Err(INVALID_ADDRESS);
        }
        r.reply_ok();
        Ok(())
    }
    /// Stops all channels at once, without fading.
    fn reset(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::debug!(target: LOG, "Reset");
        self.update_hardware(m);
        for channel in 0..Csnd::CHANNELS {
            self.stop_channel(channel);
            self.volumes[channel].current = [0; 2];
            self.write_current_volume(channel);
        }
        (self.started, self.fading, self.stop_pending, self.pause_pending) = (0, 0, 0, 0);
        r.reply_ok();
        Ok(())
    }
}
