// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `ps:ps`: signatures, AES and random numbers with the console's keys.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Ps {
    _private: (),
}
impl Module for Ps {
    const NAME: &'static str = "PS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ps:ps", kind: PortKind::Service, max_sessions: 10, commands: PS_PS },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-system")
    }
}
impl State for Ps {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-system")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-system")
    }
}

static PS_PS: &[Command<Ps>] = &[
    Command { id: 0x0001, name: "SignRsaSha256", run: None },
    Command { id: 0x0002, name: "VerifyRsaSha256", run: None },
    Command { id: 0x0004, name: "EncryptDecryptAes", run: Some(Ps::encrypt_decrypt_aes) },
    Command { id: 0x0005, name: "EncryptSignDecryptVerifyAesCcm", run: None },
    Command { id: 0x0006, name: "GetRomId", run: None },
    Command { id: 0x0007, name: "GetRomId2", run: None },
    Command { id: 0x0008, name: "GetRomMakerCode", run: None },
    Command { id: 0x0009, name: "GetCTRCardAutoStartupBit", run: None },
    Command { id: 0x000A, name: "GetLocalFriendCodeSeed", run: None },
    Command { id: 0x000B, name: "GetDeviceId", run: None },
    Command { id: 0x000C, name: "SeedRNG", run: None },
    Command { id: 0x000D, name: "GenerateRandomBytes", run: Some(Ps::generate_random_bytes) },
    Command { id: 0x000E, name: "InterfaceForPXI_0x04010084", run: None },
    Command { id: 0x000F, name: "InterfaceForPXI_0x04020082", run: None },
    Command { id: 0x0010, name: "InterfaceForPXI_0x04030044", run: None },
    Command { id: 0x0011, name: "InterfaceForPXI_0x04040044", run: None },
];

// Handlers of the tables above.
impl Ps {
    fn encrypt_decrypt_aes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
    fn generate_random_bytes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-system")
    }
}
