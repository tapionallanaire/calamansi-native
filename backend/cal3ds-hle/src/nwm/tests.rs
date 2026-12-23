// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-c-nwm`: programs that meet in a room of this device, and one member of it that is no console and reads and
//! writes frames by hand.

use super::frames::{EapolLogoff, EapolStart};
use super::network_status as status;
use super::*;
use crate::services::testing::Rig;
use cal3ds_api::VAddr;
use cal3ds_common::files::UserDirs;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, header, mapped_buffer, static_buffer};
use cal3ds_kernel::objects::{Event, Thread, ThreadStatus};
use cal3ds_kernel::process::{RegionId, perm};
use cal3ds_net::room::{Room, RoomInfo, RoomOptions};
use cal3ds_net::room_member::JoinOptions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

type Words = [u32; COMMAND_WORDS];
const SUCCESS: u32 = 0;
/// Where static buffers of a command are in the program's memory, where one of a reply goes, and the mapped one.
const IN: [u32; 3] = [0, 0x400, 0x800];
const OUT: u32 = 0x1000;
const MAPPED: u32 = 0x2000;
const MAPPED_SIZE: u32 = 0x2000;
const PATIENCE: Duration = Duration::from_secs(20);

/// The user folder of one console.
struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("cal3ds-nwm-{}-{number}", std::process::id())))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn room() -> Arc<Room> {
    let info = RoomInfo { name: "Room".into(), member_slots: 8, ..RoomInfo::default() };
    Room::create(RoomOptions { info, bind_address: "127.0.0.1".into(), ..RoomOptions::default() }).unwrap()
}
fn member(room: &Room, name: &str) -> Arc<RoomMember> {
    let member = RoomMember::new();
    member.join(JoinOptions {
        nickname: name.into(),
        console_id_hash: format!("hash of {name}"),
        port: room.info().port,
        ..JoinOptions::default()
    });
    let start = Instant::now();
    while !member.is_connected() {
        assert!(start.elapsed() < PATIENCE, "the room does not answer");
        std::thread::sleep(Duration::from_millis(1));
    }
    member
}

/// The member that is no console.
struct Stranger {
    member: Arc<RoomMember>,
    events: Receiver<MemberEvent>,
}
impl Stranger {
    fn new(room: &Room) -> Self {
        let member = member(room, "Stranger");
        let events = member.subscribe();
        Self { member, events }
    }
    fn mac(&self) -> MacAddress {
        self.member.mac()
    }
    fn send(&self, kind: WifiPacketType, to: MacAddress, data: Vec<u8>) {
        self.member.send_wifi(&WifiPacket { kind, data, from: self.mac(), to, channel: 11 });
    }
    /// The next frame that is no beacon, while the consoles run.
    fn next(&self, consoles: &mut [&mut Console]) -> WifiPacket {
        let start = Instant::now();
        loop {
            match self.events.try_recv() {
                Ok(MemberEvent::Wifi(packet)) if packet.kind != WifiPacketType::Beacon => return packet,
                Ok(_) => {}
                Err(_) => step(consoles),
            }
            assert!(start.elapsed() < PATIENCE, "no frame comes");
        }
    }
}

struct Console {
    rig: Rig,
    uds: KRef,
    status_event: ObjId,
    _folder: Folder,
}
/// A millisecond on each, and at least as long for the network.
fn step(consoles: &mut [&mut Console]) {
    consoles.iter_mut().for_each(|console| {
        console.rig.reply_after(1_000_000);
    });
    std::thread::sleep(Duration::from_millis(1));
}
fn settle(consoles: &mut [&mut Console], done: impl Fn(&mut [&mut Console]) -> bool) {
    let start = Instant::now();
    while !done(consoles) {
        assert!(start.elapsed() < PATIENCE, "the consoles do not agree");
        step(consoles);
    }
}

/// Until the console has all that the host sent before now: a beacon comes after it.
fn catch_up(host: &mut Console, console: &mut Console) {
    step(&mut [&mut *host]);
    console.nwm(|nwm, m| {
        nwm.receive(m);
        nwm.beacons.clear();
    });
    settle(&mut [host, console], |consoles| consoles[1].nwm(|nwm, _| !nwm.beacons.is_empty()));
}

const OWN_MAC: MacAddress = [0x40, 0xF4, 7, 0xA, 0xB, 0xC];

