// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/qtm. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-system`: Small system services: ptm, ps, ssl, pm, pxi, qtm.
//!
//! `qtm:*`: head tracking of a New 3DS.

use cal3ds_api::{KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Qtm;
impl Module for Qtm {
    const NAME: &'static str = "QTM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "qtm:c", kind: PortKind::Service, max_sessions: 2, commands: QTM_C },
        Port { name: "qtm:s", kind: PortKind::Service, max_sessions: 2, commands: QTM_S },
        Port { name: "qtm:sp", kind: PortKind::Service, max_sessions: 2, commands: QTM_SP },
        Port { name: "qtm:u", kind: PortKind::Service, max_sessions: 2, commands: QTM_U },
    ];

    fn create(_: &mut Machine) -> Self {
        Self
    }
}
impl State for Qtm {
    fn save(&self, _: &mut StateWriter<'_>) {}
    fn load(&mut self, _: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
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
    /// Stubbed in the C++: no head is seen.
    fn get_headtracking_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 17, 0).raw([0u32; 16]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::header;

    #[test]
    fn no_head_is_seen() {
        let mut rig = Rig::new();
        install::<Qtm>(&mut rig.m);
        let session = rig.connect("qtm:s").unwrap();
        let mut command = [0xFFFF_FFFF; 18];
        command[0] = header(2, 2, 0);
        let reply = rig.call(&session, &command);
        assert_eq!(reply[0], 0x0002_0440);
        assert_eq!(reply[1..18], [0; 17]);
        // The others know only the name.
        for name in ["qtm:c", "qtm:sp", "qtm:u"] {
            let session = rig.connect(name).unwrap();
            assert_eq!(rig.call(&session, &[header(2, 2, 0), 0, 0])[..2], [header(2, 1, 0), 0]);
        }
    }
}
