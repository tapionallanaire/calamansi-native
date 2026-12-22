// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/boss. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-boss`: BOSS (SpotPass).
//!
//! `boss:P` and `boss:U`: SpotPass. Nothing is downloaded: a task is registered and never runs. What a console has
//! downloaded can be read from its files.

mod online;
#[cfg(test)]
mod tests;

use crate::fs::Fs;
use crate::loader_api::Loaders;
use cal3ds_api::{KRef, KResult, ObjId, ResultCode, State, StateError, StateReader, StateWriter, code_of};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, Target};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;
use online::OnlineService;
use std::collections::BTreeMap;

pub struct Boss {
    /// Nothing signals it, because no task runs.
    task_finish_event: Option<KRef>,
    ns_data_new_flag: u8,
    ns_data_new_flag_privileged: u8,
    optout_flag: u8,
    /// Sessions that called `InitializeSession`.
    sessions: BTreeMap<ObjId, OnlineService>,
}
impl Module for Boss {
    const NAME: &'static str = "BOSS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "boss:P", kind: PortKind::Service, max_sessions: 10, commands: BOSS_P },
        Port { name: "boss:U", kind: PortKind::Service, max_sessions: 10, commands: BOSS_U },
    ];

    fn create(m: &mut Machine) -> Self {
        Self {
            // TODO of the C++: verify the reset type.
            task_finish_event: Some(m.kernel.create_event(Reset::OneShot, "BOSS::task_finish_event")),
            ns_data_new_flag: 0,
            ns_data_new_flag_privileged: 0,
            optout_flag: 0,
            sessions: BTreeMap::new(),
        }
    }
    fn closed(&mut self, _: &mut Machine, _: Target, session: ObjId) {
        self.sessions.remove(&session);
    }
}
impl State for Boss {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"BOSS", 1, |w| {
            w.object(self.task_finish_event.as_ref());
            w.pod(&[self.ns_data_new_flag, self.ns_data_new_flag_privileged, self.optout_flag]);
            w.pod(&(self.sessions.len() as u32));
            for (session, service) in &self.sessions {
                w.pod(session);
                service.save(w);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(*b"BOSS", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let task_finish_event = r.object()?;
            let [ns_data_new_flag, ns_data_new_flag_privileged, optout_flag] = r.pod()?;
            let sessions = (0..r.pod::<u32>()?).map(|_| {
                let (session, mut service) = (r.pod()?, OnlineService::default());
                service.load(r)?;
                Ok((session, service))
            });
            let sessions = sessions.collect::<Result<_, StateError>>()?;
            Ok(Self { task_finish_event, ns_data_new_flag, ns_data_new_flag_privileged, optout_flag, sessions })
        })?;
        Ok(())
    }
}

