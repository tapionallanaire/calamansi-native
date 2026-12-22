// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/dlp (dlp_base, dlp_crypto). Copyright Citra / Azahar Emulator Project
// contributors.
//! The packets of Download Play, byte for byte those of the console, so that Azahar and real modules understand them.
//!
//! Numbers are big endian, but for the constant in the header and those of the last step. Whoever reads a packet gets
//! `None` if it is too short; the C++ reads zeroes for what is missing.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit};
use cal3ds_fs::aes_keys::Keys;
use cal3ds_net::room::MacAddress;

/// First byte of a packet. The host asks and the client answers with the same kind.
pub mod kind {
    pub const BROADCAST: u8 = 1;
    pub const AUTH: u8 = 2;
    pub const START_DISTRIBUTION: u8 = 3;
    pub const DISTRIBUTE: u8 = 4;
    pub const FINISH_DISTRIBUTION: u8 = 5;
    pub const START_GAME: u8 = 6;
}

/// Bytes of the child in one packet.
pub const FRAGMENT: usize = 1440;
/// Fragments that go out before the client is asked whether it has them.
pub const BLOCK: u32 = 182;
/// Of the title, by which clients know it.
pub const BROADCASTS: usize = 5;

const HEADER: usize = 0x10;
const CHECKSUM: std::ops::Range<usize> = 8..12;
/// `bool` of the console, with its padding.
const TRUE: [u8; 4] = [1, 0, 0, 0];

/// What packets are signed with. It comes from the address of the host.
pub type ChecksumKey = [u8; 4];

/// The start of an AES-CTR key stream. Without keys it is another one than on the console, which only a console notices:
/// checksums are made but not looked at.
pub fn checksum_key(keys: &Keys, host: MacAddress) -> ChecksumKey {
    let iv = keys.dlp_checksum_iv().unwrap_or_default();
    let mut block: [u8; 16] = std::array::from_fn(|i| host[i % host.len()] ^ iv[i]);
    Aes128::new(&keys.dlp_nfc(false).unwrap_or_default().into()).encrypt_block((&mut block).into());
    [block[0], block[1], block[2], block[3]]
}

/// Over the whole packet with zeroes in place of the checksum.
pub fn checksum(key: ChecksumKey, packet: &[u8]) -> [u8; 4] {
    let (words, rest) = packet.as_chunks::<4>();
    let mut last = [0; 4];
    last[..rest.len()].copy_from_slice(rest);
    let sum = words.iter().chain([&last]).fold(0u32, |sum, word| sum.wrapping_add(u32::from_be_bytes(*word)));
    let rounds = (key[3] & 7) + 2;
    let shift = (key[2] & 15) + 4;
    // Not a rotation: both halves are shifted by the same number.
    let mix = |hash: u32, _| (hash >> shift | hash << shift) ^ u32::from_be_bytes(key);
    (0..rounds).fold(sum, mix).to_be_bytes()
}

