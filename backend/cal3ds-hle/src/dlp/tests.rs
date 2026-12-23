// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-dlp`: consoles in a room of this device. One has a title with a child, one downloads it, and one joins
//! without. All keys, certificates and titles here are made up.

use super::client::ClientState;
use super::*;
use crate::fs::{Fs, ProgramInfo};
use crate::services::testing::Rig;
use aes::Aes128;
use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
use cal3ds_api::{ObjId, StateMode};
use cal3ds_common::files::{UserDirs, UserPath, open_random};
use cal3ds_fs::aes_keys::{KEYS_FILE, init_keys, keys};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::ecc;
use cal3ds_fs::rsa::RsaKey;
use cal3ds_fs::title::{Cia, Content, TitleMetadata, public_key_type, signature_type};
use cal3ds_fs::title_paths::{content_path, metadata_path};
use cal3ds_fs::unique::{UniqueFile, open_unique_crypto, path as unique_path};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, copy_handles, header, mapped_buffer};
use cal3ds_kernel::objects::{Event, Reset, Thread, ThreadStatus};
use cal3ds_kernel::process::Process;
use cal3ds_net::room::{MacAddress, Room, RoomInfo, RoomOptions};
use cal3ds_net::room_member::{JoinOptions, RoomMember};
use num_bigint::BigUint;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

type Words = [u32; COMMAND_WORDS];
const OUT: u32 = 0x1000;
const PATIENCE: Duration = Duration::from_secs(60);
const GAME: u64 = 0x0004_0000_0F70_0A00;
const CHILD: u64 = 0x0004_0001_0F70_0A00;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("cal3ds-dlp-{}-{number}", std::process::id())))
    }
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.clone())
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn member(room: &Room, name: &str) -> Arc<RoomMember> {
    let member = RoomMember::new();
    member.join(JoinOptions {
        nickname: name.into(),
        console_id_hash: format!("hash of {name}"),
        port: room.info().port,
        ..JoinOptions::default()
    });
    let start = Instant::now();
    while !member.is_connected() {
        assert!(start.elapsed() < PATIENCE, "the room does not answer");
        std::thread::sleep(Duration::from_millis(1));
    }
    member
}

