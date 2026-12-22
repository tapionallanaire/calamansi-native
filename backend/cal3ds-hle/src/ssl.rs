// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `ssl:C`: TLS on guest sockets, with `rustls` over `Soc`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

/// Random bytes, also for `ps:ps`.
pub fn random_bytes(out: &mut [u8]) {
    todo!("svc-d-system")
}

pub struct Ssl {
    _private: (),
}
impl Module for Ssl {
    const NAME: &'static str = "SSL";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ssl:C", kind: PortKind::Service, max_sessions: 10, commands: SSL_C },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-system")
    }
}
impl State for Ssl {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-system")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-system")
    }
}

static SSL_C: &[Command<Ssl>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Ssl::initialize) },
    Command { id: 0x0002, name: "CreateContext", run: None },
    Command { id: 0x0003, name: "CreateRootCertChain", run: None },
    Command { id: 0x0004, name: "DestroyRootCertChain", run: None },
    Command { id: 0x0005, name: "AddTrustedRootCA", run: None },
    Command { id: 0x0006, name: "RootCertChainAddDefaultCert", run: None },
    Command { id: 0x0007, name: "RootCertChainRemoveCert", run: None },
    Command { id: 0x000D, name: "OpenClientCertContext", run: None },
    Command { id: 0x000E, name: "OpenDefaultClientCertContext", run: None },
    Command { id: 0x000F, name: "CloseClientCertContext", run: None },
    Command { id: 0x0011, name: "GenerateRandomData", run: Some(Ssl::generate_random_data) },
    Command { id: 0x0012, name: "InitializeConnectionSession", run: None },
    Command { id: 0x0013, name: "StartConnection", run: None },
    Command { id: 0x0014, name: "StartConnectionGetOut", run: None },
    Command { id: 0x0015, name: "Read", run: None },
    Command { id: 0x0016, name: "ReadPeek", run: None },
    Command { id: 0x0017, name: "Write", run: None },
    Command { id: 0x0018, name: "ContextSetRootCertChain", run: None },
    Command { id: 0x0019, name: "ContextSetClientCert", run: None },
    Command { id: 0x001B, name: "ContextClearOpt", run: None },
    Command { id: 0x001C, name: "ContextGetProtocolCipher", run: None },
    Command { id: 0x001E, name: "DestroyContext", run: None },
    Command { id: 0x001F, name: "ContextInitSharedmem", run: None },
];

// Handlers of the tables above.
impl Ssl {
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn generate_random_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
}