fn packet(key: ChecksumKey, kind: u8, index: u8, id: [u8; 3], body: &[&[u8]]) -> Vec<u8> {
    let size = HEADER + body.iter().map(|part| part.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    // The second byte is mostly 2, but seems to depend on what is in some buffer.
    out.extend([kind, 2, 0, 0]);
    out.extend((size as u16).to_be_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend([0; 4]);
    out.push(index);
    out.extend(id);
    body.iter().for_each(|part| out.extend_from_slice(part));
    let sum = checksum(key, &out);
    out[CHECKSUM].copy_from_slice(&sum);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    pub kind: u8,
    /// From 0. The host uses 1 for most of what it asks.
    pub index: u8,
    /// An answer has that of the question: a number that goes up, and two bytes that the client chose.
    pub id: [u8; 3],
    data: &'a [u8],
}
impl<'a> Packet<'a> {
    /// With a `key` the checksum has to be right. Nobody asks for that by default, as in the C++.
    pub fn parse(data: &'a [u8], key: Option<ChecksumKey>) -> Option<Self> {
        let header = data.first_chunk::<HEADER>().or_else(|| {
            log::error!(target: "Service.DLP", "Packet size is too small");
            None
        })?;
        if usize::from(u16::from_be_bytes([header[4], header[5]])) != data.len() {
            log::error!(target: "Service.DLP", "Packet size in header does not match size received");
            return None;
        }
        if let Some(key) = key {
            let mut copy = data.to_vec();
            copy[CHECKSUM].fill(0);
            let want = checksum(key, &copy);
            if data[CHECKSUM] != want {
                log::error!(target: "Service.DLP", "Could not verify packet checksum {want:02x?} != {:02x?}", &data[CHECKSUM]);
                return None;
            }
        }
        Some(Self { kind: header[0], index: header[12], id: [header[13], header[14], header[15]], data })
    }
    /// All of `N` bytes at `at`, counted from the start of the packet.
    fn field<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        self.data.get(at..)?.first_chunk().copied()
    }
}

/// What the host tells of its title, in the order of the [`Broadcast`] packets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broadcast {
    pub title_id: u64,
    pub transfer_size: u32,
    pub required_size: u32,
    pub max_nodes: u8,
    pub short_title: [u16; 64],
    pub long_title: [u16; 128],
    /// 48x48 pixels in RGB565 and tiles, as an SMDH has them.
    pub icon: [u16; ICON],
}
/// Pixels of the icon.
pub const ICON: usize = 48 * 48;
/// Those in the first packet, and in each of the next three. The fifth packet is empty.
const ICON_FIRST: usize = 0x9C;
const ICON_NEXT: usize = 0x2CC;
const _: () = assert!(ICON_FIRST + 3 * ICON_NEXT == ICON);

fn wide_to_wire(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|unit| unit.to_be_bytes()).collect()
}
fn wide_from_wire(units: &[u8]) -> impl Iterator<Item = u16> {
    units.as_chunks().0.iter().map(|unit| u16::from_be_bytes(*unit))
}

impl Broadcast {
    pub fn packets(&self, key: ChecksumKey) -> [Vec<u8>; BROADCASTS] {
        let send = |index, body: &[&[u8]]| packet(key, kind::BROADCAST, index, [5, 0, 0], body);
        let (first, rest) = self.icon.split_at(ICON_FIRST);
        let first = send(
            0,
            &[
                &self.title_id.to_be_bytes(),
                // Not known. Maybe the first two depend on the region.
                &[0, 0x10, 1, 1],
                &(FRAGMENT as u32 * BLOCK).to_be_bytes(),
                &[self.max_nodes],
                &[0; 7 + 8 + 8],
                &self.transfer_size.to_be_bytes(),
                &self.required_size.to_be_bytes(),
                &wide_to_wire(&self.short_title),
                &wide_to_wire(&self.long_title),
                &wide_to_wire(first),
                &[0; 8],
            ],
        );
        let icon = |i: usize| send(i as u8 + 1, &[&wide_to_wire(&rest[i * ICON_NEXT..][..ICON_NEXT])]);
        [first, icon(0), icon(1), icon(2), send(4, &[&[0; 0x5A8]])]
    }
    pub fn parse(packets: &[Vec<u8>; BROADCASTS]) -> Option<Self> {
        let first = Packet { kind: 0, index: 0, id: [0; 3], data: &packets[0] };
        let mut icon = [0; ICON];
        let rest = packets[1..4].iter().map(|packet| packet.get(HEADER..)?.get(..2 * ICON_NEXT));
        let parts =
            [first.data.get(0x1C0..)?.get(..2 * ICON_FIRST)].into_iter().chain(rest).collect::<Option<Vec<_>>>()?;
        icon.iter_mut().zip(parts.into_iter().flat_map(wide_from_wire)).for_each(|(out, pixel)| *out = pixel);
        Some(Self {
            title_id: u64::from_be_bytes(first.field(0x10)?),
            max_nodes: first.field::<1>(0x20)?[0],
            transfer_size: u32::from_be_bytes(first.field(0x38)?),
            required_size: u32::from_be_bytes(first.field(0x3C)?),
            short_title: bytemuck::cast::<[u8; 128], [u16; 64]>(first.field(0x40)?).map(u16::from_be),
            long_title: bytemuck::cast::<[u8; 256], [u16; 128]>(first.field(0xC0)?).map(u16::from_be),
            icon,
        })
    }
}

