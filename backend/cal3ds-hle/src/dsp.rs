// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-dsp-err-frd`: Small services: dsp::DSP, err:f, frd:u and frd:a.
//!
//! `dsp::DSP`: loads the DSP program and passes its pipes on. `Dsp::create` sets `Hooks::dsp_event`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;

pub struct Dsp {
    _private: (),
}
impl Module for Dsp {
    const NAME: &'static str = "DSP";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "dsp::DSP", kind: PortKind::Service, max_sessions: 10, commands: DSP_DSP }];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-b-dsp-err-frd")
    }
}
impl State for Dsp {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-b-dsp-err-frd")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-b-dsp-err-frd")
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

// Handlers of the tables above.
impl Dsp {
    fn recv_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn recv_data_is_ready(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn set_semaphore(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn convert_process_address_from_dsp_dram(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn write_process_pipe(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn read_pipe(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_pipe_readable_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn read_pipe_if_possible(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn load_component(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn unload_component(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn flush_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn invalidate_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn register_interrupt_events(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_semaphore_event_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn set_semaphore_mask(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn get_headphone_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
    fn force_headphone_out(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
}
