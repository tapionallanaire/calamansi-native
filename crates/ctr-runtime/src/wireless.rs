//! Local wireless between players: a room on one device's network, which stands in for the consoles
//! being near each other, and Download Play as a guest in it. The room outlives a game, so players can
//! gather before they start and stay in it when they change games. The launcher and each game are processes of their
//! own: `hand_over` and `take_over` pass a player's place in the room between them. A room the launcher opened stays
//! in its process, and the game joins it there.

use anyhow::{anyhow, Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Duration;
use recomp3ds::abi::Memory;
use zakuro_core::download_play::{node, Guest, Phase};
use zakuro_core::room::{Connection, Server};
use zakuro_core::{Config, System};
use zakuro_fs::smdh::Smdh;

use crate::build_identity::CodeSources;
use crate::builder::{inspect_ctr_dump, load_build_manifest, DumpInfo, BUILD_SCHEMA_VERSION};

pub use zakuro_core::room::DEFAULT_PORT;

/// As many as one room takes.
pub const MOST_MEMBERS: usize = 16;

/// Raised whenever a room is joined or left, for a running game to follow.
static CHANGES: AtomicU32 = AtomicU32::new(0);
static PLAYING: AtomicBool = AtomicBool::new(false);
static ROOM: Mutex<Room> = Mutex::new(Room {
    who: Who { nickname: String::new(), console_id: 0, files: PathBuf::new(), folders: Vec::new() },
    children: Vec::new(),
    server: None,
    connection: None,
    place: (String::new(), String::new()),
    guest: None,
    own: None,
    start: None,
    reboot: None,
    message: String::new(),
});

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Who {
    /// The player, as the others see them, ten letters at most.
    pub nickname: String,
    /// This console's number, which games tell consoles apart by. Every install has its own.
    pub console_id: u64,
    /// The app's own folder: builds are in `builds`, children a host sent in `dlp`.
    pub files: PathBuf,
    /// Where the player's games are, for their own copies of Download Play children.
    pub folders: Vec<PathBuf>,
}

struct Room {
    who: Who,
    /// The children at hand, found when the player was set.
    children: Vec<(u64, PathBuf)>,
    server: Option<Server>,
    connection: Option<Connection>,
    /// The room's address and password.
    place: (String, String),
    guest: Option<Guest>,
    /// The player's own copy of the child being joined.
    own: Option<PathBuf>,
    start: Option<Start>,
    /// The child about to run, and what the host's game passed it.
    reboot: Option<(u64, [u8; 16])>,
    message: String,
}

/// A child whose host's game began: the app launches it.
#[derive(Debug, Clone, Serialize)]
pub struct Start {
    pub title_id_hex: String,
    pub name: String,
    pub build_dir: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct MemberView {
    pub nickname: String,
    pub game: String,
}

#[derive(Debug, Serialize)]
pub struct OfferView {
    pub title: String,
    pub from: String,
    pub guests: u8,
    pub most: u8,
    /// Why it can't be joined, empty when it can.
    pub blocked: &'static str,
}

/// A Download Play program at hand, which runs fast once it is prepared like any other game.
#[derive(Debug, Clone, Serialize)]
pub struct Child {
    pub title_id_hex: String,
    pub name: String,
    pub path: PathBuf,
    pub prepared: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Status {
    pub in_room: bool,
    pub room: String,
    /// The port of the room open on this device, 0 when it is another's.
    pub port: u16,
    pub members: Vec<MemberView>,
    pub offers: Vec<OfferView>,
    /// What the download is at, empty without one.
    pub download: &'static str,
    pub percent: Option<u32>,
    /// What went wrong, told once.
    pub message: String,
    pub start: Option<Start>,
}

/// Where the player's seat is, for emulation, which has its own way to the others in the room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// `host:port`
    pub address: String,
    pub password: String,
    /// [`Who::console_id`]
    pub console_id: u64,
}

/// None outside a room.
pub fn place() -> Option<Place> {
    let room = ROOM.lock();
    let (address, password) = room.connection.as_ref().map(|_| room.place.clone())?;
    Some(Place { address, password, console_id: room.who.console_id })
}

/// The room this process keeps open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hosted {
    pub name: String,
    pub port: u16,
    pub password: String,
}

/// None when the player's room is another's, or in the app's other process.
pub fn hosted() -> Option<Hosted> {
    let room = ROOM.lock();
    let server = room.server.as_ref()?;
    Some(Hosted { name: server.name(), port: server.port(), password: server.password() })
}

/// What a game that has no [`Seat`] is called in the room, none when it ended. No program is downloaded meanwhile.
pub fn set_playing(title: Option<&str>) {
    PLAYING.store(title.is_some(), Relaxed);
    if let Some(connection) = &ROOM.lock().connection {
        connection.playing(title.unwrap_or_default());
    }
}

fn changed() {
    CHANGES.fetch_add(1, Relaxed);
}

/// Who plays here and where their games are. Looks through the folders, so call it off the main thread.
pub fn set_player(mut who: Who) {
    who.nickname = match who.nickname.trim() {
        "" => "Player".to_owned(),
        // the console's names are ten UTF-16 units long
        name => name.chars().scan(0, |units, c| {
            *units += c.len_utf16();
            (*units <= 10).then_some(c)
        }).collect(),
    };
    // a game's own screen does not know the folders the launcher found
    if who.folders.is_empty() {
        who.folders = ROOM.lock().who.folders.clone();
    }
    let children = children_of(&who);
    let mut room = ROOM.lock();
    (room.who, room.children) = (who, children);
}

/// Opens a room here and joins it, and gives its port.
pub fn host(name: &str, port: u16, password: &str) -> Result<u16> {
    leave();
    let nickname = ROOM.lock().who.nickname.clone();
    let name = match name.trim() {
        "" => format!("{nickname}'s room"),
        name => name.to_owned(),
    };
    let server = Server::start(port, &name, password, MOST_MEMBERS).with_context(|| format!("port {port} can't be opened"))?;
    let port = server.port();
    let address = format!("127.0.0.1:{port}");
    let connection = Connection::join(&address, &nickname, password).map_err(|error| anyhow!(error))?;
    enter(Some(server), connection, (address, password.to_owned()))?;
    Ok(port)
}

/// Joins the room at an address, with the usual port when it names none. Waits for the answer.
pub fn join(address: &str, password: &str) -> Result<()> {
    let address = with_port(address).ok_or_else(|| anyhow!("type the address the host's screen shows"))?;
    leave();
    let nickname = ROOM.lock().who.nickname.clone();
    let connection = Connection::join(&address, &nickname, password).map_err(|error| anyhow!(error))?;
    enter(None, connection, (address, password.to_owned()))
}

/// What the app's other process needs to be the same player in the same room.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Handover {
    who: Who,
    /// Empty outside a room.
    address: String,
    password: String,
    /// The name of the room when it is the process handing over that keeps it open.
    hosted: Option<String>,
    /// What a Download Play host passed the program about to start.
    reboot: Option<(u64, [u8; 16])>,
}