impl Console {
    fn new(member: Option<Arc<RoomMember>>) -> Self {
        let folder = Folder::new();
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(folder.0.clone());
        if let Some(member) = member {
            rig.m.ext.insert(member);
        }
        install::<Cfg>(&mut rig.m);
        rig.m.with(|cfg: &mut Cfg, _| cfg.config().set_mac(OWN_MAC));
        install::<Nwm>(&mut rig.m);
        let uds = rig.connect("nwm::UDS").unwrap();
        let status_event = rig.m.with(|nwm: &mut Nwm, _| nwm.status_event.id()).unwrap();
        Self { rig, uds, status_event, _folder: folder }
    }
    /// In the room, and through `Initialize`.
    fn ready(room: &Room, name: &str) -> Self {
        let mut console = Self::new(Some(member(room, name)));
        assert_eq!(console.initialize(name)[1], SUCCESS);
        console
    }
    fn at(&self, offset: u32) -> VAddr {
        self.rig.memory().offset(offset)
    }
    fn write(&self, offset: u32, data: &[u8]) {
        self.rig.space().write_block(self.at(offset), data);
    }
    fn read(&self, offset: u32, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        self.rig.space().read_block(self.at(offset), &mut data);
        data
    }
    fn start(&mut self, id: u16, normal: &[u32], translate: &[u32]) {
        self.rig.receive_static(0, MAPPED - OUT, self.at(OUT));
        let mut words = vec![header(id, normal.len() as u32, translate.len() as u32)];
        words.extend(normal.iter().chain(translate));
        self.rig.send(&self.uds, &words);
    }
    fn sleeps(&self) -> bool {
        self.rig.m.kernel.get::<Thread>(self.rig.thread).unwrap().status == ThreadStatus::WaitHle
    }
    fn reply(&mut self) -> Words {
        assert!(!self.sleeps());
        self.rig.reply_after(40_000)
    }
    fn raw(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> Words {
        self.start(id, normal, translate);
        self.reply()
    }
    /// With static buffers.
    fn give(&self, buffers: &[&[u8]]) -> Vec<u32> {
        let mut words = Vec::new();
        for (id, data) in buffers.iter().enumerate() {
            self.write(IN[id], data);
            words.extend([static_buffer(data.len() as u32, id as u8), self.at(IN[id]).0]);
        }
        words
    }
    fn call(&mut self, id: u16, normal: &[u32], buffers: &[&[u8]]) -> Words {
        let buffers = self.give(buffers);
        self.raw(id, normal, &buffers)
    }
    fn result(&mut self, id: u16, normal: &[u32], buffers: &[&[u8]]) -> u32 {
        self.call(id, normal, buffers)[1]
    }
    fn memory_block(&mut self, size: u32) -> u32 {
        let rw = perm::READ | perm::WRITE;
        let kernel = &mut self.rig.m.kernel;
        let block = kernel.create_shared_memory(None, size, rw, rw, VAddr(0), RegionId::Base, "receive").unwrap();
        self.rig.give(&block)
    }
    fn initialize(&mut self, name: &str) -> Words {
        let memory = self.memory_block(0x1000);
        let mut normal = vec![0x1000];
        normal.extend(bytemuck::cast::<NodeInfo, [u32; 10]>(node(name)));
        normal.push(0x400);
        self.raw(0x1B, &normal, &[0, memory])
    }
    fn nwm<R>(&mut self, f: impl FnOnce(&mut Nwm, &mut Machine) -> R) -> R {
        self.rig.m.with(f).unwrap()
    }
    fn host(&mut self, max_nodes: u8) {
        assert_eq!(self.result(0x1D, &[8], &[&block(max_nodes), b"password"]), SUCCESS);
    }
    fn mac(&mut self) -> MacAddress {
        self.nwm(|nwm, m| nwm.uds_mac_address(m))
    }
    fn state(&mut self) -> u32 {
        self.nwm(|nwm, _| nwm.status.status)
    }
    /// Sends `ConnectToNetwork` and leaves the thread asleep.
    fn join(&mut self, host: MacAddress, kind: u8) {
        let mut network = block(4);
        network[..6].copy_from_slice(&host);
        let buffers = self.give(&[&network, b"password"]);
        self.start(0x1E, &[kind.into(), 8], &buffers);
        assert!(self.sleeps());
        assert_eq!(self.state(), status::CONNECTING);
    }
    /// `GetConnectionStatus`.
    fn status(&mut self) -> ConnectionStatus {
        let reply = self.raw(0xB, &[], &[]);
        assert_eq!(reply[..2], [header(0xB, 13, 0), SUCCESS]);
        bytemuck::pod_read_unaligned(bytemuck::cast_slice(&reply[2..14]))
    }
    fn bind(&mut self, id: u32, channel: u8, from: u16) -> Words {
        self.raw(0x12, &[id, 0x5F4, channel.into(), from.into()], &[])
    }
    fn send(&mut self, to: u16, channel: u8, flags: u8, data: &[u8]) -> u32 {
        let normal = [0, to.into(), channel.into(), data.len().div_ceil(4) as u32, data.len() as u32, flags.into()];
        self.result(0x17, &normal, &[data])
    }
    /// Result, sender and data.
    fn pull(&mut self, id: u32) -> (u32, u16, Vec<u8>) {
        let reply = self.raw(0x14, &[id, 0x172, 0x5C8], &[]);
        if reply[1] != SUCCESS {
            return (reply[1], 0, Vec::new());
        }
        assert_eq!(reply[0], header(0x14, 3, 2));
        assert_eq!(reply[4], static_buffer(0x5C8, 0));
        (SUCCESS, reply[3] as u16, self.read(OUT, reply[2] as usize))
    }
    fn waiting(&mut self) -> usize {
        self.nwm(|nwm, _| nwm.binds.values().map(|bind| bind.packets.len()).sum())
    }
    fn take_signal(&mut self, event: ObjId) -> bool {
        std::mem::take(&mut self.rig.m.kernel.get_mut::<Event>(event).unwrap().signalled)
    }
    /// `RecvBeaconBroadcastData`: the entries, each with its header.
    fn scan(&mut self, host: MacAddress, size: u32) -> Vec<Vec<u8>> {
        let event = self.rig.m.kernel.create_event(Reset::OneShot, "scan");
        let event = self.rig.give(&event);
        let mut normal = vec![0; 16];
        normal[0] = size;
        normal[3..5]
            .copy_from_slice(&bytemuck::cast::<[u8; 8], [u32; 2]>([&host[..], &[0; 2]].concat().try_into().unwrap()));
        (normal[14], normal[15]) = (0xABCD, 7);
        self.write(MAPPED, &vec![0xEE; size as usize]);
        self.start(0xF, &normal, &[0, event, mapped_buffer(size, 2), self.at(MAPPED).0]);
        self.rig.reply_after(290_000_000);
        assert!(self.sleeps(), "a scan takes its time");
        self.rig.reply_after(20_000_000);
        let reply = self.reply();
        assert_eq!(reply[..2], [header(0xF, 1, 2), SUCCESS]);
        let out = self.read(MAPPED, size as usize);
        let word = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        assert_eq!(word(0), size);
        let mut at = 12;
        let entries = (0..word(8)).map(|_| {
            let len = word(at) as usize;
            at += len;
            out[at - len..at].to_vec()
        });
        let entries = entries.collect();
        assert_eq!(word(4) as usize, at);
        entries
    }
}

fn node(name: &str) -> NodeInfo {
    let mut username = [0; 10];
    username.iter_mut().zip(name.encode_utf16()).for_each(|(out, letter)| *out = letter);
    NodeInfo { friend_code_seed: 0x1234_5678_0000 + name.len() as u64, username, ..NodeInfo::default() }
}
/// `NetworkInfo` as a game fills it in: ids 0xABCD, 7 and 0x11223344, and 3 bytes of its own.
fn block(max_nodes: u8) -> [u8; 0x108] {
    let mut block = [0; 0x108];
    block[0x10..0x14].copy_from_slice(&0xABCD_u32.to_be_bytes());
    block[0x14] = 7;
    block[0x18..0x1C].copy_from_slice(&0x1122_3344_u32.to_be_bytes());
    block[0x1D] = max_nodes;
    block[0x3F..0x43].copy_from_slice(b"\x03app");
    block
}
fn data(to: u16, from: u16, channel: u8, data: &[u8]) -> Vec<u8> {
    SecureData { is_management: false, channel, to, from, data }.frame()
}

#[test]
fn consoles_meet_and_talk() {
    let room = room();
    let [mut host, mut anna, mut bob, mut watcher] =
        ["Host", "Anna", "Robert", "Watcher"].map(|name| Console::ready(&room, name));
    let host_mac = host.mac();
    host.host(4);
    assert!(host.take_signal(host.status_event));
    let hosted = host.status();
    let mut nodes = [0; 16];
    nodes[0] = 1;
    let want = ConnectionStatus {
        status: status::HOST,
        change_reason: 1,
        network_node_id: 1,
        changed_nodes: 1,
        nodes,
        total_nodes: 1,
        max_nodes: 4,
        node_bitmask: 1,
    };
    assert_eq!(hosted, want);
    assert_eq!(host.status().changed_nodes, 0);

    // The scan finds one beacon, however many have come.
    settle(&mut [&mut host, &mut anna], |consoles| consoles[1].nwm(|nwm, _| !nwm.beacons.is_empty()));
    let entries = anna.scan([0xFF; 6], MAPPED_SIZE);
    let [entry] = &entries[..] else { panic!("{} beacons", entries.len()) };
    assert_eq!(entry[4..8], [0, 11, 0, 0]);
    assert_eq!(entry[8..14], host_mac);
    assert_eq!(entry[20..28], [&(entry.len() as u32).to_le_bytes()[..], &[0x1C, 0, 0, 0]].concat());
    let networks = {
        anna.nwm(|nwm, _| {
            nwm.beacons.push_back(WifiPacket {
                kind: WifiPacketType::Beacon,
                data: entry[0x1C..].to_vec(),
                from: host_mac,
                to: BROADCAST_MAC,
                channel: 11,
            })
        });
        anna.nwm(|nwm, _| nwm.uds_beacons(0xABCD))
    };
    assert_eq!(networks[0].nodes, [NodeInfo { network_node_id: 1, ..node("Host") }]);
    assert_eq!((networks[0].network_id, &networks[0].application_data[..]), (0x1122_3344, &b"app"[..]));
    // The game takes the tags out and has the nodes decrypted.
    let tag = &entry[0x1C + 22 + 9 + 2 + 0x34 + 3..];
    let mut seen = block(4);
    seen[..6].copy_from_slice(&host_mac);
    let reply = anna.call(0x1F, &[], &[&seen, &tag[2..], &[]]);
    assert_eq!(reply[..3], [header(0x1F, 1, 2), SUCCESS, static_buffer(40 * 16, 0)]);
    let out = anna.read(OUT, 40 * 16);
    assert_eq!(out[..40], *bytemuck::bytes_of(&NodeInfo { network_node_id: 1, ..node("Host") }));
    assert!(out[40..].iter().all(|byte| *byte == 0));

    // They join.
    for (console, index) in [(&mut anna, 2), (&mut bob, 3)] {
        // Or it takes the answer to the one before for its own, as in the C++.
        catch_up(&mut host, console);
        console.join(host_mac, CLIENT);
        settle(&mut [&mut host, console], |consoles| !consoles[1].sleeps());
        assert_eq!(console.reply()[..2], [header(0x1E, 1, 0), SUCCESS]);
        let status = console.status();
        assert_eq!((status.status, status.network_node_id), (status::CLIENT, index));
        assert_eq!((status.total_nodes, status.max_nodes), (index as u8, 4));
        assert_eq!(status.node_bitmask, (1 << index) - 1);
    }
    catch_up(&mut host, &mut watcher);
    watcher.join(host_mac, SPECTATOR);
    settle(&mut [&mut host, &mut watcher], |consoles| !consoles[1].sleeps());
    assert_eq!(watcher.reply()[1], SUCCESS);
    let watching = watcher.status();
    assert_eq!((watching.status, watching.network_node_id), (status::SPECTATOR, 0));
    assert_eq!(watching.nodes[..4], [1, 2, 3, 0]);
    // The host tells those who were there before of the new one.
    settle(&mut [&mut anna], |consoles| consoles[0].nwm(|nwm, _| nwm.status.total_nodes == 3));
    assert_eq!(host.status().changed_nodes, 0b110);
    let reply = anna.raw(0xD, &[3], &[]);
    assert_eq!(reply[..2], [header(0xD, 11, 0), SUCCESS]);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&reply[2..12]),
        bytemuck::bytes_of(&NodeInfo { network_node_id: 3, ..node("Robert") })
    );

    // They talk: to everybody, to one, and past the host.
    for console in [&mut host, &mut anna, &mut bob, &mut watcher] {
        let reply = console.bind(5, 1, BROADCAST_NODE);
        assert_eq!(reply[..2], [header(0x12, 1, 2), SUCCESS]);
    }
    assert_eq!(host.send(BROADCAST_NODE, 1, 0, b"to everyone"), SUCCESS);
    for console in [&mut anna, &mut bob, &mut watcher] {
        settle(&mut [&mut *console], |consoles| consoles[0].waiting() == 1);
        assert_eq!(console.pull(5), (SUCCESS, 1, b"to everyone".to_vec()));
        assert_eq!(console.pull(5), (SUCCESS, 0, Vec::new()));
    }
    assert_eq!(anna.send(1, 1, 0, b"to the host"), SUCCESS);
    settle(&mut [&mut host], |consoles| consoles[0].waiting() == 1);
    assert_eq!(host.pull(5), (SUCCESS, 2, b"to the host".to_vec()));
    assert_eq!(anna.send(3, 1, 0, b"to Bob"), SUCCESS);
    settle(&mut [&mut bob], |consoles| consoles[0].waiting() == 1);
    assert_eq!(bob.pull(5), (SUCCESS, 2, b"to Bob".to_vec()));
    assert_eq!((host.waiting(), watcher.waiting()), (0, 0));
    assert_eq!(watcher.send(1, 1, 0, b"no"), NOT_CONNECTED.0);

    // Anna leaves. Her place is free, and only the host knows.
    assert_eq!(anna.result(0xA, &[], &[]), SUCCESS);
    let left = anna.status();
    assert_eq!((left.status, left.network_node_id, left.total_nodes), (status::NOT_CONNECTED, 2, 0));
    assert_eq!(anna.pull(5).0, NOT_CONNECTED.0);
    settle(&mut [&mut host], |consoles| consoles[0].nwm(|nwm, _| nwm.status.total_nodes == 2));
    let hosted = host.status();
    assert_eq!((hosted.node_bitmask, hosted.changed_nodes, hosted.nodes[1]), (0b101, 0b10, 0));
    // The watcher leaves too, which changes no number.
    assert_eq!(watcher.result(0xA, &[], &[]), SUCCESS);
    settle(&mut [&mut host], |consoles| consoles[0].nwm(|nwm, _| nwm.peers.len() == 1));
    assert_eq!(host.status().total_nodes, 2);

    // And back.
    catch_up(&mut host, &mut anna);
    anna.join(host_mac, CLIENT);
    settle(&mut [&mut host, &mut anna], |consoles| !consoles[1].sleeps());
    assert_eq!(anna.status().network_node_id, 2);

    let event = host.nwm(|nwm, _| nwm.binds[&1].event.clone());
    host.take_signal(event.id());
    assert_eq!(host.result(8, &[], &[]), SUCCESS);
    assert!(host.take_signal(event.id()), "who waits for a packet has to hear of the end");
    assert_eq!((host.state(), host.waiting()), (status::NOT_CONNECTED, 0));
    assert_eq!(host.result(8, &[], &[]), WRONG_STATUS.0);
    assert_eq!(host.nwm(|nwm, m| m.timing.time_left(nwm.beacon_timer, 0)), None);
}

