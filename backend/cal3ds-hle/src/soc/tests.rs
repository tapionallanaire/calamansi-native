// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-d-soc`: a program that talks to sockets of this device through `soc:U`.

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::{KRef, Settings, VAddr};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{CALLING_PID, COMMAND_WORDS, header, mapped_buffer, static_buffer};
use cal3ds_kernel::objects::{Thread, ThreadStatus};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Instant;

const PID: [u32; 2] = [CALLING_PID, 0];
/// Where buffers of a command are in the program's memory, and those of a reply.
const IN: [u32; 3] = [0, 0x800, 0x1000];
const OUT: [u32; 2] = [0x2000, 0x3C00];
const MAPPED: u32 = 0x1800;
const STREAM: u32 = 1;
const DATAGRAM: u32 = 2;

struct Net {
    rig: Rig,
    session: KRef,
}
type Words = [u32; COMMAND_WORDS];

impl Net {
    fn new() -> Self {
        let mut rig = Rig::new();
        install::<Soc>(&mut rig.m);
        let session = rig.connect("soc:U").unwrap();
        let mut net = Self { rig, session };
        assert_eq!(net.initialize(), 0);
        net
    }
    fn initialize(&mut self) -> u32 {
        self.call(1, &[0x1000], &[PID[0], PID[1], 0, 0])[1]
    }
    fn at(&self, offset: u32) -> VAddr {
        self.rig.memory().offset(offset)
    }
    /// Descriptors of static buffers with this content.
    fn give(&self, buffers: &[&[u8]]) -> Vec<u32> {
        let mut words = Vec::new();
        for (id, data) in buffers.iter().enumerate() {
            self.rig.space().write_block(self.at(IN[id]), data);
            words.extend([static_buffer(data.len() as u32, id as u8), self.at(IN[id]).0]);
        }
        words
    }
    fn out(&self, id: usize, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        self.rig.space().read_block(self.at(OUT[id]), &mut data);
        data
    }
    fn start(&mut self, id: u16, normal: &[u32], translate: &[u32]) {
        self.rig.receive_static(0, OUT[1] - OUT[0], self.at(OUT[0]));
        self.rig.receive_static(1, 0x400, self.at(OUT[1]));
        let mut words = vec![header(id, normal.len() as u32, translate.len() as u32)];
        words.extend(normal.iter().chain(translate));
        self.rig.send(&self.session, &words);
    }
    fn sleeps(&self) -> bool {
        self.rig.m.kernel.get::<Thread>(self.rig.thread).unwrap().status == ThreadStatus::WaitHle
    }
    fn finish(&mut self) -> Words {
        let start = Instant::now();
        loop {
            let reply = self.rig.reply_after(40_000);
            if !self.sleeps() {
                return reply;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "the call does not return");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn call(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> Words {
        self.start(id, normal, translate);
        self.finish()
    }
    /// The value of a call that has only that, or with buffers behind it.
    fn value(&mut self, id: u16, normal: &[u32], buffers: &[&[u8]]) -> i32 {
        let mut translate = PID.to_vec();
        translate.extend(self.give(buffers));
        let reply = self.call(id, normal, &translate);
        assert_eq!(reply[1], 0, "{:?}", &reply[..4]);
        reply[2] as i32
    }
    fn socket(&mut self, kind: u32) -> u32 {
        let id = self.value(2, &[2, kind, 0], &[]);
        assert!(id >= 3, "{id}");
        id as u32
    }
    fn port_of(&mut self, id: u32) -> u16 {
        assert_eq!(self.value(0x17, &[id, 28], &[]), 0);
        let addr = self.out(0, 28);
        assert_eq!((addr[0], addr[1]), (8, 2));
        u16::from_be_bytes([addr[2], addr[3]])
    }
    fn bound(&mut self, kind: u32) -> (u32, u16) {
        let id = self.socket(kind);
        assert_eq!(self.value(5, &[id, 8], &[&local(0)]), 0);
        let port = self.port_of(id);
        assert_ne!(port, 0);
        (id, port)
    }
    /// A socket of the program that is connected with one of the test.
    fn connected(&mut self) -> (u32, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let id = self.socket(STREAM);
        assert_eq!(self.value(6, &[id, 8], &[&local(listener.local_addr().unwrap().port())]), 0);
        (id, listener.accept().unwrap().0)
    }
    fn receive(&mut self, id: u32, flags: u32) -> (i32, Vec<u8>) {
        let value = self.value(8, &[id, 64, flags, 0], &[]);
        (value, self.out(0, value.max(0) as usize))
    }
    fn soc<R>(&mut self, f: impl FnOnce(&mut Soc) -> R) -> R {
        self.rig.m.with(|soc: &mut Soc, _| f(soc)).unwrap()
    }
    fn save(&mut self, mode: StateMode) -> Vec<u8> {
        let mut state = Vec::new();
        self.soc(|soc| soc.save(&mut StateWriter::new(&mut state, mode)));
        state
    }
    fn pid(&self) -> u32 {
        self.rig.m.kernel.get::<Process>(self.rig.process).unwrap().id
    }
}

/// `sockaddr_in` of this device.
fn local(port: u16) -> [u8; 8] {
    let [high, low] = port.to_be_bytes();
    [8, 2, high, low, 127, 0, 0, 1]
}
fn u32s(bytes: &[u8]) -> Vec<u32> {
    bytes.as_chunks::<4>().0.iter().map(|word| bytemuck::cast(*word)).collect()
}

#[test]
fn a_program_connects_sends_and_receives() {
    let mut net = Net::new();
    let (id, mut peer) = net.connected();
    assert_eq!(net.value(0x18, &[id, 28], &[]), 0);
    assert_eq!(net.out(0, 8), local(peer.local_addr().unwrap().port()));
    assert_eq!(net.value(0x18, &[id, 5], &[]), 0);

    // Only as much as the length says, and not more than there is.
    assert_eq!(net.value(0xA, &[id, 5, 0, 0], &[b"hello, you", b""]), 5);
    assert_eq!(net.value(0xA, &[id, 500, 0, 0], &[b"!", b""]), 1);
    let mut got = [0; 6];
    peer.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"hello!");

    peer.write_all(b"answer").unwrap();
    net.rig.space().write_block(net.at(OUT[0]), &[0xEE; 16]);
    // MSG_PEEK leaves it there.
    assert_eq!(net.receive(id, 2), (6, b"answer".to_vec()));
    assert_eq!(net.receive(id, 0), (6, b"answer".to_vec()));
    assert_eq!(net.out(0, 8)[6..], [0xEE; 2]);

    // Into a mapped buffer. A connection gives no address.
    peer.write_all(b"mapped").unwrap();
    net.rig.space().write_block(net.at(OUT[0]), &[0xEE; 28]);
    let buffer = [mapped_buffer(16, 2), net.at(MAPPED).0];
    let reply = net.call(7, &[id, 64, 0, 28], &[PID[0], PID[1], buffer[0], buffer[1]]);
    assert_eq!(reply[..3], [header(7, 2, 4), 0, 6]);
    assert_eq!(reply[5..7], buffer);
    assert_eq!(net.rig.space().read::<[u8; 8]>(net.at(MAPPED)), *b"mapped\0\0");
    if !cfg!(windows) {
        assert_eq!(net.out(0, 28), [0; 28]);
    }

    assert_eq!(net.value(0xB, &[id], &[]), 0);
    assert_eq!(peer.read(&mut got).unwrap(), 0);
    assert_eq!(net.call(0xB, &[id], &PID)[..2], [header(0xB, 1, 0), INVALID_SOCKET.0]);
}

#[test]
fn a_program_accepts_a_connection() {
    for deterministic in [false, true] {
        let mut net = Net::new();
        let settings = Settings { deterministic_async_operations: deterministic, ..Settings::default() };
        net.rig.m.settings = Arc::new(settings);
        let (id, port) = net.bound(STREAM);
        assert_eq!(net.value(3, &[id, 4], &[]), 0);
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            TcpStream::connect(("127.0.0.1", port)).unwrap()
        });
        let accepted = net.value(4, &[id, 28], &[]);
        assert_eq!(accepted as u32, id + 1);
        let mut client = client.join().unwrap();
        assert_eq!(net.out(0, 28)[..8], local(client.local_addr().unwrap().port()));
        client.write_all(b"x").unwrap();
        assert_eq!(net.receive(accepted as u32, 0), (1, b"x".to_vec()));
        // What it accepts blocks, even if it itself does not. Nobody comes any more.
        assert_eq!(net.value(0x13, &[id, 4, 4], &[]), 0);
        assert_eq!(net.value(4, &[id, 28], &[]), -6);
        assert_eq!(net.value(0x13, &[accepted as u32, 3, 0], &[]), 0);
    }
}

