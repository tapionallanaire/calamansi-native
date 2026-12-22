// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-multiplayer-rooms`: Multiplayer rooms (ENet), lobby announce and web service.
//!
//! Room list, login and JSON web tokens (`web_service`), and the plain HTTPS client under them.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cal3ds_common::host::{StopToken, spawn_detached};
use cal3ds_common::math::split_url;
use parking_lot::Mutex;
use serde_json::{Value, json};
use ureq::http::{Method, header::CONTENT_TYPE};

use crate::room::{NETWORK_VERSION, Room, VerifyUser};

mod jwt;

const API_VERSION: &str = "1";
/// For the connection, each read and each write.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Between two announcements of a room.
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(15);

/// Room as the public list describes it. What is empty is not sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnnouncedRoom {
    /// The user IDs of tokens are made for it: `verify_uid` of the room.
    #[serde(rename = "externalGuid", skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub address: String,
    pub port: u16,
    pub max_players: u32,
    pub net_version: u32,
    pub has_password: bool,
    #[serde(rename = "preferredGameName")]
    pub preferred_game: String,
    pub preferred_game_id: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<AnnouncedMember>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AnnouncedMember {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    pub nickname: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub avatar_url: String,
    pub game_name: String,
    pub game_id: u64,
}
impl AnnouncedRoom {
    fn of(room: &Room) -> Self {
        let info = room.info();
        let players = room.members().into_iter().map(|member| AnnouncedMember {
            username: member.username,
            nickname: member.nickname,
            avatar_url: member.avatar_url,
            game_name: member.game.name,
            game_id: member.game.id,
        });
        Self {
            name: info.name,
            description: info.description,
            port: info.port,
            max_players: info.member_slots,
            net_version: NETWORK_VERSION,
            has_password: room.has_password(),
            preferred_game: info.preferred_game,
            preferred_game_id: info.preferred_game_id,
            players: players.collect(),
            ..Default::default()
        }
    }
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
#[derive(Clone, Debug, Default)]
pub struct WebClient {
    pub host: String,
    pub username: String,
    pub token: String,
}

const JSON: &str = "application/json";

/// JSON web tokens for our own requests, by host, user name and token.
static INTERNAL_JWT: LazyLock<Mutex<HashMap<[String; 3], String>>> = LazyLock::new(Mutex::default);

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    crate::http_config()
        .timeout_resolve(Some(TIMEOUT))
        .timeout_connect(Some(TIMEOUT))
        .timeout_per_read(Some(TIMEOUT))
        .timeout_per_write(Some(TIMEOUT))
        .timeout_recv_response(Some(TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        // The next request comes in 15 seconds. The server may have hung up by then.
        .max_idle_connections(0)
        .build()
        .new_agent()
});

enum Login<'a> {
    Jwt(&'a str),
    /// User name and token.
    Token,
}

impl WebClient {
    pub fn get(&self, path: &str, anonymous: bool) -> Result<String, WebError> {
        self.text(Method::GET, path, "", anonymous, JSON)
    }
    pub fn post(&self, path: &str, json: &str, anonymous: bool) -> Result<String, WebError> {
        self.text(Method::POST, path, json, anonymous, JSON)
    }
    pub fn delete(&self, path: &str, json: &str, anonymous: bool) -> Result<String, WebError> {
        self.text(Method::DELETE, path, json, anonymous, JSON)
    }
    pub fn plain(&self, path: &str, anonymous: bool) -> Result<String, WebError> {
        self.text(Method::GET, path, "", anonymous, "text/plain")
    }
    /// A PNG file.
    pub fn image(&self, path: &str, anonymous: bool) -> Result<Vec<u8>, WebError> {
        self.request(Method::GET, path, "", anonymous, "image/png")
    }
    /// A token to show to others, for example a room: its audience is `external-<uid of the room>`.
    pub fn external_jwt(&self, audience: &str) -> Result<String, WebError> {
        self.text(Method::POST, &format!("/jwt/external/{audience}"), "", false, "text/html")
    }
    /// Whether user name and token belong together.
    pub fn verify_login(&self) -> bool {
        let Some(profile) =
            self.get("/profile", false).ok().and_then(|reply| serde_json::from_str::<Value>(&reply).ok())
        else {
            return false;
        };
        match profile.get("username") {
            Some(username) => username == &self.username,
            None => self.username.is_empty(),
        }
    }
    pub fn rooms(&self) -> Result<Vec<AnnouncedRoom>, WebError> {
        #[derive(serde::Deserialize)]
        struct Lobby {
            rooms: Vec<AnnouncedRoom>,
        }
        Ok(parse::<Lobby>(&self.get("/lobby", true)?)?.rooms)
    }

