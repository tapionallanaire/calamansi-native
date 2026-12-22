// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cecd. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-cecd`: CECD (StreetPass).
//!
//! `cecd:u`, `cecd:s` and `cecd:ndm`: StreetPass. The boxes of the titles are files, and nobody is ever met.

mod boxes;
#[cfg(test)]
mod tests;

use crate::cfg::Cfg;
use boxes::{Boxes, MessageHeader, PathType, header_of};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, State, StateError,
    StateReader, StateWriter, code_of,
};
use cal3ds_common::{bit_fields, speculation};
use cal3ds_fs::archive::{ArchiveFile, Mode};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, Target};
use cal3ds_kernel::ipc::{MappedBuffer, Request};
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::process::{CodeSet, Process};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::ops::Range;

/// 0xC8810BEF
const NO_DATA: ResultCode = cec_error(ErrorDescription::NoData, ErrorSummary::NotFound, ErrorLevel::Status);
/// 0xC8810BEA
const NOT_AUTHORIZED: ResultCode =
    cec_error(ErrorDescription::NotAuthorized, ErrorSummary::NotFound, ErrorLevel::Status);
/// A message whose header names more than there is. The C++ writes out of bounds; what the console says is not known.
const BAD_MESSAGE: ResultCode =
    cec_error(ErrorDescription::InvalidSize, ErrorSummary::InvalidArgument, ErrorLevel::Permanent);

const fn cec_error(description: ErrorDescription, summary: ErrorSummary, level: ErrorLevel) -> ResultCode {
    ResultCode::new(description as u32, ErrorModule::CEC, summary, level)
}

const READ: Mode = Mode(1);
const CREATE: Mode = Mode(2 | 4);
const READ_CREATE: Mode = Mode(1 | 2 | 4);

/// `CecdState::NdmStatusIdle`
const NDM_STATUS_IDLE: u32 = 1;
const HMAC_SIZE: usize = 0x20;

bit_fields! {
    /// `CecOpenMode`
    pub struct OpenMode: u32 {
        /// Delete?
        unknown, set_unknown: 0, 1;
        read, set_read: 1, 1;
        write, set_write: 2, 1;
        create, set_create: 3, 1;
        /// The file is put in order before it is written. Maybe the console checks a signature.
        check, set_check: 4, 1;
        unknown_flag, set_unknown_flag: 30, 1;
    }
}

/// `CecCommand`
static CEC_COMMANDS: [&str; 22] = [
    "None",
    "Start",
    "ResetStart",
    "ReadyScan",
    "ReadyScanWait",
    "StartScan",
    "Rescan",
    "NdmResume",
    "NdmSuspend",
    "NdmSuspendImmediate",
    "StopWait",
    "Stop",
    "StopForce",
    "StopForceWait",
    "ResetFilter",
    "DaemonStop",
    "DaemonStart",
    "Exit",
    "OverBoss",
    "OverBossForce",
    "OverBossForceWait",
    "End",
];
fn command_name(command: u32) -> &'static str {
    CEC_COMMANDS.get(command as usize).copied().unwrap_or("Unknown")
}

/// `SessionData`: what `Open` leaves for the `Read` or `Write` after it.
struct Session {
    program_id: u32,
    path_type: PathType,
    open_mode: OpenMode,
    /// `None` for a directory, and once it was read or written, which closes it.
    file: Option<Box<dyn ArchiveFile>>,
}

