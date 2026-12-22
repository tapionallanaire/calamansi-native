// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-boss`: BOSS (SpotPass).
//!
//! `boss:P` and `boss:U`: SpotPass. Background work and its files go in the folder `boss/`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;
use cal3ds_kernel::Machine;

pub struct Boss {
    _private: (),
}
impl Module for Boss {
    const NAME: &'static str = "BOSS";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "boss:P", kind: PortKind::Service, max_sessions: 10, commands: BOSS_P },
        Port { name: "boss:U", kind: PortKind::Service, max_sessions: 10, commands: BOSS_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-boss")
    }
}
impl State for Boss {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-boss")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-boss")
    }
}

static BOSS_P: &[Command<Boss>] = &[
    Command { id: 0x0001, name: "InitializeSession", run: Some(Boss::initialize_session) },
    Command { id: 0x0002, name: "RegisterStorage", run: Some(Boss::set_storage_info) },
    Command { id: 0x0003, name: "UnregisterStorage", run: Some(Boss::unregister_storage) },
    Command { id: 0x0004, name: "GetStorageInfo", run: Some(Boss::get_storage_info) },
    Command { id: 0x0005, name: "RegisterPrivateRootCa", run: Some(Boss::register_private_root_ca) },
    Command { id: 0x0006, name: "RegisterPrivateClientCert", run: Some(Boss::register_private_client_cert) },
    Command { id: 0x0007, name: "GetNewArrivalFlag", run: Some(Boss::get_new_arrival_flag) },
    Command { id: 0x0008, name: "RegisterNewArrivalEvent", run: Some(Boss::register_new_arrival_event) },
    Command { id: 0x0009, name: "SetOptoutFlag", run: Some(Boss::set_optout_flag) },
    Command { id: 0x000A, name: "GetOptoutFlag", run: Some(Boss::get_optout_flag) },
    Command { id: 0x000B, name: "RegisterTask", run: Some(Boss::register_task) },
    Command { id: 0x000C, name: "UnregisterTask", run: Some(Boss::unregister_task) },
    Command { id: 0x000D, name: "ReconfigureTask", run: Some(Boss::reconfigure_task) },
    Command { id: 0x000E, name: "GetTaskIdList", run: Some(Boss::get_task_id_list) },
    Command { id: 0x000F, name: "GetStepIdList", run: Some(Boss::get_step_id_list) },
    Command { id: 0x0010, name: "GetNsDataIdList", run: Some(Boss::get_ns_data_id_list) },
    Command { id: 0x0011, name: "GetNsDataIdList1", run: Some(Boss::get_ns_data_id_list1) },
    Command { id: 0x0012, name: "GetNsDataIdList2", run: Some(Boss::get_ns_data_id_list2) },
    Command { id: 0x0013, name: "GetNsDataIdList3", run: Some(Boss::get_ns_data_id_list3) },
    Command { id: 0x0014, name: "SendProperty", run: Some(Boss::send_property) },
    Command { id: 0x0015, name: "SendPropertyHandle", run: Some(Boss::send_property_handle) },
    Command { id: 0x0016, name: "ReceiveProperty", run: Some(Boss::receive_property) },
    Command { id: 0x0017, name: "UpdateTaskInterval", run: Some(Boss::update_task_interval) },
    Command { id: 0x0018, name: "UpdateTaskCount", run: Some(Boss::update_task_count) },
    Command { id: 0x0019, name: "GetTaskInterval", run: Some(Boss::get_task_interval) },
    Command { id: 0x001A, name: "GetTaskCount", run: Some(Boss::get_task_count) },
    Command { id: 0x001B, name: "GetTaskServiceStatus", run: Some(Boss::get_task_service_status) },
    Command { id: 0x001C, name: "StartTask", run: Some(Boss::start_task) },
    Command { id: 0x001D, name: "StartTaskImmediate", run: Some(Boss::start_task_immediate) },
    Command { id: 0x001E, name: "CancelTask", run: Some(Boss::cancel_task) },
    Command { id: 0x001F, name: "GetTaskFinishHandle", run: Some(Boss::get_task_finish_handle) },
    Command { id: 0x0020, name: "GetTaskState", run: Some(Boss::get_task_state) },
    Command { id: 0x0021, name: "GetTaskResult", run: Some(Boss::get_task_result) },
    Command { id: 0x0022, name: "GetTaskCommErrorCode", run: Some(Boss::get_task_comm_error_code) },
    Command { id: 0x0023, name: "GetTaskStatus", run: Some(Boss::get_task_status) },
    Command { id: 0x0024, name: "GetTaskError", run: Some(Boss::get_task_error) },
    Command { id: 0x0025, name: "GetTaskInfo", run: Some(Boss::get_task_info) },
    Command { id: 0x0026, name: "DeleteNsData", run: Some(Boss::delete_ns_data) },
    Command { id: 0x0027, name: "GetNsDataHeaderInfo", run: Some(Boss::get_ns_data_header_info) },
    Command { id: 0x0028, name: "ReadNsData", run: Some(Boss::read_ns_data) },
    Command { id: 0x0029, name: "SetNsDataAdditionalInfo", run: Some(Boss::set_ns_data_additional_info) },
    Command { id: 0x002A, name: "GetNsDataAdditionalInfo", run: Some(Boss::get_ns_data_additional_info) },
    Command { id: 0x002B, name: "SetNsDataNewFlag", run: Some(Boss::set_ns_data_new_flag) },
    Command { id: 0x002C, name: "GetNsDataNewFlag", run: Some(Boss::get_ns_data_new_flag) },
    Command { id: 0x002D, name: "GetNsDataLastUpdate", run: Some(Boss::get_ns_data_last_update) },
    Command { id: 0x002E, name: "GetErrorCode", run: Some(Boss::get_error_code) },
    Command { id: 0x002F, name: "RegisterStorageEntry", run: Some(Boss::register_storage_entry) },
    Command { id: 0x0030, name: "GetStorageEntryInfo", run: Some(Boss::get_storage_entry_info) },
    Command { id: 0x0031, name: "SetStorageOption", run: Some(Boss::set_storage_option) },
    Command { id: 0x0032, name: "GetStorageOption", run: Some(Boss::get_storage_option) },
    Command { id: 0x0033, name: "StartBgImmediate", run: Some(Boss::start_bg_immediate) },
    Command { id: 0x0034, name: "GetTaskProperty0", run: Some(Boss::get_task_property0) },
    Command { id: 0x0035, name: "RegisterImmediateTask", run: Some(Boss::register_immediate_task) },
    Command { id: 0x0036, name: "SetTaskQuery", run: Some(Boss::set_task_query) },
    Command { id: 0x0037, name: "GetTaskQuery", run: Some(Boss::get_task_query) },
    Command { id: 0x0401, name: "InitializeSessionPrivileged", run: Some(Boss::initialize_session_privileged) },
    Command { id: 0x0404, name: "GetAppNewFlag", run: Some(Boss::get_app_new_flag) },
    Command { id: 0x040D, name: "GetNsDataIdListPrivileged", run: Some(Boss::get_ns_data_id_list_privileged) },
    Command { id: 0x040E, name: "GetNsDataIdListPrivileged1", run: Some(Boss::get_ns_data_id_list_privileged1) },
    Command { id: 0x0413, name: "SendPropertyPrivileged", run: Some(Boss::send_property_privileged) },
    Command { id: 0x0415, name: "DeleteNsDataPrivileged", run: Some(Boss::delete_ns_data_privileged) },
    Command { id: 0x0416, name: "GetNsDataHeaderInfoPrivileged", run: Some(Boss::get_ns_data_header_info_privileged) },
    Command { id: 0x0417, name: "ReadNsDataPrivileged", run: Some(Boss::read_ns_data_privileged) },
    Command { id: 0x041A, name: "SetNsDataNewFlagPrivileged", run: Some(Boss::set_ns_data_new_flag_privileged) },
    Command { id: 0x041B, name: "GetNsDataNewFlagPrivileged", run: Some(Boss::get_ns_data_new_flag_privileged) },
];

