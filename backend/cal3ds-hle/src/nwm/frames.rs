// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nwm (uds_connection, uds_data, and the node map of nwm_uds).
// Copyright Citra / Azahar Emulator Project contributors.
//! Bodies of the 802.11 frames that consoles in a room exchange, byte for byte those of Citra and Azahar.
//!
//! They come from anyone in the room: whoever reads one gets `None` if it is too short or says what cannot be. The C++
//! reads beside the frame then.

use super::{MAX_NODES, NodeInfo};
use cal3ds_net::room::MacAddress;
use std::array::from_fn;

pub const SECURE_DATA: u16 = 0x876D;
pub const EAPOL: u16 = 0x888E;
/// Bytes of the 802.2 header in front of data. Both access points are 0xAA, for the SNAP extension, 3 says that it is
/// unnumbered information, and the organization is 0. The protocol comes last.
const LLC: usize = 8;
/// Bytes of the `SecureData` header.
const SECURE_HEADER: usize = 14;
/// The most that `SendTo` takes.
pub const MAX_DATA: usize = 0x5C6;

/// From a packet capture of an o3DS XL that hosts a lobby of Super Smash Bros. 4.
pub const EXTRA_CAPABILITIES: u16 = 0x0431;
pub const TAG_SSID: u8 = 0;

const EAPOL_START: u16 = 0x201;
const EAPOL_LOGOFF: u16 = 0x202;
const EAPOL_NODE: usize = 0x28;
const EAPOL_START_SIZE: usize = 8 + EAPOL_NODE;
const EAPOL_LOGOFF_SIZE: usize = 24 + MAX_NODES * EAPOL_NODE;

pub fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*data.get(at..)?.first_chunk()?))
}
fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*data.get(at..)?.first_chunk()?))
}
pub fn name_to_wire(name: [u16; 10]) -> [u8; 20] {
    bytemuck::cast(name.map(u16::to_be_bytes))
}
pub fn name_from_wire(name: &[u8; 20]) -> [u16; 10] {
    from_fn(|i| u16::from_be_bytes([name[2 * i], name[2 * i + 1]]))
}

/// `sequence` is 1 for the request and 2 for the answer. The algorithm is 0, an open system, and so is the status.
pub fn authentication(sequence: u16) -> Vec<u8> {
    [0, sequence, 0].map(u16::to_le_bytes).concat()
}
pub fn authentication_sequence(body: &[u8]) -> Option<u16> {
    le16(body.get(..6)?, 2)
}

pub fn association_response(association_id: u16, network_id: u32) -> Vec<u8> {
    let mut body = [EXTRA_CAPABILITIES, 0, association_id | 0xC000].map(u16::to_le_bytes).concat();
    body.extend([TAG_SSID, 8]);
    body.extend(format!("{network_id:08X}").bytes());
    // TODO of the C++: tags for the supported rates, the channel and ERP.
    body
}
/// The association id if the host lets us in. The C++ ends the program if it does not.
pub fn association_id(body: &[u8]) -> Option<u16> {
    let id = le16(body, 4)?;
    (le16(body, 2)? == 0).then_some(id & 0x3FFF)
}

fn llc(protocol: u16) -> Vec<u8> {
    let [high, low] = protocol.to_be_bytes();
    vec![0xAA, 0xAA, 3, 0, 0, 0, high, low]
}
pub fn ether_type(frame: &[u8]) -> Option<u16> {
    be16(frame, 6)
}

/// Data of a program. Not encrypted, which is not how the console does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecureData<'a> {
    pub is_management: bool,
    pub channel: u8,
    pub to: u16,
    pub from: u16,
    pub data: &'a [u8],
}
impl SecureData<'_> {
    pub fn frame(&self) -> Vec<u8> {
        let size = (self.data.len() + SECURE_HEADER) as u16;
        let mut frame = llc(SECURE_DATA);
        frame.extend(size.to_be_bytes());
        frame.extend([0; 2]);
        // Without the first four bytes, which may be the header of another container.
        frame.extend((size - 4).to_be_bytes());
        frame.extend([self.is_management.into(), self.channel]);
        // TODO of the C++: the sequence number should go up with each packet.
        for word in [0, self.to, self.from] {
            frame.extend(u16::to_be_bytes(word));
        }
        frame.extend(self.data);
        frame
    }
}
impl<'a> SecureData<'a> {
    pub fn parse(frame: &'a [u8]) -> Option<Self> {
        let (header, data) = frame.get(LLC..)?.split_first_chunk::<SECURE_HEADER>()?;
        let size = usize::from(be16(header, 0)?).checked_sub(SECURE_HEADER)?;
        // More does not come from `SendTo`, and no program could fetch it.
        let data = data.get(..size).filter(|data| data.len() <= MAX_DATA)?;
        let (to, from) = (be16(header, 10)?, be16(header, 12)?);
        Some(Self { is_management: header[6] != 0, channel: header[7], to, from, data })
    }
}

