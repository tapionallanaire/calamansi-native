// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am (am.h, am.cpp lines 2119 to 5895, am_app, am_net, am_sys, am_u).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-ipc`: AM services am:app, am:net, am:sys, am:u.
//!
//! `am:app`, `am:net`, `am:sys` and `am:u`: the commands of the title manager. What they install and read is in
//! [`am_install`](crate::am_install).
//!
//! | file | commands |
//! |---|---|
//! | `titles` | programs, updates and DLC that are installed |
//! | `tickets` | tickets, rights, certificates and the console's id |
//! | `cia` | what is in a CIA file of the guest |
//! | `import` | installation, as one CIA or piece by piece |
//!
//! `am:app` and `am:net` can answer for the console that an Artic server runs on; the other two have no such client.
//!
//! What is being imported is not in a state, as in the C++. During a frame that Run-Ahead may throw away nothing is
//! changed: see [`put_off`].
//!
//! Where this differs from the C++:
//!
//! - `GetImportTitleContexts` reads each title id. The C++ reads the first one again and again.
//! - `GetImportTitleContextList` writes nothing if the guest has room for nothing. The C++ writes one id.
//! - An import that is given up or replaced ends at once, not when the guest has closed the last of its files. A content
//!   file of an earlier import is refused, as metadata is; the C++ then deletes a file of the current one.
//! - A content that is cancelled counts from 0 again.
//! - `ExportTicketWrapped` fails without the key of the console. The C++ ends the program.
//! - A list that does not fit in the guest's buffer is an error, where the C++ ends the program.

use crate::am_install::{self, BundledCias, CiaWriter, ImportContexts, ImportSession, TitleLists, codes};
use crate::fs::Fs;
use bytemuck::Pod;
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateMode,
    StateReader, StateWriter,
};
use cal3ds_common::speculation;
use cal3ds_fs::archive::MediaType;
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::{Lane, MappedBuffer, Request, Wake};
use cal3ds_kernel::process::{CodeSet, Process};
use cal3ds_net::artic::{self, Client};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod cia;
mod import;
#[cfg(test)]
mod tests;
mod tickets;
mod titles;

const TITLE_HIGH_UPDATE: u32 = 0x0004_000E;
const TITLE_HIGH_DLC: u32 = 0x0004_008C;
/// Data of a system title.
const TITLE_HIGH_DATA: u32 = 0x0004_000D;

const fn usage(description: u32) -> ResultCode {
    ResultCode::new(description, ErrorModule::AM, ErrorSummary::InvalidArgument, ErrorLevel::Usage)
}
const INVALID_TITLE: ResultCode = usage(31);
const SYSTEM_TITLE: ResultCode = usage(44);
const INVALID_TITLE_IN_LIST: ResultCode = usage(60);
const INVALID_SIZE: ResultCode = usage(ErrorDescription::InvalidSize as u32);
/// For tickets and data of the console. A title that is missing is [`codes::NOT_FOUND`].
const NOTHING_FOUND: ResultCode =
    ResultCode::new(ErrorDescription::NotFound as u32, ErrorModule::AM, ErrorSummary::NotFound, ErrorLevel::Permanent);
/// Not an error for the guest.
const ALREADY_DONE: ResultCode =
    ResultCode::new(ErrorDescription::AlreadyDone as u32, ErrorModule::AM, ErrorSummary::Success, ErrorLevel::Success);

/// The title that arrives piece by piece.
#[derive(Clone)]
struct Importing {
    session: ImportSession,
    title_id: u64,
    media: MediaType,
}
impl Importing {
    fn is(&self, session: &ImportSession) -> bool {
        Arc::ptr_eq(&self.session, session)
    }
}

pub struct Am {
    /// A CIA is being installed.
    cia_installing: bool,
    forced_new_3ds: Option<bool>,
    system_updater_mutex: Option<KRef>,

