// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/dlp (dlp_clt_base, dlp_clnt, dlp_fkcl). Copyright Citra / Azahar Emulator
// Project contributors.
//! `dlp:CLNT` and `dlp:FKCL`: find servers and join one.
//!
//! A scan watches each network it hears of for a moment to get its title. A session answers what the server asks. Only
//! `dlp:CLNT` downloads: it installs the child as a title of the NAND, which the program starts then.

use super::packet::{self, BLOCK, Broadcast, ChecksumKey, FRAGMENT, Packet, Progress, kind};
use super::*;
use crate::am_install::CiaWriter;
use crate::nwm::{self, NetworkInfo, network_status};
use cal3ds_common::files;
use cal3ds_fs::aes_keys;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths::content_path;
use cal3ds_net::room::MacAddress;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

const SCAN_INTERVAL_MS: i64 = 1000;
const MIN_SCAN_INTERVAL_MS: i64 = 100;
/// How long a scan waits for a host to let us watch, and then for all of its title.
const WATCH_TIMEOUT_MS: i64 = 3000;
const TITLE_TIMEOUT_MS: i64 = 1000;
const SESSION_TIMEOUT: Duration = Duration::from_secs(3);
/// It seems to always be this on the console.
const CHANNEL_HANDLE: u16 = 0x0421;

const NOT_IDLE: ResultCode = ResultCode::new(1, ErrorModule::DLP, ErrorSummary::InvalidState, ErrorLevel::Usage);
const TIMEOUT: ResultCode =
    ResultCode::new(ErrorDescription::Timeout as u32, ErrorModule::DLP, ErrorSummary::Canceled, ErrorLevel::Status);
/// TODO of the C++: check this on a console.
const NOT_PREPARED: ResultCode = ResultCode(0xD960_AC02);

/// As `GetMyStatus` returns it, and `GetClientState` of the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ClientState {
    #[default]
    NotInitialized = 0,
    Initialized = 1,
    Scanning = 2,
    Joined = 5,
    Downloading = 6,
    WaitingForServerReady = 7,
    Complete = 9,
    /// Only a server that accepts by hand says this.
    WaitingForAccept = 64,
}
impl ClientState {
    fn of(value: u8) -> Option<Self> {
        use ClientState::*;
        [NotInitialized, Initialized, Scanning, Joined, Downloading, WaitingForServerReady, Complete]
            .into_iter()
            .find(|state| *state as u8 == value)
    }
}

/// `DLPTitleInfo`
#[derive(Clone, Copy, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct TitleInfo {
    /// Games look at this to make sure that it is their title.
    unique_id: u32,
    variation: u32,
    mac: MacAddress,
    /// Probably.
    version: u16,
    age_ratings: [u8; 16],
    short_title: [u16; 64],
    long_title: [u16; 128],
    icon: [u16; packet::ICON],
    size: u32,
    unknown: [u8; 4],
}
const _: () = assert!(size_of::<TitleInfo>() == 5032);

/// `DLPServerInfo`
#[derive(Clone, Copy, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct ServerInfo {
    mac: MacAddress,
    unknown: u8,
    /// Bars, 0 to 3.
    signal_strength: u8,
    max_clients: u8,
    clients_joined: u8,
    /// Maybe the mask of nodes.
    unknown2: u16,
    pad: u32,
    nodes: [DlpNode; nwm::MAX_NODES],
    unknown3: u32,
    unknown4: u32,
}
const _: () = assert!(size_of::<ServerInfo>() == 0x298);

#[derive(Clone, Copy, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
struct Found {
    title: TitleInfo,
    server: ServerInfo,
}

/// What a scan needs of a beacon.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Host {
    mac: MacAddress,
    max_nodes: u8,
    total_nodes: u8,
}

/// A host that a scan watches right now.
struct Watch {
    host: Host,
    /// We are in, and wait for its packets.
    is_in: bool,
    since: i64,
    /// Empty until they are there.
    packets: [Vec<u8>; packet::BROADCASTS],
}

