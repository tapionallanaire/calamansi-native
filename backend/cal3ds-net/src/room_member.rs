// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: Multiplayer rooms (ENet), lobby announce and web service.
//!
//! The client side: `nwm::UDS` and `dlp` send and get their Wi-Fi packets through it.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusty_enet::{EventNoRef, PeerID};

use crate::room::enet::{self, Host};
use crate::room::{
    BanList, DEFAULT_PORT, GameInfo, MacAddress, Member, MessageType, NETWORK_VERSION, NO_PREFERRED_MAC, Packet,
    RoomInfo,
};

/// For the connection and for the goodbye.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WifiPacketType {
    Beacon,
    Data,
    Authentication,
    AssociationResponse,
    Deauthentication,
    NodeMap,
}
impl WifiPacketType {
    fn from_byte(kind: u8) -> Option<Self> {
        use WifiPacketType::*;
        [Beacon, Data, Authentication, AssociationResponse, Deauthentication, NodeMap].get(usize::from(kind)).copied()
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiPacket {
    pub kind: WifiPacketType,
    pub data: Vec<u8>,
    pub from: MacAddress,
    pub to: MacAddress,
    pub channel: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MemberState {
    Uninitialized,
    Idle,
    Joining,
    Joined,
    Moderator,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MemberError {
    LostConnection,
    HostKicked,
    UnknownError,
    NameCollision,
    MacCollision,
    ConsoleIdCollision,
    WrongVersion,
    WrongPassword,
    CouldNotConnect,
    RoomIsFull,
    HostBanned,
    PermissionDenied,
    NoSuchUser,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberEvent {
    State(MemberState),
    Error(MemberError),
    Wifi(WifiPacket),
    Room(RoomInfo),
    Chat {
        nickname: String,
        username: String,
        message: String,
    },
    /// `kind` is a [`StatusType`](crate::room::StatusType).
    Status {
        kind: u8,
        nickname: String,
        username: String,
    },
    Bans(BanList),
}

#[derive(Clone, Debug, Default)]
pub struct JoinOptions {
    pub nickname: String,
    pub console_id_hash: String,
    /// This device if empty.
    pub server: String,
    /// [`DEFAULT_PORT`] if 0.
    pub port: u16,
    /// Of our own socket. Any if 0.
    pub client_port: u16,
    pub preferred_mac: Option<MacAddress>,
    pub password: String,
    pub token: String,
}

/// Lives as long as the app, like the C++ one: leaving a game does not leave the room.
pub struct RoomMember {
    shared: Arc<Shared>,
    /// Of the last room, also when that is over.
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Default)]
struct Shared {
    status: Mutex<Status>,
    view: Mutex<View>,
    /// What other threads want to send. The network thread takes it once per round.
    outbox: Mutex<Vec<Packet>>,
}

struct Status {
    state: MemberState,
    subscribers: Vec<Sender<MemberEvent>>,
}
impl Default for Status {
    fn default() -> Self {
        Self { state: MemberState::Idle, subscribers: Vec::new() }
    }
}

#[derive(Default)]
struct View {
    room: RoomInfo,
    members: Vec<Member>,
    mac: MacAddress,
    nickname: String,
    username: String,
    /// Kept without a room, so that the next one can be told.
    game: GameInfo,
}

impl MemberState {
    /// There is a network thread, or there will be at once.
    fn is_busy(self) -> bool {
        matches!(self, Self::Joining | Self::Joined | Self::Moderator)
    }
}

impl Status {
    fn emit(&mut self, event: MemberEvent) {
        self.subscribers.retain(|subscriber| subscriber.send(event.clone()).is_ok());
    }
    fn set(&mut self, state: MemberState) {
        if self.state != state {
            self.state = state;
            self.emit(MemberEvent::State(state));
        }
    }
}

impl Shared {
    fn emit(&self, event: MemberEvent) {
        self.status.lock().emit(event);
    }
    fn is_busy(&self) -> bool {
        self.status.lock().state.is_busy()
    }
    /// The room let us in. Not if `leave` was faster: the C++ then goes on, and `Leave` waits forever.
    fn joined(&self, state: MemberState) {
        let mut status = self.status.lock();
        if status.state.is_busy() {
            status.set(state);
        }
    }
    /// It is over, not because we wanted it.
    fn fail(&self, error: MemberError) {
        let mut status = self.status.lock();
        if status.state.is_busy() {
            status.set(MemberState::Idle);
            status.emit(MemberEvent::Error(error));
        }
    }
}

impl RoomMember {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { shared: Arc::default(), thread: Mutex::new(None) })
    }
    pub fn state(&self) -> MemberState {
        self.shared.status.lock().state
    }
    /// In the room. The C++ function of this name says yes while joining, too; `state` tells that apart.
    pub fn is_connected(&self) -> bool {
        matches!(self.state(), MemberState::Joined | MemberState::Moderator)
    }
    /// Only of use in a room.
    pub fn mac(&self) -> MacAddress {
        self.shared.view.lock().mac
    }
    pub fn nickname(&self) -> String {
        self.shared.view.lock().nickname.clone()
    }
    /// Of the web service, as the room confirmed it. May be empty.
    pub fn username(&self) -> String {
        self.shared.view.lock().username.clone()
    }
    pub fn members(&self) -> Vec<Member> {
        self.shared.view.lock().members.clone()
    }
    pub fn room(&self) -> RoomInfo {
        self.shared.view.lock().room.clone()
    }
    /// Returns at once; events tell how it went. A room we are in is left first, which may take five seconds.
    pub fn join(&self, options: JoinOptions) {
        let mut thread = self.thread.lock();
        self.finish(&mut thread);
        self.shared.outbox.lock().clear();
        self.shared.status.lock().set(MemberState::Joining);
        let shared = self.shared.clone();
        match std::thread::Builder::new().name("RoomMember".into()).spawn(move || run(&shared, options)) {
            Ok(started) => *thread = Some(started),
            Err(error) => {
                log::error!("Cannot join a room: {error}");
                self.shared.fail(MemberError::UnknownError);
            }
        }
    }
    /// Waits until the room has confirmed it, at most five seconds.
    pub fn leave(&self) {
        self.finish(&mut self.thread.lock());
    }
    fn finish(&self, thread: &mut Option<JoinHandle<()>>) {
        self.shared.status.lock().set(MemberState::Idle);
        if let Some(thread) = thread.take()
            && thread.join().is_err()
        {
            log::error!("The network thread of the room failed");
        }
    }

    /// Without a room it is dropped. The C++ keeps Wi-Fi and chat packets and sends them into the next room.
    fn send(&self, packet: Packet) {
        if self.shared.is_busy() {
            self.shared.outbox.lock().push(packet);
        }
    }
    pub fn send_wifi(&self, packet: &WifiPacket) {
        self.send(
            Packet::new(MessageType::WifiPacket)
                .with(&(packet.kind as u8))
                .with(&packet.channel)
                .with(&packet.from)
                .with(&packet.to)
                .with(&packet.data),
        );
    }
    pub fn send_chat(&self, message: &str) {
        self.send(Packet::new(MessageType::ChatMessage).with(&message.to_owned()));
    }
    /// Also remembered for the next room.
    pub fn send_game(&self, game: &GameInfo) {
        self.shared.view.lock().game = game.clone();
        self.send(game_packet(game));
    }
    /// `ModKick`, `ModBan`, `ModUnban` (a user name or an address), or `ModGetBanList`, which needs no name and is answered by
    /// [`MemberEvent::Bans`].
    pub fn moderate(&self, what: MessageType, nickname: &str) {
        match what {
            MessageType::ModKick | MessageType::ModBan | MessageType::ModUnban => {
                self.send(Packet::new(what).with(&nickname.to_owned()));
            }
            MessageType::ModGetBanList => self.send(Packet::new(what)),
            _ => log::error!("{what:?} is not a moderation request"),
        }
    }
    /// Events from now on, on the room's thread. Drop the receiver to stop.
    pub fn subscribe(&self) -> Receiver<MemberEvent> {
        let (sender, receiver) = channel();
        self.shared.status.lock().subscribers.push(sender);
        receiver
    }
}

impl Drop for RoomMember {
    fn drop(&mut self) {
        self.leave();
    }
}

fn game_packet(game: &GameInfo) -> Packet {
    Packet::new(MessageType::SetGameInfo).with(&game.name).with(&game.id)
}

/// The network thread, from the connection to the goodbye.
fn run(shared: &Shared, options: JoinOptions) {
    let (mut host, server) = match connect(shared, &options) {
        Ok(connection) => connection,
        Err(error) => return shared.fail(error),
    };
    let request = Packet::new(MessageType::JoinRequest)
        .with(&options.nickname)
        .with(&options.console_id_hash)
        .with(&options.preferred_mac.unwrap_or(NO_PREFERRED_MAC))
        .with(&NETWORK_VERSION)
        .with(&options.password)
        .with(&options.token);
    let game = {
        let mut view = shared.view.lock();
        view.nickname = options.nickname;
        view.game.clone()
    };
    host.send(server, &request);
    host.send(server, &game_packet(&game));
    host.flush();

    let mut is_gone = false;
    while shared.is_busy() {
        match host.service(enet::ROUND) {
            Some(EventNoRef::Receive { packet, .. }) => receive(shared, packet.data()),
            // The C++ looks at it only in a room, and joins forever if the room goes away before it answers.
            Some(EventNoRef::Disconnect { .. }) => {
                is_gone = true;
                shared.fail(MemberError::LostConnection);
            }
            Some(EventNoRef::Connect { .. }) => {
                log::error!("Received unexpected connect event while already connected")
            }
            None => {}
        }
        for packet in std::mem::take(&mut *shared.outbox.lock()) {
            host.send(server, &packet);
        }
        host.flush();
    }

    {
        let mut view = shared.view.lock();
        view.members.clear();
        view.room.member_slots = 0;
        view.room.name.clear();
    }
    if is_gone {
        return; // Nobody answers a goodbye any more. The C++ waits for it, and so would the next `join`.
    }
    host.disconnect(server);
    let deadline = Instant::now() + CONNECTION_TIMEOUT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Some(EventNoRef::Disconnect { .. }) = host.service(left) {
            break;
        }
    }
}

fn connect(shared: &Shared, options: &JoinOptions) -> Result<(Host, PeerID), MemberError> {
    let server = if options.server.is_empty() { "127.0.0.1" } else { &options.server };
    let port = if options.port == 0 { DEFAULT_PORT } else { options.port };
    let address = enet::resolve(server, port).ok_or(MemberError::CouldNotConnect)?;
    let any = std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, options.client_port);
    let unknown = |error| {
        log::error!("Could not create client: {error}");
        MemberError::UnknownError
    };
    let mut host = Host::new(any, 1).map_err(unknown)?;
    let server = host.connect(address).map_err(unknown)?;
    let deadline = Instant::now() + CONNECTION_TIMEOUT;
    while shared.is_busy() && Instant::now() < deadline {
        match host.service(enet::ROUND) {
            Some(EventNoRef::Connect { .. }) => return Ok((host, server)),
            Some(_) => break,
            None => {}
        }
    }
    host.disconnect(server);
    Err(MemberError::CouldNotConnect)
}