#[test]
fn datagrams_have_addresses() {
    let mut net = Net::new();
    let [(a, port_a), (b, port_b), (c, _)] = [(); 3].map(|()| net.bound(DATAGRAM));
    assert_eq!(net.value(0xA, &[a, 3, 0, 8], &[b"one", &local(port_b)]), 3);
    assert_eq!(net.value(8, &[b, 64, 0, 40], &[]), 3);
    assert_eq!(net.out(0, 3), b"one");
    assert_eq!(net.out(1, 28)[..8], local(port_a));

    // From a mapped buffer.
    net.rig.space().write_block(net.at(MAPPED), b"two");
    let mut translate = PID.to_vec();
    translate.extend(net.give(&[&local(port_b)]));
    translate.extend([mapped_buffer(3, 1), net.at(MAPPED).0]);
    assert_eq!(net.call(9, &[a, 0xFFFF_FFFF, 0, 8], &translate)[..3], [header(9, 2, 2), 0, 3]);
    assert_eq!(net.receive(b, 0), (3, b"two".to_vec()));

    // To two addresses, and then to one that is wrong.
    let port_c = net.port_of(c);
    let mut to = [local(port_b), local(port_c)].concat();
    assert_eq!(net.value(0x20, &[a, 2, 0, 8, 16], &[b"to all", &to]), 2);
    assert_eq!([b, c].map(|id| net.receive(id, 0)), [(2, b"to".to_vec()), (2, b"to".to_vec())]);
    to[0] = 7;
    assert_eq!(net.value(0x20, &[a, 2, 0, 8, 16], &[b"to all", &to]), -28);
    assert_eq!(net.value(0x20, &[a, 2, 0, 8, 1 << 30], &[b"to all", &local(port_b)]), -28);
    assert_eq!(net.receive(b, 0), (2, b"to".to_vec()));
    // Without a length of the addresses. The C++ divides by it.
    assert_eq!(net.value(0x20, &[a, 2, 0, 0, 16], &[b"to all", &to]), -28);
    // With room for no address it goes to the first.
    assert_eq!(net.value(0x20, &[a, 2, 0, 8, 0], &[b"to all", &local(port_b)]), 2);
    assert_eq!(net.receive(b, 0), (2, b"to".to_vec()));
}

