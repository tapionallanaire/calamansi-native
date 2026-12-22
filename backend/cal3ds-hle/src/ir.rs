// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-ir-mic`: ir:u, ir:USER (Circle Pad Pro), ir:rst (C-stick, ZL/ZR) and mic:u.
//!
//! `ir:u`, `ir:USER` (Circle Pad Pro) and `ir:rst` (C-stick, ZL and ZR of a New 3DS).

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;
use cal3ds_api::host::InputState;
use std::sync::Arc;
use crate::hid::ArticController;

pub struct Ir {
    _private: (),
}
impl Module for Ir {
    const NAME: &'static str = "IR";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ir:u", kind: PortKind::Service, max_sessions: 1, commands: IR_U },
        Port { name: "ir:USER", kind: PortKind::Service, max_sessions: 1, commands: IR_USER },
        Port { name: "ir:rst", kind: PortKind::Service, max_sessions: 2, commands: IR_RST },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-ir-mic")
    }
}
impl State for Ir {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-ir-mic")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-ir-mic")
    }
}
impl Ir {
    /// As `Hid::sample`: the ZL, ZR and C-stick part of the input.
    pub fn sample(&mut self, m: &mut Machine) -> InputState {
        todo!("svc-c-ir-mic")
    }
    pub fn freeze(&mut self, input: Option<InputState>) {
        todo!("svc-c-ir-mic")
    }
    pub fn use_artic_controller(&mut self, controller: Arc<ArticController>) {
        todo!("svc-c-ir-mic")
    }
}

static IR_U: &[Command<Ir>] = &[
    Command { id: 0x0001, name: "Initialize", run: None },
    Command { id: 0x0002, name: "Shutdown", run: None },
    Command { id: 0x0003, name: "StartSendTransfer", run: None },
    Command { id: 0x0004, name: "WaitSendTransfer", run: None },
    Command { id: 0x0005, name: "StartRecvTransfer", run: None },
    Command { id: 0x0006, name: "WaitRecvTransfer", run: None },
    Command { id: 0x0007, name: "GetRecvTransferCount", run: None },
    Command { id: 0x0008, name: "GetSendState", run: None },
    Command { id: 0x0009, name: "SetBitRate", run: None },
    Command { id: 0x000A, name: "GetBitRate", run: None },
    Command { id: 0x000B, name: "SetIRLEDState", run: None },
    Command { id: 0x000C, name: "GetIRLEDRecvState", run: None },
    Command { id: 0x000D, name: "GetSendFinishedEvent", run: None },
    Command { id: 0x000E, name: "GetRecvFinishedEvent", run: None },
    Command { id: 0x000F, name: "GetTransferState", run: None },
    Command { id: 0x0010, name: "GetErrorStatus", run: None },
    Command { id: 0x0011, name: "SetSleepModeActive", run: None },
    Command { id: 0x0012, name: "SetSleepModeState", run: None },
];

static IR_USER: &[Command<Ir>] = &[
    Command { id: 0x0001, name: "InitializeIrNop", run: None },
    Command { id: 0x0002, name: "FinalizeIrNop", run: Some(Ir::finalize_ir_nop) },
    Command { id: 0x0003, name: "ClearReceiveBuffer", run: None },
    Command { id: 0x0004, name: "ClearSendBuffer", run: None },
    Command { id: 0x0005, name: "WaitConnection", run: None },
    Command { id: 0x0006, name: "RequireConnection", run: Some(Ir::require_connection) },
    Command { id: 0x0007, name: "AutoConnection", run: None },
    Command { id: 0x0008, name: "AnyConnection", run: None },
    Command { id: 0x0009, name: "Disconnect", run: Some(Ir::disconnect) },
    Command { id: 0x000A, name: "GetReceiveEvent", run: Some(Ir::get_receive_event) },
    Command { id: 0x000B, name: "GetSendEvent", run: Some(Ir::get_send_event) },
    Command { id: 0x000C, name: "GetConnectionStatusEvent", run: Some(Ir::get_connection_status_event) },
    Command { id: 0x000D, name: "SendIrNop", run: Some(Ir::send_ir_nop) },
    Command { id: 0x000E, name: "SendIrNopLarge", run: None },
    Command { id: 0x000F, name: "ReceiveIrnop", run: None },
    Command { id: 0x0010, name: "ReceiveIrnopLarge", run: None },
    Command { id: 0x0011, name: "GetLatestReceiveErrorResult", run: None },
    Command { id: 0x0012, name: "GetLatestSendErrorResult", run: None },
    Command { id: 0x0013, name: "GetConnectionStatus", run: None },
    Command { id: 0x0014, name: "GetTryingToConnectStatus", run: None },
    Command { id: 0x0015, name: "GetReceiveSizeFreeAndUsed", run: None },
    Command { id: 0x0016, name: "GetSendSizeFreeAndUsed", run: None },
    Command { id: 0x0017, name: "GetConnectionRole", run: None },
    Command { id: 0x0018, name: "InitializeIrNopShared", run: Some(Ir::initialize_ir_nop_shared) },
    Command { id: 0x0019, name: "ReleaseReceivedData", run: Some(Ir::release_received_data) },
    Command { id: 0x001A, name: "SetOwnMachineId", run: None },
];

static IR_RST: &[Command<Ir>] = &[
    Command { id: 0x0001, name: "GetHandles", run: Some(Ir::get_handles) },
    Command { id: 0x0002, name: "Initialize", run: Some(Ir::initialize) },
    Command { id: 0x0003, name: "Shutdown", run: Some(Ir::shutdown) },
    Command { id: 0x0009, name: "WriteToTwoFields", run: None },
];

// Handlers of the tables above.
impl Ir {
    fn finalize_ir_nop(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn require_connection(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn disconnect(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_receive_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_send_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_connection_status_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn send_ir_nop(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn initialize_ir_nop_shared(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn release_received_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn get_handles(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ir-mic")
    }
}
