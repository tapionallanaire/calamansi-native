// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/fs (archive, directory, file, fs_user). Copyright Citra / Azahar Emulator
// Project contributors.
//! Unit `fs-user-service`: fs:USER service, archive manager, FSFile and FSDirectory sessions.
//!
//! `fs:USER` and the sessions of the files and directories it opens. `Target::object` of a `File` or `Directory`
//! session is its key in the module. Formats and archives are in `cal3ds-fs`.
//!
//! # Workers
//!
//! With `async_fs_operations`, or if an archive or file is slow, work goes to the one worker of [`Lane::Files`]. It gets
//! its own references to the archive or file when the request comes in, so the module is not needed there. Requests on
//! one thread stay in order, as in the C++.
//!
//! # States
//!
//! A state has for each open file where it came from. One that is still open under its key stays, and any other is opened
//! again, without creating it.
//!
//! [`Lane::Files`]: cal3ds_kernel::ipc::Lane::Files

mod archives;
mod sessions;
#[cfg(test)]
mod tests;
mod user;

pub use archives::ArchiveManager;
pub use sessions::SessionFile;

use cal3ds_api::{KRef, KResult, ObjId, State, StateError, StateReader, StateWriter};
use cal3ds_common::files::{UserDirs, UserPath};
use cal3ds_fs::archive::{ArchiveFile, ArchivePath, MediaType};
use cal3ds_fs::save::{SecureValueBackend, default_secure_values};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::{INVALID_HANDLE, SESSION_CLOSED};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy, Target};
use cal3ds_kernel::ipc::{ClientSession, ServerSession};
use sessions::{DIRECTORY_PORT, Directory, FILE_PORT, File, Slot};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct ProgramInfo {
    pub program_id: u64,
    /// Of its extra save data, or 0. `boss` finds the files of SpotPass by it.
    pub ext_data_id: u64,
    /// [`Fs::media_of`] its path.
    pub media: MediaType,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug)]
pub struct ProductInfo {
    pub code: [u8; 0x10],
    pub maker: u16,
    pub remaster: u16,
}

/// Where an installed title is, by its file; `None` for a file from elsewhere (`IsInstalledApplication`). The app asks this
/// before there is a machine.
pub fn installed_on(dirs: &UserDirs, path: &Path) -> Option<MediaType> {
    if path.starts_with(dirs.path(UserPath::Nand).join("title")) {
        Some(MediaType::Nand)
    } else if path.starts_with(dirs.path(UserPath::Sdmc).join("Nintendo 3DS")) {
        Some(MediaType::Sdmc)
    } else {
        None
    }
}

