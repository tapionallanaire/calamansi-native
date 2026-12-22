// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: Multiplayer rooms (ENet), lobby announce and web service.
//!
//! The client side: `nwm::UDS` and `dlp` send and get their Wi-Fi packets through it.

use crate::room::{BanList, GameInfo, MacAddress, Member, MessageType, RoomInfo};
use std::sync::Arc;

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
    Chat { nickname: String, username: String, message: String },
    Status { kind: u8, nickname: String, username: String },
    Bans(BanList),
}

#[derive(Clone, Debug, Default)]
pub struct JoinOptions {
    pub nickname: String,
    pub console_id_hash: String,
    pub server: String,
    pub port: u16,
    pub client_port: u16,
    pub preferred_mac: Option<MacAddress>,
    pub password: String,
    pub token: String,
}

/// Lives as long as the app, like the C++ one: leaving a game does not leave the room.
pub struct RoomMember {
    _private: (),
}
impl RoomMember {
    pub fn new() -> Arc<Self> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn state(&self) -> MemberState {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn is_connected(&self) -> bool {
        matches!(self.state(), MemberState::Joined | MemberState::Moderator)
    }
    pub fn mac(&self) -> MacAddress {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn members(&self) -> Vec<Member> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn room(&self) -> RoomInfo {
        todo!("applets-misc-multiplayer-rooms")
    }
    /// Returns at once; events tell how it went.
    pub fn join(&self, options: JoinOptions) {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn leave(&self) {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn send_wifi(&self, packet: &WifiPacket) {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn send_chat(&self, message: &str) {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn send_game(&self, game: &GameInfo) {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn moderate(&self, what: MessageType, nickname: &str) {
        todo!("applets-misc-multiplayer-rooms")
    }
    /// Events from now on, on the room's thread. Drop the receiver to stop.
    pub fn subscribe(&self) -> std::sync::mpsc::Receiver<MemberEvent> {
        todo!("applets-misc-multiplayer-rooms")
    }
}
