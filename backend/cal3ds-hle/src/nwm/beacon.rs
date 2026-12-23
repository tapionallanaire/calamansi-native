// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nwm (uds_beacon, and NetworkInfo of nwm_uds.h).
// Copyright Citra / Azahar Emulator Project contributors.
//! Beacons: what a host says of its network ten times a second.

use super::frames::{EXTRA_CAPABILITIES, TAG_SSID, be16, name_from_wire, name_to_wire};
use super::{MAX_NODES, NetworkInfo, NodeInfo};
use aes::cipher::{KeyIvInit, StreamCipher};
use bytemuck::{Pod, Zeroable};
use cal3ds_net::room::MacAddress;
use md5::Md5;
use sha1::{Digest, Sha1};
use std::array::from_fn;

pub const OUI: [u8; 3] = [0x00, 0x1F, 0x32];
pub const MAX_APPLICATION_DATA: usize = 0xC8;

const TAG_VENDOR: u8 = 221;
// Kinds of Nintendo's own tags.
const DUMMY: u8 = 20;
pub const NETWORK_INFO: u8 = 21;
const ENCRYPTED: [u8; 2] = [24, 25];

/// Timestamp, interval and capabilities.
const FIXED: usize = 12;
/// 15 minutes in microseconds. TODO of the C++: how long the network is really there.
const UPTIME: u64 = 900_000_000;
/// In units of 1.024 ms.
const INTERVAL: u16 = 100;
/// The interval in microseconds.
pub const INTERVAL_US: i64 = INTERVAL as i64 * 1024;

/// Bytes of the network that its tag has, from the OUI on.
const TAGGED: usize = 0x1F;
const HASH: usize = 20;
/// Of the encrypted data in front of the nodes: a hash and a mask that stays 0.
const DATA_HEADER: usize = 16 + 2;
const NODE: usize = 30;
/// So much of it goes into the first tag.
const CUTOFF: usize = 0xFA;

/// The console has a key here. It is stubbed with zeroes, which is enough among emulators.
const KEY: [u8; 16] = [0; 16];

/// `NetworkInfo` of the C++, as programs hand it over. The numbers are big endian.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct NetworkBlock {
    pub host_mac: MacAddress,
    pub channel: u8,
    unknown: u8,
    initialized: u8,
    pad: [u8; 3],
    pub oui: [u8; 3],
    pub oui_type: u8,
    communication_id: [u8; 4],
    id: u8,
    pad2: u8,
    attributes: [u8; 2],
    network_id: [u8; 4],
    pub total_nodes: u8,
    pub max_nodes: u8,
    pad3: [u8; 0x21],
    pub application_data_size: u8,
    pub application_data: [u8; MAX_APPLICATION_DATA],
}
const _: () = assert!(size_of::<NetworkBlock>() == 0x108);

impl NetworkBlock {
    /// Without the rest, that is 0, as the old commands send it.
    pub fn from_start(start: &[u8; 0x3C]) -> Self {
        let mut block = Self::zeroed();
        bytemuck::bytes_of_mut(&mut block)[..0x3C].copy_from_slice(start);
        block
    }
    /// For a host. `None` if there is too much application data.
    pub fn of(network: &NetworkInfo) -> Option<Self> {
        let mut block = Self {
            host_mac: network.host_mac,
            channel: network.channel,
            initialized: 1,
            oui: OUI,
            oui_type: NETWORK_INFO,
            communication_id: network.communication_id.to_be_bytes(),
            id: network.id,
            attributes: network.attributes.to_be_bytes(),
            network_id: network.network_id.to_be_bytes(),
            total_nodes: network.total_nodes,
            max_nodes: network.max_nodes,
            ..Self::zeroed()
        };
        block.set_application_data(&network.application_data).then_some(block)
    }
    /// `false` if it is too much. What was there behind the new data stays.
    pub fn set_application_data(&mut self, data: &[u8]) -> bool {
        let Some(out) = self.application_data.get_mut(..data.len()) else { return false };
        out.copy_from_slice(data);
        self.application_data_size = data.len() as u8;
        true
    }
    pub fn application_data(&self) -> &[u8] {
        &self.application_data[..MAX_APPLICATION_DATA.min(self.application_data_size.into())]
    }
    pub fn network_id(&self) -> u32 {
        u32::from_be_bytes(self.network_id)
    }
    /// The numbers as the console has them in memory.
    pub(super) fn ids(&self) -> ([u8; 4], u8, [u8; 4]) {
        let swap = |[a, b, c, d]: [u8; 4]| [d, c, b, a];
        (swap(self.communication_id), self.id, swap(self.network_id))
    }

