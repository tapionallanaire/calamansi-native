//! The room's air for emulation. The player's room (`ctr_runtime::wireless`) carries what native play sends; what the
//! emulation sends is something else, so it has a room of its own beside it, at the same port of the same device and with
//! the same password. The player sees one room, in which each way of playing meets its like.

use cal3ds_net::room::{BanList, Room, RoomInfo, RoomOptions};
use cal3ds_net::room_member::{JoinOptions, MemberState, RoomMember};
use ctr_runtime::wireless::{self, Hosted, Place};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant};

static OPEN: Mutex<Option<(Hosted, Arc<Room>)>> = Mutex::new(None);

/// Opens or closes the emulation's room with the player's own. After everything that may have done that to the latter.
pub(crate) fn follow_server() {
    let server = wireless::hosted();
    let mut open = OPEN.lock();
    if open.as_ref().map(|(server, _)| server) == server.as_ref() {
        return;
    }
    *open = None; // closes it, before another one at its port
    let Some(server) = server else { return };
    let options = RoomOptions {
        info: RoomInfo { name: server.name.clone(), port: server.port, member_slots: wireless::MOST_MEMBERS as u32, ..Default::default() },
        bind_address: String::new(),
        password: server.password.clone(),
        verify: None,
        bans: BanList::default(),
    };
    match Room::create(options) {
        Ok(room) => *open = Some((server, room)),
        Err(error) => log::error!("there is no room for emulation at port {}: {error}", server.port),
    }
}

/// Keeps a game in the room its player is in, until it is dropped.
pub(crate) struct Air {
    ends: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Air {
    const LOOK: Duration = Duration::from_millis(200);
    /// Between two tries to get in.
    const AGAIN: Duration = Duration::from_secs(4);
    /// Tries after which the player hears of it. The host's app may be about to open the room again.
    const PATIENCE: u32 = 3;

    /// `alone`: nobody who plays with emulation can be reached in this room.
    pub(crate) fn new(member: Arc<RoomMember>, title: String, alone: impl Fn() + Send + 'static) -> Self {
        let ends = Arc::new(AtomicBool::new(false));
        let ended = ends.clone();
        let follow = move || {
            let mut place: Option<Place> = None;
            let (mut tried, mut tries) = (Instant::now(), 0);
            while !ended.load(Relaxed) {
                let now = wireless::place();
                let moved = now != place;
                if moved {
                    member.leave();
                    wireless::set_playing(Some(&title));
                    (place, tries) = (now, 0);
                }
                let outside = !matches!(member.state(), MemberState::Joined | MemberState::Moderator);
                if let Some(place) = place.as_ref().filter(|_| outside && (moved || tried.elapsed() > Self::AGAIN)) {
                    if tries == Self::PATIENCE {
                        alone();
                    }
                    (tried, tries) = (Instant::now(), tries + 1);
                    member.join(options(place));
                } else if !outside {
                    tries = 0;
                }
                sleep(Self::LOOK);
            }
            member.leave();
            wireless::set_playing(None);
        };
        let thread = std::thread::Builder::new().name("room of the emulation".into()).spawn(follow);
        Self { ends, thread: thread.map_err(|error| log::error!("no local play: {error}")).ok() }
    }
}

impl Drop for Air {
    fn drop(&mut self) {
        self.ends.store(true, Relaxed);
        let _ = self.thread.take().map(JoinHandle::join);
    }
}

/// The others see the name the player's own room has. This one is only a name no other has, as the room wants it.
fn options(place: &Place) -> JoinOptions {
    let console = format!("{:016x}", place.console_id);
    let (host, port) = place.address.rsplit_once(':').unwrap_or((&place.address, ""));
    JoinOptions {
        nickname: console.clone(),
        console_id_hash: console,
        server: host.to_owned(),
        port: port.parse().unwrap_or(wireless::DEFAULT_PORT),
        password: place.password.clone(),
        ..Default::default()
    }
}