#[test]
fn a_host_frame_by_frame() {
    use WifiPacketType::*;
    let room = room();
    let mut host = Console::ready(&room, "Host");
    let stranger = Stranger::new(&room);
    host.host(2);
    let host_mac = host.mac();
    let to_me = |packet: &WifiPacket| (packet.from, packet.to, packet.channel) == (host_mac, stranger.mac(), 11);

    // Somebody who has not said hello is not let in.
    let start = EapolStart { association_id: 1, kind: CLIENT, node: node("Stranger") };
    stranger.send(Data, host_mac, start.frame());
    stranger.send(Authentication, host_mac, vec![0, 0, 1, 0, 0, 0]);
    let answer = stranger.next(&mut [&mut host]);
    assert!(to_me(&answer));
    assert_eq!((answer.kind, &answer.data[..]), (Authentication, &[0, 0, 2, 0, 0, 0][..]));
    let answer = stranger.next(&mut [&mut host]);
    assert!(to_me(&answer));
    assert_eq!((answer.kind, &answer.data[..]), (AssociationResponse, &b"\x31\x04\0\0\x01\xC0\0\x0811223344"[..]));
    stranger.send(Data, host_mac, start.frame());
    let map = stranger.next(&mut [&mut host]);
    assert_eq!((map.kind, map.to), (NodeMap, BROADCAST_MAC));
    assert_eq!(map.data, frames::node_map(&[(stranger.mac(), 2)]));
    let answer = stranger.next(&mut [&mut host]);
    assert_eq!((answer.kind, answer.to), (Data, BROADCAST_MAC));
    let answer = EapolLogoff::parse(&answer.data).unwrap();
    assert_eq!((answer.assigned_id, answer.total_nodes, answer.max_nodes), (2, 2, 2));
    assert_eq!(answer.nodes[0], NodeInfo { network_node_id: 1, ..node("Host") });
    assert_eq!(answer.nodes[1], NodeInfo { network_node_id: 2, ..node("Stranger") });
    assert_eq!(answer.nodes[2], NodeInfo::default());

    // It passes on what is for others. What is wrong it drops, and what comes from itself.
    assert_eq!(host.bind(1, 1, 2)[1], SUCCESS);
    for frame in [data(1, 1, 1, b"echo"), data(1, 2, 1, b"cut off")[..25].to_vec(), data(1, 2, 9, b"other channel")] {
        stranger.send(Data, host_mac, frame);
    }
    stranger.send(Data, host_mac, data(1, 3, 1, b"not from node 2"));
    let management = SecureData { is_management: true, channel: 1, to: 1, from: 2, data: b"management" };
    stranger.send(Data, host_mac, management.frame());
    stranger.send(Data, host_mac, data(7, 2, 1, b"for 7"));
    let passed_on = stranger.next(&mut [&mut host]);
    assert_eq!((passed_on.from, passed_on.to), (host_mac, BROADCAST_MAC));
    assert_eq!(passed_on.data, data(7, 2, 1, b"for 7"));
    assert_eq!(host.waiting(), 0);
    stranger.send(Data, host_mac, data(1, 2, 1, b"for you"));
    settle(&mut [&mut host], |consoles| consoles[0].waiting() == 1);
    // A buffer that is too small keeps the packet.
    assert_eq!(host.raw(0x14, &[1, 0x172, 6], &[])[1], TOO_LARGE.0);
    assert_eq!(host.raw(0x14, &[1, 1, 0x5C8], &[])[1], TOO_LARGE.0);
    assert_eq!(host.pull(1), (SUCCESS, 2, b"for you".to_vec()));

    // What it sends, and how it throws somebody out.
    assert_eq!(host.send(2, 3, 0, b"hi"), SUCCESS);
    let packet = stranger.next(&mut [&mut host]);
    assert!(to_me(&packet));
    assert_eq!(packet.data, b"\xAA\xAA\x03\0\0\0\x87\x6D\0\x10\0\0\0\x0C\0\x03\0\0\0\x02\0\x01hi");
    assert_eq!(host.send(2, 3, 2, b"hi"), SUCCESS);
    assert_eq!(stranger.next(&mut [&mut host]).to, BROADCAST_MAC);
    assert_eq!(host.result(5, &[2], &[]), SUCCESS);
    let packet = stranger.next(&mut [&mut host]);
    assert!(to_me(&packet));
    assert_eq!((packet.kind, packet.data.len()), (Deauthentication, 0));
    assert_eq!(host.result(5, &[0xFFFF], &[]), SUCCESS);
    for _ in 0..3 {
        let packet = stranger.next(&mut [&mut host]);
        assert_eq!((packet.kind, packet.to), (Deauthentication, BROADCAST_MAC));
    }
    assert_eq!(host.result(5, &[9], &[]), SUCCESS);
    assert_eq!(host.result(5, &[1], &[]), NOT_ALLOWED.0);

    // Disconnecting as a host is an error, and yet the clients are gone.
    assert_eq!(host.result(0xA, &[], &[]), WRONG_STATUS.0);
    let status = host.status();
    assert_eq!((status.status, status.network_node_id, status.max_nodes), (status::HOST, 1, 0));
    // Nothing of all this was more than what we have read.
    host.nwm(|nwm, _| nwm.send(NodeMap, BROADCAST_MAC, vec![1]));
    assert_eq!(stranger.next(&mut [&mut host]).data, [1]);
}

