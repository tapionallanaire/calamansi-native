// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/dlp/dlp_srvr.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! `dlp:SRVR`: offers the child of a title to other consoles.
//!
//! The program hosts, clients come and are accepted, and `StartDistribution` asks each whether it needs the child. Who does
//! gets it in blocks of fragments, each block when it asks for it. When all have it the program calls `BeginGame`, whose
//! passphrase goes to all, and the session is over.

use super::packet::{self, BLOCK, Broadcast, ChecksumKey, FRAGMENT, Packet, kind};
use super::*;
use crate::fs::{Fs, ProgramInfo};
use crate::nwm::{BROADCAST_NODE, NetworkInfo};
use cal3ds_fs::aes_keys;
use cal3ds_fs::archive::{MediaType, Mode};
use cal3ds_fs::ncch_archive::{NcchPart, archive_path, file_path};
use cal3ds_fs::romfs_file;
use cal3ds_fs::title::{Cia, TitleMetadata, content_index};
use cal3ds_fs::title_paths::metadata_path;
use std::sync::Arc;

/// The children of all titles.
pub const CHILD: u64 = 0x0004_0001 << 32;
const BROADCAST_INTERVAL_MS: i64 = 500;

const OUT_OF_RANGE: ResultCode = ResultCode::new(
    ErrorDescription::OutOfRange as u32,
    ErrorModule::DLP,
    ErrorSummary::InvalidArgument,
    ErrorLevel::Permanent,
);

/// As `GetServerState` returns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum ServerState {
    #[default]
    NotInitialized = 0,
    Initialized = 1,
    Accepting = 2,
    /// Clients say what they need.
    WaitingForDistribution = 6,
    Distributing = 7,
    NeedToSendPassphrase = 8,
    Complete = 9,
}
impl ServerState {
    fn of(value: u8) -> Option<Self> {
        use ServerState::*;
        [NotInitialized, Initialized, Accepting, WaitingForDistribution, Distributing, NeedToSendPassphrase, Complete]
            .into_iter()
            .find(|state| *state as u8 == value)
    }
}

/// How far a client is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum PeerState {
    #[default]
    NotJoined,
    NeedsAuth,
    /// Asked, so that no client lets itself in.
    NeedsAuthAnswer,
    Accepted,
    NeedsDistributionAnswer,
    NeedsContent,
    DoesNotNeedContent,
    DistributionDone,
    SentPassphrase,
}
impl PeerState {
    const ALL: [Self; 9] = [
        Self::NotJoined,
        Self::NeedsAuth,
        Self::NeedsAuthAnswer,
        Self::Accepted,
        Self::NeedsDistributionAnswer,
        Self::NeedsContent,
        Self::DoesNotNeedContent,
        Self::DistributionDone,
        Self::SentPassphrase,
    ];
}