    lists: Arc<TitleLists>,
    bundle: BundledCias,
    artic: Option<Arc<Client>>,
    importing: Option<Importing>,
    contexts: Arc<Mutex<ImportContexts>>,
}
const AM_APP_PORT: u16 = 0;
const AM_NET_PORT: u16 = 1;
impl Module for Am {
    const NAME: &'static str = "AM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "am:app", kind: PortKind::Service, max_sessions: 5, commands: AM_APP },
        Port { name: "am:net", kind: PortKind::Service, max_sessions: 5, commands: AM_NET },
        Port { name: "am:sys", kind: PortKind::Service, max_sessions: 5, commands: AM_SYS },
        Port { name: "am:u", kind: PortKind::Service, max_sessions: 5, commands: AM_U },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        Self {
            cia_installing: false,
            forced_new_3ds: None,
            system_updater_mutex: Some(m.kernel.create_mutex(None, "AM::SystemUpdaterMutex")),
            lists: Arc::default(),
            bundle: BundledCias::default(),
            artic: None,
            importing: None,
            contexts: Arc::default(),
        }
    }
}
impl Drop for Am {
    fn drop(&mut self) {
        self.lists.stop();
    }
}
impl State for Am {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"AM  ", 1, |w| {
            w.flag(self.cia_installing);
            w.pod(&match self.forced_new_3ds {
                None => 0u8,
                Some(false) => 1,
                Some(true) => 2,
            });
            w.object(self.system_updater_mutex.as_ref());
        });
    }
    /// The lists stay. After a save state was loaded, `scan_for_all_titles` looks what there is now.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"AM  ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.cia_installing = r.flag()?;
            self.forced_new_3ds = match r.pod::<u8>()? {
                0 => None,
                1 => Some(false),
                2 => Some(true),
                _ => return Err(StateError::Invalid("the kind of console of am")),
            };
            self.system_updater_mutex = r.object()?;
            Ok(())
        })?;
        // The files of an import are gone. At a rollback they are still there, and so is the import.
        if r.mode() == StateMode::SaveState {
            self.give_up_import();
            *self.contexts.lock() = ImportContexts::default();
        }
        Ok(())
    }
}
impl Am {
    /// Looks for titles and tickets on another thread. The core calls it after a boot and after a save state was loaded.
    pub fn scan_for_all_titles(&mut self, m: &mut Machine) {
        let card = game_card(m);
        let wait = m.settings.deterministic_async_operations;
        self.lists.scan_all(&m.dirs, &self.bundle, card.as_deref(), wait);
    }
    fn scan_titles(&mut self, m: &mut Machine, media: MediaType) {
        let card = game_card(m);
        let wait = m.settings.deterministic_async_operations;
        self.lists.scan_titles(&m.dirs, &self.bundle, card.as_deref(), media, wait);
    }
    /// For `am:app` and `am:net`.
    pub fn use_artic_client(&mut self, client: Arc<Client>) {
        self.artic = Some(client);
    }
    /// A bundle holds its update and DLC beside the game; `am` lists them as installed titles.
    pub fn register_bundle(&mut self, path: &Path) -> bool {
        self.bundle.register(path)
    }
    pub fn bundle(&self) -> &BundledCias {
        &self.bundle
    }
    /// Device id of an Old or a New 3DS, whatever the settings say.
    pub fn force_device_id(&mut self, new_3ds: bool) {
        self.forced_new_3ds = Some(new_3ds);
    }

    fn artic(&self, r: &Request) -> Option<Arc<Client>> {
        self.artic.clone().filter(|_| matches!(r.target.port, AM_APP_PORT | AM_NET_PORT))
    }
    fn importing(&self) -> KResult<&Importing> {
        self.importing.as_ref().ok_or(ResultCode::UNKNOWN)
    }
    fn give_up_import(&mut self) {
        if let Some(importing) = self.importing.take() {
            importing.session.lock().cancel();
        }
    }
    fn new_writer(&self, m: &Machine, media: MediaType, from_cdn: bool) -> CiaWriter {
        let mut writer = CiaWriter::new(&m.dirs, media, from_cdn);
        writer.set_compression(m.settings.compress_cia_installs);
        writer
    }

    /// Does `work`, which reads or writes files of the host, on another thread, and then `done` on this one.
    fn run<T: Send + 'static>(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Machine, &mut Request, T) -> KResult + Send + 'static,
    ) -> KResult {
        // `run_async` would call `done` while this module is on the stack. And a frame that may be thrown away never waits
        // for a worker.
        if m.settings.deterministic_async_operations || speculation::is_active() {
            let value = work();
            return done(self, m, r, value);
        }
        r.run_async(
            m,
            Lane::Other,
            false,
            |_| (work(), Duration::ZERO),
            |m, r, value| m.with::<Self, _>(|am, m| done(am, m, r, value)).unwrap_or(Err(ResultCode::UNKNOWN)),
        );
        Ok(())
    }
}

/// What an Artic server says: the result code of the console, which is no error, and buffers.
type Answer = (ResultCode, artic::Response);

/// Asks the Artic server and gives `done` the answer. It may take long, or for ever.
fn ask(
    m: &mut Machine,
    r: &mut Request,
    client: Arc<Client>,
    question: artic::Request,
    done: impl FnOnce(&mut Request, KResult<Answer>) -> KResult + Send + 'static,
) -> KResult {
    if put_off(m, r) {
        return Ok(());
    }
    let work = move || {
        let answer = client.send(question).ok_or(ResultCode::UNKNOWN)?;
        let code = ResultCode(answer.result as u32);
        if code.is_error() { Err(code) } else { Ok((code, answer)) }
    };
    r.run_async(m, Lane::Net, false, |_| (work(), Duration::ZERO), |_, r, answer| done(r, answer));
    Ok(())
}
/// The first buffer of an answer.
fn first_buffer((_, answer): &Answer) -> KResult<&[u8]> {
    answer.buffer(0).ok_or(ResultCode::UNKNOWN)
}

