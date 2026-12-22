// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nwm/nwm_uds.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! What goes to and comes from the other consoles in the room.
//!
//! A console joins like this: it sends authentication 1; the host answers with authentication 2 and an association
//! response; it sends EAPoL-Start with its name; the host answers with EAPoL-Logoff, which has its node id and all others.
//! The host sends that to everybody, so that the others learn of the new one. On a console they get another packet.

use super::frames::{self, EapolLogoff, EapolStart, SecureData};
use super::{BROADCAST_NODE, CLIENT, Nwm, Peer, SPECTATOR, beacon, network_status as status};
use super::{HOST_NODE, MAX_NODES, NodeInfo, REASON_ESTABLISHED};
use cal3ds_api::KRef;
use cal3ds_kernel::Machine;
use cal3ds_net::room::{BROADCAST_MAC, MacAddress};
use cal3ds_net::room_member::{MemberEvent, WifiPacket, WifiPacketType};

/// Beacons that are kept until the program asks for them. TODO of the C++: the number of the console.
const MAX_BEACONS: usize = 15;
/// Packets that wait on a channel. The console has a buffer of the size the program asks for; the C++ has no end.
const MAX_WAITING: usize = 0x1000;

impl Nwm {
    /// Only in a room.
    pub(super) fn send_packet(&self, mut packet: WifiPacket) {
        if let Some(room) = self.room.as_ref().filter(|room| room.is_connected()) {
            packet.from = room.mac();
            room.send_wifi(&packet);
        }
    }
    pub(super) fn send(&self, kind: WifiPacketType, to: MacAddress, data: Vec<u8>) {
        self.send_packet(WifiPacket { kind, data, from: [0; 6], to, channel: self.channel });
    }
    /// Where to send what is for a node. `None` if nobody has this id.
    pub(super) fn mac_of(&self, node: u16, flags: u8) -> Option<MacAddress> {
        const BROADCAST: u8 = 2;
        if flags & BROADCAST != 0 || node == BROADCAST_NODE {
            return Some(BROADCAST_MAC);
        }
        if node == HOST_NODE {
            return Some(self.network.host_mac);
        }
        self.peers.iter().find(|(_, peer)| peer.node_id == node && peer.connected).map(|(mac, _)| *mac)
    }

    pub(super) fn broadcast_beacon(&mut self, m: &mut Machine, late: i64) {
        if !self.is_host() {
            return;
        }
        self.send(WifiPacketType::Beacon, BROADCAST_MAC, beacon::beacon(&self.network, &self.nodes));
        self.schedule_beacon(m, late);
    }
    /// Not a thing of the console: emulators tell each other the ids so.
    fn broadcast_node_map(&self) {
        let players = self.peers.iter().filter(|(_, peer)| peer.connected && !peer.spectator);
        let players: Vec<_> = players.map(|(mac, peer)| (*mac, peer.node_id)).collect();
        self.send(WifiPacketType::NodeMap, BROADCAST_MAC, frames::node_map(&players));
    }

    /// Handles what came since the last call.
    pub(super) fn receive(&mut self, m: &mut Machine) {
        while let Some(event) = self.packets.as_ref().and_then(|packets| packets.try_recv().ok()) {
            if let MemberEvent::Wifi(packet) = event {
                self.handle(m, packet);
            }
        }
    }
    pub(super) fn handle(&mut self, m: &mut Machine, packet: WifiPacket) {
        let from = packet.from;
        let understood = match packet.kind {
            WifiPacketType::Beacon => {
                // Only the last one of each host.
                self.beacons.retain(|beacon| beacon.from != from);
                self.beacons.push_back(packet);
                if self.beacons.len() > MAX_BEACONS {
                    self.beacons.pop_front();
                }
                return;
            }
            WifiPacketType::Authentication => self.handle_authentication(&packet),
            WifiPacketType::AssociationResponse => self.handle_association_response(&packet),
            WifiPacketType::Deauthentication => {
                self.handle_deauthentication(m, from);
                return;
            }
            WifiPacketType::NodeMap => self.handle_node_map(&packet),
            WifiPacketType::Data => match frames::ether_type(&packet.data) {
                Some(frames::EAPOL) if EapolStart::is_start(&packet.data) => self.handle_eapol_start(m, &packet),
                Some(frames::EAPOL) => self.handle_eapol_logoff(m, &packet),
                Some(frames::SECURE_DATA) => self.handle_secure_data(m, packet),
                Some(_) => return,
                None => None,
            },
        };
        if understood.is_none() {
            log::warn!(target: "Service.NWM", "Dropped a damaged packet from {from:02X?}");
        }
    }

    // `None` means that the frame is damaged.