/// The commands of `boss:U`, which `boss:P` has as well, and then its own.
macro_rules! commands {
    ($register_storage:literal $($more:tt)*) => {
        &[
            Command { id: 0x0001, name: "InitializeSession", run: Some(Boss::initialize_session) },
            Command { id: 0x0002, name: $register_storage, run: Some(Boss::stub::<4, 0, 0>) },
            Command { id: 0x0003, name: "UnregisterStorage", run: Some(Boss::stub::<0, 0, 0>) },
            Command { id: 0x0004, name: "GetStorageInfo", run: Some(Boss::stub::<0, 0, 1>) },
            Command { id: 0x0005, name: "RegisterPrivateRootCa", run: Some(Boss::stub::<1, 1, 0>) },
            Command { id: 0x0006, name: "RegisterPrivateClientCert", run: Some(Boss::stub::<2, 2, 0>) },
            Command { id: 0x0007, name: "GetNewArrivalFlag", run: Some(Boss::stub::<0, 0, 1>) }, // nothing new
            Command { id: 0x0008, name: "RegisterNewArrivalEvent", run: Some(Boss::stub::<0, 0, 0>) },
            Command { id: 0x0009, name: "SetOptoutFlag", run: Some(Boss::set_optout_flag) },
            Command { id: 0x000A, name: "GetOptoutFlag", run: Some(Boss::get_optout_flag) },
            Command { id: 0x000B, name: "RegisterTask", run: Some(Boss::register_task) },
            Command { id: 0x000C, name: "UnregisterTask", run: Some(Boss::unregister_task) },
            Command { id: 0x000D, name: "ReconfigureTask", run: Some(Boss::stub::<2, 1, 0>) },
            Command { id: 0x000E, name: "GetTaskIdList", run: Some(Boss::get_task_id_list) },
            Command { id: 0x000F, name: "GetStepIdList", run: Some(Boss::stub::<1, 1, 0>) },
            Command { id: 0x0010, name: "GetNsDataIdList", run: Some(Boss::get_ns_data_id_list) },
            Command { id: 0x0011, name: "GetNsDataIdList1", run: Some(Boss::get_ns_data_id_list) },
            Command { id: 0x0012, name: "GetNsDataIdList2", run: Some(Boss::get_ns_data_id_list) },
            Command { id: 0x0013, name: "GetNsDataIdList3", run: Some(Boss::get_ns_data_id_list) },
            Command { id: 0x0014, name: "SendProperty", run: Some(Boss::send_property) },
            Command { id: 0x0015, name: "SendPropertyHandle", run: Some(Boss::stub::<1, 0, 0>) },
            Command { id: 0x0016, name: "ReceiveProperty", run: Some(Boss::receive_property) },
            Command { id: 0x0017, name: "UpdateTaskInterval", run: Some(Boss::stub::<2, 1, 0>) },
            Command { id: 0x0018, name: "UpdateTaskCount", run: Some(Boss::stub::<2, 1, 0>) },
            Command { id: 0x0019, name: "GetTaskInterval", run: Some(Boss::stub::<1, 1, 1>) },
            Command { id: 0x001A, name: "GetTaskCount", run: Some(Boss::stub::<1, 1, 1>) },
            Command { id: 0x001B, name: "GetTaskServiceStatus", run: Some(Boss::get_task_service_status) },
            Command { id: 0x001C, name: "StartTask", run: Some(Boss::stub::<1, 1, 0>) },
            Command { id: 0x001D, name: "StartTaskImmediate", run: Some(Boss::stub::<1, 1, 0>) },
            Command { id: 0x001E, name: "CancelTask", run: Some(Boss::stub::<1, 1, 0>) },
            Command { id: 0x001F, name: "GetTaskFinishHandle", run: Some(Boss::get_task_finish_handle) },
            Command { id: 0x0020, name: "GetTaskState", run: Some(Boss::stub::<2, 1, 3>) }, // status, Duration, unknown
            Command { id: 0x0021, name: "GetTaskResult", run: Some(Boss::stub::<1, 1, 3>) },
            Command { id: 0x0022, name: "GetTaskCommErrorCode", run: Some(Boss::stub::<1, 1, 3>) },
            Command { id: 0x0023, name: "GetTaskStatus", run: Some(Boss::stub::<3, 1, 1>) },
            Command { id: 0x0024, name: "GetTaskError", run: Some(Boss::stub::<2, 1, 1>) },
            Command { id: 0x0025, name: "GetTaskInfo", run: Some(Boss::stub::<2, 1, 0>) },
            Command { id: 0x0026, name: "DeleteNsData", run: Some(Boss::stub::<1, 0, 0>) },
            Command { id: 0x0027, name: "GetNsDataHeaderInfo", run: Some(Boss::get_ns_data_header_info) },
            Command { id: 0x0028, name: "ReadNsData", run: Some(Boss::read_ns_data) },
            Command { id: 0x0029, name: "SetNsDataAdditionalInfo", run: Some(Boss::stub::<2, 0, 0>) },
            Command { id: 0x002A, name: "GetNsDataAdditionalInfo", run: Some(Boss::stub::<1, 0, 1>) },
            Command { id: 0x002B, name: "SetNsDataNewFlag", run: Some(Boss::set_ns_data_new_flag) },
            Command { id: 0x002C, name: "GetNsDataNewFlag", run: Some(Boss::get_ns_data_new_flag) },
            Command { id: 0x002D, name: "GetNsDataLastUpdate", run: Some(Boss::get_ns_data_last_update) },
            Command { id: 0x002E, name: "GetErrorCode", run: Some(Boss::stub::<1, 0, 1>) },
            Command { id: 0x002F, name: "RegisterStorageEntry", run: Some(Boss::stub::<5, 0, 0>) },
            Command { id: 0x0030, name: "GetStorageEntryInfo", run: Some(Boss::stub::<0, 0, 2>) },
            Command { id: 0x0031, name: "SetStorageOption", run: Some(Boss::stub::<4, 0, 0>) },
            Command { id: 0x0032, name: "GetStorageOption", run: Some(Boss::stub::<0, 0, 4>) },
            Command { id: 0x0033, name: "StartBgImmediate", run: Some(Boss::stub::<1, 1, 0>) },
            Command { id: 0x0034, name: "GetTaskProperty0", run: Some(Boss::stub::<1, 1, 1>) },
            Command { id: 0x0035, name: "RegisterImmediateTask", run: Some(Boss::stub::<3, 1, 0>) },
            Command { id: 0x0036, name: "SetTaskQuery", run: Some(Boss::stub::<2, 2, 0>) },
            Command { id: 0x0037, name: "GetTaskQuery", run: Some(Boss::stub::<2, 2, 0>) },
            $($more)*
        ]
    };
}
static BOSS_P: &[Command<Boss>] = commands! {
    "RegisterStorage"
    Command { id: 0x0401, name: "InitializeSessionPrivileged", run: Some(Boss::stub::<2, 0, 0>) },
    Command { id: 0x0404, name: "GetAppNewFlag", run: Some(Boss::stub::<2, 0, 1>) }, // nothing new
    Command { id: 0x040D, name: "GetNsDataIdListPrivileged", run: Some(Boss::stub::<6, 1, 2>) }, // no ids
    Command { id: 0x040E, name: "GetNsDataIdListPrivileged1", run: Some(Boss::stub::<6, 1, 2>) },
    Command { id: 0x0413, name: "SendPropertyPrivileged", run: Some(Boss::stub::<2, 1, 0>) },
    Command { id: 0x0415, name: "DeleteNsDataPrivileged", run: Some(Boss::stub::<3, 0, 0>) },
    Command { id: 0x0416, name: "GetNsDataHeaderInfoPrivileged", run: Some(Boss::stub::<5, 1, 0>) },
    Command { id: 0x0417, name: "ReadNsDataPrivileged", run: Some(Boss::read_ns_data_privileged) },
    Command { id: 0x041A, name: "SetNsDataNewFlagPrivileged", run: Some(Boss::set_ns_data_new_flag_privileged) },
    Command { id: 0x041B, name: "GetNsDataNewFlagPrivileged", run: Some(Boss::get_ns_data_new_flag_privileged) },
};
static BOSS_U: &[Command<Boss>] = commands! { "SetStorageInfo" };

