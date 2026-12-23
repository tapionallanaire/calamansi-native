// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/android/app/src/main/jni/multiplayer.cpp. Copyright Citra / Azahar Emulator Project
// contributors, Mandarine Project.
//! Unit `rf-delta-jni-session`: the room of the user. It stays when a title ends.

use cal3ds_net::room::{BanList, MessageType, Room, RoomInfo, RoomOptions};
use cal3ds_net::room_member::{JoinOptions, MemberError, MemberEvent, MemberState, RoomMember};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::thread::sleep;
use std::time::Duration;

/// The app knows these by their numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[expect(dead_code, reason = "the numbers of all are the app's; some are never sent")]
pub enum NetPlayStatus {
    NoError,
    NetworkError,
    LostConnection,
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
    AlreadyInRoom,
    CreateRoomError,
    HostKicked,
    UnknownError,
    RoomUninitialized,
    RoomIdle,
    RoomJoining,
    RoomJoined,
    RoomModerator,
    MemberJoin,
    MemberLeave,
    MemberKicked,
    MemberBanned,
    AddressUnbanned,
    ChatMessage,
}
use NetPlayStatus::*;

pub struct Rooms {
    pub member: Arc<RoomMember>,
    /// The one of this device.
    own: Mutex<Option<Arc<Room>>>,
    events: Mutex<Receiver<MemberEvent>>,
}

const MOST_MEMBERS: u32 = 16;
const STEP: Duration = Duration::from_millis(100);

impl Rooms {
    pub fn new() -> Self {
        let member = RoomMember::new();
        let events = Mutex::new(member.subscribe());
        Self { member, own: Mutex::default(), events }
    }
    fn is_busy(&self) -> bool {
        self.member.state() == MemberState::Joining || self.member.is_connected()
    }

    /// Opens a room here and joins it, which takes up to 600 ms.
    pub fn create(&self, info: RoomInfo, join: JoinOptions) -> NetPlayStatus {
        if self.is_busy() {
            return AlreadyInRoom;
        }
        // The slot is held until the end, so that two of these do not open two rooms.
        let mut own = self.own.lock();
        if !(3..=20).contains(&info.name.len()) || own.as_ref().is_some_and(|room| room.is_open()) {
            return CreateRoomError;
        }
        let info = RoomInfo { member_slots: info.member_slots.min(MOST_MEMBERS), ..info };
        let options = RoomOptions {
            info,
            bind_address: join.server.clone(),
            password: join.password.clone(),
            verify: None,
            bans: BanList::default(),
        };
        let room = match Room::create(options) {
            Ok(room) => own.insert(room).clone(),
            Err(error) => {
                log::error!(target: "Network", "Could not open a room: {error}");
                return CreateRoomError;
            }
        };
        // Not before it is there.
        sleep(STEP);
        self.member.join(join);
        for _ in 0..5 {
            sleep(STEP);
            if self.member.is_connected() {
                return NoError;
            }
        }
        room.close();
        *own = None;
        CreateRoomError
    }
    /// Waits half a second for the answer. One that comes later is an event.
    pub fn join(&self, options: JoinOptions) -> NetPlayStatus {
        if self.is_busy() {
            return AlreadyInRoom;
        }
        self.member.join(options);
        sleep(5 * STEP);
        match self.member.state() {
            MemberState::Joined | MemberState::Moderator => NoError,
            // As the C++ has it. A room with another password says so itself, by an event.
            MemberState::Joining => WrongPassword,
            _ => CouldNotConnect,
        }
    }
    /// Closes our own room, too.
    pub fn leave(&self) {
        self.member.leave();
        // The chat goes with it.
        self.events.lock().try_iter().for_each(drop);
        if let Some(room) = self.own.lock().take() {
            room.close();
        }
    }

    pub fn send_chat(&self, message: &str) {
        if self.member.is_connected() {
            self.member.send_chat(message);
        }
    }
    /// `ModKick` or `ModBan`, for one who is here, or `ModUnban`.
    pub fn moderate(&self, what: MessageType, name: &str) {
        let is_here = || self.member.members().iter().any(|member| member.nickname == name);
        if what == MessageType::ModUnban || is_here() {
            self.member.moderate(what, name);
        }
    }

    pub fn is_hosted(&self) -> bool {
        self.own.lock().as_ref().is_some_and(|room| room.is_open())
    }
    /// User names, then addresses. Only of our own room.
    pub fn bans(&self) -> Vec<String> {
        let bans = self.own.lock().as_ref().map(|room| room.bans()).unwrap_or_default();
        [bans.usernames, bans.addresses].concat()
    }

    /// What the app has to tell the user: one at a time, with a name or a line of the chat.
    pub fn next_message(&self) -> Option<(NetPlayStatus, String)> {
        self.events.lock().try_iter().find_map(message)
    }
}