#[test]
fn a_blocked_receive_ends_when_its_socket_is_shut_down_or_closed() {
    let mut net = Net::new();
    let (id, _peer) = net.connected();
    net.start(8, &[id, 64, 0, 0], &PID);
    assert!(net.sleeps());
    net.soc(|soc| assert_eq!(soc.sockets[&id].shut_down(0).unwrap(), 0));
    assert_eq!(net.finish()[..4], [header(8, 3, 4), 0, 0, 0]);

    let (id, mut peer) = net.connected();
    net.start(8, &[id, 64, 0, 0], &PID);
    net.soc(|soc| soc.sockets.remove(&id).unwrap());
    // The other side hears of it at once.
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    assert_eq!(net.finish()[2] as i32, -8);

    // A datagram socket and one that listens have no connection to shut down.
    let (id, _) = net.bound(DATAGRAM);
    net.start(8, &[id, 64, 0, 0], &PID);
    net.soc(|soc| soc.sockets.remove(&id).unwrap());
    assert_eq!(net.finish()[2] as i32, -8);
    let (id, _) = net.bound(STREAM);
    assert_eq!(net.value(3, &[id, 1], &[]), 0);
    net.start(4, &[id, 28], &PID);
    net.soc(|soc| soc.sockets.remove(&id).unwrap());
    assert_eq!(net.finish()[2] as i32, -8);
    assert_eq!(net.out(0, 28), [0; 28]);
    // Whoever waits for ever hears of it too. Winsock does not wake for that.
    if !cfg!(windows) {
        let (id, _) = net.bound(DATAGRAM);
        let translate = [PID.to_vec(), net.give(&[bytemuck::bytes_of(&[id, 1, 0])])].concat();
        net.start(0x14, &[1, u32::MAX], &translate);
        std::thread::sleep(Duration::from_millis(50));
        net.soc(|soc| soc.sockets.remove(&id).unwrap());
        assert_eq!(net.finish()[2], 1);
    }
}

