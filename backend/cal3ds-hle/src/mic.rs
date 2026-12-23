// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/mic. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-ir-mic`: ir:u, ir:USER (Circle Pad Pro), ir:rst (C-stick, ZL/ZR) and mic:u.
//!
//! `mic:u`: the microphone. While a game samples, an event writes what the host has heard into memory that the game
//! shares.
//!
//! What a game asked for is in [`Mic`] and in states. The device of the host follows it in [`Mic::fit_device`], also after
//! a state was loaded. It costs about 200 ms to open one, so Run-Ahead keeps the one that is open.

#[cfg(test)]
mod tests;

use cal3ds_api::{KRef, KResult, ObjId, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_audio::output::{MicFormat, Microphone};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::SharedMemory;
use cal3ds_kernel::timing::{CLOCK_HZ, EventId};

// Encodings: unsigned with 8 and 16 bits, then signed.
const PCM8: u8 = 0;
const PCM8_SIGNED: u8 = 2;
const PCM16_SIGNED: u8 = 3;

/// The last word of the shared memory says how far the samples are.
const POSITION_SIZE: u32 = 4;

pub struct Mic {
    /// The C++ does not know when the console signals it, and never does.
    buffer_full: KRef,
    update: EventId,
    /// Kept from `MapSharedMem` to `UnmapSharedMem`.
    memory: Option<KRef>,
    /// Where samples go. That is `memory`, but also after `UnmapSharedMem`, as long as somebody else keeps it.
    target: Option<ObjId>,
    /// Of the shared memory, as the game says.
    memory_size: u32,

    /// Of the last `StartSampling`.
    encoding: u8,
    /// 32728.498 Hz divided by one more than this.
    rate: u8,
    start: u32,
    size: u32,
    looped: bool,
    /// From `start`, of the next sample.
    position: u32,
    sampling: bool,

    gain: u8,
    power: bool,
    clamp: bool,
    allow_shell_closed: bool,

    // Not part of a state from here on.
    /// With the format it was started with.
    device: Option<(Microphone, MicFormat)>,
    /// The settings name another one.
    reload: bool,
}
impl Module for Mic {
    const NAME: &'static str = "MIC";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "mic:u", kind: PortKind::Service, max_sessions: 1, commands: MIC_U }];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        let buffer_full = m.kernel.create_event(Reset::OneShot, "MIC_U::buffer_full_event");
        let update = m.register_event("MIC_U::UpdateBuffer", |m, _, late| {
            m.with::<Self, _>(|mic, m| mic.update(m, late));
        });
        Self {
            buffer_full,
            update,
            memory: None,
            target: None,
            memory_size: 0,
            encoding: PCM8,
            rate: 1,
            start: 0,
            size: 0,
            looped: false,
            position: 0,
            sampling: false,
            gain: 0,
            power: false,
            clamp: false,
            allow_shell_closed: false,
            device: None,
            reload: false,
        }
    }
    fn loaded(&mut self, m: &mut Machine) {
        self.fit_device(m);
    }
}
impl State for Mic {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"MIC ", 1, |w| {
            w.object(Some(&self.buffer_full));
            w.object(self.memory.as_ref());
            w.flag(self.target.is_some());
            w.pod(&self.target.unwrap_or_default());
            w.pod(&[self.memory_size, self.start, self.size, self.position]);
            w.pod(&[self.encoding, self.rate, self.gain]);
            for flag in [self.looped, self.sampling, self.power, self.clamp, self.allow_shell_closed] {
                w.flag(flag);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"MIC ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.buffer_full = r.object()?.ok_or(StateError::Invalid("MIC without its event"))?;
            self.memory = r.object()?;
            // Not a reference: the object may be gone, and then nothing is written.
            let (has_target, target) = (r.flag()?, r.pod()?);
            self.target = has_target.then_some(target);
            [self.memory_size, self.start, self.size, self.position] = r.pod()?;
            [self.encoding, self.rate, self.gain] = r.pod()?;
            for flag in
                [&mut self.looped, &mut self.sampling, &mut self.power, &mut self.clamp, &mut self.allow_shell_closed]
            {
                *flag = r.flag()?;
            }
            Ok(())
        })
    }
}
impl Mic {
    /// The settings name another input. It is changed at the next update.
    pub fn reload(&mut self, _m: &mut Machine) {
        self.reload = true;
    }