    fn handle_node_map(&mut self, packet: &WifiPacket) -> Option<()> {
        let nodes = frames::parse_node_map(&packet.data)?;
        if !self.is_host() {
            let peer = |node_id| Peer { connected: true, spectator: false, node_id };
            // Ids that no client can have would take the host's place, or none, if we host later. The C++ takes them.
            let clients = nodes.into_iter().filter(|(_, id)| (HOST_NODE + 1..=MAX_NODES as u16).contains(id));
            self.peers = clients.map(|(mac, node_id)| (mac, peer(node_id))).collect();
        }
        Some(())
    }

    /// Of the two, only the request needs an answer.
    fn handle_authentication(&mut self, packet: &WifiPacket) -> Option<()> {
        if frames::authentication_sequence(&packet.data)? != 1 {
            return Some(());
        }
        if !self.is_host() {
            log::error!(target: "Service.NWM", "Connection sequence aborted, because connection status is {}", self.status.status);
        } else if self.peers.contains_key(&packet.from) {
            log::error!(target: "Service.NWM", "Connection sequence aborted, because there is already a client with that address");
        } else if self.is_full() {
            // TODO of the C++: what the console sends here.
            log::error!(target: "Service.NWM", "Reached maximum nodes, but reject packet wasn't sent.");
        } else {
            self.peers.insert(packet.from, Peer::default());
            self.send(WifiPacketType::Authentication, packet.from, frames::authentication(2));
            // Everybody gets the same association id, which nobody looks at.
            let response = frames::association_response(1, self.network.network_id());
            self.send(WifiPacketType::AssociationResponse, packet.from, response);
        }
        Some(())
    }

    fn handle_association_response(&mut self, packet: &WifiPacket) -> Option<()> {
        let association_id = frames::association_id(&packet.data)?;
        if self.status.status == status::CONNECTING {
            // TODO of the C++: the console encrypts this and the answer.
            let start = EapolStart { association_id, kind: self.kind, node: self.own_node };
            self.send(WifiPacketType::Data, packet.from, start.frame());
        }
        Some(())
    }

    fn handle_eapol_start(&mut self, m: &mut Machine, packet: &WifiPacket) -> Option<()> {
        let start = EapolStart::parse(&packet.data)?;
        let peer = self.peers.get(&packet.from).copied();
        if !self.is_host() || self.is_full() || peer.is_none_or(|peer| peer.connected) {
            log::debug!(target: "Service.NWM", "Connection sequence aborted: status {}, client {peer:?}, full: {}", self.status.status, self.is_full());
            return Some(());
        }
        let mut node = start.node;
        match start.kind {
            CLIENT => {
                // A program that disconnects as a host stays one, with an empty status.
                let places = self.status.max_nodes.into();
                let index = self
                    .nodes
                    .iter()
                    .take(places)
                    .enumerate()
                    .position(|(i, _)| self.status.node_bitmask & 1 << i == 0);
                let Some(index) = index else {
                    log::error!(target: "Service.NWM", "No available connection slots in the network");
                    return Some(());
                };
                node.network_node_id = index as u16 + 1;
                self.status.node_bitmask |= 1 << index;
                self.status.changed_nodes |= 1 << index;
                self.status.nodes[index] = node.network_node_id;
                self.status.total_nodes += 1;
                self.nodes[index] = node;
                self.network.total_nodes = self.network.total_nodes.saturating_add(1);
                let peer = Peer { connected: true, spectator: false, node_id: node.network_node_id };
                self.peers.insert(packet.from, peer);
                self.broadcast_node_map();
            }
            SPECTATOR => {
                self.peers
                    .insert(packet.from, Peer { connected: true, spectator: true, node_id: super::SPECTATOR_NODE });
            }
            kind => {
                log::error!(target: "Service.NWM", "Client tried connecting with unknown connection type: {kind:#x}")
            }
        }
        let mut nodes = [NodeInfo::default(); MAX_NODES];
        nodes.iter_mut().zip(&self.nodes).for_each(|(out, node)| *out = *node);
        let answer = EapolLogoff {
            assigned_id: node.network_node_id,
            total_nodes: self.network.total_nodes,
            max_nodes: self.network.max_nodes,
            nodes,
        };
        // TODO of the C++: this for the new client alone, and a proper packet for all others.
        self.send(WifiPacketType::Data, BROADCAST_MAC, answer.frame());
        m.signal(self.status_event.id());
        Some(())
    }