#[test]
fn a_socket_that_does_not_block() {
    let mut net = Net::new();
    let (id, mut peer) = net.connected();
    // MSG_DONTWAIT, for one call.
    assert_eq!(net.receive(id, 4).0, -6);
    assert_eq!(net.value(0x13, &[id, 3, 0], &[]), 0);
    assert_eq!(net.value(0x13, &[id, 4, 4], &[]), 0);
    assert_eq!(net.value(0x13, &[id, 3, 0], &[]), 4);
    assert_eq!(net.value(0x13, &[id, 5, 0], &[]), -28);
    net.start(8, &[id, 64, 0, 0], &PID);
    assert!(!net.sleeps());
    assert_eq!(net.finish()[2] as i32, -6);
    assert_eq!(net.value(0x13, &[id, 4, 0], &[]), 0);
    peer.write_all(b"now").unwrap();
    assert_eq!(net.receive(id, 0).0, 3);

    let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let id = net.socket(STREAM);
    assert_eq!(net.value(6, &[id, 8], &[&local(free)]), -14);
    assert_eq!(net.value(0xC, &[id, 9], &[]), -28);
    assert_eq!(net.value(0xC, &[id, 2], &[]), -56);
}

#[test]
fn data_that_is_urgent_has_a_mark() {
    let mut net = Net::new();
    let (id, peer) = net.connected();
    let peer = Socket::from(peer);
    peer.send(b"ab").unwrap();
    peer.send_out_of_band(b"!").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let before = net.value(0x15, &[id], &[]);
    assert_eq!(net.receive(id, 0), (2, b"ab".to_vec()));
    // Winsock says whether there is no urgent data left.
    if !cfg!(windows) {
        assert_eq!((before, net.value(0x15, &[id], &[])), (0, 1));
    }
    assert_eq!(net.receive(id, 1), (1, b"!".to_vec()));
}

#[test]
fn socket_options() {
    let mut net = Net::new();
    let id = net.socket(STREAM);
    let get = |net: &mut Net, level: u32, option: u32, len: u32| {
        let reply = net.call(0x11, &[id, level, option, len], &PID);
        assert_eq!(reply[..2], [header(0x11, 3, 2), 0]);
        (reply[2] as i32, net.out(0, reply[3] as usize))
    };
    let set = |net: &mut Net, level: u32, option: u32, value: &[u8]| {
        net.value(0x12, &[id, level, option, value.len() as u32], &[value])
    };
    const SOCKET: u32 = 0xFFFF;
    // SO_REUSEADDR and TCP_NODELAY, in every size.
    for (level, option) in [(SOCKET, 4), (6, 0x2001)] {
        assert_eq!(get(&mut net, level, option, 4), (0, vec![0; 4]));
        assert_eq!(set(&mut net, level, option, &[1]), 0);
        assert_eq!(get(&mut net, level, option, 4).0, 0);
        assert_ne!(get(&mut net, level, option, 4).1, [0; 4]);
        assert_eq!(get(&mut net, level, option, 2).1.len(), 2);
        assert_eq!(set(&mut net, level, option, &[0, 0]), 0);
        assert_eq!(get(&mut net, level, option, 1), (0, vec![0]));
    }
    // SO_TYPE, SO_ERROR, and a length that does not fit.
    assert_eq!(get(&mut net, SOCKET, 0x1008, 4), (0, vec![1, 0, 0, 0]));
    assert_eq!(get(&mut net, SOCKET, 0x1008, 9), (0, vec![1, 0, 0, 0]));
    assert_eq!(get(&mut net, SOCKET, 0x1008, 3), (0, vec![1, 0, 0]));
    assert_eq!(get(&mut net, SOCKET, 0x1009, 4), (0, vec![0; 4]));
    // SO_LINGER has two words on the console.
    assert_eq!(set(&mut net, SOCKET, 0x80, bytemuck::bytes_of(&[1u32, 7])), 0);
    let (value, linger) = get(&mut net, SOCKET, 0x80, 8);
    assert_eq!((value, u32s(&linger)[1]), (0, 7));
    assert_ne!(u32s(&linger)[0], 0);
    assert_eq!(set(&mut net, SOCKET, 0x80, &[0; 8]), 0);
    // SO_RCVBUF. Linux doubles it.
    assert_eq!(set(&mut net, SOCKET, 0x1002, &0x4000u32.to_le_bytes()), 0);
    assert!([0x4000, 0x8000].contains(&u32s(&get(&mut net, SOCKET, 0x1002, 4).1)[0]));
    // IP_TTL: 0 is the default.
    assert_eq!(set(&mut net, 0, 8, &9u32.to_le_bytes()), 0);
    assert_eq!(get(&mut net, 0, 8, 4), (0, vec![9, 0, 0, 0]));
    assert_eq!(set(&mut net, 0, 8, &[0]), 0);
    assert_eq!(get(&mut net, 0, 8, 4), (0, vec![64, 0, 0, 0]));
    // TCP_MAXSEG is not there, and a number below 0 neither.
    assert_eq!(set(&mut net, 6, 0x2002, &[1]), -51);
    assert_eq!(set(&mut net, SOCKET, u32::MAX, &[1]), -28);
    assert_eq!(get(&mut net, SOCKET, u32::MAX, 4).0, -28);
}