/// Gives up this process's seat in the room for the app's other one to take, as text for `take_over`. A room open
/// here stays open. Empty when there is nothing to pass on.
pub fn hand_over() -> String {
    let mut room = ROOM.lock();
    let connection = room.connection.take();
    let reboot = room.reboot.take();
    if connection.is_none() && reboot.is_none() {
        return String::new();
    }
    let (address, password) = if connection.is_some() { room.place.clone() } else { Default::default() };
    let hosted = connection.as_ref().filter(|_| room.server.is_some()).map(|connection| connection.room().to_owned());
    let handover = Handover { who: room.who.clone(), address, password, hosted, reboot };
    (room.guest, room.own, room.start) = (None, None, None);
    changed();
    drop(room);
    drop(connection);
    serde_json::to_string(&handover).unwrap_or_default()
}

/// Takes the seat another process handed over, or leaves the room when it is in none any more (empty text). Opens the
/// room again when it closed with the process that had it. Waits for the answer.
pub fn take_over(handover: &str) -> Result<()> {
    let from: Handover = if handover.is_empty() { Handover::default() } else { serde_json::from_str(handover)? };
    if from.address.is_empty() {
        leave();
    } else {
        let server = ROOM.lock().server.take();
        leave();
        if ROOM.lock().who.nickname.is_empty() {
            set_player(from.who.clone());
        }
        match Connection::join(&from.address, &from.who.nickname, &from.password) {
            Ok(connection) => {
                // the room that was open here, or another the player has gone to since
                let server = server.filter(|server| from.address == format!("127.0.0.1:{}", server.port()));
                enter(server, connection, (from.address, from.password))?;
            }
            Err(error) => {
                drop(server);
                let name = from.hosted.ok_or_else(|| anyhow!(error))?;
                let port = from.address.rsplit_once(':').and_then(|(_, port)| port.parse().ok()).unwrap_or(DEFAULT_PORT);
                host(&name, port, &from.password)?;
            }
        }
    }
    ROOM.lock().reboot = from.reboot;
    Ok(())
}

