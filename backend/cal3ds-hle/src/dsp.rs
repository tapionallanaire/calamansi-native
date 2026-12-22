// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/dsp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-dsp-err-frd`: Small services: dsp::DSP, err:f, frd:u and frd:a.
//!
//! `dsp::DSP`: loads the DSP program and passes its pipes on. `Dsp::create` sets `Hooks::dsp_event`.
//!
//! The DSP itself is `Machine::dsp`, emulated or run from its firmware.

use cal3ds_api::dsp::{DspEvent, DspInterrupt, DspPipe, DspPort};
use cal3ds_api::regions::DSP_RAM_VADDR;
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateReader,
    StateWriter,
};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::{INVALID_BUFFER_DESCRIPTOR, INVALID_ENUM_VALUE};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::{Event, Reset};

/// The service of the console has only 6 places for interrupt events.
const MAX_INTERRUPT_EVENTS: usize = 6;
/// Pipes that a program can name. Only the first four do something.
const PIPES: usize = 8;
/// Data memory of the DSP, as the program sees it.
const DSP_DATA_VADDR: u32 = DSP_RAM_VADDR + 0x40000;

/// 0xC860A7FF
const TOO_MANY_EVENTS: ResultCode = ResultCode::new(
    ErrorDescription::InvalidResultValue as u32,
    ErrorModule::DSP,
    ErrorSummary::OutOfResource,
    ErrorLevel::Status,
);
/// Our own: the console hangs, and the C++ ends the program.
const PIPE_TOO_EMPTY: ResultCode =
    ResultCode::new(ErrorDescription::NoData as u32, ErrorModule::DSP, ErrorSummary::InvalidState, ErrorLevel::Status);

