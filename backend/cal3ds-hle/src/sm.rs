// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-sm`: Service manager and srv: port (service directory, delayed handles, run-ahead service tracking).
//!
//! `srv:`: hands out sessions to services. The list of services is `Kernel::services`; this is the port to it, the
//! sessions that wait for a service, and what run-ahead has to carry over a rollback.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

/// Run-ahead rolls the guest back by loading a checkpoint. Modules with `keeps_host_state` then take their devices
/// back from the instance that was running: call `before_restore`, load, and call `after_restore`. A failed load
/// calls `drop_restore`.
pub struct HostStateTransfer {
    _private: (),
}

impl HostStateTransfer {
    pub const SLOTS: usize = 4;
    pub fn new() -> Self {
        todo!("svc-d-sm")
    }
    /// Notes the modules a checkpoint holds.
    pub fn checkpoint(&mut self, m: &Machine, slot: usize) {
        todo!("svc-d-sm")
    }
    pub fn before_restore(&mut self, m: &mut Machine, slot: usize) {
        todo!("svc-d-sm")
    }
    pub fn after_restore(&mut self, m: &mut Machine) {
        todo!("svc-d-sm")
    }
    pub fn drop_restore(&mut self) {
        todo!("svc-d-sm")
    }
}

impl Default for HostStateTransfer {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether an empty or wrong service name is refused, as `srv:` does.
pub fn check_name(name: &[u8]) -> KResult {
    todo!("svc-d-sm")
}

pub struct Sm {
    _private: (),
}
impl Module for Sm {
    const NAME: &'static str = "SM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "srv:", kind: PortKind::Named, max_sessions: 64, commands: SRV },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-d-sm")
    }
}
impl State for Sm {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-d-sm")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-d-sm")
    }
}
impl Sm {
    pub fn publish(&mut self, m: &mut Machine, notification: u32) {
        todo!("svc-d-sm")
    }
}

static SRV: &[Command<Sm>] = &[
    Command { id: 0x0001, name: "RegisterClient", run: Some(Sm::register_client) },
    Command { id: 0x0002, name: "EnableNotification", run: Some(Sm::enable_notification) },
    Command { id: 0x0003, name: "RegisterService", run: Some(Sm::register_service) },
    Command { id: 0x0004, name: "UnregisterService", run: None },
    Command { id: 0x0005, name: "GetServiceHandle", run: Some(Sm::get_service_handle) },
    Command { id: 0x0006, name: "RegisterPort", run: None },
    Command { id: 0x0007, name: "UnregisterPort", run: None },
    Command { id: 0x0008, name: "GetPort", run: None },
    Command { id: 0x0009, name: "Subscribe", run: Some(Sm::subscribe) },
    Command { id: 0x000A, name: "Unsubscribe", run: Some(Sm::unsubscribe) },
    Command { id: 0x000B, name: "ReceiveNotification", run: None },
    Command { id: 0x000C, name: "PublishToSubscriber", run: Some(Sm::publish_to_subscriber) },
    Command { id: 0x000D, name: "PublishAndGetSubscriber", run: None },
    Command { id: 0x000E, name: "IsServiceRegistered", run: None },
];

// Handlers of the tables above.
impl Sm {
    fn register_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
    fn enable_notification(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
    fn register_service(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
    fn get_service_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
    fn subscribe(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
    fn unsubscribe(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
    fn publish_to_subscriber(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-d-sm")
    }
}