#[derive(Default)]
struct Scan {
    is_on: bool,
    title_filter: u64,
    round_started: i64,
    /// Those of this round that are left.
    hosts: VecDeque<Host>,
    watch: Option<Watch>,
    /// Hosts that send no title, or a broken one.
    ignored: BTreeSet<MacAddress>,
}

#[derive(Default)]
struct Download {
    is_on: bool,
    units: u32,
    units_total: u32,
    block: u16,
    /// By the index in the file.
    fragments: BTreeMap<u32, Vec<u8>>,
}
impl Download {
    fn has_block(&self) -> bool {
        self.units.is_multiple_of(BLOCK) || self.units == self.units_total
    }
}

pub struct Client {
    /// In [`Dlp::clients`]. Its events have it too.
    index: usize,
    link: Link,
    state: ClientState,
    channel_handle: u16,
    /// No more hosts are looked at once so many are found, until the program deletes one.
    max_found: u32,
    found: Vec<Found>,
    /// Of `GetTitleInfoInOrder`.
    next_title: u32,
    scan: Scan,
    is_connected: bool,
    /// The event [`Events::client`] goes on, and the connection is ours.
    runs: bool,
    poll_ms: i64,
    host: MacAddress,
    key: ChecksumKey,
    download: Download,
    passphrase: [u8; 9],
}

