// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: ENet as rooms use it. `rusty_enet` is ENet 1.3.18, the version of the C++, but it
//! never waits; the waiting is here.

use std::hash::{BuildHasher, RandomState};
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use rusty_enet::{self as enet, EventNoRef, MTU_MAX, PacketReceived, PeerID, SocketOptions};
use socket2::SockRef;

use super::Packet;

/// How long one round of a network thread waits. It also bounds how late a packet leaves that another thread has queued.
pub const ROUND: Duration = Duration::from_millis(16);
const CHANNELS: usize = 1;

pub struct Socket {
    udp: UdpSocket,
    /// A datagram was read, and what is in it was not handed out yet.
    pause: bool,
}

/// Errors that say that a packet of ours did not arrive, or that there is nothing to read. ENet goes on after them.
fn passing(error: &io::Error) -> bool {
    use ErrorKind::*;
    matches!(error.kind(), WouldBlock | TimedOut | Interrupted | ConnectionReset | ConnectionRefused)
}

impl enet::Socket for Socket {
    type Address = SocketAddr;
    type Error = io::Error;

    fn init(&mut self, options: SocketOptions) -> io::Result<()> {
        self.udp.set_nonblocking(true)?;
        self.udp.set_broadcast(true)?;
        // Wishes, as in the C library: a smaller buffer works too.
        let _ = SockRef::from(&self.udp).set_recv_buffer_size(options.receive_buffer);
        let _ = SockRef::from(&self.udp).set_send_buffer_size(options.send_buffer);
        Ok(())
    }

    fn send(&mut self, address: SocketAddr, buffer: &[u8]) -> io::Result<usize> {
        self.udp.send_to(buffer, address).or_else(|error| if passing(&error) { Ok(0) } else { Err(error) })
    }

    /// One datagram at a time. ENet reads all there are before it hands out the first message, and forgets the messages of
    /// a peer when it comes to his goodbye. A room sends both at once to a member that it kicks.
    fn receive(&mut self, buffer: &mut [u8; MTU_MAX]) -> io::Result<Option<(SocketAddr, PacketReceived)>> {
        if std::mem::take(&mut self.pause) {
            return Ok(None);
        }
        match self.udp.recv_from(buffer) {
            Ok((length, from)) => {
                self.pause = true;
                Ok(Some((from, PacketReceived::Complete(length))))
            }
            Err(error) if passing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Socket {
    /// Until there is something to read, at most `time`.
    #[cfg(not(windows))]
    fn wait(&self, time: Duration) -> io::Result<()> {
        self.udp.set_read_timeout(Some(time.max(Duration::from_millis(1))))?;
        self.udp.set_nonblocking(false)?;
        // Whatever it says, the next read says it again.
        let _ = self.udp.peek_from(&mut [0]);
        self.udp.set_nonblocking(true)
    }
    /// Windows adds half a second to every read timeout.
    // ponytail: looks every millisecond. WSAPoll if a room on the PC should cost less.
    #[cfg(windows)]
    fn wait(&self, time: Duration) -> io::Result<()> {
        let deadline = Instant::now() + time;
        while Instant::now() < deadline
            && self.udp.peek_from(&mut [0]).is_err_and(|error| error.kind() == ErrorKind::WouldBlock)
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}

pub struct Host(enet::Host<Socket>);

impl Host {
    pub fn new(address: SocketAddrV4, peers: usize) -> io::Result<Self> {
        let started = Instant::now();
        let settings = enet::HostSettings {
            peer_limit: peers,
            channel_limit: CHANNELS,
            // The default is the time of day, which can jump.
            time: Box::new(move || started.elapsed()),
            // The default is the address of the host plus that clock, which is 0 here. The numbers of connections would repeat,
            // and a room takes the same one from the same port for the connection it still has.
            seed: Some(RandomState::new().hash_one(0) as u32),
            ..Default::default()
        };
        let socket = Socket { udp: UdpSocket::bind(address)?, pause: false };
        enet::Host::new(socket, settings).map(Self).map_err(io::Error::other)
    }

    pub fn port(&self) -> u16 {
        self.0.socket().udp.local_addr().map_or(0, |address| address.port())
    }

    pub fn connect(&mut self, address: SocketAddrV4) -> io::Result<PeerID> {
        self.0.connect(address.into(), CHANNELS, 0).map(|peer| peer.id()).map_err(io::Error::other)
    }

    /// Sends, receives and waits up to `time` for an event.
    pub fn service(&mut self, time: Duration) -> Option<EventNoRef> {
        let deadline = Instant::now() + time;
        loop {
            match self.0.service() {
                Ok(Some(event)) => return Some(event.no_ref()),
                Ok(None) => {}
                // The network went away. The C++ comes back at once and spins until it returns.
                Err(error) => {
                    log::debug!("ENet: {error}");
                    std::thread::sleep(ROUND.min(time));
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            // The C library sleeps through the whole time and repeats nothing that was lost. A round is short enough for that.
            if self.0.socket().wait(left.min(ROUND)).is_err() {
                std::thread::sleep(ROUND.min(left));
            }
        }
    }

    /// Reliable, as is everything in a room.
    pub fn send(&mut self, peer: PeerID, packet: &Packet) {
        let packet = enet::Packet::reliable(packet.data.as_slice());
        if let Err(error) = self.0.peer_mut(peer).send(0, &packet) {
            log::debug!("Packet not sent: {error}");
        }
    }

    pub fn broadcast(&mut self, packet: &Packet) {
        self.0.broadcast(0, &enet::Packet::reliable(packet.data.as_slice()));
    }

    pub fn flush(&mut self) {
        self.0.flush();
    }

    pub fn disconnect(&mut self, peer: PeerID) {
        self.0.peer_mut(peer).disconnect(0);
    }

    /// Once the peer has all that was sent to him. After `disconnect` he may read the end of the connection first, and what
    /// was sent before it is lost: the C++ sometimes tells a kicked member only that the connection is gone.
    pub fn disconnect_later(&mut self, peer: PeerID) {
        self.0.peer_mut(peer).disconnect_later(0);
    }

    pub fn ip(&self, peer: PeerID) -> String {
        self.0.peer(peer).address().map_or_else(String::new, |address| address.ip().to_string())
    }
}

/// ENet speaks IPv4 only.
pub fn resolve(host: &str, port: u16) -> Option<SocketAddrV4> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(SocketAddrV4::new(ip, port));
    }
    (host, port).to_socket_addrs().ok()?.find_map(|address| match address {
        SocketAddr::V4(address) => Some(address),
        SocketAddr::V6(_) => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_have_different_numbers() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(address) = server.local_addr().unwrap() else { unreachable!() };
        let number = || {
            let mut host = Host::new("127.0.0.1:0".parse().unwrap(), 1).unwrap();
            host.connect(address).unwrap();
            host.flush();
            let mut buffer = [0; MTU_MAX];
            let length = server.recv(&mut buffer).unwrap();
            // The request to connect ends with the number and 32 bits of our own.
            buffer[length - 8..length - 4].to_vec()
        };
        let numbers: std::collections::HashSet<_> = (0..4).map(|_| number()).collect();
        assert_eq!(numbers.len(), 4);
    }
}
