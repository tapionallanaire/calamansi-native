// SPDX-License-Identifier: GPL-3.0-or-later
//! Ports and sessions (`client_port`, `server_port`, `client_session`, `server_session`, `session`). What happens when
//! one of them is freed is in `objects`.

use super::{MappedContext, Request};
use crate::Machine;
use crate::errors::{INVALID_HANDLE, MAX_CONNECTIONS_REACHED, NO_PENDING_SESSIONS, SESSION_CLOSED};
use crate::framework::Target;
use crate::kernel::Kernel;
use crate::objects::{Thread, ThreadStatus};
use cal3ds_api::{ErrorModule, KRef, KResult, ObjId, ResultCode};
use cal3ds_common::speculation;

/// What a request to a module costs its thread. Without it a thread that does nothing but such requests would keep one
/// of a lower priority from ever running.
///
/// Measured in a homebrew program: the average time of `SetLcdForceBlack` of `gsp::Gpu` on a New 3DS with system
/// version 11.6. The values vary much, and between models too.
const HLE_DELAY_NS: i64 = 39_000;

#[derive(Default)]
pub struct ServerPort {
    pub name: String,
    pub pending: Vec<KRef>,
    /// Set if a module serves it.
    pub hle: Option<Target>,
    pub waiters: Vec<ObjId>,
}
#[derive(Default)]
pub struct ClientPort {
    pub name: String,
    pub server: ObjId,
    pub max_sessions: u32,
    pub active_sessions: u32,
}
#[derive(Default)]
pub struct ClientSession {
    pub name: String,
    /// `None` once the server side is gone.
    pub server: Option<ObjId>,
    pub port: Option<KRef>,
}
#[derive(Default)]
pub struct ServerSession {
    pub name: String,
    pub client: Option<ObjId>,
    pub hle: Option<Target>,
    /// Threads with a request that is not received yet. The last one goes first.
    pub pending: Vec<ObjId>,
    pub handling: Option<ObjId>,
    pub mapped: Vec<MappedContext>,
    pub waiters: Vec<ObjId>,
}

impl Kernel {
    /// Server and client side.
    pub fn create_port(&mut self, max_sessions: u32, name: &str, hle: Option<Target>) -> (KRef, KRef) {
        let server = self.insert(ServerPort { name: format!("{name}_Server"), hle, ..ServerPort::default() });
        let name = format!("{name}_Client");
        let client = self.insert(ClientPort { name, server: server.id(), max_sessions, active_sessions: 0 });
        (server, client)
    }
    /// Server and client side.
    pub fn create_session(&mut self, name: &str, port: Option<KRef>, hle: Option<Target>) -> (KRef, KRef) {
        let server = self.insert(ServerSession { name: format!("{name}_Server"), hle, ..ServerSession::default() });
        let name = format!("{name}_Client");
        let client = self.insert(ClientSession { name, server: Some(server.id()), port });
        if let Some(session) = self.get_mut::<ServerSession>(server.id()) {
            session.client = Some(client.id());
        }
        (server, client)
    }
    /// `svcAcceptSession`: a server session that nobody took yet, the last one first.
    pub fn accept(&mut self, server_port: ObjId) -> KResult<KRef> {
        self.get_mut::<ServerPort>(server_port).ok_or(INVALID_HANDLE)?.pending.pop().ok_or(NO_PENDING_SESSIONS)
    }
}