impl Client {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            link: Link::default(),
            state: ClientState::default(),
            channel_handle: 0,
            max_found: 0,
            found: Vec::new(),
            next_title: 0,
            scan: Scan::default(),
            is_connected: false,
            runs: false,
            poll_ms: SLOW_POLL_MS,
            host: MacAddress::default(),
            key: ChecksumKey::default(),
            download: Download::default(),
            passphrase: [0; 9],
        }
    }
    pub fn save(&self, w: &mut StateWriter<'_>) {
        self.link.save(w);
        w.pod(&(self.state as u8));
        w.pod(&self.channel_handle);
        w.pod(&[self.max_found, self.next_title]);
        w.slice(&self.found);
        let scan = &self.scan;
        w.flag(scan.is_on);
        w.pod(&scan.title_filter);
        w.pod(&scan.round_started);
        w.slice(&scan.hosts.iter().copied().collect::<Vec<_>>());
        w.slice(&scan.ignored.iter().copied().collect::<Vec<_>>());
        w.flag(scan.watch.is_some());
        if let Some(watch) = &scan.watch {
            w.pod(&watch.host);
            w.flag(watch.is_in);
            w.pod(&watch.since);
            watch.packets.iter().for_each(|packet| w.slice(packet));
        }
        w.flag(self.is_connected);
        w.flag(self.runs);
        w.pod(&self.poll_ms);
        w.pod(&self.host);
        w.pod(&self.key);
        w.pod(&self.passphrase);
        let download = &self.download;
        w.flag(download.is_on);
        w.pod(&[download.units, download.units_total]);
        w.pod(&download.block);
        w.pod(&(download.fragments.len() as u32));
        for (index, data) in &download.fragments {
            w.pod(index);
            w.slice(data);
        }
    }
    pub fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.link = Link::read(r)?;
        self.state = ClientState::of(r.pod()?).ok_or(StateError::Invalid("unknown state of Download Play"))?;
        self.channel_handle = r.pod()?;
        [self.max_found, self.next_title] = r.pod()?;
        self.found = r.vec()?;
        self.scan = Scan {
            is_on: r.flag()?,
            title_filter: r.pod()?,
            round_started: r.pod()?,
            hosts: r.vec()?.into(),
            ignored: r.vec()?.into_iter().collect(),
            watch: None,
        };
        if r.flag()? {
            let (host, is_in, since) = (r.pod()?, r.flag()?, r.pod()?);
            let mut packets = <[Vec<u8>; packet::BROADCASTS]>::default();
            for packet in &mut packets {
                *packet = r.vec()?;
            }
            self.scan.watch = Some(Watch { host, is_in, since, packets });
        }
        self.is_connected = r.flag()?;
        self.runs = r.flag()?;
        self.poll_ms = r.pod()?;
        self.host = r.pod()?;
        self.key = r.pod()?;
        self.passphrase = r.pod()?;
        let is_on = r.flag()?;
        let [units, units_total] = r.pod()?;
        let block = r.pod()?;
        let fragments = (0..r.pod::<u32>()?).map(|_| Ok((r.pod()?, r.vec()?))).collect::<Result<_, StateError>>()?;
        self.download = Download { is_on, units, units_total, block, fragments };
        Ok(())
    }

    fn is_idle(&self) -> bool {
        !self.scan.is_on && !self.is_connected
    }
    fn found(&self, mac: MacAddress) -> KResult<usize> {
        self.found.iter().position(|found| found.title.mac == mac).ok_or(NO_DATA)
    }

    // The scan.

    /// The first servers of a round are looked for right away, the next ones a second later.
    pub fn scan(&mut self, m: &mut Machine, events: Events, late: i64) {
        if !self.scan.is_on {
            return;
        }
        let delay = if self.look(m) {
            (SCAN_INTERVAL_MS - (now_ms(m) - self.scan.round_started)).max(MIN_SCAN_INTERVAL_MS)
        } else {
            FAST_POLL_MS
        };
        schedule(m, events.scan, self.index as u64, delay, late);
    }
    /// Does what can be done now. Whether the round is over.
    fn look(&mut self, m: &mut Machine) -> bool {
        if self.scan.watch.is_none() && self.scan.hosts.is_empty() {
            self.scan.round_started = now_ms(m);
            let networks = uds(m, |nwm, _| nwm.uds_beacons(COMMUNICATION_ID)).unwrap_or_default();
            let host = |network: NetworkInfo| Host {
                mac: network.host_mac,
                max_nodes: network.max_nodes,
                total_nodes: network.total_nodes,
            };
            self.scan.hosts = networks.into_iter().map(host).collect();
        }
        loop {
            if let Some(watch) = self.scan.watch.take() {
                self.scan.watch = self.watch(m, watch);
                if self.scan.watch.is_some() {
                    return false;
                }
            }
            let Some(host) = self.scan.hosts.pop_front() else { return true };
            if let Ok(index) = self.found(host.mac) {
                self.found[index].server.clients_joined = host.total_nodes;
            } else if self.found.len() >= self.max_found as usize {
                self.scan.hosts.clear();
            } else if !self.scan.ignored.contains(&host.mac)
                && let Ok(Ok(())) = connect(m, host.mac, nwm::SPECTATOR)
            {
                let packets = Default::default();
                self.scan.watch = Some(Watch { host, is_in: false, since: now_ms(m), packets });
            }
        }
    }
    /// Gives the watch back while it is not over.
    fn watch(&mut self, m: &mut Machine, mut watch: Watch) -> Option<Watch> {
        let now = now_ms(m);
        if !watch.is_in {
            let status = uds(m, |nwm, _| nwm.uds_status()).unwrap_or_default().status;
            if !matches!(status, network_status::SPECTATOR | network_status::CLIENT) {
                if now - watch.since <= WATCH_TIMEOUT_MS {
                    return Some(watch);
                }
                log::error!(target: "Service.DLP", "Timed out when trying to connect to beacon");
                leave(m, false);
                return None;
            }
            if bind(m, TITLE_CHANNEL, HOST_NODE).is_err() {
                leave(m, false);
                return None;
            }
            (watch.is_in, watch.since) = (true, now);
        }

        let mac = watch.host.mac;
        let is_complete = |watch: &Watch| watch.packets.iter().all(|packet| !packet.is_empty());
        while !is_complete(&watch)
            && let Some((_, data)) = receive(m)
        {
            let slot = Packet::parse(&data, None).and_then(|packet| watch.packets.get_mut(usize::from(packet.index)));
            let Some(slot) = slot else {
                self.scan.ignored.insert(mac);
                break;
            };
            *slot = data;
        }
        let is_ignored = self.scan.ignored.contains(&mac);
        if !is_complete(&watch) && !is_ignored && now - watch.since < TITLE_TIMEOUT_MS {
            return Some(watch);
        }
        // Local wireless does not say it with the beacon.
        let username = uds(m, |nwm, _| nwm.uds_node(HOST_NODE)).ok().flatten().unwrap_or_default().username;
        leave(m, true);
        if !is_complete(&watch) {
            if watch.packets.iter().all(Vec::is_empty) {
                self.scan.ignored.insert(mac);
            }
            log::error!(target: "Service.DLP", "Connected to beacon, but could not receive all dlp packets");
            return None;
        }
        let Some(title) = Broadcast::parse(&watch.packets) else {
            log::error!(target: "Service.DLP", "The packets with the title are too short");
            self.scan.ignored.insert(mac);
            return None;
        };
        if self.scan.title_filter != 0 && title.title_id != self.scan.title_filter {
            log::warn!(target: "Service.DLP", "Got title info, but it did not match title id filter");
            return None;
        }
        self.add(watch.host, &title, username);
        if let Some(event) = &self.link.event {
            m.signal(event.id());
        }
        None
    }
    fn add(&mut self, host: Host, title: &Broadcast, username: Username) {
        let mut found = Found::zeroed();
        found.title = TitleInfo {
            // The title id without its high half and the variation.
            unique_id: title.title_id as u32 >> 8,
            mac: host.mac,
            short_title: title.short_title,
            long_title: title.long_title,
            icon: title.icon,
            size: title.transfer_size,
            ..found.title
        };
        found.server.mac = host.mac;
        found.server.signal_strength = 3;
        found.server.max_clients = host.max_nodes;
        found.server.clients_joined = host.total_nodes;
        found.server.nodes[0].username = username;
        found.server.unknown4 = 6;
        log::info!(target: "Service.DLP", "Got title info");
        self.found.push(found);
    }
    fn stop_scan(&mut self, m: &mut Machine, events: Events) {
        self.scan.is_on = false;
        self.scan.hosts.clear();
        m.timing.unschedule(events.scan, self.index as u64);
        if let Some(watch) = self.scan.watch.take() {
            leave(m, watch.is_in);
        }
    }

    // The session.

    /// The host has answered, or not in time.
    pub fn connected(&mut self, m: &mut Machine, events: Events) -> KResult {
        if uds(m, |nwm, _| nwm.uds_status()).unwrap_or_default().status != network_status::CLIENT {
            log::error!(target: "Service.DLP", "Could not connect to dlp server (timed out)");
            return Err(TIMEOUT);
        }
        self.is_connected = true;
        self.download.fragments.clear();
        self.poll_ms = SLOW_POLL_MS;
        if bind(m, CLIENT_CHANNEL, HOST_NODE).is_ok() {
            self.runs = true;
            schedule(m, events.client, self.index as u64, SLOW_POLL_MS, 0);
        }
        Ok(())
    }
    fn stop(&mut self, m: &mut Machine, events: Events) {
        m.timing.unschedule(events.client, self.index as u64);
        if std::mem::take(&mut self.runs) {
            leave(m, true);
        }
    }
    fn disconnect(&mut self, m: &mut Machine, events: Events) {
        self.is_connected = false;
        self.stop(m, events);
    }
    /// One packet at a time, or all that are there while the server distributes: also those who download nothing get the
    /// packets for the others.
    pub fn step(&mut self, m: &mut Machine, events: Events, late: i64) {
        if !self.runs {
            return;
        }
        while let Some((_, data)) = receive(m) {
            let Some(packet) = Packet::parse(&data, None) else {
                // The program still sees a connection, until it stops the session.
                log::error!(target: "Service.DLP", "Could not validate DLP packet header");
                return self.stop(m, events);
            };
            self.handle(m, &packet);
            if self.poll_ms == SLOW_POLL_MS {
                break;
            }
        }
        schedule(m, events.client, self.index as u64, self.poll_ms, late);
    }
    fn handle(&mut self, m: &mut Machine, packet: &Packet) {
        let (key, id) = (self.key, packet.id);
        let answer = |m: &mut Machine, packet: &[u8]| send(m, HOST_NODE, CLIENT_CHANNEL, packet);
        match (packet.kind, packet.index) {
            // TODO of the C++: what the two bytes are. They change with each session.
            (kind::AUTH, _) => answer(m, &packet::auth_answer(key, id, [1, 2])),
            (kind::START_DISTRIBUTION, _) => {
                self.poll_ms = FAST_POLL_MS;
                let size = self.needed_size(m);
                self.download.is_on = size.is_some();
                if let Some(size) = size {
                    log::info!(target: "Service.DLP", "Requesting game content");
                    self.state = ClientState::Downloading;
                    self.download.units = 0;
                    self.download.units_total = size.div_ceil(FRAGMENT as u32);
                    self.download.block = 0;
                } else {
                    self.state = ClientState::WaitingForServerReady;
                }
                answer(m, &packet::start_distribution_answer(key, id, size.is_some()));
            }
            (kind::DISTRIBUTE, _) => {
                if self.download.is_on
                    && let Some((index, data)) = packet::read_fragment(packet)
                {
                    self.take_fragment(m, index, data);
                }
            }
            (kind::FINISH_DISTRIBUTION, 1) => {
                let download = &self.download;
                let (has_block, needs_content) = (download.has_block(), download.is_on);
                let progress = Progress { has_block, needs_content, block: download.block.into() };
                log::debug!(target: "Service.DLP", "{progress:?}, {} / {}", download.units, download.units_total);
                answer(m, &packet::finish_distribution_answer(key, id, progress));
            }
            (kind::START_GAME, 0) => {
                self.poll_ms = SLOW_POLL_MS;
                answer(m, &packet::begin_game(key, id));
            }
            (kind::START_GAME, 1) => {
                let Some(passphrase) = packet::read_passphrase(packet) else {
                    log::error!(target: "Service.DLP", "The packet with the passphrase is too short");
                    return;
                };
                self.state = ClientState::Complete;
                self.passphrase = passphrase;
            }
            (kind, index) => log::error!(target: "Service.DLP", "Unknown packet {kind:#x} with index {index}"),
        }
    }
    /// Of the child, if it has to be downloaded.
    pub fn needed_size(&self, m: &Machine) -> Option<u32> {
        if self.index == FKCL {
            return None;
        }
        let Ok(index) = self.found(self.host) else {
            log::error!(target: "Service.DLP", "title info was not cached");
            return None;
        };
        let title = &self.found[index].title;
        let title_id = server::CHILD | u64::from(title.unique_id << 8);
        let path = content_path(&m.dirs, MediaType::Nand, title_id, 0, false);
        (path.as_os_str().is_empty() || !files::exists(&path)).then_some(title.size)
    }
    /// Lost fragments are not asked for again: the server goes on when it has sent a block, whose fragments are only
    /// counted.
    fn take_fragment(&mut self, m: &mut Machine, index: u16, data: &[u8]) {
        let download = &mut self.download;
        let index = u32::from(index) + BLOCK * u32::from(download.block);
        download.fragments.entry(index).or_insert_with(|| data.to_vec());
        download.units = download.units.wrapping_add(1);
        if download.units != download.units_total {
            if download.has_block() {
                download.block = download.block.wrapping_add(1);
            }
            return;
        }
        download.is_on = false;
        log::info!(target: "Service.DLP", "Finished downloading content. Installing...");
        let fragments = std::mem::take(&mut download.fragments);
        if fragments.len() != download.units_total as usize {
            log::warn!(
                target: "Service.DLP",
                "There was a mismatch in fragment indexes, because we did not receive all fragments {} / {}",
                fragments.len(),
                download.units_total
            );
        }
        match install(m, fragments.into_values()) {
            Ok(()) => log::info!(target: "Service.DLP", "Successfully installed DLP encrypted content"),
            Err(error) => log::error!(target: "Service.DLP", "Could not install DLP encrypted content: {error:?}"),
        }
        self.state = ClientState::WaitingForServerReady;
    }
}

