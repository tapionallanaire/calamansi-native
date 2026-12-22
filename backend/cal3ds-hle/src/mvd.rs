// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/mvd. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `mvd:std`: the video decoder of a New 3DS.

use cal3ds_api::{State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};

/// Knows the names of its commands and nothing else, as in the C++.
pub struct Mvd;
impl Module for Mvd {
    const NAME: &'static str = "MVD";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "mvd:std", kind: PortKind::Service, max_sessions: 1, commands: MVD_STD }];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
impl State for Mvd {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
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
