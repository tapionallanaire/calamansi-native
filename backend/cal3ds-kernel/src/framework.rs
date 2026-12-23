// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service (service.h, service.cpp, and sm/sm.cpp for `register_service`).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! How a service plugs in. One [`Module`] stands for a C++ `Module` with all its `Interface` classes;
//! those become its [`Port`]s, which share the module by `&mut self`.

use crate::ipc::{Request, Wake};
use crate::machine::DynModule;
use crate::objects::WakeReason;
use crate::{KRefMap, Machine};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, State, StateError,
    StateReader, StateWriter,
};
use cal3ds_common::logging::trace_markers::{Level, is_enabled, trace_detail};

/// 0xD9006405
pub const ERR_INVALID_NAME_SIZE: ResultCode =
    ResultCode::new(5, ErrorModule::SRV, ErrorSummary::WrongArgument, ErrorLevel::Permanent);
/// 0xD9006407
pub const ERR_NAME_CONTAINS_NUL: ResultCode =
    ResultCode::new(7, ErrorModule::SRV, ErrorSummary::WrongArgument, ErrorLevel::Permanent);
/// 0xD9001BFC
pub const ERR_ALREADY_REGISTERED: ResultCode = ResultCode::new(
    ErrorDescription::AlreadyExists as u32,
    ErrorModule::OS,
    ErrorSummary::WrongArgument,
    ErrorLevel::Permanent,
);
/// Longest name of a service, in bytes, each of which is a `char` of the name here.
pub const MAX_NAME: usize = 8;

/// Place of a module in the machine. Fixed by the service table, so a state may store it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModuleId(pub u16);

/// What a session talks to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Target {
    pub module: ModuleId,
    /// Index in `Module::PORTS`.
    pub port: u16,
    /// The module's own key for a file, a directory, an HTTP context; 0 for a plain service session.
    /// Data per session is a map in the module, by `Request::session`.
    pub object: u32,
}

/// A command of a port, by the upper half of its header.
pub struct Command<M: 'static> {
    pub id: u16,
    pub name: &'static str,
    /// `None` is logged as unimplemented and answered with success, as in the C++.
    pub run: Option<Handler<M>>,
}

/// `Err` is replied as `header(id, 1, 0)` with that code. `Ok` means that the reply is written or that
/// the request sleeps.
pub type Handler<M> = fn(&mut M, &mut Machine, &mut Request) -> KResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortKind {
    /// Registered with `srv:`.
    Service,
    /// `svcConnectToPort`: `srv:`, `err:f`.
    Named,
    /// Only reached through `Machine::connect_hle`, such as an open file.
    Session,
}

pub struct Port<M: 'static> {
    pub name: &'static str,
    pub kind: PortKind,
    pub max_sessions: u32,
    /// Sorted by id.
    pub commands: &'static [Command<M>],
}

/// What Run-Ahead does with the module during a replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunAheadPolicy {
    /// Runs in replays although its output goes to the host.
    pub always_active: bool,
    /// Keeps host resources (sockets, open files) that a restored checkpoint does not contain.
    pub keeps_host_state: bool,
}

pub trait Module: State + Send + Sized + 'static {
    /// Name in the service table and in states.
    const NAME: &'static str;
    const PORTS: &'static [Port<Self>];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: false };

    /// `InstallInterfaces` up to the ports. Registers timing events, shared memory and hooks.
    fn create(m: &mut Machine) -> Self;
    fn connected(&mut self, _m: &mut Machine, _target: Target, _session: ObjId) {}
    fn closed(&mut self, _m: &mut Machine, _target: Target, _session: ObjId) {}
    /// Goes on with a request that slept.
    fn woken(&mut self, _m: &mut Machine, _request: &mut Request, _wake: Wake, _why: WakeReason) -> KResult {
        Ok(())
    }
    /// After every module of a state was loaded: opens files and sockets again.
    ///
    /// For a module with [`RunAheadPolicy::keeps_host_state`] also at each rollback of Run-Ahead, many times a second: it
    /// keeps a device that fits the loaded state already, and changes only what does not.
    fn loaded(&mut self, _m: &mut Machine) {}
}