    fn text(&self, method: Method, path: &str, body: &str, anonymous: bool, accept: &str) -> Result<String, WebError> {
        self.request(method, path, body, anonymous, accept).map(|reply| String::from_utf8_lossy(&reply).into_owned())
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: &str,
        anonymous: bool,
        accept: &str,
    ) -> Result<Vec<u8>, WebError> {
        let known = INTERNAL_JWT.lock().get(&self.key()).cloned();
        let mut jwt = known.or_else(|| self.new_jwt()).unwrap_or_default();
        if jwt.is_empty() && !anonymous {
            log::error!("Credentials must be provided for authenticated requests");
            return Err(WebError::CredentialsMissing);
        }
        let result = self.send(&method, path, body, accept, Login::Jwt(&jwt));
        if result != Err(WebError::Http(401)) {
            return result;
        }
        // Try again with a new JWT.
        if let Some(new) = self.new_jwt() {
            jwt = new;
        }
        self.send(&method, path, body, accept, Login::Jwt(&jwt))
    }

    fn key(&self) -> [String; 3] {
        [&self.host, &self.username, &self.token].map(String::clone)
    }

    fn new_jwt(&self) -> Option<String> {
        if self.username.is_empty() || self.token.is_empty() {
            return None;
        }
        match self.send(&Method::POST, "/jwt/internal", "", "text/html", Login::Token) {
            Ok(jwt) => {
                let jwt = String::from_utf8_lossy(&jwt).into_owned();
                INTERNAL_JWT.lock().insert(self.key(), jwt.clone());
                Some(jwt)
            }
            Err(error) => {
                log::error!("No new JWT: {error:?}");
                None
            }
        }
    }

    fn send(&self, method: &Method, path: &str, body: &str, accept: &str, login: Login) -> Result<Vec<u8>, WebError> {
        let Some(host) = split_url(&self.host) else {
            log::error!("Invalid URL {}{path}", self.host);
            return Err(WebError::InvalidUrl);
        };
        // Always with the scheme of the address. The C++ speaks plain HTTP, even to port 443.
        let scheme = if host.https { "https" } else { "http" };
        let url = format!("{scheme}://{}:{}{path}", host.host, host.port);
        let mut request = ureq::http::Request::builder().method(method).uri(&url).header("api-version", API_VERSION);
        match login {
            Login::Jwt("") => {}
            Login::Jwt(jwt) => request = request.header("Authorization", format!("Bearer {jwt}")),
            Login::Token => request = request.header("x-username", &self.username).header("x-token", &self.token),
        }
        if method != Method::GET {
            request = request.header(CONTENT_TYPE, JSON);
        }

        let library = |error: ureq::Error| {
            log::error!("{method} to {url}: {error}");
            WebError::Library(error.to_string())
        };
        let mut response = if method == Method::GET {
            request.body(()).map_err(ureq::Error::Http).and_then(|request| AGENT.run(request))
        } else {
            request.body(body).map_err(ureq::Error::Http).and_then(|request| AGENT.run(request))
        }
        .map_err(library)?;

        let status = response.status().as_u16();
        if status >= 400 {
            log::error!("{method} to {url} returned error status code: {status}");
            return Err(WebError::Http(status));
        }
        let kind = response.headers().get(CONTENT_TYPE).and_then(|kind| kind.to_str().ok()).unwrap_or_default();
        if !kind.contains(accept) {
            log::error!("{method} to {url} returned wrong content: {kind}");
            return Err(WebError::WrongContent);
        }
        response.body_mut().read_to_vec().map_err(library)
    }
}

fn parse<T: serde::de::DeserializeOwned>(reply: &str) -> Result<T, WebError> {
    serde_json::from_str(reply).map_err(|error| {
        log::error!("Reply of the web service: {error}");
        WebError::Library(error.to_string())
    })
}

/// Announces a room every 15 seconds until dropped or until the room closes. When dropped, it takes the room off the list.
pub struct Announcer {
    shared: Arc<Announcement>,
    /// Gives the ID that the room has on the list.
    thread: Option<JoinHandle<String>>,
}

struct Announcement {
    client: WebClient,
    stop: StopToken,
    subscribers: Mutex<Vec<Sender<WebError>>>,
}

impl Announcer {
    /// Puts the room on the list before it returns, which gives it its `verify_uid`.
    pub fn start(room: Arc<Room>, client: WebClient) -> Result<Self, WebError> {
        let shared = Arc::new(Announcement { client, stop: StopToken::new(), subscribers: Mutex::default() });
        let id = shared.register(&room)?;
        let (announcement, room) = (shared.clone(), Arc::downgrade(&room));
        let thread = std::thread::Builder::new()
            .name("Announce".into())
            .spawn(move || announcement.run(&room, id))
            .map_err(|error| WebError::Library(error.to_string()))?;
        Ok(Self { shared, thread: Some(thread) })
    }