fn message(event: MemberEvent) -> Option<(NetPlayStatus, String)> {
    let status = match event {
        MemberEvent::State(MemberState::Joined) => RoomJoined,
        MemberEvent::State(MemberState::Moderator) => RoomModerator,
        MemberEvent::Error(error) => match error {
            MemberError::LostConnection => LostConnection,
            MemberError::HostKicked => HostKicked,
            MemberError::UnknownError => UnknownError,
            MemberError::NameCollision => NameCollision,
            MemberError::MacCollision => MacCollision,
            MemberError::ConsoleIdCollision => ConsoleIdCollision,
            MemberError::WrongVersion => WrongVersion,
            MemberError::WrongPassword => WrongPassword,
            MemberError::CouldNotConnect => CouldNotConnect,
            MemberError::RoomIsFull => RoomIsFull,
            MemberError::HostBanned => HostBanned,
            MemberError::PermissionDenied => PermissionDenied,
            MemberError::NoSuchUser => NoSuchUser,
        },
        MemberEvent::Status { kind, nickname, .. } => {
            let kinds = [MemberJoin, MemberLeave, MemberKicked, MemberBanned, AddressUnbanned];
            let status = usize::from(kind).checked_sub(1).and_then(|kind| kinds.get(kind));
            return Some((status.copied().unwrap_or(NoError), nickname));
        }
        MemberEvent::Chat { nickname, message, .. } => return Some((ChatMessage, format!("{nickname}: {message}"))),
        MemberEvent::State(_) | MemberEvent::Wifi(_) | MemberEvent::Room(_) | MemberEvent::Bans(_) => return None,
    };
    Some((status, String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Waits for one of these, and gives all that came before it as well.
    fn until(rooms: &Rooms, status: NetPlayStatus) -> Vec<(NetPlayStatus, String)> {
        let (mut all, start) = (Vec::new(), Instant::now());
        while all.last().is_none_or(|(last, _)| *last != status) {
            assert!(start.elapsed() < Duration::from_secs(10), "no {status:?} after {all:?}");
            match rooms.next_message() {
                Some(message) => all.push(message),
                None => sleep(Duration::from_millis(5)),
            }
        }
        all
    }
    fn options(nickname: &str, port: u16, password: &str) -> JoinOptions {
        JoinOptions {
            nickname: nickname.into(),
            console_id_hash: format!("{nickname}'s console"),
            server: "127.0.0.1".into(),
            port,
            password: password.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_room_of_our_own() {
        // Another test, or another run of this one, may have a port of its own.
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (host, guest) = (Rooms::new(), Rooms::new());
        let info = |name: &str| RoomInfo { name: name.into(), member_slots: 99, port, ..Default::default() };
        for name in ["ab", "a name that is too long"] {
            assert_eq!(host.create(info(name), options("host", port, "pw")), CreateRoomError);
        }
        assert!(!host.is_hosted());
        assert_eq!(guest.join(options("guest", port, "pw")), WrongPassword, "nobody answers yet, as in the C++");
        guest.leave();

        assert_eq!(host.create(info("a room"), options("host", port, "pw")), NoError);
        assert!(host.is_hosted() && host.member.is_connected());
        assert_eq!(host.create(info("a room"), options("host", port, "pw")), AlreadyInRoom);
        assert_eq!(host.join(options("host", port, "pw")), AlreadyInRoom);
        until(&host, RoomJoined);

        assert_eq!(guest.join(options("guest", port, "no")), CouldNotConnect);
        assert_eq!(until(&guest, WrongPassword), [(WrongPassword, String::new())]);
        assert_eq!(guest.join(options("guest", port, "pw")), NoError);
        until(&guest, RoomJoined);
        assert_eq!(until(&host, MemberJoin).last().unwrap().1, "guest");
        assert_eq!((guest.member.room().name.as_str(), guest.member.room().member_slots), ("a room", 16));
        assert!(!guest.is_hosted());

        guest.send_chat("hello");
        assert_eq!(until(&host, ChatMessage).last().unwrap().1, "guest: hello");
        // Without rights, and one who is not there.
        guest.moderate(MessageType::ModKick, "nobody");
        guest.moderate(MessageType::ModKick, "host");
        until(&guest, PermissionDenied);
        assert!(guest.next_message().is_none() && host.bans().is_empty());

        guest.leave();
        assert_eq!(until(&host, MemberLeave).last().unwrap().1, "guest");
        guest.send_chat("nobody hears this");
        host.leave();
        assert!(!host.is_hosted() && !host.member.is_connected());
        assert!(host.next_message().is_none());
        // The port is free again.
        assert_eq!(host.create(info("a room"), options("host", port, "")), NoError);
        host.leave();
    }

    #[test]
    fn numbers_of_the_app() {
        let numbers =
            [NoError, AlreadyInRoom, UnknownError, RoomJoined, MemberJoin, ChatMessage].map(|status| status as u8);
        assert_eq!(numbers, [0, 13, 16, 20, 22, 27]);
        let status = |kind| message(MemberEvent::Status { kind, nickname: "a".into(), username: "b".into() });
        assert_eq!(status(5), Some((AddressUnbanned, "a".into())));
        assert_eq!((status(0), status(6)), (Some((NoError, "a".into())), Some((NoError, "a".into()))));
        assert_eq!(message(MemberEvent::State(MemberState::Joining)), None);
    }
}