pub struct Cecd {
    boxes: Boxes,
    sessions: BTreeMap<ObjId, Session>,
    info_event: KRef,
    info_sys_event: KRef,
    change_state_event: KRef,
}
impl Module for Cecd {
    const NAME: &'static str = "CECD";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "cecd:ndm", kind: PortKind::Service, max_sessions: 10, commands: CECD_NDM },
        Port { name: "cecd:s", kind: PortKind::Service, max_sessions: 10, commands: CECD_S },
        Port { name: "cecd:u", kind: PortKind::Service, max_sessions: 10, commands: CECD_U },
    ];

    fn create(m: &mut Machine) -> Self {
        let mut event = |name| m.kernel.create_event(Reset::OneShot, name);
        let info_event = event("CECD::cecinfo_event");
        let info_sys_event = event("CECD::cecinfosys_event");
        let change_state_event = event("CECD::change_state_event");
        Self { boxes: Boxes::open(&m.dirs), sessions: BTreeMap::new(), info_event, info_sys_event, change_state_event }
    }
    fn closed(&mut self, _m: &mut Machine, _target: Target, session: ObjId) {
        if let Some(file) = self.sessions.remove(&session).and_then(|session| session.file) {
            file.close();
        }
    }
}
impl State for Cecd {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"CECD", 1, |w| {
            for event in [&self.info_event, &self.info_sys_event, &self.change_state_event] {
                w.object(Some(event));
            }
            w.pod(&(self.sessions.len() as u32));
            for (id, session) in &self.sessions {
                w.pod(id);
                w.pod(&[session.program_id, session.path_type.0, session.open_mode.0]);
                w.flag(session.file.is_some());
                if let Some(file) = &session.file {
                    w.section(*b"FILE", 1, |w| file.save(w));
                }
            }
        });
    }
    /// The boxes stay as they are, like all files of the user.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"CECD", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let mut event = || r.object()?.ok_or(StateError::Invalid("cecd has no event"));
            (self.info_event, self.info_sys_event, self.change_state_event) = (event()?, event()?, event()?);
            let mut sessions = BTreeMap::new();
            for _ in 0..r.pod::<u32>()? {
                let id: ObjId = r.pod()?;
                let [program_id, path_type, open_mode] = r.pod()?;
                let path_type = PathType(path_type);
                let mut file = None;
                if r.flag()? {
                    // Run-Ahead comes back to the file that is open already.
                    let same = |old: &Session| (old.program_id, old.path_type) == (program_id, path_type);
                    let open = self.sessions.remove(&id).filter(same).and_then(|old| old.file);
                    file = open.or_else(|| {
                        let reopened = self.boxes.open_file(&path_type.path(program_id), Mode(1 | 2));
                        reopened
                            .inspect_err(|_| log::error!(target: "Service.CECD", "A file of the state is gone"))
                            .ok()
                    });
                    r.section(*b"FILE", |r, _| file.as_mut().map_or(Ok(()), |file| file.load(r)))?;
                }
                sessions.insert(id, Session { program_id, path_type, open_mode: OpenMode(open_mode), file });
            }
            self.sessions = sessions;
            Ok(())
        })
    }
}