/// `host` or `host:port`, IPv6 in brackets when it has a port.
fn with_port(address: &str) -> Option<String> {
    let address = address.trim();
    let bare_v6 = address.parse::<std::net::Ipv6Addr>().is_ok();
    let has_port = !bare_v6 && address.rsplit_once(':').is_some_and(|(_, port)| port.parse::<u16>().is_ok());
    match (address.is_empty(), bare_v6, has_port) {
        (true, ..) => None,
        (_, true, _) => Some(format!("[{address}]:{DEFAULT_PORT}")),
        (.., true) => Some(address.to_owned()),
        _ => Some(format!("{address}:{DEFAULT_PORT}")),
    }
}

fn enter(server: Option<Server>, connection: Connection, place: (String, String)) -> Result<()> {
    let mut room = ROOM.lock();
    (room.server, room.connection, room.place, room.message) = (server, Some(connection), place, String::new());
    changed();
    let mine = CHANGES.load(Relaxed);
    drop(room);
    // hears offers and takes in a child, while no game has the room's packets
    std::thread::Builder::new().name("download play".into()).spawn(move || {
        while CHANGES.load(Relaxed) == mine {
            ROOM.lock().poll();
            std::thread::sleep(Duration::from_millis(15));
        }
    })?;
    Ok(())
}

pub fn leave() {
    let mut room = ROOM.lock();
    if let Some(guest) = &mut room.guest {
        guest.leave();
    }
    (room.guest, room.own, room.start, room.reboot) = (None, None, None, None);
    // the connection first, a room that closes on its own member reads as a lost one
    let (connection, server) = (room.connection.take(), room.server.take());
    changed();
    drop(room);
    drop(connection);
    drop(server);
}

/// Takes part in the offer at an index of the last status.
pub fn join_offer(index: usize) {
    let mut room = ROOM.lock();
    let node = node(room.who.console_id, &room.who.nickname);
    let Some((host, child)) = room.guest.as_ref().and_then(|guest| guest.offers().get(index)).map(|heard| (heard.host, heard.offer.child)) else {
        return;
    };
    room.own = room.children.iter().find(|own| own.0 == child).map(|own| own.1.clone());
    let has_child = room.own.is_some();
    if let Some(guest) = &mut room.guest {
        guest.join(host, node, has_child);
    }
}

pub fn leave_offer() {
    let mut room = ROOM.lock();
    room.own = None;
    // one that began with no one there to launch it must not start at a later look
    if room.start.take().is_some() {
        room.reboot = None;
    }
    if let Some(guest) = &mut room.guest {
        guest.leave();
    }
}

