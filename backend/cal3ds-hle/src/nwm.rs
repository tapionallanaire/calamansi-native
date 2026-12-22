// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-nwm`: nwm services: UDS local wireless, 802.11 beacon/EAPoL/secure data frames, SOC and stub tables.
//!
//! `nwm::UDS` (local wireless over a multiplayer room) and its siblings. Frame formats go in the folder `nwm/`.

use bytemuck::{Pod, Zeroable};
use cal3ds_api::ObjId;
use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::Request;

pub const MAX_NODES: usize = 16;

/// A console in a network, as beacons and shared memory hold it. Numbers in it are big or little endian as in
/// `nwm_uds.h`; `network_node_id` is little endian here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct NodeInfo {
    pub friend_code_seed: u64,
    pub username: [u16; 10],
    pub reserved: [u8; 4],
    pub network_node_id: u16,
    pub reserved2: [u8; 6],
}
const _: () = assert!(size_of::<NodeInfo>() == 40);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ConnectionStatus {
    pub status: u32,
    pub change_reason: u32,
    pub network_node_id: u16,
    pub changed_nodes: u16,
    pub nodes: [u16; MAX_NODES],
    pub total_nodes: u8,
    pub max_nodes: u8,
    pub node_bitmask: u16,
}
const _: () = assert!(size_of::<ConnectionStatus>() == 0x30);

/// A network found by a scan or about to be hosted.
#[derive(Clone, Debug, Default)]
pub struct NetworkInfo {
    pub host_mac: [u8; 6],
    pub channel: u8,
    pub communication_id: u32,
    pub id: u8,
    pub attributes: u16,
    pub network_id: u32,
    pub total_nodes: u8,
    pub max_nodes: u8,
    pub application_data: Vec<u8>,
    pub nodes: Vec<NodeInfo>,
}

pub struct Nwm {
    _private: (),
}
impl Module for Nwm {
    const NAME: &'static str = "NWM";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "nwm::UDS", kind: PortKind::Service, max_sessions: 10, commands: NWM_UDS },
        Port { name: "nwm::SOC", kind: PortKind::Service, max_sessions: 10, commands: NWM_SOC },
        Port { name: "nwm::CEC", kind: PortKind::Service, max_sessions: 10, commands: NWM_CEC },
        Port { name: "nwm::EXT", kind: PortKind::Service, max_sessions: 10, commands: NWM_EXT },
        Port { name: "nwm::INF", kind: PortKind::Service, max_sessions: 10, commands: NWM_INF },
        Port { name: "nwm::SAP", kind: PortKind::Service, max_sessions: 10, commands: &[] },
        Port { name: "nwm::TST", kind: PortKind::Service, max_sessions: 10, commands: &[] },
    ];

    fn create(m: &mut Machine) -> Self {
        todo!("svc-c-nwm")
    }
}
impl State for Nwm {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-c-nwm")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-c-nwm")
    }
}
/// Local wireless for `dlp`, which has no `nwm` session of its own.
impl Nwm {
    pub fn uds_initialize(
        &mut self,
        m: &mut Machine,
        shared_memory: u32,
        version: u16,
        node: &NodeInfo,
    ) -> KResult<ObjId> {
        todo!("svc-c-nwm")
    }
    pub fn uds_shutdown(&mut self, m: &mut Machine) {
        todo!("svc-c-nwm")
    }
    pub fn uds_begin_hosting(&mut self, m: &mut Machine, network: &NetworkInfo, passphrase: &[u8]) -> KResult {
        todo!("svc-c-nwm")
    }
    pub fn uds_beacons(&mut self, communication_id: u32) -> Vec<NetworkInfo> {
        todo!("svc-c-nwm")
    }
    /// The status changes when the host answers; watch the event of `initialize`.
    pub fn uds_connect(&mut self, m: &mut Machine, network: &NetworkInfo, kind: u8, passphrase: &[u8]) -> KResult {
        todo!("svc-c-nwm")
    }
    pub fn uds_disconnect(&mut self, m: &mut Machine) -> KResult {
        todo!("svc-c-nwm")
    }
    pub fn uds_destroy(&mut self, m: &mut Machine) -> KResult {
        todo!("svc-c-nwm")
    }
    pub fn uds_eject(&mut self, m: &mut Machine, node: u16) -> KResult {
        todo!("svc-c-nwm")
    }
    pub fn uds_status(&self) -> ConnectionStatus {
        todo!("svc-c-nwm")
    }
    pub fn uds_node(&self, id: u16) -> Option<NodeInfo> {
        todo!("svc-c-nwm")
    }
    /// An event that is signalled for each packet on the channel.
    pub fn uds_bind(&mut self, m: &mut Machine, node_id: u32, buffer: u32, channel: u8, from: u16) -> KResult<ObjId> {
        todo!("svc-c-nwm")
    }
    pub fn uds_unbind(&mut self, m: &mut Machine, node_id: u32) {
        todo!("svc-c-nwm")
    }
    pub fn uds_send(&mut self, m: &mut Machine, to: u16, channel: u8, flags: u8, data: &[u8]) -> KResult {
        todo!("svc-c-nwm")
    }
    pub fn uds_receive(&mut self, node_id: u32, limit: usize) -> KResult<Option<Vec<u8>>> {
        todo!("svc-c-nwm")
    }
}