/// The first `size` bytes. A command that asks for more than its buffer has ends the C++.
fn take(buffer: &MappedBuffer, size: u32) -> KResult<Vec<u8>> {
    check_size(buffer, size)?;
    let mut data = vec![0; size as usize];
    if size != 0 {
        buffer.read(0, &mut data)?;
    }
    Ok(data)
}
fn check_size(buffer: &MappedBuffer, size: u32) -> KResult {
    if size > buffer.len() {
        log::error!(target: "Service.CECD", "{size:#x} bytes are not in a buffer of {:#x}", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    Ok(())
}
/// Reads the start of a file, closes it and fills `size` bytes of the buffer, with zeros behind the end of the file.
fn give(file: &dyn ArchiveFile, buffer: &MappedBuffer, size: u32) -> KResult<(Vec<u8>, u32)> {
    check_size(buffer, size)?;
    let mut data = vec![0; size as usize];
    let read = file.read(0, &mut data);
    file.close();
    let read = read?;
    if size != 0 {
        buffer.write(0, &data)?;
    }
    Ok((data, read as u32))
}

fn log_message(data: &[u8]) {
    log::debug!(target: "Service.CECD", "{:x?}", header_of::<MessageHeader>(data));
}
/// Where a message has its body and the HMAC of it. `None` if that is not all in `data`.
fn signed_parts(data: &[u8]) -> Option<(Range<usize>, Range<usize>)> {
    let header: MessageHeader = header_of(data);
    let start = header.header_size as usize;
    let end = start.checked_add(header.body_size as usize)?;
    let hmac_end = end.checked_add(HMAC_SIZE)?;
    (hmac_end <= data.len()).then_some((start..end, end..hmac_end))
}
fn hmac_of(key: &MappedBuffer, body: &[u8]) -> KResult<Hmac<Sha256>> {
    let mut hmac = Hmac::<Sha256>::new_from_slice(&take(key, HMAC_SIZE as u32)?).expect("HMAC takes any key");
    hmac.update(body);
    Ok(hmac)
}

/// The file of a message. The size of the id is 8 in every program.
fn message_path(program_id: u32, is_outbox: bool, id: &MappedBuffer, id_size: u32) -> KResult<String> {
    let folder = if is_outbox { PathType::OUTBOX_DIR } else { PathType::INBOX_DIR };
    Ok(folder.message(program_id, &take(id, id_size)?))
}

/// Run-Ahead goes back if the frame changes files, and the real one does it.
fn real_frame() -> KResult {
    speculation::note_abort();
    if speculation::is_active() { Err(NO_DATA) } else { Ok(()) }
}

static CECD_NDM: &[Command<Cecd>] = &[
    Command { id: 0x0001, name: "Initialize", run: None },
    Command { id: 0x0002, name: "Deinitialize", run: None },
    Command { id: 0x0003, name: "ResumeDaemon", run: None },
    Command { id: 0x0004, name: "SuspendDaemon", run: None },
];

static CECD_S: &[Command<Cecd>] = &[
    Command { id: 0x0001, name: "Open", run: Some(Cecd::open) },
    Command { id: 0x0002, name: "Read", run: Some(Cecd::read) },
    Command { id: 0x0003, name: "ReadMessage", run: Some(Cecd::read_message) },
    Command { id: 0x0004, name: "ReadMessageWithHMAC", run: Some(Cecd::read_message_with_hmac) },
    Command { id: 0x0005, name: "Write", run: Some(Cecd::write) },
    Command { id: 0x0006, name: "WriteMessage", run: Some(Cecd::write_message) },
    Command { id: 0x0007, name: "WriteMessageWithHMAC", run: Some(Cecd::write_message_with_hmac) },
    Command { id: 0x0008, name: "Delete", run: Some(Cecd::delete) },
    Command { id: 0x0009, name: "SetData", run: Some(Cecd::set_data) },
    Command { id: 0x000A, name: "ReadData", run: Some(Cecd::read_data) },
    Command { id: 0x000B, name: "Start", run: Some(Cecd::start) },
    Command { id: 0x000C, name: "Stop", run: Some(Cecd::stop) },
    Command { id: 0x000D, name: "GetCecInfoBuffer", run: Some(Cecd::get_cec_info_buffer) },
    Command { id: 0x000E, name: "GetCecdState", run: Some(Cecd::get_cecd_state) },
    Command { id: 0x000F, name: "GetCecInfoEventHandle", run: Some(Cecd::get_cec_info_event_handle) },
    Command { id: 0x0010, name: "GetChangeStateEventHandle", run: Some(Cecd::get_change_state_event_handle) },
    Command { id: 0x0011, name: "OpenAndWrite", run: Some(Cecd::open_and_write) },
    Command { id: 0x0012, name: "OpenAndRead", run: Some(Cecd::open_and_read) },
    Command { id: 0x001E, name: "GetEventLog", run: None },
    Command { id: 0x001F, name: "GetEventLogStart", run: None },
    Command { id: 0x0402, name: "GetCecInfoEventHandleSys", run: Some(Cecd::get_cec_info_event_handle_sys) },
];

static CECD_U: &[Command<Cecd>] = &[
    Command { id: 0x0001, name: "Open", run: Some(Cecd::open) },
    Command { id: 0x0002, name: "Read", run: Some(Cecd::read) },
    Command { id: 0x0003, name: "ReadMessage", run: Some(Cecd::read_message) },
    Command { id: 0x0004, name: "ReadMessageWithHMAC", run: Some(Cecd::read_message_with_hmac) },
    Command { id: 0x0005, name: "Write", run: Some(Cecd::write) },
    Command { id: 0x0006, name: "WriteMessage", run: Some(Cecd::write_message) },
    Command { id: 0x0007, name: "WriteMessageWithHMAC", run: Some(Cecd::write_message_with_hmac) },
    Command { id: 0x0008, name: "Delete", run: Some(Cecd::delete) },
    Command { id: 0x0009, name: "SetData", run: Some(Cecd::set_data) },
    Command { id: 0x000A, name: "ReadData", run: Some(Cecd::read_data) },
    Command { id: 0x000B, name: "Start", run: Some(Cecd::start) },
    Command { id: 0x000C, name: "Stop", run: Some(Cecd::stop) },
    Command { id: 0x000D, name: "GetCecInfoBuffer", run: Some(Cecd::get_cec_info_buffer) },
    Command { id: 0x000E, name: "GetCecdState", run: Some(Cecd::get_cecd_state) },
    Command { id: 0x000F, name: "GetCecInfoEventHandle", run: Some(Cecd::get_cec_info_event_handle) },
    Command { id: 0x0010, name: "GetChangeStateEventHandle", run: Some(Cecd::get_change_state_event_handle) },
    Command { id: 0x0011, name: "OpenAndWrite", run: Some(Cecd::open_and_write) },
    Command { id: 0x0012, name: "OpenAndRead", run: Some(Cecd::open_and_read) },
    Command { id: 0x001E, name: "GetEventLog", run: None },
    Command { id: 0x001F, name: "GetEventLogStart", run: None },
];

impl Cecd {
    fn open(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, path_type) = (args.raw()?, PathType(args.raw()?));
        let open_mode = OpenMode(args.raw()?);
        args.pid()?;
        let path = path_type.path(program_id);
        log::debug!(target: "Service.CECD", "Open {path}, mode {open_mode:?}");

        let mut session = Session { program_id, path_type, open_mode, file: None };
        let (code, size) = if path_type.is_directory() {
            match self.boxes.entries(&path, 32) {
                // A bit more than the 24 boxes there can be.
                Ok(entries) => (ResultCode::SUCCESS, entries.len() as u32),
                Err(_) if open_mode.create() != 0 => {
                    real_frame()?;
                    let _ = self.boxes.create_directory(&path);
                    (ResultCode::SUCCESS, 0)
                }
                Err(_) => (NO_DATA, 0),
            }
        } else {
            // Made if it is not there, whatever the mode says. Run-Ahead goes on if that changes nothing: a rollback opens
            // the file of its checkpoint again.
            let changes_nothing = speculation::is_active()
                && path_type != PathType::MBOX_PROGRAM_ID
                && self.boxes.open_file(&path, Mode(1 | 2)).is_ok();
            if !changes_nothing {
                real_frame()?;
            }
            match self.boxes.open_file(&path, READ_CREATE) {
                Ok(file) => {
                    let size = file.size() as u32;
                    if path_type == PathType::MBOX_PROGRAM_ID {
                        let code = m.kernel.get::<Process>(r.process).map(|process| process.code_set.id());
                        let code = code.and_then(|code| m.kernel.get::<CodeSet>(code));
                        let title_id = code.map_or(0, |code| code.program_id);
                        let written = file.write(0, &title_id.to_le_bytes(), true, false);
                        file.close();
                        written?;
                    } else {
                        session.file = Some(file);
                    }
                    (ResultCode::SUCCESS, size)
                }
                Err(_) => (NO_DATA, 0),
            }
        };
        // A file that was open before closes itself.
        self.sessions.insert(r.session, session);
        r.reply(code, 2, 0).raw(size);
        Ok(())
    }

    fn read(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size = args.raw()?;
        let buffer = args.mapped()?;
        let session = self.sessions.get_mut(&r.session).ok_or(NO_DATA)?;
        log::debug!(target: "Service.CECD", "Read {}, {size:#x} bytes", session.path_type.path(session.program_id));
        if session.path_type.is_directory() {
            r.reply(NOT_AUTHORIZED, 2, 2).raw(0u32).mapped(&buffer);
            return Ok(());
        }
        // The C++ ends the program if the file was read before, or never opened.
        let file = session.file.take().ok_or(NO_DATA)?;
        let (_, read) = give(&*file, &buffer, size)?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(read).mapped(&buffer);
        Ok(())
    }

    /// Copies a message to the program. `None` if it is not there.
    fn give_message(&self, path: &str, buffer: &MappedBuffer, size: u32) -> KResult<Option<(Vec<u8>, u32)>> {
        log::debug!(target: "Service.CECD", "Read {path}, {size:#x} bytes");
        let Ok(file) = self.boxes.open_file(path, READ) else { return Ok(None) };
        let message = give(&*file, buffer, size)?;
        log_message(&message.0);
        Ok(Some(message))
    }

    fn read_message(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, is_outbox) = (args.raw()?, args.flag()?);
        let (id_size, size) = (args.raw()?, args.raw()?);
        let (id, buffer) = (args.mapped()?, args.mapped()?);
        let path = message_path(program_id, is_outbox, &id, id_size)?;
        let (code, read) = match self.give_message(&path, &buffer, size)? {
            Some((_, read)) => (ResultCode::SUCCESS, read),
            None => (NO_DATA, 0),
        };
        r.reply(code, 2, 4).raw(read).mapped(&id).mapped(&buffer);
        Ok(())
    }
    fn read_message_with_hmac(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, is_outbox) = (args.raw()?, args.flag()?);
        let (id_size, size) = (args.raw()?, args.raw()?);
        let (id, key, buffer) = (args.mapped()?, args.mapped()?, args.mapped()?);
        let path = message_path(program_id, is_outbox, &id, id_size)?;
        let (code, read) = match self.give_message(&path, &buffer, size)? {
            Some((data, read)) => {
                // Only for the log: the program gets a message that is not genuine all the same.
                let is_genuine = match signed_parts(&data) {
                    Some((body, hmac)) => hmac_of(&key, &data[body])?.verify_slice(&data[hmac]).is_ok(),
                    None => false,
                };
                let outcome = if is_genuine { "succeeded" } else { "failed" };
                log::debug!(target: "Service.CECD", "Verification {outcome}");
                (ResultCode::SUCCESS, read)
            }
            None => (NO_DATA, 0),
        };
        r.reply(code, 2, 6).raw(read).mapped(&id).mapped(&key).mapped(&buffer);
        Ok(())
    }

    fn write(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size = args.raw()?;
        let buffer = args.mapped()?;
        let session = self.sessions.get_mut(&r.session).ok_or(NO_DATA)?;
        let Session { program_id, path_type, open_mode, .. } = *session;
        log::debug!(target: "Service.CECD", "Write {}, {size:#x} bytes", path_type.path(program_id));
        if path_type.is_directory() {
            r.reply(NOT_AUTHORIZED, 1, 2).mapped(&buffer);
            return Ok(());
        }
        real_frame()?;
        let mut data = take(&buffer, size)?;
        let file = session.file.take().ok_or(NO_DATA)?;
        if open_mode.check() != 0 {
            self.boxes.put_in_order(path_type, program_id, &mut data);
        }
        Boxes::replace(&*file, &data)?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
        Ok(())
    }

    /// What was behind a shorter message stays in the file. Success, or that the title has no such box.
    fn store_message(&self, path: &str, data: &[u8]) -> KResult<ResultCode> {
        log::debug!(target: "Service.CECD", "Write {path}, {:#x} bytes", data.len());
        log_message(data);
        real_frame()?;
        let Ok(file) = self.boxes.open_file(path, CREATE) else { return Ok(NO_DATA) };
        let written = file.write(0, data, true, false);
        file.close();
        written.map(|_| ResultCode::SUCCESS)
    }
    fn write_message(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, is_outbox) = (args.raw()?, args.flag()?);
        let (id_size, size) = (args.raw()?, args.raw()?);
        let (buffer, id) = (args.mapped()?, args.mapped()?);
        let path = message_path(program_id, is_outbox, &id, id_size)?;
        let code = self.store_message(&path, &take(&buffer, size)?)?;
        r.reply(code, 1, 4).mapped(&buffer).mapped(&id);
        Ok(())
    }
    fn write_message_with_hmac(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, is_outbox) = (args.raw()?, args.flag()?);
        let (id_size, size) = (args.raw()?, args.raw()?);
        let (buffer, key, id) = (args.mapped()?, args.mapped()?, args.mapped()?);
        let path = message_path(program_id, is_outbox, &id, id_size)?;
        let mut data = take(&buffer, size)?;
        let Some((body, hmac)) = signed_parts(&data) else {
            log::error!(target: "Service.CECD", "The parts of a message are not in its {size:#x} bytes");
            log_message(&data);
            return Err(BAD_MESSAGE);
        };
        let digest = hmac_of(&key, &data[body])?.finalize().into_bytes();
        data[hmac].copy_from_slice(&digest);
        let code = self.store_message(&path, &data)?;
        r.reply(code, 1, 6).mapped(&buffer).mapped(&key).mapped(&id);
        Ok(())
    }

    fn delete(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, path_type) = (args.raw()?, PathType(args.raw()?));
        let (is_outbox, id_size) = (args.flag()?, args.raw()?);
        let id = args.mapped()?;
        real_frame()?;
        let deleted = if path_type.is_directory() {
            self.boxes.delete_directory(&path_type.path(program_id))
        } else if id_size == 0 {
            self.boxes.delete_file(&path_type.path(program_id))
        } else {
            self.boxes.delete_file(&message_path(program_id, is_outbox, &id, id_size)?)
        };
        log::debug!(
            target: "Service.CECD",
            "Delete {}, outbox {is_outbox}, id of {id_size:#x} bytes: {deleted:?}",
            path_type.path(program_id)
        );
        r.reply(code_of(&deleted), 1, 2).mapped(&id);
        Ok(())
    }

    fn set_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, size, option) = (args.raw()?, args.raw()?, args.raw::<u32>()?);
        let buffer = args.mapped()?;
        let result = match (option, size) {
            // With nothing handed over the service makes the index of the title's outbox anew. A program asks for that
            // when it opens the index and finds it empty, or not in order (no 'gg', or a count that does not go with the
            // file's size), and then opens it again: the SDK's reader of the index does so by calling itself. Answered
            // with success and no index made, that never ended. (Ridge Racer 3D on "New Game", the first time it makes
            // its StreetPass box: 570 rounds, each one deeper, until the main thread's 24 KiB of stack were used up and
            // the game went down with a fatal error.)
            (0, 0) => {
                real_frame()?;
                self.boxes.rebuild_outbox_index(program_id).ok_or(NO_DATA)
            }
            // The buffer is the index. The program does not hear of a failure.
            (2, 1..) => {
                real_frame()?;
                let mut data = take(&buffer, size)?;
                if let Ok(file) = self.boxes.open_file(&PathType::OUTBOX_INDEX.path(program_id), CREATE) {
                    self.boxes.put_in_order(PathType::OUTBOX_INDEX, program_id, &mut data);
                    let _ = Boxes::replace(&*file, &data);
                }
                Ok(())
            }
            _ => Ok(()),
        };
        log::debug!(target: "Service.CECD", "SetData {program_id:08x}, option {option}, {size:#x} bytes: {result:?}");
        r.reply(code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }

    fn read_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, info_type) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let _parameter_size: u32 = args.raw()?;
        let (parameter, buffer) = (args.mapped()?, args.mapped()?);
        log::debug!(target: "Service.CECD", "ReadData {info_type}, {size:#x} bytes");
        // TODO of the C++: other kinds.
        let data = match info_type {
            1 => {
                let version = m.with::<Cfg, _>(|cfg, _| cfg.config().eula_version());
                // Without our `cfg` the newest there can be, which is what ours starts with.
                let (major, minor) = version.unwrap_or((0x7F, 0x7F));
                vec![minor, major]
            }
            // The EULA is agreed to.
            2 => vec![1],
            // There is no parental control.
            3 => vec![0],
            _ => {
                log::error!(target: "Service.CECD", "Unknown system info type={info_type:#x}");
                Vec::new()
            }
        };
        let data = &data[..data.len().min(size as usize)];
        if !data.is_empty() {
            buffer.write(0, data)?;
        }
        r.reply(ResultCode::SUCCESS, 1, 4).mapped(&parameter).mapped(&buffer);
        Ok(())
    }

    fn start(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let command = r.args().raw()?;
        log::warn!(target: "Service.CECD", "(STUBBED) Start command={}", command_name(command));
        r.reply_ok();
        Ok(())
    }
    fn stop(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let command = r.args().raw()?;
        log::warn!(target: "Service.CECD", "(STUBBED) Stop command={}", command_name(command));
        r.reply_ok();
        Ok(())
    }
    fn get_cec_info_buffer(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (info_type, size) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let buffer = args.mapped()?;
        log::debug!(target: "Service.CECD", "GetCecInfoBuffer possible_info_type={info_type}, {size:#x} bytes");
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
        Ok(())
    }
    fn get_cecd_state(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CECD", "(STUBBED) GetCecdState");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(NDM_STATUS_IDLE);
        Ok(())
    }
    // Nothing ever happens, so none of the events is ever signalled.
    fn get_cec_info_event_handle(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CECD", "(STUBBED) GetCecInfoEventHandle");
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.info_event);
        Ok(())
    }
    fn get_change_state_event_handle(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.CECD", "(STUBBED) GetChangeStateEventHandle");
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.change_state_event);
        Ok(())
    }
    fn get_cec_info_event_handle_sys(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        r.args().pid()?;
        log::warn!(target: "Service.CECD", "(STUBBED) GetCecInfoEventHandleSys");
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.info_sys_event);
        Ok(())
    }

    fn open_and_write(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, program_id, path_type) = (args.raw()?, args.raw()?, PathType(args.raw()?));
        let open_mode = OpenMode(args.raw()?);
        args.pid()?;
        let buffer = args.mapped()?;
        let path = path_type.path(program_id);
        log::debug!(target: "Service.CECD", "OpenAndWrite {path}, {size:#x} bytes, mode {open_mode:?}");
        let code = if path_type.is_directory() {
            NOT_AUTHORIZED
        } else {
            real_frame()?;
            let mut data = take(&buffer, size)?;
            match self.boxes.open_file(&path, CREATE) {
                Ok(file) => {
                    if open_mode.check() != 0 {
                        self.boxes.put_in_order(path_type, program_id, &mut data);
                    }
                    Boxes::replace(&*file, &data)?;
                    ResultCode::SUCCESS
                }
                Err(_) => NO_DATA,
            }
        };
        r.reply(code, 1, 2).mapped(&buffer);
        Ok(())
    }
    fn open_and_read(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (size, program_id, path_type) = (args.raw()?, args.raw()?, PathType(args.raw()?));
        let open_mode = OpenMode(args.raw()?);
        args.pid()?;
        let buffer = args.mapped()?;
        let path = path_type.path(program_id);
        log::debug!(target: "Service.CECD", "OpenAndRead {path}, {size:#x} bytes, mode {open_mode:?}");
        let (code, read) = if path_type.is_directory() {
            (NOT_AUTHORIZED, 0)
        } else {
            match self.boxes.open_file(&path, READ) {
                Ok(file) => (ResultCode::SUCCESS, give(&*file, &buffer, size)?.1),
                Err(_) => (NO_DATA, 0),
            }
        };
        r.reply(code, 2, 2).raw(read).mapped(&buffer);
        Ok(())
    }
}