fn node_to_wire(node: &NodeInfo, id: u16) -> [u8; EAPOL_NODE] {
    let mut out = [0; EAPOL_NODE];
    out[..8].copy_from_slice(&node.friend_code_seed.to_be_bytes());
    out[8..28].copy_from_slice(&name_to_wire(node.username));
    out[32..34].copy_from_slice(&id.to_be_bytes());
    out
}
fn node_from_wire(node: &[u8; EAPOL_NODE]) -> NodeInfo {
    NodeInfo {
        friend_code_seed: u64::from_be_bytes(from_fn(|i| node[i])),
        username: name_from_wire(&from_fn(|i| node[8 + i])),
        network_node_id: u16::from_be_bytes([node[32], node[33]]),
        ..NodeInfo::default()
    }
}

/// What a console that joins sends: who it is, and whether it plays ([`super::CLIENT`]) or watches ([`super::SPECTATOR`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EapolStart {
    pub association_id: u16,
    pub kind: u8,
    pub node: NodeInfo,
}
impl EapolStart {
    /// The console leaves the node id as it finds it in memory. Here it is 0, which a spectator keeps.
    pub fn frame(&self) -> Vec<u8> {
        let mut frame = llc(EAPOL);
        frame.extend(EAPOL_START.to_be_bytes());
        frame.extend(self.association_id.to_be_bytes());
        frame.extend([self.kind, 0, 0, 0]);
        frame.extend(node_to_wire(&self.node, 0));
        frame
    }
    pub fn is_start(frame: &[u8]) -> bool {
        be16(frame, LLC) == Some(EAPOL_START)
    }
    pub fn parse(frame: &[u8]) -> Option<Self> {
        let body = frame.get(LLC..)?.first_chunk::<EAPOL_START_SIZE>()?;
        Some(Self {
            association_id: be16(body, 2)?,
            kind: body[4],
            node: node_from_wire(body.last_chunk().expect("the size is fixed")),
        })
    }
}

/// The host's answer, with everybody who is in the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EapolLogoff {
    pub assigned_id: u16,
    pub total_nodes: u8,
    /// At most [`MAX_NODES`].
    pub max_nodes: u8,
    pub nodes: [NodeInfo; MAX_NODES],
}
impl EapolLogoff {
    pub fn frame(&self) -> Vec<u8> {
        let mut frame = llc(EAPOL);
        frame.extend(EAPOL_LOGOFF.to_be_bytes());
        frame.extend([0; 2]);
        frame.extend(self.assigned_id.to_be_bytes());
        // Room for the address of the client, which the C++ does not fill in.
        frame.extend([0; 12]);
        frame.extend([self.total_nodes, self.max_nodes, 0, 0, 0, 0]);
        self.nodes.iter().for_each(|node| frame.extend(node_to_wire(node, node.network_node_id)));
        frame
    }
    pub fn parse(frame: &[u8]) -> Option<Self> {
        let body = frame.get(LLC..)?.first_chunk::<EAPOL_LOGOFF_SIZE>()?;
        let (nodes, _) = body[24..].as_chunks::<EAPOL_NODE>();
        let max_nodes = body[19];
        (usize::from(max_nodes) <= MAX_NODES).then_some(Self {
            assigned_id: be16(body, 4)?,
            total_nodes: body[18],
            max_nodes,
            nodes: from_fn(|i| node_from_wire(&nodes[i])),
        })
    }
}

