// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/dlp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-b-dlp`: Download Play: dlp:SRVR, dlp:CLNT, dlp:FKCL.
//!
//! `dlp:SRVR` offers the child of a title, `dlp:CLNT` finds, downloads and installs one, and `dlp:FKCL` joins a session
//! without a download. All of it goes over local wireless ([`Nwm`]), with the packets of the console.
//!
//! The C++ has a thread for each side that sleeps between two looks at its packets, and it waits for seconds in the timing
//! event of a scan. Here each is a timing event that does one step, so all state belongs to the emulation thread, a game
//! goes on while it scans, and the same input gives the same run. The child is installed right there too, which is a pause of
//! the console: in the C++ it is one as well, for a program that asks for its status meanwhile.
//!
//! What differs from the C++:
//!
//! - A packet that is too short is dropped. The C++ takes zeroes for what is missing.
//! - `StartHosting` forgets a distribution that `Finalize` cut off. In the C++ it ends the new session at once.
//! - A scan only looks at networks of Download Play. The C++ also joins those of games, waits a second for packets, and
//!   ignores them after that. A scan that is stopped while it watches a host leaves it at once. `Finalize` stops a scan; in
//!   the C++ it goes on without a session.
//! - A scan with the wrong channel handle, or a server for more clients than a network has, is an error. The C++ ends the
//!   program. So does a second `StartHosting`; here it takes the place of the first.
//! - A client that does not exist is never there. `GetClientState` of the C++ reads beside the list.
//! - A state has all of a session, which the C++ does not support. After a load the other consoles may have gone on without
//!   us, though.

mod client;
mod packet;
mod server;
#[cfg(test)]
mod tests;

use crate::cfg::Cfg;
use crate::nwm::{HOST_NODE, NodeInfo, Nwm};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateReader,
    StateWriter, VAddr,
};
use cal3ds_common::math::utf16_to_string;
use cal3ds_fs::unique::UniqueData;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind};
use cal3ds_kernel::ipc::{Request, Wake};
use cal3ds_kernel::objects::WakeReason;
use cal3ds_kernel::process::{RegionId, perm};
use cal3ds_kernel::timing::{EventId, us_to_cycles};
use client::Client;
use server::Server;

/// Local wireless ids of networks with Download Play.
const COMMUNICATION_ID: u32 = 0x2810;
/// The number of our one bind node, on either side.
const BIND_NODE: u32 = 1;
const RECEIVE_BUFFER: u32 = 0x3C00;
/// For [`packet::Broadcast`], which those who watch get.
const TITLE_CHANNEL: u8 = 1;
/// For all the rest.
const CLIENT_CHANNEL: u8 = 2;
/// Of the memory for local wireless. The console has 0x4000 bytes, and version 4 of the module.
const UDS_MEMORY: u32 = 0x4000;
const UDS_VERSION: u16 = 0x400;
/// How often a side looks for packets while nothing is distributed.
const SLOW_POLL_MS: i64 = 100;
/// Packets come once a millisecond, see [`Nwm`].
const FAST_POLL_MS: i64 = 1;

/// Name of a console, with zeroes behind it.
type Username = [u16; 10];

const NO_DATA: ResultCode =
    ResultCode::new(ErrorDescription::NoData as u32, ErrorModule::DLP, ErrorSummary::NotFound, ErrorLevel::Status);

/// `DLPNodeInfo`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct DlpNode {
    friend_code_seed: u64,
    pad: [u16; 2],
    username: Username,
    unknown: u32,
    network_node_id: u32,
}
const _: () = assert!(size_of::<DlpNode>() == 0x28);
impl From<NodeInfo> for DlpNode {
    fn from(node: NodeInfo) -> Self {
        Self {
            friend_code_seed: node.friend_code_seed,
            username: node.username,
            network_node_id: node.network_node_id.into(),
            ..Self::default()
        }
    }
}

/// What a program hands over, and what lives as long as its session.
#[derive(Default)]
struct Link {
    /// The program's. Nobody knows what the console writes into it.
    memory: Option<KRef>,
    /// For local wireless.
    uds_memory: Option<KRef>,
    /// Signalled when something is new.
    event: Option<KRef>,
}
impl Link {
    /// `objects` are the memory and the event.
    fn open(m: &mut Machine, objects: Vec<Option<KRef>>, username: Username) -> KResult<Self> {
        let [memory, event] = <[_; 2]>::try_from(objects).unwrap_or_default();
        let rw = perm::READ | perm::WRITE;
        let name = "NWM::UDS:SharedMemory";
        let uds_memory = m.kernel.create_shared_memory(None, UDS_MEMORY, rw, rw, VAddr(0), RegionId::Base, name)?;
        // This reads the keys too, which the checksums need.
        let friend_code_seed = UniqueData::load(&m.dirs).friend_code_seed.unwrap_or_default();
        let node = NodeInfo { friend_code_seed, username, ..NodeInfo::default() };
        uds(m, |nwm, m| nwm.uds_initialize(m, UDS_MEMORY, UDS_VERSION, &node))??;
        Ok(Self { memory, uds_memory: Some(uds_memory), event })
    }
    fn close(&mut self, m: &mut Machine) {
        let _ = uds(m, |nwm, m| nwm.uds_shutdown(m));
        *self = Self::default();
    }
    fn save(&self, w: &mut StateWriter<'_>) {
        [&self.memory, &self.uds_memory, &self.event].into_iter().for_each(|object| w.object(object.as_ref()));
    }
    fn read(r: &mut StateReader<'_>) -> Result<Self, StateError> {
        Ok(Self { memory: r.object()?, uds_memory: r.object()?, event: r.object()? })
    }
}