/// For commands that change something on the host or in an import, neither of which is in a checkpoint. If Run-Ahead may
/// throw this frame away it is told to, and the thread sleeps for the rest of it.
fn put_off(m: &mut Machine, r: &mut Request) -> bool {
    let is_active = speculation::is_active();
    if is_active {
        speculation::note_abort();
        r.sleep(m, "am in Run-Ahead", None, Wake::default());
    }
    is_active
}

/// The card in the slot.
fn game_card(m: &mut Machine) -> Option<PathBuf> {
    m.with::<Fs, _>(|fs, _| fs.gamecard().map(Path::to_path_buf)).flatten()
}
fn may_decrypt(m: &Machine, r: &Request) -> bool {
    let process = m.kernel.get::<Process>(r.process);
    let code = process.and_then(|process| m.kernel.get::<CodeSet>(process.code_set.id()));
    code.is_some_and(|code| am_install::may_decrypt(code.program_id))
}

fn title_high(title_id: u64) -> u32 {
    (title_id >> 32) as u32
}
/// `None` if there is no such medium.
fn medium(value: u32) -> Option<MediaType> {
    match value {
        0 => Some(MediaType::Nand),
        1 => Some(MediaType::Sdmc),
        2 => Some(MediaType::GameCard),
        _ => None,
    }
}
/// One that titles can be installed on.
fn installable(media: Option<MediaType>) -> KResult<MediaType> {
    media.filter(|media| am_install::is_installable(*media)).ok_or(codes::INVALID_MEDIA_TYPE)
}

