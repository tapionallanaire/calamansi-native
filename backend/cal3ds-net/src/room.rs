// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: Multiplayer rooms (ENet), lobby announce and web service.
//!
//! The room server, its packets, and what a room is announced with. The wire format is Citra's room
//! protocol version 4 over ENet, so rooms of other builds stay reachable.

use std::hash::{BuildHasher, RandomState};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusty_enet::{EventNoRef, PeerID};

pub(crate) mod enet;
mod packet;

use enet::Host;
pub use packet::{Field, Packet};

pub const NETWORK_VERSION: u32 = 4;
pub const DEFAULT_PORT: u16 = 24872;
pub const MAX_CONNECTIONS: u32 = 254;
pub const MAX_MESSAGE: usize = 500;
/// How long a room that closes waits for members that do not answer.
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

pub type MacAddress = [u8; 6];
pub const NO_PREFERRED_MAC: MacAddress = [0xFF; 6];
pub const BROADCAST_MAC: MacAddress = [0xFF; 6];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomInfo {
    pub name: String,
    pub description: String,
    pub member_slots: u32,
    pub port: u16,
    pub preferred_game: String,
    pub preferred_game_id: u64,
    pub host_username: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameInfo {
    pub name: String,
    pub id: u64,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    pub nickname: String,
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
    pub game: GameInfo,
    pub mac: MacAddress,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BanList {
    pub usernames: Vec<String>,
    pub addresses: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    JoinRequest = 1,
    JoinSuccess,
    RoomInformation,
    SetGameInfo,
    WifiPacket,
    ChatMessage,
    NameCollision,
    MacCollision,
    VersionMismatch,
    WrongPassword,
    CloseRoom,
    RoomIsFull,
    ConsoleIdCollision,
    StatusMessage,
    HostKicked,
    HostBanned,
    ModKick,
    ModBan,
    ModUnban,
    ModGetBanList,
    ModBanListResponse,
    ModPermissionDenied,
    ModNoSuchUser,
    JoinSuccessAsMod,
}

impl MessageType {
    /// The type is the first byte of a message.
    pub fn of(message: &[u8]) -> Option<Self> {
        use MessageType::*;
        const ALL: [MessageType; 24] = [
            JoinRequest,
            JoinSuccess,
            RoomInformation,
            SetGameInfo,
            WifiPacket,
            ChatMessage,
            NameCollision,
            MacCollision,
            VersionMismatch,
            WrongPassword,
            CloseRoom,
            RoomIsFull,
            ConsoleIdCollision,
            StatusMessage,
            HostKicked,
            HostBanned,
            ModKick,
            ModBan,
            ModUnban,
            ModGetBanList,
            ModBanListResponse,
            ModPermissionDenied,
            ModNoSuchUser,
            JoinSuccessAsMod,
        ];
        ALL.get(usize::from(*message.first()?).checked_sub(1)?).copied()
    }
}

/// What a [`MessageType::StatusMessage`] tells of a user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StatusType {
    MemberJoin = 1,
    MemberLeave,
    MemberKicked,
    MemberBanned,
    /// A user name or an IP address.
    AddressUnbanned,
}

/// Checks who a user is by the token that he sent.
pub trait VerifyUser: Send {
    fn load(&mut self, verify_uid: &str, token: &str) -> UserData;
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserData {
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
    pub moderator: bool,
}

pub struct RoomOptions {
    /// Port 0 is one that is free; [`Room::info`] says which.
    pub info: RoomInfo,
    /// All addresses if empty.
    pub bind_address: String,
    pub password: String,
    /// Without it nobody has a user name.
    pub verify: Option<Box<dyn VerifyUser>>,
    pub bans: BanList,
}
impl Default for RoomOptions {
    fn default() -> Self {
        Self {
            info: RoomInfo { member_slots: MAX_CONNECTIONS, port: DEFAULT_PORT, ..Default::default() },
            bind_address: String::new(),
            password: String::new(),
            verify: None,
            bans: BanList::default(),
        }
    }
}

/// Runs on its own thread until closed or dropped.
pub struct Room {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct Shared {
    open: AtomicBool,
    password: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    info: RoomInfo,
    /// Given by the web service. Tokens are made for it.
    verify_uid: String,
    seats: Vec<Seat>,
    bans: BanList,
}

struct Seat {
    member: Member,
    console_id_hash: String,
    moderator: bool,
    peer: PeerID,
}

impl Room {
    pub fn create(options: RoomOptions) -> io::Result<Arc<Self>> {
        let RoomOptions { mut info, bind_address, password, verify, bans } = options;
        let mut address = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, info.port);
        if !bind_address.is_empty() {
            match enet::resolve(&bind_address, info.port) {
                Some(resolved) => address = resolved,
                None => log::warn!("Address {bind_address} not found, the room listens on all addresses"),
            }
        }
        // One more than there are places: ENet would turn a client away without a word, and nobody could tell him that the
        // room is full.
        let host = Host::new(address, (info.member_slots as usize).saturating_add(1))?;
        info.port = host.port();
        let shared = Arc::new(Shared {
            open: AtomicBool::new(true),
            password,
            state: Mutex::new(State { info, bans, ..Default::default() }),
        });
        let server = Server { host, shared: shared.clone(), verify };
        let thread = std::thread::Builder::new().name("Room".into()).spawn(move || server.run())?;
        Ok(Arc::new(Self { shared, thread: Mutex::new(Some(thread)) }))
    }

    /// Tells the members that the room is closed, and waits until its thread is done. The bans can still be read.
    pub fn close(&self) {
        self.shared.open.store(false, Ordering::SeqCst);
        if let Some(thread) = self.thread.lock().take()
            && thread.join().is_err()
        {
            log::error!("The thread of the room failed");
        }
        let mut state = self.shared.state.lock();
        state.info = RoomInfo::default();
        state.seats.clear();
    }
    pub fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::SeqCst)
    }

    pub fn info(&self) -> RoomInfo {
        self.shared.state.lock().info.clone()
    }
    pub fn members(&self) -> Vec<Member> {
        self.shared.state.lock().seats.iter().map(|seat| seat.member.clone()).collect()
    }
    pub fn has_password(&self) -> bool {
        !self.shared.password.is_empty()
    }
    pub fn bans(&self) -> BanList {
        self.shared.state.lock().bans.clone()
    }
    pub fn set_verify_uid(&self, uid: &str) {
        self.shared.state.lock().verify_uid = uid.to_owned();
    }
    pub fn verify_uid(&self) -> String {
        self.shared.state.lock().verify_uid.clone()
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.close();
    }
}