/// The host lets a client in.
pub fn auth(key: ChecksumKey) -> Vec<u8> {
    packet(key, kind::AUTH, 1, [0; 3], &[&[0; 4]])
}
/// `own` goes into [`Packet::id`] of all that the host asks after this.
pub fn auth_answer(key: ChecksumKey, id: [u8; 3], own: [u8; 2]) -> Vec<u8> {
    packet(key, kind::AUTH, 0, id, &[&TRUE, &[0; 2], &own])
}
pub fn auth_answered(packet: &Packet) -> Option<[u8; 2]> {
    packet.field(0x16)
}

pub fn start_distribution(key: ChecksumKey, id: [u8; 3]) -> Vec<u8> {
    packet(key, kind::START_DISTRIBUTION, 1, id, &[&TRUE])
}
/// Says whether the client needs the child, or has it already.
pub fn start_distribution_answer(key: ChecksumKey, id: [u8; 3], needs_content: bool) -> Vec<u8> {
    let body: &[&[u8]] = if needs_content {
        // The numbers seem to be constants.
        &[&TRUE, &[0, 0x20, 0, 0], &TRUE, &[0; 4 + 0x18]]
    } else {
        &[&TRUE, &[0; 4]]
    };
    packet(key, kind::START_DISTRIBUTION, 0, id, body)
}
pub fn start_distribution_answered(packet: &Packet) -> Option<bool> {
    let [is_set, _, _, _, high, low, _, _] = packet.field::<8>(0x10)?;
    let needs_content = [high, low] == [0, 0x20];
    if !needs_content && is_set & 1 == 0 {
        log::warn!(target: "Service.DLP", "Corrupted packet info");
    }
    Some(needs_content)
}

/// A part of the child. `index` counts in the block. The console sends it to all at once, so the id is no client's.
pub fn fragment(key: ChecksumKey, block: u32, index: u16, data: &[u8]) -> Vec<u8> {
    // The client only looks whether the first byte is 1.
    let head = [1, 0x8A, 0x4A, 0xE3];
    let (index, size) = (index.to_be_bytes(), (data.len() as u16).to_be_bytes());
    packet(key, kind::DISTRIBUTE, 1, [0; 3], &[&head, &block.to_be_bytes(), &index, &size, data])
}
/// Index in the block, and data.
pub fn read_fragment<'a>(packet: &Packet<'a>) -> Option<(u16, &'a [u8])> {
    let (index, size) = (u16::from_be_bytes(packet.field(0x18)?), u16::from_be_bytes(packet.field(0x1A)?));
    let data = packet.data[0x1C..].get(..size.into()).or_else(|| {
        log::error!(target: "Service.DLP", "Embedded fragment size is too large. Ignoring fragment.");
        None
    })?;
    Some((index, data))
}

/// The host asks whether the client has all of the block.
pub fn finish_distribution(key: ChecksumKey, id: [u8; 3], sequence: u32) -> Vec<u8> {
    packet(key, kind::FINISH_DISTRIBUTION, 1, id, &[&TRUE, &sequence.to_be_bytes()])
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub has_block: bool,
    pub needs_content: bool,
    /// The block that the client waits for.
    pub block: u32,
}
pub fn finish_distribution_answer(key: ChecksumKey, id: [u8; 3], progress: Progress) -> Vec<u8> {
    let flags = [progress.has_block.into(), progress.needs_content.into()];
    packet(key, kind::FINISH_DISTRIBUTION, 0, id, &[&TRUE, &flags, &progress.block.to_be_bytes(), &[0; 2]])
}
pub fn finish_distribution_answered(packet: &Packet) -> Option<Progress> {
    let [has_block, needs_content] = packet.field::<2>(0x14)?.map(|flag| flag != 0);
    packet.field::<2>(0x1A)?;
    Some(Progress { has_block, needs_content, block: u32::from_be_bytes(packet.field(0x16)?) })
}

