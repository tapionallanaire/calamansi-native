// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nwm/uds_data.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! How the console encrypts data frames: CCMP of IEEE 802.11-2007, section 8.3.3.3.
//!
//! Nothing calls this, as in the C++: emulators send their frames in the clear, and would not understand others.
#![allow(dead_code)]

use super::beacon::NetworkBlock;
use aes::Aes128;
use aes::cipher::{KeyIvInit, StreamCipher};
use cal3ds_net::room::MacAddress;
use ccm::aead::generic_array::typenum::{U8, U13};
use ccm::aead::{Aead, KeyInit, Payload};
use md5::{Digest, Md5};

type Ccm = ccm::Ccm<Aes128, U8, U13>;

/// Where a frame goes, and what else is part of its encryption.
#[derive(Clone, Copy)]
pub struct Route {
    pub from: MacAddress,
    pub to: MacAddress,
    /// Of the host.
    pub bssid: MacAddress,
    pub sequence_number: u16,
    /// Bit 0 says that the frame goes to the host, bit 1 that it comes from there. The console never sets both.
    pub frame_control: u16,
}

/// The key of a network. `slot_key` is that of the slot 0x2D (`aes_keys::slot::UDS_DATA`).
pub fn key(passphrase: &[u8], network: &NetworkBlock, slot_key: &[u8; 16]) -> [u8; 16] {
    let (communication_id, id, network_id) = network.ids();
    let counter = [&communication_id[..], &network_id, &network.host_mac, &[id, 0]].concat();
    let mut key = Md5::digest(passphrase);
    ctr::Ctr128BE::<Aes128>::new(slot_key.into(), &Md5::digest(counter)).apply_keystream(&mut key);
    key.into()
}

impl Route {
    /// What is authenticated but not encrypted: the header of the frame, without what changes when it is sent again.
    /// `None` if the frame goes neither to the host nor away from it, or both.
    fn additional_data(&self) -> Option<Vec<u8>> {
        const MASK: u16 = 0x8FC7;
        let addresses = match self.frame_control & 3 {
            1 => [self.bssid, self.from, self.to],
            2 => [self.to, self.bssid, self.from],
            _ => return None,
        };
        let control = (self.frame_control & MASK).to_be_bytes();
        // The sequence control at the end counts as 0.
        Some([&control[..], addresses.as_flattened(), &[0; 2]].concat())
    }
    fn nonce(&self) -> [u8; 13] {
        let mut nonce = [0; 13];
        nonce[1..7].copy_from_slice(&self.from);
        nonce[11..].copy_from_slice(&self.sequence_number.to_be_bytes());
        nonce
    }
    /// The last 8 bytes authenticate the frame.
    pub fn encrypt(&self, key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
        let payload = Payload { msg: data, aad: &self.additional_data()? };
        Ccm::new(key.into()).encrypt(&self.nonce().into(), payload).ok()
    }
    pub fn decrypt(&self, key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
        let payload = Payload { msg: data, aad: &self.additional_data()? };
        let plain = Ccm::new(key.into()).decrypt(&self.nonce().into(), payload);
        plain.inspect_err(|_| log::error!(target: "Service.NWM", "failed to decrypt")).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::super::NetworkInfo;
    use super::*;
    use aes::cipher::BlockEncrypt;

    const KEY: [u8; 16] = *b"0123456789ABCDEF";

    fn route(frame_control: u16) -> Route {
        Route { from: [1; 6], to: [2; 6], bssid: [3; 6], sequence_number: 0x1234, frame_control }
    }

    /// CCM by RFC 3610, with a check of 8 bytes and a length of 2.
    fn by_hand(nonce: &[u8; 13], additional: &[u8], data: &[u8]) -> Vec<u8> {
        let encrypt = |block: [u8; 16]| -> [u8; 16] {
            let mut block = block.into();
            Aes128::new(&KEY.into()).encrypt_block(&mut block);
            block.into()
        };
        let block = |flags: u8, count: u16| -> [u8; 16] {
            [&[flags], &nonce[..], &count.to_be_bytes()].concat().try_into().unwrap()
        };
        let mut input = block(0x40 | 3 << 3 | 1, data.len() as u16).to_vec();
        input.extend((additional.len() as u16).to_be_bytes());
        input.extend(additional);
        input.resize(input.len().next_multiple_of(16), 0);
        input.extend(data);
        input.resize(input.len().next_multiple_of(16), 0);
        let mac =
            input.chunks(16).fold([0; 16], |mac: [u8; 16], part| encrypt(std::array::from_fn(|i| mac[i] ^ part[i])));
        let mut out = Vec::new();
        for (index, part) in data.chunks(16).enumerate() {
            let stream = encrypt(block(1, index as u16 + 1));
            out.extend(part.iter().zip(stream).map(|(byte, key)| byte ^ key));
        }
        out.extend(mac.iter().zip(encrypt(block(1, 0))).take(8).map(|(byte, key)| byte ^ key));
        out
    }

    #[test]
    fn frames_are_encrypted_as_the_standard_says() {
        let nonce = [0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0x12, 0x34];
        let addresses = |order: [u8; 3]| order.map(|address| [address; 6]).concat();
        // Bits of a frame that is sent again, and others that do not count, are left out.
        for (control, order) in [(0x4141 | 0x3800, [3, 1, 2]), (0x4142, [2, 3, 1])] {
            let masked: u16 = control & 0x8FC7;
            let additional = [&masked.to_be_bytes()[..], &addresses(order), &[0, 0]].concat();
            for len in [0, 1, 16, 33] {
                let data: Vec<u8> = (0..len).collect();
                let encrypted = route(control).encrypt(&KEY, &data).unwrap();
                assert_eq!(encrypted, by_hand(&nonce, &additional, &data));
                assert_eq!(route(control).decrypt(&KEY, &encrypted), Some(data));
            }
        }
    }

    #[test]
    fn what_does_not_decrypt() {
        let mut data = route(1).encrypt(&KEY, b"data").unwrap();
        assert_eq!(Route { sequence_number: 1, ..route(1) }.decrypt(&KEY, &data), None);
        assert_eq!(route(2).decrypt(&KEY, &data), None);
        data[0] ^= 1;
        assert_eq!(route(1).decrypt(&KEY, &data), None);
        assert_eq!(route(1).decrypt(&KEY, &[0; 7]), None);
        assert_eq!(route(0).encrypt(&KEY, b"data"), None);
        assert_eq!(route(3).encrypt(&KEY, b"data"), None);
    }

    #[test]
    fn the_key_of_a_network() {
        let network = NetworkInfo {
            host_mac: [1, 2, 3, 4, 5, 6],
            communication_id: 0x1122_3344,
            network_id: 0x5566_7788,
            id: 9,
            ..NetworkInfo::default()
        };
        let counter = [0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0x66, 0x55, 1, 2, 3, 4, 5, 6, 9, 0];
        let mut stream = Md5::digest(counter);
        Aes128::new(&KEY.into()).encrypt_block(&mut stream);
        let want: Vec<u8> = Md5::digest(b"passphrase").iter().zip(stream).map(|(hash, key)| hash ^ key).collect();
        assert_eq!(key(b"passphrase", &NetworkBlock::of(&network).unwrap(), &KEY)[..], want);
    }
}