/// The child is encrypted by design. It has to be decrypted for this console, so that it does not matter which kind of
/// module is on the other side.
fn install(m: &Machine, fragments: impl Iterator<Item = Vec<u8>>) -> KResult {
    let mut writer = CiaWriter::new(&m.dirs, MediaType::Nand, false);
    writer.set_compression(m.settings.compress_cia_installs);
    writer.authorize_decryption();
    let mut offset = 0;
    let result = { fragments }.try_for_each(|data| {
        writer.write(offset, &data)?;
        offset += data.len() as u64;
        Ok(())
    });
    writer.close();
    result
}
/// The console has a passphrase, which local wireless does not look at yet.
fn connect(m: &mut Machine, host_mac: MacAddress, kind: u8) -> KResult<KResult> {
    let network = NetworkInfo { host_mac, channel: 1, ..NetworkInfo::default() };
    uds(m, |nwm, m| nwm.uds_connect(m, &network, kind, &[]))
}
fn leave(m: &mut Machine, is_bound: bool) {
    if is_bound {
        unbind(m);
    }
    let _ = uds(m, |nwm, m| nwm.uds_disconnect(m));
}
fn give<T: Pod>(r: &mut Request, value: &T) {
    r.reply(ResultCode::SUCCESS, 1, 2).static_buffer(0, bytemuck::bytes_of(value).to_vec());
}