#[test]
fn a_network_that_is_full() {
    let room = room();
    let [mut host, mut anna, mut bob] = ["Host", "Anna", "Robert"].map(|name| Console::ready(&room, name));
    let host_mac = host.mac();
    host.host(2);
    anna.join(host_mac, CLIENT);
    settle(&mut [&mut host, &mut anna], |consoles| !consoles[1].sleeps());
    catch_up(&mut host, &mut bob);
    // Nobody else comes in, not even to watch, for which no place is needed. The C++ has it so.
    bob.join(host_mac, SPECTATOR);
    for _ in 0..200 {
        step(&mut [&mut host, &mut bob]);
    }
    assert!(bob.sleeps());
    assert_eq!(host.nwm(|nwm, _| nwm.peers.len()), 1);
    bob.rig.reply_after(5_000_000_000);
    assert_eq!(bob.reply()[..2], [header(0x1E, 1, 0), TIMEOUT.0]);
}

#[test]
fn a_client_frame_by_frame() {
    use WifiPacketType::*;
    let room = room();
    let mut anna = Console::ready(&room, "Anna");
    let stranger = Stranger::new(&room);
    // The old command, which has the network in its words.
    let mut normal: Vec<u32> = bytemuck::pod_collect_to_vec(&block(16)[..0x3C]);
    normal[0] = u32::from_le_bytes(*stranger.mac().first_chunk().unwrap());
    normal[1] = normal[1] & !0xFFFF | u32::from(u16::from_le_bytes(*stranger.mac().last_chunk().unwrap()));
    normal.extend([CLIENT.into(), 8]);
    let buffers = anna.give(&[b"password"]);
    anna.start(9, &normal, &buffers);
    let anna_mac = anna.mac();

    let packet = stranger.next(&mut [&mut anna]);
    assert_eq!((packet.kind, packet.from, packet.to), (Authentication, anna_mac, stranger.mac()));
    assert_eq!(packet.data, [0, 0, 1, 0, 0, 0]);
    // The answer needs no answer, and a refusal is not taken for a welcome.
    stranger.send(Authentication, anna_mac, vec![0, 0, 2, 0, 0, 0]);
    stranger.send(AssociationResponse, anna_mac, vec![0x31, 4, 1, 0, 1, 0xC0]);
    stranger.send(AssociationResponse, anna_mac, frames::association_response(0x155, 0));
    let packet = stranger.next(&mut [&mut anna]);
    let start = EapolStart::parse(&packet.data).unwrap();
    assert_eq!(start, EapolStart { association_id: 0x155, kind: CLIENT, node: node("Anna") });

    let mut nodes = [NodeInfo::default(); 16];
    nodes[0] = NodeInfo { network_node_id: 1, ..node("Stranger") };
    nodes[1] = NodeInfo { network_node_id: 4, ..node("Anna") };
    // Neither has a place in this network.
    nodes[2] = NodeInfo { network_node_id: 5, ..node("Eve") };
    nodes[3] = NodeInfo { network_node_id: 0xFFFF, ..node("Mallory") };
    let mut logoff = EapolLogoff { assigned_id: 4, total_nodes: 2, max_nodes: 4, nodes };
    let mut damaged = logoff.frame();
    damaged.pop();
    stranger.send(Data, anna_mac, damaged);
    stranger.send(Data, anna_mac, logoff.frame());
    settle(&mut [&mut anna], |consoles| !consoles[0].sleeps());
    assert_eq!(anna.reply()[..2], [header(9, 1, 0), SUCCESS]);
    let status = anna.status();
    assert_eq!((status.status, status.network_node_id, status.change_reason), (status::CLIENT, 4, 1));
    assert_eq!((status.node_bitmask, status.changed_nodes), (0b1001, 0b1001));
    assert_eq!(status.nodes[..5], [1, 0, 0, 4, 0]);

    // Somebody comes, and somebody goes.
    logoff.nodes[0] = NodeInfo { network_node_id: 2, ..node("Robert") };
    stranger.send(Data, BROADCAST_MAC, logoff.frame());
    settle(&mut [&mut anna], |consoles| consoles[0].nwm(|nwm, _| nwm.status.node_bitmask == 0b1010));
    let status = anna.status();
    assert_eq!((status.changed_nodes, status.nodes[0], status.nodes[1]), (0b0011, 0, 2));
    assert_eq!(anna.raw(0xD, &[1], &[])[1], NOT_FOUND.0);

    // Node 2 can be reached once its address is known.
    assert_eq!(anna.send(2, 1, 0, b"hi"), NOT_FOUND.0);
    stranger.send(NodeMap, BROADCAST_MAC, frames::node_map(&[(stranger.mac(), 2)]));
    stranger.send(NodeMap, BROADCAST_MAC, vec![0xFF; 16]);
    settle(&mut [&mut anna], |consoles| consoles[0].nwm(|nwm, _| nwm.peers.len() == 1));
    assert_eq!(anna.send(2, 1, 0, b"hi"), SUCCESS);
    assert_eq!(stranger.next(&mut [&mut anna]).data, data(2, 4, 1, b"hi"));
    assert_eq!(anna.send(4, 1, 0, b"to myself"), NOT_FOUND.0);
    assert_eq!(anna.send(0, 1, 0, b"to nobody"), NOT_FOUND.0);
    assert_eq!(anna.send(1, 1, 0, &[0; 0x5C7]), TOO_LARGE.0);

    assert_eq!(anna.result(0xA, &[], &[]), SUCCESS);
    let packet = stranger.next(&mut [&mut anna]);
    assert_eq!((packet.kind, packet.to, packet.data.len()), (Deauthentication, stranger.mac(), 0));
}

