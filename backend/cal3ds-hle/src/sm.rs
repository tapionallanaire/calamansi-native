// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/sm (sm, srv). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-d-sm`: Service manager and srv: port (service directory, delayed handles, run-ahead service tracking).
//!
//! `srv:`: hands out sessions to services. The list of services is `Kernel::services`; this is the port to it, the
//! sessions that wait for a service, and what run-ahead has to carry over a rollback.

#[cfg(test)]
mod tests;

use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, State, StateError, StateReader,
    StateWriter,
};
use cal3ds_kernel::errors::MAX_CONNECTIONS_REACHED;
use cal3ds_kernel::framework::{
    Command, ERR_ALREADY_REGISTERED as ALREADY_REGISTERED, ERR_INVALID_NAME_SIZE as INVALID_NAME_SIZE,
    ERR_NAME_CONTAINS_NUL as NAME_CONTAINS_NUL, MAX_NAME, Module, ModuleId, Port, PortKind, RunAheadPolicy,
};
use cal3ds_kernel::ipc::{ClientPort, Request, ServerPort, ServerSession, Wake};
use cal3ds_kernel::machine::ShutdownRequest;
use cal3ds_kernel::{Machine, Target, WakeReason};
use std::collections::HashSet;

/// 0xD0406401
pub const SERVICE_NOT_REGISTERED: ResultCode =
    ResultCode::new(1, ErrorModule::SRV, ErrorSummary::WouldBlock, ErrorLevel::Temporary);

const MAX_PENDING_NOTIFICATIONS: i32 = 16;
/// The notification that turns the console off.
const POWER_OFF: u32 = 0x203;

/// Which modules a checkpoint of Run-Ahead has to hold, and what becomes of their devices when it is loaded.
///
/// A module that nobody has a session with is left out and stays as it is: its references to kernel objects are still
/// good after `Kernel::load` in `StateMode::RunAhead`. If the replay opens the first session to it, the replay is given up
/// (`Machine::connect`). So a checkpoint is `Kernel` and the modules that [`Self::checkpoint`] names, and to load it are
/// `before_restore`, the kernel, [`Self::modules`] in the same order, and `after_restore`; `drop_restore` if it failed.
///
/// A load goes into the live module, so a device never changes hands. What is left is to fit it to the loaded state,
/// for example to stop a microphone that was started after the checkpoint. That is `Module::loaded`, for modules with
/// `keeps_host_state`.
#[derive(Default)]
pub struct HostStateTransfer {
    checkpoints: [Vec<ModuleId>; Self::SLOTS],
    restoring: Vec<ModuleId>,
    /// With modules that the checkpoint does not hold.
    new_sessions: Vec<(Target, ObjId)>,
}

impl HostStateTransfer {
    pub const SLOTS: usize = 4;
    pub fn new() -> Self {
        Self::default()
    }
    /// The modules that the checkpoint has to hold.
    pub fn checkpoint(&mut self, m: &Machine, slot: usize) -> &[ModuleId] {
        let talked_to: HashSet<ModuleId> =
            m.kernel.all::<ServerSession>().filter_map(|(_, session)| Some(session.hle?.module)).collect();
        // Whoever has no service, like `err:f`, is always in it.
        let services = m.kernel.services.services.values();
        let ports = services.filter_map(|port| m.kernel.get::<ClientPort>(port.id()));
        let targets = ports.filter_map(|port| Some(m.kernel.get::<ServerPort>(port.server)?.hle?.module));
        let has_service: HashSet<ModuleId> = targets.collect();
        let is_used = |id: &ModuleId| talked_to.contains(id) || !has_service.contains(id);
        let modules = m.modules_by_id().filter(|(id, module)| module.run_ahead().always_active || is_used(id));
        let checkpoint = &mut self.checkpoints[slot % Self::SLOTS];
        checkpoint.clear();
        checkpoint.extend(modules.map(|(id, _)| id));
        checkpoint
    }
    /// Those that it holds.
    pub fn modules(&self, slot: usize) -> &[ModuleId] {
        &self.checkpoints[slot % Self::SLOTS]
    }
    pub fn before_restore(&mut self, m: &Machine, slot: usize) {
        self.restoring.clone_from(&self.checkpoints[slot % Self::SLOTS]);
        let sessions = m.kernel.all::<ServerSession>().filter_map(|(id, session)| Some((session.hle?, id)));
        self.new_sessions = sessions.filter(|(target, _)| !self.restoring.contains(&target.module)).collect();
    }
    /// Once per module, however many ports it has.
    pub fn after_restore(&mut self, m: &mut Machine) {
        // Nobody had a session with these at the checkpoint, so all are gone, and their numbers come again. What a module
        // keeps for one must not wait for the next.
        for (target, session) in self.new_sessions.drain(..) {
            m.with_dyn(target.module, |module, m| module.closed(m, target, session));
        }
        for id in self.restoring.drain(..) {
            m.with_dyn(id, |module, m| {
                if module.run_ahead().keeps_host_state {
                    module.loaded(m);
                }
            });
        }
    }
    pub fn drop_restore(&mut self) {
        self.restoring.clear();
        self.new_sessions.clear();
    }
}

