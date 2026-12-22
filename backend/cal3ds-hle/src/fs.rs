// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-user-service`: fs:USER service, archive manager, FSFile and FSDirectory sessions.
//!
//! `fs:USER` and the sessions of the files and directories it opens. `Target::object` of a `File` or `Directory`
//! session is its key in the module. Formats and archives are in `cal3ds-fs`.

use cal3ds_api::ObjId;
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_fs::archive::{
    ArchiveDirectory, ArchiveFactory, ArchiveFile, ArchiveId, ArchivePath, FormatInfo, MediaType, Mode,
};
use cal3ds_fs::ncch_archive::SelfNcch;
use cal3ds_fs::save::SecureValueBackend;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct ProgramInfo {
    pub program_id: u64,
    pub media: MediaType,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug)]
pub struct ProductInfo {
    pub code: [u8; 0x10],
    pub maker: u16,
    pub remaster: u16,
}

/// Open archives and the factories behind their ids.
pub struct ArchiveManager {
    _private: (),
}

impl ArchiveManager {
    /// Titles register their own content here for `SelfNCCH`.
    pub fn self_ncch(&self) -> &Arc<SelfNcch> {
        todo!("fs-user-service")
    }
    /// Replaces the factory of an id; Artic does.
    pub fn register(&mut self, id: ArchiveId, factory: Arc<dyn ArchiveFactory>) {
        todo!("fs-user-service")
    }
    pub fn open(&mut self, id: ArchiveId, path: &ArchivePath, program_id: u64) -> KResult<u64> {
        todo!("fs-user-service")
    }
    pub fn close(&mut self, archive: u64) -> KResult {
        todo!("fs-user-service")
    }
    pub fn open_file(
        &mut self,
        archive: u64,
        path: &ArchivePath,
        mode: Mode,
        attributes: u32,
    ) -> KResult<Box<dyn ArchiveFile>> {
        todo!("fs-user-service")
    }
    pub fn open_directory(&mut self, archive: u64, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        todo!("fs-user-service")
    }
    pub fn format(&mut self, id: ArchiveId, path: &ArchivePath, info: &FormatInfo, program_id: u64) -> KResult {
        todo!("fs-user-service")
    }
}

pub struct Fs {
    _private: (),
}
impl Module for Fs {
    const NAME: &'static str = "FS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "fs:USER", kind: PortKind::Service, max_sessions: 30, commands: FS_USER },
        Port { name: "", kind: PortKind::Session, max_sessions: 1, commands: FILE },
        Port { name: "", kind: PortKind::Session, max_sessions: 1, commands: DIRECTORY },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        todo!("fs-user-service")
    }
}
impl State for Fs {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("fs-user-service")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("fs-user-service")
    }
}
impl Fs {
    pub fn archives(&mut self) -> &mut ArchiveManager {
        todo!("fs-user-service")
    }
    /// The loader tells which title a process runs, before it runs.
    pub fn register_program(&mut self, process_id: u32, info: ProgramInfo) {
        todo!("fs-user-service")
    }
    pub fn program(&self, process_id: u32) -> Option<&ProgramInfo> {
        todo!("fs-user-service")
    }
    pub fn register_product(&mut self, process_id: u32, product: ProductInfo) {
        todo!("fs-user-service")
    }
    /// The card in the slot, or none.
    pub fn set_gamecard(&mut self, path: Option<PathBuf>) {
        todo!("fs-user-service")
    }
    pub fn gamecard(&self) -> Option<&Path> {
        todo!("fs-user-service")
    }
    pub fn set_secure_values(&mut self, store: Arc<dyn SecureValueBackend>) {
        todo!("fs-user-service")
    }
    /// A session on an open file, for `am` (CIA and content imports) and other services that hand files out.
    pub fn open_file_session(&mut self, m: &mut Machine, file: Box<dyn ArchiveFile>) -> KResult<ObjId> {
        todo!("fs-user-service")
    }
    /// Takes back a file from the session a guest passed in.
    pub fn file_of_session(&mut self, m: &mut Machine, session: ObjId) -> KResult<&mut dyn ArchiveFile> {
        todo!("fs-user-service")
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
    Command { id: 0x083D, name: "CheckAuthorityToAccessExtSaveData", run: None },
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
    Command { id: 0x0868, name: "GetMediaType", run: None },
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

// Handlers of the tables above.
impl Fs {
    fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn open_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn open_file_directly(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn delete_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn rename_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn delete_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn delete_directory_recursively(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn create_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn create_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn rename_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn open_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn open_archive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn control_archive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn close_archive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn format_this_user_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn create_legacy_system_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_free_bytes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_card_type(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_sdmc_archive_resource(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_nand_archive_resource(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn is_sdmc_detected(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn is_sdmc_writeable(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn card_slot_is_inserted(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_product_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_program_launch_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn obsoleted_create_ext_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn obsoleted_delete_ext_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_special_content_index(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_format_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_archive_resource(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn export_integrity_verification_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn format_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn create_ext_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn delete_ext_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn create_system_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn delete_system_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn initialize_with_sdk_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn set_priority_user(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_set_priority(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_priority_user(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_get_priority(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn obsoleted_set_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn obsoleted_get_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn control_secure_save(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn set_this_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_this_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn set_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn add_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn delete_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_num_seeds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn set_unknown0x80_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn get_unknown0x80_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_open_sub_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_read(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn directory_read(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_write(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_get_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_set_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_close(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn directory_close(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_flush(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
    fn file_open_link_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("fs-user-service")
    }
}