#[test]
fn poll_says_what_happened() {
    let mut net = Net::new();
    let (id, mut peer) = net.connected();
    let (idle, _) = net.bound(DATAGRAM);
    let poll = |net: &mut Net, timeout: i32, fds: &[[u32; 3]]| {
        let value = net.value(0x14, &[fds.len() as u32, timeout as u32], &[bytemuck::cast_slice(fds)]);
        (value, u32s(&net.out(0, fds.len() * 12)))
    };
    let start = Instant::now();
    assert_eq!(poll(&mut net, 0, &[[id, 1, 9]]), (0, vec![id, 1, 0]));
    assert_eq!(poll(&mut net, 60, &[[id, 1, 9]]), (0, vec![id, 1, 0]));
    assert!(start.elapsed() >= Duration::from_millis(50));
    // It can write. libctru has another bit for that, and finds it again.
    assert_eq!(poll(&mut net, -1, &[[idle, 1, 0], [id, 9, 0]]), (1, vec![idle, 1, 0, id, 9, 8]));
    assert_eq!(poll(&mut net, 0, &[[id, 0x11, 0]]), (1, vec![id, 0x11, 0x10]));
    peer.write_all(b"x").unwrap();
    assert_eq!(poll(&mut net, 5000, &[[id, 1, 0]]), (1, vec![id, 1, 1]));

    // More than there are, and one that is not there.
    let words = |net: &Net, fd: [u32; 3]| [PID.to_vec(), net.give(&[bytemuck::bytes_of(&fd)])].concat();
    let translate = words(&net, [id, 1, 0]);
    assert_eq!(net.call(0x14, &[u32::MAX, 0], &translate)[2] as i32, -28);
    let translate = words(&net, [99, 1, 0]);
    assert_eq!(net.call(0x14, &[1, 0], &translate)[..2], [header(0x14, 1, 0), INVALID_SOCKET.0]);
}