    /// Failed announcements from now on. They are tried again. Drop the receiver to stop.
    pub fn errors(&self) -> Receiver<WebError> {
        let (sender, receiver) = channel();
        self.shared.subscribers.lock().push(sender);
        receiver
    }
}

impl Announcement {
    fn register(&self, room: &Room) -> Result<String, WebError> {
        if !room.is_open() {
            return Err(WebError::Library("Room is not open".into()));
        }
        let reply = self.client.post("/lobby", &json!(AnnouncedRoom::of(room)).to_string(), false)?;
        #[derive(serde::Deserialize)]
        struct Registered {
            id: String,
            #[serde(rename = "externalGuid")]
            verify_uid: String,
        }
        let Registered { id, verify_uid } = parse(&reply)?;
        // Another announcer may have the room by now.
        if !self.stop.is_stopped() {
            room.set_verify_uid(&verify_uid);
        }
        log::info!("Room has been registered");
        Ok(id)
    }

    fn run(&self, room: &Weak<Room>, mut id: String) -> String {
        let mut next = Instant::now();
        while self.stop.sleep(next.saturating_duration_since(Instant::now())) {
            next += ANNOUNCE_INTERVAL;
            let Some(room) = room.upgrade().filter(|room| room.is_open()) else {
                break;
            };
            let players = json!({ "players": AnnouncedRoom::of(&room).players });
            let result = self.client.post(&format!("/lobby/{id}"), &players.to_string(), false);
            let is_forgotten = result == Err(WebError::Http(404));
            self.report(result.map(drop));
            if is_forgotten {
                self.report(self.register(&room).map(|new| id = new));
            }
        }
        id
    }

