// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `pxi:dev`.

use cal3ds_api::{State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::Machine;

pub struct Pxi {
    _private: (),
}
impl Module for Pxi {
    const NAME: &'static str = "PXI";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "pxi:dev", kind: PortKind::Service, max_sessions: 1, commands: DEV },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-system")
    }
}
impl State for Pxi {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-system")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-system")
    }
}

static DEV: &[Command<Pxi>] = &[
    Command { id: 0x0001, name: "ReadHostIO", run: None },
    Command { id: 0x0002, name: "WriteHostIO", run: None },
    Command { id: 0x0003, name: "ReadHostEx", run: None },
    Command { id: 0x0004, name: "WriteHostEx", run: None },
    Command { id: 0x0005, name: "WriteHostExStart", run: None },
    Command { id: 0x0006, name: "WriteHostExChunk", run: None },
    Command { id: 0x0007, name: "WriteHostExEnd", run: None },
    Command { id: 0x0008, name: "InitializeMIDI", run: None },
    Command { id: 0x0009, name: "FinalizeMIDI", run: None },
    Command { id: 0x000A, name: "GetMIDIInfo", run: None },
    Command { id: 0x000B, name: "GetMIDIBufferSize", run: None },
    Command { id: 0x000C, name: "ReadMIDI", run: None },
    Command { id: 0x000D, name: "SPIMultiWriteRead", run: None },
    Command { id: 0x000E, name: "SPIWriteRead", run: None },
    Command { id: 0x000F, name: "GetCardDevice", run: None },
];