struct Console {
    rig: Rig,
    dlp: KRef,
    /// What `Initialize` gets.
    objects: [u32; 3],
    event: ObjId,
    folder: Folder,
}
impl Console {
    fn new(member: Option<Arc<RoomMember>>, port: &str, name: &str) -> Self {
        let folder = Folder::new();
        let mut rig = Rig::new();
        rig.m.dirs = folder.dirs();
        if let Some(member) = member {
            rig.m.ext.insert(member);
        }
        install::<Cfg>(&mut rig.m);
        rig.m.with(|cfg: &mut Cfg, _| cfg.config().set_username(name));
        install::<Fs>(&mut rig.m);
        install::<Nwm>(&mut rig.m);
        install::<Dlp>(&mut rig.m);
        let dlp = rig.connect(port).unwrap();
        let rw = perm::READ | perm::WRITE;
        let memory = rig.m.kernel.create_shared_memory(None, 0x1000, rw, rw, VAddr(0), RegionId::Base, "DLP").unwrap();
        let event = rig.m.kernel.create_event(Reset::OneShot, "DLP");
        let objects = [copy_handles(2), rig.give(&memory), rig.give(&event)];
        Self { rig, dlp, objects, event: event.id(), folder }
    }
    fn process(&self) -> u32 {
        self.rig.m.kernel.get::<Process>(self.rig.process).unwrap().id
    }
    fn send(&mut self, id: u16, normal: &[u32], translate: &[u32]) {
        self.rig.receive_static(0, 0x2000, self.rig.memory().offset(OUT));
        let mut words = vec![header(id, normal.len() as u32, translate.len() as u32)];
        words.extend(normal.iter().chain(translate));
        self.rig.send(&self.dlp, &words);
    }
    fn call(&mut self, id: u16, normal: &[u32]) -> Words {
        self.send(id, normal, &[]);
        self.rig.reply_after(40_000)
    }
    /// With the objects of `Initialize`.
    fn open(&mut self, id: u16, normal: &[u32]) {
        self.send(id, normal, &self.objects.clone());
        assert_eq!(self.rig.reply_after(40_000)[..2], [header(id, 1, 0), 0]);
    }
    fn ok(&mut self, id: u16, normal: &[u32]) -> Words {
        let reply = self.call(id, normal);
        assert_eq!(reply[1], 0, "command {id:#x}");
        reply
    }
    fn out(&self, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        self.rig.space().read_block(self.rig.memory().offset(OUT), &mut data);
        data
    }
    fn sleeps(&self) -> bool {
        self.rig.m.kernel.get::<Thread>(self.rig.thread).unwrap().status == ThreadStatus::WaitHle
    }
    fn dlp<R>(&mut self, f: impl FnOnce(&mut Dlp, &mut Machine) -> R) -> R {
        self.rig.m.with(f).unwrap()
    }
    fn mac(&mut self) -> MacAddress {
        uds(&mut self.rig.m, |nwm, m| nwm.uds_mac_address(m)).unwrap()
    }
    /// `GetServerState`
    fn server_state(&mut self) -> u32 {
        self.ok(3, &[])[2]
    }
    /// State, connection, node, units in total and units that are there, from `GetMyStatus`.
    fn status(&mut self, id: u16) -> (u32, bool, u16, [u32; 2]) {
        let reply = self.ok(id, &[]);
        assert_eq!((reply[0], reply[5..7].to_vec()), (header(id, 6, 0), vec![0, 0]));
        (reply[2] >> 24, reply[2] >> 16 & 0xFF != 0, reply[2] as u16, [reply[3], reply[4]])
    }
    fn clients(&mut self) -> Vec<u16> {
        let to = self.rig.memory().offset(OUT);
        self.rig.space().write_block(to, &[0xEE; 0x10]);
        self.send(0xB, &[2], &[mapped_buffer(4, 2), to.0]);
        let reply = self.rig.reply_after(40_000);
        assert_eq!(reply[..2], [header(0xB, 2, 2), 0]);
        assert_eq!(self.out(6)[4..], [0xEE; 2]);
        bytemuck::pod_collect_to_vec(&self.out(2 * reply[2].min(2) as usize))
    }
}
fn step(consoles: &mut [&mut Console]) {
    consoles.iter_mut().for_each(|console| {
        console.rig.reply_after(1_000_000);
    });
    std::thread::sleep(Duration::from_millis(1));
}
fn settle(what: &str, consoles: &mut [&mut Console], mut done: impl FnMut(&mut [&mut Console]) -> bool) {
    let start = Instant::now();
    while !done(consoles) {
        assert!(start.elapsed() < PATIENCE, "{what}");
        step(consoles);
    }
}
fn mac_words(mac: MacAddress) -> [u32; 2] {
    let mut bytes = [0; 8];
    bytes[..6].copy_from_slice(&mac);
    bytemuck::cast(bytes)
}
fn wide(text: &str, len: usize) -> Vec<u8> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.resize(len, 0);
    bytemuck::cast_slice(&units).to_vec()
}
fn name(text: &str) -> Username {
    bytemuck::pod_read_unaligned(&wide(text, 10))
}

// A title with a child.