fn receive(shared: &Shared, data: &[u8]) {
    let mut packet = Packet::after_type(data);
    match MessageType::of(data) {
        Some(MessageType::WifiPacket) => {
            let kind = packet.get();
            let (channel, from, to, data) = (packet.get(), packet.get(), packet.get(), packet.get());
            match WifiPacketType::from_byte(kind) {
                Some(kind) => shared.emit(MemberEvent::Wifi(WifiPacket { kind, data, from, to, channel })),
                None => log::debug!("Wi-Fi packet of unknown type {kind}"),
            }
        }
        Some(MessageType::ChatMessage) => {
            let (nickname, username, mut message): (_, _, String) = (packet.get(), packet.get(), packet.get());
            message.truncate(message.find('\0').unwrap_or(message.len()));
            shared.emit(MemberEvent::Chat { nickname, username, message });
        }
        Some(MessageType::StatusMessage) => {
            shared.emit(MemberEvent::Status { kind: packet.get(), nickname: packet.get(), username: packet.get() });
        }
        Some(MessageType::RoomInformation) => room_information(shared, packet),
        Some(message @ (MessageType::JoinSuccess | MessageType::JoinSuccessAsMod)) => {
            {
                let mut view = shared.view.lock();
                if view.members.is_empty() {
                    log::error!("We have not yet received member information.");
                }
                view.mac = packet.get();
            }
            let moderator = message == MessageType::JoinSuccessAsMod;
            shared.joined(if moderator { MemberState::Moderator } else { MemberState::Joined });
        }
        Some(MessageType::ModBanListResponse) => {
            shared.emit(MemberEvent::Bans(BanList { usernames: packet.get(), addresses: packet.get() }));
        }
        Some(MessageType::RoomIsFull) => shared.fail(MemberError::RoomIsFull),
        Some(MessageType::NameCollision) => shared.fail(MemberError::NameCollision),
        Some(MessageType::MacCollision) => shared.fail(MemberError::MacCollision),
        Some(MessageType::ConsoleIdCollision) => shared.fail(MemberError::ConsoleIdCollision),
        Some(MessageType::VersionMismatch) => shared.fail(MemberError::WrongVersion),
        Some(MessageType::WrongPassword) => shared.fail(MemberError::WrongPassword),
        Some(MessageType::CloseRoom) => shared.fail(MemberError::LostConnection),
        Some(MessageType::HostKicked) => shared.fail(MemberError::HostKicked),
        Some(MessageType::HostBanned) => shared.fail(MemberError::HostBanned),
        Some(MessageType::ModPermissionDenied) => shared.emit(MemberEvent::Error(MemberError::PermissionDenied)),
        Some(MessageType::ModNoSuchUser) => shared.emit(MemberEvent::Error(MemberError::NoSuchUser)),
        _ => {}
    }
}