impl Room {
    fn poll(&mut self) {
        let Some(connection) = &self.connection else { return };
        if !connection.open() {
            self.message = "The room closed.".to_owned();
            (self.connection, self.server, self.guest, self.own) = (None, None, None, None);
            changed();
            return;
        }
        if PLAYING.load(Relaxed) {
            self.guest = None;
            return;
        }
        let guest = self.guest.get_or_insert_with(|| Guest::new(connection.link()));
        guest.poll();
        match guest.end() {
            Some(Phase::Begun { child, reboot }) => {
                let own = self.own.take();
                let path = match child {
                    Some(child) => keep_child(&self.who.files, &child),
                    None => own.ok_or_else(|| anyhow!("the program to run went missing")),
                };
                match path.and_then(|path| ready_child(&self.who.files, &path)) {
                    Ok((title_id, start)) => {
                        self.children = children_of(&self.who);
                        self.reboot = Some((title_id, reboot));
                        self.start = Some(start);
                    }
                    Err(error) => self.message = format!("Download Play could not start the game: {error:#}."),
                }
            }
            Some(Phase::Failed(why)) => {
                self.own = None;
                self.message = format!("Download Play stopped: {why}.");
            }
            _ => {}
        }
    }
}

/// Keeps a child the host sent, for it to run from.
fn keep_child(files: &Path, child: &[u8]) -> Result<PathBuf> {
    let cia = zakuro_fs::Cia::read(child).map_err(|_| anyhow!("the host sent something that isn't a game"))?;
    // it is another player's word: a full game's id would open that game's save
    if cia.kind() != zakuro_fs::TitleKind::DlpChild {
        return Err(anyhow!("the host sent something that isn't a Download Play program"));
    }
    let folder = files.join("dlp");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{:016X}.cia", cia.title_id));
    // written beside it first, a cut short one never takes a whole one's place
    let partial = path.with_extension("new");
    std::fs::write(&partial, child)?;
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

/// Where a child runs from: the build the player prepared of this very file, or else a folder that says
/// only which file to run, without a library. The engine interprets that one.
fn ready_child(files: &Path, path: &Path) -> Result<(u64, Start)> {
    let mut info = inspect_ctr_dump(path)?;
    // its file is called by its number, the room should show its name
    info.app_title = child_name(path).unwrap_or(info.app_title);
    let (title_id, title_id_hex, name) = (info.title_id, info.title_id_hex.clone(), info.app_title.clone());
    let build_dir = match prepared(files, &title_id_hex, path) {
        Some(built) => built,
        None => interpreted(files, path, &info)?,
    };
    Ok((title_id, Start { title_id_hex, name, build_dir }))
}

/// A build folder that names the file to run and no library.
fn interpreted(files: &Path, path: &Path, info: &DumpInfo) -> Result<PathBuf> {
    let dir = files.join("dlp").join(&info.title_id_hex);
    std::fs::create_dir_all(&dir)?;
    // the fields of builder::BuildManifest a launch needs
    let manifest = serde_json::json!({
        "schema_version": BUILD_SCHEMA_VERSION,
        "dump_path": path,
        "library_path": "",
        "vertex_dir": "",
        "info": info,
        "profile": null,
        "generated_files": 0,
        "generated_bytes": 0,
        "override_count": 0,
        "vertex_shaders_extracted": 0,
        "build_secs": 0.0,
        "identity": CodeSources::default().identity(info.title_id, Memory::here()),
    });
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(&manifest)?)?;
    Ok(dir)
}

fn prepared(files: &Path, title_id_hex: &str, path: &Path) -> Option<PathBuf> {
    let dir = files.join("builds").join(title_id_hex);
    let manifest = load_build_manifest(&dir).ok()?;
    (Path::new(&manifest.dump_path) == path && Path::new(&manifest.library_path).is_file()).then_some(dir)
}

