// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nim. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `nim:aoc`, `nim:s` and `nim:u`: the eShop.

use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateReader,
    StateWriter,
};
use cal3ds_common::math::utf16_to_string;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::objects::Reset;

/// 0xC880D3FA
const NOT_FOUND: ResultCode =
    ResultCode::new(ErrorDescription::NotFound as u32, ErrorModule::NIM, ErrorSummary::NotFound, ErrorLevel::Status);
/// Bytes of a `BackgroundTitleDownloadTaskInfo`.
const TASK_INFO_SIZE: usize = 0x120;

/// There are no downloads and no updates; each command answers so.
///
/// The Artic setup title has to run without this module: the C++ does not install it then.
pub struct Nim {
    /// Set by nobody.
    system_update_for_menu: KRef,
    system_update_for_news: KRef,
    async_completion: KRef,
}
impl Module for Nim {
    const NAME: &'static str = "NIM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "nim:aoc", kind: PortKind::Service, max_sessions: 2, commands: NIM_AOC },
        Port { name: "nim:s", kind: PortKind::Service, max_sessions: 1, commands: NIM_S },
        Port { name: "nim:u", kind: PortKind::Service, max_sessions: 2, commands: NIM_U },
    ];

    fn create(m: &mut Machine) -> Self {
        let mut event = |name| m.kernel.create_event(Reset::OneShot, name);
        Self {
            system_update_for_menu: event("NIM System Update Event (Menu)"),
            system_update_for_news: event("NIM System Update Event (News)"),
            async_completion: event("NIM Async Completion Event"),
        }
    }
}
impl State for Nim {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"NIM ", 1, |w| {
            w.object(Some(&self.system_update_for_menu));
            w.object(Some(&self.system_update_for_news));
            w.object(Some(&self.async_completion));
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self = r.section(*b"NIM ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let mut event = || r.object()?.ok_or(StateError::Invalid("nim has no event"));
            Ok(Self { system_update_for_menu: event()?, system_update_for_news: event()?, async_completion: event()? })
        })?;
        Ok(())
    }
}

/// Logs a command that has no effect, with its parameters. Comes before the reply, which overwrites them.
pub(crate) fn log_stub<M>(target: &str, commands: &[Command<M>], r: &Request) {
    let name = commands.iter().find(|command| command.id == r.command_id()).map_or("", |command| command.name);
    let words = r.words();
    let normal = (words[0] >> 6 & 0x3F) as usize;
    log::warn!(target: target, "(STUBBED) {name} {:X?}", words.iter().skip(1).take(normal).collect::<Vec<_>>());
}

static NIM_AOC: &[Command<Nim>] = &[
    Command { id: 0x0003, name: "SetApplicationId", run: None },
    Command { id: 0x0004, name: "SetTin", run: None },
    Command { id: 0x0009, name: "ListContentSetsEx", run: None },
    Command { id: 0x0018, name: "GetBalance", run: None },
    Command { id: 0x001D, name: "GetCustomerSupportCode", run: None },
    Command { id: 0x0021, name: "Initialize", run: None },
    Command { id: 0x0024, name: "CalculateContentsRequiredSize", run: None },
    Command { id: 0x0025, name: "RefreshServerTime", run: None },
];

static NIM_S: &[Command<Nim>] = &[
    Command { id: 0x000A, name: "CheckSysupdateAvailableSOAP", run: None },
    Command { id: 0x0016, name: "ListTitles", run: None },
    Command { id: 0x0029, name: "AccountCheckBalanceSOAP", run: None },
    Command { id: 0x002D, name: "DownloadTickets", run: None },
    Command { id: 0x0042, name: "StartDownload", run: None },
];

