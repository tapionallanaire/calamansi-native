// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: Multiplayer rooms (ENet), lobby announce and web service.
//!
//! The room server, its packets, and what a room is announced with. The wire format is Citra's room
//! protocol version 4 over ENet, so rooms of other builds stay reachable.

use std::sync::Arc;

pub const NETWORK_VERSION: u32 = 4;
pub const DEFAULT_PORT: u16 = 24872;
pub const MAX_CONNECTIONS: u32 = 254;
pub const MAX_MESSAGE: usize = 500;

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

/// Big-endian fields, strings and lists with a 32-bit length.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    read: usize,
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

#[derive(Default)]
pub struct RoomOptions {
    pub info: RoomInfo,
    pub bind_address: String,
    pub password: String,
    pub verify: Option<Box<dyn VerifyUser>>,
    pub bans: BanList,
}

/// Runs on its own thread until dropped.
pub struct Room {
    _private: (),
}
impl Room {
    pub fn create(options: RoomOptions) -> std::io::Result<Arc<Self>> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn info(&self) -> RoomInfo {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn members(&self) -> Vec<Member> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn has_password(&self) -> bool {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn bans(&self) -> BanList {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn set_verify_uid(&self, uid: &str) {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn verify_uid(&self) -> String {
        todo!("applets-misc-multiplayer-rooms")
    }
}