fn room_information(shared: &Shared, mut packet: Packet) {
    let room = RoomInfo {
        name: packet.get(),
        description: packet.get(),
        member_slots: packet.get(),
        port: packet.get(),
        preferred_game: packet.get(),
        preferred_game_id: 0, // Not sent.
        host_username: packet.get(),
    };
    let mut members = Vec::new();
    for _ in 0..packet.get::<u32>() {
        let member = Member {
            nickname: packet.get(),
            mac: packet.get(),
            game: GameInfo { name: packet.get(), id: packet.get() },
            username: packet.get(),
            display_name: packet.get(),
            avatar_url: packet.get(),
        };
        // The number is not to be trusted: the C++ makes room for that many.
        if !packet.is_valid() {
            log::warn!("The list of the members ends too early");
            break;
        }
        members.push(member);
    }
    {
        let mut view = shared.view.lock();
        if let Some(me) = members.iter().find(|member| member.nickname == view.nickname) {
            view.username = me.username.clone();
        }
        view.room = room.clone();
        view.members = members;
    }
    shared.emit(MemberEvent::Room(room));
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;

    use super::*;
    use crate::room::{BROADCAST_MAC, MAX_MESSAGE, Room, RoomOptions, StatusType, UserData, VerifyUser};

    /// Says who someone is by his token, which is his user name.
    struct Names;
    impl VerifyUser for Names {
        fn load(&mut self, verify_uid: &str, token: &str) -> UserData {
            assert_eq!(verify_uid, "uid");
            UserData { username: token.into(), moderator: token == "mod", ..Default::default() }
        }
    }

    fn room(member_slots: u32) -> Arc<Room> {
        let room = Room::create(RoomOptions {
            info: RoomInfo { name: "Room".into(), member_slots, host_username: "Host".into(), ..Default::default() },
            bind_address: "127.0.0.1".into(),
            password: "secret".into(),
            verify: Some(Box::new(Names)),
            ..Default::default()
        })
        .unwrap();
        room.set_verify_uid("uid");
        room
    }

    struct Player(Arc<RoomMember>, Receiver<MemberEvent>);

    impl Player {
        fn options(room: &Room, nickname: &str) -> JoinOptions {
            JoinOptions {
                nickname: nickname.into(),
                console_id_hash: format!("hash of {nickname}"),
                port: room.info().port,
                password: "secret".into(),
                ..Default::default()
            }
        }
        fn new(options: JoinOptions) -> Self {
            let member = RoomMember::new();
            let events = member.subscribe();
            member.join(options);
            Self(member, events)
        }
        fn joined(room: &Room, nickname: &str) -> Self {
            let player = Self::new(Self::options(room, nickname));
            player.find(|event| (*event == MemberEvent::State(MemberState::Joined)).then_some(()));
            player
        }
        fn host(room: &Room) -> Self {
            let player = Self::new(Self::options(room, "Host"));
            player.find(|event| (*event == MemberEvent::State(MemberState::Moderator)).then_some(()));
            player
        }
        fn find<T>(&self, wanted: impl Fn(&MemberEvent) -> Option<T>) -> T {
            loop {
                let event = self.1.recv_timeout(Duration::from_secs(20)).expect("the event comes");
                if let Some(found) = wanted(&event) {
                    return found;
                }
            }
        }
        fn error(&self) -> MemberError {
            self.find(|event| if let MemberEvent::Error(error) = event { Some(*error) } else { None })
        }
        fn status(&self, wanted: StatusType) -> String {
            self.find(|event| match event {
                MemberEvent::Status { kind, nickname, .. } if *kind == wanted as u8 => Some(nickname.clone()),
                _ => None,
            })
        }
        fn wifi(&self) -> WifiPacket {
            self.find(|event| if let MemberEvent::Wifi(packet) = event { Some(packet.clone()) } else { None })
        }
    }

    #[test]
    fn frames_go_to_their_receiver() {
        let room = room(4);
        let [a, b, c] = ["Anna", "Bobby", "Cleo"].map(|name| Player::joined(&room, name));
        assert_eq!(a.0.mac()[..3], [0x00, 0x1F, 0x32]);
        let frame = |to, length| WifiPacket {
            kind: WifiPacketType::Authentication,
            data: (0..length).map(|i| i as u8).collect(),
            from: a.0.mac(),
            to,
            channel: 11,
        };
        // Longer than a datagram.
        a.0.send_wifi(&frame(c.0.mac(), 5000));
        a.0.send_wifi(&frame([1; 6], 1));
        a.0.send_wifi(&frame(BROADCAST_MAC, 3));
        assert_eq!(c.wifi(), frame(c.0.mac(), 5000));
        assert_eq!(c.wifi(), frame(BROADCAST_MAC, 3));
        assert_eq!(b.wifi(), frame(BROADCAST_MAC, 3));
        // Not to the sender: the next that he gets is this.
        b.0.send_wifi(&frame(a.0.mac(), 9));
        assert_eq!(a.wifi().data.len(), 9);
    }

    #[test]
    fn games_and_chat() {
        let room = room(4);
        let game = GameInfo { name: "Zelda".into(), id: 0x0004_0000_0003_3500 };
        let anna = RoomMember::new();
        let events = anna.subscribe();
        anna.send_chat("lost");
        anna.send_game(&game); // Before there is a room.
        anna.join(JoinOptions { token: "anna@web".into(), ..Player::options(&room, "Anna") });
        let anna = Player(anna, events);
        anna.find(|_| anna.0.members().first().is_some_and(|member| member.game == game).then_some(()));
        assert_eq!(anna.0.username(), "anna@web");
        assert_eq!(anna.0.room().name, "Room");
        let bobby = Player::joined(&room, "Bobby");
        assert_eq!(anna.status(StatusType::MemberJoin), "Bobby");
        assert_eq!(room.members(), bobby.0.members());

        anna.0.send_chat("hej\0hidden");
        // The cut goes through the last character.
        anna.0.send_chat(&format!("{}é", "x".repeat(MAX_MESSAGE - 1)));
        let chat = || {
            bobby.find(|event| match event {
                MemberEvent::Chat { nickname, username, message } => {
                    assert_eq!((nickname.as_str(), username.as_str()), ("Anna", "anna@web"));
                    Some(message.clone())
                }
                _ => None,
            })
        };
        assert_eq!(chat(), "hej");
        assert_eq!(chat(), format!("{}\u{FFFD}", "x".repeat(MAX_MESSAGE - 1)));

        bobby.0.leave();
        assert_eq!(bobby.0.state(), MemberState::Idle);
        assert!(bobby.0.members().is_empty());
        assert_eq!(anna.status(StatusType::MemberLeave), "Bobby");
    }

    #[test]
    fn who_does_not_get_in() {
        let room = room(2);
        let anna = Player::joined(&room, "Anna");
        let refused = |change: &dyn Fn(&mut JoinOptions)| {
            let mut options = Player::options(&room, "Bobby");
            change(&mut options);
            let player = Player::new(options);
            let error = player.error();
            assert_eq!(player.0.state(), MemberState::Idle);
            error
        };
        assert_eq!(refused(&|options| options.password.clear()), MemberError::WrongPassword);
        assert_eq!(refused(&|options| options.nickname = "Anna".into()), MemberError::NameCollision);
        assert_eq!(refused(&|options| options.nickname = "Bob".into()), MemberError::NameCollision);
        assert_eq!(refused(&|options| options.preferred_mac = Some(anna.0.mac())), MemberError::MacCollision);
        assert_eq!(
            refused(&|options| options.console_id_hash = "hash of Anna".into()),
            MemberError::ConsoleIdCollision
        );
        let bobby = Player::new(JoinOptions { preferred_mac: Some([7; 6]), ..Player::options(&room, "Bobby") });
        bobby.find(|event| (*event == MemberEvent::State(MemberState::Joined)).then_some(()));
        assert_eq!(bobby.0.mac(), [7; 6]);
        // Before all else, even the password.
        assert_eq!(
            refused(&|options| (options.password.clear(), options.nickname = "Cleo".into()).1),
            MemberError::RoomIsFull
        );
        assert_eq!(room.members().len(), 2);
    }

    #[test]
    fn moderation() {
        let room = room(4);
        let host = Player::host(&room);
        let mallory = Player::new(JoinOptions { token: "mallory".into(), ..Player::options(&room, "Mallory") });
        host.status(StatusType::MemberJoin);
        mallory.0.moderate(MessageType::ModKick, "Host");
        assert_eq!(mallory.error(), MemberError::PermissionDenied);
        host.0.moderate(MessageType::ModKick, "Nobody");
        assert_eq!(host.error(), MemberError::NoSuchUser);

        host.0.moderate(MessageType::ModKick, "Mallory");
        assert_eq!(mallory.error(), MemberError::HostKicked);
        assert_eq!(host.status(StatusType::MemberKicked), "Mallory");
        assert_eq!(room.bans(), BanList::default());

        let options = JoinOptions { token: "mallory".into(), ..Player::options(&room, "Mallory") };
        mallory.0.join(options.clone());
        host.status(StatusType::MemberJoin);
        host.0.moderate(MessageType::ModBan, "Mallory");
        assert_eq!(mallory.error(), MemberError::HostBanned);
        host.0.moderate(MessageType::ModGetBanList, "");
        let bans = host.find(|event| if let MemberEvent::Bans(bans) = event { Some(bans.clone()) } else { None });
        assert_eq!(bans, BanList { usernames: vec!["mallory".into()], addresses: vec!["127.0.0.1".into()] });
        assert_eq!(bans, room.bans());

        // The name alone is enough.
        host.0.moderate(MessageType::ModUnban, "127.0.0.1");
        assert_eq!(host.status(StatusType::AddressUnbanned), "127.0.0.1");
        mallory.0.join(options.clone());
        assert_eq!(mallory.error(), MemberError::HostBanned);
        host.0.moderate(MessageType::ModUnban, "mallory");
        host.status(StatusType::AddressUnbanned);
        mallory.0.join(options);
        mallory.find(|event| (*event == MemberEvent::State(MemberState::Joined)).then_some(()));

        // A moderator by his token.
        let moderator = Player::new(JoinOptions { token: "mod".into(), ..Player::options(&room, "Someone") });
        moderator.find(|event| (*event == MemberEvent::State(MemberState::Moderator)).then_some(()));
    }

    #[test]
    fn a_room_that_closes_tells_its_members() {
        let room = room(4);
        let anna = Player::joined(&room, "Anna");
        room.close();
        assert_eq!(anna.error(), MemberError::LostConnection);
        assert_eq!(anna.0.state(), MemberState::Idle);
        let started = Instant::now();
        anna.0.leave();
        assert!(started.elapsed() < CONNECTION_TIMEOUT / 2, "the room answers the goodbye");
    }

    #[test]
    fn a_room_that_hangs_up_is_not_waited_for() {
        let mut room = Host::new("127.0.0.1:0".parse().unwrap(), 1).unwrap();
        let player = Player::new(JoinOptions { port: room.port(), ..Default::default() });
        // It hangs up instead of an answer.
        while player.0.state() == MemberState::Joining {
            if let Some(EventNoRef::Receive { peer, .. }) = room.service(enet::ROUND) {
                room.disconnect(peer);
            }
        }
        assert_eq!(player.error(), MemberError::LostConnection);
        let started = Instant::now();
        player.0.leave();
        assert!(started.elapsed() < CONNECTION_TIMEOUT / 2);
    }

    #[test]
    fn joining_can_be_given_up() {
        // Takes the packets and says nothing.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let options = JoinOptions { port: silent.local_addr().unwrap().port(), ..Default::default() };
        let player = Player::new(options.clone());
        assert_eq!(player.0.state(), MemberState::Joining);
        assert!(!player.0.is_connected());
        let started = Instant::now();
        player.0.leave();
        assert!(started.elapsed() < CONNECTION_TIMEOUT / 2);
        // No error: we wanted it.
        let events: Vec<_> = player.1.try_iter().collect();
        assert_eq!(events, [MemberState::Joining, MemberState::Idle].map(MemberEvent::State));

        player.0.join(options);
        assert_eq!(player.error(), MemberError::CouldNotConnect);
        player.0.join(JoinOptions { server: "no such host.invalid".into(), ..Default::default() });
        assert_eq!(player.error(), MemberError::CouldNotConnect);
    }

    /// A connection that is not a [`RoomMember`]: it sends what it likes.
    fn raw(port: u16, messages: &[Packet], answers: usize) -> Vec<Vec<u8>> {
        let mut host = Host::new("127.0.0.1:0".parse().unwrap(), 1).unwrap();
        let server = host.connect(std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while received.len() < answers && Instant::now() < deadline {
            match host.service(enet::ROUND) {
                Some(EventNoRef::Connect { .. }) => messages.iter().for_each(|message| host.send(server, message)),
                Some(EventNoRef::Receive { packet, .. }) => received.push(packet.data().to_vec()),
                _ => {}
            }
        }
        received
    }

    #[test]
    fn a_room_reads_what_a_cpp_member_sends_and_survives_the_rest() {
        let room = room(4);
        let packet = |data: &[u8]| Packet::after_type(data);
        // Recorded from the C++ member.
        let join = b"\x01\0\0\0\x04Host\0\0\0\x09hash-Host\xFF\xFF\xFF\xFF\xFF\xFF\0\0\0\x04\0\0\0\x06secret\0\0\0\0";
        let game = b"\x04\0\0\0\x05Zelda\0\x04\0\0\0\x03\x35\0";
        let answers = raw(room.info().port, &[packet(join), packet(game), packet(join), packet(b"\x14")], 4);
        let types: Vec<u8> = answers.iter().map(|answer| answer[0]).collect();
        assert_eq!(types, [3, 24, 3, 21], "the second request to join is not answered");
        assert_eq!(answers[1][1..], room.members().first().map_or([0; 6], |member| member.mac));

        // An old version, a list that is too short, nothing at all, and lengths without data.
        let mut old = join.to_vec();
        let version = old.len() - 4 - 10 - 1;
        old[version] = 3;
        old[5..9].copy_from_slice(b"Oldy");
        old[13] = b'H';
        let noise = [&b"\x01"[..], b"", b"\x05", b"\x06\xFF\xFF\xFF\xFF", b"\x63", &old];
        let answers = raw(room.info().port, &noise.map(packet), 2);
        assert_eq!(answers, [vec![10], vec![9, 0, 0, 0, 4]]);
        assert!(room.is_open());
    }

    #[test]
    fn a_member_does_not_believe_the_room() {
        let shared = Shared::default();
        let (sender, events) = channel();
        shared.status.lock().subscribers.push(sender);
        let info = b"\x03\0\0\0\x01R\0\0\0\0\0\0\0\x02\0\x05\0\0\0\0\0\0\0\0\xFF\xFF\xFF\xFF";
        receive(&shared, info);
        assert_eq!(shared.view.lock().room.port, 5);
        assert!(shared.view.lock().members.is_empty());
        assert!(matches!(events.try_recv(), Ok(MemberEvent::Room(_))));
        for message in [&b""[..], b"\x05\x06", b"\x63"] {
            receive(&shared, message);
        }
        assert!(events.try_recv().is_err());
        // We have left already.
        receive(&shared, b"\x02\x01\x02\x03\x04\x05\x06");
        assert_eq!(shared.status.lock().state, MemberState::Idle);
    }
}