fn put(out: &mut [u8], at: usize, data: &[u8]) {
    out[at..at + data.len()].copy_from_slice(data);
}
fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31) as u8 ^ (i >> 8) as u8 ^ (i >> 16) as u8).wrapping_add(seed)).collect()
}
fn hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}
/// From many small primes: worth nothing, but an RSA key like any other.
fn rsa(bits: usize, start: u64) -> RsaKey {
    const EXPONENT: u64 = 0x10001;
    // By trial division, so the primes are of 32 bits.
    let is_prime = |n: &u64| (3..=n.isqrt()).step_by(2).all(|divisor| !n.is_multiple_of(divisor));
    let primes = (0..).map(|i| start - 2 * i).filter(|n| (n - 1) % EXPONENT != 0).filter(is_prime).take(bits / 32);
    let (modulus, phi) = primes
        .fold((BigUint::from(1u8), BigUint::from(1u8)), |(modulus, phi), prime| (modulus * prime, phi * (prime - 1)));
    let private = (1..EXPONENT).map(|k| &phi * k + 1u8).find(|n| n % EXPONENT == BigUint::ZERO).unwrap() / EXPONENT;
    RsaKey { modulus: modulus.to_bytes_be(), exponent: vec![1, 0, 1], private: Some(private.to_bytes_be()) }
}
struct Signers {
    root: RsaKey,
    /// Of all else.
    other: RsaKey,
    consoles: ecc::PrivateKey,
}
impl Signers {
    fn new() -> Self {
        Self { root: rsa(4096, 0xFFFF_FFFF), other: rsa(2048, 0xFFF0_0001), consoles: ecc::PrivateKey::generate() }
    }
    fn key_file(&self) -> String {
        let [generator, common, slot, dlp, iv] = [1, 2, 3, 4, 5].map(|seed| hex(&pattern(seed * 40, 16)));
        let (root, other) = (hex(&self.root.modulus), hex(&self.other.modulus));
        let consoles = hex(&self.consoles.public().to_bytes());
        format!(
            ":AES\ngeneratorConstant={generator}\ncommon0={common}\nslot0x3DKeyX={slot}\nslot0x39KeyX={slot}\n\
             dlpKeyY={dlp}\ndlpChecksumModIv={iv}\notpKey={iv}\notpIV={iv}\n\
             :ECC\nrootPublicXY={consoles}\n:RSA\nesRootExp=010001\nesRootMod={root}\n\
             ncchCfaExp=010001\nncchCfaMod={other}\n"
        )
    }
    /// `otp.bin` of a console. A child is stored so that only that one can read it.
    fn otp(&self) -> Vec<u8> {
        let private = [0x31; 0x20];
        let mut certificate = [0; 0x100];
        put(&mut certificate, 0, b"Nintendo CA - G3_NintendoCTR2prod");
        certificate[0x43] = 2;
        put(&mut certificate, 0x44, b"CT0000BEEF-00");
        put(&mut certificate, 0x88, &ecc::PrivateKey::new(&private, true).public().to_bytes());
        let mut otp = vec![0; 0xE0];
        put(&mut otp, 0, &[0x0F, 0xB0, 0xAD, 0xDE, 0xEF, 0xBE]);
        otp[0x18] = 5;
        put(&mut otp, 0x24, &private);
        put(&mut otp, 0x44, &self.consoles.sign(&certificate).to_bytes());
        let hash = Sha256::digest(&otp);
        [&otp[..], &hash].concat()
    }
    fn sign(key: &RsaKey, body: &[u8]) -> Vec<u8> {
        let is_long = key.modulus.len() == 0x200;
        let kind = if is_long { signature_type::RSA_4096_SHA256 } else { signature_type::RSA_2048_SHA256 };
        let mut out = [&kind.to_be_bytes()[..], &key.sign(body).unwrap()].concat();
        out.resize(out.len().next_multiple_of(0x40), 0);
        [&out, body].concat()
    }
    fn certificate(&self, issuer: &str, name: &str, signer: &RsaKey) -> Vec<u8> {
        let mut body = vec![0; 0x88 + 0x100 + 0x38];
        put(&mut body, 0, issuer.as_bytes());
        put(&mut body, 0x40, &public_key_type::RSA_2048.to_be_bytes());
        put(&mut body, 0x44, name.as_bytes());
        put(&mut body, 0x88, &self.other.modulus);
        put(&mut body, 0x188, &[0, 1, 0, 1]);
        Self::sign(signer, &body)
    }
    /// `content` is data without a program.
    fn child(&self, content: &[u8]) -> Vec<u8> {
        const CA: &str = "Root-CA00000001";
        const TITLE_KEY: [u8; 16] = *b"key of the child";
        let encrypt = |key: [u8; 16], iv: [u8; 16], data: &[u8]| {
            let mut out = data.to_vec();
            let cipher = cbc::Encryptor::<Aes128>::new(&key.into(), &iv.into());
            cipher.encrypt_padded_mut::<NoPadding>(&mut out, data.len()).unwrap();
            out
        };
        let certificates = [
            self.certificate("Root", "CA00000001", &self.root),
            self.certificate(CA, "XS00000001", &self.other),
            self.certificate(CA, "CP00000001", &self.other),
        ];

        let mut ticket = [0; 0x164 + 0x28];
        put(&mut ticket, 0, format!("{CA}-XS00000001").as_bytes());
        ticket[0x7C] = 1;
        let mut iv = [0; 16];
        put(&mut iv, 0, &CHILD.to_be_bytes());
        put(&mut ticket, 0x7F, &encrypt(keys().common(0).unwrap(), iv, &TITLE_KEY));
        put(&mut ticket, 0x9C, &CHILD.to_be_bytes());
        put(&mut ticket, 0x164 + 4, &0x28u32.to_be_bytes());
        let ticket = Self::sign(&self.other, &ticket);

        let contents = [Content {
            kind: Content::ENCRYPTED,
            size: content.len() as u64,
            hash: Sha256::digest(content).into(),
            ..Content::default()
        }];
        let mut tmd = metadata(CHILD, &contents);
        tmd.issuer = format!("{CA}-CP00000001");
        // Saving makes the hashes, which are signed.
        let mut tmd = TitleMetadata::parse(&tmd.to_bytes()).unwrap();
        tmd.signature = self.other.sign(tmd.signed_data()).unwrap();
        let tmd = tmd.to_bytes();

        let mut head = vec![0; 0x2020];
        head[0x20] = 0x80;
        let content = encrypt(TITLE_KEY, [0; 16], content);
        let meta = [vec![0; 0x400], smdh()].concat();
        let certificates = certificates.concat();
        let sections = [&certificates, &ticket, &tmd, &meta];
        [8, 0xC, 0x10, 0x14]
            .into_iter()
            .zip(sections)
            .for_each(|(at, section)| put(&mut head, at, &(section.len() as u32).to_le_bytes()));
        put(&mut head, 0, &0x2020u32.to_le_bytes());
        put(&mut head, 0x18, &(content.len() as u64).to_le_bytes());
        let mut out = Vec::new();
        for section in [&head, &certificates, &ticket, &tmd, &content, &meta] {
            out.resize(out.len().next_multiple_of(0x40), 0);
            out.extend_from_slice(section);
        }
        out
    }
    /// An NCCH of data, for the child.
    fn data(&self, len: usize) -> Vec<u8> {
        let mut data = ncch(CHILD, &pattern(9, len));
        let signature = self.other.sign(&data[0x100..0x200]).unwrap();
        put(&mut data, 0, &signature);
        data
    }
}
fn metadata(title_id: u64, contents: &[Content]) -> TitleMetadata {
    let mut empty = signature_type::RSA_2048_SHA256.to_be_bytes().to_vec();
    empty.resize(0x140 + 0x9C4, 0);
    let mut tmd = TitleMetadata::parse(&empty).unwrap();
    (tmd.title_id, tmd.format_version, tmd.contents) = (title_id, 1, contents.to_vec());
    tmd
}
const SHORT: &str = "A name of forty letters, more than half..";
const LONG: &str = "A description that is longer than sixty-four letters, of which the C++ only sends half";
fn smdh() -> Vec<u8> {
    let mut data = pattern(3, 0x36C0);
    put(&mut data, 0, b"SMDH");
    // English.
    put(&mut data, 8 + 0x200, &wide(SHORT, 64));
    put(&mut data, 8 + 0x200 + 0x80, &wide(LONG, 128));
    data
}
/// Not encrypted, with a RomFS behind the header.
fn ncch(title_id: u64, romfs: &[u8]) -> Vec<u8> {
    let mut data = vec![0; 0x200];
    data.extend([0; 0x1000]);
    data.extend(romfs);
    data.resize(data.len().next_multiple_of(0x200), 0);
    let units = data.len() as u32 / 0x200;
    put(&mut data, 0x100, b"NCCH");
    put(&mut data, 0x104, &units.to_le_bytes());
    put(&mut data, 0x108, &title_id.to_le_bytes());
    put(&mut data, 0x118, &title_id.to_le_bytes());
    put(&mut data, 0x18D, &[1, 0, 4]);
    put(&mut data, 0x1B0, bytemuck::cast_slice(&[1, units - 1]));
    data
}
/// With one file.
fn romfs(name: &str, content: &[u8]) -> Vec<u8> {
    let name = wide(name, name.len());
    let files = 0x28 + 0x18;
    let data = files + 0x20 + name.len() as u32;
    let words = |words: &[u32]| bytemuck::cast_slice(words).to_vec();
    const NONE: u32 = u32::MAX;
    [
        words(&[0x28, NONE, 0, 0x28, 0x18, NONE, 0, files, data - files, data]),
        words(&[0, NONE, NONE, 0, NONE, 0]),
        words(&[0, NONE, 0, 0, content.len() as u32, 0, NONE, name.len() as u32]),
        name,
        content.to_vec(),
    ]
    .concat()
}
/// Installs a title whose third content has the child, and says that it runs.
fn run_game(console: &mut Console, child: &[u8]) {
    let dirs = console.folder.dirs();
    let content = |i: u16| Content { id: i.into(), index: i, ..Content::default() };
    let path = metadata_path(&dirs, MediaType::Nand, GAME, false);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, metadata(GAME, &[content(0), content(1), content(2)]).to_bytes()).unwrap();
    let path = content_path(&dirs, MediaType::Nand, GAME, 2, false);
    std::fs::write(&path, ncch(GAME, &romfs(&format!("{CHILD:016x}.cia"), child))).unwrap();
    let info = ProgramInfo { program_id: GAME, ext_data_id: 0, media: MediaType::Nand, path };
    let process = console.process();
    console.rig.m.with(|fs: &mut Fs, _| fs.register_program(process, info)).unwrap();
}