#[test]
fn without_a_room() {
    let mut console = Console::new(None);
    assert_eq!(console.mac(), OWN_MAC);
    let page = console.rig.m.kernel.memory.shared_page;
    let in_page = console.rig.m.mem.phys(page.offset(0x60), 6).unwrap().read::<MacAddress>(0);
    assert_eq!(in_page, Some(OWN_MAC));
    assert_eq!(console.raw(0xD, &[1], &[])[1], NOT_INITIALIZED.0);
    // Two of the codes against the bits of the C++ class.
    assert_eq!((NOT_INITIALIZED.0, WRONG_STATUS.0), (0xC941_13F8, 0xC8A1_11EA));

    // The size has to be that of the memory.
    let memory = console.memory_block(0x2000);
    let mut normal = vec![0x1000];
    normal.extend([0; 11]);
    assert_eq!(console.raw(0x1B, &normal, &[0, memory])[1], WRONG_SIZE.0);
    normal.pop();
    normal[0] = 0x2000;
    let reply = console.raw(1, &normal, &[0, memory]);
    assert_eq!(reply[..2], [header(1, 1, 2), SUCCESS]);
    let same = console.rig.m.kernel.resolve(console.rig.process, reply[3]).unwrap();
    assert_eq!(same.id(), console.status_event);
    assert_eq!(console.status(), ConnectionStatus { status: 3, ..Default::default() });
    assert_eq!(console.raw(0x1A, &[], &[])[1..3], [SUCCESS, 0]);

    // A network that nobody hears of is one all the same.
    let mut network = block(4);
    network[6] = 6;
    let mut normal: Vec<u32> = bytemuck::pod_collect_to_vec(&network[..0x3C]);
    normal.push(8);
    assert_eq!(console.result(4, &normal, &[b"password"]), SUCCESS);
    assert_eq!(console.raw(0x1A, &[], &[])[1..3], [SUCCESS, 6]);
    assert!(console.scan([0xFF; 6], 0x100).is_empty());

    // Application data. The old command has none.
    assert_eq!(console.raw(0x11, &[0xC8], &[])[..4], [header(0x11, 2, 2), SUCCESS, 0, static_buffer(0, 0)]);
    assert_eq!(console.result(0x10, &[4], &[b"data"]), SUCCESS);
    assert_eq!(console.raw(0x11, &[0xC8], &[])[1..4], [SUCCESS, 4, static_buffer(4, 0)]);
    assert_eq!(console.read(OUT, 4), b"data");
    assert_eq!(console.raw(0x11, &[3], &[])[1..3], [SUCCESS, 0]);
    assert_eq!(console.result(0x10, &[0xC9], &[&[1; 0xC9]]), TOO_LARGE.0);
    assert_eq!(console.result(0x10, &[3], &[b"data"]), WRONG_SIZE.0);

    // Bind nodes.
    assert_eq!(console.bind(0, 1, 1)[1], NOT_ALLOWED.0);
    assert_eq!(console.bind(1, 0, 1)[1], NOT_ALLOWED.0);
    assert_eq!(console.raw(0x12, &[1, 0x5F3, 1, 1], &[])[1], TOO_LARGE.0);
    let reply = console.bind(1, 1, 1);
    let event = console.rig.m.kernel.resolve(console.rig.process, reply[3]).unwrap();
    assert_eq!(console.bind(2, 1, 1)[1], CHANNEL_IN_USE.0);
    for channel in 2..=16 {
        assert_eq!(console.bind(channel.into(), channel, 1)[1], SUCCESS);
    }
    assert_eq!(console.bind(17, 17, 1)[1], TOO_MANY_BINDS.0);
    assert_eq!(console.raw(0x13, &[0], &[])[1], NOT_ALLOWED.0);
    assert_eq!(console.raw(0x13, &[1], &[])[..6], [header(0x13, 5, 0), SUCCESS, 1, 0, 0, 0]);
    assert!(console.take_signal(event.id()));
    assert_eq!(console.pull(1).0, NOT_CONNECTED.0);
    assert_eq!(console.raw(0x13, &[1], &[])[1], SUCCESS);

    // Arguments for which the C++ ends the program.
    for max_nodes in [0, 1, 17] {
        assert_eq!(console.result(0x1D, &[8], &[&block(max_nodes), b"password"]), WRONG_NODE_COUNT.0);
    }
    assert_eq!(console.result(0x1D, &[8], &[&block(2)[1..], b"password"]), WRONG_SIZE.0);
    assert_eq!(console.result(0x1D, &[7], &[&block(2), b"password"]), WRONG_SIZE.0);
    let mut too_much = block(2);
    too_much[0x3F] = 0xC9;
    assert_eq!(console.result(0x1D, &[8], &[&too_much, b"password"]), TOO_LARGE.0);
    assert_eq!(console.result(0x1F, &[], &[&block(2), &[0; 9], &[]]), BAD_BEACON.0);
    assert_eq!(console.result(0x17, &[0, 2, 1, 1, 5, 0], &[b"data"]), WRONG_SIZE.0);

    // What does nothing.
    assert_eq!(console.raw(6, &[], &[])[..2], [header(6, 1, 0), SUCCESS]);
    assert_eq!(console.raw(7, &[2, 1], &[])[..2], [header(7, 1, 0), SUCCESS]);

    assert_eq!(console.raw(3, &[], &[])[..2], [header(3, 1, 0), SUCCESS]);
    assert_eq!(console.nwm(|nwm, m| m.timing.time_left(nwm.receive_timer, 0)), None);
    assert_eq!(console.nwm(|nwm, _| nwm.binds.len()), 0);
    assert_eq!(console.raw(0xD, &[1], &[])[1], NOT_INITIALIZED.0);
}

