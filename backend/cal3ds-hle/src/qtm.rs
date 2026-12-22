// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `qtm:*`: head tracking of a New 3DS.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Qtm {
    _private: (),
}
impl Module for Qtm {
    const NAME: &'static str = "QTM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "qtm:c", kind: PortKind::Service, max_sessions: 2, commands: QTM_C },
        Port { name: "qtm:s", kind: PortKind::Service, max_sessions: 2, commands: QTM_S },
        Port { name: "qtm:sp", kind: PortKind::Service, max_sessions: 2, commands: QTM_SP },
        Port { name: "qtm:u", kind: PortKind::Service, max_sessions: 2, commands: QTM_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-system")
    }
}
impl State for Qtm {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-system")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-system")
    }
}

static QTM_C: &[Command<Qtm>] = &[
    Command { id: 0x0001, name: "InitializeHardwareCheck", run: None },
    Command { id: 0x0005, name: "SetIrLedCheck", run: None },
];

static QTM_S: &[Command<Qtm>] = &[
    Command { id: 0x0001, name: "GetHeadtrackingInfoRaw", run: None },
    Command { id: 0x0002, name: "GetHeadtrackingInfo", run: Some(Qtm::get_headtracking_info) },
];

static QTM_SP: &[Command<Qtm>] = &[
    Command { id: 0x0001, name: "GetHeadtrackingInfoRaw", run: None },
    Command { id: 0x0002, name: "GetHeadtrackingInfo", run: None },
];

static QTM_U: &[Command<Qtm>] = &[
    Command { id: 0x0001, name: "GetHeadtrackingInfoRaw", run: None },
    Command { id: 0x0002, name: "GetHeadtrackingInfo", run: None },
];

// Handlers of the tables above.
impl Qtm {
    fn get_headtracking_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
}