/// What the thread of the room owns. Only it changes the members.
struct Server {
    host: Host,
    shared: Arc<Shared>,
    verify: Option<Box<dyn VerifyUser>>,
}

/// As it stands in the log.
fn display_name(nickname: &str, username: &str) -> String {
    if username.is_empty() { nickname.to_owned() } else { format!("{nickname} ({username})") }
}

fn is_nickname(name: &str) -> bool {
    (4..=20).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || b" ._-".contains(&c))
}

/// Taken from the list if it is there.
fn take_out(list: &mut Vec<String>, item: &str) -> bool {
    list.iter().position(|other| other == item).map(|index| list.remove(index)).is_some()
}

fn add_once(list: &mut Vec<String>, item: &str) {
    if !item.is_empty() && !list.iter().any(|other| other == item) {
        list.push(item.to_owned());
    }
}

impl Server {
    fn run(mut self) {
        while self.shared.open.load(Ordering::SeqCst) {
            match self.host.service(enet::ROUND) {
                Some(EventNoRef::Receive { peer, packet, .. }) => self.receive(peer, packet.data()),
                Some(EventNoRef::Disconnect { peer, .. }) => self.disconnected(peer),
                Some(EventNoRef::Connect { .. }) | None => {}
            }
        }
        // Close the connection to all members.
        let peers = self.peers();
        self.send_to(&peers, &Packet::new(MessageType::CloseRoom));
        for &peer in &peers {
            self.host.disconnect_later(peer);
        }
        // The C++ sends the message once and is gone. Then each member waits five seconds for an answer to his own goodbye.
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        let mut left = peers.len();
        while left > 0 && Instant::now() < deadline {
            if let Some(EventNoRef::Disconnect { peer, .. }) = self.host.service(enet::ROUND) {
                left -= usize::from(peers.contains(&peer));
            }
        }
    }

    fn peers(&self) -> Vec<PeerID> {
        self.shared.state.lock().seats.iter().map(|seat| seat.peer).collect()
    }

    fn send_to(&mut self, peers: &[PeerID], packet: &Packet) {
        for &peer in peers {
            self.host.send(peer, packet);
        }
        self.host.flush();
    }

    fn reply(&mut self, peer: PeerID, message: MessageType) {
        self.send_to(&[peer], &Packet::new(message));
    }

