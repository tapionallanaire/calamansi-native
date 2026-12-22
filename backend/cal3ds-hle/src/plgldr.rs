// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-plgldr`: plg:ldr 3GX plugin loader service.
//!
//! `plg:ldr`: the 3GX plugin loader. `Plgldr::create` adds the process and memory hooks; the file format is
//! `plugin_3gx`.

use cal3ds_api::{Handle, ObjId};
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum MemoryStrategy {
    #[default]
    Swap = 0,
    Mode3 = 1,
    None = 2,
}
impl MemoryStrategy {
    /// Numbers that do not exist are none: only the two others do something.
    pub fn from_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Swap,
            1 => Self::Mode3,
            _ => Self::None,
        }
    }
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

impl Default for PluginContext {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_game_change: true,
            loaded: false,
            is_default_path: false,
            path: String::new(),
            process_id: u32::MAX,
            memory_block: (0, 0),
            user: None,
            event: 0,
            reply: 0,
            memory_changed: 0,
            exe_load_checksum: 0,
            exe_load_function: None,
            exe_load_args: [0; 4],
        }
    }
}

pub struct Plgldr {
    context: PluginContext,
}
impl Module for Plgldr {
    const NAME: &'static str = "PLGLDR";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "plg:ldr", kind: PortKind::Named, max_sessions: 1, commands: PLGLDR }];

    fn create(m: &mut Machine) -> Self {
        // The hooks for processes and memory are still to come, so no plugin is loaded.
        Self { context: PluginContext::default() }
    }
}
impl State for Plgldr {
    fn save(&self, w: &mut StateWriter<'_>) {
        let context = &self.context;
        [context.enabled, context.allow_game_change, context.loaded, context.is_default_path]
            .into_iter()
            .for_each(|flag| w.flag(flag));
        w.slice(context.path.as_bytes());
        w.pod(&[context.process_id, context.memory_block.0, context.memory_block.1, context.event, context.reply]);
        w.pod(&[context.memory_changed, context.exe_load_checksum]);
        w.pod(&context.exe_load_args);
        w.flag(context.exe_load_function.is_some());
        w.slice(context.exe_load_function.as_deref().unwrap_or_default());
        w.flag(context.user.is_some());
        if let Some(user) = &context.user {
            w.flag(user.no_flash);
            w.pod(&(user.strategy as u8));
            w.pod(&user.low_title_id);
            w.slice(user.path.as_bytes());
            w.pod(&user.config);
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
        let (enabled, allow_game_change, loaded, is_default_path) = (r.flag()?, r.flag()?, r.flag()?, r.flag()?);
        let path = text(r.vec()?);
        let [process_id, block, block_size, event, reply] = r.pod()?;
        let [memory_changed, exe_load_checksum] = r.pod()?;
        let exe_load_args = r.pod()?;
        let has_function = r.flag()?;
        let exe_load_function = Some(r.vec()?).filter(|_| has_function);
        let user = if r.flag()? {
            Some(LoadParameters {
                no_flash: r.flag()?,
                strategy: MemoryStrategy::from_raw(r.pod()?),
                low_title_id: r.pod()?,
                path: text(r.vec()?),
                config: r.pod()?,
            })
        } else {
            None
        };
        self.context = PluginContext {
            enabled,
            allow_game_change,
            loaded,
            is_default_path,
            path,
            process_id,
            memory_block: (block, block_size),
            user,
            event,
            reply,
            memory_changed,
            exe_load_checksum,
            exe_load_function,
            exe_load_args,
        };
        Ok(())
    }
}
impl Plgldr {
    pub fn context(&mut self) -> &mut PluginContext {
        &mut self.context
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
