// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nwm. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-c-nwm`: nwm services: UDS local wireless, 802.11 beacon/EAPoL/secure data frames, SOC and stub tables.
//!
//! `nwm::UDS` is local wireless over a multiplayer room, with the frames of Citra and Azahar, so that players of those can
//! take part. `nwm::SOC` has one command, and the others are names.
//!
//! The room is an `Arc<RoomMember>` in [`Machine::ext`], put there before the services start: this module takes it when it is
//! made. Without one, or while it is in no room, the console is alone. The network thread only queues packets. A timing
//! event handles them every millisecond from `Initialize` to `Shutdown`, so that all state belongs to the emulation thread.
//!
//! What differs from the C++:
//!
//! - Frames that are too short or contradict themselves are dropped, and so are management frames and a refusal to let us
//!   in. The C++ reads beside the first and ends the program for the others.
//! - What a program does wrong is an error: a channel bound twice, a network of one or more than 16, buffers of the wrong
//!   size. The C++ ends the program.
//! - A scan leaves out beacons that do not fit into the buffer.
//! - A state has all of the connection. After a load the other consoles may have gone on without us, though.
//!
//! As in the C++, every network of a room is one air: a console that joins takes the first answer of any host, so a room is
//! for one network at a time. Run-Ahead must stay off in a room, because a packet cannot be taken back.

mod beacon;
mod ccmp;
mod frames;
mod protocol;
#[cfg(test)]
mod tests;

use crate::cfg::{Cfg, Config};
use beacon::NetworkBlock;
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ObjId, ResultCode, State, StateError,
    StateMode, StateReader, StateWriter,
};
use cal3ds_common::settings::{Hack, HackMode, find_hack};
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::{Request, Wake};
use cal3ds_kernel::objects::{Reset, WakeReason};
use cal3ds_kernel::process::{CodeSet, Process, SharedMemory};
use cal3ds_kernel::timing::{EventId, us_to_cycles};
use cal3ds_net::room::{BROADCAST_MAC, MacAddress};
use cal3ds_net::room_member::{MemberEvent, RoomMember, WifiPacket, WifiPacketType};
use frames::{MAX_DATA, SecureData};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

pub const MAX_NODES: usize = 16;
/// Stands for every node.
pub const BROADCAST_NODE: u16 = 0xFFFF;
/// The host always has this id.
pub const HOST_NODE: u16 = 1;
/// Those who watch have no id of their own.
const SPECTATOR_NODE: u16 = 0;

/// How to join: to play or to watch.
pub const CLIENT: u8 = 1;
pub const SPECTATOR: u8 = 2;

/// Values of [`ConnectionStatus::status`]. 0 before the first `Initialize`.
pub mod network_status {
    pub const NOT_CONNECTED: u32 = 3;
    pub const HOST: u32 = 6;
    pub const CONNECTING: u32 = 7;
    pub const CLIENT: u32 = 9;
    pub const SPECTATOR: u32 = 10;
}
/// Value of [`ConnectionStatus::change_reason`].
const REASON_ESTABLISHED: u32 = 1;

const DEFAULT_CHANNEL: u8 = 11;
const MAX_BINDS: usize = 16;
const MIN_RECEIVE_BUFFER: u32 = 0x5F4;
/// Words that `PullPacket` returns at most. Nobody knows why, but the console's module has this number in it.
const MAX_PULL_WORDS: u32 = 0x172;
/// The longest static buffer that a descriptor can name.
const STATIC_MAX: u32 = 0x3_FFFF;

/// How often packets are looked for.
const RECEIVE_INTERVAL_US: i64 = 1000;
/// About 380 ms on a console.
const SCAN_TIME: Duration = Duration::from_millis(300);
/// 300 ms at first, but that is too little for players who are far away.
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
/// [`Wake::tag`] of a thread that joins. One that scans has its reply already.
const JOINS: u16 = 1;

const fn error(description: ErrorDescription, summary: ErrorSummary, level: ErrorLevel) -> ResultCode {
    ResultCode::new(description as u32, ErrorModule::UDS, summary, level)
}
const NOT_INITIALIZED: ResultCode =
    error(ErrorDescription::NotInitialized, ErrorSummary::StatusChanged, ErrorLevel::Status);