static NIM_U: &[Command<Nim>] = &[
    Command { id: 0x0001, name: "StartNetworkUpdate", run: Some(Nim::done) },
    Command { id: 0x0002, name: "GetProgress", run: Some(Nim::zeroes::<12>) },
    Command { id: 0x0003, name: "Cancel", run: Some(Nim::done) },
    Command { id: 0x0004, name: "CommitSystemTitles", run: Some(Nim::done) },
    Command { id: 0x0005, name: "GetBackgroundEventForMenu", run: Some(Nim::get_background_event_for_menu) },
    Command { id: 0x0006, name: "GetBackgroundEventForNews", run: Some(Nim::get_background_event_for_news) },
    Command { id: 0x0007, name: "FormatSaveData", run: Some(Nim::done) },
    Command { id: 0x0008, name: "GetCustomerSupportCode", run: Some(Nim::zeroes::<1>) },
    Command { id: 0x0009, name: "IsCommittableAllSystemTitles", run: Some(Nim::zeroes::<1>) },
    Command { id: 0x000A, name: "GetBackgroundProgress", run: Some(Nim::zeroes::<12>) },
    Command { id: 0x000B, name: "GetSavedHash", run: Some(Nim::zeroes::<9>) },
    Command { id: 0x000C, name: "UnregisterTask", run: Some(Nim::unregister_task) },
    Command { id: 0x000D, name: "IsRegistered", run: Some(Nim::zeroes::<1>) },
    Command { id: 0x000E, name: "FindTaskInfo", run: Some(Nim::find_task_info) },
    Command { id: 0x000F, name: "GetTaskInfos", run: Some(Nim::no_tasks) },
    Command { id: 0x0010, name: "DeleteUnmanagedContexts", run: Some(Nim::done) },
    Command { id: 0x0011, name: "UpdateAutoTitleDownloadTasksAsync", run: Some(Nim::complete_async) },
    Command { id: 0x0012, name: "StartPendingAutoTitleDownloadTasksAsync", run: Some(Nim::complete_async) },
    Command { id: 0x0013, name: "GetAsyncResult", run: Some(Nim::zeroes::<2>) },
    Command { id: 0x0014, name: "CancelAsyncCall", run: Some(Nim::done) },
    Command { id: 0x0015, name: "IsPendingAutoTitleDownloadTasks", run: Some(Nim::zeroes::<1>) },
    Command { id: 0x0016, name: "GetNumAutoTitleDownloadTasks", run: Some(Nim::zeroes::<1>) },
    Command { id: 0x0017, name: "GetAutoTitleDownloadTaskInfos", run: Some(Nim::no_tasks) },
    Command { id: 0x0018, name: "CancelAutoTitleDownloadTask", run: Some(Nim::done) },
    Command { id: 0x0019, name: "SetAutoDbgDat", run: Some(Nim::give_back::<0>) },
    Command { id: 0x001A, name: "GetAutoDbgDat", run: Some(Nim::give_back::<0>) },
    Command { id: 0x001B, name: "SetDbgTasks", run: Some(Nim::give_back::<1>) },
    Command { id: 0x001C, name: "GetDbgTasks", run: Some(Nim::no_tasks) },
    Command { id: 0x001D, name: "DeleteDbgData", run: Some(Nim::done) },
    Command { id: 0x001E, name: "SetTslXml", run: Some(Nim::give_back::<1>) },
    Command { id: 0x001F, name: "GetTslXmlSize", run: Some(Nim::zeroes::<2>) },
    Command { id: 0x0020, name: "GetTslXml", run: Some(Nim::give_back::<1>) },
    Command { id: 0x0021, name: "DeleteTslXml", run: Some(Nim::done) },
    Command { id: 0x0022, name: "SetDtlXml", run: Some(Nim::give_back::<1>) },
    Command { id: 0x0023, name: "GetDtlXmlSize", run: Some(Nim::zeroes::<2>) },
    Command { id: 0x0024, name: "GetDtlXml", run: Some(Nim::give_back::<1>) },
    Command { id: 0x0025, name: "UpdateAccountStatus", run: Some(Nim::zeroes::<2>) },
    Command { id: 0x0026, name: "StartTitleDownload", run: Some(Nim::done) },
    Command { id: 0x0027, name: "StopTitleDownload", run: Some(Nim::done) },
    Command { id: 0x0028, name: "GetTitleDownloadProgress", run: Some(Nim::zeroes::<8>) },
    Command { id: 0x0029, name: "RegisterTask", run: Some(Nim::register_task) },
    Command { id: 0x002A, name: "IsSystemUpdateAvailable", run: Some(Nim::zeroes::<3>) },
    Command { id: 0x002B, name: "Unknown2B", run: Some(Nim::done) },
    Command { id: 0x002C, name: "UpdateTickets", run: Some(Nim::zeroes::<2>) },
    Command { id: 0x002D, name: "DownloadTitleSeedAsync", run: Some(Nim::complete_async) },
    Command { id: 0x002E, name: "DownloadMissingTitleSeedsAsync", run: Some(Nim::complete_async) },
];