#[test]
fn sockets_belong_to_processes() {
    let mut net = Net::new();
    assert_eq!(net.initialize(), ALREADY_INITIALIZED.0);
    let pid = net.pid();
    // Not with a protocol, not IPv6, not raw. The word behind the result stays.
    for wrong in [[2, 1, 6], [23, 1, 0], [2, 0, 0], [2, 3, 0]] {
        let reply = net.call(2, &wrong, &PID);
        assert_eq!(reply[..3], [header(2, 2, 0), ResultCode::unimplemented(ErrorModule::SOC).0, wrong[1]]);
    }
    let [mine, others] = [(); 2].map(|()| net.socket(DATAGRAM));
    assert_eq!((mine, others), (3, 4));
    net.soc(|soc| soc.sockets.get_mut(&others).unwrap().owner = pid + 1);
    assert_eq!(net.call(0x17, &[others, 28], &PID)[1], WRONG_PROCESS.0);
    assert_eq!(net.call(0x23, &[others], &[])[1], WRONG_PROCESS.0);
    net.soc(|soc| soc.sockets.get_mut(&others).unwrap().global = true);
    assert_eq!(net.value(0x17, &[others, 28], &[]), if cfg!(windows) { -28 } else { 0 });
    assert_eq!(net.call(0x23, &[mine], &[])[..2], [header(0x23, 1, 0), 0]);
    net.soc(|soc| assert!(soc.sockets[&mine].global));

    assert_eq!(net.call(0x21, &[], &PID)[..2], [header(0x21, 1, 0), 0]);
    net.soc(|soc| assert!(soc.sockets.keys().eq(&[others])));
    let last = net.socket(DATAGRAM);
    assert_eq!(net.call(0x19, &[], &[])[..2], [header(0x19, 1, 0), 0]);
    for (id, normal, translate) in [(0x19, &[][..], &[][..]), (0x21, &[], &PID), (0xB, &[last], &PID)] {
        assert_eq!(net.call(id, normal, translate)[1], NOT_INITIALIZED.0);
    }
    assert_eq!([ALREADY_INITIALIZED, NOT_INITIALIZED].map(|code| code.0 & 0x3FFFF), [11 | 28 << 10, 6 | 28 << 10]);
    assert_eq!(net.initialize(), 0);
}

#[test]
fn wrong_addresses_are_refused() {
    let mut net = Net::new();
    let id = net.socket(DATAGRAM);
    let wrong: [&[u8]; 5] = [&[], &[8], &[7, 2, 0, 0, 127, 0, 0, 1], &[8, 3, 0, 0, 127, 0, 0, 1], &[200; 64]];
    for addr in wrong {
        for (command, words) in [(5, &[id, 64][..]), (6, &[id, 64]), (0xA, &[id, 1, 0, 64])] {
            let buffers: &[&[u8]] = if command == 0xA { &[b"x", addr] } else { &[addr] };
            assert_eq!(net.value(command, words, buffers), -28, "{command:#X} {addr:?}");
        }
    }
    let ip: Ipv6Addr = "fe80::1:2".parse().unwrap();
    let addr = SocketAddrV6::new(ip, 0x1234, 0x5678_9ABC, 3);
    let guest = addr_to_guest(&addr.into());
    assert_eq!(guest[..6], [28, 23, 0x12, 0x34, 0xFE, 0x80]);
    assert_eq!(guest[20..], *bytemuck::bytes_of(&[0x5678_9ABC, 3u32]));
    assert_eq!(addr_to_host(&guest).unwrap().as_socket(), Some(addr.into()));
}

#[test]
fn a_state_loses_the_sockets_and_a_rollback_keeps_them() {
    let mut net = Net::new();
    let (id, mut peer) = net.connected();
    let idle = net.socket(DATAGRAM);
    assert_eq!(net.value(0xB, &[idle], &[]), 0);
    assert_eq!(net.value(0x13, &[id, 4, 4], &[]), 0);
    let state = net.save(StateMode::RunAhead);
    let later = net.socket(DATAGRAM);
    assert_eq!(later, idle + 1);
    // A damaged one changes nothing.
    let cut = &state[..state.len() - 1];
    net.soc(|soc| assert!(soc.load(&mut StateReader::new(cut, StateMode::RunAhead)).is_err()));
    net.soc(|soc| soc.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap());
    net.soc(|soc| assert!(soc.sockets.keys().eq(&[id])));
    peer.write_all(b"still here").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(net.receive(id, 0).0, 10);
    // The numbers go on as they did.
    assert_eq!(net.socket(DATAGRAM), later);

    let state = net.save(StateMode::SaveState);
    net.soc(|soc| soc.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap());
    assert_eq!(peer.read(&mut [0; 4]).unwrap(), 0);
    assert_eq!(net.receive(id, 0).0, -8);
    assert_eq!(net.value(0x13, &[id, 3, 0], &[]), 4);
    assert_eq!(net.value(0x13, &[id, 4, 0], &[]), -8);
    let start = Instant::now();
    let fds = [[id, 1, 0], [net.socket(DATAGRAM), 8, 5]];
    assert_eq!(net.value(0x14, &[2, 5000], &[bytemuck::cast_slice(&fds)]), 1);
    assert_eq!(u32s(&net.out(0, 24)), [id, 1, 0x80, fds[1][0], 8, 0]);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(net.value(0xB, &[id], &[]), 0);
}