impl<M: Module> DynModule for M {
    fn request(&mut self, m: &mut Machine, request: &mut Request) {
        let port = &M::PORTS[usize::from(request.target.port)];
        let id = request.command_id();
        let command = port.commands.binary_search_by_key(&id, |command| command.id).ok().map(|at| &port.commands[at]);
        let run = command.and_then(|command| command.run);
        request.note_command(m, command.map_or("", |command| command.name), run.is_some());
        let (Some(command), Some(run)) = (command, run) else {
            let name = command.map_or_else(|| format!("{:#08x}", request.words()[0]), |command| command.name.into());
            log::error!(target: "Service", "unknown / unimplemented {}", describe(&name, port.name, request));
            // TODO of the C++: a hack that ignores the error.
            return request.reply_ok();
        };
        log::trace!(target: "Service", "{}", describe(command.name, port.name, request));
        // Named "<service>::<function>" in detailed traces.
        let _trace = is_enabled(Level::Detail).then(|| trace_detail(&format!("{}::{}", port.name, command.name)));
        if let Err(code) = run(self, m, request) {
            request.reply(code, 1, 0);
        }
    }
    fn connected(&mut self, m: &mut Machine, target: Target, session: ObjId) {
        Module::connected(self, m, target, session);
    }
    fn closed(&mut self, m: &mut Machine, target: Target, session: ObjId) {
        Module::closed(self, m, target, session);
    }
    fn woken(&mut self, m: &mut Machine, request: &mut Request, wake: Wake, why: WakeReason) {
        if let Err(code) = Module::woken(self, m, request, wake, why) {
            request.reply(code, 1, 0);
        }
    }
    fn save(&self, w: &mut StateWriter<'_>) {
        State::save(self, w);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        State::load(self, r)
    }
    fn loaded(&mut self, m: &mut Machine) {
        Module::loaded(self, m);
    }
    fn run_ahead(&self) -> RunAheadPolicy {
        M::RUN_AHEAD
    }
}

/// A call for the log: names, header and parameters.
fn describe(function: &str, port: &str, request: &Request) -> String {
    let words = request.words();
    let (normal, translate) = (words[0] >> 6 & 0x3F, words[0] & 0x3F);
    let mut text = format!(
        "function '{function}': port='{port}' cmd_buf={{[0]={:#x} (0x{:04X}, {normal}, {translate})",
        words[0],
        request.command_id()
    );
    // A header can claim more words than there are.
    for (index, word) in words.iter().enumerate().skip(1).take((normal + translate) as usize) {
        text += &format!(", [{index}]={word:#x}");
    }
    text + "}"
}

/// A row of the service table (`service_module_map`).
pub struct ModuleEntry {
    pub name: &'static str,
    /// Title of the console's own module, for running that instead.
    pub title_id: u64,
    /// Empty if there is no HLE version.
    pub install: &'static [fn(&mut Machine) -> ModuleId],
    /// Better run from the console's own files when online play is on.
    pub online_recommended: bool,
}

/// Creates the module and registers its ports. For the table: `install::<Hid>`.
pub fn install<M: Module>(m: &mut Machine) -> ModuleId {
    let module = Box::new(M::create(m));
    let id = m.add_module::<M>(module);
    for (index, port) in M::PORTS.iter().enumerate() {
        if port.kind == PortKind::Session {
            continue;
        }
        let target = Target { module: id, port: index as u16, object: 0 };
        // The client port keeps the server's side alive.
        let (_, client) = m.kernel.create_port(port.max_sessions, port.name, Some(target));
        if port.kind == PortKind::Service {
            let result = m.register_service(port.name, client);
            assert!(result.is_ok(), "{} cannot be registered: {result:?}", port.name);
        } else {
            m.kernel.services.named_ports.entry(port.name.into()).or_insert(client);
        }
    }
    id
}

/// Names of services and named ports, with the client port of each.
#[derive(Default)]
pub struct ServiceRegistry {
    pub services: KRefMap,
    pub named_ports: KRefMap,
}

impl Machine {
    /// By a guest process as well. Calls [`crate::Hooks::service_registered`]; `srv:` cannot be reached from there while
    /// it handles `RegisterService` itself.
    pub fn register_service(&mut self, name: &str, client_port: KRef) -> KResult {
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(ERR_INVALID_NAME_SIZE);
        }
        if name.contains('\0') {
            return Err(ERR_NAME_CONTAINS_NUL);
        }
        let services = &mut self.kernel.services.services;
        if services.contains_key(name) {
            return Err(ERR_ALREADY_REGISTERED);
        }
        services.insert(name.into(), client_port);
        for hook in self.hooks.service_registered.clone() {
            hook(self, name);
        }
        Ok(())
    }
}