/// The Download Play children in the player's folders and those kept, by title, decrypted.
fn children_of(who: &Who) -> Vec<(u64, PathBuf)> {
    let kept = who.files.join("dlp");
    let folders = who.folders.iter().chain(std::iter::once(&kept));
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    for entry in folders.filter_map(|folder| std::fs::read_dir(folder).ok()).flatten().flatten() {
        let path = entry.path();
        if let Some(title_id) = child_id(&path) {
            if found.iter().all(|(known, _)| *known != title_id) {
                found.push((title_id, path));
            }
        }
    }
    found
}

fn child_id(path: &Path) -> Option<u64> {
    if !path.extension()?.eq_ignore_ascii_case("cia") {
        return None;
    }
    let image = zakuro_fs::RomImage::open(path).ok()?;
    let cia = zakuro_fs::Cia::read(image.data()).ok()?;
    let readable = cia.contents.iter().all(|content| content.offset.is_none() || !content.encrypted());
    (cia.kind() == zakuro_fs::TitleKind::DlpChild && readable).then_some(cia.title_id)
}

fn child_name(path: &Path) -> Option<String> {
    let image = zakuro_fs::RomImage::open(path).ok()?;
    let smdh = Smdh::parse(zakuro_fs::dlp::cia_icon(image.data())?)?;
    Some(smdh.name).filter(|name| !name.is_empty())
}

/// The children at hand, for the app to offer to prepare.
pub fn children() -> Vec<Child> {
    let (who, children) = {
        let room = ROOM.lock();
        (room.who.clone(), room.children.clone())
    };
    children
        .into_iter()
        .map(|(title_id, path)| {
            let title_id_hex = format!("{title_id:016X}");
            Child {
                name: child_name(&path).unwrap_or_else(|| title_id_hex.clone()),
                prepared: prepared(&who.files, &title_id_hex, &path).is_some(),
                title_id_hex,
                path,
            }
        })
        .collect()
}

const FULL: &str = "The host's game takes no more guests.";
const ENCRYPTED: &str = "The program is encrypted on the host's card, so either of you needs a decrypted copy of it: \
    decrypt the .cia in the card's Download Play partition with GodMode9 and put it beside your games.";

pub fn status() -> Status {
    let mut guard = ROOM.lock();
    let room = &mut *guard;
    let mut status = Status { message: std::mem::take(&mut room.message), start: room.start.take(), ..Status::default() };
    let Some(connection) = &room.connection else { return status };
    let members = connection.members();
    status.in_room = true;
    status.room = connection.room().to_owned();
    status.port = room.server.as_ref().map_or(0, Server::port);
    if let Some(guest) = &room.guest {
        status.offers = guest
            .offers()
            .iter()
            .map(|heard| {
                let offer = &heard.offer;
                let name = Smdh::parse(&offer.smdh).map(|smdh| smdh.name).filter(|name| !name.is_empty());
                OfferView {
                    title: name.unwrap_or_else(|| format!("{:016X}", offer.child)),
                    from: members.iter().find(|member| member.mac == heard.host).map(|member| member.nickname.clone()).unwrap_or_default(),
                    guests: offer.guests,
                    most: offer.most,
                    blocked: if offer.guests >= offer.most {
                        FULL
                    } else if !offer.sends_child && room.children.iter().all(|(child, _)| *child != offer.child) {
                        ENCRYPTED
                    } else {
                        ""
                    },
                }
            })
            .collect();
        (status.download, status.percent) = match guest.phase() {
            None => ("", None),
            Some(Phase::Asking) => ("Asking the host to join.", None),
            Some(Phase::Waiting) => ("Joined. The game downloads once the host starts it.", None),
            Some(Phase::Receiving { got, total }) => ("Downloading the game.", Some((got * 100 / total.max(&1)) as u32)),
            Some(Phase::Ready) => ("Ready. Waiting for the host to start the game.", None),
            Some(Phase::Begun { .. } | Phase::Failed(_)) => ("Starting the game.", None),
        };
    }
    status.members = members.into_iter().map(|member| MemberView { nickname: member.nickname, game: member.game }).collect();
    status
}

