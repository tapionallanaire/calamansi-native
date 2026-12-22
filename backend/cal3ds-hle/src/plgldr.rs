// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
// Ported from azahar-rf src/core/hle/service/plgldr (plgldr.cpp, plgldr.h). Copyright Citra / Azahar Emulator Project
// contributors.
//
// Copyright 2022 The Pixellizer Group
//
// Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
// associated documentation files (the "Software"), to deal in the Software without restriction,
// including without limitation the rights to use, copy, modify, merge, publish, distribute,
// sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all copies or
// substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
// NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
// NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
// DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
//! Unit `svc-d-plgldr`: plg:ldr 3GX plugin loader service.
//!
//! `plg:ldr`: the 3GX plugin loader. It chooses the plugin of an application that starts, and gives back its memory at the
//! end. The hooks for that come from `Plgldr::create`; the file format is `plugin_3gx`.
//!
//! A plugin writes into the code of the game while it runs, so code that was translated ahead of time cannot be used for
//! a title while [`PluginContext::loaded`] is true.

use crate::plugin_3gx::{self, LAUNCH_STATUS_ADDRESS};
use cal3ds_api::regions::FCRAM_PADDR;
use cal3ds_api::{Handle, KResult, ObjId, PAddr, ResultCode, State, StateError, StateReader, StateWriter, VAddr};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::{INVALID_HANDLE, NOT_AUTHORIZED, NOT_FOUND, NOT_IMPLEMENTED};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::{MappedBuffer, Request};
use cal3ds_kernel::objects::{Event, Reset};
use cal3ds_kernel::process::{CodeSet, Process, RegionId};
use cal3ds_kernel::svc::MemoryChangedHandle;
use std::sync::Arc;

/// 1.0.2, as `svcGetSystemInfo` writes versions. The version after it has plugins of format 3, which `plugin_3gx` does
/// not read.
const VERSION: u32 = 1 << 24 | 2 << 8;
/// With the NUL.
const MAX_PATH: u32 = 256;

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
    /// Lower half of the title's id. 0 is any title.
    pub low_title_id: u32,
    /// On the SD card, with a slash at the start.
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
        m.hooks.process_run.push(|m, process| {
            m.with::<Self, _>(|plugins, m| plugins.on_process_run(m, process));
        });
        m.hooks.process_exit.push(|m, process| {
            m.with::<Self, _>(|plugins, m| plugins.on_process_exit(m, process));
        });
        m.hooks.memory_changed.push(|m, process| {
            m.with::<Self, _>(|plugins, m| plugins.on_memory_changed(m, process));
        });
        m.ext.insert(MemoryChangedHandle(|m| {
            m.with::<Self, _>(|plugins, m| plugins.memory_changed_handle(m)).unwrap_or(Err(NOT_FOUND))
        }));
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
    /// Loads the plugin for the process, if it is an application and there is one: the one that a program chose with
    /// `SetLoadSettings`, or else the first in the folder of the title that can be loaded, or else the default one.
    pub fn on_process_run(&mut self, m: &mut Machine, process: ObjId) {
        const APPLICATION_MASK: u32 = 0xFFFF_FFED;
        const APPLICATION: u32 = 0x0004_0000;
        let Some(target) = m.kernel.get::<Process>(process) else { return };
        let (process_id, code) = (target.id, target.code_set.id());
        let Some(program_id) = m.kernel.get::<CodeSet>(code).map(|code| code.program_id) else { return };

        let context = &mut self.context;
        // The context outlives a reset, but the process of the plugin does not. The C++ goes on without a plugin then, and
        // frees memory of the new console when a process with that number ends.
        let is_gone = process_id == context.process_id || m.kernel.process_by_id(context.process_id).is_none();
        if context.loaded && is_gone {
            context.forget_plugin();
        }
        if !context.enabled || context.loaded || (program_id >> 32) as u32 & APPLICATION_MASK != APPLICATION {
            return;
        }

        let chosen = context
            .user
            .as_ref()
            .filter(|user| (user.low_title_id == program_id as u32 || user.low_title_id == 0) && !user.path.is_empty());
        if let Some(user) = chosen {
            let Some(path) = host_path(&m.dirs, &user.path) else {
                log::error!("The path of a plugin leaves the SD card: {}", user.path);
                return;
            };
            self.load_plugin(m, process, path, false);
            return;
        }

        let root = m.dirs.path(UserPath::Sdmc).join("luma/plugins");
        let folder = root.join(format!("{program_id:016X}"));
        let mut names = files::list(&folder).unwrap_or_default();
        // The C++ takes them as the file system has them.
        names.sort_unstable();
        for name in names.iter().filter(|name| name.ends_with(".3gx")) {
            let path = folder.join(name);
            if !files::is_dir(&path) && self.load_plugin(m, process, path.to_string_lossy().into(), false) {
                return;
            }
        }
        let default = root.join("default.3gx");
        if files::exists(&default) {
            self.load_plugin(m, process, default.to_string_lossy().into(), true);
        }
    }
    /// The loader logs why a plugin is refused.
    fn load_plugin(&mut self, m: &mut Machine, process: ObjId, path: String, is_default_path: bool) -> bool {
        (self.context.path, self.context.is_default_path) = (path, is_default_path);
        plugin_3gx::load(m, &mut self.context, process).is_ok()
    }

    pub fn on_process_exit(&mut self, m: &mut Machine, process: ObjId) {
        let context = &mut self.context;
        let Some(target) = m.kernel.get::<Process>(process) else { return };
        if !context.loaded || target.id != context.process_id {
            return;
        }
        if target.vm.space.try_read::<u32>(VAddr(LAUNCH_STATUS_ADDRESS)).unwrap_or(0) == 0 {
            log::error!("Failed to launch {}: Checksum failed", context.path);
        }
        let (offset, size) = context.memory_block;
        let block = PAddr(FCRAM_PADDR + offset);
        for id in [RegionId::Application, RegionId::System] {
            let region = m.kernel.region_mut(id);
            if size != 0 && block.0.checked_sub(region.base.0).is_some_and(|offset| offset < region.size) {
                region.free(block, size);
            }
        }
        context.forget_plugin();
        m.mem.set_plugin_framebuffer(None);
        log::info!("Plugin unloaded successfully.");
    }

    /// As in the C++, the process that runs has the event, whichever one's memory changed.
    pub fn on_memory_changed(&mut self, m: &mut Machine, _process: ObjId) {
        if !self.context.loaded || self.context.memory_changed == 0 {
            return;
        }
        let Some(current) = m.kernel.current_process() else { return };
        if let Ok(event) = m.kernel.resolve_as::<Event>(current, self.context.memory_changed) {
            m.signal(event.id());
        }
    }
    /// The handle the plugin waits on for changes of its memory. Made for the process that runs, once.
    pub fn memory_changed_handle(&mut self, m: &mut Machine) -> KResult<Handle> {
        if self.context.memory_changed == 0 {
            let process = m.kernel.current_process().ok_or(INVALID_HANDLE)?;
            let event = m.kernel.create_event(Reset::OneShot, "event-plugin-memory-changed");
            self.context.memory_changed = m.kernel.open_handle(process, event)?;
        }
        Ok(self.context.memory_changed)
    }

    /// The path of the last plugin as programs on the console have it.
    fn guest_path(&self, dirs: &UserDirs) -> String {
        let slashes = |path: &str| path.replace('\\', "/");
        let (path, root) = (slashes(&self.context.path), slashes(&dirs.path(UserPath::Sdmc).to_string_lossy()));
        let path = path.strip_prefix(&root).unwrap_or(&path);
        format!("/{}", path.strip_prefix('/').unwrap_or(path))
    }
}