/// Saves, destroys and loads the state. All that is cut off is an error.
fn save_and_load(console: &mut Console) {
    let save = |dlp: &Dlp| {
        let mut state = Vec::new();
        dlp.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        state
    };
    console.dlp(|dlp, _| {
        let mut table = Vec::new();
        let links = [&dlp.server.link(), &dlp.clients[0].link(), &dlp.clients[1].link()];
        for object in links.iter().flat_map(|link| [&link.memory, &link.uds_memory, &link.event]).flatten() {
            let index = object.id().index as usize;
            table.resize(table.len().max(index + 1), None);
            table[index] = Some(object.clone());
        }
        let state = save(dlp);
        let clients = [CLNT, FKCL].map(client::Client::new);
        let mut other = Dlp { events: dlp.events, server: Server::default(), clients };
        for len in (0..state.len()).step_by(state.len() / 100 + 1) {
            let mut r = StateReader::new(&state[..len], StateMode::SaveState);
            r.set_objects(table.clone());
            assert!(other.load(&mut r).is_err(), "{len}");
        }
        let mut r = StateReader::new(&state, StateMode::SaveState);
        r.set_objects(table);
        other.load(&mut r).unwrap();
        assert!(save(&other) == state);
        *dlp = other;
    });
}

/// The keys of the process are read once, so this test has a process of its own.
#[test]
fn a_child_goes_from_console_to_console() {
    const OWN_PROCESS: &str = "CAL3DS_TEST_DLP_KEYS";
    if std::env::var_os(OWN_PROCESS).is_none() {
        let mut test = std::process::Command::new(std::env::current_exe().unwrap());
        test.args(["--exact", "dlp::tests::a_child_goes_from_console_to_console", "--nocapture"]).env(OWN_PROCESS, "1");
        assert!(test.status().unwrap().success());
        return;
    }
    let signers = Signers::new();
    let folder = Folder::new();
    let path = folder.dirs().path(UserPath::SysData);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join(KEYS_FILE), signers.key_file()).unwrap();
    init_keys(&folder.dirs());
    assert!(keys().dlp_nfc(false).is_some() && keys().dlp_checksum_iv().is_some());

    let info = RoomInfo { name: "Room".into(), member_slots: 8, ..RoomInfo::default() };
    let room = Room::create(RoomOptions { info, bind_address: "127.0.0.1".into(), ..RoomOptions::default() }).unwrap();
    // Three blocks, the last one not whole.
    let content = signers.data(600_000);
    let child = signers.child(&content);
    let contents_end = Cia::open(Arc::new(child.clone())).unwrap().layout.metadata.0 as u32;
    let units = contents_end.div_ceil(1440);
    assert!(units > 2 * packet::BLOCK && units < (child.len() as u32).div_ceil(1440));

    let host = &mut Console::new(Some(member(&room, "Host")), "dlp:SRVR", "Host");
    run_game(host, &child);
    let process = host.process();
    host.open(1, &[0x1000, 3, process, 0, 0, 0]);
    assert_eq!(host.server_state(), 1);
    // Whoever comes is accepted by hand.
    host.ok(5, &[1, 6]);
    assert_eq!(host.server_state(), 2);

    let loader = &mut Console::new(Some(member(&room, "Loader")), "dlp:CLNT", "Loader");
    let path = unique_path(&loader.folder.dirs(), UniqueFile::Otp);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, signers.otp()).unwrap();
    // Reads it.
    let console = UniqueData::load(&loader.folder.dirs());
    assert!(console.crypto().is_some());
    let guest = &mut Console::new(Some(member(&room, "Guest")), "dlp:FKCL", "not this");
    let mut words = vec![0x1000, 4];
    words.extend_from_slice(bytemuck::cast_slice(&wide("Guest", 10)));
    words.push(0);
    guest.open(0x11, &words);

    // The last one that is initialized is the console of this process.
    loader.open(1, &[0x1000, 4, 0]);

    // Both find it. The third one looks for another title.
    let (host_mac, no_mac) = (mac_words(host.mac()), [0, 0]);
    let scan = |console: &mut Console, title: u64| {
        assert_eq!(console.ok(4, &[])[2], 0x421);
        console.ok(5, &[0x421, title as u32, (title >> 32) as u32, no_mac[0], no_mac[1], 0]);
    };
    scan(loader, 0);
    scan(guest, CHILD);
    assert_eq!(loader.status(0xE).0, ClientState::Scanning as u32);
    settle("no title is found", &mut [host, loader, guest], |consoles| {
        consoles[1..].iter_mut().all(|console| console.call(9, &[1])[1] == 0)
    });
    for console in [&mut *loader, &mut *guest] {
        assert!(console.rig.m.kernel.get::<Event>(console.event).unwrap().signalled);
        assert_eq!(console.ok(9, &[1])[0], header(9, 1, 2));
        let title = console.out(5032);
        assert_eq!(console.call(9, &[0])[1], NO_DATA.0);
        console.ok(8, &[host_mac[0], host_mac[1], 0, 0]);
        assert_eq!(console.out(5032), title);
        assert_eq!(title[..4], 0x0F_700A_u32.to_le_bytes());
        assert_eq!(title[8..14], bytemuck::bytes_of(&host_mac)[..6]);
        assert_eq!(title[0x20..0xA0], [&wide(SHORT, 64)[..64], &[0; 64]].concat());
        assert_eq!(title[0xA0..0x1A0], [&wide(LONG, 128)[..128], &[0; 128]].concat());
        assert_eq!(title[0x1A0..0x13A0], smdh()[0x24C0..]);
        assert_eq!(title[0x13A0..], [contents_end, 0].map(u32::to_le_bytes).concat());

        console.ok(7, &host_mac);
        let server = console.out(0x298);
        assert_eq!(server[..6], title[8..14]);
        assert_eq!(server[6..12], [0, 3, 4, 1, 0, 0]);
        assert_eq!(server[0x10 + 0xC..0x10 + 0x20], wide("Host", 10));
        assert_eq!(server[0x294..], 6u32.to_le_bytes());
        // Not while it scans.
        assert_eq!(console.call(5, &[0x421, 0, 0, 0, 0, 0])[1], NOT_IDLE);
        console.ok(6, &[]);
    }
    // Those who only watched are gone.
    settle("a scan stays", &mut [host, loader, guest], |consoles| consoles[0].clients().is_empty());

    // Join.
    for (console, id) in [(&mut *loader, 0xD), (&mut *guest, 0xB)] {
        console.send(id, &[host_mac[0], host_mac[1], CHILD as u32, (CHILD >> 32) as u32], &[]);
        assert!(console.sleeps());
        settle("the host does not answer", &mut [host, console], |consoles| !consoles[1].sleeps());
        assert_eq!(console.rig.reply_after(40_000)[..2], [header(id, 1, 0), 0]);
    }
    let state_of = |host: &mut Console, id: u32| {
        let reply = host.ok(0xD, &[id]);
        (reply[2] >> 24, reply[2] >> 16 & 0xFF, reply[2] & 0xFFFF, reply[3], reply[4])
    };
    settle("they do not join", &mut [host, loader, guest], |consoles| consoles[0].clients() == [2, 3]);
    // Not accepted yet, and nobody comes in alone.
    (0..250).for_each(|_| step(&mut [host, loader, guest]));
    assert_eq!(state_of(host, 2), (64, 0, 2, 0, 0));
    host.ok(9, &[2]);
    host.ok(9, &[3]);
    settle("they are not accepted", &mut [host, loader, guest], |consoles| {
        [2, 3].iter().all(|id| state_of(consoles[0], *id) == (5, 1, *id, 0, 0))
    });
    for (id, user) in [(2, "Loader"), (3, "Guest")] {
        let reply = host.ok(0xC, &[id]);
        let node: DlpNode = bytemuck::pod_read_unaligned(bytemuck::cast_slice(&reply[2..12]));
        assert_eq!((reply[0], node.username, node.network_node_id), (header(0xC, 11, 0), name(user), id));
    }
    let reply = host.call(0xC, &[1]);
    assert_eq!(reply[..2], [header(0xC, 11, 0), NO_DATA.0]);
    assert_eq!(loader.status(0xE), (5, true, 2, [0, 0]));
    let reply = loader.ok(0xF, &[4]);
    assert_eq!((reply[0], reply[2]), (header(0xF, 2, 2), 3));
    assert_eq!(loader.out(8), bytemuck::cast_slice::<u16, u8>(&[1, 2, 3, 0]));

    // Distribute, with a load in the middle of it on each side.
    host.ok(7, &[]);
    settle("nothing comes", &mut [host, loader, guest], |consoles| {
        let there = consoles[1].status(0xE).3[1];
        assert!(there < units, "it was all there at once");
        there != 0
    });
    assert_eq!(host.server_state(), 7);
    [&mut *host, &mut *loader, &mut *guest].into_iter().for_each(save_and_load);
    settle("the download does not end", &mut [host, loader, guest], |consoles| consoles[0].server_state() == 8);
    assert_eq!(loader.status(0xE), (7, true, 2, [units, units]));
    assert_eq!(guest.status(0xC), (7, true, 3, [0, 0]));
    assert_eq!(state_of(host, 2).0, 7);
    let path = |console: &Console| content_path(&console.folder.dirs(), MediaType::Nand, CHILD, 0, false);
    let installed = open_unique_crypto(open_random(&path(loader)).unwrap()).unwrap();
    let mut data = vec![0; installed.len() as usize];
    installed.read_exact_at(0, &mut data).unwrap();
    assert!(data == content);
    drop(installed);
    assert!(!path(guest).exists());

    // Start.
    let passphrase = *b"open door";
    host.ok(8, &bytemuck::pod_collect_to_vec::<u8, u32>(&[&passphrase[..], &[0; 3]].concat()));
    settle("the passphrase does not arrive", &mut [host, loader, guest], |consoles| {
        consoles[1].status(0xE).0 == 9 && consoles[2].status(0xC).0 == 9 && consoles[0].server_state() == 9
    });
    for (console, id) in [(&mut *loader, 0x11), (&mut *guest, 0xF)] {
        let reply = console.ok(id, &[]);
        assert_eq!(reply[0], header(id, 4, 0));
        assert_eq!(bytemuck::cast_slice::<u32, u8>(&reply[2..5])[..12], [&passphrase[..], &[0; 3]].concat());
    }
    settle("the network stays", &mut [host], |consoles| {
        uds(&mut consoles[0].rig.m, |nwm, _| nwm.uds_status().status).unwrap()
            == crate::nwm::network_status::NOT_CONNECTED
    });
    assert!(host.clients().is_empty());
    loader.ok(0x12, &[]);
    guest.ok(0x10, &[]);
    assert!(!loader.status(0xE).1);

    // It is there now, so it is not downloaded again.
    assert_eq!(loader.dlp(|dlp, m| dlp.clients[CLNT].needed_size(m)), None);
    assert_eq!(guest.dlp(|dlp, m| dlp.clients[FKCL].needed_size(m)), None);
    std::fs::remove_file(path(loader)).unwrap();
    assert_eq!(loader.dlp(|dlp, m| dlp.clients[CLNT].needed_size(m)), Some(contents_end));

    [host, loader, guest].into_iter().for_each(|console| {
        console.ok(2, &[]);
    });
}