#[derive(Clone, Copy, Default)]
struct Peer {
    state: PeerState,
    node_id: u8,
    /// Goes up with each answer.
    sequence: u8,
    /// What the client chose for itself.
    own_id: [u8; 2],
    /// The client has all of the block before this one.
    wants_block: bool,
    /// Asked, and not answered yet.
    asked_for_block: bool,
    /// When something was sent that is repeated.
    repeated_at: i64,
    units_total: u32,
    block: u32,
    next_request: u16,
}
impl Peer {
    fn id(&self) -> [u8; 3] {
        [self.sequence, self.own_id[0], self.own_id[1]]
    }
    /// As the console says it, with the states of a client.
    fn status(&self) -> u32 {
        use client::ClientState as Seen;
        let seen = match self.state {
            PeerState::NotJoined => {
                log::warn!(target: "Service.DLP", "Trying to get LLE state of client that is not joined");
                Seen::Initialized
            }
            PeerState::NeedsAuth | PeerState::NeedsAuthAnswer => Seen::WaitingForAccept,
            PeerState::Accepted => Seen::Joined,
            PeerState::NeedsDistributionAnswer | PeerState::NeedsContent | PeerState::DoesNotNeedContent => {
                Seen::Downloading
            }
            PeerState::DistributionDone => Seen::WaitingForServerReady,
            PeerState::SentPassphrase => Seen::Complete,
        };
        let is_joined = !matches!(self.state, PeerState::NotJoined | PeerState::NeedsAuth | PeerState::NeedsAuthAnswer);
        (seen as u32) << 24 | u32::from(is_joined) << 16 | u32::from(self.node_id)
    }
    /// The server may look every millisecond, but a client gets repeated packets only every 100.
    fn is_too_soon(&mut self, now: i64) -> bool {
        let is_too_soon = now - self.repeated_at < SLOW_POLL_MS;
        if !is_too_soon {
            self.repeated_at = now;
        }
        is_too_soon
    }
    fn send(&self, m: &mut Machine, packet: &[u8]) {
        send(m, self.node_id.into(), CLIENT_CHANNEL, packet);
    }
    fn send_auth(&mut self, m: &mut Machine, key: ChecksumKey) {
        self.send(m, &packet::auth(key));
        if self.state == PeerState::NeedsAuth {
            self.state = PeerState::NeedsAuthAnswer;
        }
    }
    // TODO of the C++: a console sends the fragments to all clients at once.
    fn send_block(&mut self, m: &mut Machine, key: ChecksumKey, content: &[u8]) {
        for index in 0..BLOCK {
            let unit = self.block.wrapping_mul(BLOCK).wrapping_add(index);
            if unit == self.units_total {
                break;
            }
            let Some(rest) = content.get(unit as usize * FRAGMENT..) else {
                log::error!(target: "Service.DLP", "Frag offset is larger than the CIA size");
                break;
            };
            self.send(m, &packet::fragment(key, self.block, index as u16, &rest[..rest.len().min(FRAGMENT)]));
        }
        self.wants_block = false;
        self.asked_for_block = false;
        self.block = self.block.wrapping_add(1);
    }
}

#[derive(Default)]
pub struct Server {
    link: Link,
    state: ServerState,
    max_clients: u8,
    /// The program calls `AcceptClient` for each.
    is_manual: bool,
    key: ChecksumKey,
    /// The child, as a CIA. Empty if the title has none.
    content: Vec<u8>,
    title: [Vec<u8>; packet::BROADCASTS],
    peers: Vec<Peer>,
    is_broadcasting: bool,
    is_distributing: bool,
    waits_for_passphrase: bool,
    is_hosting: bool,
    /// The event [`Events::server`] goes on, and the network is ours.
    runs: bool,
    poll_ms: i64,
}