    fn report(&self, result: Result<(), WebError>) {
        if let Err(error) = result {
            self.subscribers.lock().retain(|subscriber| subscriber.send(error.clone()).is_ok());
        }
    }
}

impl Drop for Announcer {
    fn drop(&mut self) {
        self.shared.stop.stop();
        let (shared, thread) = (self.shared.clone(), self.thread.take());
        // A request may be on its way, for half a minute. Nobody should wait for that.
        spawn_detached("Unannounce", move || {
            if let Some(Ok(id)) = thread.map(JoinHandle::join) {
                let _ = shared.client.delete(&format!("/lobby/{id}"), "", false);
            }
        });
    }
}

/// Checks tokens against the public key of the web service.
///
/// Gets the key, so it blocks. Without it nobody is recognised, but everybody can still come in.
pub fn jwt_verifier(host: &str) -> Box<dyn VerifyUser> {
    /// By host. A failed attempt is not kept.
    static KEYS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);
    let known = KEYS.lock().get(host).cloned();
    let key = known.or_else(|| {
        let client = WebClient { host: host.to_owned(), ..Default::default() };
        let key = client.plain("/jwt/external/key.pem", true).ok().filter(|key| !key.is_empty());
        match &key {
            Some(key) => {
                log::info!("Fetched external JWT public key (size={})", key.len());
                KEYS.lock().insert(host.to_owned(), key.clone());
            }
            None => log::error!("Could not fetch external JWT public key, verification may fail"),
        }
        key
    });
    Box::new(jwt::Verifier::new(&key.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU16, Ordering};

    use super::*;
    use crate::room::{RoomInfo, RoomOptions, UserData};

    #[derive(Debug, Default)]
    struct Call {
        /// Method and path.
        what: String,
        headers: HashMap<String, String>,
        body: String,
    }
    impl Call {
        fn header(&self, name: &str) -> &str {
            self.headers.get(name).map_or("", String::as_str)
        }
    }

    /// A web service. `answer` gives status, content type and body. Its calls come out of the receiver.
    fn service(answer: impl Fn(&Call) -> (u16, &'static str, String) + Send + 'static) -> (String, Receiver<Call>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        let (sender, calls) = channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = BufReader::new(stream.unwrap());
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                let mut call = Call { what: line.rsplit_once(' ').unwrap().0.to_owned(), ..Default::default() };
                loop {
                    line.clear();
                    stream.read_line(&mut line).unwrap();
                    let Some((name, value)) = line.trim_end().split_once(": ") else { break };
                    call.headers.insert(name.to_ascii_lowercase(), value.to_owned());
                }
                let mut body = vec![0; call.header("content-length").parse().unwrap_or(0)];
                stream.read_exact(&mut body).unwrap();
                call.body = String::from_utf8(body).unwrap();
                let (status, kind, body) = answer(&call);
                let head =
                    format!("HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n", body.len());
                if sender.send(call).is_err() {
                    break;
                }
                stream.get_mut().write_all((head + &body).as_bytes()).unwrap();
            }
        });
        (host, calls)
    }

    fn client(host: &str) -> WebClient {
        WebClient { host: host.into(), username: "mimi".into(), token: "t0ken".into() }
    }

    #[test]
    fn a_request_gets_a_token_first_and_a_new_one_when_it_is_refused() {
        let count = AtomicU16::new(0);
        let (host, calls) = service(move |call| match call.what.as_str() {
            "POST /jwt/internal" => {
                (200, "text/html; charset=utf-8", format!("jwt{}", count.fetch_add(1, Ordering::SeqCst)))
            }
            _ if call.header("authorization") == "Bearer jwt0" => (401, "text/html", String::new()),
            "GET /profile" => (200, "application/json", r#"{"username":"mimi"}"#.into()),
            "POST /jwt/external/external-uid" => (200, "text/html", "external".into()),
            "GET /picture" => (200, "image/png", "png".into()),
            _ => (200, "text/plain", String::new()),
        });
        let client = client(&host);
        assert!(client.verify_login());
        let login = calls.recv().unwrap();
        assert_eq!(login.what, "POST /jwt/internal");
        assert_eq!((login.header("x-username"), login.header("x-token")), ("mimi", "t0ken"));
        assert_eq!((login.header("api-version"), login.header("content-type")), ("1", "application/json"));
        assert_eq!(login.header("authorization"), "");
        let whats: Vec<_> = (0..3).map(|_| calls.recv().unwrap()).map(|call| call.what).collect();
        assert_eq!(whats, ["GET /profile", "POST /jwt/internal", "GET /profile"]);

        // Now it is known, also to another client.
        let again = client.clone();
        assert_eq!(again.external_jwt("external-uid"), Ok("external".into()));
        assert_eq!(calls.recv().unwrap().header("authorization"), "Bearer jwt1");
        assert_eq!(again.image("/picture", true), Ok(b"png".to_vec()));
        assert_eq!(again.delete("/lobby/1", "", false), Err(WebError::WrongContent));
        assert_eq!(calls.try_iter().last().unwrap().what, "DELETE /lobby/1");
        // Another user is another user.
        assert!(!WebClient { username: "other".into(), ..client }.verify_login());
    }

    #[test]
    fn errors() {
        let (host, calls) = service(|call| match call.what.as_str() {
            "GET /moved" => (302, "text/html", String::new()),
            "GET /broken" => (200, "application/json", "{".into()),
            _ => (503, "application/json", String::new()),
        });
        let nobody = WebClient { host, ..Default::default() };
        assert_eq!(nobody.get("/x", false), Err(WebError::CredentialsMissing));
        assert!(calls.try_recv().is_err(), "nothing is sent");
        assert_eq!(nobody.get("/x", true), Err(WebError::Http(503)));
        assert_eq!(nobody.get("/moved", true), Err(WebError::WrongContent));
        assert!(!nobody.verify_login());
        assert_eq!(nobody.rooms(), Err(WebError::Http(503)));
        assert_eq!(WebClient::default().get("/x", true), Err(WebError::InvalidUrl));
        // A port on which nobody listens.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let gone = WebClient { host: format!("127.0.0.1:{port}"), ..Default::default() };
        assert!(matches!(gone.get("/x", true), Err(WebError::Library(_))));
        // It still lets everybody in.
        assert_eq!(jwt_verifier(&gone.host).load("uid", "token"), UserData::default());
    }

    #[test]
    fn the_public_key_is_fetched_once() {
        let (host, calls) = service(|_| (200, "text/plain", jwt::tests::KEY.into()));
        for _ in 0..2 {
            assert!(jwt_verifier(&host).load("room", jwt::tests::GOOD).moderator);
        }
        assert_eq!(calls.try_iter().map(|call| call.what).collect::<Vec<_>>(), ["GET /jwt/external/key.pem"]);
    }

    #[test]
    fn the_list_of_rooms() {
        let list = r#"{"rooms":[
            {"id":"1","externalGuid":"guid","address":"1.2.3.4","name":"Room","description":"Desc","owner":"mimi",
             "port":24872,"preferredGameName":"Zelda","preferredGameId":1125899907052800,"maxPlayers":16,
             "netVersion":4,"hasPassword":true,
             "players":[{"nickname":"Mimi","username":"mimi","avatarUrl":"a","gameName":"Zelda","gameId":7},
                        {"nickname":"Guest","gameName":"","gameId":0}]},
            {"externalGuid":"","address":"","name":"Empty","owner":"","port":1,"preferredGameName":"",
             "preferredGameId":0,"maxPlayers":1,"netVersion":4,"hasPassword":false}]}"#;
        let (host, _calls) = service(move |_| (200, "application/json", list.into()));
        let rooms = WebClient { host, ..Default::default() }.rooms().unwrap();
        let mimi = AnnouncedMember {
            username: "mimi".into(),
            nickname: "Mimi".into(),
            avatar_url: "a".into(),
            game_name: "Zelda".into(),
            game_id: 7,
        };
        let guest = AnnouncedMember { nickname: "Guest".into(), ..Default::default() };
        assert_eq!(
            rooms[0],
            AnnouncedRoom {
                id: "guid".into(),
                name: "Room".into(),
                description: "Desc".into(),
                owner: "mimi".into(),
                address: "1.2.3.4".into(),
                port: 24872,
                max_players: 16,
                net_version: 4,
                has_password: true,
                preferred_game: "Zelda".into(),
                preferred_game_id: 0x0004_0000_0003_3500,
                players: vec![mimi, guest],
            }
        );
        assert!(rooms[1].players.is_empty());
    }

    #[test]
    fn a_room_is_announced_registered_again_and_removed() {
        let count = AtomicU16::new(1);
        let (host, calls) = service(move |call| match call.what.as_str() {
            "POST /jwt/internal" => (200, "text/html", "jwt".into()),
            "POST /lobby" => {
                let number = count.fetch_add(1, Ordering::SeqCst);
                (200, "application/json", format!(r#"{{"id":"id{number}","externalGuid":"guid{number}"}}"#))
            }
            "POST /lobby/id1" => (404, "application/json", String::new()),
            _ => (200, "application/json", "{}".into()),
        });
        let info = RoomInfo {
            name: "Room".into(),
            member_slots: 8,
            preferred_game: "Zelda".into(),
            preferred_game_id: 7,
            ..Default::default()
        };
        let options = RoomOptions { info, bind_address: "127.0.0.1".into(), ..Default::default() };
        let room = Room::create(options).unwrap();
        let announcer = Announcer::start(room.clone(), client(&host)).unwrap();
        let next = || calls.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(next().what, "POST /jwt/internal");
        let registered = next();
        assert_eq!(registered.what, "POST /lobby");
        // No empty text and no players.
        assert_eq!(
            serde_json::from_str::<Value>(&registered.body).unwrap(),
            json!({
                "name": "Room", "port": room.info().port, "maxPlayers": 8, "netVersion": 4, "hasPassword": false,
                "preferredGameName": "Zelda", "preferredGameId": 7,
            })
        );
        // At once, not after 15 seconds.
        let update = next();
        assert_eq!((update.what.as_str(), update.body.as_str()), ("POST /lobby/id1", r#"{"players":[]}"#));
        assert_eq!(next().what, "POST /lobby");
        while room.verify_uid() != "guid2" {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(announcer);
        assert_eq!(next().what, "DELETE /lobby/id2");

        room.close();
        assert!(matches!(Announcer::start(room, client(&host)), Err(WebError::Library(_))));
    }
}