/// Ids of program and extra data of the title that runs as `process`, 0 for what it does not have.
///
/// The C++ asks the loader that started the title. Here it is not in the machine, so a second one looks at the file.
fn ids_of_title(m: &mut Machine, process: u32) -> (u64, u64) {
    let Some(program) = m.with::<Fs, _>(|fs, _| fs.program(process).cloned()).flatten() else {
        log::warn!(target: "Service.BOSS", "Process {process} is no title");
        return (0, 0);
    };
    // For a title that a console serves this path is no file.
    let is_file = !program.path.starts_with("articbase:");
    let loaders = m.ext.get::<Loaders>().filter(|_| is_file).copied();
    let ext_data_id = loaders.and_then(|loaders| (loaders.open)(&program.path, &m.dirs).ok()?.ext_data_id().ok());
    (program.program_id, ext_data_id.unwrap_or(0))
}

// Handlers of the tables above.
impl Boss {
    /// For what is not implemented: skips `WORDS` words of parameters, and answers with success, `ZEROS` values of 0 and
    /// the `BUFFERS` buffers of the command. The parameters are in the log of the framework.
    fn stub<const WORDS: usize, const BUFFERS: usize, const ZEROS: usize>(
        &mut self,
        _: &mut Machine,
        r: &mut Request,
    ) -> KResult {
        log::warn!(target: "Service.BOSS", "(STUBBED) {:#06x} {:x?}", r.command_id(), &r.words()[1..=WORDS]);
        let mut args = r.args();
        args.skip(WORDS);
        let buffers = (0..BUFFERS).map(|_| args.mapped()).collect::<KResult<Vec<_>>>()?;
        let mut reply = r.reply(ResultCode::SUCCESS, 1 + ZEROS as u32, 2 * BUFFERS as u32);
        for _ in 0..ZEROS {
            reply.raw(0u32);
        }
        for buffer in &buffers {
            reply.mapped(buffer);
        }
        Ok(())
    }
    fn session(&mut self, r: &Request) -> KResult<&mut OnlineService> {
        self.sessions.get_mut(&r.session).ok_or_else(|| {
            log::warn!(target: "Service.BOSS", "A program uses a session of BOSS that is not initialized");
            // TODO of the C++: error code for an uninitialized session.
            ResultCode::UNKNOWN
        })
    }

