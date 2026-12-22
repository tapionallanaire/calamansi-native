// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `mvd:std`: the video decoder of a New 3DS.

use cal3ds_api::{State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::Machine;

pub struct Mvd {
    _private: (),
}
impl Module for Mvd {
    const NAME: &'static str = "MVD";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "mvd:std", kind: PortKind::Service, max_sessions: 1, commands: MVD_STD },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-system-stubs")
    }
}
impl State for Mvd {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-system-stubs")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-system-stubs")
    }
}

static MVD_STD: &[Command<Mvd>] = &[
    Command { id: 0x0001, name: "Initialize", run: None },
    Command { id: 0x0002, name: "Shutdown", run: None },
    Command { id: 0x0003, name: "CalculateWorkBufSize", run: None },
    Command { id: 0x0004, name: "CalculateImageSize", run: None },
    Command { id: 0x0008, name: "ProcessNALUnit", run: None },
    Command { id: 0x0009, name: "ControlFrameRendering", run: None },
    Command { id: 0x000A, name: "GetStatus", run: None },
    Command { id: 0x000B, name: "GetStatusOther", run: None },
    Command { id: 0x001D, name: "GetConfig", run: None },
    Command { id: 0x001E, name: "SetConfig", run: None },
    Command { id: 0x001F, name: "SetOutputBuffer", run: None },
    Command { id: 0x0021, name: "OverrideOutputBuffers", run: None },
];