#[test]
fn a_frame_that_may_be_thrown_away_does_not_reach_the_network() {
    let mut net = Net::new();
    let (id, mut peer) = net.connected();
    peer.set_nonblocking(true).unwrap();
    let addr = local(1);
    let no_buffers: &[&[u8]] = &[];
    let calls: [(u16, &[u32], &[&[u8]]); 6] = [
        (2, &[2, 1, 0], no_buffers),
        (0xA, &[id, 1, 0, 0], &[b"x", b""]),
        (0xB, &[id], no_buffers),
        (0xC, &[id, 2], no_buffers),
        (6, &[id, 8], &[&addr]),
        (0x21, &[], no_buffers),
    ];
    for (command, words, buffers) in calls {
        let mut state = Vec::new();
        net.rig.m.kernel.save(&mut StateWriter::new(&mut state, StateMode::RunAhead));
        let translate = [PID.to_vec(), net.give(buffers)].concat();
        speculation::set_active(true);
        net.start(command, words, &translate);
        speculation::set_active(false);
        assert!(speculation::take_abort() && net.sleeps(), "{command:#X}");
        net.rig.m.kernel.load(&mut StateReader::new(&state, StateMode::RunAhead)).unwrap();
    }
    assert_eq!(peer.read(&mut [0]).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    net.soc(|soc| assert!(soc.sockets.keys().eq(&[id])));
    // Looking does no harm.
    speculation::set_active(true);
    assert_eq!(net.value(0x14, &[1, 0], &[bytemuck::bytes_of(&[id, 8, 0])]), 1);
    speculation::set_active(false);
    assert!(!speculation::take_abort());
}

#[test]
fn addresses_of_names() {
    let mut net = Net::new();
    let hints = |flags: i32, family: i32, kind: i32| bytemuck::cast::<_, [u8; 16]>([flags, family, kind, 0]);
    let look_up = |net: &mut Net, node: &[u8], service: &[u8], hints: &[u8], room: usize| {
        let lens = [node.len() as u32, service.len() as u32, hints.len() as u32, room as u32];
        let words = net.give(&[node, service, hints]);
        let reply = net.call(0xF, &lens, &words);
        assert_eq!(reply[..2], [header(0xF, 3, 2), 0]);
        assert_eq!(reply[4], static_buffer(if reply[2] == 0 { room as u32 } else { 0 }, 0));
        (reply[2] as i32, reply[3], net.out(0, room))
    };
    // Flags: numeric, and the name with it.
    let (value, count, data) = look_up(&mut net, b"127.0.0.1\0", b"80\0", &hints(6, 2, 1), 0x130);
    assert_eq!((value, count), (0, 1));
    assert_eq!(u32s(&data[..20])[1..], [2, 1, 6, 8]);
    // Windows writes the port behind it.
    assert_eq!(data[20..29], *b"127.0.0.1");
    assert_eq!(data[0x114..0x11C], [8, 2, 0, 80, 127, 0, 0, 1]);
    // Too little room is no error, and the count is right.
    let (value, count, data) = look_up(&mut net, b"127.0.0.1\0", b"", &hints(4, 0, 0), 0x12F);
    assert_eq!((value, data), (0, vec![0; 0x12F]));
    assert!(count >= 1);
    let (_, all, data) = look_up(&mut net, b"127.0.0.1\0", b"", &hints(4, 0, 0), 0x140);
    assert_eq!((all, &data[0x130..]), (count, &[0; 16][..]));
    // Not a number, a family that there is not, and hints that are longer than they can be.
    assert_eq!(look_up(&mut net, b"no number\0", b"", &hints(4, 2, 1), 0x130).0, -305);
    assert_eq!(look_up(&mut net, b"127.0.0.1\0", b"", &hints(4, 9, 1), 0x130).0, -303);
    let long = [&hints(4, 2, 2)[..], &[0; 0x200]].concat();
    let (value, count, data) = look_up(&mut net, b"127.0.0.1\0", b"", &long, 0x130);
    assert_eq!((value, count, &u32s(&data[..20])[2..4]), (0, 1, &[2, 17][..]));
}

#[test]
fn names_of_addresses() {
    let mut net = Net::new();
    // Flags: numbers for both.
    let words = net.give(&[&local(80)]);
    assert_eq!(net.call(0x10, &[8, 32, 16, 2 | 8], &words)[..3], [header(0x10, 2, 4), 0, 0]);
    assert_eq!(net.out(0, 10), *b"127.0.0.1\0");
    assert_eq!(net.out(1, 3), *b"80\0");
    // Too long for a `sockaddr`, and too short.
    let words = net.give(&[&[8; 0x100]]);
    assert_eq!(net.call(0x10, &[0x100, 32, 16, 10], &words)[2] as i32, -28);
    let words = net.give(&[&local(80)]);
    assert_eq!(net.call(0x10, &[1, 32, 16, 10], &words)[2] as i32, -28);

    let words = net.give(&[b"127.0.0.1\0"]);
    assert_eq!(net.call(0xD, &[10, 0x1A88], &words)[..4], [header(0xD, 2, 2), 0, 0, static_buffer(0x1A88, 0)]);
    let entry = net.out(0, 0x1A88);
    assert_eq!(entry[..18], *b"\x02\0\x04\0\x01\0\0\x00127.0.0.1\0");
    assert_eq!(entry[0x1908..0x1910], [127, 0, 0, 1, 0, 0, 0, 0]);
    let words = net.give(&[b"not a name\0"]);
    let reply = net.call(0xD, &[11, 0x1A88], &words);
    assert!((reply[2] as i32) < 0 && reply[3] == static_buffer(0, 0));

    // The address alone or as a `sockaddr` gives the same. What it is called is a matter of the device.
    let mut by_addr = |addr: &[u8]| {
        let words = net.give(&[addr]);
        let reply = net.call(0xE, &[addr.len() as u32, 2, 0x1A88], &words);
        (reply[2] as i32, if reply[2] == 0 { net.out(0, 0x1A88) } else { Vec::new() })
    };
    let (value, entry) = by_addr(&[127, 0, 0, 1]);
    assert_eq!(by_addr(&local(0)), (value, entry.clone()));
    if value == 0 {
        assert_eq!(entry[..8], [2, 0, 4, 0, 1, 0, 0, 0]);
        assert_ne!(entry[8], 0);
        assert_eq!(entry[0x1908..0x190C], [127, 0, 0, 1]);
    }
    assert_eq!(by_addr(&[1, 2, 3]).0, -28);

    let v6 = host_entry(c"new", Some(c"old"), &[Ipv6Addr::LOCALHOST.into(); 30]);
    assert_eq!(v6[..12], *b"\x17\0\x10\0\x18\0\x01\0new\0");
    assert_eq!((v6[0x108..0x10C].to_vec(), v6.len()), (b"old\0".to_vec(), 0x1A88));
}

#[test]
fn the_address_of_this_device() {
    let mut net = Net::new();
    let reply = net.call(0x16, &[], &[]);
    assert_eq!(reply[..2], [header(0x16, 2, 0), 0]);
    let own = reply[2];
    let reply = net.call(0x1A, &[0xFFFE, 0x4003, 24], &[]);
    assert_eq!(reply[..5], [header(0x1A, 3, 2), 0, 0, 24, static_buffer(24, 0)]);
    let info = u32s(&net.out(0, 24));
    assert_eq!(info[0], own);
    assert_eq!(info[3..], [0; 3]);
    assert_eq!(own != 0, info[1] != 0 && info[2] != 0);
    // This much is there on every device.
    assert_eq!(host::interface(Ipv4Addr::LOCALHOST).unwrap()[0], Ipv4Addr::new(255, 0, 0, 0));
    assert_eq!(host::interface(Ipv4Addr::new(192, 0, 2, 1)), None);

    assert_eq!(net.call(0x1A, &[0xFFFE, 0x4003, 4], &[])[2..4], [0, 4]);
    assert_eq!(net.call(0x1A, &[0xFFFE, 0x1004, 6], &[])[2..4], [0, 6]);
    assert_eq!(net.out(0, 6), [0; 6]);
    for wrong in [[0xFFFE, 0x3002, 6], [1, 0x4003, 24]] {
        assert_eq!(net.call(0x1A, &wrong, &[])[1..5], [0, INVALID_ENUM_VALUE, 0, static_buffer(0, 0)]);
    }
}
