// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-plgldr`: plg:ldr 3GX plugin loader service.
//!
//! `plg:ldr`: the 3GX plugin loader. `Plgldr::create` adds the process and memory hooks; the file format is
//! `plugin_3gx`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;
use cal3ds_api::{Handle, ObjId};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum MemoryStrategy {
    #[default]
    Swap = 0,
    Mode3 = 1,
    None = 2,
}

#[derive(Clone, Debug)]
pub struct LoadParameters {
    pub no_flash: bool,
    pub strategy: MemoryStrategy,
    pub low_title_id: u32,
    pub path: String,
    pub config: [u32; 32],
}

#[derive(Clone, Debug)]
pub struct PluginContext {
    pub enabled: bool,
    pub allow_game_change: bool,
    pub loaded: bool,
    pub is_default_path: bool,
    pub path: String,
    pub process_id: u32,
    /// Base and size in FCRAM.
    pub memory_block: (u32, u32),
    /// Set by the guest for the next launch.
    pub user: Option<LoadParameters>,
    pub event: u32,
    pub reply: u32,
    pub memory_changed: Handle,
    pub exe_load_checksum: u32,
    pub exe_load_function: Option<Vec<u32>>,
    pub exe_load_args: [u32; 4],
}

pub struct Plgldr {
    _private: (),
}
impl Module for Plgldr {
    const NAME: &'static str = "PLGLDR";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "plg:ldr", kind: PortKind::Named, max_sessions: 1, commands: PLGLDR },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-plgldr")
    }
}
impl State for Plgldr {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-plgldr")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-plgldr")
    }
}
impl Plgldr {
    pub fn context(&mut self) -> &mut PluginContext {
        todo!("svc-d-plgldr")
    }
    pub fn on_process_run(&mut self, m: &mut Machine, process: ObjId) {
        todo!("svc-d-plgldr")
    }
    pub fn on_process_exit(&mut self, m: &mut Machine, process: ObjId) {
        todo!("svc-d-plgldr")
    }
    pub fn on_memory_changed(&mut self, m: &mut Machine, process: ObjId) {
        todo!("svc-d-plgldr")
    }
    /// The handle the plugin waits on for changes of its memory.
    pub fn memory_changed_handle(&mut self, m: &mut Machine) -> KResult<Handle> {
        todo!("svc-d-plgldr")
    }
}

static PLGLDR: &[Command<Plgldr>] = &[
    Command { id: 0x0001, name: "LoadPlugin", run: None },
    Command { id: 0x0002, name: "IsEnabled", run: Some(Plgldr::is_enabled) },
    Command { id: 0x0003, name: "SetEnabled", run: Some(Plgldr::set_enabled) },
    Command { id: 0x0004, name: "SetLoadSettings", run: Some(Plgldr::set_load_settings) },
    Command { id: 0x0005, name: "DisplayMenu", run: None },
    Command { id: 0x0006, name: "DisplayMessage", run: None },
    Command { id: 0x0007, name: "DisplayErrorMessage", run: Some(Plgldr::display_error_message) },
    Command { id: 0x0008, name: "GetPLGLDRVersion", run: Some(Plgldr::get_plgldr_version) },
    Command { id: 0x0009, name: "GetArbiter", run: Some(Plgldr::get_arbiter) },
    Command { id: 0x000A, name: "GetPluginPath", run: Some(Plgldr::get_plugin_path) },
    Command { id: 0x000B, name: "SetRosalinaMenuBlock", run: None },
    Command { id: 0x000C, name: "SetSwapParam", run: None },
    Command { id: 0x000D, name: "SetLoadExeParam", run: None },
];

// Handlers of the tables above.
impl Plgldr {
    fn is_enabled(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
    fn set_enabled(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
    fn set_load_settings(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
    fn display_error_message(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
    fn get_plgldr_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
    fn get_arbiter(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
    fn get_plugin_path(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-plgldr")
    }
}