pub struct Fs {
    archives: ArchiveManager,
    secure_values: Arc<dyn SecureValueBackend>,
    programs: BTreeMap<u32, ProgramInfo>,
    products: BTreeMap<u32, ProductInfo>,
    gamecard: Option<PathBuf>,
    registered_gamecard: Option<PathBuf>,
    priority: u32,
    run_ahead: bool,
    /// The title behind each session of `fs:USER`.
    clients: BTreeMap<ObjId, u64>,
    next_object: u32,
    files: BTreeMap<u32, File>,
    slots: BTreeMap<ObjId, Slot>,
    directories: BTreeMap<u32, Directory>,
}
impl Module for Fs {
    const NAME: &'static str = "FS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "fs:USER", kind: PortKind::Service, max_sessions: 30, commands: FS_USER },
        Port { name: "", kind: PortKind::Session, max_sessions: 1, commands: FILE },
        Port { name: "", kind: PortKind::Session, max_sessions: 1, commands: DIRECTORY },
    ];
    /// In each checkpoint, because an archive that was opened in a frame that is taken back belongs to no session.
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: true, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        Self {
            archives: ArchiveManager::new(m),
            secure_values: default_secure_values(&m.dirs),
            programs: BTreeMap::new(),
            products: BTreeMap::new(),
            gamecard: None,
            registered_gamecard: None,
            priority: u32::MAX,
            run_ahead: false,
            clients: BTreeMap::new(),
            next_object: 1,
            files: BTreeMap::new(),
            slots: BTreeMap::new(),
            directories: BTreeMap::new(),
        }
    }
    fn closed(&mut self, _m: &mut Machine, target: Target, session: ObjId) {
        match target.port {
            FILE_PORT => {
                self.slots.remove(&session);
                if !self.slots.values().any(|slot| slot.object == target.object) {
                    self.files.remove(&target.object);
                }
            }
            DIRECTORY_PORT => drop(self.directories.remove(&target.object)),
            _ => drop(self.clients.remove(&session)),
        }
    }
}
/// Not in it: the card in the slot, secure values, and what the loader registers in [`ArchiveManager`].
impl State for Fs {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.priority);
        w.pod(&(self.programs.len() as u32));
        for (process, info) in &self.programs {
            w.pod(&[*process, info.media as u32]);
            w.pod(&[info.program_id, info.ext_data_id]);
            w.text(&info.path.to_string_lossy());
        }
        w.pod(&(self.products.len() as u32));
        for (process, product) in &self.products {
            w.pod(process);
            w.pod(&product.code);
            w.pod(&[product.maker, product.remaster]);
        }
        w.flag(self.registered_gamecard.is_some());
        if let Some(path) = &self.registered_gamecard {
            w.text(&path.to_string_lossy());
        }
        w.pod(&(self.clients.len() as u32));
        for (session, program_id) in &self.clients {
            w.pod(session);
            w.pod(program_id);
        }
        self.archives.save(w);
        self.save_sessions(w);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.priority = r.pod()?;
        let programs = (0..r.pod::<u32>()?).map(|_| {
            let [process, media] = r.pod()?;
            let media = archives::media_type(media).ok_or(StateError::Invalid("unknown media type"))?;
            let [program_id, ext_data_id] = r.pod()?;
            Ok((process, ProgramInfo { program_id, ext_data_id, media, path: r.text()?.into() }))
        });
        self.programs = programs.collect::<Result<_, StateError>>()?;
        let products = (0..r.pod::<u32>()?).map(|_| {
            let (process, code) = (r.pod()?, r.pod()?);
            let [maker, remaster] = r.pod()?;
            Ok((process, ProductInfo { code, maker, remaster }))
        });
        self.products = products.collect::<Result<_, StateError>>()?;
        self.registered_gamecard = if r.flag()? { Some(r.text()?.into()) } else { None };
        let clients = (0..r.pod::<u32>()?).map(|_| Ok((r.pod()?, r.pod()?)));
        self.clients = clients.collect::<Result<_, StateError>>()?;
        self.archives.load(r)?;
        self.load_sessions(r)
    }
}
impl Fs {
    pub fn archives(&mut self) -> &mut ArchiveManager {
        &mut self.archives
    }
    /// Where a title is, by its file (`RegisterProgramInfo` and `GetMediaTypeFromPath`). One that is not installed is a
    /// game card.
    pub fn media_of(&self, path: &Path) -> MediaType {
        let is_in_slot = self.gamecard.as_deref() == Some(path);
        installed_on(&self.archives.dirs, path).filter(|_| !is_in_slot).unwrap_or(MediaType::GameCard)
    }
    /// The loader tells which title a process runs, before it runs.
    pub fn register_program(&mut self, process_id: u32, info: ProgramInfo) {
        if info.media == MediaType::GameCard {
            self.registered_gamecard = Some(info.path.clone());
        }
        self.programs.insert(process_id, info);
    }
    pub fn program(&self, process_id: u32) -> Option<&ProgramInfo> {
        self.programs.get(&process_id)
    }
    /// The file that content of [`MediaType::GameCard`] is read from: the last title that ran and is not installed
    /// (`GetRegisteredGamecardPath`). There need not be a card in the slot.
    pub fn registered_gamecard(&self) -> Option<&Path> {
        self.registered_gamecard.as_deref()
    }
    pub fn register_product(&mut self, process_id: u32, product: ProductInfo) {
        self.products.insert(process_id, product);
    }
    /// The card in the slot, or none.
    pub fn set_gamecard(&mut self, path: Option<PathBuf>) {
        *self.archives.ncch_sources().game_card.write() = path.clone();
        self.gamecard = path;
    }
    pub fn gamecard(&self) -> Option<&Path> {
        self.gamecard.as_deref()
    }
    pub fn set_secure_values(&mut self, store: Arc<dyn SecureValueBackend>) {
        self.secure_values = store;
    }
    /// Whether Run-Ahead runs, in real frames as well. Small reads of slow files then end at once, because a checkpoint
    /// cannot be taken while one is under way.
    pub fn set_run_ahead(&mut self, active: bool) {
        self.run_ahead = active;
    }