pub struct Dsp {
    /// The program signals it to set the semaphore of the DSP to `preset_semaphore`.
    semaphore_event: KRef,
    preset_semaphore: u16,
    /// What the program wants signalled at each interrupt. What zero and one are for is not known.
    interrupt_zero: Option<KRef>,
    interrupt_one: Option<KRef>,
    pipes: [Option<KRef>; PIPES],
}
impl Module for Dsp {
    const NAME: &'static str = "DSP";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "dsp::DSP", kind: PortKind::Service, max_sessions: 10, commands: DSP_DSP }];
    /// It keeps no device, but a rollback makes the semaphore event anew, and `loaded` has to connect it again.
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        m.hooks.dsp_event = Some(|m, event| {
            m.with::<Self, _>(|dsp, m| dsp.signal_interrupt(m, event));
        });
        let semaphore_event = m.kernel.create_event(Reset::OneShot, "DSP_DSP::semaphore_event");
        let mut dsp = Self {
            semaphore_event,
            preset_semaphore: 0,
            interrupt_zero: None,
            interrupt_one: None,
            pipes: Default::default(),
        };
        dsp.loaded(m);
        dsp
    }
    fn loaded(&mut self, m: &mut Machine) {
        if let Some(event) = m.kernel.get_mut::<Event>(self.semaphore_event.id()) {
            event.notifier = Some(|m| {
                m.with::<Self, _>(|dsp, m| {
                    let preset = dsp.preset_semaphore;
                    dsp.call(m, |port| port.set_semaphore(preset));
                });
            });
        }
    }
}
const SECTION: [u8; 4] = *b"DSP ";
const VERSION: u16 = 1;
impl State for Dsp {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(SECTION, VERSION, |w| {
            w.object(Some(&self.semaphore_event));
            w.pod(&self.preset_semaphore);
            self.events().for_each(|event| w.object(event.as_ref()));
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(SECTION, |r, version| {
            if version != VERSION {
                return Err(StateError::Version { found: version, want: VERSION });
            }
            let mut dsp = Self {
                semaphore_event: r.object()?.ok_or(StateError::Invalid("the DSP has no semaphore event"))?,
                preset_semaphore: r.pod()?,
                interrupt_zero: r.object()?,
                interrupt_one: r.object()?,
                pipes: Default::default(),
            };
            for event in &mut dsp.pipes {
                *event = r.object()?;
            }
            Ok(dsp)
        })?;
        Ok(())
    }
}

/// `None` for a number that names nothing: such a pipe is always empty, and takes nothing.
fn pipe_of(channel: u32) -> Option<DspPipe> {
    let pipe = match channel {
        0 => DspPipe::Debug,
        1 => DspPipe::Dma,
        2 => DspPipe::Audio,
        3 => DspPipe::Binary,
        _ => {
            log::error!(target: "Service.DSP", "Unknown pipe {channel}");
            return None;
        }
    };
    Some(pipe)
}

impl Dsp {
    /// In the order of a state.
    fn events(&self) -> impl Iterator<Item = &Option<KRef>> {
        [&self.interrupt_zero, &self.interrupt_one].into_iter().chain(&self.pipes)
    }
    /// The interrupts that a call to the DSP raises are signalled before the reply is written.
    /// `Machine::pump_ports` cannot do that here: its hook does not reach a module that runs.
    fn call<R>(&mut self, m: &mut Machine, call: impl FnOnce(&mut dyn DspPort) -> R) -> R {
        let result = call(&mut *m.dsp);
        let mut events = Vec::new();
        m.dsp.take_events(&mut events);
        events.into_iter().for_each(|event| self.signal_interrupt(m, event));
        result
    }
    /// The interrupt of the audio pipe comes with every frame of the DSP. A program has a thread that waits for it, writes
    /// the region of the next frame at once, and adds two to the frame counter there.
    fn signal_interrupt(&mut self, m: &mut Machine, event: DspEvent) {
        log::trace!(target: "Service.DSP", "Interrupt {event:?}");
        let event = match event.kind {
            DspInterrupt::Zero => &self.interrupt_zero,
            DspInterrupt::One => &self.interrupt_one,
            DspInterrupt::Pipe => &self.pipes[event.pipe as usize],
        };
        if let Some(event) = event {
            m.signal(event.id());
        }
    }
    /// What is in the pipe, up to 65,535 bytes.
    fn readable(&mut self, m: &mut Machine, pipe: Option<DspPipe>) -> u16 {
        pipe.map_or(0, |pipe| self.call(m, |dsp| dsp.pipe_readable(pipe)) as u16)
    }
    /// `size` bytes, or `None` if there are fewer.
    fn take(&mut self, m: &mut Machine, channel: u32, size: u16) -> Option<Vec<u8>> {
        let pipe = pipe_of(channel);
        let readable = self.readable(m, pipe);
        log::debug!(target: "Service.DSP", "Read {size:#06X} of {readable:#06X} bytes from pipe {channel}");
        if readable < size {
            return None;
        }
        Some(pipe.map_or_else(Vec::new, |pipe| self.call(m, |dsp| dsp.pipe_read(pipe, size.into()))))
    }
}

static DSP_DSP: &[Command<Dsp>] = &[
    Command { id: 0x0001, name: "RecvData", run: Some(Dsp::recv_data) },
    Command { id: 0x0002, name: "RecvDataIsReady", run: Some(Dsp::recv_data_is_ready) },
    Command { id: 0x0003, name: "SendData", run: None },
    Command { id: 0x0004, name: "SendDataIsEmpty", run: None },
    Command { id: 0x0005, name: "SendFifoEx", run: None },
    Command { id: 0x0006, name: "RecvFifoEx", run: None },
    Command { id: 0x0007, name: "SetSemaphore", run: Some(Dsp::set_semaphore) },
    Command { id: 0x0008, name: "GetSemaphore", run: None },
    Command { id: 0x0009, name: "ClearSemaphore", run: None },
    Command { id: 0x000A, name: "MaskSemaphore", run: None },
    Command { id: 0x000B, name: "CheckSemaphoreRequest", run: None },
    Command {
        id: 0x000C,
        name: "ConvertProcessAddressFromDspDram",
        run: Some(Dsp::convert_process_address_from_dsp_dram),
    },
    Command { id: 0x000D, name: "WriteProcessPipe", run: Some(Dsp::write_process_pipe) },
    Command { id: 0x000E, name: "ReadPipe", run: Some(Dsp::read_pipe) },
    Command { id: 0x000F, name: "GetPipeReadableSize", run: Some(Dsp::get_pipe_readable_size) },
    Command { id: 0x0010, name: "ReadPipeIfPossible", run: Some(Dsp::read_pipe_if_possible) },
    Command { id: 0x0011, name: "LoadComponent", run: Some(Dsp::load_component) },
    Command { id: 0x0012, name: "UnloadComponent", run: Some(Dsp::unload_component) },
    Command { id: 0x0013, name: "FlushDataCache", run: Some(Dsp::flush_data_cache) },
    Command { id: 0x0014, name: "InvalidateDCache", run: Some(Dsp::invalidate_data_cache) },
    Command { id: 0x0015, name: "RegisterInterruptEvents", run: Some(Dsp::register_interrupt_events) },
    Command { id: 0x0016, name: "GetSemaphoreEventHandle", run: Some(Dsp::get_semaphore_event_handle) },
    Command { id: 0x0017, name: "SetSemaphoreMask", run: Some(Dsp::set_semaphore_mask) },
    Command { id: 0x0018, name: "GetPhysicalAddress", run: None },
    Command { id: 0x0019, name: "GetVirtualAddress", run: None },
    Command { id: 0x001A, name: "SetIirFilterI2S1_cmd1", run: None },
    Command { id: 0x001B, name: "SetIirFilterI2S1_cmd2", run: None },
    Command { id: 0x001C, name: "SetIirFilterEQ", run: None },
    Command { id: 0x001D, name: "ReadMultiEx_SPI2", run: None },
    Command { id: 0x001E, name: "WriteMultiEx_SPI2", run: None },
    Command { id: 0x001F, name: "GetHeadphoneStatus", run: Some(Dsp::get_headphone_status) },
    Command { id: 0x0020, name: "ForceHeadphoneOut", run: Some(Dsp::force_headphone_out) },
    Command { id: 0x0021, name: "GetIsDspOccupied", run: None },
];

// Handlers of the table above.
impl Dsp {
    fn recv_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let register = r.args().raw()?;
        let value = self.call(m, |dsp| dsp.recv(register));
        log::debug!(target: "Service.DSP", "RecvData of register {register}: {value:#06X}");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(value);
        Ok(())
    }
    fn recv_data_is_ready(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let register = r.args().raw()?;
        let ready = self.call(m, |dsp| dsp.recv_ready(register));
        log::debug!(target: "Service.DSP", "RecvDataIsReady of register {register}: {ready}");
        r.reply(ResultCode::SUCCESS, 2, 0).flag(ready);
        Ok(())
    }
    fn set_semaphore(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let value = r.args().raw()?;
        log::info!(target: "Service.DSP", "SetSemaphore {value:#06X}");
        self.call(m, |dsp| dsp.set_semaphore(value));
        r.reply_ok();
        Ok(())
    }
    /// The DSP counts words of 16 bits.
    ///
    /// TODO of the C++: an offset per region is missing, which seems to be 0 always.
    fn convert_process_address_from_dsp_dram(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let address: u32 = r.args().raw()?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw((address << 1).wrapping_add(DSP_DATA_VADDR));
        Ok(())
    }
    /// Pipe, size, and the data in a static buffer, whose own size counts.
    fn write_process_pipe(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [channel, size] = args.raw::<[u32; 2]>()?;
        let mut data = args.static_buffer()?;
        log::debug!(target: "Service.DSP", "Write {size:#X} bytes to pipe {channel}, {:#X} in the buffer", data.len());
        let pipe = pipe_of(channel);
        // The service of the console does this. The likely reason is that games have garbage in these bytes, which they
        // take off the stack.
        let fixed: (usize, &[u8]) = match pipe {
            Some(DspPipe::Audio) => (2, &[0, 0]),
            Some(DspPipe::Binary) => (4, &[1, 0, 0, 0]),
            _ => (0, &[]),
        };
        let Some(bytes) = data.get_mut(fixed.0..fixed.0 + fixed.1.len()) else {
            log::error!(target: "Service.DSP", "{:#X} bytes are too few for {pipe:?}", data.len());
            return Err(INVALID_BUFFER_DESCRIPTOR);
        };
        bytes.copy_from_slice(fixed.1);
        if let Some(pipe) = pipe {
            self.call(m, |dsp| dsp.pipe_write(pipe, &data));
        }
        r.reply_ok();
        Ok(())
    }
    /// Pipe, peer and size. The program has asked before how much there is.
    fn read_pipe(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ([channel, _peer], size) = (args.raw::<[u32; 2]>()?, args.raw::<u16>()?);
        let Some(data) = self.take(m, channel, size) else {
            log::error!(target: "Service.DSP", "Pipe {channel} has no {size:#X} bytes: the console hangs here");
            return Err(PIPE_TOO_EMPTY);
        };
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, data);
        Ok(())
    }
    fn get_pipe_readable_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let [channel, _peer] = r.args().raw::<[u32; 2]>()?;
        let readable = self.readable(m, pipe_of(channel));
        log::debug!(target: "Service.DSP", "Pipe {channel} has {readable:#06X} bytes");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(readable);
        Ok(())
    }
    /// As `ReadPipe`, but reads nothing if there is too little. Replies with the size as well.
    fn read_pipe_if_possible(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ([channel, _peer], size) = (args.raw::<[u32; 2]>()?, args.raw::<u16>()?);
        let data = self.take(m, channel, size).unwrap_or_default();
        r.reply(ResultCode::SUCCESS, 2, 2).raw(data.len() as u16).static_buffer(0, data);
        Ok(())
    }
    /// Size, masks for program and data memory, and the program.
    fn load_component(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, program_mask, data_mask) = (args.raw::<u32>()?, args.raw::<u16>()?, args.raw::<u16>()?);
        let buffer = args.mapped()?;
        log::info!(
            target: "Service.DSP",
            "LoadComponent of {size:#X} bytes, masks {program_mask:#06X} and {data_mask:#06X}"
        );
        if size > buffer.len() {
            log::error!(target: "Service.DSP", "The program is only {:#X} bytes long", buffer.len());
            return Err(INVALID_BUFFER_DESCRIPTOR);
        }
        let mut program = vec![0; size as usize];
        buffer.read(0, &mut program)?;
        self.call(m, |dsp| dsp.load_component(&program));
        r.reply(ResultCode::SUCCESS, 2, 2).flag(true).mapped(&buffer);
        Ok(())
    }
    fn unload_component(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DSP", "UnloadComponent");
        self.call(m, |dsp| dsp.unload_component());
        r.reply_ok();
        Ok(())
    }
    /// Address, size and process. The DSP sees memory as the processor left it, so there is nothing to do.
    fn flush_data_cache(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply_ok();
        Ok(())
    }
    fn invalidate_data_cache(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply_ok();
        Ok(())
    }
    /// Interrupt, pipe and event. The pipe has to exist for the other interrupts too. Without an event, the one that is
    /// there goes.
    fn register_interrupt_events(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [interrupt, channel] = args.raw::<[u32; 2]>()?;
        // What is no event counts as none.
        let event = args.object()?.filter(|event| m.kernel.get::<Event>(event.id()).is_some());
        if interrupt > DspInterrupt::Pipe as u32 || channel as usize >= PIPES {
            log::error!(target: "Service.DSP", "There is no interrupt {interrupt} of pipe {channel}");
            return Err(INVALID_ENUM_VALUE);
        }
        // Also for an interrupt that has an event already.
        if event.is_some() && self.events().flatten().count() >= MAX_INTERRUPT_EVENTS {
            log::info!(target: "Service.DSP", "No place left for an event of interrupt {interrupt}, pipe {channel}");
            return Err(TOO_MANY_EVENTS);
        }
        let what = if event.is_some() { "Registered" } else { "Unregistered" };
        log::info!(target: "Service.DSP", "{what} the event of interrupt {interrupt}, pipe {channel}");
        *match interrupt {
            0 => &mut self.interrupt_zero,
            1 => &mut self.interrupt_one,
            _ => &mut self.pipes[channel as usize],
        } = event;
        r.reply_ok();
        Ok(())
    }
    fn get_semaphore_event_handle(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.DSP", "(STUBBED) GetSemaphoreEventHandle");
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.semaphore_event);
        Ok(())
    }
    fn set_semaphore_mask(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.preset_semaphore = r.args().raw()?;
        log::warn!(target: "Service.DSP", "(STUBBED) SetSemaphoreMask {:#06X}", self.preset_semaphore);
        r.reply_ok();
        Ok(())
    }
    fn get_headphone_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(m.settings.simulate_headphones_plugged);
        Ok(())
    }
    fn force_headphone_out(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::debug!(target: "Service.DSP", "(STUBBED) ForceHeadphoneOut {}", r.args().raw::<u8>()?);
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
