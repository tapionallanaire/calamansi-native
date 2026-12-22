// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `pm:app` and `pm:dbg`: launches processes.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Pm {
    _private: (),
}
impl Module for Pm {
    const NAME: &'static str = "PM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "pm:app", kind: PortKind::Service, max_sessions: 3, commands: PM_APP },
        Port { name: "pm:dbg", kind: PortKind::Service, max_sessions: 3, commands: PM_DBG },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-system")
    }
}
impl State for Pm {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-system")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-system")
    }
}

static PM_APP: &[Command<Pm>] = &[
    Command { id: 0x0001, name: "LaunchTitle", run: None },
    Command { id: 0x0002, name: "LaunchFIRM", run: None },
    Command { id: 0x0003, name: "TerminateApplication", run: None },
    Command { id: 0x0004, name: "TerminateTitle", run: None },
    Command { id: 0x0005, name: "TerminateProcess", run: None },
    Command { id: 0x0006, name: "PrepareForReboot", run: None },
    Command { id: 0x0007, name: "GetFIRMLaunchParams", run: None },
    Command { id: 0x0008, name: "GetTitleExheaderFlags", run: None },
    Command { id: 0x0009, name: "SetFIRMLaunchParams", run: None },
    Command { id: 0x000A, name: "SetAppResourceLimit", run: Some(Pm::set_app_resource_limit) },
    Command { id: 0x000B, name: "GetAppResourceLimit", run: Some(Pm::get_app_resource_limit) },
    Command { id: 0x000C, name: "UnregisterProcess", run: None },
    Command { id: 0x000D, name: "LaunchTitleUpdate", run: None },
];

static PM_DBG: &[Command<Pm>] = &[
    Command { id: 0x0001, name: "LaunchAppDebug", run: None },
    Command { id: 0x0002, name: "LaunchApp", run: None },
    Command { id: 0x0003, name: "RunQueuedProcess", run: None },
    Command { id: 0x0101, name: "DebugNextApplicationByForce", run: Some(Pm::debug_next_application_by_force) },
];

// Handlers of the tables above.
impl Pm {
    fn set_app_resource_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn get_app_resource_limit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn debug_next_application_by_force(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
}