impl Machine {
    /// Connects to a client port. `MAX_CONNECTIONS_REACHED` when it is full. Does not wait for the server to accept.
    pub fn connect(&mut self, client_port: ObjId) -> KResult<KRef> {
        let reference = self.kernel.strong(client_port).ok_or(INVALID_HANDLE)?;
        let port = self.kernel.get_mut::<ClientPort>(client_port).ok_or(INVALID_HANDLE)?;
        if port.active_sessions >= port.max_sessions {
            return Err(MAX_CONNECTIONS_REACHED);
        }
        if port.active_sessions == 0 {
            // The checkpoint of Run-Ahead may have left out a service that nobody used. The next one has it.
            speculation::note_abort();
        }
        port.active_sessions += 1;
        let server_port = port.server;
        let served = self.kernel.get::<ServerPort>(server_port).map(|port| (port.name.clone(), port.hle));
        let (name, hle) = served.unwrap_or_default();
        let (server, client) = self.kernel.create_session(&name, Some(reference), hle);
        if let Some(target) = hle {
            self.tell_connected(target, server.id());
        } else if let Some(port) = self.kernel.get_mut::<ServerPort>(server_port) {
            port.pending.push(server);
        }
        self.kernel.wake_waiters(&mut self.timing, server_port);
        Ok(client)
    }
    /// A client session to a module's object, such as an open file. The caller sends it to the game.
    ///
    /// A module that opens one to itself does not get `Module::connected`, because it is on the stack: it finds the
    /// server's side, the key of its data, in [`ClientSession::server`].
    pub fn connect_hle(&mut self, target: Target) -> KRef {
        let name = self.module_name(target.module);
        let (server, client) = self.kernel.create_session(name, None, Some(target));
        self.tell_connected(target, server.id());
        client
    }
    fn tell_connected(&mut self, target: Target, session: ObjId) {
        self.with_dyn(target.module, |module, m| module.connected(m, target, session));
    }

    /// `svcSendSyncRequest`: runs the module at once, or wakes the server and puts the thread to sleep.
    pub fn send_sync_request(&mut self, client_session: ObjId, thread: ObjId) -> KResult {
        let client = self.kernel.get::<ClientSession>(client_session).ok_or(INVALID_HANDLE)?;
        let id = client.server.ok_or(SESSION_CLOSED)?;
        let hle = self.kernel.get::<ServerSession>(id).ok_or(SESSION_CLOSED)?.hle;
        self.kernel.record_send(client_session, thread);
        let Some(target) = hle else {
            if let Some(server) = self.kernel.get_mut::<ServerSession>(id) {
                server.pending.push(thread);
            }
            // `svcReplyAndReceive` of the server wakes it.
            self.kernel.sleep_thread(&mut self.timing, thread, ThreadStatus::WaitIpc, None);
            self.kernel.wake_waiters(&mut self.timing, id);
            return Ok(());
        };

        let mut request = Request::from_guest(self, id, thread, target)?;
        if self.with_dyn(target.module, |module, m| module.request(m, &mut request)).is_none() {
            log::error!("No module takes command {:#010X}", request.words()[0]);
            request.reply(ResultCode::unimplemented(ErrorModule::OS), 1, 0);
        }
        if request.is_pending() {
            // The reply is written when it wakes. It may have done so already, but `deliver_wakes` comes after this.
            let is_async = request.finish.is_some();
            if let Some(thread) = self.kernel.get_mut::<Thread>(thread).filter(|t| t.status != ThreadStatus::Dead) {
                thread.request = Some(Box::new(request));
                self.kernel.async_pending += u32::from(is_async);
            }
            return Ok(());
        }
        // The command may have ended the thread.
        if self.kernel.get::<Thread>(thread).is_some_and(|thread| thread.status == ThreadStatus::Running) {
            let result = request.write_back(self);
            self.kernel.sleep_thread(&mut self.timing, thread, ThreadStatus::WaitIpc, Some(HLE_DELAY_NS));
            result?;
        }
        Ok(())
    }

    /// Frees dead objects and tells modules of closed sessions. After service calls and at VBlank.
    pub fn collect(&mut self) {
        loop {
            let closed = self.kernel.collect(&mut self.timing);
            if closed.is_empty() {
                return;
            }
            // Each may let go of more.
            for (target, session) in closed {
                self.with_dyn(target.module, |module, m| module.closed(m, target, session));
            }
        }
    }
}