#[test]
fn the_address_of_the_console() {
    let mut console = Console::new(None);
    console.uds = console.rig.connect("nwm::SOC").unwrap();
    for size in [6, 8, 3] {
        console.write(OUT, &[0xEE; 9]);
        let reply = console.raw(8, &[size], &[]);
        assert_eq!(reply[..3], [header(8, 1, 2), SUCCESS, static_buffer(size, 0)]);
        let mut want = OWN_MAC.to_vec();
        want.resize(size as usize, 0);
        assert_eq!(console.read(OUT, size as usize), want);
        assert_eq!(console.read(OUT + size, 1), [0xEE]);
    }
    // No buffer is that long, so the kernel refuses the reply.
    let buffer = console.rig.m.kernel.get::<Thread>(console.rig.thread).unwrap().command_buffer();
    console.rig.space().write(buffer, [header(8, 1, 0), u32::MAX]);
    console.rig.reply_after(0);
    assert!(console.rig.m.send_sync_request(console.uds.id(), console.rig.thread).is_err());
}

#[test]
fn some_games_get_a_seed_of_their_own() {
    let mut console = Console::new(None);
    let process = console.rig.m.kernel.get::<Process>(console.rig.process).unwrap();
    let code = process.code_set.id();
    for (title, seed) in
        [(0x0004_0000_001D_1900, 0x1234_0C0B_0A07_F440), (0x0004_0000_0003_3500, 0x1234_0000_0000_0001)]
    {
        console.rig.m.kernel.get_mut::<CodeSet>(code).unwrap().program_id = title;
        let memory = console.memory_block(0x1000);
        let mut normal = vec![0; 11];
        (normal[0], normal[1], normal[2]) = (0x1000, 1, 0x1234_0000);
        assert_eq!(console.raw(1, &normal, &[0, memory])[1], SUCCESS);
        assert_eq!(console.nwm(|nwm, _| nwm.own_node.friend_code_seed), seed);
    }
}