    /// Both ways.
    fn crypt(&self, data: &mut [u8]) {
        let (communication_id, id, network_id) = self.ids();
        let mut counter = [0; 16];
        counter[..6].copy_from_slice(&self.host_mac);
        counter[6..10].copy_from_slice(&communication_id);
        counter[10] = id;
        counter[12..].copy_from_slice(&network_id);
        ctr::Ctr128BE::<aes::Aes128>::new(&KEY.into(), &counter.into()).apply_keystream(data);
    }
}

fn vendor_tag(kind: u8, content: &[u8]) -> Vec<u8> {
    let len = u8::try_from(OUI.len() + 1 + content.len()).expect("16 nodes and 0xC8 bytes fit");
    [&[TAG_VENDOR, len], &OUI[..], &[kind], content].concat()
}

/// The network, a SHA-1 over it as it is with zeroes for the hash, and the data of the program.
fn network_tag(network: &NetworkBlock) -> Vec<u8> {
    let data = network.application_data();
    let start = &bytemuck::bytes_of(network)[0xC..][..TAGGED];
    let content = |hash: [u8; HASH]| [start, &hash, &[data.len() as u8], data].concat();
    let content = content(Sha1::digest(content([0; HASH])).into());
    [&[TAG_VENDOR, content.len() as u8], &content[..]].concat()
}

fn encrypted_nodes(network: &NetworkBlock, nodes: &[NodeInfo]) -> Vec<u8> {
    let mut data = vec![0; DATA_HEADER];
    for node in nodes {
        data.extend(node.friend_code_seed.to_be_bytes());
        data.extend(name_to_wire(node.username));
        data.extend(node.network_node_id.to_be_bytes());
    }
    let hash = Md5::digest(&data[16..]);
    data[..16].copy_from_slice(&hash);
    network.crypt(&mut data);
    data
}

/// `nodes` are as many as the network can have, at most [`MAX_NODES`].
pub fn beacon(network: &NetworkBlock, nodes: &[NodeInfo]) -> Vec<u8> {
    debug_assert!(nodes.len() == usize::from(network.max_nodes) && nodes.len() <= MAX_NODES);
    let mut frame = UPTIME.to_le_bytes().to_vec();
    frame.extend(INTERVAL.to_le_bytes());
    frame.extend(EXTRA_CAPABILITIES.to_le_bytes());
    frame.extend([TAG_SSID, 8]);
    frame.extend([0; 8]);
    // TODO of the C++: tags for rates, channel, traffic, country and ERP.
    // The console sends this too, and nobody knows what for.
    frame.extend(vendor_tag(DUMMY, &[0x0A, 0, 0]));
    frame.extend(network_tag(network));
    let data = encrypted_nodes(network, nodes);
    for (kind, part) in ENCRYPTED.into_iter().zip(data.chunks(CUTOFF)) {
        frame.extend(vendor_tag(kind, part));
    }
    frame
}