    /// A session on an open file, for `am` (CIA and content imports) and other services that hand files out.
    ///
    /// A save state cannot open such a file again.
    pub fn open_file_session(&mut self, m: &mut Machine, file: Box<dyn ArchiveFile>) -> KResult<KRef> {
        let module = m.module_id::<Self>().ok_or(INVALID_HANDLE)?;
        Ok(self.serve_file(m, module, File::new(file.into(), None)))
    }
    /// A session on a part of a file of the SD card, for reading (`ConnectSubFile`). A state opens it again.
    pub(crate) fn open_sdmc_part(&mut self, m: &mut Machine, path: String, offset: u64, size: u64) -> KResult<KRef> {
        let module = m.module_id::<Self>().ok_or(INVALID_HANDLE)?;
        self.serve_sdmc_part(m, module, ArchivePath::Char(path), offset, size)
    }
    /// Takes back a file from the session a guest passed in. Fails while a worker uses the file;
    /// [`session_file`](Self::session_file) does not, and tells which part of the file the session has.
    pub fn file_of_session(&mut self, m: &mut Machine, session: ObjId) -> KResult<&mut dyn ArchiveFile> {
        let object = self.slot_of_client(m, session)?.object;
        let file = self.files.get_mut(&object).ok_or(INVALID_HANDLE)?;
        Arc::get_mut(&mut file.file).ok_or(INVALID_HANDLE)
    }
    /// What `am` does with a file session of the guest (`GetSessionFileOffset`, `GetSessionFileSize`).
    pub fn session_file(&self, m: &Machine, session: ObjId) -> KResult<SessionFile> {
        let slot = self.slot_of_client(m, session)?;
        let file = self.files.get(&slot.object).ok_or(INVALID_HANDLE)?;
        Ok(SessionFile { file: file.file.clone(), offset: slot.offset, size: slot.size })
    }
    fn slot_of_client(&self, m: &Machine, session: ObjId) -> KResult<&Slot> {
        let client = m.kernel.get::<ClientSession>(session).ok_or(INVALID_HANDLE)?;
        let server = client.server.ok_or(SESSION_CLOSED)?;
        let target = m.kernel.get::<ServerSession>(server).ok_or(SESSION_CLOSED)?.hle;
        if target.is_none_or(|target| Some(target.module) != m.module_id::<Self>() || target.port != FILE_PORT) {
            log::error!(target: "Service.FS", "Session {session:?} is not one of a file");
            return Err(INVALID_HANDLE);
        }
        self.slots.get(&server).ok_or(INVALID_HANDLE)
    }
}