fn beacon_of(from: MacAddress, len: usize) -> WifiPacket {
    WifiPacket { kind: WifiPacketType::Beacon, data: vec![from[5]; len], from, to: BROADCAST_MAC, channel: 3 }
}

#[test]
fn beacons_that_wait() {
    let mut console = Console::new(None);
    console.initialize("Anna");
    let mac = |number| [2, 0, 0, 0, 0, number];
    let hosts = |entries: Vec<Vec<u8>>| -> Vec<u8> { entries.iter().map(|entry| entry[13]).collect() };
    console.nwm(|nwm, m| (1..=17).for_each(|number| nwm.handle(m, beacon_of(mac(number), 100))));
    // The first two are gone. A new one of the same host takes the place of the old.
    console.nwm(|nwm, m| nwm.handle(m, beacon_of(mac(3), 10)));
    assert_eq!(hosts(console.scan(mac(5), 0x200)), [5]);
    assert!(console.scan(mac(5), 0x200).is_empty());
    let entries = console.scan([0xFF; 6], MAPPED_SIZE);
    assert_eq!(entries.last().unwrap()[0x1C..], [3; 10]);
    assert_eq!(hosts(entries), [4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 3]);
    assert!(console.scan([0xFF; 6], MAPPED_SIZE).is_empty());
    // Two of 128 bytes and the small one fit.
    console.nwm(|nwm, m| {
        (1..=3).for_each(|number| nwm.handle(m, beacon_of(mac(number), 100)));
        nwm.handle(m, beacon_of(mac(4), 10));
    });
    assert_eq!(hosts(console.scan([0xFF; 6], 12 + 256 + 38)), [1, 2, 4]);
}

