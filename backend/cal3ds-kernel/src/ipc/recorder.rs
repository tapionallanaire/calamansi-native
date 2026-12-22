// SPDX-License-Identifier: GPL-3.0-or-later
//! Call log for the debugger (`ipc_debugger/recorder`). The C++ calls observers at each change of a record; here they
//! read [`IpcState::records`].

use super::{COMMAND_WORDS, ClientPort, ClientSession, Request, ServerSession, Words, extent};
use crate::Machine;
use crate::kernel::Kernel;
use crate::objects::Thread;
use crate::process::{CodeSet, Process};
use cal3ds_api::ObjId;
use cal3ds_common::host::ThreadWorker;

/// Most records that are kept. Half of them go when it is reached.
const MAX_RECORDS: usize = 8192;

#[derive(Default)]
pub struct IpcState {
    /// Off as a rule. A request that was sent before it was turned on is not recorded.
    pub recording: bool,
    /// In the order in which they were sent.
    pub records: Vec<IpcRecord>,
    last_id: u32,
    /// For `Lane::Files`, made at the first use.
    pub(super) files: Option<ThreadWorker>,
}

impl Drop for IpcState {
    /// The worker forgets what it did not start, and that may be a write to a save.
    fn drop(&mut self) {
        if let Some(files) = &self.files {
            files.wait_idle();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordStatus {
    /// Waits to be handled.
    #[default]
    Sent,
    Handling,
    /// Replied to.
    Handled,
    /// The module does not have the command; also after the reply.
    HleUnimplemented,
}

#[derive(Clone, Debug, Default)]
pub struct IpcRecord {
    pub id: u32,
    pub status: RecordStatus,
    /// Ids of the client, and names.
    pub process: u32,
    pub process_name: String,
    pub thread: u32,
    pub thread_name: String,
    pub client_session: String,
    pub server_session: String,
    /// Name of the client port. Empty for a session without one, such as a file.
    pub service: String,
    /// Of a module only.
    pub function: String,
    pub hle: bool,
    /// Ids of process and thread, unless a module is the server.
    pub server: Option<(u32, u32)>,
    /// As the client wrote it, and as the server got it.
    pub request: Vec<u32>,
    pub translated_request: Vec<u32>,
    /// As the server wrote it, and as the client got it.
    pub reply: Vec<u32>,
    pub translated_reply: Vec<u32>,
    open: bool,
}

fn used(cmd: &Words) -> Vec<u32> {
    cmd[..extent(cmd[0]).map_or(COMMAND_WORDS, |(_, end)| end)].to_vec()
}

impl Kernel {
    fn ids_of(&self, thread: ObjId) -> Option<(u32, u32)> {
        let thread = self.get::<Thread>(thread)?;
        Some((self.get::<Process>(thread.owner)?.id, thread.id))
    }
    /// The request that `thread` is waiting for.
    fn open_record(&mut self, thread: ObjId) -> Option<&mut IpcRecord> {
        if !self.ipc.recording {
            return None;
        }
        let id = self.get::<Thread>(thread)?.id;
        let record = self.ipc.records.iter_mut().rev().find(|record| record.open && record.thread == id);
        if record.is_none() {
            log::error!("No request is associated with thread {id}");
        }
        record
    }

    /// `RegisterRequest`
    pub(super) fn record_send(&mut self, session: ObjId, thread: ObjId) {
        if !self.ipc.recording {
            return;
        }
        let Some((process, thread_id)) = self.ids_of(thread) else { return };
        let Some(client) = self.get::<ClientSession>(session) else { return };
        let port = client.port.as_ref().and_then(|port| self.get::<ClientPort>(port.id()));
        let server = client.server.and_then(|server| self.get::<ServerSession>(server));
        let owner = self.get::<Thread>(thread).and_then(|thread| self.get::<Process>(thread.owner));
        let code = owner.and_then(|process| self.get::<CodeSet>(process.code_set.id()));
        let record = IpcRecord {
            id: self.ipc.last_id + 1,
            process,
            process_name: code.map(|code| code.name.clone()).unwrap_or_default(),
            thread: thread_id,
            thread_name: self.get::<Thread>(thread).map(|thread| thread.name.clone()).unwrap_or_default(),
            client_session: client.name.clone(),
            server_session: server.map(|server| server.name.clone()).unwrap_or_default(),
            service: port.map(|port| port.name.clone()).unwrap_or_default(),
            open: true,
            ..IpcRecord::default()
        };
        self.ipc.last_id += 1;
        let records = &mut self.ipc.records;
        // One of the same thread that never got its reply.
        if let Some(old) = records.iter_mut().rev().find(|record| record.open && record.thread == thread_id) {
            old.open = false;
        }
        if records.len() >= MAX_RECORDS {
            records.drain(..MAX_RECORDS / 2);
        }
        records.push(record);
    }
    /// `SetRequestInfo`. Without a `server` a module handles it.
    pub(super) fn record_request(&mut self, client: ObjId, server: Option<ObjId>, sent: &Words, translated: &Words) {
        if !self.ipc.recording {
            return;
        }
        let ids = server.and_then(|server| self.ids_of(server));
        let Some(record) = self.open_record(client) else { return };
        record.status = RecordStatus::Handling;
        record.hle = server.is_none();
        record.server = ids;
        record.request = used(sent);
        record.translated_request = used(translated);
    }
    /// `SetReplyInfo`
    pub(super) fn record_reply(&mut self, client: ObjId, sent: &Words, translated: &Words) {
        let Some(record) = self.open_record(client) else { return };
        if record.status != RecordStatus::HleUnimplemented {
            record.status = RecordStatus::Handled;
        }
        record.reply = used(sent);
        record.translated_reply = used(translated);
        record.open = false;
    }
}

impl Request {
    /// The framework calls this with the command it found, and `implemented` false if that has no handler. It is what
    /// the C++ has `GetFunctionName` and `ReportUnimplemented` for.
    pub fn note_command(&self, m: &mut Machine, name: &str, implemented: bool) {
        let Some(record) = m.kernel.open_record(self.thread) else { return };
        // A session without a port is a file or the like. The C++ does not find names for those.
        record.function = name.into();
        if !implemented {
            record.status = RecordStatus::HleUnimplemented;
        }
    }
}