/// The nodes of a beacon, `max_nodes` of them, from the tags with the encrypted data. Each starts with the OUI. A small
/// network has no second one.
pub fn decrypt_nodes(network: &NetworkBlock, first: &[u8], second: &[u8]) -> Option<Vec<NodeInfo>> {
    let first = first.strip_prefix(&OUI)?.strip_prefix(&ENCRYPTED[..1])?;
    let mut data = [first, second.get(4..).unwrap_or_default()].concat();
    network.crypt(&mut data);
    // TODO of the C++: verify the hash, and return 0xE1211005 if it is wrong.
    let (nodes, _) = data.get(DATA_HEADER..)?.as_chunks::<NODE>();
    let nodes = nodes.get(..network.max_nodes.into()).filter(|nodes| nodes.len() <= MAX_NODES)?;
    let node = |raw: &[u8; NODE]| NodeInfo {
        friend_code_seed: u64::from_be_bytes(from_fn(|i| raw[i])),
        username: name_from_wire(&from_fn(|i| raw[8 + i])),
        network_node_id: u16::from_be_bytes([raw[28], raw[29]]),
        ..NodeInfo::default()
    };
    Some(nodes.iter().map(node).collect())
}

/// What a beacon says. `None` if it is not one of a network like this.
pub fn parse(frame: &[u8], from: MacAddress, channel: u8) -> Option<NetworkInfo> {
    let mut rest = frame.get(FIXED..)?;
    let mut block = None;
    let mut encrypted: [&[u8]; 2] = [&[]; 2];
    while let [tag, len, tail @ ..] = rest {
        let content;
        (content, rest) = tail.split_at_checked((*len).into())?;
        if *tag != TAG_VENDOR || !content.starts_with(&OUI) {
            continue;
        }
        match content.get(3) {
            Some(&NETWORK_INFO) => {
                let mut network = NetworkBlock { host_mac: from, channel, ..NetworkBlock::zeroed() };
                bytemuck::bytes_of_mut(&mut network)[0xC..][..TAGGED].copy_from_slice(content.get(..TAGGED)?);
                let (size, data) = content.get(TAGGED + HASH..)?.split_first()?;
                network.set_application_data(data.get(..(*size).into())?).then_some(())?;
                block = Some(network);
            }
            Some(kind) if ENCRYPTED.contains(kind) => encrypted[usize::from(kind - ENCRYPTED[0])] = content,
            _ => {}
        }
    }
    let block = block?;
    let mut nodes = decrypt_nodes(&block, encrypted[0], encrypted[1]).unwrap_or_default();
    nodes.retain(|node| node.network_node_id != 0);
    Some(NetworkInfo {
        host_mac: from,
        channel,
        communication_id: u32::from_be_bytes(block.communication_id),
        id: block.id,
        attributes: be16(&block.attributes, 0)?,
        network_id: block.network_id(),
        total_nodes: block.total_nodes,
        max_nodes: block.max_nodes,
        application_data: block.application_data().to_vec(),
        nodes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockEncrypt, KeyInit};

    const HOST: MacAddress = [0x40, 0xF4, 7, 1, 2, 3];

    fn network(max_nodes: u8, application_data: &[u8]) -> NetworkInfo {
        NetworkInfo {
            host_mac: HOST,
            channel: 6,
            communication_id: 0x0010_2C10,
            id: 0x5A,
            attributes: 0x8102,
            network_id: 0xA1B2_C3D4,
            total_nodes: 1,
            max_nodes,
            application_data: application_data.to_vec(),
            nodes: Vec::new(),
        }
    }
    fn nodes(count: u16) -> Vec<NodeInfo> {
        let node = |i: u16| NodeInfo {
            friend_code_seed: 0x1111_2222_3333_0000 + u64::from(i),
            username: [0x41 + i; 10],
            network_node_id: i + 1,
            ..NodeInfo::default()
        };
        (0..count).map(node).collect()
    }

    #[test]
    fn a_beacon_byte_by_byte() {
        let block = NetworkBlock::of(&network(2, b"data")).unwrap();
        let frame = beacon(&block, &nodes(2));
        let start = [0, 0xE9, 0xA4, 0x35, 0, 0, 0, 0, 100, 0, 0x31, 4, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(frame[..22], start);
        assert_eq!(frame[22..31], [221, 7, 0, 0x1F, 0x32, 20, 10, 0, 0]);
        // The network: ids, attributes, and how many nodes.
        assert_eq!(frame[31..37], [221, 52 + 4, 0, 0x1F, 0x32, 21]);
        let ids = [0, 0x10, 0x2C, 0x10, 0x5A, 0, 0x81, 2, 0xA1, 0xB2, 0xC3, 0xD4, 1, 2];
        assert_eq!(frame[37..51], ids);
        assert_eq!(frame[51..64], [0; 13]);
        let mut hashed = frame[33..89].to_vec();
        hashed[TAGGED..][..HASH].fill(0);
        assert_eq!(frame[64..84], Sha1::digest(hashed)[..]);
        assert_eq!(frame[84..89], *b"\x04data");
        // The nodes. The key stream is worked out block by block here.
        let encrypted = &frame[89..];
        assert_eq!(encrypted[..6], [221, 4 + 18 + 60, 0, 0x1F, 0x32, 24]);
        assert_eq!(encrypted.len(), 6 + 18 + 60);
        let counter =
            u128::from_be_bytes([0x40, 0xF4, 7, 1, 2, 3, 0x10, 0x2C, 0x10, 0, 0x5A, 0, 0xD4, 0xC3, 0xB2, 0xA1]);
        let mut plain = encrypted[6..].to_vec();
        for (index, chunk) in plain.chunks_mut(16).enumerate() {
            let mut stream = (counter + index as u128).to_be_bytes().into();
            aes::Aes128::new(&[0; 16].into()).encrypt_block(&mut stream);
            chunk.iter_mut().zip(stream).for_each(|(byte, key)| *byte ^= key);
        }
        assert_eq!(plain[..16], Md5::digest(&plain[16..])[..]);
        assert_eq!(plain[16..26], [0, 0, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0, 0]);
        assert_eq!(plain[26..46], [0, 0x41].repeat(10));
        assert_eq!(plain[46..56], [0, 1, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0, 1]);
    }

    #[test]
    fn a_beacon_is_read_again() {
        // The second tag comes with the eighth node.
        for max_nodes in 1..=16 {
            let mut want = network(max_nodes, &[7; MAX_APPLICATION_DATA]);
            let frame = beacon(&NetworkBlock::of(&want).unwrap(), &nodes(max_nodes.into()));
            let has_second = frame.windows(4).any(|tag| tag == [0, 0x1F, 0x32, 25]);
            assert_eq!(has_second, max_nodes > 7);
            want.nodes = nodes(max_nodes.into());
            let got = parse(&frame, HOST, 6).unwrap();
            assert_eq!(format!("{got:?}"), format!("{want:?}"));
        }
        assert!(NetworkBlock::of(&network(2, &[0; MAX_APPLICATION_DATA + 1])).is_none());
    }

    #[test]
    fn damaged_beacons() {
        let block = NetworkBlock::of(&network(16, b"data")).unwrap();
        let frame = beacon(&block, &nodes(16));
        for at in 0..frame.len() {
            parse(&frame[..at], HOST, 6);
            for value in [0, 1, 0x7F, 0xFF] {
                let mut frame = frame.clone();
                frame[at] = value;
                parse(&frame, HOST, 6);
            }
        }
        assert!(decrypt_nodes(&block, &[], &[]).is_none());
        assert!(decrypt_nodes(&block, &[0, 0x1F, 0x32, 24, 0], &[1]).is_none());
        assert!(decrypt_nodes(&block, &[0, 0x1F, 0x32, 25], &[0; 1000]).is_none());
        let many = NetworkBlock { max_nodes: 17, ..block };
        assert!(decrypt_nodes(&many, &[0, 0x1F, 0x32, 24], &[0; 1000]).is_none());
    }
}