const WRONG_STATUS: ResultCode = ResultCode::new(490, ErrorModule::UDS, ErrorSummary::InvalidState, ErrorLevel::Status);
const NOT_FOUND: ResultCode = error(ErrorDescription::NotFound, ErrorSummary::WrongArgument, ErrorLevel::Status);
const TOO_LARGE: ResultCode = error(ErrorDescription::TooLarge, ErrorSummary::WrongArgument, ErrorLevel::Usage);
/// For arguments that no program may use.
const NOT_ALLOWED: ResultCode = error(ErrorDescription::NotAuthorized, ErrorSummary::WrongArgument, ErrorLevel::Usage);
const NOT_CONNECTED: ResultCode =
    error(ErrorDescription::NotAuthorized, ErrorSummary::InvalidState, ErrorLevel::Status);
const NOT_THE_HOST: ResultCode = error(ErrorDescription::NotAuthorized, ErrorSummary::InvalidState, ErrorLevel::Usage);
const TOO_MANY_BINDS: ResultCode =
    error(ErrorDescription::OutOfMemory, ErrorSummary::OutOfResource, ErrorLevel::Status);
const TIMEOUT: ResultCode = error(ErrorDescription::Timeout, ErrorSummary::Canceled, ErrorLevel::Status);
// Where the C++ ends the program.
const WRONG_SIZE: ResultCode = error(ErrorDescription::InvalidSize, ErrorSummary::WrongArgument, ErrorLevel::Usage);
const WRONG_NODE_COUNT: ResultCode =
    error(ErrorDescription::OutOfRange, ErrorSummary::WrongArgument, ErrorLevel::Usage);
const CHANNEL_IN_USE: ResultCode =
    error(ErrorDescription::AlreadyExists, ErrorSummary::InvalidState, ErrorLevel::Status);
const BAD_BEACON: ResultCode = error(ErrorDescription::InvalidSection, ErrorSummary::WrongArgument, ErrorLevel::Usage);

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

/// Another console, as the host knows it.
#[derive(Clone, Copy, Debug, Default)]
struct Peer {
    /// Not yet after its authentication.
    connected: bool,
    spectator: bool,
    node_id: u16,
}

/// A program listens on a channel.
struct Bind {
    /// The number that the program has for it.
    id: u32,
    /// The only node it listens to, or [`BROADCAST_NODE`].
    from: u16,
    event: KRef,
    /// Sender and data.
    packets: VecDeque<(u16, Vec<u8>)>,
}

pub struct Nwm {
    /// Signalled at each change of `status`.
    status_event: KRef,
    /// For received data, but nothing uses it. Held as long as the console's module would.
    receive_memory: Option<KRef>,
    initialized: bool,
    status: ConnectionStatus,
    /// As many as the network can have, and the host first.
    nodes: Vec<NodeInfo>,
    own_node: NodeInfo,
    /// [`CLIENT`] or [`SPECTATOR`], of the last join.
    kind: u8,
    /// By channel.
    binds: BTreeMap<u8, Bind>,
    /// Of the radio, so of no meaning here.
    channel: u8,
    network: NetworkBlock,
    peers: BTreeMap<MacAddress, Peer>,
    /// The oldest first.
    beacons: VecDeque<WifiPacket>,
    /// Signalled when the host lets us in.
    connection_event: Option<KRef>,

