// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-framework`: Service framework and module table, plus AC and ACT.
//!
//! `ac:i` and `ac:u`: the internet connection.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub struct Ac {
    _private: (),
}
impl Module for Ac {
    const NAME: &'static str = "AC";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "ac:i", kind: PortKind::Service, max_sessions: 10, commands: AC_I },
        Port { name: "ac:u", kind: PortKind::Service, max_sessions: 10, commands: AC_U },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-framework")
    }
}
impl State for Ac {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-framework")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-framework")
    }
}

static AC_I: &[Command<Ac>] = &[
    Command { id: 0x0001, name: "CreateDefaultConfig", run: Some(Ac::create_default_config) },
    Command { id: 0x0004, name: "ConnectAsync", run: Some(Ac::connect_async) },
    Command { id: 0x0005, name: "GetConnectResult", run: Some(Ac::get_connect_result) },
    Command { id: 0x0007, name: "CancelConnectAsync", run: Some(Ac::cancel_connect_async) },
    Command { id: 0x0008, name: "CloseAsync", run: Some(Ac::close_async) },
    Command { id: 0x0009, name: "GetCloseResult", run: Some(Ac::get_close_result) },
    Command { id: 0x000A, name: "GetLastErrorCode", run: None },
    Command { id: 0x000C, name: "GetStatus", run: Some(Ac::get_status) },
    Command { id: 0x000D, name: "GetWifiStatus", run: Some(Ac::get_wifi_status) },
    Command { id: 0x000E, name: "GetCurrentAPInfo", run: None },
    Command { id: 0x0010, name: "GetCurrentNZoneInfo", run: None },
    Command { id: 0x0011, name: "GetNZoneApNumService", run: None },
    Command { id: 0x001D, name: "ScanAPs", run: None },
    Command { id: 0x0024, name: "AddDenyApType", run: None },
    Command { id: 0x0027, name: "GetInfraPriority", run: Some(Ac::get_infra_priority) },
    Command { id: 0x002D, name: "SetRequestEulaVersion", run: Some(Ac::set_request_eula_version) },
    Command { id: 0x002F, name: "GetNZoneBeaconNotFoundEvent", run: Some(Ac::get_n_zone_beacon_not_found_event) },
    Command { id: 0x0030, name: "RegisterDisconnectEvent", run: Some(Ac::register_disconnect_event) },
    Command { id: 0x0036, name: "GetConnectingProxyEnable", run: Some(Ac::get_connecting_proxy_enable) },
    Command { id: 0x003C, name: "GetAPSSIDList", run: None },
    Command { id: 0x003E, name: "IsConnected", run: Some(Ac::is_connected) },
    Command { id: 0x0040, name: "SetClientVersion", run: Some(Ac::set_client_version) },
];

static AC_U: &[Command<Ac>] = &[
    Command { id: 0x0001, name: "CreateDefaultConfig", run: Some(Ac::create_default_config) },
    Command { id: 0x0004, name: "ConnectAsync", run: Some(Ac::connect_async) },
    Command { id: 0x0005, name: "GetConnectResult", run: Some(Ac::get_connect_result) },
    Command { id: 0x0007, name: "CancelConnectAsync", run: Some(Ac::cancel_connect_async) },
    Command { id: 0x0008, name: "CloseAsync", run: Some(Ac::close_async) },
    Command { id: 0x0009, name: "GetCloseResult", run: Some(Ac::get_close_result) },
    Command { id: 0x000A, name: "GetLastErrorCode", run: None },
    Command { id: 0x000C, name: "GetStatus", run: Some(Ac::get_status) },
    Command { id: 0x000D, name: "GetWifiStatus", run: Some(Ac::get_wifi_status) },
    Command { id: 0x000E, name: "GetCurrentAPInfo", run: None },
    Command { id: 0x0010, name: "GetCurrentNZoneInfo", run: None },
    Command { id: 0x0011, name: "GetNZoneApNumService", run: None },
    Command { id: 0x001D, name: "ScanAPs", run: None },
    Command { id: 0x0024, name: "AddDenyApType", run: None },
    Command { id: 0x0027, name: "GetInfraPriority", run: Some(Ac::get_infra_priority) },
    Command { id: 0x002D, name: "SetRequestEulaVersion", run: Some(Ac::set_request_eula_version) },
    Command { id: 0x002F, name: "GetNZoneBeaconNotFoundEvent", run: Some(Ac::get_n_zone_beacon_not_found_event) },
    Command { id: 0x0030, name: "RegisterDisconnectEvent", run: Some(Ac::register_disconnect_event) },
    Command { id: 0x0036, name: "GetConnectingProxyEnable", run: Some(Ac::get_connecting_proxy_enable) },
    Command { id: 0x003C, name: "GetAPSSIDList", run: None },
    Command { id: 0x003E, name: "IsConnected", run: Some(Ac::is_connected) },
    Command { id: 0x0040, name: "SetClientVersion", run: Some(Ac::set_client_version) },
];

// Handlers of the tables above.
impl Ac {
    fn create_default_config(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn connect_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_connect_result(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn cancel_connect_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn close_async(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_close_result(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_wifi_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_infra_priority(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn set_request_eula_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_n_zone_beacon_not_found_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn register_disconnect_event(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn get_connecting_proxy_enable(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn is_connected(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
    fn set_client_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-framework")
    }
}