const NOT_IDLE: u32 = ResultCode::new(1, ErrorModule::DLP, ErrorSummary::InvalidState, ErrorLevel::Usage).0;

#[test]
fn a_server_without_a_child() {
    let host = &mut Console::new(None, "dlp:SRVR", "Host");
    assert_eq!(host.server_state(), 0);
    let mut words = vec![0x1000, 2, 77, 0, 0, 0];
    words.extend_from_slice(bytemuck::cast_slice(&wide("Other", 10)));
    words.push(0);
    host.open(0xF, &words);
    // The channels of the console, and 0 for its own choice.
    let wrong = ResultCode::new(1021, ErrorModule::DLP, ErrorSummary::InvalidArgument, ErrorLevel::Permanent).0;
    for channel in [2, 5, 12] {
        assert_eq!(host.call(5, &[0, channel])[..2], [header(5, 1, 0), wrong]);
    }
    assert_eq!(host.server_state(), 1);
    host.ok(5, &[0, 0]);
    // Again: the C++ ends here.
    host.ok(5, &[0, 11]);
    assert_eq!(host.call(0xC, &[1])[..2], [header(0xC, 11, 0), NO_DATA.0]);
    assert_eq!(host.call(0xC, &[2])[..2], [header(0xC, 1, 0), NO_DATA.0]);
    // Two clients can come, none has.
    assert_eq!(host.ok(0xD, &[3])[..7], [header(0xD, 6, 0), 0, 1 << 24 | 3, 0, 0, 0, 0]);
    for id in [0, 1, 4] {
        assert_eq!(host.call(0xD, &[id])[..2], [header(0xD, 1, 0), NO_DATA.0]);
        assert_eq!(host.call(9, &[id])[1], u32::MAX);
        assert_eq!(host.call(0xA, &[id])[1], u32::MAX);
    }
    assert!(host.clients().is_empty());
    host.ok(0xA, &[2]);
    // With nobody there the distribution is over at once, and so is the session after it.
    host.ok(7, &[]);
    settle("it goes on", &mut [host], |consoles| consoles[0].server_state() == 9);
    host.ok(8, &[0, 0, 0]);
    host.ok(6, &[]);
    assert_eq!(host.server_state(), 1);
    save_and_load(host);
    assert_eq!(host.ok(0x10, &[])[..3], [header(0x10, 2, 0), 0, 0]);
    assert_eq!(host.ok(4, &[])[..7], [header(4, 8, 0), 0, 0, 0, 0, 0, 0]);
    host.ok(2, &[]);
}