impl Server {
    #[cfg(test)]
    pub fn link(&self) -> &Link {
        &self.link
    }
    pub fn save(&self, w: &mut StateWriter<'_>) {
        self.link.save(w);
        w.pod(&[self.state as u8, self.max_clients]);
        let flags = [
            self.is_manual,
            self.is_broadcasting,
            self.is_distributing,
            self.waits_for_passphrase,
            self.is_hosting,
            self.runs,
        ];
        w.pod(&flags.map(u8::from));
        w.pod(&self.key);
        w.pod(&self.poll_ms);
        w.slice(&self.content);
        self.title.iter().for_each(|packet| w.slice(packet));
        w.pod(&(self.peers.len() as u32));
        for peer in &self.peers {
            w.pod(&[peer.state as u8, peer.node_id, peer.sequence]);
            w.pod(&peer.own_id);
            w.pod(&[peer.wants_block, peer.asked_for_block].map(u8::from));
            w.pod(&peer.repeated_at);
            w.pod(&[peer.units_total, peer.block]);
            w.pod(&peer.next_request);
        }
    }
    pub fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let invalid = StateError::Invalid("unknown state of Download Play");
        self.link = Link::read(r)?;
        let [state, max_clients] = r.pod()?;
        self.state = ServerState::of(state).ok_or(invalid)?;
        self.max_clients = max_clients;
        [
            self.is_manual,
            self.is_broadcasting,
            self.is_distributing,
            self.waits_for_passphrase,
            self.is_hosting,
            self.runs,
        ] = r.pod::<[u8; 6]>()?.map(|flag| flag != 0);
        self.key = r.pod()?;
        self.poll_ms = r.pod()?;
        self.content = r.vec()?;
        for packet in &mut self.title {
            *packet = r.vec()?;
        }
        let peers = (0..r.pod::<u32>()?).map(|_| {
            let [state, node_id, sequence] = r.pod()?;
            let state = *PeerState::ALL.get(usize::from(state)).ok_or(invalid)?;
            let own_id = r.pod()?;
            let [wants_block, asked_for_block] = r.pod::<[u8; 2]>()?.map(|flag| flag != 0);
            let repeated_at = r.pod()?;
            let [units_total, block] = r.pod()?;
            let next_request = r.pod()?;
            Ok(Peer {
                state,
                node_id,
                sequence,
                own_id,
                wants_block,
                asked_for_block,
                repeated_at,
                units_total,
                block,
                next_request,
            })
        });
        self.peers = peers.collect::<Result<_, StateError>>()?;
        Ok(())
    }

    fn initialize(&mut self, m: &mut Machine, link: Link, max_clients: u8, process: u32) -> KResult {
        self.link = link;
        self.max_clients = max_clients;
        // This console will be the host.
        let mac = uds(m, |nwm, m| nwm.uds_mac_address(m))?;
        self.key = packet::checksum_key(aes_keys::keys(), mac);
        let first = HOST_NODE as u8 + 1;
        let now = now_ms(m);
        let peer = |i: u8| Peer { node_id: first.wrapping_add(i), repeated_at: now, ..Peer::default() };
        self.peers = (0..max_clients).map(peer).collect();

        let (title, content) = load_child(m, process).unwrap_or_else(|| {
            log::warn!(
                target: "Service.DLP",
                "Unable to load cia file. You will not be able to perform content distribution!"
            );
            // Then the title that others see is empty.
            let (short_title, long_title, icon) = ([0; 64], [0; 128], [0; packet::ICON]);
            let sizes = (0, 0);
            let (transfer_size, required_size) = sizes;
            (
                Broadcast { title_id: 0, transfer_size, required_size, max_nodes: 0, short_title, long_title, icon },
                vec![],
            )
        });
        self.title = Broadcast { max_nodes: max_clients.wrapping_add(1), ..title }.packets(self.key);
        self.content = content;
        self.state = ServerState::Initialized;
        Ok(())
    }
    /// Sends the title, every half second until the distribution starts.
    pub fn broadcast(&mut self, m: &mut Machine, events: Events, late: i64) {
        if !self.is_broadcasting {
            return;
        }
        self.title.iter().for_each(|packet| send(m, BROADCAST_NODE, TITLE_CHANNEL, packet));
        schedule(m, events.broadcast, 0, BROADCAST_INTERVAL_MS, late);
    }
    fn stop(&mut self, m: &mut Machine, events: Events) {
        self.is_hosting = false;
        m.timing.unschedule(events.server, 0);
        if std::mem::take(&mut self.runs) {
            unbind(m);
            let _ = uds(m, |nwm, m| nwm.uds_destroy(m));
            log::info!(target: "Service.DLP", "Ended");
        }
    }

    /// What the server does each [`Self::poll_ms`]: it asks each client for what comes next and handles all answers.
    pub fn step(&mut self, m: &mut Machine, events: Events, late: i64) {
        if !self.is_hosting {
            return self.stop(m, events);
        }
        self.ask(m);
        while let Some((from, data)) = receive(m) {
            if self.handle(from, &data).is_none() {
                log::error!(target: "Service.DLP", "Dropped a damaged packet from node {from}");
            }
        }

        if self.is_distributing && !self.needs_distribution() {
            self.is_distributing = false;
            // The program calls `BeginGame` when it sees this.
            self.state = ServerState::NeedToSendPassphrase;
            self.waits_for_passphrase = true;
            self.poll_ms = SLOW_POLL_MS;
        } else if self.waits_for_passphrase && self.joined().all(|peer| peer.state == PeerState::SentPassphrase) {
            self.waits_for_passphrase = false;
            self.state = ServerState::Complete;
            // The server has to end right now. Or one client leaves, and another that wants to join the game itself comes
            // here, because this looks like the game's network. If it were only ignored, it would not try again with the
            // real one. A console does not have this problem: it uses other radio channels, and a password that keeps
            // clients of the game from joining Download Play.
            self.is_hosting = false;
            self.peers.iter_mut().for_each(|peer| peer.state = PeerState::NotJoined);
        }
        schedule(m, events.server, 0, self.poll_ms, late);
    }
    fn joined(&self) -> impl Iterator<Item = &Peer> {
        self.peers.iter().filter(|peer| peer.state != PeerState::NotJoined)
    }
    fn needs_distribution(&self) -> bool {
        self.joined().any(|peer| match peer.state {
            PeerState::NeedsContent | PeerState::DoesNotNeedContent | PeerState::NeedsDistributionAnswer => true,
            PeerState::DistributionDone => false,
            state => {
                log::warn!(
                    target: "Service.DLP",
                    "Invalid client state {state:?}, should be in content distribution phase"
                );
                false
            }
        })
    }

    fn ask(&mut self, m: &mut Machine) {
        let nodes = uds(m, |nwm, _| nwm.uds_status()).unwrap_or_default().nodes;
        let (now, key) = (now_ms(m), self.key);
        for peer in &mut self.peers {
            let is_here = nodes.get(usize::from(peer.node_id).wrapping_sub(1)).is_some_and(|node| *node != 0);
            if peer.state != PeerState::NotJoined && !is_here {
                peer.state = PeerState::NotJoined;
                log::info!(target: "Service.DLP", "Client disconnected");
            } else if peer.state == PeerState::NotJoined && is_here {
                peer.state = PeerState::NeedsAuth;
                peer.sequence = 0;
                log::info!(target: "Service.DLP", "Client connected");
            }
            match peer.state {
                PeerState::NotJoined | PeerState::Accepted | PeerState::NeedsDistributionAnswer => {}
                PeerState::NeedsAuth if self.is_manual => {}
                // The console also repeats this until there is an answer.
                PeerState::NeedsAuth | PeerState::NeedsAuthAnswer => peer.send_auth(m, key),
                PeerState::NeedsContent if peer.wants_block => peer.send_block(m, key, &self.content),
                PeerState::NeedsContent => {
                    if !peer.asked_for_block {
                        peer.send(m, &packet::finish_distribution(key, peer.id(), peer.next_request.into()));
                        peer.asked_for_block = true;
                    }
                }
                PeerState::DoesNotNeedContent => {
                    if peer.wants_block {
                        log::error!(
                            target: "Service.DLP",
                            "Got unexpected content block request when client did not request content previously"
                        );
                    } else if !peer.is_too_soon(now) {
                        peer.send(m, &packet::finish_distribution(key, peer.id(), 0));
                    }
                }
                PeerState::DistributionDone | PeerState::SentPassphrase => {
                    if !peer.is_too_soon(now) {
                        peer.send(m, &packet::begin_game(key, peer.id()));
                    }
                }
            }
        }
    }

    /// `None` for a packet that is damaged. One that comes at the wrong time is not.
    fn handle(&mut self, from: u16, data: &[u8]) -> Option<()> {
        let units_total = self.content.len().div_ceil(FRAGMENT) as u32;
        let index = peer_index(from);
        let peer = self.peers.get_mut(index).or_else(|| {
            log::error!(target: "Service.DLP", "Could not get client state from received packet's node id");
            None
        })?;
        let packet = Packet::parse(data, None)?;
        match packet.kind {
            kind::AUTH => {
                if peer.state != PeerState::NeedsAuthAnswer {
                    return Some(());
                }
                peer.own_id = packet::auth_answered(&packet)?;
                peer.state = PeerState::Accepted;
            }
            kind::START_DISTRIBUTION => {
                if peer.state != PeerState::NeedsDistributionAnswer {
                    return Some(());
                }
                let needs_content = packet::start_distribution_answered(&packet)?;
                peer.asked_for_block = false;
                peer.wants_block = needs_content;
                if needs_content {
                    peer.state = PeerState::NeedsContent;
                    self.state = ServerState::Distributing;
                    peer.block = 0;
                    peer.units_total = units_total;
                    peer.next_request = 0;
                } else {
                    // It still has to say that it is done with "downloading".
                    peer.state = PeerState::DoesNotNeedContent;
                }
            }
            kind::FINISH_DISTRIBUTION => {
                if !matches!(peer.state, PeerState::NeedsContent | PeerState::DoesNotNeedContent) {
                    return Some(());
                }
                if peer.wants_block {
                    log::warn!(
                        target: "Service.DLP",
                        "Got finish dist when client was already queued to download next block"
                    );
                    return Some(());
                }
                let progress = packet::finish_distribution_answered(&packet)?;
                if !progress.needs_content {
                    log::info!(target: "Service.DLP", "Client has finished downloading content");
                    peer.state = PeerState::DistributionDone;
                    peer.asked_for_block = false;
                } else if peer.block != progress.block {
                    if progress.has_block {
                        log::warn!(
                            target: "Service.DLP",
                            "Received out of order block request. Ignoring. ({} != {})", progress.block, peer.block
                        );
                    }
                    // Ask again, with another number as the client expects.
                    peer.asked_for_block = false;
                    peer.sequence = peer.sequence.wrapping_add(1);
                    return Some(());
                }
                peer.wants_block = progress.needs_content;
                peer.next_request = peer.next_request.wrapping_add(1);
            }
            kind::START_GAME => {
                if !matches!(peer.state, PeerState::DistributionDone | PeerState::SentPassphrase) {
                    return Some(());
                }
                if !packet::begin_game_answered(&packet)? {
                    log::warn!(target: "Service.DLP", "Client BeginGameAck unk2 is not 0x9 yet");
                    return Some(());
                }
            }
            kind::DISTRIBUTE => {
                log::error!(target: "Service.DLP", "Unexpected content distribution fragment");
                return Some(());
            }
            other => {
                log::error!(target: "Service.DLP", "Unknown packet type: {other:#x}");
                return Some(());
            }
        }
        peer.sequence = peer.sequence.wrapping_add(1);
        Some(())
    }
    /// Only the low byte of the node counts.
    fn peer(&mut self, node: u16) -> Option<&mut Peer> {
        let peer = self.peers.get_mut(peer_index(node));
        if peer.is_none() {
            log::warn!(target: "Service.DLP", "Node id out of range: {node:#x}");
        }
        peer
    }
}
fn peer_index(node: u16) -> usize {
    (node as u8).wrapping_sub(HOST_NODE as u8 + 1).into()
}