    /// The host has let us in, or, if we are in already, somebody else.
    fn handle_eapol_logoff(&mut self, m: &mut Machine, packet: &WifiPacket) -> Option<()> {
        let is_new = self.status.status == status::CONNECTING;
        if !is_new && !matches!(self.status.status, status::CLIENT | status::SPECTATOR) {
            return Some(());
        }
        let answer = EapolLogoff::parse(&packet.data)?;
        if is_new {
            self.network.host_mac = packet.from;
            self.network.max_nodes = answer.max_nodes;
            self.status.network_node_id = answer.assigned_id;
            self.status.max_nodes = answer.max_nodes;
        } else {
            self.status.nodes = Default::default();
        }
        self.network.total_nodes = answer.total_nodes;
        self.status.total_nodes = answer.total_nodes;

        let mut present = 0;
        self.nodes = vec![NodeInfo::default(); usize::from(self.network.max_nodes).min(MAX_NODES)];
        for node in answer.nodes {
            // 0 is a free place. The C++ writes beside the list for an id that is too high.
            let index = usize::from(node.network_node_id).wrapping_sub(1);
            if let Some(place) = self.nodes.get_mut(index) {
                present |= 1 << index;
                self.status.nodes[index] = node.network_node_id;
                *place = node;
            }
        }
        if is_new {
            self.status.node_bitmask |= present;
            self.status.changed_nodes |= present;
            match self.kind {
                CLIENT => self.status.status = status::CLIENT,
                SPECTATOR => self.status.status = status::SPECTATOR,
                kind => log::error!(target: "Service.NWM", "Unknown connection type: {kind:#x}"),
            }
            self.status.change_reason = REASON_ESTABLISHED;
        } else {
            self.status.changed_nodes = self.status.node_bitmask ^ present;
            self.status.node_bitmask = present;
        }
        m.signal(self.status_event.id());
        if let Some(event) = self.connection_event.as_ref().filter(|_| is_new) {
            m.signal(event.id());
        }
        Some(())
    }

    fn handle_secure_data(&mut self, m: &mut Machine, packet: WifiPacket) -> Option<()> {
        let secure = SecureData::parse(&packet.data)?;
        let is_host = self.is_host();
        let own_id = self.status.network_node_id;
        if !self.is_in_network() || secure.from == own_id {
            return Some(());
        }
        if secure.to != own_id && secure.to != BROADCAST_NODE {
            if is_host {
                // To everybody, so that the right one gets it. TODO of the C++: whether a flag makes this go to one alone.
                self.send_packet(WifiPacket { to: BROADCAST_MAC, ..packet });
            } else if packet.to != BROADCAST_MAC {
                log::error!(target: "Service.NWM", "Received packet addressed to others but we're not a host");
            }
            return Some(());
        }
        if secure.is_management {
            // TODO of the C++, which ends the program: neither sent nor handled.
            log::error!(target: "Service.NWM", "Ignored a management packet from node {}", secure.from);
            return Some(());
        }
        // TODO of the C++: more than one bind node for a channel.
        let Some(bind) = self.binds.get_mut(&secure.channel) else { return Some(()) };
        if bind.from != BROADCAST_NODE && bind.from != secure.from {
            return Some(());
        }
        if bind.packets.len() >= MAX_WAITING {
            log::warn!(target: "Service.NWM", "Nobody fetches the packets on channel {}", secure.channel);
            return Some(());
        }
        bind.packets.push_back((secure.from, secure.data.to_vec()));
        m.signal(bind.event.id());
        Some(())
    }

    /// A client leaves. The host throws one out with the same frame, and as in the C++ that does nothing here.
    fn handle_deauthentication(&mut self, m: &mut Machine, from: MacAddress) {
        if !self.is_host() {
            log::error!(target: "Service.NWM", "Got deauthentication frame but we are not the host");
            return;
        }
        let Some(peer) = self.peers.remove(&from) else {
            log::error!(target: "Service.NWM", "Got deauthentication frame from unknown node");
            return;
        };
        if !peer.connected {
            return;
        }
        // For a spectator that is a free place.
        let Some(node) = self.nodes.iter_mut().find(|node| node.network_node_id == peer.node_id) else {
            log::error!(target: "Service.NWM", "There is no node {}", peer.node_id);
            return;
        };
        if !peer.spectator {
            let index = usize::from(peer.node_id) - 1;
            self.status.node_bitmask &= !(1 << index);
            self.status.changed_nodes |= 1 << index;
            self.status.total_nodes -= 1;
            self.status.nodes[index] = 0;
            self.network.total_nodes = self.network.total_nodes.saturating_sub(1);
            // TODO of the C++: tell the clients.
        }
        *node = NodeInfo { reserved: node.reserved, reserved2: node.reserved2, ..NodeInfo::default() };
        m.signal(self.status_event.id());
    }

    /// Only with this may the module wait for packets. While the program does not use it they are not even queued.
    pub(super) fn listen(&mut self) {
        if !self.initialized {
            self.packets = None;
        } else if self.packets.is_none() {
            self.packets = self.room.as_ref().map(|room| room.subscribe());
        }
    }
    pub(super) fn signal_binds(&mut self, m: &mut Machine) {
        let events: Vec<KRef> = std::mem::take(&mut self.binds).into_values().map(|bind| bind.event).collect();
        events.iter().for_each(|event| m.signal(event.id()));
    }
    fn is_host(&self) -> bool {
        self.status.status == status::HOST
    }
    fn is_full(&self) -> bool {
        self.status.max_nodes == self.status.total_nodes
    }
}
