// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-csnd`: CSND service.
//!
//! `csnd:SND`: the old sound chip. Commands arrive here; the mixing is `cal3ds_audio::csnd`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct CsndSnd {
    _private: (),
}
impl Module for CsndSnd {
    const NAME: &'static str = "CSND";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "csnd:SND", kind: PortKind::Service, max_sessions: 4, commands: CSND_SND },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-csnd")
    }
}
impl State for CsndSnd {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-csnd")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-csnd")
    }
}

static CSND_SND: &[Command<CsndSnd>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(CsndSnd::initialize) },
    Command { id: 0x0002, name: "Shutdown", run: Some(CsndSnd::shutdown) },
    Command { id: 0x0003, name: "ExecuteCommands", run: Some(CsndSnd::execute_commands) },
    Command { id: 0x0004, name: "PlaySoundDirectly", run: None },
    Command { id: 0x0005, name: "AcquireSoundChannels", run: Some(CsndSnd::acquire_sound_channels) },
    Command { id: 0x0006, name: "ReleaseSoundChannels", run: Some(CsndSnd::release_sound_channels) },
    Command { id: 0x0007, name: "AcquireCapUnit", run: Some(CsndSnd::acquire_cap_unit) },
    Command { id: 0x0008, name: "ReleaseCapUnit", run: Some(CsndSnd::release_cap_unit) },
    Command { id: 0x0009, name: "FlushDataCache", run: Some(CsndSnd::flush_data_cache) },
    Command { id: 0x000A, name: "StoreDataCache", run: Some(CsndSnd::store_data_cache) },
    Command { id: 0x000B, name: "InvalidateDataCache", run: Some(CsndSnd::invalidate_data_cache) },
    Command { id: 0x000C, name: "Reset", run: Some(CsndSnd::reset) },
];

// Handlers of the tables above.
impl CsndSnd {
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn execute_commands(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn acquire_sound_channels(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn release_sound_channels(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn acquire_cap_unit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn release_cap_unit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn flush_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn store_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn invalidate_data_cache(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
    fn reset(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-csnd")
    }
}