/// `count` elements at the start of the buffer. The count is the guest's, so it is compared before memory is taken.
fn read_list<T: Pod>(buffer: &MappedBuffer, count: u32) -> KResult<Vec<T>> {
    if u64::from(count) * size_of::<T>() as u64 > u64::from(buffer.len()) {
        log::error!(target: "Service.AM", "A buffer of {:#x} bytes does not have {count} elements", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    let mut out = vec![T::zeroed(); count as usize];
    if count != 0 {
        buffer.read(0, bytemuck::cast_slice_mut(&mut out))?;
    }
    Ok(out)
}
fn write_list<T: Pod>(buffer: &MappedBuffer, items: &[T]) -> KResult {
    if items.is_empty() { Ok(()) } else { buffer.write(0, bytemuck::cast_slice(items)) }
}
/// Not more than the guest says there is room for.
fn write_part(buffer: &MappedBuffer, room: u32, data: &[u8]) -> KResult {
    write_list(buffer, &data[..data.len().min(room as usize)])
}

static AM_APP: &[Command<Am>] = &[
    Command { id: 0x1001, name: "GetDLCContentInfoCount", run: Some(Am::get_dlc_content_info_count) },
    Command { id: 0x1002, name: "FindDLCContentInfos", run: Some(Am::find_dlc_content_infos) },
    Command { id: 0x1003, name: "ListDLCContentInfos", run: Some(Am::list_dlc_content_infos) },
    Command { id: 0x1004, name: "DeleteContents", run: Some(Am::delete_contents) },
    Command { id: 0x1005, name: "GetDLCTitleInfos", run: Some(Am::get_dlc_title_infos) },
    Command { id: 0x1006, name: "GetNumDataTitleTickets", run: None },
    Command { id: 0x1007, name: "ListDataTitleTicketInfos", run: Some(Am::list_data_title_ticket_infos) },
    Command { id: 0x1008, name: "GetItemRights", run: None },
    Command { id: 0x1009, name: "IsDataTitleInUse", run: Some(Am::is_data_title_in_use) },
    Command { id: 0x100A, name: "IsExternalTitleDatabaseInitialized", run: None },
    Command { id: 0x100B, name: "GetNumExistingContentInfos", run: None },
    Command { id: 0x100C, name: "ListExistingContentInfos", run: None },
    Command { id: 0x100D, name: "GetPatchTitleInfos", run: Some(Am::get_patch_title_infos) },
];

static AM_NET: &[Command<Am>] = &[
    Command { id: 0x0001, name: "GetNumPrograms", run: Some(Am::get_num_programs) },
    Command { id: 0x0002, name: "GetProgramList", run: Some(Am::get_program_list) },
    Command { id: 0x0003, name: "GetProgramInfos", run: Some(Am::get_program_infos) },
    Command { id: 0x0004, name: "DeleteUserProgram", run: Some(Am::delete_user_program) },
    Command { id: 0x0005, name: "GetProductCode", run: Some(Am::get_product_code) },
    Command { id: 0x0006, name: "GetStorageId", run: None },
    Command { id: 0x0007, name: "DeleteTicket", run: Some(Am::delete_ticket) },
    Command { id: 0x0008, name: "GetNumTickets", run: Some(Am::get_num_tickets) },
    Command { id: 0x0009, name: "GetTicketList", run: Some(Am::get_ticket_list) },
    Command { id: 0x000A, name: "GetDeviceID", run: Some(Am::get_device_id) },
    Command { id: 0x000B, name: "GetNumImportTitleContexts", run: Some(Am::get_num_import_title_contexts) },
    Command { id: 0x000C, name: "GetImportTitleContextList", run: Some(Am::get_import_title_context_list) },
    Command { id: 0x000D, name: "GetImportTitleContexts", run: Some(Am::get_import_title_contexts) },
    Command { id: 0x000E, name: "DeleteImportTitleContext", run: Some(Am::delete_import_title_context) },
    Command { id: 0x000F, name: "GetNumImportContentContexts", run: Some(Am::get_num_import_content_contexts) },
    Command { id: 0x0010, name: "GetImportContentContextList", run: Some(Am::get_import_content_context_list) },
    Command { id: 0x0011, name: "GetImportContentContexts", run: Some(Am::get_import_content_contexts) },
    Command { id: 0x0012, name: "DeleteImportContentContexts", run: None },
    Command { id: 0x0013, name: "NeedsCleanup", run: Some(Am::needs_cleanup) },
    Command { id: 0x0014, name: "DoCleanup", run: Some(Am::do_cleanup) },
    Command { id: 0x0015, name: "DeleteAllImportContexts", run: None },
    Command { id: 0x0016, name: "DeleteAllTemporaryPrograms", run: None },
    Command { id: 0x0017, name: "ImportTwlBackupLegacy", run: None },
    Command { id: 0x0018, name: "InitializeTitleDatabase", run: None },
    Command { id: 0x0019, name: "QueryAvailableTitleDatabase", run: Some(Am::query_available_title_database) },
    Command { id: 0x001A, name: "CalcTwlBackupSize", run: None },
    Command { id: 0x001B, name: "ExportTwlBackup", run: None },
    Command { id: 0x001C, name: "ImportTwlBackup", run: None },
    Command { id: 0x001D, name: "DeleteAllTwlUserPrograms", run: None },
    Command { id: 0x001E, name: "ReadTwlBackupInfo", run: None },
    Command { id: 0x001F, name: "DeleteAllExpiredUserPrograms", run: None },
    Command { id: 0x0020, name: "GetTwlArchiveResourceInfo", run: None },
    Command { id: 0x0021, name: "GetPersonalizedTicketInfoList", run: Some(Am::get_personalized_ticket_info_list) },
    Command { id: 0x0022, name: "DeleteAllImportContextsFiltered", run: None },
    Command {
        id: 0x0023,
        name: "GetNumImportTitleContextsFiltered",
        run: Some(Am::get_num_import_title_contexts_filtered),
    },
    Command {
        id: 0x0024,
        name: "GetImportTitleContextListFiltered",
        run: Some(Am::get_import_title_context_list_filtered),
    },
    Command { id: 0x0025, name: "CheckContentRights", run: Some(Am::check_content_rights) },
    Command { id: 0x0026, name: "GetTicketLimitInfos", run: None },
    Command { id: 0x0027, name: "GetDemoLaunchInfos", run: None },
    Command { id: 0x0028, name: "ReadTwlBackupInfoEx", run: None },
    Command { id: 0x0029, name: "DeleteUserProgramsAtomically", run: None },
    Command { id: 0x002A, name: "GetNumExistingContentInfosSystem", run: None },
    Command { id: 0x002B, name: "ListExistingContentInfosSystem", run: None },
    Command { id: 0x002C, name: "GetProgramInfosIgnorePlatform", run: Some(Am::get_program_infos_ignore_platform) },
    Command {
        id: 0x002D,
        name: "CheckContentRightsIgnorePlatform",
        run: Some(Am::check_content_rights_ignore_platform),
    },
    Command { id: 0x0401, name: "UpdateFirmwareTo", run: None },
    Command { id: 0x0402, name: "BeginImportProgram", run: Some(Am::begin_import_program) },
    Command { id: 0x0403, name: "BeginImportProgramTemporarily", run: Some(Am::begin_import_program_temporarily) },
    Command { id: 0x0404, name: "CancelImportProgram", run: Some(Am::cancel_import_program) },
    Command { id: 0x0405, name: "EndImportProgram", run: Some(Am::end_import_program) },
    Command { id: 0x0406, name: "EndImportProgramWithoutCommit", run: Some(Am::end_import_program_without_commit) },
    Command { id: 0x0407, name: "CommitImportPrograms", run: Some(Am::commit_import_programs) },
    Command { id: 0x0408, name: "GetProgramInfoFromCia", run: Some(Am::get_program_info_from_cia) },
    Command { id: 0x0409, name: "GetSystemMenuDataFromCia", run: Some(Am::get_system_menu_data_from_cia) },
    Command { id: 0x040A, name: "GetDependencyListFromCia", run: Some(Am::get_dependency_list_from_cia) },
    Command { id: 0x040B, name: "GetTransferSizeFromCia", run: Some(Am::get_transfer_size_from_cia) },
    Command { id: 0x040C, name: "GetCoreVersionFromCia", run: Some(Am::get_core_version_from_cia) },
    Command { id: 0x040D, name: "GetRequiredSizeFromCia", run: Some(Am::get_required_size_from_cia) },
    Command {
        id: 0x040E,
        name: "CommitImportProgramsAndUpdateFirmwareAuto",
        run: Some(Am::commit_import_programs_and_update_firmware_auto),
    },
    Command { id: 0x040F, name: "UpdateFirmwareAuto", run: None },
    Command { id: 0x0410, name: "DeleteProgram", run: Some(Am::delete_program) },
    Command { id: 0x0411, name: "GetTwlProgramListForReboot", run: None },
    Command { id: 0x0412, name: "GetSystemUpdaterMutex", run: Some(Am::get_system_updater_mutex) },
    Command { id: 0x0413, name: "GetMetaSizeFromCia", run: Some(Am::get_meta_size_from_cia) },
    Command { id: 0x0414, name: "GetMetaDataFromCia", run: Some(Am::get_meta_data_from_cia) },
    Command { id: 0x0415, name: "CheckDemoLaunchRights", run: None },
    Command { id: 0x0416, name: "GetInternalTitleLocationInfo", run: None },
    Command { id: 0x0417, name: "PerpetuateAgbSaveData", run: None },
    Command { id: 0x0418, name: "BeginImportProgramForOverWrite", run: None },
    Command { id: 0x0419, name: "BeginImportSystemProgram", run: None },
    Command { id: 0x0801, name: "BeginImportTicket", run: Some(Am::begin_import_ticket) },
    Command { id: 0x0802, name: "CancelImportTicket", run: None },
    Command { id: 0x0803, name: "EndImportTicket", run: Some(Am::end_import_ticket) },
    Command { id: 0x0804, name: "BeginImportTitle", run: Some(Am::begin_import_title) },
    Command { id: 0x0805, name: "StopImportTitle", run: Some(Am::stop_import_title) },
    Command { id: 0x0806, name: "ResumeImportTitle", run: Some(Am::resume_import_title) },
    Command { id: 0x0807, name: "CancelImportTitle", run: Some(Am::cancel_import_title) },
    Command { id: 0x0808, name: "EndImportTitle", run: Some(Am::end_import_title) },
    Command { id: 0x0809, name: "CommitImportTitles", run: Some(Am::commit_import_titles) },
    Command { id: 0x080A, name: "BeginImportTmd", run: Some(Am::begin_import_tmd) },
    Command { id: 0x080B, name: "CancelImportTmd", run: None },
    Command { id: 0x080C, name: "EndImportTmd", run: Some(Am::end_import_tmd) },
    Command { id: 0x080D, name: "CreateImportContentContexts", run: Some(Am::create_import_content_contexts) },
    Command { id: 0x080E, name: "BeginImportContent", run: Some(Am::begin_import_content) },
    Command { id: 0x080F, name: "StopImportContent", run: Some(Am::stop_import_content) },
    Command { id: 0x0810, name: "ResumeImportContent", run: Some(Am::resume_import_content) },
    Command { id: 0x0811, name: "CancelImportContent", run: Some(Am::cancel_import_content) },
    Command { id: 0x0812, name: "EndImportContent", run: Some(Am::end_import_content) },
    Command {
        id: 0x0813,
        name: "GetNumCurrentImportContentContexts",
        run: Some(Am::get_num_current_import_content_contexts),
    },
    Command {
        id: 0x0814,
        name: "GetCurrentImportContentContextList",
        run: Some(Am::get_current_import_content_context_list),
    },
    Command { id: 0x0815, name: "GetCurrentImportContentContexts", run: Some(Am::get_current_import_content_contexts) },
    Command { id: 0x0816, name: "Sign", run: Some(Am::sign) },
    Command { id: 0x0817, name: "Verify", run: None },
    Command { id: 0x0818, name: "GetDeviceCert", run: Some(Am::get_device_cert) },
    Command { id: 0x0819, name: "ImportCertificates", run: Some(Am::import_certificates) },
    Command { id: 0x081A, name: "ImportCertificate", run: Some(Am::import_certificate) },
    Command {
        id: 0x081B,
        name: "CommitImportTitlesAndUpdateFirmwareAuto",
        run: Some(Am::commit_import_titles_and_update_firmware_auto),
    },
    Command { id: 0x081C, name: "DeleteTicketId", run: Some(Am::delete_ticket_id) },
    Command { id: 0x081D, name: "GetNumTicketIds", run: Some(Am::get_num_ticket_ids) },
    Command { id: 0x081E, name: "GetTicketIdList", run: Some(Am::get_ticket_id_list) },
    Command { id: 0x081F, name: "GetNumTicketsOfProgram", run: Some(Am::get_num_tickets_of_program) },
    Command { id: 0x0820, name: "ListTicketInfos", run: Some(Am::list_ticket_infos) },
    Command { id: 0x0821, name: "GetRightsOnlyTicketData", run: None },
    Command { id: 0x0822, name: "GetNumCurrentContentInfos", run: Some(Am::get_num_current_content_infos) },
    Command { id: 0x0823, name: "FindCurrentContentInfos", run: Some(Am::find_current_content_infos) },
    Command { id: 0x0824, name: "ListCurrentContentInfos", run: Some(Am::list_current_content_infos) },
    Command { id: 0x0825, name: "CalculateContextRequiredSize", run: Some(Am::calculate_context_required_size) },
    Command { id: 0x0826, name: "UpdateImportContentContexts", run: Some(Am::update_import_content_contexts) },
    Command { id: 0x0827, name: "DeleteAllDemoLaunchInfos", run: None },
    Command { id: 0x0828, name: "BeginImportTitleForOverWrite", run: None },
    Command { id: 0x0829, name: "ExportTicketWrapped", run: Some(Am::export_ticket_wrapped) },
];

static AM_SYS: &[Command<Am>] = &[
    Command { id: 0x0001, name: "GetNumPrograms", run: Some(Am::get_num_programs) },
    Command { id: 0x0002, name: "GetProgramList", run: Some(Am::get_program_list) },
    Command { id: 0x0003, name: "GetProgramInfos", run: Some(Am::get_program_infos) },
    Command { id: 0x0004, name: "DeleteUserProgram", run: Some(Am::delete_user_program) },
    Command { id: 0x0005, name: "GetProductCode", run: Some(Am::get_product_code) },
    Command { id: 0x0006, name: "GetStorageId", run: None },
    Command { id: 0x0007, name: "DeleteTicket", run: Some(Am::delete_ticket) },
    Command { id: 0x0008, name: "GetNumTickets", run: Some(Am::get_num_tickets) },
    Command { id: 0x0009, name: "GetTicketList", run: Some(Am::get_ticket_list) },
    Command { id: 0x000A, name: "GetDeviceID", run: Some(Am::get_device_id) },
    Command { id: 0x000B, name: "GetNumImportTitleContexts", run: Some(Am::get_num_import_title_contexts) },
    Command { id: 0x000C, name: "GetImportTitleContextList", run: Some(Am::get_import_title_context_list) },
    Command { id: 0x000D, name: "GetImportTitleContexts", run: Some(Am::get_import_title_contexts) },
    Command { id: 0x000E, name: "DeleteImportTitleContext", run: Some(Am::delete_import_title_context) },
    Command { id: 0x000F, name: "GetNumImportContentContexts", run: Some(Am::get_num_import_content_contexts) },
    Command { id: 0x0010, name: "GetImportContentContextList", run: Some(Am::get_import_content_context_list) },
    Command { id: 0x0011, name: "GetImportContentContexts", run: Some(Am::get_import_content_contexts) },
    Command { id: 0x0012, name: "DeleteImportContentContexts", run: None },
    Command { id: 0x0013, name: "NeedsCleanup", run: Some(Am::needs_cleanup) },
    Command { id: 0x0014, name: "DoCleanup", run: Some(Am::do_cleanup) },
    Command { id: 0x0015, name: "DeleteAllImportContexts", run: None },
    Command { id: 0x0016, name: "DeleteAllTemporaryPrograms", run: None },
    Command { id: 0x0017, name: "ImportTwlBackupLegacy", run: None },
    Command { id: 0x0018, name: "InitializeTitleDatabase", run: None },
    Command { id: 0x0019, name: "QueryAvailableTitleDatabase", run: Some(Am::query_available_title_database) },
    Command { id: 0x001A, name: "CalcTwlBackupSize", run: None },
    Command { id: 0x001B, name: "ExportTwlBackup", run: None },
    Command { id: 0x001C, name: "ImportTwlBackup", run: None },
    Command { id: 0x001D, name: "DeleteAllTwlUserPrograms", run: None },
    Command { id: 0x001E, name: "ReadTwlBackupInfo", run: None },
    Command { id: 0x001F, name: "DeleteAllExpiredUserPrograms", run: None },
    Command { id: 0x0020, name: "GetTwlArchiveResourceInfo", run: None },
    Command { id: 0x0021, name: "GetPersonalizedTicketInfoList", run: Some(Am::get_personalized_ticket_info_list) },
    Command { id: 0x0022, name: "DeleteAllImportContextsFiltered", run: None },
    Command {
        id: 0x0023,
        name: "GetNumImportTitleContextsFiltered",
        run: Some(Am::get_num_import_title_contexts_filtered),
    },
    Command {
        id: 0x0024,
        name: "GetImportTitleContextListFiltered",
        run: Some(Am::get_import_title_context_list_filtered),
    },
    Command { id: 0x0025, name: "CheckContentRights", run: Some(Am::check_content_rights) },
    Command { id: 0x0026, name: "GetTicketLimitInfos", run: None },
    Command { id: 0x0027, name: "GetDemoLaunchInfos", run: None },
    Command { id: 0x0028, name: "ReadTwlBackupInfoEx", run: None },
    Command { id: 0x0029, name: "DeleteUserProgramsAtomically", run: None },
    Command { id: 0x002A, name: "GetNumExistingContentInfosSystem", run: None },
    Command { id: 0x002B, name: "ListExistingContentInfosSystem", run: None },
    Command { id: 0x002C, name: "GetProgramInfosIgnorePlatform", run: Some(Am::get_program_infos_ignore_platform) },
    Command {
        id: 0x002D,
        name: "CheckContentRightsIgnorePlatform",
        run: Some(Am::check_content_rights_ignore_platform),
    },
    Command { id: 0x1001, name: "GetDLCContentInfoCount", run: Some(Am::get_dlc_content_info_count) },
    Command { id: 0x1002, name: "FindDLCContentInfos", run: Some(Am::find_dlc_content_infos) },
    Command { id: 0x1003, name: "ListDLCContentInfos", run: Some(Am::list_dlc_content_infos) },
    Command { id: 0x1004, name: "DeleteContents", run: Some(Am::delete_contents) },
    Command { id: 0x1005, name: "GetDLCTitleInfos", run: Some(Am::get_dlc_title_infos) },
    Command { id: 0x1006, name: "GetNumDataTitleTickets", run: None },
    Command { id: 0x1007, name: "ListDataTitleTicketInfos", run: Some(Am::list_data_title_ticket_infos) },
    Command { id: 0x1008, name: "GetItemRights", run: None },
    Command { id: 0x1009, name: "IsDataTitleInUse", run: Some(Am::is_data_title_in_use) },
    Command { id: 0x100A, name: "IsExternalTitleDatabaseInitialized", run: None },
    Command { id: 0x100B, name: "GetNumExistingContentInfos", run: None },
    Command { id: 0x100C, name: "ListExistingContentInfos", run: None },
    Command { id: 0x100D, name: "GetPatchTitleInfos", run: Some(Am::get_patch_title_infos) },
];

static AM_U: &[Command<Am>] = &[
    Command { id: 0x0001, name: "GetNumPrograms", run: Some(Am::get_num_programs) },
    Command { id: 0x0002, name: "GetProgramList", run: Some(Am::get_program_list) },
    Command { id: 0x0003, name: "GetProgramInfos", run: Some(Am::get_program_infos) },
    Command { id: 0x0004, name: "DeleteUserProgram", run: Some(Am::delete_user_program) },
    Command { id: 0x0005, name: "GetProductCode", run: Some(Am::get_product_code) },
    Command { id: 0x0006, name: "GetStorageId", run: None },
    Command { id: 0x0007, name: "DeleteTicket", run: Some(Am::delete_ticket) },
    Command { id: 0x0008, name: "GetNumTickets", run: Some(Am::get_num_tickets) },
    Command { id: 0x0009, name: "GetTicketList", run: Some(Am::get_ticket_list) },
    Command { id: 0x000A, name: "GetDeviceID", run: Some(Am::get_device_id) },
    Command { id: 0x000B, name: "GetNumImportTitleContexts", run: Some(Am::get_num_import_title_contexts) },
    Command { id: 0x000C, name: "GetImportTitleContextList", run: Some(Am::get_import_title_context_list) },
    Command { id: 0x000D, name: "GetImportTitleContexts", run: Some(Am::get_import_title_contexts) },
    Command { id: 0x000E, name: "DeleteImportTitleContext", run: Some(Am::delete_import_title_context) },
    Command { id: 0x000F, name: "GetNumImportContentContexts", run: Some(Am::get_num_import_content_contexts) },
    Command { id: 0x0010, name: "GetImportContentContextList", run: Some(Am::get_import_content_context_list) },
    Command { id: 0x0011, name: "GetImportContentContexts", run: Some(Am::get_import_content_contexts) },
    Command { id: 0x0012, name: "DeleteImportContentContexts", run: None },
    Command { id: 0x0013, name: "NeedsCleanup", run: Some(Am::needs_cleanup) },
    Command { id: 0x0014, name: "DoCleanup", run: Some(Am::do_cleanup) },
    Command { id: 0x0015, name: "DeleteAllImportContexts", run: None },
    Command { id: 0x0016, name: "DeleteAllTemporaryPrograms", run: None },
    Command { id: 0x0017, name: "ImportTwlBackupLegacy", run: None },
    Command { id: 0x0018, name: "InitializeTitleDatabase", run: None },
    Command { id: 0x0019, name: "QueryAvailableTitleDatabase", run: Some(Am::query_available_title_database) },
    Command { id: 0x001A, name: "CalcTwlBackupSize", run: None },
    Command { id: 0x001B, name: "ExportTwlBackup", run: None },
    Command { id: 0x001C, name: "ImportTwlBackup", run: None },
    Command { id: 0x001D, name: "DeleteAllTwlUserPrograms", run: None },
    Command { id: 0x001E, name: "ReadTwlBackupInfo", run: None },
    Command { id: 0x001F, name: "DeleteAllExpiredUserPrograms", run: None },
    Command { id: 0x0020, name: "GetTwlArchiveResourceInfo", run: None },
    Command { id: 0x0021, name: "GetPersonalizedTicketInfoList", run: Some(Am::get_personalized_ticket_info_list) },
    Command { id: 0x0022, name: "DeleteAllImportContextsFiltered", run: None },
    Command {
        id: 0x0023,
        name: "GetNumImportTitleContextsFiltered",
        run: Some(Am::get_num_import_title_contexts_filtered),
    },
    Command {
        id: 0x0024,
        name: "GetImportTitleContextListFiltered",
        run: Some(Am::get_import_title_context_list_filtered),
    },
    Command { id: 0x0025, name: "CheckContentRights", run: Some(Am::check_content_rights) },
    Command { id: 0x0026, name: "GetTicketLimitInfos", run: None },
    Command { id: 0x0027, name: "GetDemoLaunchInfos", run: None },
    Command { id: 0x0028, name: "ReadTwlBackupInfoEx", run: None },
    Command { id: 0x0029, name: "DeleteUserProgramsAtomically", run: None },
    Command { id: 0x002A, name: "GetNumExistingContentInfosSystem", run: None },
    Command { id: 0x002B, name: "ListExistingContentInfosSystem", run: None },
    Command { id: 0x002C, name: "GetProgramInfosIgnorePlatform", run: Some(Am::get_program_infos_ignore_platform) },
    Command {
        id: 0x002D,
        name: "CheckContentRightsIgnorePlatform",
        run: Some(Am::check_content_rights_ignore_platform),
    },
    Command { id: 0x0401, name: "UpdateFirmwareTo", run: None },
    Command { id: 0x0402, name: "BeginImportProgram", run: Some(Am::begin_import_program) },
    Command { id: 0x0403, name: "BeginImportProgramTemporarily", run: Some(Am::begin_import_program_temporarily) },
    Command { id: 0x0404, name: "CancelImportProgram", run: Some(Am::cancel_import_program) },
    Command { id: 0x0405, name: "EndImportProgram", run: Some(Am::end_import_program) },
    Command { id: 0x0406, name: "EndImportProgramWithoutCommit", run: Some(Am::end_import_program_without_commit) },
    Command { id: 0x0407, name: "CommitImportPrograms", run: Some(Am::commit_import_programs) },
    Command { id: 0x0408, name: "GetProgramInfoFromCia", run: Some(Am::get_program_info_from_cia) },
    Command { id: 0x0409, name: "GetSystemMenuDataFromCia", run: Some(Am::get_system_menu_data_from_cia) },
    Command { id: 0x040A, name: "GetDependencyListFromCia", run: Some(Am::get_dependency_list_from_cia) },
    Command { id: 0x040B, name: "GetTransferSizeFromCia", run: Some(Am::get_transfer_size_from_cia) },
    Command { id: 0x040C, name: "GetCoreVersionFromCia", run: Some(Am::get_core_version_from_cia) },
    Command { id: 0x040D, name: "GetRequiredSizeFromCia", run: Some(Am::get_required_size_from_cia) },
    Command {
        id: 0x040E,
        name: "CommitImportProgramsAndUpdateFirmwareAuto",
        run: Some(Am::commit_import_programs_and_update_firmware_auto),
    },
    Command { id: 0x040F, name: "UpdateFirmwareAuto", run: None },
    Command { id: 0x0410, name: "DeleteProgram", run: Some(Am::delete_program) },
    Command { id: 0x0411, name: "GetTwlProgramListForReboot", run: None },
    Command { id: 0x0412, name: "GetSystemUpdaterMutex", run: Some(Am::get_system_updater_mutex) },
    Command { id: 0x0413, name: "GetMetaSizeFromCia", run: Some(Am::get_meta_size_from_cia) },
    Command { id: 0x0414, name: "GetMetaDataFromCia", run: Some(Am::get_meta_data_from_cia) },
    Command { id: 0x0415, name: "CheckDemoLaunchRights", run: None },
    Command { id: 0x0416, name: "GetInternalTitleLocationInfo", run: None },
    Command { id: 0x0417, name: "PerpetuateAgbSaveData", run: None },
    Command { id: 0x0418, name: "BeginImportProgramForOverWrite", run: None },
    Command { id: 0x0419, name: "BeginImportSystemProgram", run: None },
];