static FS_USER: &[Command<Fs>] = &[
    Command { id: 0x0001, name: "Dummy1", run: None },
    Command { id: 0x0401, name: "Control", run: None },
    Command { id: 0x0801, name: "Initialize", run: Some(Fs::initialize) },
    Command { id: 0x0802, name: "OpenFile", run: Some(Fs::open_file) },
    Command { id: 0x0803, name: "OpenFileDirectly", run: Some(Fs::open_file_directly) },
    Command { id: 0x0804, name: "DeleteFile", run: Some(Fs::delete_file) },
    Command { id: 0x0805, name: "RenameFile", run: Some(Fs::rename_file) },
    Command { id: 0x0806, name: "DeleteDirectory", run: Some(Fs::delete_directory) },
    Command { id: 0x0807, name: "DeleteDirectoryRecursively", run: Some(Fs::delete_directory_recursively) },
    Command { id: 0x0808, name: "CreateFile", run: Some(Fs::create_file) },
    Command { id: 0x0809, name: "CreateDirectory", run: Some(Fs::create_directory) },
    Command { id: 0x080A, name: "RenameDirectory", run: Some(Fs::rename_directory) },
    Command { id: 0x080B, name: "OpenDirectory", run: Some(Fs::open_directory) },
    Command { id: 0x080C, name: "OpenArchive", run: Some(Fs::open_archive) },
    Command { id: 0x080D, name: "ControlArchive", run: Some(Fs::control_archive) },
    Command { id: 0x080E, name: "CloseArchive", run: Some(Fs::close_archive) },
    Command { id: 0x080F, name: "FormatThisUserSaveData", run: Some(Fs::format_this_user_save_data) },
    Command { id: 0x0810, name: "CreateLegacySystemSaveData", run: Some(Fs::create_legacy_system_save_data) },
    Command { id: 0x0811, name: "DeleteSystemSaveData", run: None },
    Command { id: 0x0812, name: "GetFreeBytes", run: Some(Fs::get_free_bytes) },
    Command { id: 0x0813, name: "GetCardType", run: Some(Fs::get_card_type) },
    Command { id: 0x0814, name: "GetSdmcArchiveResource", run: Some(Fs::get_sdmc_archive_resource) },
    Command { id: 0x0815, name: "GetNandArchiveResource", run: Some(Fs::get_nand_archive_resource) },
    Command { id: 0x0816, name: "GetSdmcFatfsError", run: None },
    Command { id: 0x0817, name: "IsSdmcDetected", run: Some(Fs::is_sdmc_detected) },
    Command { id: 0x0818, name: "IsSdmcWritable", run: Some(Fs::is_sdmc_writeable) },
    Command { id: 0x0819, name: "GetSdmcCid", run: None },
    Command { id: 0x081A, name: "GetNandCid", run: None },
    Command { id: 0x081B, name: "GetSdmcSpeedInfo", run: None },
    Command { id: 0x081C, name: "GetNandSpeedInfo", run: None },
    Command { id: 0x081D, name: "GetSdmcLog", run: None },
    Command { id: 0x081E, name: "GetNandLog", run: None },
    Command { id: 0x081F, name: "ClearSdmcLog", run: None },
    Command { id: 0x0820, name: "ClearNandLog", run: None },
    Command { id: 0x0821, name: "CardSlotIsInserted", run: Some(Fs::card_slot_is_inserted) },
    Command { id: 0x0822, name: "CardSlotPowerOn", run: None },
    Command { id: 0x0823, name: "CardSlotPowerOff", run: None },
    Command { id: 0x0824, name: "CardSlotGetCardIFPowerStatus", run: None },
    Command { id: 0x0825, name: "CardNorDirectCommand", run: None },
    Command { id: 0x0826, name: "CardNorDirectCommandWithAddress", run: None },
    Command { id: 0x0827, name: "CardNorDirectRead", run: None },
    Command { id: 0x0828, name: "CardNorDirectReadWithAddress", run: None },
    Command { id: 0x0829, name: "CardNorDirectWrite", run: None },
    Command { id: 0x082A, name: "CardNorDirectWriteWithAddress", run: None },
    Command { id: 0x082B, name: "CardNorDirectRead_4xIO", run: None },
    Command { id: 0x082C, name: "CardNorDirectCpuWriteWithoutVerify", run: None },
    Command { id: 0x082D, name: "CardNorDirectSectorEraseWithoutVerify", run: None },
    Command { id: 0x082E, name: "GetProductInfo", run: Some(Fs::get_product_info) },
    Command { id: 0x082F, name: "GetProgramLaunchInfo", run: Some(Fs::get_program_launch_info) },
    Command { id: 0x0830, name: "Obsoleted_3_0_CreateExtSaveData", run: Some(Fs::obsoleted_create_ext_save_data) },
    Command { id: 0x0831, name: "CreateSharedExtSaveData", run: None },
    Command { id: 0x0832, name: "ReadExtSaveDataIcon", run: None },
    Command { id: 0x0833, name: "EnumerateExtSaveData", run: None },
    Command { id: 0x0834, name: "EnumerateSharedExtSaveData", run: None },
    Command { id: 0x0835, name: "Obsoleted_3_0_DeleteExtSaveData", run: Some(Fs::obsoleted_delete_ext_save_data) },
    Command { id: 0x0836, name: "DeleteSharedExtSaveData", run: None },
    Command { id: 0x0837, name: "SetCardSpiBaudRate", run: None },
    Command { id: 0x0838, name: "SetCardSpiBusMode", run: None },
    Command { id: 0x0839, name: "SendInitializeInfoTo9", run: None },
    Command { id: 0x083A, name: "GetSpecialContentIndex", run: Some(Fs::get_special_content_index) },
    Command { id: 0x083B, name: "GetLegacyRomHeader", run: None },
    Command { id: 0x083C, name: "GetLegacyBannerData", run: None },
    Command { id: 0x083D, name: "CheckAuthorityToAccessExtSaveData", run: Some(Fs::check_authority) },
    Command { id: 0x083E, name: "QueryTotalQuotaSize", run: None },
    Command { id: 0x083F, name: "GetExtDataBlockSize", run: None },
    Command { id: 0x0840, name: "AbnegateAccessRight", run: None },
    Command { id: 0x0841, name: "DeleteSdmcRoot", run: None },
    Command { id: 0x0842, name: "DeleteAllExtSaveDataOnNand", run: None },
    Command { id: 0x0843, name: "InitializeCtrFileSystem", run: None },
    Command { id: 0x0844, name: "CreateSeed", run: None },
    Command { id: 0x0845, name: "GetFormatInfo", run: Some(Fs::get_format_info) },
    Command { id: 0x0846, name: "GetLegacyRomHeader2", run: None },
    Command { id: 0x0847, name: "FormatCtrCardUserSaveData", run: None },
    Command { id: 0x0848, name: "GetSdmcCtrRootPath", run: None },
    Command { id: 0x0849, name: "GetArchiveResource", run: Some(Fs::get_archive_resource) },
    Command { id: 0x084A, name: "ExportIntegrityVerificationSeed", run: Some(Fs::export_integrity_verification_seed) },
    Command { id: 0x084B, name: "ImportIntegrityVerificationSeed", run: None },
    Command { id: 0x084C, name: "FormatSaveData", run: Some(Fs::format_save_data) },
    Command { id: 0x084D, name: "GetLegacySubBannerData", run: None },
    Command { id: 0x084E, name: "UpdateSha256Context", run: None },
    Command { id: 0x084F, name: "ReadSpecialFile", run: None },
    Command { id: 0x0850, name: "GetSpecialFileSize", run: None },
    Command { id: 0x0851, name: "CreateExtSaveData", run: Some(Fs::create_ext_save_data) },
    Command { id: 0x0852, name: "DeleteExtSaveData", run: Some(Fs::delete_ext_save_data) },
    Command { id: 0x0853, name: "ReadExtSaveDataIcon", run: None },
    Command { id: 0x0854, name: "GetExtDataBlockSize", run: None },
    Command { id: 0x0855, name: "EnumerateExtSaveData", run: None },
    Command { id: 0x0856, name: "CreateSystemSaveData", run: Some(Fs::create_system_save_data) },
    Command { id: 0x0857, name: "DeleteSystemSaveData", run: Some(Fs::delete_system_save_data) },
    Command { id: 0x0858, name: "StartDeviceMoveAsSource", run: None },
    Command { id: 0x0859, name: "StartDeviceMoveAsDestination", run: None },
    Command { id: 0x085A, name: "SetArchivePriority", run: None },
    Command { id: 0x085B, name: "GetArchivePriority", run: None },
    Command { id: 0x085C, name: "SetCtrCardLatencyParameter", run: None },
    Command { id: 0x085D, name: "SetFsCompatibilityInfo", run: None },
    Command { id: 0x085E, name: "ResetCardCompatibilityParameter", run: None },
    Command { id: 0x085F, name: "SwitchCleanupInvalidSaveData", run: None },
    Command { id: 0x0860, name: "EnumerateSystemSaveData", run: None },
    Command { id: 0x0861, name: "InitializeWithSdkVersion", run: Some(Fs::initialize_with_sdk_version) },
    Command { id: 0x0862, name: "SetPriority", run: Some(Fs::set_priority_user) },
    Command { id: 0x0863, name: "GetPriority", run: Some(Fs::get_priority_user) },
    Command { id: 0x0864, name: "GetNandInfo", run: None },
    Command { id: 0x0865, name: "SetSaveDataSecureValue", run: Some(Fs::obsoleted_set_save_data_secure_value) },
    Command { id: 0x0866, name: "GetSaveDataSecureValue", run: Some(Fs::obsoleted_get_save_data_secure_value) },
    Command { id: 0x0867, name: "ControlSecureSave", run: Some(Fs::control_secure_save) },
    Command { id: 0x0868, name: "GetMediaType", run: Some(Fs::get_media_type) },
    Command { id: 0x0869, name: "GetNandEraseCount", run: None },
    Command { id: 0x086A, name: "ReadNandReport", run: None },
    Command { id: 0x086E, name: "SetThisSaveDataSecureValue", run: Some(Fs::set_this_save_data_secure_value) },
    Command { id: 0x086F, name: "GetThisSaveDataSecureValue", run: Some(Fs::get_this_save_data_secure_value) },
    Command { id: 0x0875, name: "SetSaveDataSecureValue", run: Some(Fs::set_save_data_secure_value) },
    Command { id: 0x0876, name: "GetSaveDataSecureValue", run: Some(Fs::get_save_data_secure_value) },
    Command { id: 0x087A, name: "AddSeed", run: Some(Fs::add_seed) },
    Command { id: 0x087B, name: "GetSeed", run: Some(Fs::get_seed) },
    Command { id: 0x087C, name: "GetSeed", run: Some(Fs::delete_seed) },
    Command { id: 0x087D, name: "GetNumSeeds", run: Some(Fs::get_num_seeds) },
    Command { id: 0x0880, name: "SetUnknown0x80Data", run: Some(Fs::set_unknown0x80_data) },
    Command { id: 0x0881, name: "GetUnknown0x80Data", run: Some(Fs::get_unknown0x80_data) },
    Command { id: 0x0886, name: "CheckUpdatedDat", run: None },
];

static FILE: &[Command<Fs>] = &[
    Command { id: 0x0801, name: "OpenSubFile", run: Some(Fs::file_open_sub_file) },
    Command { id: 0x0802, name: "Read", run: Some(Fs::file_read) },
    Command { id: 0x0803, name: "Write", run: Some(Fs::file_write) },
    Command { id: 0x0804, name: "GetSize", run: Some(Fs::file_get_size) },
    Command { id: 0x0805, name: "SetSize", run: Some(Fs::file_set_size) },
    Command { id: 0x0808, name: "Close", run: Some(Fs::file_close) },
    Command { id: 0x0809, name: "Flush", run: Some(Fs::file_flush) },
    Command { id: 0x080A, name: "SetPriority", run: Some(Fs::file_set_priority) },
    Command { id: 0x080B, name: "GetPriority", run: Some(Fs::file_get_priority) },
    Command { id: 0x080C, name: "OpenLinkFile", run: Some(Fs::file_open_link_file) },
];

static DIRECTORY: &[Command<Fs>] = &[
    Command { id: 0x0801, name: "Read", run: Some(Fs::directory_read) },
    Command { id: 0x0802, name: "Close", run: Some(Fs::directory_close) },
];