/// The program stops in the middle of a distribution and hosts again.
#[test]
fn a_new_session_does_not_go_on_with_the_old_one() {
    let host = &mut Console::new(None, "dlp:SRVR", "Host");
    let start = |host: &mut Console| {
        host.open(1, &[0x1000, 2, 77, 0, 0, 0]);
        host.ok(5, &[0, 0]);
    };
    // With nobody there `Distributing` is over at the next look, so `Finalize` comes before that.
    start(host);
    host.ok(7, &[]);
    host.ok(2, &[]);
    start(host);
    host.rig.reply_after(500_000_000);
    assert_eq!(host.server_state(), 2);
    // Also between the distribution and the passphrase.
    host.ok(8, &[0, 0, 0]);
    host.ok(2, &[]);
    start(host);
    host.rig.reply_after(500_000_000);
    assert_eq!(host.server_state(), 2);
    let status = uds(&mut host.rig.m, |nwm, _| nwm.uds_status().status).unwrap();
    assert_eq!(status, crate::nwm::network_status::HOST);
}

#[test]
fn children_are_known_by_their_title() {
    let host = &mut Console::new(None, "dlp:SRVR", "Host");
    let process = host.process();
    assert_eq!(host.ok(0xE, &[process])[..3], [header(0xE, 2, 0), 0, 0]);
    for (program_id, is_child) in [(CHILD, 1), (GAME, 0), (0x0004_0030_0000_0001, 0), (0x0004_8001_0000_0001, 0)] {
        let info = ProgramInfo { program_id, ext_data_id: 0, media: MediaType::Sdmc, path: PathBuf::new() };
        host.rig.m.with(|fs: &mut Fs, _| fs.register_program(process, info));
        assert_eq!(host.ok(0xE, &[process])[2], is_child, "{program_id:x}");
    }
}