    beacon_timer: EventId,
    receive_timer: EventId,
    room: Option<Arc<RoomMember>>,
    /// While the module is initialized, see [`Nwm::listen`].
    packets: Option<Receiver<MemberEvent>>,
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
    /// Keeps its place in the room; [`Module::loaded`] only makes that fit what was loaded.
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        let room = m.ext.get::<Arc<RoomMember>>().cloned();
        if room.is_none() {
            log::error!(target: "Service.NWM", "There is no network of rooms");
        }
        let nwm = Self {
            status_event: m.kernel.create_event(Reset::OneShot, "NWM::connection_status_event"),
            receive_memory: None,
            initialized: false,
            status: ConnectionStatus::default(),
            nodes: Vec::new(),
            own_node: NodeInfo::default(),
            kind: 0,
            binds: BTreeMap::new(),
            channel: DEFAULT_CHANNEL,
            network: NetworkBlock::zeroed(),
            peers: BTreeMap::new(),
            beacons: VecDeque::new(),
            connection_event: None,
            beacon_timer: m.register_event("UDS::BeaconBroadcastCallback", |m, _, late| {
                m.with(|nwm: &mut Self, m| nwm.broadcast_beacon(m, late));
            }),
            receive_timer: m.register_event("UDS::ReceivePackets", |m, _, late| {
                m.with(|nwm: &mut Self, m| {
                    nwm.receive(m);
                    if nwm.initialized {
                        m.timing.schedule(us_to_cycles(RECEIVE_INTERVAL_US) - late, nwm.receive_timer, 0, None);
                    }
                });
            }),
            room,
            packets: None,
        };
        let mac = nwm.uds_mac_address(m);
        m.kernel.set_mac_address(mac);
        nwm
    }
    fn woken(&mut self, _: &mut Machine, r: &mut Request, wake: Wake, why: WakeReason) -> KResult {
        if wake.tag == JOINS {
            if why == WakeReason::Timeout {
                log::error!(target: "Service.NWM", "timed out when trying to connect to UDS server");
                return Err(TIMEOUT);
            }
            r.reply_ok();
        }
        Ok(())
    }
    fn loaded(&mut self, _: &mut Machine) {
        self.listen();
    }
}
impl State for Nwm {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"NWM ", 1, |w| {
            w.object(Some(&self.status_event));
            w.object(self.receive_memory.as_ref());
            w.object(self.connection_event.as_ref());
            w.flag(self.initialized);
            w.pod(&self.status);
            w.slice(&self.nodes);
            w.pod(&self.own_node);
            w.pod(&[self.kind, self.channel]);
            w.pod(&self.network);
            w.pod(&(self.binds.len() as u32));
            for (channel, bind) in &self.binds {
                w.pod(channel);
                w.pod(&bind.id);
                w.pod(&bind.from);
                w.object(Some(&bind.event));
                w.pod(&(bind.packets.len() as u32));
                for (from, data) in &bind.packets {
                    w.pod(from);
                    w.slice(data);
                }
            }
            w.pod(&(self.peers.len() as u32));
            for (mac, peer) in &self.peers {
                w.pod(mac);
                w.flag(peer.connected);
                w.flag(peer.spectator);
                w.pod(&peer.node_id);
            }
            w.pod(&(self.beacons.len() as u32));
            for beacon in &self.beacons {
                w.pod(&beacon.from);
                w.pod(&beacon.channel);
                w.slice(&beacon.data);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"NWM ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            let missing = StateError::Invalid("an event of nwm is missing");
            self.status_event = r.object()?.ok_or(missing)?;
            self.receive_memory = r.object()?;
            self.connection_event = r.object()?;
            self.initialized = r.flag()?;
            self.status = r.pod()?;
            self.nodes = r.vec()?;
            self.own_node = r.pod()?;
            [self.kind, self.channel] = r.pod()?;
            self.network = r.pod()?;
            self.binds.clear();
            for _ in 0..r.pod::<u32>()? {
                let channel = r.pod()?;
                let (id, from, event) = (r.pod()?, r.pod()?, r.object()?.ok_or(missing)?);
                let packets = (0..r.pod::<u32>()?).map(|_| Ok((r.pod()?, r.vec()?))).collect::<Result<_, _>>()?;
                self.binds.insert(channel, Bind { id, from, event, packets });
            }
            self.peers.clear();
            for _ in 0..r.pod::<u32>()? {
                let mac = r.pod()?;
                let peer = Peer { connected: r.flag()?, spectator: r.flag()?, node_id: r.pod()? };
                self.peers.insert(mac, peer);
            }
            self.beacons.clear();
            for _ in 0..r.pod::<u32>()? {
                let (from, channel, data) = (r.pod()?, r.pod()?, r.vec()?);
                let (kind, to) = (WifiPacketType::Beacon, BROADCAST_MAC);
                self.beacons.push_back(WifiPacket { kind, data, from, to, channel });
            }
            if r.mode() == StateMode::SaveState {
                // What has come since belongs to another time.
                self.packets = None;
            }
            Ok(())
        })
    }
}

/// The address in `cfg`.
fn console_mac(m: &mut Machine) -> MacAddress {
    // The console's own `cfg` keeps it in the same file.
    m.with(|cfg: &mut Cfg, _| cfg.config().mac()).unwrap_or_else(|| Config::open(&m.dirs).mac())
}