    fn format(&self) -> MicFormat {
        MicFormat {
            signed: matches!(self.encoding, PCM8_SIGNED | PCM16_SIGNED),
            bits: if matches!(self.encoding, PCM8 | PCM8_SIGNED) { 8 } else { 16 },
            rate: 32728 / (u32::from(self.rate) + 1),
        }
    }
    /// The console writes every 15 samples, whatever the rate. That was tested on one.
    fn period(&self) -> i64 {
        (15 * CLOCK_HZ / u64::from(self.format().rate)) as i64
    }
    /// The device of the host does what the game asked for, and goes on if it does already.
    fn fit_device(&mut self, m: &Machine) {
        let format = self.format();
        if !self.sampling {
            if let Some((device, _)) = &mut self.device {
                device.stop();
            }
            return;
        }
        let (device, old) = self.device.get_or_insert_with(|| {
            self.reload = false;
            (Microphone::open(m.host.clone(), &m.settings), format)
        });
        if device.is_sampling() && (old.signed, old.bits) == (format.signed, format.bits) {
            if old.rate != format.rate {
                device.set_rate(format.rate);
            }
        } else {
            device.stop();
            device.start(format);
        }
        *old = format;
    }

    /// While the emulation stands still nobody listens.
    pub fn pause(&mut self, m: &Machine, on: bool) {
        match (on, &mut self.device) {
            (true, Some((device, _))) => device.stop(),
            (false, Some(_)) => self.fit_device(m),
            (_, None) => {}
        }
    }

    fn update(&mut self, m: &mut Machine, late: i64) {
        if !self.sampling {
            return;
        }
        if std::mem::take(&mut self.reload) {
            self.device = None;
            self.fit_device(m);
        }
        let samples = self.device.as_mut().map(|(device, _)| device.read()).unwrap_or_default();
        if !samples.is_empty() {
            self.write(m, &samples);
        }
        m.timing.schedule(self.period() - late, self.update, 0, None);
    }
    fn write(&mut self, m: &Machine, mut samples: &[u8]) {
        let Some(target) = self.target else { return };
        let Some(position_at) = self.memory_size.checked_sub(POSITION_SIZE) else { return };
        // The position is behind the samples, whatever size the game gives.
        let size = self.size.min(position_at.saturating_sub(self.start));
        // TODO of the C++: an odd size could cut a sample of 16 bits in two.
        while !samples.is_empty() && size != 0 {
            let room = size.saturating_sub(self.position) as usize;
            let (now, later) = samples.split_at(samples.len().min(room));
            m.kernel.write_shared(target, self.start.wrapping_add(self.position), now);
            self.position += now.len() as u32;
            if !self.looped {
                break;
            }
            if self.position >= size {
                self.position = 0;
            }
            samples = later;
        }
        m.kernel.write_shared(target, position_at, &self.position.to_le_bytes());
    }
}