/// 9 could be the state of the server, and in the answer that of the client.
const READY: [u8; 8] = [1, 0, 0, 0, 9, 0, 0, 0];
/// The host repeats this until the program starts the game, and the client answers with the same.
pub fn begin_game(key: ChecksumKey, id: [u8; 3]) -> Vec<u8> {
    packet(key, kind::START_GAME, 0, id, &[&READY])
}
pub fn begin_game_answered(packet: &Packet) -> Option<bool> {
    Some(u32::from_le_bytes(packet.field(0x14)?) == 9)
}
/// The last packet, which nobody answers. With the passphrase the children find each other.
pub fn begin_game_final(key: ChecksumKey, id: [u8; 3], passphrase: [u8; 9]) -> Vec<u8> {
    packet(key, kind::START_GAME, 1, id, &[&TRUE, &passphrase, &[9, 0, 0]])
}
pub fn read_passphrase(packet: &Packet) -> Option<[u8; 9]> {
    packet.field::<3>(0x1D)?;
    packet.field(0x14)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ChecksumKey = 0x2F1E_8D3C_u32.to_le_bytes();
    const ID: [u8; 3] = [7, 0xA1, 0xB2];

    fn hex(data: &[u8]) -> String {
        data.iter().map(|byte| format!("{byte:02x}")).collect()
    }
    fn open(data: &[u8]) -> Packet<'_> {
        Packet::parse(data, Some(KEY)).unwrap()
    }
    fn broadcast() -> Broadcast {
        Broadcast {
            title_id: 0x0004_0001_0012_3400,
            transfer_size: 0x1122_3344,
            required_size: 0x5566_7788,
            max_nodes: 4,
            short_title: std::array::from_fn(|i| 0x100 + i as u16),
            long_title: std::array::from_fn(|i| 0x200 + i as u16),
            icon: std::array::from_fn(|i| 0x1000 + i as u16),
        }
    }

    /// Written by the structures and `GeneratePKChecksum` of the C++, compiled by themselves.
    #[test]
    fn packets_of_the_cpp() {
        assert_eq!(hex(&auth(KEY)), "0202000000140200348d1eea0100000000000000");
        assert_eq!(hex(&auth_answer(KEY, ID, [1, 2])), "0202000000180200ae5d1ee70007a1b20100000000000102");
        assert_eq!(hex(&start_distribution(KEY, ID)), "0302000000140200b2451f680107a1b201000000");
        assert_eq!(hex(&start_distribution_answer(KEY, ID, false)), "0302000000180200b2451f270007a1b20100000000000000");
        assert_eq!(
            hex(&start_distribution_answer(KEY, ID, true)),
            "0302000000380200b2451f770007a1b201000000002000000100000000000000000000000000000000000000000000000000000000000000"
        );
        assert_eq!(hex(&finish_distribution(KEY, ID, 0x1234)), "0502000000180200eb151fe70107a1b20100000000001234");
        let progress = Progress { has_block: true, needs_content: true, block: 0x0102_0304 };
        assert_eq!(
            hex(&finish_distribution_answer(KEY, ID, progress)),
            "05020000001c0200ae5d1ca50007a1b2010000000101010203040000"
        );
        assert_eq!(hex(&begin_game(KEY, ID)), "0602000000180200b2451a270007a1b20100000009000000");
        assert_eq!(
            hex(&begin_game_final(KEY, ID, *b"password!")),
            "06020000002002001aa91a6f0107a1b20100000070617373776f726421090000"
        );
        assert_eq!(
            hex(&fragment(KEY, 0x102, 0xB5, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77])),
            "0402000000230200dc4d055401000000018a4ae30000010200b5000711223344556677"
        );
    }

    #[test]
    fn broadcasts_of_the_cpp() {
        let packets = broadcast().packets(KEY);
        assert_eq!(packets.each_ref().map(Vec::len), [768, 1448, 1448, 1448, 1464]);
        let first = &packets[0];
        assert_eq!(
            hex(&first[..0x44]),
            "010200000300020009c5185a000500000004000100123400001001010003ffc0\
             0400000000000000000000000000000000000000000000001122334455667788\
             01000101"
        );
        assert_eq!(hex(&first[0xBE..0xC4]), "013f02000201");
        assert_eq!(hex(&first[0x1BE..0x1C4]), "027f10001001");
        assert_eq!(hex(&first[0x2F4..]), "109a109b0000000000000000");
        // The icon goes on where the packet before it stopped.
        assert_eq!(hex(&packets[1][0x0C..0x14]), "01050000109c109d");
        assert_eq!(hex(&packets[3][0x5A4..]), "18fe18ff");
        assert_eq!(hex(&packets[4][..0x14]), "0102000005b80200348d1c800405000000000000");
        assert_eq!(Broadcast::parse(&packets), Some(broadcast()));
        for short in 0..4 {
            let mut packets = packets.clone();
            packets[short].truncate(packets[short].len() - 9);
            assert_eq!(Broadcast::parse(&packets), None, "{short}");
        }
    }

    /// Also from the C++: 29 bytes, so that the last word is not whole.
    #[test]
    fn rounds_and_shift_come_from_the_key() {
        for (key, want) in [
            (0u32, 0x3b3f_2f2d_u32),
            (0xFFFF_FFFF, 0xcecf_fa9b),
            (0x0700_0000, 0xf7f7_f7f0),
            (0x000F_0000, 0x4b28_022d),
            (0x89AB_CDEF, 0x8e9e_88fc),
            (0x1234_5678, 0xf53b_f97b),
        ] {
            let data: Vec<u8> = (0..29u32).map(|i| (i * 37).wrapping_add(key) as u8).collect();
            assert_eq!(checksum(key.to_le_bytes(), &data), want.to_be_bytes(), "{key:#x}");
        }
    }

    /// The example of FIPS 197: key 00..0f and block 001122... The slot makes its key as (Y + 1) rotated by 87 here.
    #[test]
    fn the_key_is_the_first_word_of_the_key_stream() {
        let host = [0x40, 0xF4, 7, 1, 2, 3];
        // The address is xored over the constant again and again.
        let iv: String = (0..16).map(|i| format!("{:02X}", (i as u8 * 0x11) ^ host[i % 6])).collect();
        let key_y = 0x0001_0203_0405_0607_0809_0A0B_0C0D_0E0F_u128.rotate_right(87) - 1;
        let keys = Keys::parse(&format!(
            ":AES\ngeneratorConstant={:032X}\nslot0x39KeyX={:032X}\ndlpKeyY={key_y:032X}\ndlpChecksumModIv={iv}\n",
            1, 0
        ));
        assert_eq!(checksum_key(&keys, host), [0x69, 0xC4, 0xE0, 0xD8]);
        // Without keys: a block of zeroes with a key of zeroes.
        assert_eq!(checksum_key(&Keys::parse(""), [0; 6]), [0x66, 0xE9, 0x4B, 0xD4]);
    }

    #[test]
    fn answers_are_read_again() {
        assert_eq!(auth_answered(&open(&auth_answer(KEY, ID, [8, 9]))), Some([8, 9]));
        assert_eq!(open(&auth_answer(KEY, ID, [8, 9])).id, ID);
        for needs in [false, true] {
            assert_eq!(start_distribution_answered(&open(&start_distribution_answer(KEY, ID, needs))), Some(needs));
        }
        let progress = Progress { has_block: false, needs_content: true, block: 77 };
        assert_eq!(finish_distribution_answered(&open(&finish_distribution_answer(KEY, ID, progress))), Some(progress));
        assert_eq!(begin_game_answered(&open(&begin_game(KEY, ID))), Some(true));
        assert_eq!(read_passphrase(&open(&begin_game_final(KEY, ID, *b"123456789"))), Some(*b"123456789"));
        let data = [3; FRAGMENT];
        assert_eq!(read_fragment(&open(&fragment(KEY, 1, 181, &data))), Some((181, &data[..])));
    }

    #[test]
    fn damaged_packets() {
        let good = fragment(KEY, 0, 3, &[1, 2, 3]);
        assert!(Packet::parse(&good[..15], None).is_none());
        assert!(Packet::parse(&good[..good.len() - 1], None).is_none(), "size");
        let mut bad = good.clone();
        bad[0x1C] ^= 1;
        assert!(Packet::parse(&bad, Some(KEY)).is_none(), "checksum");
        assert!(Packet::parse(&bad, None).is_some());
        // More data than the packet has.
        bad[0x1B] = 4;
        assert_eq!(read_fragment(&Packet::parse(&bad, None).unwrap()), None);
        // Nothing behind the header.
        let empty = packet(KEY, kind::AUTH, 0, ID, &[]);
        let empty = open(&empty);
        assert_eq!(auth_answered(&empty), None);
        assert_eq!(start_distribution_answered(&empty), None);
        assert_eq!(finish_distribution_answered(&empty), None);
        assert_eq!(begin_game_answered(&empty), None);
        assert_eq!(read_passphrase(&empty), None);
        assert_eq!(read_fragment(&empty), None);
    }
}