/// The child of the title that a process runs, a CIA in the RomFS of its third content, and what others see of it.
fn load_child(m: &mut Machine, process: u32) -> Option<(Broadcast, Vec<u8>)> {
    let missing = |what: &str| log::error!(target: "Service.DLP", "{what}");
    let program = m.with(|fs: &mut Fs, _| Some((fs.program(process).cloned()?, fs.archives().ncch_sources().clone())));
    let (ProgramInfo { program_id, media, .. }, sources) = program.flatten().or_else(|| {
        missing("Could not determine program id from process id");
        None
    })?;
    // A card is not asked whether it has the partition.
    if media != MediaType::GameCard && TitleMetadata::load(&metadata_path(&m.dirs, media, program_id, false)).is_err() {
        log::error!(target: "Service.DLP", "Could not get special content index from program id {program_id:#x}");
        return None;
    }
    let path = file_path(false, content_index::DLP as u32, NcchPart::RomFs, [0; 8]);
    let archive = sources.factory(&m.dirs, None, Arc::default()).open(&archive_path(program_id, media), program_id);
    let file = archive.and_then(|archive| archive.open_file(&path, Mode::READ_ONLY, 0));
    let file = file.inspect_err(|_| missing("Could not open DLP child archive")).ok()?;
    let mut romfs = vec![0; usize::try_from(file.size()).ok()?];
    let read = file.read(0, &mut romfs).ok()?;
    romfs.truncate(read);

    let title_id = program_id & 0xFFFF_FFFF | CHILD;
    let name = format!("{title_id:016x}.cia");
    log::info!(target: "Service.DLP", "Loading romfs file: {name}");
    let content = romfs_file::find(&romfs, &[&name]).filter(|child| !child.is_empty()).or_else(|| {
        missing("DLP child is missing from archive");
        None
    })?;
    let content = content.to_vec();
    drop(romfs);
    let child = Arc::new(content);
    let cia = Cia::open(child.clone()).inspect_err(|_| missing("Could not load DLP child header")).ok()?;
    let smdh = cia.smdh.as_ref().or_else(|| {
        missing("Failed to load DLP child SMDH");
        None
    })?;

    let language = m.with(|cfg: &mut Cfg, m| cfg.language(m)).unwrap_or_default();
    let mut title = Broadcast {
        title_id,
        // Without what comes behind the contents. The server still sends all of the file, but the client stops here.
        transfer_size: cia.layout.metadata.0 as u32,
        // TODO of the C++: check this on a console.
        required_size: child.len() as u32,
        max_nodes: 0,
        short_title: [0; 64],
        long_title: [0; 128],
        icon: [0; packet::ICON],
    };
    // As the SMDH has them: short and long title of each language, and the large icon. Only the first half of each title
    // goes out, because the C++ takes the number of letters for one of bytes.
    let names = smdh.raw().get(8 + usize::from(language) * 0x200..)?;
    copy_wide(&mut title.short_title[..32], names);
    copy_wide(&mut title.long_title[..64], names.get(0x80..)?);
    copy_wide(&mut title.icon, smdh.raw().get(0x24C0..)?);
    drop(cia);
    log::info!(target: "Service.DLP", "Successfully cached DLP child content");
    Some((title, Arc::unwrap_or_clone(child)))
}
fn copy_wide(out: &mut [u16], data: &[u8]) {
    out.iter_mut().zip(data.as_chunks().0).for_each(|(out, unit)| *out = u16::from_le_bytes(*unit));
}