// Handlers of the tables above. Commands with the same kind of answer share one.
impl Nim {
    /// Success and nothing else.
    fn done(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        r.reply_ok();
        Ok(())
    }
    /// Success and `N` words of 0, which are:
    /// - numbers, flags and sizes, and the 0x24 characters of a hash,
    /// - result and customer support code of an operation, and whether there is an update,
    /// - the progress of an update (0x28 bytes) or a download (0x18), which has not started, and the same two codes.
    fn zeroes<const N: usize>(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        r.reply(ResultCode::SUCCESS, 1 + N as u32, 0).raw([0u32; N]);
        Ok(())
    }
    /// Gives the program back its buffer, which comes after `SKIP` words, as it was.
    fn give_back<const SKIP: usize>(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        let mut args = r.args();
        args.skip(SKIP);
        let buffer = args.mapped()?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
        Ok(())
    }
    /// Most tasks to return and a buffer for them. There are 0.
    fn no_tasks(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        let mut args = r.args();
        args.skip(1);
        let buffer = args.mapped()?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(0u32).mapped(&buffer);
        Ok(())
    }
    /// The event is signalled at once, so that the caller does not wait for ever.
    fn complete_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        m.signal(self.async_completion.id());
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.async_completion);
        Ok(())
    }
    fn get_background_event_for_menu(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.system_update_for_menu);
        Ok(())
    }
    fn get_background_event_for_news(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.system_update_for_news);
        Ok(())
    }
    fn unregister_task(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        Err(NOT_FOUND)
    }
    /// The error comes with an empty task.
    fn find_task_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        r.reply(NOT_FOUND, 1, 2).static_buffer(0, vec![0; TASK_INFO_SIZE]);
        Ok(())
    }
    /// `TitleDownloadConfig` (6 words), 3 words, process id, and the names of the title and its developer.
    fn register_task(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log_stub("Service.NIM", NIM_U, r);
        let mut args = r.args();
        args.skip(9);
        let pid = args.pid()?;
        let [title, developer] = [args.static_buffer()?, args.static_buffer()?].map(|name| {
            let units = name.as_chunks().0.iter().map(|unit| u16::from_le_bytes(*unit));
            utf16_to_string(&units.take_while(|unit| *unit != 0).collect::<Vec<_>>())
        });
        log::warn!(target: "Service.NIM", "Process {pid} registers {title:?} of {developer:?}");
        r.reply_ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;
    use cal3ds_api::StateMode;
    use cal3ds_kernel::framework::install;
    use cal3ds_kernel::ipc::{CALLING_PID, copy_handles, header, mapped_buffer, static_buffer};
    use cal3ds_kernel::objects::Event;

    type Row<'a> = (u16, u32, &'a [u32], (u32, u32), &'a [u32]);
    #[test]
    fn every_command_of_nim_u_answers_as_the_cpp_does() {
        let mut rig = Rig::new();
        install::<Nim>(&mut rig.m);
        let session = rig.connect("nim:u").unwrap();
        let memory = rig.memory();
        let (map, id, event) = ([mapped_buffer(0x40, 3), memory.0], [CALLING_PID, 0], copy_handles(1));
        let not_found = [0xC880_D3FA];
        // Command and its parameters, those that are translated, and the reply: `MakeBuilder` of the C++ and what it pushes.
        // A handle is another one in each reply, so it is left out.
        #[rustfmt::skip]
        let rows: [Row; 46] = [
            (0x01, 0, &[], (1, 0), &[0]),
            (0x02, 0, &[], (13, 0), &[0; 13]),
            (0x03, 0, &[], (1, 0), &[0]),
            (0x04, 0, &[], (1, 0), &[0]),
            (0x05, 0, &[], (1, 2), &[0, event]),
            (0x06, 0, &[], (1, 2), &[0, event]),
            (0x07, 0, &[], (1, 0), &[0]),
            (0x08, 0, &[], (2, 0), &[0; 2]),
            (0x09, 0, &[], (2, 0), &[0; 2]),
            (0x0A, 0, &[], (13, 0), &[0; 13]),
            (0x0B, 0, &[], (10, 0), &[0; 10]),
            (0x0C, 2, &id, (1, 0), &not_found),
            (0x0D, 2, &[], (2, 0), &[0; 2]),
            (0x0E, 2, &[], (1, 2), &[not_found[0], static_buffer(0x120, 0), memory.0 + 0x1000]),
            (0x0F, 1, &map, (2, 2), &[0, 0, map[0], map[1]]),
            (0x10, 0, &[], (1, 0), &[0]),
            (0x11, 0, &[], (1, 2), &[0, event]),
            (0x12, 0, &[], (1, 2), &[0, event]),
            (0x13, 0, &[], (3, 0), &[0; 3]),
            (0x14, 0, &[], (1, 0), &[0]),
            (0x15, 0, &[], (2, 0), &[0; 2]),
            (0x16, 0, &[], (2, 0), &[0; 2]),
            (0x17, 1, &map, (2, 2), &[0, 0, map[0], map[1]]),
            (0x18, 2, &[], (1, 0), &[0]),
            (0x19, 0, &map, (1, 2), &[0, map[0], map[1]]),
            (0x1A, 0, &map, (1, 2), &[0, map[0], map[1]]),
            (0x1B, 1, &map, (1, 2), &[0, map[0], map[1]]),
            (0x1C, 1, &map, (2, 2), &[0, 0, map[0], map[1]]),
            (0x1D, 0, &[], (1, 0), &[0]),
            (0x1E, 1, &map, (1, 2), &[0, map[0], map[1]]),
            (0x1F, 0, &[], (3, 0), &[0; 3]),
            (0x20, 1, &map, (1, 2), &[0, map[0], map[1]]),
            (0x21, 0, &[], (1, 0), &[0]),
            (0x22, 1, &map, (1, 2), &[0, map[0], map[1]]),
            (0x23, 0, &[], (3, 0), &[0; 3]),
            (0x24, 1, &map, (1, 2), &[0, map[0], map[1]]),
            (0x25, 0, &[], (3, 0), &[0; 3]),
            (0x26, 6, &[], (1, 0), &[0]),
            (0x27, 0, &[], (1, 0), &[0]),
            (0x28, 0, &[], (9, 0), &[0; 9]),
            (0x29, 9, &[id[0], id[1], static_buffer(8, 0), memory.0, static_buffer(6, 1), memory.0], (1, 0), &[0]),
            (0x2A, 0, &[], (4, 0), &[0; 4]),
            (0x2B, 0, &[], (1, 0), &[0]),
            (0x2C, 0, &[], (3, 0), &[0; 3]),
            (0x2D, 3, &[], (1, 2), &[0, event]),
            (0x2E, 0, &[], (1, 2), &[0, event]),
        ];
        assert!(rows.iter().map(|row| row.0).eq(NIM_U.iter().map(|command| command.id)));
        rig.space().write_block(memory, &[0x41, 0, 0x42, 0, 0, 0, 0x43, 0]);
        rig.receive_static(0, 0x120, memory.offset(0x1000));
        rig.space().write_block(memory.offset(0x1000), &[0xAA; 0x120]);
        for (id, normal, translated, (reply_normal, reply_translated), reply) in rows {
            let mut command = vec![header(id, normal, translated.len() as u32)];
            // Nothing of a parameter may be left in the reply.
            command.extend((0..normal).map(|_| 0x5555_5555));
            command.extend_from_slice(translated);
            let words = rig.call(&session, &command);
            assert_eq!(words[0], header(id, reply_normal, reply_translated), "{id:#x}");
            assert_eq!(&words[1..=reply.len()], reply, "{id:#x}");
        }
        assert_eq!(rig.space().read::<[u32; 72]>(memory.offset(0x1000)), [0; 72]);
        // Buffers are not written.
        assert_eq!(rig.space().read::<[u8; 4]>(memory), [0x41, 0, 0x42, 0]);
    }

    #[test]
    fn only_async_calls_signal_and_events_are_in_a_state() {
        let mut rig = Rig::new();
        install::<Nim>(&mut rig.m);
        let session = rig.connect("nim:u").unwrap();
        let events = |rig: &mut Rig| {
            let ids = rig.m.with::<Nim, _>(|nim, _| {
                [&nim.system_update_for_menu, &nim.system_update_for_news, &nim.async_completion].map(KRef::clone)
            });
            ids.unwrap()
        };
        let [menu, news, done] = events(&mut rig);
        for id in [0x11, 0x12, 0x2D, 0x2E] {
            let handle = rig.call(&session, &[header(id, 0, 0)])[3];
            assert_eq!(rig.m.kernel.resolve(rig.process, handle), Ok(done.clone()), "{id:#x}");
            let event = rig.m.kernel.get_mut::<Event>(done.id()).unwrap();
            assert!(std::mem::take(&mut event.signalled), "{id:#x}");
        }
        for (id, event) in [(5, &menu), (6, &news)] {
            let handle = rig.call(&session, &[header(id, 0, 0)])[3];
            assert_eq!(rig.m.kernel.resolve(rig.process, handle), Ok(event.clone()));
            assert!(!rig.m.kernel.get::<Event>(event.id()).unwrap().signalled);
        }

        let mut state = Vec::new();
        rig.m.with::<Nim, _>(|nim, _| nim.save(&mut StateWriter::new(&mut state, StateMode::SaveState)));
        let mut objects = vec![None; 1 + done.id().index as usize];
        for event in [&menu, &news, &done] {
            objects[event.id().index as usize] = Some(event.clone());
        }
        let mut r = StateReader::new(&state, StateMode::SaveState);
        r.set_objects(objects);
        // Another module's events are replaced by those of the state.
        let mut other = Nim::create(&mut rig.m);
        other.load(&mut r).unwrap();
        assert!(other.system_update_for_menu == menu && other.system_update_for_news == news);
        assert!(other.async_completion == done);
        assert!(other.load(&mut StateReader::new(&state, StateMode::SaveState)).is_err());
    }
}