/// Local wireless. The user may run the console's own module instead of ours, which has no way in for us.
fn uds<R>(m: &mut Machine, f: impl FnOnce(&mut Nwm, &mut Machine) -> R) -> KResult<R> {
    m.with(f).ok_or_else(|| {
        log::error!(target: "Service.DLP", "Could not get pointer to UDS service!");
        ResultCode::UNKNOWN
    })
}
fn bind(m: &mut Machine, channel: u8, from: u16) -> KResult {
    uds(m, |nwm, m| nwm.uds_bind(m, BIND_NODE, RECEIVE_BUFFER, channel, from))?.map(drop).inspect_err(|error| {
        log::error!(target: "Service.DLP", "Could not bind on node id {BIND_NODE:#x}: {error:?}");
    })
}
fn unbind(m: &mut Machine) {
    let _ = uds(m, |nwm, m| nwm.uds_unbind(m, BIND_NODE));
}
fn send(m: &mut Machine, to: u16, channel: u8, packet: &[u8]) {
    if let Ok(Err(error)) = uds(m, |nwm, m| nwm.uds_send(m, to, channel, 0, packet)) {
        log::debug!(target: "Service.DLP", "A packet for node {to} was not sent: {error:?}");
    }
}
/// The next packet, with the node that sent it.
fn receive(m: &mut Machine) -> Option<(u16, Vec<u8>)> {
    let packet = uds(m, |nwm, _| nwm.uds_receive_from(BIND_NODE, RECEIVE_BUFFER as usize)).ok()?.ok()??;
    Some(packet).filter(|(_, data)| !data.is_empty())
}

fn own_username(m: &mut Machine) -> Username {
    let name = m.with(|cfg: &mut Cfg, _| cfg.config().username()).unwrap_or_default();
    let mut units = Username::default();
    units.iter_mut().zip(name.encode_utf16()).for_each(|(out, unit)| *out = unit);
    units
}
fn name_text(name: &Username) -> String {
    utf16_to_string(name).trim_end_matches('\0').into()
}
fn schedule(m: &mut Machine, event: EventId, user: u64, ms: i64, late: i64) {
    m.timing.schedule(us_to_cycles(ms * 1000) - late, event, user, None);
}
fn now_ms(m: &Machine) -> i64 {
    m.timing.global_time_us() / 1000
}

#[derive(Clone, Copy)]
struct Events {
    /// Sends the title.
    broadcast: EventId,
    /// `ServerConnectionManager`
    server: EventId,
    /// `BeaconScanCallback`, with the index of the client.
    scan: EventId,
    /// `ClientConnectionManager`, with the index of the client.
    client: EventId,
}

pub struct Dlp {
    events: Events,
    server: Server,
    /// `dlp:CLNT` and `dlp:FKCL`.
    clients: [Client; 2],
}
/// Position in [`Dlp::clients`].
const CLNT: usize = 0;
const FKCL: usize = 1;

impl Module for Dlp {
    const NAME: &'static str = "DLP";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "dlp:SRVR", kind: PortKind::Service, max_sessions: 1, commands: DLP_SRVR },
        Port { name: "dlp:CLNT", kind: PortKind::Service, max_sessions: 1, commands: DLP_CLNT },
        Port { name: "dlp:FKCL", kind: PortKind::Service, max_sessions: 1, commands: DLP_FKCL },
    ];

    fn create(m: &mut Machine) -> Self {
        let events = Events {
            broadcast: m.register_event("dlp:SRVR::TitleBroadcastCallback", |m, _, late| {
                m.with(|dlp: &mut Self, m| dlp.server.broadcast(m, dlp.events, late));
            }),
            server: m.register_event("dlp:SRVR::ServerConnectionManager", |m, _, late| {
                m.with(|dlp: &mut Self, m| dlp.server.step(m, dlp.events, late));
            }),
            scan: m.register_event("DLP::BeaconScanCallback", |m, index, late| {
                m.with(|dlp: &mut Self, m| dlp.clients[index as usize].scan(m, dlp.events, late));
            }),
            client: m.register_event("DLP::ClientConnectionManager", |m, index, late| {
                m.with(|dlp: &mut Self, m| dlp.clients[index as usize].step(m, dlp.events, late));
            }),
        };
        Self { events, server: Server::default(), clients: [Client::new(CLNT), Client::new(FKCL)] }
    }
    /// Only `StartSession` sleeps.
    fn woken(&mut self, m: &mut Machine, r: &mut Request, _: Wake, _: WakeReason) -> KResult {
        let events = self.events;
        self.client(r).connected(m, events)?;
        r.reply_ok();
        Ok(())
    }
}
impl State for Dlp {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"DLP ", 1, |w| {
            self.server.save(w);
            self.clients.iter().for_each(|client| client.save(w));
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"DLP ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.server.load(r)?;
            self.clients.iter_mut().try_for_each(|client| client.load(r))
        })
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

impl Dlp {
    /// The one behind the port of a request.
    fn client(&mut self, r: &Request) -> &mut Client {
        &mut self.clients[if r.target.port == 1 { CLNT } else { FKCL }]
    }
    fn get_event_description(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.DLP", "(STUBBED) GetEventDescription");
        // The C++ gives a header for 8 words and fills 7 of them.
        r.reply(ResultCode::SUCCESS, 8, 0).raw([0u32; 6]).skip(1);
        Ok(())
    }
}