    fn receive(&mut self, peer: PeerID, data: &[u8]) {
        let packet = Packet::after_type(data);
        match MessageType::of(data) {
            Some(MessageType::JoinRequest) => self.join(peer, packet),
            Some(MessageType::SetGameInfo) => self.set_game(peer, packet),
            Some(MessageType::WifiPacket) => self.relay_wifi(peer, packet),
            Some(MessageType::ChatMessage) => self.chat(peer, packet),
            Some(
                request @ (MessageType::ModKick
                | MessageType::ModBan
                | MessageType::ModUnban
                | MessageType::ModGetBanList),
            ) => {
                if !self.may_moderate(peer) {
                    return self.reply(peer, MessageType::ModPermissionDenied);
                }
                match request {
                    MessageType::ModUnban => self.unban(peer, packet),
                    MessageType::ModGetBanList => {
                        let bans = self.shared.state.lock().bans.clone();
                        let list =
                            Packet::new(MessageType::ModBanListResponse).with(&bans.usernames).with(&bans.addresses);
                        self.send_to(&[peer], &list);
                    }
                    _ => self.remove(peer, packet, request == MessageType::ModBan),
                }
            }
            _ => {}
        }
    }

    /// Checks who wants to come in, and gives him a MAC address for as long as he stays.
    fn join(&mut self, peer: PeerID, mut packet: Packet) {
        let nickname: String = packet.get();
        let console_id_hash: String = packet.get();
        let preferred_mac: MacAddress = packet.get();
        let version: u32 = packet.get();
        let password: String = packet.get();
        let token: String = packet.get();

        let (verify_uid, is_host) = {
            let state = self.shared.state.lock();
            let taken = |by: &dyn Fn(&Seat) -> bool| state.seats.iter().any(by);
            if taken(&|seat| seat.peer == peer) {
                // One connection could take all places, of which only one would become free again.
                log::warn!("{nickname} is in the room already");
                return;
            }
            let refusal = if state.seats.len() >= state.info.member_slots as usize {
                Some(Packet::new(MessageType::RoomIsFull))
            } else if password != self.shared.password {
                Some(Packet::new(MessageType::WrongPassword))
            } else if !is_nickname(&nickname) || taken(&|seat| seat.member.nickname == nickname) {
                Some(Packet::new(MessageType::NameCollision))
            } else if preferred_mac != NO_PREFERRED_MAC && taken(&|seat| seat.member.mac == preferred_mac) {
                Some(Packet::new(MessageType::MacCollision))
            } else if taken(&|seat| seat.console_id_hash == console_id_hash) {
                Some(Packet::new(MessageType::ConsoleIdCollision))
            } else if version != NETWORK_VERSION {
                Some(Packet::new(MessageType::VersionMismatch).with(&NETWORK_VERSION))
            } else {
                None
            };
            let verify_uid = state.verify_uid.clone();
            let is_host = nickname == state.info.host_username;
            drop(state);
            if let Some(refusal) = refusal {
                return self.send_to(&[peer], &refusal);
            }
            (verify_uid, is_host)
        };

        let mut user = self.verify.as_mut().map_or_else(UserData::default, |verify| verify.load(&verify_uid, &token));
        if is_host {
            user.moderator = true;
            log::info!("User {nickname} is a moderator");
        }

        let ip = self.host.ip(peer);
        let (banned, mac) = {
            let state = self.shared.state.lock();
            let banned = (!user.username.is_empty() && state.bans.usernames.contains(&user.username))
                || state.bans.addresses.contains(&ip);
            let mac = if preferred_mac == NO_PREFERRED_MAC { free_mac(&state.seats) } else { preferred_mac };
            (banned, mac)
        };
        if banned {
            return self.reply(peer, MessageType::HostBanned);
        }

        self.announce(StatusType::MemberJoin, &nickname, &user.username, &ip);
        self.shared.state.lock().seats.push(Seat {
            member: Member {
                nickname,
                username: user.username,
                display_name: user.display_name,
                avatar_url: user.avatar_url,
                game: GameInfo::default(),
                mac,
            },
            console_id_hash,
            moderator: user.moderator,
            peer,
        });
        // In this order: when he hears that he is in, he has to know the members.
        self.broadcast_info();
        let success = if self.may_moderate(peer) { MessageType::JoinSuccessAsMod } else { MessageType::JoinSuccess };
        self.send_to(&[peer], &Packet::new(success).with(&mac));
    }

    fn may_moderate(&self, peer: PeerID) -> bool {
        let state = self.shared.state.lock();
        let host = &state.info.host_username;
        state
            .seats
            .iter()
            .find(|seat| seat.peer == peer)
            .is_some_and(|seat| seat.moderator || (!host.is_empty() && seat.member.username == *host))
    }