#[test]
fn a_client_alone() {
    let client = &mut Console::new(None, "dlp:CLNT", "Client");
    client.open(1, &[0x1000, 4, 0]);
    // The handle is only known after `GetChannel`.
    assert_ne!(client.call(5, &[0x421, 0, 0, 0, 0, 0])[1], 0);
    client.ok(4, &[]);
    client.ok(5, &[0x421, 0, 0, 0, 0, 0]);
    for (id, words) in [(7, 2), (8, 4), (0xA, 2)] {
        assert_eq!(client.call(id, &vec![1; words])[..2], [header(id, 1, 0), NO_DATA.0]);
    }
    assert_eq!(client.call(9, &[1])[..2], [header(9, 1, 0), NO_DATA.0]);
    assert_eq!(client.call(0xD, &[1; 4])[1], NOT_IDLE);
    client.ok(6, &[]);
    assert_eq!(client.call(0xD, &[1; 4])[1], NO_DATA.0);
    client.ok(0x12, &[]);
    assert_eq!(client.status(0xE), (1, false, 0, [0, 0]));
    assert_eq!(client.ok(0xB, &[1; 4])[..3], [header(0xB, 2, 0), 0, 0]);
    assert_eq!(client.call(0xC, &[])[..2], [header(0xC, 1, 0), 0xD960_AC02]);
    assert_eq!(client.ok(0x13, &[1; 4])[..4], [header(0x13, 3, 0), 0, 0, 0]);
    assert_eq!(client.ok(0x14, &[1; 4])[..3], [header(0x14, 2, 0), 0, 0]);
    assert_eq!(client.call(0x10, &[1])[1], NO_DATA.0);
    client.ok(2, &[]);
    save_and_load(client);
}