// Commands of both.
impl Dlp {
    fn initialize_client(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        max_found: u32,
        username: Username,
        objects: Vec<Option<KRef>>,
    ) -> KResult {
        let events = self.events;
        let client = self.client(r);
        client.stop_scan(m, events);
        client.disconnect(m, events);
        client.link = Link::open(m, objects, username)?;
        client.state = ClientState::Initialized;
        client.max_found = max_found;
        log::info!(target: "Service.DLP", "max beacons: {max_found}, username: {}", name_text(&username));
        r.reply_ok();
        Ok(())
    }
    pub(super) fn initialize_clnt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [_memory_size, max_found, _constant_memory_size] = args.raw()?;
        let objects = args.objects(2)?;
        let username = own_username(m);
        self.initialize_client(m, r, max_found, username, objects)
    }
    pub(super) fn initialize_fkcl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [_memory_size, max_found] = args.raw()?;
        let objects = args.objects(2)?;
        let username = own_username(m);
        self.initialize_client(m, r, max_found, username, objects)
    }
    pub(super) fn initialize_with_name_fkcl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [_memory_size, max_found] = args.raw()?;
        let username = args.raw()?;
        // Maybe the end of the name, or flags.
        args.skip(1);
        let objects = args.objects(2)?;
        self.initialize_client(m, r, max_found, username, objects)
    }
    pub(super) fn finalize_clnt(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let events = self.events;
        let client = self.client(r);
        client.state = ClientState::Initialized;
        client.stop_scan(m, events);
        client.disconnect(m, events);
        client.link.close(m);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn finalize_fkcl(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.finalize_clnt(m, r)
    }
    pub(super) fn get_channels(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.client(r).channel_handle = CHANNEL_HANDLE;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(CHANNEL_HANDLE);
        Ok(())
    }
    pub(super) fn start_scan(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let events = self.events;
        let mut args = r.args();
        // Behind these the address of a server, which the C++ does not look at, and a word that is not known.
        let (handle, title_filter) = (args.raw::<u16>()?, args.raw::<u64>()?);
        let client = self.client(r);
        if handle != client.channel_handle {
            log::error!(target: "Service.DLP", "Scan handle {handle:#x} and dlp channel handle do not match");
            return Err(NOT_IDLE);
        }
        if !client.is_idle() {
            return Err(NOT_IDLE);
        }
        client.found.clear();
        client.next_title = 0;
        client.state = ClientState::Scanning;
        client.scan = Scan { is_on: true, title_filter, ..Scan::default() };
        // Forget those that were heard of before.
        uds(m, |nwm, _| nwm.uds_beacons(COMMUNICATION_ID))?;
        schedule(m, events.scan, client.index as u64, 0, 0);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn stop_scan(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let events = self.events;
        let client = self.client(r);
        client.state = ClientState::Initialized;
        client.stop_scan(m, events);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_server_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mac = r.args().raw()?;
        let client = self.client(r);
        give(r, &client.found[client.found(mac)?].server);
        Ok(())
    }
    pub(super) fn get_title_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mac = r.args().raw()?;
        let client = self.client(r);
        give(r, &client.found[client.found(mac)?].title);
        Ok(())
    }
    pub(super) fn get_title_info_in_order(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let is_reset = r.args().raw::<u8>()? == 1;
        let client = self.client(r);
        if is_reset {
            client.next_title = 0;
        }
        give(r, &client.found.get(client.next_title as usize).ok_or(NO_DATA)?.title);
        client.next_title += 1;
        Ok(())
    }
    pub(super) fn delete_scan_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mac = r.args().raw()?;
        let client = self.client(r);
        client.found.remove(client.found(mac)?);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn start_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "StartSession");
        // Behind it which child the program wants. There is only one.
        let mac = r.args().raw()?;
        let client = self.client(r);
        if !client.is_idle() {
            return Err(NOT_IDLE);
        }
        client.found(mac)?;
        client.host = mac;
        client.key = packet::checksum_key(aes_keys::keys(), mac);
        client.state = ClientState::Joined;
        connect(m, mac, nwm::CLIENT)??;
        let event = r.sleep(m, "DLP_Clt_Base::StartSession", Some(SESSION_TIMEOUT), Wake::default());
        uds(m, |nwm, _| nwm.uds_signal_when_connected(event))
    }
    /// Always works.
    pub(super) fn stop_session(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::info!(target: "Service.DLP", "StopSession");
        let events = self.events;
        self.client(r).disconnect(m, events);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_my_status(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let client = self.client(r);
        let node = if client.is_connected { uds(m, |nwm, _| nwm.uds_status())?.network_node_id } else { 0 };
        let status = (client.state as u32) << 24 | u32::from(client.is_connected) << 16 | u32::from(node);
        let Download { units, units_total, .. } = client.download;
        // The last two are not known.
        r.reply(ResultCode::SUCCESS, 6, 0).raw([status, units_total, units, 0, 0]);
        Ok(())
    }
    pub(super) fn get_connecting_nodes(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let len = usize::from(r.args().raw::<u16>()?);
        let status = uds(m, |nwm, _| nwm.uds_status())?;
        if !self.client(r).is_connected || status.status != network_status::CLIENT {
            log::error!(target: "Service.DLP", "GetConnectingNodes called when we are not connected to a server");
        }
        let mut nodes: Vec<u16> = status.nodes.into_iter().filter(|node| *node != 0).collect();
        nodes.resize(len, 0);
        let nodes = bytemuck::cast_slice(&nodes).to_vec();
        r.reply(ResultCode::SUCCESS, 2, 2).raw(u32::from(status.total_nodes)).static_buffer(0, nodes);
        Ok(())
    }
    pub(super) fn get_node_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw::<u16>()?;
        let node = uds(m, |nwm, _| nwm.uds_node(id))?.ok_or_else(|| {
            log::error!(target: "Service.DLP", "Could not get node info for network node id {id:#x}");
            NO_DATA
        })?;
        r.reply(ResultCode::SUCCESS, 11, 0).raw(DlpNode::from(node));
        Ok(())
    }
    pub(super) fn get_wireless_reboot_passphrase(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let client = self.client(r);
        if client.state != ClientState::Complete {
            log::warn!(target: "Service.DLP", "we have not gotten the passphrase yet");
        }
        r.reply(ResultCode::SUCCESS, 4, 0).raw(client.passphrase);
        Ok(())
    }
}