/// Which console has which node id. Not a frame of the console, only of the emulators.
pub fn node_map(nodes: &[(MacAddress, u16)]) -> Vec<u8> {
    let mut data = (nodes.len() as u64).to_le_bytes().to_vec();
    for (mac, id) in nodes {
        data.extend(mac);
        data.extend(id.to_le_bytes());
    }
    data
}
pub fn parse_node_map(data: &[u8]) -> Option<Vec<(MacAddress, u16)>> {
    let (count, entries) = data.split_first_chunk()?;
    let (entries, _) = entries.as_chunks::<8>();
    let entries = entries.get(..usize::try_from(u64::from_le_bytes(*count)).ok()?)?;
    Some(
        entries
            .iter()
            .map(|&[a, b, c, d, e, f, low, high]| ([a, b, c, d, e, f], u16::from_le_bytes([low, high])))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u16) -> NodeInfo {
        let mut username = [0; 10];
        username[..2].copy_from_slice(&[0x0041, 0x3042]);
        NodeInfo {
            friend_code_seed: 0x0102_0304_0506_0708,
            username,
            network_node_id: id,
            // Stays here.
            reserved: [0xEE; 4],
            ..NodeInfo::default()
        }
    }

    // The expected bytes are laid out by hand from the structs of `uds_connection.h` and `uds_data.h`.
    #[test]
    fn connection_frames() {
        assert_eq!(authentication(1), [0, 0, 1, 0, 0, 0]);
        assert_eq!(authentication_sequence(&authentication(2)), Some(2));
        let response = association_response(1, 0x00AB_12CD);
        assert_eq!(response, *b"\x31\x04\0\0\x01\xC0\0\x0800AB12CD");
        assert_eq!(association_id(&response), Some(1));
        assert_eq!(association_id(&[0x31, 4, 1, 0, 1, 0xC0]), None);
    }

    #[test]
    fn data_frames() {
        let packet = SecureData { is_management: false, channel: 7, to: 0xFFFF, from: 2, data: b"hello" };
        let frame = packet.frame();
        let header = [0xAA, 0xAA, 3, 0, 0, 0, 0x87, 0x6D, 0, 19, 0, 0, 0, 15, 0, 7, 0, 0, 0xFF, 0xFF, 0, 2];
        assert_eq!(frame, [&header[..], b"hello"].concat());
        assert_eq!(ether_type(&frame), Some(SECURE_DATA));
        assert_eq!(SecureData::parse(&frame), Some(packet));
        // Something behind the data is left alone, something missing is an error.
        assert_eq!(SecureData::parse(&[&frame[..], &[1]].concat()), Some(packet));
        assert_eq!(SecureData::parse(&frame[..frame.len() - 1]), None);
        let with_size = |size: u16| {
            let mut frame = [frame.clone(), vec![0; 0x600]].concat();
            frame[8..10].copy_from_slice(&size.to_be_bytes());
            SecureData::parse(&frame).map(|packet| packet.data.len())
        };
        assert_eq!([13, 14, 14 + 0x5C6, 15 + 0x5C6].map(with_size), [None, Some(0), Some(0x5C6), None]);
    }

    #[test]
    fn eapol_frames() {
        let start = EapolStart { association_id: 0x123, kind: 2, node: node(9) };
        let frame = start.frame();
        assert_eq!(frame.len(), 8 + 0x30);
        assert_eq!(frame[..16], [0xAA, 0xAA, 3, 0, 0, 0, 0x88, 0x8E, 2, 1, 1, 0x23, 2, 0, 0, 0]);
        assert_eq!(frame[16..28], [1, 2, 3, 4, 5, 6, 7, 8, 0, 0x41, 0x30, 0x42]);
        assert_eq!(frame[28..], [0; 28]);
        assert!(EapolStart::is_start(&frame));
        let read = EapolStart::parse(&frame).unwrap();
        assert_eq!(read.node, NodeInfo { reserved: [0; 4], ..node(0) });
        assert_eq!((read.association_id, read.kind), (0x123, 2));

        let mut nodes = [NodeInfo::default(); MAX_NODES];
        nodes[1] = NodeInfo { reserved: [0; 4], ..node(2) };
        let logoff = EapolLogoff { assigned_id: 2, total_nodes: 3, max_nodes: 4, nodes };
        let frame = logoff.frame();
        assert_eq!(frame.len(), 8 + 0x298);
        assert_eq!(frame[8..14], [2, 2, 0, 0, 0, 2]);
        assert_eq!(frame[14..26], [0; 12]);
        assert_eq!(frame[26..32], [3, 4, 0, 0, 0, 0]);
        // The second node, and its id.
        assert_eq!(frame[72..80], [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame[104..106], [0, 2]);
        assert!(!EapolStart::is_start(&frame));
        assert_eq!(EapolLogoff::parse(&frame), Some(logoff));
        let mut too_many = frame;
        too_many[27] = 17;
        assert_eq!(EapolLogoff::parse(&too_many), None);
    }

    #[test]
    fn node_maps() {
        let nodes = [([1, 2, 3, 4, 5, 6], 1), ([9; 6], 0x102)];
        let data = node_map(&nodes);
        assert_eq!(data, [2, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 1, 0, 9, 9, 9, 9, 9, 9, 2, 1]);
        assert_eq!(parse_node_map(&data).unwrap(), nodes);
        assert_eq!(parse_node_map(&data[..23]), None);
        assert_eq!(parse_node_map(&u64::MAX.to_le_bytes()), None);
    }

    #[test]
    fn frames_that_are_cut_off() {
        let logoff = EapolLogoff { assigned_id: 1, total_nodes: 1, max_nodes: 2, nodes: Default::default() };
        let start = EapolStart { association_id: 1, kind: 1, node: node(0) };
        let data = SecureData { is_management: false, channel: 1, to: 1, from: 2, data: &[] };
        for frame in [logoff.frame(), start.frame(), data.frame()] {
            for len in 0..frame.len() {
                let part = &frame[..len];
                assert_eq!(EapolLogoff::parse(part), None);
                assert!(SecureData::parse(part).is_none_or(|_| len >= 22));
                assert!(EapolStart::parse(part).is_none_or(|_| len >= 0x38));
                let _ = (ether_type(part), EapolStart::is_start(part), authentication_sequence(part));
                let _ = (association_id(part), parse_node_map(part));
            }
        }
    }
}