/// Nobody answers: a scan gives up after 3 seconds, and a session after 3 more.
#[test]
fn a_host_that_is_gone() {
    let client = &mut Console::new(None, "dlp:CLNT", "Client");
    client.open(1, &[0x1000, 4, 0]);
    client.ok(4, &[]);
    client.ok(5, &[0x421, 0, 0, 0, 0, 0]);
    let mac = [2, 3, 4, 5, 6, 7];
    client.dlp(|dlp, m| dlp.clients[CLNT].expect_host(m, mac));
    client.rig.reply_after(2_900_000_000);
    assert!(client.dlp(|dlp, _| dlp.clients[CLNT].is_watching()));
    save_and_load(client);
    client.rig.reply_after(1_200_000_000);
    assert!(!client.dlp(|dlp, _| dlp.clients[CLNT].is_watching()));
    // One that is stopped while it watches leaves.
    client.dlp(|dlp, m| dlp.clients[CLNT].expect_host(m, mac));
    client.rig.reply_after(1_500_000_000);
    client.ok(6, &[]);
    assert!(!client.dlp(|dlp, _| dlp.clients[CLNT].is_watching()));

    client.dlp(|dlp, _| dlp.clients[CLNT].add_title(mac));
    client.send(0xD, &[mac_words(mac)[0], mac_words(mac)[1], 0, 0], &[]);
    client.rig.reply_after(2_900_000_000);
    assert!(client.sleeps());
    let reply = client.rig.reply_after(200_000_000);
    let timeout = ResultCode::new(1022, ErrorModule::DLP, ErrorSummary::Canceled, ErrorLevel::Status).0;
    assert_eq!(reply[..2], [header(0xD, 1, 0), timeout]);
    assert_eq!(client.status(0xE), (5, false, 0, [0, 0]));
}
