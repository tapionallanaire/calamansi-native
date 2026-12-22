// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-system-stubs`: news, nim, ndm, mcu and mvd system services.
//!
//! `nim:aoc`, `nim:s` and `nim:u`: the eShop.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Nim {
    _private: (),
}
impl Module for Nim {
    const NAME: &'static str = "NIM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "nim:aoc", kind: PortKind::Service, max_sessions: 2, commands: NIM_AOC },
        Port { name: "nim:s", kind: PortKind::Service, max_sessions: 1, commands: NIM_S },
        Port { name: "nim:u", kind: PortKind::Service, max_sessions: 2, commands: NIM_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-system-stubs")
    }
}
impl State for Nim {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-system-stubs")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-system-stubs")
    }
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
    Command { id: 0x0001, name: "StartNetworkUpdate", run: Some(Nim::start_network_update) },
    Command { id: 0x0002, name: "GetProgress", run: Some(Nim::get_progress) },
    Command { id: 0x0003, name: "Cancel", run: Some(Nim::cancel) },
    Command { id: 0x0004, name: "CommitSystemTitles", run: Some(Nim::commit_system_titles) },
    Command { id: 0x0005, name: "GetBackgroundEventForMenu", run: Some(Nim::get_background_event_for_menu) },
    Command { id: 0x0006, name: "GetBackgroundEventForNews", run: Some(Nim::get_background_event_for_news) },
    Command { id: 0x0007, name: "FormatSaveData", run: Some(Nim::format_save_data) },
    Command { id: 0x0008, name: "GetCustomerSupportCode", run: Some(Nim::get_customer_support_code) },
    Command { id: 0x0009, name: "IsCommittableAllSystemTitles", run: Some(Nim::is_committable_all_system_titles) },
    Command { id: 0x000A, name: "GetBackgroundProgress", run: Some(Nim::get_background_progress) },
    Command { id: 0x000B, name: "GetSavedHash", run: Some(Nim::get_saved_hash) },
    Command { id: 0x000C, name: "UnregisterTask", run: Some(Nim::unregister_task) },
    Command { id: 0x000D, name: "IsRegistered", run: Some(Nim::is_registered) },
    Command { id: 0x000E, name: "FindTaskInfo", run: Some(Nim::find_task_info) },
    Command { id: 0x000F, name: "GetTaskInfos", run: Some(Nim::get_task_infos) },
    Command { id: 0x0010, name: "DeleteUnmanagedContexts", run: Some(Nim::delete_unmanaged_contexts) },
    Command {
        id: 0x0011,
        name: "UpdateAutoTitleDownloadTasksAsync",
        run: Some(Nim::update_auto_title_download_tasks_async),
    },
    Command {
        id: 0x0012,
        name: "StartPendingAutoTitleDownloadTasksAsync",
        run: Some(Nim::start_pending_auto_title_download_tasks_async),
    },
    Command { id: 0x0013, name: "GetAsyncResult", run: Some(Nim::get_async_result) },
    Command { id: 0x0014, name: "CancelAsyncCall", run: Some(Nim::cancel_async_call) },
    Command {
        id: 0x0015,
        name: "IsPendingAutoTitleDownloadTasks",
        run: Some(Nim::is_pending_auto_title_download_tasks),
    },
    Command { id: 0x0016, name: "GetNumAutoTitleDownloadTasks", run: Some(Nim::get_num_auto_title_download_tasks) },
    Command { id: 0x0017, name: "GetAutoTitleDownloadTaskInfos", run: Some(Nim::get_auto_title_download_task_infos) },
    Command { id: 0x0018, name: "CancelAutoTitleDownloadTask", run: Some(Nim::cancel_auto_title_download_task) },
    Command { id: 0x0019, name: "SetAutoDbgDat", run: Some(Nim::set_auto_dbg_dat) },
    Command { id: 0x001A, name: "GetAutoDbgDat", run: Some(Nim::get_auto_dbg_dat) },
    Command { id: 0x001B, name: "SetDbgTasks", run: Some(Nim::set_dbg_tasks) },
    Command { id: 0x001C, name: "GetDbgTasks", run: Some(Nim::get_dbg_tasks) },
    Command { id: 0x001D, name: "DeleteDbgData", run: Some(Nim::delete_dbg_data) },
    Command { id: 0x001E, name: "SetTslXml", run: Some(Nim::set_tsl_xml) },
    Command { id: 0x001F, name: "GetTslXmlSize", run: Some(Nim::get_tsl_xml_size) },
    Command { id: 0x0020, name: "GetTslXml", run: Some(Nim::get_tsl_xml) },
    Command { id: 0x0021, name: "DeleteTslXml", run: Some(Nim::delete_tsl_xml) },
    Command { id: 0x0022, name: "SetDtlXml", run: Some(Nim::set_dtl_xml) },
    Command { id: 0x0023, name: "GetDtlXmlSize", run: Some(Nim::get_dtl_xml_size) },
    Command { id: 0x0024, name: "GetDtlXml", run: Some(Nim::get_dtl_xml) },
    Command { id: 0x0025, name: "UpdateAccountStatus", run: Some(Nim::update_account_status) },
    Command { id: 0x0026, name: "StartTitleDownload", run: Some(Nim::start_title_download) },
    Command { id: 0x0027, name: "StopTitleDownload", run: Some(Nim::stop_title_download) },
    Command { id: 0x0028, name: "GetTitleDownloadProgress", run: Some(Nim::get_title_download_progress) },
    Command { id: 0x0029, name: "RegisterTask", run: Some(Nim::register_task) },
    Command { id: 0x002A, name: "IsSystemUpdateAvailable", run: Some(Nim::is_system_update_available) },
    Command { id: 0x002B, name: "Unknown2B", run: Some(Nim::unknown2_b) },
    Command { id: 0x002C, name: "UpdateTickets", run: Some(Nim::update_tickets) },
    Command { id: 0x002D, name: "DownloadTitleSeedAsync", run: Some(Nim::download_title_seed_async) },
    Command { id: 0x002E, name: "DownloadMissingTitleSeedsAsync", run: Some(Nim::download_missing_title_seeds_async) },
];

// Handlers of the tables above.
impl Nim {
    fn start_network_update(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_progress(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn cancel(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn commit_system_titles(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_background_event_for_menu(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_background_event_for_news(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn format_save_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_customer_support_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn is_committable_all_system_titles(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_background_progress(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_saved_hash(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn unregister_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn is_registered(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn find_task_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_task_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn delete_unmanaged_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn update_auto_title_download_tasks_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn start_pending_auto_title_download_tasks_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_async_result(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn cancel_async_call(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn is_pending_auto_title_download_tasks(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_num_auto_title_download_tasks(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_auto_title_download_task_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn cancel_auto_title_download_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_auto_dbg_dat(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_auto_dbg_dat(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_dbg_tasks(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_dbg_tasks(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn delete_dbg_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_tsl_xml(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_tsl_xml_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_tsl_xml(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn delete_tsl_xml(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn set_dtl_xml(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_dtl_xml_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_dtl_xml(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn update_account_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn start_title_download(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn stop_title_download(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn get_title_download_progress(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn register_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn is_system_update_available(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn unknown2_b(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn update_tickets(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn download_title_seed_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
    fn download_missing_title_seeds_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-system-stubs")
    }
}