    /// Kick or ban.
    fn remove(&mut self, by: PeerID, mut packet: Packet, ban: bool) {
        let nickname: String = packet.get();
        let seat = {
            let mut state = self.shared.state.lock();
            let index = state.seats.iter().position(|seat| seat.member.nickname == nickname);
            index.map(|index| state.seats.remove(index))
        };
        let Some(seat) = seat else {
            return self.reply(by, MessageType::ModNoSuchUser);
        };
        self.reply(seat.peer, if ban { MessageType::HostBanned } else { MessageType::HostKicked });
        self.host.disconnect_later(seat.peer);
        let ip = self.host.ip(seat.peer);
        let username = seat.member.username;
        if ban {
            let bans = &mut self.shared.state.lock().bans;
            add_once(&mut bans.usernames, &username);
            add_once(&mut bans.addresses, &ip);
        }
        let status = if ban { StatusType::MemberBanned } else { StatusType::MemberKicked };
        self.announce(status, &nickname, &username, &ip);
        self.broadcast_info();
    }

    fn unban(&mut self, by: PeerID, mut packet: Packet) {
        let address: String = packet.get();
        let unbanned = {
            let bans = &mut self.shared.state.lock().bans;
            // Both: a user name may look like an address.
            take_out(&mut bans.usernames, &address) | take_out(&mut bans.addresses, &address)
        };
        if unbanned {
            self.announce(StatusType::AddressUnbanned, &address, "", "");
        } else {
            self.reply(by, MessageType::ModNoSuchUser);
        }
    }

    /// Tells all members, and the log.
    fn announce(&mut self, status: StatusType, nickname: &str, username: &str, ip: &str) {
        let packet = Packet::new(MessageType::StatusMessage)
            .with(&(status as u8))
            .with(&nickname.to_owned())
            .with(&username.to_owned());
        self.send_to(&self.peers(), &packet);
        let name = display_name(nickname, username);
        match status {
            StatusType::MemberJoin => log::info!("[{ip}] {name} has joined."),
            StatusType::MemberLeave => log::info!("[{ip}] {name} has left."),
            StatusType::MemberKicked => log::info!("[{ip}] {name} has been kicked."),
            StatusType::MemberBanned => log::info!("[{ip}] {name} has been banned."),
            StatusType::AddressUnbanned => log::info!("{name} has been unbanned."),
        }
    }

    /// The room and its members, to everyone who is connected.
    fn broadcast_info(&mut self) {
        let packet = {
            let state = self.shared.state.lock();
            info_packet(&state.info, state.seats.iter().map(|seat| &seat.member))
        };
        self.host.broadcast(&packet);
        self.host.flush();
    }

    /// Passes the frame on as it is, to the MAC address it is for.
    fn relay_wifi(&mut self, from: PeerID, mut packet: Packet) {
        packet.skip(2 + size_of::<MacAddress>()); // Kind, channel and sender.
        let to: MacAddress = packet.get();
        let peers: Vec<PeerID> = {
            let state = self.shared.state.lock();
            if !state.seats.iter().any(|seat| seat.peer == from) {
                return; // The C++ passes on what comes from someone who was not let in.
            }
            if to == BROADCAST_MAC {
                state.seats.iter().map(|seat| seat.peer).filter(|peer| *peer != from).collect()
            } else {
                state.seats.iter().find(|seat| seat.member.mac == to).map(|seat| seat.peer).into_iter().collect()
            }
        };
        if peers.is_empty() && to != BROADCAST_MAC {
            log::error!("Attempting to send to unknown MAC address: {to:02X?}");
        }
        self.send_to(&peers, &packet);
    }

    fn chat(&mut self, from: PeerID, mut packet: Packet) {
        // Bytes: the cut may go through a character, and other clients get what the C++ would send them.
        let mut message: Vec<u8> = packet.get();
        message.truncate(MAX_MESSAGE);
        let (sender, peers) = {
            let state = self.shared.state.lock();
            let Some(sender) = state.seats.iter().find(|seat| seat.peer == from) else {
                return;
            };
            let peers: Vec<PeerID> = state.seats.iter().map(|seat| seat.peer).filter(|peer| *peer != from).collect();
            (sender.member.clone(), peers)
        };
        let packet = Packet::new(MessageType::ChatMessage).with(&sender.nickname).with(&sender.username).with(&message);
        self.send_to(&peers, &packet);
        log::info!("{}: {}", display_name(&sender.nickname, &sender.username), String::from_utf8_lossy(&message));
    }