impl PluginContext {
    fn forget_plugin(&mut self) {
        self.loaded = false;
        self.process_id = u32::MAX;
        self.memory_block = (0, 0);
        self.memory_changed = 0;
    }
}

/// Where a file of the SD card is on the host. `None` if the program tries to get out of the card, which the C++ allows.
fn host_path(dirs: &UserDirs, path: &str) -> Option<String> {
    if path.split(['/', '\\']).any(|part| part == "..") {
        return None;
    }
    // The first character is taken for the slash, whatever it is.
    let mut rest = path.chars();
    rest.next();
    // Not `Path::join`, which starts anew at an absolute path.
    Some(format!("{}/{}", dirs.path(UserPath::Sdmc).to_string_lossy(), rest.as_str()))
}
/// Up to the NUL.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.split(|byte| *byte == 0).next().unwrap_or_default()).into_owned()
}
/// The start of the buffer, up to `max` bytes.
fn read_start(buffer: &MappedBuffer, max: u32) -> KResult<Vec<u8>> {
    let mut bytes = vec![0; buffer.len().min(max) as usize];
    buffer.read(0, &mut bytes)?;
    Ok(bytes)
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
    fn is_enabled(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(self.context.enabled);
        Ok(())
    }
    /// The user can forbid programs to change it.
    fn set_enabled(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let enabled = r.args().raw::<u32>()? == 1;
        if enabled != self.context.enabled && !self.context.allow_game_change {
            return Err(NOT_AUTHORIZED);
        }
        self.context.enabled = enabled;
        if m.settings.plugin_loader_enabled != enabled {
            Arc::make_mut(&mut m.settings).plugin_loader_enabled = enabled;
        }
        r.reply_ok();
        Ok(())
    }
    /// For the next start of a title. As in the C++, the reply does not give the buffers back, here and in
    /// `DisplayErrorMessage`.
    fn set_load_settings(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [flags, low_title_id] = args.raw::<[u32; 2]>()?;
        let (path, config_buffer) = (args.mapped()?, args.mapped()?);
        let path = text(&read_start(&path, MAX_PATH - 1)?);
        // A short buffer leaves the rest as it was.
        let mut config = self.context.user.as_ref().map_or([0; 32], |user| user.config);
        let given = read_start(&config_buffer, size_of_val(&config) as u32)?;
        bytemuck::cast_slice_mut(&mut config)[..given.len()].copy_from_slice(&given);
        self.context.user = Some(LoadParameters {
            no_flash: flags & 1 != 0,
            strategy: MemoryStrategy::from_raw((flags >> 8 & 0xF) as u8),
            low_title_id,
            path,
            config,
        });
        r.reply_ok();
        Ok(())
    }
    fn display_error_message(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let code: u32 = args.raw()?;
        let (title, description) = (text(&args.mapped()?.read_all()?), text(&args.mapped()?.read_all()?));
        log::error!("Plugin error - Code: {code} - Title: {title} - Description: {description}");
        r.reply_ok();
        Ok(())
    }
    fn get_plgldr_version(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(VERSION);
        Ok(())
    }
    /// An arbiter would tell the thread of the loader that an event is ready, and there is no such thread here. The plugin
    /// copes with the error, and no event is ever sent.
    fn get_arbiter(&mut self, _: &mut Machine, _: &mut Request) -> KResult {
        Err(NOT_IMPLEMENTED)
    }
    /// Without the NUL if the buffer has no room for it, like `strncpy`.
    fn get_plugin_path(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let buffer = r.args().mapped()?;
        let mut path = self.guest_path(&m.dirs).into_bytes();
        path.push(0);
        path.truncate(buffer.len() as usize);
        buffer.write(0, &path)?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