// Commands of `dlp:SRVR`.
impl Dlp {
    pub(super) fn initialize_srvr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let username = own_username(m);
        self.initialize_server(m, r, |_| Ok(username))
    }
    pub(super) fn initialize_with_name_srvr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.initialize_server(m, r, |args| {
            let username = args.raw()?;
            args.skip(1);
            Ok(username)
        })
    }
    fn initialize_server(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        username: impl FnOnce(&mut cal3ds_kernel::ipc::Args<'_>) -> KResult<Username>,
    ) -> KResult {
        let mut args = r.args();
        let (_memory_size, max_clients, process) = (args.raw::<u32>()?, args.raw::<u8>()?, args.raw::<u32>()?);
        // Not known.
        args.skip(3);
        let username = username(&mut args)?;
        let objects = args.objects(2)?;
        self.server.stop(m, self.events);
        let link = Link::open(m, objects, username)?;
        self.server.initialize(m, link, max_clients, process)?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn finalize_srvr(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let server = &mut self.server;
        server.is_broadcasting = false;
        server.stop(m, self.events);
        server.content = Vec::new();
        server.link.close(m);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_server_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.server.state as u8);
        Ok(())
    }
    pub(super) fn start_hosting(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "StartHosting");
        let mut args = r.args();
        let (is_manual, channel) = (args.flag()?, args.raw::<u8>()?);
        self.server.is_manual = is_manual;
        if !matches!(channel, 0 | 1 | 6 | 11) {
            return Err(OUT_OF_RANGE);
        }
        self.server.stop(m, self.events);
        let network = NetworkInfo {
            max_nodes: self.server.max_clients.wrapping_add(1),
            // 0 stands for 11.
            channel,
            communication_id: COMMUNICATION_ID,
            ..NetworkInfo::default()
        };
        // The console has a passphrase, which local wireless does not look at yet.
        uds(m, |nwm, m| nwm.uds_begin_hosting(m, &network, &[]))??;

        self.server.is_broadcasting = true;
        // A session that ended in the middle of its distribution leaves these. The C++ keeps them and closes the new
        // network after a moment, because nobody in it needs anything.
        self.server.is_distributing = false;
        self.server.waits_for_passphrase = false;
        m.timing.unschedule(self.events.broadcast, 0);
        schedule(m, self.events.broadcast, 0, 0, 0);
        self.server.state = ServerState::Accepting;
        self.server.is_hosting = true;
        self.server.poll_ms = SLOW_POLL_MS;
        if bind(m, CLIENT_CHANNEL, BROADCAST_NODE).is_ok() {
            self.server.runs = true;
            schedule(m, self.events.server, 0, SLOW_POLL_MS, 0);
        }
        r.reply_ok();
        Ok(())
    }
    /// The server goes on, as in the C++. `Finalize` ends it.
    pub(super) fn end_hosting(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "EndHosting");
        self.server.is_broadcasting = false;
        self.server.state = ServerState::Initialized;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_connecting_clients(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let len: u32 = args.raw()?;
        let out = args.mapped()?;
        let nodes: Vec<u16> = self.server.joined().map(|peer| peer.node_id.into()).collect();
        out.write(0, bytemuck::cast_slice(&nodes[..nodes.len().min(len as usize)]))?;
        r.reply(ResultCode::SUCCESS, 2, 2).raw(nodes.len() as u32).mapped(&out);
        Ok(())
    }
    pub(super) fn get_client_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw::<u16>()?;
        let node = uds(m, |nwm, _| nwm.uds_node(id))?.ok_or_else(|| {
            log::error!(target: "Service.DLP", "Could not get node info for network node id {id:#x}");
            NO_DATA
        })?;
        // A program should not use what it gets of the host. It is there all the same.
        let result = if id == HOST_NODE { NO_DATA } else { ResultCode::SUCCESS };
        r.reply(result, 11, 0).raw(DlpNode::from(node));
        Ok(())
    }
    pub(super) fn get_client_state(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        // TODO of the C++: whether this is the answer for a node that has not joined yet, too.
        let peer = *self.server.peer(r.args().raw()?).ok_or(NO_DATA)?;
        let done = peer.block.wrapping_mul(BLOCK);
        r.reply(ResultCode::SUCCESS, 6, 0).raw([peer.status(), peer.units_total, done, 0, 0]);
        Ok(())
    }
    pub(super) fn start_distribution(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "StartDistribution");
        let server = &mut self.server;
        // The console goes on with this.
        server.is_broadcasting = false;
        server.is_distributing = true;
        server.waits_for_passphrase = false;
        server.poll_ms = FAST_POLL_MS;
        server.state = ServerState::WaitingForDistribution;
        for peer in server.peers.iter_mut().filter(|peer| peer.state != PeerState::NotJoined) {
            if peer.state != PeerState::Accepted {
                log::error!(target: "Service.DLP", "Client was not ready start distribution");
            }
            peer.state = PeerState::NeedsDistributionAnswer;
            peer.send(m, &packet::start_distribution(server.key, peer.id()));
        }
        r.reply_ok();
        Ok(())
    }
    pub(super) fn begin_game(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "BeginGame");
        let passphrase: [u8; 9] = r.args().raw()?;
        let server = &mut self.server;
        for peer in server.peers.iter_mut().filter(|peer| peer.state != PeerState::NotJoined) {
            // TODO of the C++: the real errors.
            if peer.state != PeerState::DistributionDone {
                log::error!(target: "Service.DLP", "Client is not ready to begin the game (state: {:?})", peer.state);
                return Err(ResultCode::UNKNOWN);
            }
            peer.send(m, &packet::begin_game_final(server.key, peer.id(), passphrase));
            peer.state = PeerState::SentPassphrase;
        }
        server.waits_for_passphrase = true;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn accept_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "AcceptClient");
        let key = self.server.key;
        // TODO of the C++: the real error, here and below.
        self.server.peer(r.args().raw()?).ok_or(ResultCode::UNKNOWN)?.send_auth(m, key);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn disconnect_client(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "DisconnectClient");
        let node = r.args().raw()?;
        self.server.peer(node).ok_or(ResultCode::UNKNOWN)?;
        let _ = uds(m, |nwm, m| nwm.uds_eject(m, node))?;
        r.reply_ok();
        Ok(())
    }
    /// Whether a process runs a title that came through Download Play.
    pub(super) fn is_child(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let process = r.args().raw::<u32>()?;
        let program = m.with(|fs: &mut Fs, _| fs.program(process).map(|program| program.program_id)).flatten();
        let is_child = program.is_some_and(|program_id| {
            let high = (program_id >> 32) as u32;
            high & 0xFFFF_C000 == 0x0004_0000 && high & 0xFFFF == 1
        });
        match program {
            Some(id) => log::info!(target: "Service.DLP", "Checked on title {id:016x}. Is child: {is_child}"),
            None => log::error!(
                target: "Service.DLP",
                "Could not determine program id from process id. (process id not found: {process:x})"
            ),
        }
        r.reply(ResultCode::SUCCESS, 2, 0).flag(is_child);
        Ok(())
    }
    /// This is no 3DS, so nothing has to be updated.
    pub(super) fn get_dup_notice_need(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ChecksumKey = [1, 2, 3, 4];

    fn server(state: PeerState) -> Server {
        let peer = Peer { state, node_id: 2, sequence: 5, asked_for_block: true, block: 3, ..Peer::default() };
        Server { peers: vec![peer], content: vec![0; 1441], ..Server::default() }
    }
    fn progress(has_block: bool, needs_content: bool, block: u32) -> Vec<u8> {
        packet::finish_distribution_answer(KEY, [5, 1, 2], packet::Progress { has_block, needs_content, block })
    }

    #[test]
    fn blocks_go_out_when_the_client_wants_them() {
        let mut server = server(PeerState::NeedsDistributionAnswer);
        assert_eq!(server.handle(2, &packet::start_distribution_answer(KEY, [5, 1, 2], true)), Some(()));
        let peer = server.peers[0];
        assert_eq!((peer.state, server.state), (PeerState::NeedsContent, ServerState::Distributing));
        assert_eq!((peer.wants_block, peer.asked_for_block, peer.block, peer.units_total), (true, false, 0, 2));
        assert_eq!((peer.sequence, peer.next_request), (6, 0));
        // An answer to nothing.
        assert_eq!(server.handle(2, &progress(true, true, 0)), Some(()));
        assert_eq!(server.peers[0].sequence, 6);
    }
    #[test]
    fn a_client_that_is_behind_is_asked_again() {
        let mut server = server(PeerState::NeedsContent);
        for has_block in [false, true] {
            server.peers[0].asked_for_block = true;
            let before = server.peers[0].sequence;
            server.handle(2, &progress(has_block, true, 2)).unwrap();
            let peer = server.peers[0];
            assert_eq!((peer.wants_block, peer.asked_for_block, peer.next_request), (false, false, 0));
            assert_eq!(peer.sequence, before + 1);
        }
        server.handle(2, &progress(false, true, 3)).unwrap();
        assert_eq!((server.peers[0].wants_block, server.peers[0].next_request), (true, 1));
        server.peers[0].wants_block = false;
        // It has all, whichever block it names.
        server.handle(2, &progress(true, false, 9)).unwrap();
        assert_eq!((server.peers[0].state, server.peers[0].wants_block), (PeerState::DistributionDone, false));
    }
    #[test]
    fn packets_at_the_wrong_time_or_of_nobody() {
        let mut server = server(PeerState::Accepted);
        for packet in [
            packet::auth_answer(KEY, [0; 3], [8, 8]),
            packet::start_distribution_answer(KEY, [0; 3], true),
            progress(true, true, 0),
            packet::begin_game(KEY, [0; 3]),
            packet::fragment(KEY, 0, 0, &[1]),
        ] {
            assert_eq!(server.handle(2, &packet), Some(()));
            assert_eq!(server.handle(1, &packet), None);
            assert_eq!(server.handle(3, &packet), None);
        }
        assert_eq!((server.peers[0].state, server.peers[0].sequence), (PeerState::Accepted, 5));
        assert_eq!(server.peers[0].own_id, [0; 2]);
        assert_eq!(server.handle(2, &[1; 4]), None);

        server.peers[0].state = PeerState::NeedsAuthAnswer;
        server.handle(2, &packet::auth_answer(KEY, [0; 3], [8, 9])).unwrap();
        assert_eq!((server.peers[0].state, server.peers[0].id()), (PeerState::Accepted, [6, 8, 9]));
    }
}
