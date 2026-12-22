// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-am-ipc`: AM services am:app, am:net, am:sys, am:u.
//!
//! `am:app`, `am:net`, `am:sys` and `am:u`: the commands of the title manager (`am.cpp` lines 2119 to 5895).
//! What they install and read is in `am_install`.

use crate::am_install::BundledCias;
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_net::artic::Client;
use std::path::Path;
use std::sync::Arc;

pub struct Am {
    _private: (),
}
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
        todo!("svc-a-am-ipc")
    }
}
impl State for Am {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-am-ipc")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-am-ipc")
    }
}
impl Am {
    pub fn scan_for_all_titles(&mut self, m: &mut Machine) {
        todo!("svc-a-am-ipc")
    }
    pub fn use_artic_client(&mut self, client: Arc<Client>) {
        todo!("svc-a-am-ipc")
    }
    /// A bundle holds its update and DLC beside the game; `am` lists them as installed titles.
    pub fn register_bundle(&mut self, path: &Path) -> bool {
        todo!("svc-a-am-ipc")
    }
    pub fn bundle(&self) -> &BundledCias {
        todo!("svc-a-am-ipc")
    }
    /// Device id of an Old or a New 3DS, whatever the settings say.
    pub fn force_device_id(&mut self, new_3ds: bool) {
        todo!("svc-a-am-ipc")
    }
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

// Handlers of the tables above.
impl Am {
    fn get_dlc_content_info_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn find_dlc_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn list_dlc_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn delete_contents(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_dlc_title_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn list_data_title_ticket_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn is_data_title_in_use(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_patch_title_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_programs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_program_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_program_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn delete_user_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_product_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn delete_ticket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_tickets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_ticket_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_device_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_import_title_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_import_title_context_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_import_title_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn delete_import_title_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_import_content_context_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn needs_cleanup(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn do_cleanup(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn query_available_title_database(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_personalized_ticket_info_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_import_title_contexts_filtered(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_import_title_context_list_filtered(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn check_content_rights(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_program_infos_ignore_platform(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn check_content_rights_ignore_platform(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn begin_import_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn begin_import_program_temporarily(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn cancel_import_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn end_import_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn end_import_program_without_commit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn commit_import_programs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_program_info_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_system_menu_data_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_dependency_list_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_transfer_size_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_core_version_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_required_size_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn commit_import_programs_and_update_firmware_auto(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn delete_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_system_updater_mutex(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_meta_size_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_meta_data_from_cia(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn begin_import_ticket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn end_import_ticket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn begin_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn stop_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn resume_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn cancel_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn end_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn commit_import_titles(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn begin_import_tmd(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn end_import_tmd(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn create_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn begin_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn stop_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn resume_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn cancel_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn end_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_current_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_current_import_content_context_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_current_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn sign(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_device_cert(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn import_certificates(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn import_certificate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn commit_import_titles_and_update_firmware_auto(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn delete_ticket_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_ticket_ids(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_ticket_id_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_tickets_of_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn list_ticket_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn get_num_current_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn find_current_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn list_current_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn calculate_context_required_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn update_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
    fn export_ticket_wrapped(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-am-ipc")
    }
}
