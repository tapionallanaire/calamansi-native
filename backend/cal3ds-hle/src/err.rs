// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-dsp-err-frd`: Small services: dsp::DSP, err:f, frd:u and frd:a.
//!
//! `err:f`: fatal errors of the guest.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Err {
    _private: (),
}
impl Module for Err {
    const NAME: &'static str = "ERR";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "err:f", kind: PortKind::Named, max_sessions: 1, commands: ERR_F },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-b-dsp-err-frd")
    }
}
impl State for Err {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-b-dsp-err-frd")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-b-dsp-err-frd")
    }
}

static ERR_F: &[Command<Err>] = &[
    Command { id: 0x0001, name: "ThrowFatalError", run: Some(Err::throw_fatal_error) },
    Command { id: 0x0002, name: "SetUserString", run: None },
];

// Handlers of the tables above.
impl Err {
    fn throw_fatal_error(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dsp-err-frd")
    }
}