/// Makes a game about to start this player's console, when they are in a room. Outside one it stays the
/// console it always was, whose number a save may be tied to.
pub fn configure(config: &mut Config, title_id: u64, dump: &Path) {
    let mut room = ROOM.lock();
    // what a child is passed is for the one launch
    config.wireless_reboot = room.reboot.take().filter(|(child, _)| *child == title_id).map(|(_, reboot)| reboot);
    if room.connection.is_none() {
        return;
    }
    if room.who.console_id != 0 {
        config.console_id = room.who.console_id;
    }
    config.username = room.who.nickname.clone();
    let mut children = room.children.clone();
    drop(room);
    // what the game sends its guests may also be beside it
    let beside = Who { folders: dump.parent().map(Path::to_owned).into_iter().collect(), ..Who::default() };
    children.extend(children_of(&beside));
    config.dlp_child = children.into_iter().find(|(child, _)| *child as u32 == title_id as u32 && *child != title_id).map(|(_, path)| path);
}

/// A running game's place in the room.
pub struct Seat {
    title: String,
    seen: u32,
}

impl Seat {
    pub fn take(system: &mut System, title: &str) -> Seat {
        PLAYING.store(true, Relaxed);
        let mut seat = Seat { title: title.to_owned(), seen: u32::MAX };
        seat.follow(system);
        seat
    }