/// Updates of the system from a server. This is no 3DS and never needs one, so nothing of it can start.
impl Dlp {
    /// The Download Play application asks this to learn whether it has to update.
    pub(super) fn prepare_for_system_download(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).flag(false);
        Ok(())
    }
    /// After the user has accepted the license.
    pub(super) fn start_system_download(&mut self, _: &mut Machine, _: &mut Request) -> KResult {
        log::error!(target: "Service.DLP", "Called without preparing first. We don't have a mac address!");
        Err(NOT_PREPARED)
    }
    /// Of the server.
    pub(super) fn get_cup_version(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.DLP", "(STUBBED) GetCupVersion");
        r.reply(ResultCode::SUCCESS, 3, 0).raw(0u64);
        Ok(())
    }
    pub(super) fn get_dup_availability(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.DLP", "(STUBBED) GetDupAvailability");
        r.reply(ResultCode::SUCCESS, 2, 0).raw(0u32);
        Ok(())
    }
}

#[cfg(test)]
impl Client {
    pub fn link(&self) -> &Link {
        &self.link
    }
    pub fn is_watching(&self) -> bool {
        self.scan.watch.is_some()
    }
    /// As if a beacon of it had come.
    pub fn expect_host(&mut self, m: &mut Machine, mac: MacAddress) {
        self.scan.hosts.push_back(Host { mac, max_nodes: 2, total_nodes: 1 });
        assert!(!self.look(m));
    }
    pub fn add_title(&mut self, mac: MacAddress) {
        self.found.push(Found { title: TitleInfo { mac, ..Zeroable::zeroed() }, server: Zeroable::zeroed() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::testing::Rig;

    fn client(units_total: u32) -> Client {
        let download = Download { is_on: true, units_total, ..Download::default() };
        Client { state: ClientState::Downloading, download, ..Client::new(CLNT) }
    }

    /// Only their number says when a block is over, and the first one with an index stays.
    #[test]
    fn fragments_are_counted() {
        let mut rig = Rig::new();
        let mut client = client(2 * BLOCK + 1);
        assert!(client.download.has_block());
        client.take_fragment(&mut rig.m, 1, b"first");
        client.take_fragment(&mut rig.m, 1, b"again");
        client.take_fragment(&mut rig.m, 0, b"late");
        assert_eq!((client.download.units, client.download.has_block()), (3, false));
        assert_eq!(client.download.fragments.values().collect::<Vec<_>>(), [b"late".as_slice(), b"first"]);
        (3..BLOCK as u16).for_each(|i| client.take_fragment(&mut rig.m, i, b"x"));
        assert_eq!((client.download.block, client.download.has_block()), (1, true));
        client.take_fragment(&mut rig.m, 1, b"second block");
        assert_eq!(client.download.fragments[&(BLOCK + 1)], b"second block");
        (1..BLOCK as u16).for_each(|i| client.take_fragment(&mut rig.m, i, b"x"));
        assert_eq!((client.download.block, client.state), (2, ClientState::Downloading));
    }
    /// The server has to go on even if the child is broken.
    #[test]
    fn a_child_that_cannot_be_installed() {
        let mut rig = Rig::new();
        let folder = std::env::temp_dir().join(format!("cal3ds-dlp-broken-{}", std::process::id()));
        rig.m.dirs = files::UserDirs::new(folder.clone());
        let mut client = client(2);
        client.take_fragment(&mut rig.m, 0, &[0xFF; 0x2020]);
        client.take_fragment(&mut rig.m, 0, &[0xFF; 0x2020]);
        assert_eq!((client.state, client.download.is_on), (ClientState::WaitingForServerReady, false));
        assert!(client.download.fragments.is_empty());
        let _ = std::fs::remove_dir_all(folder);
    }
}
