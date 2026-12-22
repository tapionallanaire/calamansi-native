// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: Multiplayer rooms (ENet), lobby announce and web service.
//!
//! Room list, login and JSON web tokens (`web_service`), and the plain HTTPS client under them.

use crate::room::{Room, VerifyUser};
use std::sync::Arc;

/// Room as the public list describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnnouncedRoom {
    #[serde(rename = "externalGuid")]
    pub id: String,
    pub name: String,
    pub description: String,
    pub owner: String,
    #[serde(rename = "address")]
    pub address: String,
    pub port: u16,
    pub max_players: u32,
    pub net_version: u32,
    pub has_password: bool,
    #[serde(rename = "preferredGameName")]
    pub preferred_game: String,
    pub preferred_game_id: u64,
    pub players: Vec<AnnouncedMember>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnnouncedMember {
    pub username: String,
    pub nickname: String,
    pub avatar_url: String,
    pub game_name: String,
    pub game_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebError {
    InvalidUrl,
    CredentialsMissing,
    Library(String),
    Http(u16),
    WrongContent,
    NoWebService,
}

/// Host, user name and token of the web service.
pub struct WebClient {
    pub host: String,
    pub username: String,
    pub token: String,
}
impl WebClient {
    pub fn get(&self, path: &str, anonymous: bool) -> Result<String, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn post(&self, path: &str, json: &str, anonymous: bool) -> Result<String, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn delete(&self, path: &str, json: &str, anonymous: bool) -> Result<String, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn image(&self, path: &str, anonymous: bool) -> Result<Vec<u8>, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn external_jwt(&self, audience: &str) -> Result<String, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn verify_login(&self) -> bool {
        todo!("applets-misc-multiplayer-rooms")
    }
    pub fn rooms(&self) -> Result<Vec<AnnouncedRoom>, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
}

/// Announces a room every 15 seconds until dropped.
pub struct Announcer {
    _private: (),
}
impl Announcer {
    pub fn start(room: Arc<Room>, client: WebClient) -> Result<Self, WebError> {
        todo!("applets-misc-multiplayer-rooms")
    }
}

/// Checks tokens against the public key of the web service.
pub fn jwt_verifier(host: &str) -> Box<dyn VerifyUser> {
    todo!("applets-misc-multiplayer-rooms")
}