/// Whether an empty or wrong service name is refused, as `srv:` does.
pub fn check_name(name: &[u8]) -> KResult {
    if name.is_empty() || name.len() > MAX_NAME {
        return Err(INVALID_NAME_SIZE);
    }
    if name.contains(&0) {
        return Err(NAME_CONTAINS_NUL);
    }
    Ok(())
}

/// The name as the registry has it. Names are bytes to the console, and different ones stay different.
fn text(name: &[u8]) -> String {
    name.iter().map(|&byte| char::from(byte)).collect()
}

/// The client port of a service.
fn port_of(m: &Machine, name: &[u8]) -> KResult<KRef> {
    check_name(name)?;
    m.kernel.services.services.get(&text(name)).cloned().ok_or(SERVICE_NOT_REGISTERED)
}

#[derive(Default)]
pub struct Sm {
    /// The last one that `EnableNotification` made. Nothing releases it.
    notifications: Option<KRef>,
    /// Services that threads wait for, and the event that wakes each. The C++ has one per name, so there the first of
    /// two threads that wait for the same service sleeps for ever.
    waiting: Vec<(String, KRef)>,
}
impl Module for Sm {
    const NAME: &'static str = "SM";
    const PORTS: &'static [Port<Self>] =
        &[Port { name: "srv:", kind: PortKind::Named, max_sessions: 64, commands: SRV }];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: false };

    fn create(m: &mut Machine) -> Self {
        // For a service that does not come through `RegisterService`: during that, this module cannot be reached.
        m.hooks.service_registered.push(|m, name| {
            m.with::<Self, _>(|sm, m| sm.wake(m, name));
        });
        Self::default()
    }
    /// The service that a `GetServiceHandle` waited for is there.
    fn woken(&mut self, m: &mut Machine, r: &mut Request, wake: Wake, _why: WakeReason) -> KResult {
        let port = port_of(m, &wake.data)?;
        connect(m, r, &port, &wake.data)
    }
}
impl State for Sm {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(SECTION, VERSION, |w| {
            w.object(self.notifications.as_ref());
            w.pod(&(self.waiting.len() as u32));
            for (name, event) in &self.waiting {
                w.text(name);
                w.object(Some(event));
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(SECTION, |r, version| {
            if version != VERSION {
                return Err(StateError::Version { found: version, want: VERSION });
            }
            let notifications = r.object()?;
            let waiting = (0..r.pod::<u32>()?).map(|_| {
                let name = r.text()?;
                Ok((name, r.object()?.ok_or(StateError::Invalid("a thread waits for a service without an event"))?))
            });
            Ok(Self { waiting: waiting.collect::<Result<_, _>>()?, notifications })
        })?;
        Ok(())
    }
}
const SECTION: [u8; 4] = *b"SRV ";
const VERSION: u16 = 1;

impl Sm {
    /// Only turning the console off does something; who subscribed is not told.
    ///
    /// Programs from the homebrew scene turn the console off with this. On the console NS subscribes to it, which would
    /// be the place for it once notifications work.
    pub fn publish(&mut self, m: &mut Machine, notification: u32) {
        if notification == POWER_OFF {
            m.ext.insert(ShutdownRequest);
        } else {
            log::warn!(target: "Service.SRV", "(STUBBED) notification {notification:#X} is published");
        }
    }
    /// Wakes the threads that wait for the service `name`.
    fn wake(&mut self, m: &mut Machine, name: &str) {
        for (_, event) in self.waiting.extract_if(.., |(wanted, _)| wanted == name) {
            m.signal(event.id());
        }
    }
}

/// Opens a session to a service and replies with it.
fn connect(m: &mut Machine, r: &mut Request, port: &KRef, name: &[u8]) -> KResult {
    let name = text(name);
    let session = m.connect(port.id()).inspect_err(|code| {
        if *code == MAX_CONNECTIONS_REACHED {
            // TODO of the C++: a caller that allows it waits until a session closes. The C++ leaves such a caller without
            // a reply, and ends the program if it had waited for the service before.
            log::warn!(target: "Service.SRV", "Service {name} has no session left");
        } else {
            log::error!(target: "Service.SRV", "Service {name} does not take a session: {code:?}");
        }
    })?;
    log::debug!(target: "Service.SRV", "Service {name}: session {:?}", session.id());
    r.reply(ResultCode::SUCCESS, 1, 2).move_object(session);
    Ok(())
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
    Command { id: 0x000B, name: "ReceiveNotification", run: Some(Sm::receive_notification) },
    Command { id: 0x000C, name: "PublishToSubscriber", run: Some(Sm::publish_to_subscriber) },
    Command { id: 0x000D, name: "PublishAndGetSubscriber", run: None },
    Command { id: 0x000E, name: "IsServiceRegistered", run: Some(Sm::is_service_registered) },
];

// Handlers of the table above.
impl Sm {
    fn register_client(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let pid = r.args().pid()?;
        log::warn!(target: "Service.SRV", "(STUBBED) RegisterClient of process {pid}");
        r.reply_ok();
        Ok(())
    }
    /// Replies with the semaphore that counts notifications.
    fn enable_notification(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.SRV", "(STUBBED) EnableNotification");
        let semaphore = m.kernel.create_semaphore(0, MAX_PENDING_NOTIFICATIONS, "SRV:Notification")?;
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&semaphore);
        self.notifications = Some(semaphore);
        Ok(())
    }
    /// Name, its length and the most sessions. Replies with the server's side of the port. A length above 8 counts as 8.
    fn register_service(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (name, len, max_sessions) = (args.raw::<[u8; MAX_NAME]>()?, args.raw::<u32>()?, args.raw::<u32>()?);
        let name = &name[..MAX_NAME.min(len as usize)];
        match port_of(m, name) {
            Err(SERVICE_NOT_REGISTERED) => {}
            taken => {
                let code = taken.err().unwrap_or(ALREADY_REGISTERED);
                log::error!(target: "Service.SRV", "Service {:?} cannot be registered: {code:?}", text(name));
                return Err(code);
            }
        }
        let name = text(name);
        let (server, client) = m.kernel.create_port(max_sessions, &name, None);
        m.register_service(&name, client)?;
        self.wake(m, &name);
        r.reply(ResultCode::SUCCESS, 1, 2).move_object(server);
        Ok(())
    }
    /// Name, its length and flags. Without bit 0 of the flags the caller waits until the service is there.
    ///
    /// TODO of the C++: whether the program may use the service.
    fn get_service_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (name, len, flags) = (args.raw::<[u8; MAX_NAME]>()?, args.raw::<u32>()?, args.raw::<u32>()?);
        let Some(name) = name.get(..len as usize) else {
            log::error!(target: "Service.SRV", "A service name of {len:#X} bytes is too long");
            return Err(INVALID_NAME_SIZE);
        };
        match port_of(m, name) {
            Ok(port) => connect(m, r, &port, name),
            Err(SERVICE_NOT_REGISTERED) if flags & 1 == 0 => {
                log::info!(target: "Service.SRV", "A thread waits for service {}", text(name));
                let event = r.sleep(m, "GetServiceHandle", None, Wake { tag: 0, data: name.to_vec() });
                self.waiting.push((text(name), event));
                Ok(())
            }
            Err(code) => {
                log::error!(target: "Service.SRV", "No session to service {:?}: {code:?}", text(name));
                Err(code)
            }
        }
    }
    fn subscribe(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.SRV", "(STUBBED) Subscribe to notification {:#X}", r.args().raw::<u32>()?);
        r.reply_ok();
        Ok(())
    }
    fn unsubscribe(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.SRV", "(STUBBED) Unsubscribe from notification {:#X}", r.args().raw::<u32>()?);
        r.reply_ok();
        Ok(())
    }
    /// The C++ does not have this one. 0 is no notification, and there never is one.
    fn receive_notification(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }
    /// Notification and flags (bit 0: only if it is not pending yet, bit 1: report errors), which have no effect.
    fn publish_to_subscriber(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let notification = r.args().raw()?;
        self.publish(m, notification);
        r.reply_ok();
        Ok(())
    }
    /// Name and its length. The C++ does not have this one: it replies without the answer, and the caller reads the
    /// second half of the name it sent.
    fn is_service_registered(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (name, len) = (args.raw::<[u8; MAX_NAME]>()?, args.raw::<u32>()?);
        let registered = match port_of(m, name.get(..len as usize).ok_or(INVALID_NAME_SIZE)?) {
            Err(SERVICE_NOT_REGISTERED) => false,
            port => port.map(|_| true)?,
        };
        r.reply(ResultCode::SUCCESS, 2, 0).flag(registered);
        Ok(())
    }
}
