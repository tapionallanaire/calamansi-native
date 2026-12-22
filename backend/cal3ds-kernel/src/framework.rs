// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! How a service plugs in. One [`Module`] stands for a C++ `Module` with all its `Interface` classes;
//! those become its [`Port`]s, which share the module by `&mut self`.

use crate::ipc::{Request, Wake};
use crate::machine::DynModule;
use crate::objects::WakeReason;
use crate::{KRefMap, Machine};
use cal3ds_api::{KRef, KResult, ObjId, State, StateError, StateReader, StateWriter};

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
    fn loaded(&mut self, _m: &mut Machine) {}
}

impl<M: Module> DynModule for M {
    fn request(&mut self, m: &mut Machine, request: &mut Request) {
        todo!("svc-a-framework")
    }
    fn connected(&mut self, m: &mut Machine, target: Target, session: ObjId) {
        Module::connected(self, m, target, session);
    }
    fn closed(&mut self, m: &mut Machine, target: Target, session: ObjId) {
        Module::closed(self, m, target, session);
    }
    fn woken(&mut self, m: &mut Machine, request: &mut Request, wake: Wake, why: WakeReason) {
        todo!("svc-a-framework")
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
    todo!("svc-a-framework")
}

/// Names of services and named ports, with the client port of each.
#[derive(Default)]
pub struct ServiceRegistry {
    pub services: KRefMap,
    pub named_ports: KRefMap,
}

impl Machine {
    /// By a guest process as well. `ERR_ALREADY_REGISTERED` and the like are `srv:`'s results.
    pub fn register_service(&mut self, name: &str, client_port: KRef) -> KResult {
        todo!("svc-a-framework")
    }
}
