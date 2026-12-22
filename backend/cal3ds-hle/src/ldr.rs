// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-ldr-ro`: ldr:ro CRO/CRS dynamic module loader and linker.
//!
//! `ldr:ro`: loads and links CRO modules. The format and the linker go in the folder `ldr/`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Ldr {
    _private: (),
}
impl Module for Ldr {
    const NAME: &'static str = "LDR";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ldr:ro", kind: PortKind::Service, max_sessions: 2, commands: LDR_RO },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-ldr-ro")
    }
}
impl State for Ldr {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-ldr-ro")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-ldr-ro")
    }
}

static LDR_RO: &[Command<Ldr>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Ldr::initialize) },
    Command { id: 0x0002, name: "LoadCRR", run: Some(Ldr::load_crr) },
    Command { id: 0x0003, name: "UnloadCRR", run: Some(Ldr::unload_crr) },
    Command { id: 0x0004, name: "LoadCRO", run: Some(Ldr::load_cro) },
    Command { id: 0x0005, name: "UnloadCRO", run: Some(Ldr::unload_cro) },
    Command { id: 0x0006, name: "LinkCRO", run: Some(Ldr::link_cro) },
    Command { id: 0x0007, name: "UnlinkCRO", run: Some(Ldr::unlink_cro) },
    Command { id: 0x0008, name: "Shutdown", run: Some(Ldr::shutdown) },
    Command { id: 0x0009, name: "LoadCRO_New", run: Some(Ldr::load_cro_new) },
];

// Handlers of the tables above.
impl Ldr {
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn load_crr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn unload_crr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn load_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn unload_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn link_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn unlink_cro(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
    fn load_cro_new(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-ldr-ro")
    }
}
