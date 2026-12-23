// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/ssl. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `ssl:C`: TLS on guest sockets, of which the C++ has only the random numbers.

use cal3ds_api::{KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

/// Random bytes, also for `ps:ps`. Those of the system, as in the C++, because games make keys for their connections of
/// them. So a frame that Run-Ahead emulates twice gets others the second time, and two runs of a game differ.
pub fn random_bytes(out: &mut [u8]) {
    getrandom::fill(out).expect("the system has random numbers");
}
/// `GenerateRandomData`, which `ps:ps` has as `GenerateRandomBytes`.
pub(crate) fn fill_with_random(r: &mut Request) -> KResult {
    let mut args = r.args();
    let (len, buffer) = (args.raw::<u32>()?, args.mapped()?);
    // Looked at before so much memory is taken for it.
    if len > buffer.len() {
        log::error!(target: "Service.SSL", "{len:#X} random bytes do not fit into {:#X}", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    let mut data = vec![0; len as usize];
    random_bytes(&mut data);
    buffer.write(0, &data)?;
    r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
    Ok(())
}

pub struct Ssl;
impl Module for Ssl {
    const NAME: &'static str = "SSL";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "ssl:C", kind: PortKind::Service, max_sessions: 10, commands: SSL_C }];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
impl State for Ssl {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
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
    fn initialize(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.args().pid()?;
        r.reply_ok();
        Ok(())
    }
    fn generate_random_data(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        fill_with_random(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ps::Ps;
    use crate::services::testing::Rig;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{CALLING_PID, header, mapped_buffer};
    use cal3ds_kernel::process::perm;

    #[test]
    fn initialize() {
        let mut rig = Rig::new();
        install::<Ssl>(&mut rig.m);
        let session = rig.connect("ssl:C").unwrap();
        assert_eq!(rig.call(&session, &[header(1, 0, 2), CALLING_PID, 0])[..2], [header(1, 1, 0), 0]);
    }

    #[test]
    fn random_numbers_of_both_services() {
        let mut rig = Rig::new();
        install::<Ssl>(&mut rig.m);
        install::<Ps>(&mut rig.m);
        let memory = rig.memory();
        for (service, id) in [("ssl:C", 0x11), ("ps:ps", 0x0D)] {
            let session = rig.connect(service).unwrap();
            let descriptor = mapped_buffer(64, perm::WRITE);
            let mut call = |len| {
                rig.space().write(memory, [0u8; 80]);
                let reply = rig.call(&session, &[header(id, 1, 2), len, descriptor, memory.0]);
                (reply[..4].to_vec(), rig.space().read::<[u8; 80]>(memory))
            };
            let done = vec![header(id, 1, 2), 0, descriptor, memory.0];
            let (reply, first) = call(48);
            assert_eq!((reply, &first[48..]), (done.clone(), &[0; 32][..]));
            assert!(first[..48].as_chunks::<16>().0.iter().all(|part| *part != [0; 16]));
            assert_ne!(call(48).1, first);
            assert_eq!(call(0), (done, [0; 80]));
            // More than the buffer has.
            for len in [65, u32::MAX] {
                let (reply, memory) = call(len);
                assert_eq!((&reply[..2], memory), (&[header(id, 1, 0), INVALID_BUFFER_DESCRIPTOR.0][..], [0; 80]));
            }
        }
    }
}