static NWM_UDS: &[Command<Nwm>] = &[
    Command { id: 0x0001, name: "Initialize (deprecated)", run: Some(Nwm::initialize_deprecated) },
    Command { id: 0x0002, name: "Scrap", run: None },
    Command { id: 0x0003, name: "Shutdown", run: Some(Nwm::shutdown) },
    Command { id: 0x0004, name: "BeginHostingNetwork (deprecated)", run: Some(Nwm::begin_hosting_network_deprecated) },
    Command { id: 0x0005, name: "EjectClient", run: Some(Nwm::eject_client) },
    Command { id: 0x0006, name: "EjectSpectators", run: Some(Nwm::eject_spectators) },
    Command { id: 0x0007, name: "UpdateNetworkAttribute", run: Some(Nwm::update_network_attribute) },
    Command { id: 0x0008, name: "DestroyNetwork", run: Some(Nwm::destroy_network) },
    Command { id: 0x0009, name: "ConnectToNetwork (deprecated)", run: Some(Nwm::connect_to_network_deprecated) },
    Command { id: 0x000A, name: "DisconnectNetwork", run: Some(Nwm::disconnect_network) },
    Command { id: 0x000B, name: "GetConnectionStatus", run: Some(Nwm::get_connection_status) },
    Command { id: 0x000D, name: "GetNodeInformation", run: Some(Nwm::get_node_information) },
    Command { id: 0x000E, name: "DecryptBeaconData (deprecated)", run: Some(Nwm::decrypt_beacon_data) },
    Command { id: 0x000F, name: "RecvBeaconBroadcastData", run: Some(Nwm::recv_beacon_broadcast_data) },
    Command { id: 0x0010, name: "SetApplicationData", run: Some(Nwm::set_application_data) },
    Command { id: 0x0011, name: "GetApplicationData", run: Some(Nwm::get_application_data) },
    Command { id: 0x0012, name: "Bind", run: Some(Nwm::bind) },
    Command { id: 0x0013, name: "Unbind", run: Some(Nwm::unbind) },
    Command { id: 0x0014, name: "PullPacket", run: Some(Nwm::pull_packet) },
    Command { id: 0x0015, name: "SetMaxSendDelay", run: None },
    Command { id: 0x0017, name: "SendTo", run: Some(Nwm::send_to) },
    Command { id: 0x001A, name: "GetChannel", run: Some(Nwm::get_channel) },
    Command { id: 0x001B, name: "InitializeWithVersion", run: Some(Nwm::initialize_with_version) },
    Command { id: 0x001D, name: "BeginHostingNetwork", run: Some(Nwm::begin_hosting_network) },
    Command { id: 0x001E, name: "ConnectToNetwork", run: Some(Nwm::connect_to_network) },
    Command { id: 0x001F, name: "DecryptBeaconData", run: Some(Nwm::decrypt_beacon_data) },
    Command { id: 0x0020, name: "Flush", run: None },
    Command { id: 0x0021, name: "SetProbeResponseParam", run: None },
    Command { id: 0x0022, name: "ScanOnConnection", run: None },
];

static NWM_SOC: &[Command<Nwm>] = &[Command { id: 0x0008, name: "GetMACAddress", run: Some(Nwm::get_mac_address) }];

static NWM_CEC: &[Command<Nwm>] = &[Command { id: 0x000D, name: "SendProbeRequest", run: None }];

static NWM_EXT: &[Command<Nwm>] = &[Command { id: 0x0008, name: "ControlWirelessEnabled", run: None }];

static NWM_INF: &[Command<Nwm>] = &[
    Command { id: 0x0006, name: "RecvBeaconBroadcastData", run: None },
    Command { id: 0x0007, name: "ConnectToEncryptedAP", run: None },
    Command { id: 0x0008, name: "ConnectToAP", run: None },
];

// Handlers of the tables above.
impl Nwm {
    fn initialize_deprecated(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn begin_hosting_network_deprecated(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn eject_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn eject_spectators(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn update_network_attribute(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn destroy_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn connect_to_network_deprecated(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn disconnect_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn get_connection_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn get_node_information(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn decrypt_beacon_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn recv_beacon_broadcast_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn set_application_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn get_application_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn bind(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn unbind(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn pull_packet(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn send_to(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn get_channel(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn initialize_with_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn begin_hosting_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn connect_to_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
    fn get_mac_address(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-c-nwm")
    }
}