static BOSS_U: &[Command<Boss>] = &[
    Command { id: 0x0001, name: "InitializeSession", run: Some(Boss::initialize_session) },
    Command { id: 0x0002, name: "SetStorageInfo", run: Some(Boss::set_storage_info) },
    Command { id: 0x0003, name: "UnregisterStorage", run: Some(Boss::unregister_storage) },
    Command { id: 0x0004, name: "GetStorageInfo", run: Some(Boss::get_storage_info) },
    Command { id: 0x0005, name: "RegisterPrivateRootCa", run: Some(Boss::register_private_root_ca) },
    Command { id: 0x0006, name: "RegisterPrivateClientCert", run: Some(Boss::register_private_client_cert) },
    Command { id: 0x0007, name: "GetNewArrivalFlag", run: Some(Boss::get_new_arrival_flag) },
    Command { id: 0x0008, name: "RegisterNewArrivalEvent", run: Some(Boss::register_new_arrival_event) },
    Command { id: 0x0009, name: "SetOptoutFlag", run: Some(Boss::set_optout_flag) },
    Command { id: 0x000A, name: "GetOptoutFlag", run: Some(Boss::get_optout_flag) },
    Command { id: 0x000B, name: "RegisterTask", run: Some(Boss::register_task) },
    Command { id: 0x000C, name: "UnregisterTask", run: Some(Boss::unregister_task) },
    Command { id: 0x000D, name: "ReconfigureTask", run: Some(Boss::reconfigure_task) },
    Command { id: 0x000E, name: "GetTaskIdList", run: Some(Boss::get_task_id_list) },
    Command { id: 0x000F, name: "GetStepIdList", run: Some(Boss::get_step_id_list) },
    Command { id: 0x0010, name: "GetNsDataIdList", run: Some(Boss::get_ns_data_id_list) },
    Command { id: 0x0011, name: "GetNsDataIdList1", run: Some(Boss::get_ns_data_id_list1) },
    Command { id: 0x0012, name: "GetNsDataIdList2", run: Some(Boss::get_ns_data_id_list2) },
    Command { id: 0x0013, name: "GetNsDataIdList3", run: Some(Boss::get_ns_data_id_list3) },
    Command { id: 0x0014, name: "SendProperty", run: Some(Boss::send_property) },
    Command { id: 0x0015, name: "SendPropertyHandle", run: Some(Boss::send_property_handle) },
    Command { id: 0x0016, name: "ReceiveProperty", run: Some(Boss::receive_property) },
    Command { id: 0x0017, name: "UpdateTaskInterval", run: Some(Boss::update_task_interval) },
    Command { id: 0x0018, name: "UpdateTaskCount", run: Some(Boss::update_task_count) },
    Command { id: 0x0019, name: "GetTaskInterval", run: Some(Boss::get_task_interval) },
    Command { id: 0x001A, name: "GetTaskCount", run: Some(Boss::get_task_count) },
    Command { id: 0x001B, name: "GetTaskServiceStatus", run: Some(Boss::get_task_service_status) },
    Command { id: 0x001C, name: "StartTask", run: Some(Boss::start_task) },
    Command { id: 0x001D, name: "StartTaskImmediate", run: Some(Boss::start_task_immediate) },
    Command { id: 0x001E, name: "CancelTask", run: Some(Boss::cancel_task) },
    Command { id: 0x001F, name: "GetTaskFinishHandle", run: Some(Boss::get_task_finish_handle) },
    Command { id: 0x0020, name: "GetTaskState", run: Some(Boss::get_task_state) },
    Command { id: 0x0021, name: "GetTaskResult", run: Some(Boss::get_task_result) },
    Command { id: 0x0022, name: "GetTaskCommErrorCode", run: Some(Boss::get_task_comm_error_code) },
    Command { id: 0x0023, name: "GetTaskStatus", run: Some(Boss::get_task_status) },
    Command { id: 0x0024, name: "GetTaskError", run: Some(Boss::get_task_error) },
    Command { id: 0x0025, name: "GetTaskInfo", run: Some(Boss::get_task_info) },
    Command { id: 0x0026, name: "DeleteNsData", run: Some(Boss::delete_ns_data) },
    Command { id: 0x0027, name: "GetNsDataHeaderInfo", run: Some(Boss::get_ns_data_header_info) },
    Command { id: 0x0028, name: "ReadNsData", run: Some(Boss::read_ns_data) },
    Command { id: 0x0029, name: "SetNsDataAdditionalInfo", run: Some(Boss::set_ns_data_additional_info) },
    Command { id: 0x002A, name: "GetNsDataAdditionalInfo", run: Some(Boss::get_ns_data_additional_info) },
    Command { id: 0x002B, name: "SetNsDataNewFlag", run: Some(Boss::set_ns_data_new_flag) },
    Command { id: 0x002C, name: "GetNsDataNewFlag", run: Some(Boss::get_ns_data_new_flag) },
    Command { id: 0x002D, name: "GetNsDataLastUpdate", run: Some(Boss::get_ns_data_last_update) },
    Command { id: 0x002E, name: "GetErrorCode", run: Some(Boss::get_error_code) },
    Command { id: 0x002F, name: "RegisterStorageEntry", run: Some(Boss::register_storage_entry) },
    Command { id: 0x0030, name: "GetStorageEntryInfo", run: Some(Boss::get_storage_entry_info) },
    Command { id: 0x0031, name: "SetStorageOption", run: Some(Boss::set_storage_option) },
    Command { id: 0x0032, name: "GetStorageOption", run: Some(Boss::get_storage_option) },
    Command { id: 0x0033, name: "StartBgImmediate", run: Some(Boss::start_bg_immediate) },
    Command { id: 0x0034, name: "GetTaskProperty0", run: Some(Boss::get_task_property0) },
    Command { id: 0x0035, name: "RegisterImmediateTask", run: Some(Boss::register_immediate_task) },
    Command { id: 0x0036, name: "SetTaskQuery", run: Some(Boss::set_task_query) },
    Command { id: 0x0037, name: "GetTaskQuery", run: Some(Boss::get_task_query) },
];

// Handlers of the tables above.
impl Boss {
    fn initialize_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_storage_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn unregister_storage(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_storage_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn register_private_root_ca(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn register_private_client_cert(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_new_arrival_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn register_new_arrival_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_optout_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_optout_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn register_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn unregister_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn reconfigure_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_id_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_step_id_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_id_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_id_list1(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_id_list2(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_id_list3(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn send_property(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn send_property_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn receive_property(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn update_task_interval(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn update_task_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_interval(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_service_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn start_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn start_task_immediate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn cancel_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_finish_handle(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_result(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_comm_error_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_error(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn delete_ns_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_header_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn read_ns_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_ns_data_additional_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_additional_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_ns_data_new_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_new_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_last_update(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_error_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn register_storage_entry(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_storage_entry_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_storage_option(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_storage_option(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn start_bg_immediate(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_property0(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn register_immediate_task(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_task_query(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_task_query(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn initialize_session_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_app_new_flag(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_id_list_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_id_list_privileged1(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn send_property_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn delete_ns_data_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_header_info_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn read_ns_data_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn set_ns_data_new_flag_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
    fn get_ns_data_new_flag_privileged(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-boss")
    }
}
