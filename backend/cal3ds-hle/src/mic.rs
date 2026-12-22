// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-ir-mic`: ir:u, ir:USER (Circle Pad Pro), ir:rst (C-stick, ZL/ZR) and mic:u.
//!
//! `mic:u`: the microphone.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Mic {
    _private: (),
}
impl Module for Mic {
    const NAME: &'static str = "MIC";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "mic:u", kind: PortKind::Service, max_sessions: 1, commands: MIC_U },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-ir-mic")
    }
}
impl State for Mic {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-ir-mic")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-ir-mic")
    }
}
impl Mic {
    /// The settings name another input.
    pub fn reload(&mut self, m: &mut Machine) {
        todo!("svc-c-ir-mic")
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

// Handlers of the tables above.
impl Mic {
    fn map_shared_mem(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn unmap_shared_mem(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn start_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn adjust_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn stop_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn is_sampling(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_buffer_full_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn set_gain(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_gain(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn set_power(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_power(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn set_iir_filter_mic(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn set_clamp(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_clamp(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn set_allow_shell_closed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn set_client_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
}