    /// Joins the game to a room opened or left while it runs.
    pub fn follow(&mut self, system: &mut System) {
        let now = CHANGES.load(Relaxed);
        if self.seen == now {
            return;
        }
        self.seen = now;
        let room = ROOM.lock();
        system.room = room.connection.as_ref().map(Connection::link);
        if let Some(connection) = &room.connection {
            connection.playing(&self.title);
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        PLAYING.store(false, Relaxed);
        if let Some(connection) = &ROOM.lock().connection {
            connection.playing("");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// the room is one for the process, so its tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    #[test]
    fn an_address_gets_the_usual_port_unless_it_has_one() {
        let usual = |host: &str| Some(format!("{host}:{DEFAULT_PORT}"));
        assert_eq!(with_port(" 192.168.0.10 "), usual("192.168.0.10"));
        assert_eq!(with_port("192.168.0.10:4000").as_deref(), Some("192.168.0.10:4000"));
        assert_eq!(with_port("fe80::1"), usual("[fe80::1]"));
        assert_eq!(with_port("[fe80::1]:4000").as_deref(), Some("[fe80::1]:4000"));
        assert_eq!(with_port("  "), None);
    }

    #[test]
    fn a_room_opens_takes_a_member_follows_a_game_and_closes() {
        let _turn = TURN.lock();
        let files = std::env::temp_dir().join(format!("ctr-wireless-{}", std::process::id()));
        set_player(Who { nickname: "A name far too long".into(), console_id: 7, files: files.clone(), folders: Vec::new() });
        let port = host("", 0, "secret").unwrap();
        assert!(Connection::join(&format!("127.0.0.1:{port}"), "Other", "wrong").is_err());
        let other = Connection::join(&format!("127.0.0.1:{port}"), "Other", "secret").unwrap();

        let mut config = Config::default();
        configure(&mut config, 0x0004_0000_0000_0100, &files.join("game.3ds"));
        assert_eq!((config.console_id, config.username.as_str()), (7, "A name far"));
        let mut system = System::new(config);
        let mut seat = Seat::take(&mut system, "Some game");
        assert!(system.room.is_some());

        let until = Instant::now() + Duration::from_secs(5);
        let seen = || other.members().iter().any(|member| member.nickname == "A name far" && member.game == "Some game");
        while !seen() {
            assert!(Instant::now() < until, "the game never showed in the room");
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = status();
        assert_eq!((status.in_room, status.port, status.members.len()), (true, port, 2));
        assert_eq!(status.room, "A name far's room");

        leave();
        seat.follow(&mut system);
        assert!(system.room.is_none());
        assert!(!super::status().in_room);
        // out of the room, the console is the one it always was
        let mut config = Config::default();
        configure(&mut config, 0x0004_0000_0000_0100, &files.join("game.3ds"));
        assert_eq!(config.console_id, Config::default().console_id);
    }

    #[test]
    fn a_seat_passes_between_processes_and_the_room_stays_open() {
        let _turn = TURN.lock();
        assert_eq!(hand_over(), "");
        set_player(Who { nickname: "Host".into(), console_id: 9, files: std::env::temp_dir().join("ctr-none"), folders: Vec::new() });
        let port = host("Den", 0, "secret").unwrap();
        ROOM.lock().reboot = Some((5, [9; 16]));
        let lent = hand_over();
        assert!(!status().in_room);

        // the game's process takes it while the launcher's keeps the room: here both are this one
        let server = ROOM.lock().server.take();
        take_over(&lent).unwrap();
        assert_eq!((status().in_room, status().port, status().room.as_str()), (true, 0, "Den"));
        assert_eq!(ROOM.lock().reboot, Some((5, [9; 16])));
        let back = hand_over();
        ROOM.lock().server = server;
        take_over(&back).unwrap();
        assert_eq!((status().in_room, status().port), (true, port));

        // a room that was open in the game's process closed with it, and is opened again
        let back = hand_over();
        drop(ROOM.lock().server.take());
        take_over(&back).unwrap();
        assert_eq!((status().in_room, status().port, status().room.as_str()), (true, port, "Den"));
        // the player left it during the game
        take_over("").unwrap();
        assert!(!status().in_room);
        assert!(ROOM.lock().server.is_none());
    }

    #[test]
    fn a_child_without_a_build_gets_one_a_launch_can_read() {
        let files = std::env::temp_dir().join(format!("ctr-child-{}", std::process::id()));
        let info = DumpInfo {
            title_id: 5,
            title_id_hex: "0000000000000005".into(),
            app_title: "Child".into(),
            product_code: String::new(),
            is_new3ds: false,
            remaster_version: 0,
        };
        let dir = interpreted(&files, Path::new("child.cia"), &info).unwrap();
        let manifest = load_build_manifest(&dir).unwrap();
        assert_eq!((manifest.dump_path.as_str(), manifest.info.title_id), ("child.cia", 5));
        assert!(!Path::new(&manifest.library_path).is_file());
        std::fs::remove_dir_all(files).unwrap();
    }

    #[test]
    fn what_a_host_passes_a_child_reaches_that_child_once() {
        let _turn = TURN.lock();
        let launch = |title| {
            let mut config = Config::default();
            configure(&mut config, title, Path::new("child.cia"));
            config.wireless_reboot
        };
        ROOM.lock().reboot = Some((5, [9; 16]));
        assert_eq!(launch(5), Some([9; 16]));
        assert_eq!(launch(5), None);
        ROOM.lock().reboot = Some((5, [9; 16]));
        assert_eq!(launch(6), None);
        assert_eq!(launch(5), None);
        // leaving takes back a start nobody saw, and not one the app is launching
        let start = Start { title_id_hex: String::new(), name: String::new(), build_dir: PathBuf::new() };
        ROOM.lock().start = Some(start);
        ROOM.lock().reboot = Some((5, [9; 16]));
        leave_offer();
        assert!(status().start.is_none());
        assert_eq!(launch(5), None);
        ROOM.lock().reboot = Some((5, [9; 16]));
        leave_offer();
        assert_eq!(launch(5), Some([9; 16]));
    }
}