static MIC_U: &[Command<Mic>] = &[
    Command { id: 0x0001, name: "MapSharedMem", run: Some(Mic::map_shared_mem) },
    Command { id: 0x0002, name: "UnmapSharedMem", run: Some(Mic::unmap_shared_mem) },
    Command { id: 0x0003, name: "StartSampling", run: Some(Mic::start_sampling) },
    Command { id: 0x0004, name: "AdjustSampling", run: Some(Mic::adjust_sampling) },
    Command { id: 0x0005, name: "StopSampling", run: Some(Mic::stop_sampling) },
    Command { id: 0x0006, name: "IsSampling", run: Some(Mic::is_sampling) },
    Command { id: 0x0007, name: "GetBufferFullEvent", run: Some(Mic::get_buffer_full_event) },
    Command { id: 0x0008, name: "SetGain", run: Some(Mic::set_gain) },
    Command { id: 0x0009, name: "GetGain", run: Some(Mic::get_gain) },
    Command { id: 0x000A, name: "SetPower", run: Some(Mic::set_power) },
    Command { id: 0x000B, name: "GetPower", run: Some(Mic::get_power) },
    Command { id: 0x000C, name: "SetIirFilterMic", run: Some(Mic::set_iir_filter_mic) },
    Command { id: 0x000D, name: "SetClamp", run: Some(Mic::set_clamp) },
    Command { id: 0x000E, name: "GetClamp", run: Some(Mic::get_clamp) },
    Command { id: 0x000F, name: "SetAllowShellClosed", run: Some(Mic::set_allow_shell_closed) },
    Command { id: 0x0010, name: "SetClientVersion", run: Some(Mic::set_client_version) },
];

// Handlers of the table above.
impl Mic {
    fn map_shared_mem(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size = args.raw()?;
        self.memory = args.object()?.filter(|memory| m.kernel.get::<SharedMemory>(memory.id()).is_some());
        if let Some(memory) = &self.memory {
            self.target = Some(memory.id());
            self.memory_size = size;
        }
        r.reply_ok();
        Ok(())
    }
    fn unmap_shared_mem(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.memory = None;
        r.reply_ok();
        Ok(())
    }
    fn start_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        self.encoding = args.raw()?;
        self.rate = args.raw()?;
        self.start = args.raw()?;
        self.size = args.raw()?;
        self.looped = args.flag()?;
        self.position = 0;
        if self.sampling {
            log::error!(target: "Service.MIC", "Application started sampling again before stopping sampling");
            self.sampling = false;
            self.fit_device(m);
        }
        self.sampling = true;
        self.fit_device(m);
        m.timing.schedule(self.period(), self.update, 0, None);
        r.reply_ok();
        Ok(())
    }
    fn adjust_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.rate = r.args().raw()?;
        self.fit_device(m);
        r.reply_ok();
        Ok(())
    }
    fn stop_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        m.timing.unschedule_all(self.update);
        self.sampling = false;
        self.fit_device(m);
        r.reply_ok();
        Ok(())
    }
    fn is_sampling(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.sampling);
        Ok(())
    }
    fn get_buffer_full_event(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.MIC", "(STUBBED) GetBufferFullEvent");
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.buffer_full);
        Ok(())
    }
    fn set_gain(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.gain = r.args().raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_gain(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.gain);
        Ok(())
    }
    fn set_power(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.power = r.args().flag()?;
        r.reply_ok();
        Ok(())
    }
    fn get_power(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.power);
        Ok(())
    }
    fn set_iir_filter_mic(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size: u32 = args.raw()?;
        let filter = args.mapped()?;
        log::warn!(target: "Service.MIC", "(STUBBED) SetIirFilterMic: size={size:#X}");
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&filter);
        Ok(())
    }
    fn set_clamp(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.clamp = r.args().flag()?;
        log::warn!(target: "Service.MIC", "(STUBBED) SetClamp: {}", self.clamp);
        r.reply_ok();
        Ok(())
    }
    fn get_clamp(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.MIC", "(STUBBED) GetClamp");
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.clamp);
        Ok(())
    }
    fn set_allow_shell_closed(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.allow_shell_closed = r.args().flag()?;
        log::warn!(target: "Service.MIC", "(STUBBED) SetAllowShellClosed: {}", self.allow_shell_closed);
        r.reply_ok();
        Ok(())
    }
    fn set_client_version(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let version: u32 = r.args().raw()?;
        log::warn!(target: "Service.MIC", "(STUBBED) SetClientVersion: {version:#010X}");
        r.reply_ok();
        Ok(())
    }
}