    fn set_game(&mut self, peer: PeerID, mut packet: Packet) {
        let game = GameInfo { name: packet.get(), id: packet.get() };
        if let Some(seat) = self.shared.state.lock().seats.iter_mut().find(|seat| seat.peer == peer) {
            let name = display_name(&seat.member.nickname, &seat.member.username);
            if game.name.is_empty() {
                log::info!("{name} is not playing");
            } else {
                log::info!("{name} is playing {}", game.name);
            }
            seat.member.game = game;
        }
        self.broadcast_info();
    }

    fn disconnected(&mut self, peer: PeerID) {
        let seat = {
            let mut state = self.shared.state.lock();
            let index = state.seats.iter().position(|seat| seat.peer == peer);
            index.map(|index| state.seats.remove(index))
        };
        if let Some(Seat { member, .. }) = seat {
            let ip = self.host.ip(peer);
            self.announce(StatusType::MemberLeave, &member.nickname, &member.username, &ip);
        }
        self.broadcast_info();
    }
}

/// `preferred_game_id` is not in it.
fn info_packet<'a>(info: &RoomInfo, members: impl ExactSizeIterator<Item = &'a Member>) -> Packet {
    let mut packet = Packet::new(MessageType::RoomInformation)
        .with(&info.name)
        .with(&info.description)
        .with(&info.member_slots)
        .with(&info.port)
        .with(&info.preferred_game)
        .with(&info.host_username)
        .with(&(members.len() as u32));
    for member in members {
        packet.put(&member.nickname);
        packet.put(&member.mac);
        packet.put(&member.game.name);
        packet.put(&member.game.id);
        packet.put(&member.username);
        packet.put(&member.display_name);
        packet.put(&member.avatar_url);
    }
    packet
}

/// Not taken, and it begins like those of Nintendo.
fn free_mac(seats: &[Seat]) -> MacAddress {
    loop {
        // Each `RandomState` hashes differently, which is random enough here.
        let [a, b, c, ..] = RandomState::new().hash_one(0).to_ne_bytes();
        let mac = [0x00, 0x1F, 0x32, a, b, c];
        if seats.iter().all(|seat| seat.member.mac != mac) {
            return mac;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_types_are_numbered_from_one() {
        assert_eq!(MessageType::of(&[]), None);
        assert_eq!(MessageType::of(&[0]), None);
        assert_eq!(MessageType::of(&[25]), None);
        for number in 1..=24 {
            assert_eq!(MessageType::of(&[number, 0]).unwrap() as u8, number);
        }
    }

    #[test]
    fn nicknames() {
        for good in ["abcd", "A b.c_d-9", "12345678901234567890"] {
            assert!(is_nickname(good), "{good}");
        }
        for bad in ["", "abc", "123456789012345678901", "abcd\n", "abcdé", "a/bcd"] {
            assert!(!is_nickname(bad), "{bad}");
        }
    }

    #[test]
    fn info_is_what_a_cpp_room_sends() {
        let info = RoomInfo {
            name: "Room".into(),
            description: "Desc".into(),
            member_slots: 3,
            port: 25302,
            preferred_game: "Game".into(),
            preferred_game_id: 77,
            host_username: "Host".into(),
        };
        let member = Member {
            nickname: "Host".into(),
            game: GameInfo { name: "Zelda".into(), id: 0x0004_0000_0003_3500 },
            mac: [0x00, 0x1F, 0x32, 0x28, 0x77, 0x98],
            ..Default::default()
        };
        // Recorded from the C++ room.
        let recorded = b"\x03\0\0\0\x04Room\0\0\0\x04Desc\0\0\0\x03\x62\xD6\0\0\0\x04Game\0\0\0\x04Host\0\0\0\x01\
            \0\0\0\x04Host\0\x1F\x32\x28\x77\x98\0\0\0\x05Zelda\0\x04\0\0\0\x03\x35\0\0\0\0\0\0\0\0\0\0\0\0\0";
        assert_eq!(info_packet(&info, [member].iter()).data, recorded);
    }

    #[test]
    fn a_taken_port_is_an_error() {
        let options = |port| RoomOptions {
            info: RoomInfo { port, ..RoomOptions::default().info },
            bind_address: "127.0.0.1".into(),
            ..Default::default()
        };
        let room = Room::create(options(0)).unwrap();
        assert_ne!(room.info().port, 0);
        assert!(Room::create(options(room.info().port)).is_err());
        room.close();
        assert!(!room.is_open());
        assert_eq!(room.info(), RoomInfo::default());
        room.close();
    }
}