#[test]
fn a_state_keeps_the_connection() {
    let room = room();
    let [mut host, mut anna] = ["Host", "Anna"].map(|name| Console::ready(&room, name));
    let host_mac = host.mac();
    host.host(4);
    anna.join(host_mac, CLIENT);
    settle(&mut [&mut host, &mut anna], |consoles| !consoles[1].sleeps());
    assert_eq!(host.bind(5, 1, BROADCAST_NODE)[1], SUCCESS);
    assert_eq!(anna.send(1, 1, 0, b"before"), SUCCESS);
    settle(&mut [&mut host], |consoles| consoles[0].waiting() == 1);
    host.nwm(|nwm, m| nwm.handle(m, beacon_of([9; 6], 4)));

    let objects: Vec<ObjId> = host.nwm(|nwm, _| {
        let mut objects = vec![&nwm.status_event, nwm.receive_memory.as_ref().unwrap()];
        objects.extend(nwm.binds.values().map(|bind| &bind.event));
        objects.iter().map(|object| object.id()).collect()
    });
    let mut table = vec![None; 1 + objects.iter().map(|id| id.index as usize).max().unwrap()];
    for id in objects {
        table[id.index as usize] = host.rig.m.kernel.strong(id);
    }
    for mode in [StateMode::RunAhead, StateMode::SaveState] {
        let save = |nwm: &Nwm| {
            let mut state = Vec::new();
            nwm.save(&mut StateWriter::new(&mut state, mode));
            state
        };
        let state = host.nwm(|nwm, _| save(nwm));
        host.nwm(|nwm, m| {
            // As a rollback finds it, or a load.
            nwm.uds_destroy(m).unwrap();
            nwm.uds_shutdown(m);
            assert!(nwm.packets.is_none());
            for len in 0..state.len() {
                let mut r = StateReader::new(&state[..len], mode);
                r.set_objects(table.clone());
                assert!(nwm.load(&mut r).is_err());
            }
            let mut r = StateReader::new(&state, mode);
            r.set_objects(table.clone());
            nwm.load(&mut r).unwrap();
            Module::loaded(nwm, m);
            assert_eq!(save(nwm), state);
            // The state of the timing would bring this one back.
            m.timing.schedule(1000, nwm.receive_timer, 0, None);
        });
        assert_eq!(anna.send(1, 1, 0, b"after"), SUCCESS);
        settle(&mut [&mut host], |consoles| consoles[0].waiting() == 2);
        assert_eq!(host.pull(5), (SUCCESS, 2, b"before".to_vec()));
        host.nwm(|nwm, _| {
            let packets = &mut nwm.binds.get_mut(&1).unwrap().packets;
            packets.clear();
            packets.push_back((2, b"before".to_vec()));
        });
        assert_eq!(host.status().total_nodes, 2);
    }
}

/// Who is in the node map of another network is a peer still when we host. Only ids that a client can have may get there.
#[test]
fn a_node_map_from_before_we_host() {
    let mut console = Console::new(None);
    console.initialize("Anna");
    let packet =
        |kind, from, data| WifiPacket { kind, data, from: [from; 6], to: BROADCAST_MAC, channel: DEFAULT_CHANNEL };
    let ids = [(3, 0), (4, 1), (5, 2), (6, 16), (7, 17), (8, 0xFFFF)];
    let map = frames::node_map(&ids.map(|(mac, id)| ([mac; 6], id)));
    console.nwm(|nwm, m| nwm.handle(m, packet(WifiPacketType::NodeMap, 9, map)));
    let known: Vec<_> = console.nwm(|nwm, _| nwm.peers.values().map(|peer| peer.node_id).collect());
    assert_eq!(known, [2, 16]);
    console.host(4);
    for (mac, _) in ids {
        console.nwm(|nwm, m| nwm.handle(m, packet(WifiPacketType::Deauthentication, mac, Vec::new())));
    }
    let status = console.status();
    assert_eq!((status.total_nodes, status.node_bitmask, status.nodes[0]), (1, 1, HOST_NODE));
}

/// Frames at random, and good ones with damage, in every state of the connection. Nothing may panic or change what holds.
#[test]
fn what_strangers_send() {
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % below
    };
    let mut console = Console::new(None);
    console.initialize("Anna");
    let mut nodes = [NodeInfo::default(); 16];
    (0..16).for_each(|i| nodes[i].network_node_id = i as u16 + 1);
    let good = [
        frames::authentication(1),
        frames::association_response(1, 2),
        EapolStart { association_id: 1, kind: CLIENT, node: node("Robert") }.frame(),
        EapolStart { association_id: 1, kind: SPECTATOR, node: node("Eve") }.frame(),
        EapolLogoff { assigned_id: 2, total_nodes: 2, max_nodes: 16, nodes }.frame(),
        data(1, 2, 1, b"data"),
        frames::node_map(&[([1; 6], 2), ([2; 6], 3), ([3; 6], 0)]),
        Vec::new(),
    ];
    use WifiPacketType::*;
    let kinds = [Beacon, Data, Data, Data, Authentication, AssociationResponse, Deauthentication, NodeMap];
    let mut seen = std::collections::BTreeSet::new();
    for round in 0..40_000 {
        if round % 50 == 0 {
            console.nwm(|nwm, m| {
                nwm.uds_initialize(m, 0, 0, &node("Anna")).unwrap();
                let network = NetworkInfo { max_nodes: 2 + random(15) as u8, ..NetworkInfo::default() };
                match random(3) {
                    0 => {}
                    1 => nwm.uds_begin_hosting(m, &network, &[]).unwrap(),
                    _ => nwm.uds_connect(m, &network, random(4) as u8, &[]).unwrap(),
                }
                nwm.uds_bind(m, 1, 0x5F4, 1, BROADCAST_NODE).unwrap();
            });
        }
        let mut data = good[random(good.len())].clone();
        for _ in 0..random(3) {
            if !data.is_empty() {
                let at = random(data.len());
                data[at] = random(256) as u8;
            }
        }
        if random(8) == 0 {
            data.truncate(random(data.len() + 1));
        }
        let packet =
            WifiPacket { kind: kinds[random(kinds.len())], data, from: [random(20) as u8; 6], to: [0; 6], channel: 0 };
        console.nwm(|nwm, m| {
            nwm.handle(m, packet);
            let status = &nwm.status;
            seen.insert(status.status);
            assert!(nwm.nodes.len() <= MAX_NODES && nwm.beacons.len() <= 15);
            for (index, id) in status.nodes.iter().enumerate() {
                let is_there = status.node_bitmask & 1 << index != 0;
                assert_eq!(*id, if is_there { index as u16 + 1 } else { 0 });
            }
            if status.status == status::HOST {
                assert_eq!(u32::from(status.total_nodes), status.node_bitmask.count_ones());
                assert_eq!(status.total_nodes, nwm.network.total_nodes);
                // The peers may have some of another network as well, of which we heard before this one.
                let present = nwm.nodes.iter().filter(|node| node.network_node_id != 0).count();
                assert_eq!(present, usize::from(status.total_nodes));
                nwm.broadcast_beacon(m, 0);
            }
        });
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), [3, 6, 7, 9, 10]);
}
