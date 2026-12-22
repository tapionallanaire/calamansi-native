// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-dlp`: Download Play: dlp:SRVR, dlp:CLNT, dlp:FKCL.
//!
//! `dlp:SRVR`, `dlp:CLNT` and `dlp:FKCL`: Download Play, over `Nwm::uds`. The crypto goes in the folder `dlp/`.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Dlp {
    _private: (),
}
impl Module for Dlp {
    const NAME: &'static str = "DLP";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "dlp:SRVR", kind: PortKind::Service, max_sessions: 1, commands: DLP_SRVR },
        Port { name: "dlp:CLNT", kind: PortKind::Service, max_sessions: 1, commands: DLP_CLNT },
        Port { name: "dlp:FKCL", kind: PortKind::Service, max_sessions: 1, commands: DLP_FKCL },
    ];

    fn create(m: &mut Machine) -> Self {
        // A title that finds the service, and does not use it, runs. Nothing is there to be saved yet.
        Self { _private: () }
    }
}
impl State for Dlp {
    fn save(&self, w: &mut StateWriter<'_>) {}
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        Ok(())
    }
}

static DLP_SRVR: &[Command<Dlp>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Dlp::initialize_srvr) },
    Command { id: 0x0002, name: "Finalize", run: Some(Dlp::finalize_srvr) },
    Command { id: 0x0003, name: "GetServerState", run: Some(Dlp::get_server_state) },
    Command { id: 0x0004, name: "GetEventDescription", run: Some(Dlp::get_event_description) },
    Command { id: 0x0005, name: "StartHosting", run: Some(Dlp::start_hosting) },
    Command { id: 0x0006, name: "EndHosting", run: Some(Dlp::end_hosting) },
    Command { id: 0x0007, name: "StartDistribution", run: Some(Dlp::start_distribution) },
    Command { id: 0x0008, name: "BeginGame", run: Some(Dlp::begin_game) },
    Command { id: 0x0009, name: "AcceptClient", run: Some(Dlp::accept_client) },
    Command { id: 0x000A, name: "DisconnectClient", run: Some(Dlp::disconnect_client) },
    Command { id: 0x000B, name: "GetConnectingClients", run: Some(Dlp::get_connecting_clients) },
    Command { id: 0x000C, name: "GetClientInfo", run: Some(Dlp::get_client_info) },
    Command { id: 0x000D, name: "GetClientState", run: Some(Dlp::get_client_state) },
    Command { id: 0x000E, name: "IsChild", run: Some(Dlp::is_child) },
    Command { id: 0x000F, name: "InitializeWithName", run: Some(Dlp::initialize_with_name_srvr) },
    Command { id: 0x0010, name: "GetDupNoticeNeed", run: Some(Dlp::get_dup_notice_need) },
];

static DLP_CLNT: &[Command<Dlp>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Dlp::initialize_clnt) },
    Command { id: 0x0002, name: "Finalize", run: Some(Dlp::finalize_clnt) },
    Command { id: 0x0003, name: "GetEventDescription", run: Some(Dlp::get_event_description) },
    Command { id: 0x0004, name: "GetChannel", run: Some(Dlp::get_channels) },
    Command { id: 0x0005, name: "StartScan", run: Some(Dlp::start_scan) },
    Command { id: 0x0006, name: "StopScan", run: Some(Dlp::stop_scan) },
    Command { id: 0x0007, name: "GetServerInfo", run: Some(Dlp::get_server_info) },
    Command { id: 0x0008, name: "GetTitleInfo", run: Some(Dlp::get_title_info) },
    Command { id: 0x0009, name: "GetTitleInfoInOrder", run: Some(Dlp::get_title_info_in_order) },
    Command { id: 0x000A, name: "DeleteScanInfo", run: Some(Dlp::delete_scan_info) },
    Command { id: 0x000B, name: "PrepareForSystemDownload", run: Some(Dlp::prepare_for_system_download) },
    Command { id: 0x000C, name: "StartSystemDownload", run: Some(Dlp::start_system_download) },
    Command { id: 0x000D, name: "StartTitleDownload", run: Some(Dlp::start_session) },
    Command { id: 0x000E, name: "GetMyStatus", run: Some(Dlp::get_my_status) },
    Command { id: 0x000F, name: "GetConnectingNodes", run: Some(Dlp::get_connecting_nodes) },
    Command { id: 0x0010, name: "GetNodeInfo", run: Some(Dlp::get_node_info) },
    Command { id: 0x0011, name: "GetWirelessRebootPassphrase", run: Some(Dlp::get_wireless_reboot_passphrase) },
    Command { id: 0x0012, name: "StopSession", run: Some(Dlp::stop_session) },
    Command { id: 0x0013, name: "GetCupVersion", run: Some(Dlp::get_cup_version) },
    Command { id: 0x0014, name: "GetDupAvailability", run: Some(Dlp::get_dup_availability) },
];

static DLP_FKCL: &[Command<Dlp>] = &[
    Command { id: 0x0001, name: "Initialize", run: Some(Dlp::initialize_fkcl) },
    Command { id: 0x0002, name: "Finalize", run: Some(Dlp::finalize_fkcl) },
    Command { id: 0x0003, name: "GetEventDescription", run: Some(Dlp::get_event_description) },
    Command { id: 0x0004, name: "GetChannels", run: Some(Dlp::get_channels) },
    Command { id: 0x0005, name: "StartScan", run: Some(Dlp::start_scan) },
    Command { id: 0x0006, name: "StopScan", run: Some(Dlp::stop_scan) },
    Command { id: 0x0007, name: "GetServerInfo", run: Some(Dlp::get_server_info) },
    Command { id: 0x0008, name: "GetTitleInfo", run: Some(Dlp::get_title_info) },
    Command { id: 0x0009, name: "GetTitleInfoInOrder", run: Some(Dlp::get_title_info_in_order) },
    Command { id: 0x000A, name: "DeleteScanInfo", run: Some(Dlp::delete_scan_info) },
    Command { id: 0x000B, name: "StartFakeSession", run: Some(Dlp::start_session) },
    Command { id: 0x000C, name: "GetMyStatus", run: Some(Dlp::get_my_status) },
    Command { id: 0x000D, name: "GetConnectingNodes", run: Some(Dlp::get_connecting_nodes) },
    Command { id: 0x000E, name: "GetNodeInfo", run: Some(Dlp::get_node_info) },
    Command { id: 0x000F, name: "GetWirelessRebootPassphrase", run: Some(Dlp::get_wireless_reboot_passphrase) },
    Command { id: 0x0010, name: "StopSession", run: Some(Dlp::stop_session) },
    Command { id: 0x0011, name: "InitializeWithName", run: Some(Dlp::initialize_with_name_fkcl) },
];

// Handlers of the tables above.
impl Dlp {
    fn initialize_srvr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn initialize_clnt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn initialize_fkcl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn finalize_srvr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn finalize_clnt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn finalize_fkcl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_server_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_event_description(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn start_hosting(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn end_hosting(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn start_distribution(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn begin_game(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn accept_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn disconnect_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_connecting_clients(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_client_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_client_state(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn is_child(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn initialize_with_name_srvr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn initialize_with_name_fkcl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_dup_notice_need(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_channels(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn start_scan(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn stop_scan(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_server_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_title_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_title_info_in_order(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn delete_scan_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn prepare_for_system_download(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn start_system_download(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn start_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_my_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_connecting_nodes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_node_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_wireless_reboot_passphrase(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn stop_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_cup_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
    fn get_dup_availability(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-b-dlp")
    }
}