/// Local wireless for `dlp`, which has no `nwm` session of its own.
impl Nwm {
    /// `shared_memory` is the size of the memory for received data. The memory itself is not used.
    pub fn uds_initialize(
        &mut self,
        m: &mut Machine,
        shared_memory: u32,
        version: u16,
        node: &NodeInfo,
    ) -> KResult<ObjId> {
        log::debug!(target: "Service.NWM", "Initialize: version {version:#X}, {shared_memory:#X} bytes");
        self.own_node = *node;
        self.initialized = true;
        self.status = ConnectionStatus { status: network_status::NOT_CONNECTED, ..Default::default() };
        self.nodes = vec![*node];
        self.binds.clear();
        self.listen();
        m.timing.unschedule(self.receive_timer, 0);
        m.timing.schedule(us_to_cycles(RECEIVE_INTERVAL_US), self.receive_timer, 0, None);
        Ok(self.status_event.id())
    }
    /// Who hosts goes on with that, as in the C++, until `Initialize` is called again.
    pub fn uds_shutdown(&mut self, m: &mut Machine) {
        self.initialized = false;
        self.listen();
        m.timing.unschedule(self.receive_timer, 0);
        self.signal_binds(m);
        self.peers.clear();
        self.receive_memory = None;
    }
    pub fn uds_begin_hosting(&mut self, m: &mut Machine, network: &NetworkInfo, _passphrase: &[u8]) -> KResult {
        self.host(m, NetworkBlock::of(network).ok_or(TOO_LARGE)?)
    }
    // TODO of the C++: store the passphrase, and ask those for it who want to join.
    fn host(&mut self, m: &mut Machine, network: NetworkBlock) -> KResult {
        // The console's module ends itself for less than 2.
        if !(2..=MAX_NODES).contains(&network.max_nodes.into()) {
            log::error!(target: "Service.NWM", "Trying to host a network of {} members", network.max_nodes);
            return Err(WRONG_NODE_COUNT);
        }
        if usize::from(network.application_data_size) > beacon::MAX_APPLICATION_DATA {
            return Err(TOO_LARGE);
        }
        self.network = network;
        self.network.oui = beacon::OUI;
        self.network.oui_type = beacon::NETWORK_INFO;
        self.network.host_mac = self.uds_mac_address(m);
        self.network.total_nodes = 1;
        // The game may prefer one.
        if network.channel != 0 {
            self.channel = network.channel;
        } else {
            self.network.channel = DEFAULT_CHANNEL;
        }
        self.own_node.network_node_id = HOST_NODE;
        self.nodes = vec![NodeInfo::default(); network.max_nodes.into()];
        self.nodes[0] = self.own_node;
        self.status.status = network_status::HOST;
        self.status.change_reason = REASON_ESTABLISHED;
        self.status.max_nodes = network.max_nodes;
        self.status.total_nodes = 1;
        self.status.network_node_id = HOST_NODE;
        self.status.nodes[0] = HOST_NODE;
        self.status.node_bitmask |= 1;
        self.status.changed_nodes |= 1;
        m.signal(self.status_event.id());
        // One that a `Shutdown` left would go on beside it.
        m.timing.unschedule(self.beacon_timer, 0);
        self.schedule_beacon(m, 0);
        Ok(())
    }
    fn schedule_beacon(&self, m: &mut Machine, late: i64) {
        m.timing.schedule(us_to_cycles(beacon::INTERVAL_US) - late, self.beacon_timer, 0, None);
    }
    /// The networks that were heard of since the last scan. Forgets all, also those of other programs.
    pub fn uds_beacons(&mut self, communication_id: u32) -> Vec<NetworkInfo> {
        let beacons = std::mem::take(&mut self.beacons).into_iter();
        let networks = beacons.filter_map(|beacon| beacon::parse(&beacon.data, beacon.from, beacon.channel));
        networks.filter(|network| network.communication_id == communication_id).collect()
    }
    /// The status changes when the host answers; watch the event of `initialize`.
    pub fn uds_connect(&mut self, m: &mut Machine, network: &NetworkInfo, kind: u8, _passphrase: &[u8]) -> KResult {
        self.connect(m, NetworkBlock::of(network).ok_or(TOO_LARGE)?, kind);
        Ok(())
    }
    /// This event is signalled once the host has let us in. For a thread that sleeps until then, as in
    /// `ConnectToNetwork`. Call it after [`Nwm::uds_connect`], which forgets the one before.
    pub fn uds_signal_when_connected(&mut self, event: KRef) {
        self.connection_event = Some(event);
    }
    fn connect(&mut self, m: &mut Machine, network: NetworkBlock, kind: u8) {
        // What is here already is no answer to this.
        self.receive(m);
        self.network = network;
        self.kind = kind;
        self.connection_event = None;
        self.status.status = network_status::CONNECTING;
        self.send(WifiPacketType::Authentication, network.host_mac, frames::authentication(1));
    }
    pub fn uds_disconnect(&mut self, m: &mut Machine) -> KResult {
        let is_host = self.status.status == network_status::HOST;
        // A host only loses its clients: the console is strange here, and so are we.
        let status = if is_host { network_status::HOST } else { network_status::NOT_CONNECTED };
        self.reset_status(status);
        if is_host {
            return Err(WRONG_STATUS);
        }
        m.signal(self.status_event.id());
        // TODO of the C++: a reason.
        self.send(WifiPacketType::Deauthentication, self.network.host_mac, Vec::new());
        self.signal_binds(m);
        Ok(())
    }
    pub fn uds_destroy(&mut self, m: &mut Machine) -> KResult {
        m.timing.unschedule(self.beacon_timer, 0);
        if self.status.status != network_status::HOST {
            log::warn!(target: "Service.NWM", "DestroyNetwork: the status is {}", self.status.status);
            return Err(WRONG_STATUS);
        }
        // TODO of the C++: three deauthentication packets.
        self.reset_status(network_status::NOT_CONNECTED);
        m.signal(self.status_event.id());
        self.signal_binds(m);
        Ok(())
    }
    /// The node id stays.
    fn reset_status(&mut self, status: u32) {
        let network_node_id = self.status.network_node_id;
        self.status = ConnectionStatus { status, network_node_id, ..Default::default() };
        self.peers.clear();
    }
    /// [`BROADCAST_NODE`] is everybody.
    pub fn uds_eject(&mut self, _: &mut Machine, node: u16) -> KResult {
        if node == HOST_NODE {
            return Err(NOT_ALLOWED);
        }
        if self.status.status != network_status::HOST {
            log::warn!(target: "Service.NWM", "EjectClient: the status is {}", self.status.status);
            return Err(NOT_THE_HOST);
        }
        // Success also if nobody has this id.
        if let Some(mac) = self.mac_of(node, 0) {
            for _ in 0..if node == BROADCAST_NODE { 3 } else { 1 } {
                self.send(WifiPacketType::Deauthentication, mac, Vec::new());
            }
        }
        Ok(())
    }
    /// Leaves `changed_nodes` as it is, which `GetConnectionStatus` resets.
    pub fn uds_status(&self) -> ConnectionStatus {
        self.status
    }
    pub fn uds_node(&self, id: u16) -> Option<NodeInfo> {
        self.nodes.iter().find(|node| node.network_node_id == id).copied()
    }
    /// Of the room if we are in one, or else of the console.
    pub fn uds_mac_address(&self, m: &mut Machine) -> MacAddress {
        let own = console_mac(m);
        let Some(room) = self.room.as_ref().filter(|room| room.is_connected()) else { return own };
        let mac = room.mac();
        if mac != own {
            log::warn!(target: "Service.NWM", "The room gave us another address than the console has. Using that of the room.");
        }
        mac
    }
    fn is_in_network(&self) -> bool {
        matches!(self.status.status, network_status::HOST | network_status::CLIENT | network_status::SPECTATOR)
    }
    /// An event that is signalled for each packet on the channel.
    pub fn uds_bind(&mut self, m: &mut Machine, node_id: u32, buffer: u32, channel: u8, from: u16) -> KResult<ObjId> {
        self.bind_channel(m, node_id, buffer, channel, from).map(|event| event.id())
    }
    fn bind_channel(&mut self, m: &mut Machine, id: u32, buffer: u32, channel: u8, from: u16) -> KResult<KRef> {
        log::debug!(target: "Service.NWM", "Bind: id {id}, {buffer:#X} bytes, channel {channel}, from {from}");
        if channel == 0 || id == 0 {
            return Err(NOT_ALLOWED);
        }
        if self.binds.len() >= MAX_BINDS {
            return Err(TOO_MANY_BINDS);
        }
        if buffer < MIN_RECEIVE_BUFFER {
            return Err(TOO_LARGE);
        }
        // TODO of the C++: more than one for a channel.
        if self.binds.contains_key(&channel) {
            log::error!(target: "Service.NWM", "Channel {channel} is bound already");
            return Err(CHANNEL_IN_USE);
        }
        let event = m.kernel.create_event(Reset::OneShot, &format!("NWM::BindNodeEvent{id}"));
        self.binds.insert(channel, Bind { id, from, event: event.clone(), packets: VecDeque::new() });
        Ok(event)
    }
    pub fn uds_unbind(&mut self, m: &mut Machine, node_id: u32) {
        // TODO of the C++: what the console does if there is none.
        let channel = self.binds.iter().find(|(_, bind)| bind.id == node_id).map(|(channel, _)| *channel);
        if let Some(bind) = channel.and_then(|channel| self.binds.remove(&channel)) {
            m.signal(bind.event.id());
        }
    }
    pub fn uds_send(&mut self, _: &mut Machine, to: u16, channel: u8, flags: u8, data: &[u8]) -> KResult {
        if !matches!(self.status.status, network_status::CLIENT | network_status::HOST) {
            log::error!(target: "Service.NWM", "SendTo: the status is {}", self.status.status);
            return Err(NOT_CONNECTED);
        }
        let from = self.status.network_node_id;
        if to == 0 || to == from {
            log::error!(target: "Service.NWM", "SendTo: node {to} cannot get a packet");
            return Err(NOT_FOUND);
        }
        if flags >> 2 != 0 {
            log::error!(target: "Service.NWM", "Unexpected flags {flags:#04X}");
        }
        let mac = self.mac_of(to, flags).ok_or(NOT_FOUND)?;
        if data.len() > MAX_DATA {
            return Err(TOO_LARGE);
        }
        // TODO of the C++: encrypt it.
        let packet = SecureData { is_management: false, channel, to, from, data };
        self.send(WifiPacketType::Data, mac, packet.frame());
        Ok(())
    }
    /// The next packet for a bind node, if it is not longer than `limit`.
    pub fn uds_receive(&mut self, node_id: u32, limit: usize) -> KResult<Option<Vec<u8>>> {
        Ok(self.uds_receive_from(node_id, limit)?.map(|(_, data)| data))
    }
    /// The same with the node that sent it.
    pub fn uds_receive_from(&mut self, node_id: u32, limit: usize) -> KResult<Option<(u16, Vec<u8>)>> {
        let is_in_network = self.is_in_network();
        let Some(bind) = self.binds.values_mut().find(|bind| is_in_network && bind.id == node_id) else {
            log::error!(target: "Service.NWM", "PullPacket: status {}, bind node {node_id:#X}", self.status.status);
            return Err(NOT_CONNECTED);
        };
        if bind.packets.front().is_some_and(|(_, data)| data.len() > limit) {
            log::error!(target: "Service.NWM", "Data size was too large.");
            return Err(TOO_LARGE);
        }
        Ok(bind.packets.pop_front())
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
    /// The version is always 0x100.
    fn initialize_deprecated(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.initialize(m, r, false)
    }
    fn initialize_with_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.initialize(m, r, true)
    }
    fn initialize(&mut self, m: &mut Machine, r: &mut Request, has_version: bool) -> KResult {
        let mut args = r.args();
        let size = args.raw()?;
        let mut node: NodeInfo = args.raw()?;
        let version = if has_version { args.raw()? } else { 0x100 };
        let memory = args.object()?;
        let given = memory.as_ref().and_then(|memory| m.kernel.get::<SharedMemory>(memory.id()));
        if given.is_none_or(|memory| memory.size != size) {
            log::error!(target: "Service.NWM", "Invalid shared memory size.");
            return Err(WRONG_SIZE);
        }

        // Some games want everybody to have another seed. That way people play them who have not set up their console.
        let process = m.kernel.get::<Process>(r.process);
        let code = process.and_then(|process| m.kernel.get::<CodeSet>(process.code_set.id()));
        let title = code.map_or(0, |code| code.program_id);
        if find_hack(Hack::SpoofFriendCodeSeed, title) == Some(HackMode::Force) {
            let mac = self.uds_mac_address(m);
            bytemuck::bytes_of_mut(&mut node.friend_code_seed)[..mac.len()].copy_from_slice(&mac);
        }

        self.uds_initialize(m, size, version, &node)?;
        self.receive_memory = memory;
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&self.status_event);
        Ok(())
    }
    fn shutdown(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.uds_shutdown(m);
        r.reply_ok();
        Ok(())
    }
    fn begin_hosting_network_deprecated(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        // The console takes 0x108 bytes from the command, but the last 0xCC of them are what happens to be there.
        let network = NetworkBlock::from_start(&args.raw()?);
        let size = args.raw::<u32>()?;
        if args.static_buffer()?.len() != size as usize {
            return Err(WRONG_SIZE);
        }
        self.host(m, network)?;
        r.reply_ok();
        Ok(())
    }
    fn begin_hosting_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size = args.raw::<u32>()?;
        let network = network_block(&args.static_buffer()?)?;
        if args.static_buffer()?.len() != size as usize {
            return Err(WRONG_SIZE);
        }
        self.host(m, network)?;
        r.reply_ok();
        Ok(())
    }
    fn eject_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let node = r.args().raw()?;
        self.uds_eject(m, node)?;
        r.reply_ok();
        Ok(())
    }
    fn eject_spectators(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.NWM", "(STUBBED) EjectSpectators");
        r.reply_ok();
        Ok(())
    }
    /// Would let nobody else in with flag 1.
    fn update_network_attribute(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (nodes, flag) = (args.raw::<u16>()?, args.raw::<u8>()?);
        log::warn!(target: "Service.NWM", "(STUBBED) UpdateNetworkAttribute: nodes {nodes:#b}, flag {flag:#X}");
        r.reply_ok();
        Ok(())
    }
    fn destroy_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.uds_destroy(m)?;
        r.reply_ok();
        Ok(())
    }
    fn connect_to_network_deprecated(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let network = NetworkBlock::from_start(&args.raw()?);
        let kind = args.raw()?;
        self.join(m, r, network, kind);
        Ok(())
    }
    fn connect_to_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let kind = args.raw()?;
        args.skip(1); // The size of the passphrase.
        let network = network_block(&args.static_buffer()?)?;
        self.join(m, r, network, kind);
        Ok(())
    }
    fn join(&mut self, m: &mut Machine, r: &mut Request, network: NetworkBlock, kind: u8) {
        self.connect(m, network, kind);
        let wake = Wake { tag: JOINS, ..Wake::default() };
        let event = r.sleep(m, "uds::ConnectToNetwork", Some(JOIN_TIMEOUT), wake);
        self.uds_signal_when_connected(event);
    }
    fn disconnect_network(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.uds_disconnect(m)?;
        r.reply_ok();
        Ok(())
    }
    fn get_connection_status(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 13, 0).raw(self.status);
        // Or the game would hear of the same change again. TODO of the C++: when exactly the console does this.
        self.status.changed_nodes = 0;
        Ok(())
    }
    fn get_node_information(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw()?;
        if !self.initialized {
            return Err(NOT_INITIALIZED);
        }
        let node = self.uds_node(id).ok_or(NOT_FOUND)?;
        r.reply(ResultCode::SUCCESS, 11, 0).raw(node);
        Ok(())
    }
    fn decrypt_beacon_data(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let network = network_block(&args.static_buffer()?)?;
        let (first, second) = (args.static_buffer()?, args.static_buffer()?);
        let mut nodes = beacon::decrypt_nodes(&network, &first, &second).ok_or(BAD_BEACON)?;
        nodes.resize(MAX_NODES, NodeInfo::default());
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, bytemuck::cast_slice(&nodes).to_vec());
        Ok(())
    }
    fn recv_beacon_broadcast_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const REPLY_HEADER: u32 = 12;
        const ENTRY_HEADER: usize = 0x1C;
        let mut args = r.args();
        let size: u32 = args.raw()?;
        args.skip(2);
        let host: MacAddress = args.raw()?;
        // The rest of the scan is not initialized. TODO of the C++: compare the communication id and the id behind it.
        args.skip(9 + 2);
        // Programs make an event for this and then forget it, so nobody waits on it.
        args.object()?;
        let out = args.mapped()?;
        if out.len() != size {
            return Err(WRONG_SIZE);
        }

        let (mut end, mut count) = (REPLY_HEADER, 0u32);
        for beacon in self.take_beacons(host) {
            let total = ENTRY_HEADER + beacon.data.len();
            if end as usize + total > size as usize {
                log::warn!(target: "Service.NWM", "There is no room for the beacon of {:02X?}", beacon.from);
                continue;
            }
            let mut entry = Vec::with_capacity(total);
            entry.extend((total as u32).to_le_bytes());
            entry.extend([0, beacon.channel, 0, 0]);
            entry.extend(beacon.from);
            entry.extend([0; 6]);
            // TODO of the C++: what this size is for.
            entry.extend((total as u32).to_le_bytes());
            entry.extend((ENTRY_HEADER as u32).to_le_bytes());
            entry.extend(beacon.data);
            out.write(end, &entry)?;
            end += total as u32;
            count += 1;
        }
        out.write(0, bytemuck::bytes_of(&[size, end, count]))?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&out);
        r.sleep(m, "uds::RecvBeaconBroadcastData", Some(SCAN_TIME), Wake::default());
        Ok(())
    }
    /// Of one host, or of all. TODO of the C++: whether the console forgets only those that it returns.
    fn take_beacons(&mut self, host: MacAddress) -> VecDeque<WifiPacket> {
        if host == BROADCAST_MAC {
            return std::mem::take(&mut self.beacons);
        }
        let at = self.beacons.iter().position(|beacon| beacon.from == host);
        at.and_then(|at| self.beacons.remove(at)).into_iter().collect()
    }
    fn set_application_data(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let size = args.raw::<u32>()?;
        let data = args.static_buffer()?;
        if data.len() != size as usize {
            return Err(WRONG_SIZE);
        }
        if !self.network.set_application_data(&data) {
            return Err(TOO_LARGE);
        }
        r.reply_ok();
        Ok(())
    }
    fn get_application_data(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let room = r.args().raw::<u32>()?;
        let mut data = self.network.application_data();
        if (room as usize) < data.len() {
            // The C++ leaves the words of the buffer as they are.
            data = &[];
        }
        r.reply(ResultCode::SUCCESS, 2, 2).raw(data.len() as u32).static_buffer(0, data.to_vec());
        Ok(())
    }
    fn bind(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (id, buffer, channel, from) = (args.raw()?, args.raw()?, args.raw()?, args.raw()?);
        let event = self.bind_channel(m, id, buffer, channel, from)?;
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&event);
        Ok(())
    }
    fn unbind(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw()?;
        if id == 0 {
            return Err(NOT_ALLOWED);
        }
        self.uds_unbind(m, id);
        // TODO of the C++: what the last three are.
        r.reply(ResultCode::SUCCESS, 5, 0).raw([id, 0, 0, 0]);
        Ok(())
    }
    fn pull_packet(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let [id, words, limit] = r.args().raw::<[u32; 3]>()?;
        let room = 4 * words.min(MAX_PULL_WORDS) as usize;
        // The C++ writes behind the buffer if that is the smaller one.
        let (from, mut data) = self.uds_receive_from(id, room.min(limit as usize))?.unwrap_or_default();
        let len = data.len() as u32;
        data.resize(room, 0);
        r.reply(ResultCode::SUCCESS, 3, 2).raw(len).raw(from).static_buffer(0, data);
        Ok(())
    }
    fn send_to(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let (to, channel) = (args.raw()?, args.raw()?);
        args.skip(1);
        let (size, flags): (u32, _) = (args.raw()?, args.raw()?);
        let data = args.static_buffer()?;
        self.uds_send(m, to, channel, flags, data.get(..size as usize).ok_or(WRONG_SIZE)?)?;
        r.reply_ok();
        Ok(())
    }
    fn get_channel(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let channel = if self.status.status == network_status::NOT_CONNECTED { 0 } else { self.channel };
        r.reply(ResultCode::SUCCESS, 2, 0).raw(channel);
        Ok(())
    }
    /// `nwm::SOC`. The address of the console, whatever the room gave us.
    fn get_mac_address(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let size = r.args().raw::<u32>()?;
        let mut out = vec![0; size.min(STATIC_MAX) as usize];
        out.iter_mut().zip(console_mac(m)).for_each(|(out, byte)| *out = byte);
        r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, out);
        Ok(())
    }
}

/// `NetworkInfo` as a program sends it.
fn network_block(buffer: &[u8]) -> KResult<NetworkBlock> {
    bytemuck::try_pod_read_unaligned(buffer).map_err(|_| WRONG_SIZE)
}