    /// The session is of use afterwards even if this fails.
    fn initialize_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (program_id, process) = (args.raw::<u64>()?, args.pid()?);
        log::debug!(target: "Service.BOSS", "InitializeSession program_id={program_id:#018x}");
        let service = self.sessions.entry(r.session).or_insert_with(|| {
            let (program_id, ext_data_id) = ids_of_title(m, process);
            OnlineService::new(program_id, ext_data_id)
        });
        service.initialize_session(&m.dirs, program_id)?;
        r.reply_ok();
        Ok(())
    }
    fn set_optout_flag(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.optout_flag = r.args().raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_optout_flag(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.optout_flag);
        Ok(())
    }

    /// Two unknown bytes come between size and id.
    fn register_task(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [size, _, _] = args.raw::<[u32; 3]>()?;
        let buffer = args.mapped()?;
        let result = self.session(r)?.register_task(size, &buffer);
        r.reply(code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }
    fn unregister_task(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [size, _] = args.raw::<[u32; 2]>()?;
        let buffer = args.mapped()?;
        let result = self.session(r)?.unregister_task(size, &buffer);
        r.reply(code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }
    /// The program reads the list with `ReceiveProperty`.
    fn get_task_id_list(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.session(r)?.list_tasks();
        r.reply_ok();
        Ok(())
    }
    fn send_property(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (property, size, buffer) = (args.raw()?, args.raw()?, args.mapped()?);
        let result = self.session(r)?.send_property(property, size, &buffer);
        r.reply(code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }
    fn receive_property(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (property, size, buffer) = (args.raw()?, args.raw::<u32>()?, args.mapped()?);
        let result = self.session(r)?.receive_property(property, size, &buffer);
        r.reply(code_of(&result), 2, 2).raw(size).mapped(&buffer);
        Ok(())
    }
    /// 1. It is not the status of the task, maybe that of the service after the task ran.
    fn get_task_service_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let buffer = args.mapped()?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(1u8).mapped(&buffer);
        Ok(())
    }
    fn get_task_finish_handle(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 1, 2).copy_objects(std::slice::from_ref(&self.task_finish_event));
        Ok(())
    }

    /// Answers with the number of ids, and with the place where the list goes on, which is always 0. Where a program wants
    /// to start (a word index and an id) is not looked at. The four commands do the same.
    fn get_ns_data_id_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [filter, max_entries, _, _] = args.raw::<[u32; 4]>()?;
        let buffer = args.mapped()?;
        let count = self.session(r)?.ns_data_ids(&m.dirs, filter, max_entries, &buffer)?;
        r.reply(ResultCode::SUCCESS, 3, 2).raw(count).raw(0u16).mapped(&buffer);
        Ok(())
    }
    fn get_ns_data_header_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, kind, size, buffer) = (args.raw()?, args.raw()?, args.raw()?, args.mapped()?);
        let result = self.session(r)?.ns_data_header_info(&m.dirs, id, kind, size, &buffer);
        r.reply(code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }
    /// The buffer does not come back with an error.
    fn read_ns_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, offset, size, buffer) = (args.raw()?, args.raw()?, args.raw()?, args.mapped()?);
        let read = self.session(r)?.read_ns_data(&m.dirs, id, offset, size, &buffer)?;
        r.reply(ResultCode::SUCCESS, 3, 2).raw(read).raw(0u32).mapped(&buffer);
        Ok(())
    }
    /// The date of the download, after a word that is 0.
    fn get_ns_data_last_update(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw()?;
        // TODO of the C++: proper error code.
        let header = self.session(r)?.ns_data_header(&m.dirs, id).map_err(|_| ResultCode::UNKNOWN)?;
        r.reply(ResultCode::SUCCESS, 3, 0).raw([0, header.download_date]);
        Ok(())
    }
    fn set_ns_data_new_flag(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        self.ns_data_new_flag = args.raw()?;
        r.reply_ok();
        Ok(())
    }
    /// One flag for all data.
    fn get_ns_data_new_flag(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.ns_data_new_flag);
        Ok(())
    }

    /// Says that everything was read, and reads nothing.
    fn read_ns_data_privileged(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.BOSS", "(STUBBED) ReadNsDataPrivileged");
        let mut args = r.args();
        args.skip(5);
        let (size, buffer) = (args.raw::<u32>()?, args.mapped()?);
        r.reply(ResultCode::SUCCESS, 3, 2).raw(size).raw(0u32).mapped(&buffer);
        Ok(())
    }
    fn set_ns_data_new_flag_privileged(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(3);
        self.ns_data_new_flag_privileged = args.raw()?;
        r.reply_ok();
        Ok(())
    }
    fn get_ns_data_new_flag_privileged(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.ns_data_new_flag_privileged);
        Ok(())
    }
}
