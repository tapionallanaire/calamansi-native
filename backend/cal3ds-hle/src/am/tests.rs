// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-am-ipc`: commands as a program sends them, to a store with made-up titles.

use super::titles::ContentInfo;
use super::*;
use crate::am_install::{ImportState, InstallStatus, TitleInfo, install_cia};
use crate::services::testing::Rig;
use cal3ds_api::{Settings, VAddr};
use cal3ds_common::container::{Z3dsMetadata, create_tar};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::archive::ArchiveFile;
use cal3ds_fs::title::{Content, TitleMetadata};
use cal3ds_fs::title_paths::{content_folder, ticket_path};
use cal3ds_kernel::errors::INVALID_HANDLE;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, copy_handles, header, mapped_buffer, move_handles, static_buffer};
use cal3ds_kernel::objects::Thread;
use cal3ds_net::artic::Callbacks;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;

type Reply = [u32; COMMAND_WORDS];

const GAME: u64 = 0x0004_0000_0F70_0A00;
const UPDATE: u64 = 0x0004_000E_0F70_0A00;
const DLC: u64 = 0x0004_008C_0F70_0A00;
const SD: u32 = 1;
const OK: u32 = 0;

/// Memory of the program.
const IN: u32 = 0;
const OUT: u32 = 0x800;
const DATA: u32 = 0x2000;
const READ: u32 = 1;
const WRITE: u32 = 2;

fn put(out: &mut [u8], at: usize, data: &[u8]) {
    out[at..at + data.len()].copy_from_slice(data);
}
fn low_high(value: u64) -> [u32; 2] {
    [value as u32, (value >> 32) as u32]
}

/// Rights to the first eight contents, a bit for each.
pub(super) fn ticket(title_id: u64, ticket_id: u64, rights: u8) -> Vec<u8> {
    let mut out = vec![0; 0x140];
    put(&mut out, 0, &0x10004u32.to_be_bytes());
    let mut body = vec![0; 0x164];
    put(&mut body, 0, b"Root-CA00000001-XS00000001");
    body[0x7C] = 1;
    put(&mut body, 0x90, &ticket_id.to_be_bytes());
    put(&mut body, 0x9C, &title_id.to_be_bytes());
    put(&mut body, 0xA6, &0x410u16.to_be_bytes());
    // One header with one entry.
    let mut index = vec![0; 0x28 + 0x84];
    put(&mut index, 0, &[0, 1, 0, 0x14, 0, 0, 0, 0xAC, 0, 0, 0, 0x14, 0, 1, 0, 0x14]);
    put(&mut index, 0x14, &[0, 0, 0, 0x28, 0, 0, 0, 1, 0, 0, 0, 0x84, 0, 0, 0, 0, 0, 3]);
    index[0x28 + 4] = rights;
    [out, body, index].concat()
}
/// Not encrypted, and nothing in it but its header.
fn ncch(title_id: u64, seed: u8) -> Vec<u8> {
    let mut out = vec![seed; 0x400];
    out[0x100..0x200].fill(0);
    put(&mut out, 0x100, b"NCCH");
    put(&mut out, 0x104, &2u32.to_le_bytes());
    put(&mut out, 0x108, &title_id.to_le_bytes());
    put(&mut out, 0x118, &title_id.to_le_bytes());
    put(&mut out, 0x150, b"CTR-P-TEST");
    out[0x18D] = 1;
    // A RomFS, which is all that a title needs.
    out[0x1B0] = 1;
    out[0x1B4] = 1;
    out[0x18F] = 4;
    out
}
fn tmd(title_id: u64, version: u16, contents: &[(u16, &[u8])]) -> Vec<u8> {
    let mut empty = vec![0; 0x140 + 0x9C4];
    put(&mut empty, 0, &0x10004u32.to_be_bytes());
    let mut tmd = TitleMetadata::parse(&empty).unwrap();
    (tmd.title_id, tmd.title_version, tmd.title_type) = (title_id, version, 0x40);
    let content = |(i, (kind, data)): (usize, &(u16, &[u8]))| Content {
        id: 0x10 + i as u32,
        index: i as u16,
        kind: *kind,
        size: data.len() as u64,
        hash: Sha256::digest(data).into(),
    };
    tmd.contents = contents.iter().enumerate().map(content).collect();
    tmd.to_bytes()
}
/// With all contents but those that are empty here, and with metadata.
fn cia(ticket: &[u8], tmd: &[u8], contents: &[(u16, &[u8])], present: &[usize]) -> Vec<u8> {
    let mut head = vec![0; 0x2020];
    present.iter().for_each(|i| head[0x20] |= 0x80 >> i);
    let contents = present.iter().map(|i| contents[*i].1).collect::<Vec<_>>().concat();
    let mut metadata = vec![0; 0x3AC0];
    put(&mut metadata, 0, &UPDATE.to_le_bytes());
    put(&mut metadata, 0x2F8, &DLC.to_le_bytes());
    put(&mut metadata, 0x300, &2u32.to_le_bytes());
    put(&mut metadata, 0x400, b"SMDH");
    for (at, size) in
        [(0, 0x2020), (0xC, ticket.len()), (0x10, tmd.len()), (0x14, metadata.len()), (0x18, contents.len())]
    {
        put(&mut head, at, &(size as u32).to_le_bytes());
    }
    let mut out = Vec::new();
    for section in [&head[..], ticket, tmd, &contents, &metadata] {
        out.resize(out.len().next_multiple_of(0x40), 0);
        out.extend_from_slice(section);
    }
    out
}
fn game_cia(version: u16) -> Vec<u8> {
    let data = ncch(GAME, version as u8);
    let contents = [(0, &data[..])];
    cia(&ticket(GAME, 7, 0xFF), &tmd(GAME, version, &contents), &contents, &[0])
}
/// Three contents. The ticket is for the first two, and the last two are there.
fn dlc_cia() -> Vec<u8> {
    let data = [ncch(DLC, 1), ncch(DLC, 2), ncch(DLC, 3)];
    let contents = [(0, &data[0][..]), (Content::OPTIONAL, &data[1]), (Content::OPTIONAL, &data[2])];
    cia(&ticket(DLC, 8, 0b11), &tmd(DLC, 0x400, &contents), &contents, &[0, 2])
}

/// A file of the guest on another service.
struct Memory(Vec<u8>);
impl ArchiveFile for Memory {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        let data = self.0.get(offset as usize..).unwrap_or_default();
        let len = data.len().min(out.len());
        out[..len].copy_from_slice(&data[..len]);
        Ok(len)
    }
    fn write(&self, _: u64, _: &[u8], _: bool, _: bool) -> KResult<usize> {
        Err(ResultCode::UNKNOWN)
    }
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn set_size(&self, _: u64) -> bool {
        false
    }
}

struct Game {
    rig: Rig,
    am: KRef,
    root: PathBuf,
}
impl Drop for Game {
    fn drop(&mut self) {
        speculation::set_active(false);
        speculation::take_abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Game {
    fn new(service: &str, on_worker: bool, cias: &[Vec<u8>]) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("cal3ds-am-ipc-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(root.join("user"));
        let settings = Settings { deterministic_async_operations: !on_worker, ..Settings::default() };
        rig.m.settings = Arc::new(settings);
        for (i, cia) in cias.iter().enumerate() {
            let path = root.join(format!("{i}.cia"));
            std::fs::write(&path, cia).unwrap();
            assert_eq!(install_cia(&rig.m.dirs, &path, &mut |_, _| true), InstallStatus::Success);
        }
        install::<Fs>(&mut rig.m);
        install::<Am>(&mut rig.m);
        rig.m.with::<Am, _>(Am::scan_for_all_titles).unwrap();
        let am = rig.connect(service).unwrap();
        Self { rig, am, root }
    }
    fn with<R>(&mut self, f: impl FnOnce(&mut Am, &mut Machine) -> R) -> R {
        self.rig.m.with::<Am, _>(f).unwrap()
    }
    fn dirs(&self) -> UserDirs {
        self.rig.m.dirs.clone()
    }
    fn sleeps(&self) -> bool {
        self.rig.m.kernel.get::<Thread>(self.rig.thread).unwrap().request.is_some()
    }
    fn send(&mut self, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) -> Reply {
        let head = header(id, normal.len() as u32, translate.len() as u32);
        self.rig.send(session, &[&[head], normal, translate].concat());
        for _ in 0..10_000 {
            let reply = self.rig.reply_after(20_000_000);
            if !self.sleeps() {
                return reply;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("command {id:#x} never ends");
    }
    fn call(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> Reply {
        let am = self.am.clone();
        self.send(&am, id, normal, translate)
    }
    /// The words behind the header, which has to be this one.
    fn words<const N: usize>(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> [u32; N] {
        let reply = self.call(id, normal, translate);
        assert_eq!(reply[0], header(id, N as u32, 0), "{:#010x}", reply[1]);
        *reply[1..].first_chunk().unwrap()
    }
    fn at(&self, offset: u32) -> VAddr {
        self.rig.memory().offset(offset)
    }
    fn put<T: Pod>(&mut self, offset: u32, data: &[T]) {
        self.rig.space().write_block(self.at(offset), bytemuck::cast_slice(data));
    }
    fn get<T: Pod>(&self, offset: u32, count: usize) -> Vec<T> {
        let mut data = vec![T::zeroed(); count];
        self.rig.space().read_block(self.at(offset), bytemuck::cast_slice_mut(&mut data));
        data
    }
    fn mapped(&self, offset: u32, size: usize, permissions: u32) -> [u32; 2] {
        [mapped_buffer(size as u32, permissions), self.at(offset).0]
    }
    fn input<T: Pod>(&mut self, data: &[T]) -> [u32; 2] {
        self.put(IN, data);
        self.mapped(IN, size_of_val(data), READ)
    }
    fn output(&mut self, size: usize) -> [u32; 2] {
        self.put(OUT, &vec![0xEEu8; size]);
        self.mapped(OUT, size, WRITE)
    }
    /// Title infos of `titles`, which have to come with the reply.
    fn infos(&mut self, id: u16, media: u32, titles: &[u64]) -> (u32, Vec<TitleInfo>) {
        let buffers = [self.input(titles), self.output(titles.len() * 0x18)].concat();
        let reply = self.call(id, &[media, titles.len() as u32], &buffers);
        assert_eq!((reply[0], &reply[2..6]), (header(id, 1, 4), &buffers[..]));
        (reply[1], self.get(OUT, titles.len()))
    }
    /// Index, type, content id, size and ownership of the contents in the output.
    fn contents(&self, count: usize) -> Vec<(u16, u16, u32, u64, u8)> {
        let infos: Vec<ContentInfo> = self.get(OUT, count);
        infos.iter().map(|i| (i.index, i.kind, i.content_id, i.size, i.ownership)).collect()
    }
    /// Opens a file and returns its session.
    fn open(&mut self, id: u16, normal: &[u32]) -> KRef {
        let reply = self.call(id, normal, &[]);
        assert_eq!(reply[..3], [header(id, 1, 2), OK, copy_handles(1)]);
        self.rig.m.kernel.resolve(self.rig.process, reply[3]).unwrap()
    }
    fn write(&mut self, file: &KRef, data: &[u8]) -> u32 {
        for (i, part) in data.chunks(0x2000).enumerate() {
            self.put(DATA, part);
            let (offset, size) = (i as u32 * 0x2000, part.len() as u32);
            let buffer = self.mapped(DATA, part.len(), READ);
            let reply = self.send(file, 0x0803, &[offset, 0, size, 1], &buffer);
            if reply[1] != OK {
                return reply[1];
            }
            assert_eq!(reply[2], size);
        }
        OK
    }
    /// A command that takes the session of a file and replies with a code only.
    fn end(&mut self, id: u16, normal: &[u32], file: &KRef) -> u32 {
        let handle = self.rig.give(file);
        let [code] = self.words(id, normal, &[copy_handles(1), handle]);
        code
    }
    fn code(&mut self, id: u16, normal: &[u32]) -> u32 {
        let [code] = self.words(id, normal, &[]);
        code
    }
    fn number(&mut self, id: u16, normal: &[u32]) -> u32 {
        let [code, number] = self.words(id, normal, &[]);
        assert_eq!(code, OK);
        number
    }
    fn files(&self, title_id: u64) -> Vec<String> {
        let folder = content_folder(&self.dirs(), MediaType::Sdmc, title_id);
        // DLC has its contents in a folder more.
        let folders = [folder.join("00000000"), folder];
        let mut names: Vec<_> = folders.iter().flat_map(|folder| files::list(folder).unwrap_or_default()).collect();
        names.retain(|name| name.contains('.'));
        names.sort();
        names
    }
}

#[test]
fn installed_programs() {
    for (service, on_worker) in [("am:u", false), ("am:net", true)] {
        let mut game = Game::new(service, on_worker, &[game_cia(0x420), dlc_cia()]);
        assert_eq!((game.number(1, &[SD]), game.number(1, &[0]), game.number(1, &[2])), (2, 0, 0));
        assert_eq!(game.words(1, &[3], &[]), [codes::INVALID_MEDIA_TYPE.0, 0]);

        let out = game.output(0x18);
        assert_eq!(game.words(2, &[3, SD], &out), [OK, 2]);
        assert_eq!(game.get::<u64>(OUT, 3), [GAME, DLC, 0xEEEE_EEEE_EEEE_EEEE]);
        assert_eq!(game.words(2, &[1, SD], &out), [OK, 1]);
        assert_eq!(game.words(2, &[1, 9], &out), [codes::INVALID_MEDIA_TYPE.0, 0]);

        let game_info = TitleInfo { title_id: GAME, size: 0x400, version: 0x420, unused: 0, kind: 0x40 };
        for id in [0x3, 0x2C] {
            let (code, infos) = game.infos(id, SD, &[GAME, DLC]);
            assert_eq!((code, infos[0]), (OK, game_info));
            assert_eq!((infos[1].title_id, infos[1].version), (DLC, 0x400));
            assert_eq!(game.infos(id, SD, &[UPDATE]).0, codes::NOT_FOUND.0);
            assert_eq!(game.infos(id, 2, &[GAME]).0, codes::NOT_FOUND.0);
            assert_eq!((game.infos(id, 7, &[GAME]).0, game.infos(id, 7, &[]).0), (codes::NOT_FOUND.0, OK));
        }
        // A list that is longer than its buffer.
        let buffers = [game.input(&[GAME]), game.output(0x18)].concat();
        assert_eq!(game.words(3, &[SD, u32::MAX], &buffers), [INVALID_BUFFER_DESCRIPTOR.0]);

        let [low, high] = low_high(GAME);
        let code = game.words::<5>(5, &[SD, low, high], &[]);
        assert_eq!((code[0], bytemuck::cast_slice::<u32, u8>(&code[1..])), (OK, &b"CTR-P-TEST\0\0\0\0\0\0"[..]));
        assert_eq!(game.code(5, &[2, low, high]), codes::NOT_FOUND.0);
        assert_eq!(game.words(0x19, &[SD], &[]), [OK, 1]);
    }
}

#[test]
fn deleted_programs() {
    let mut game = Game::new("am:u", false, &[game_cia(1)]);
    let title = |id: u64| low_high(id);
    for id in [0x0004_0010_0000_0000, 0x0004_0001_0000_0000, 0x0004_0000_0000_0002] {
        assert_eq!(game.code(4, &[&[SD][..], &title(id)].concat()), SYSTEM_TITLE.0);
    }
    assert_eq!(game.code(4, &[&[2][..], &title(GAME)].concat()), codes::INVALID_MEDIA_TYPE.0);
    assert_eq!(game.code(4, &[&[SD][..], &title(DLC)].concat()), codes::NOT_FOUND.0);
    let save = cal3ds_fs::save::save_data_path(&game.dirs(), GAME);
    std::fs::create_dir_all(&save).unwrap();
    // First without the save data.
    assert_eq!(game.code(0x410, &[&[SD][..], &title(GAME)].concat()), OK);
    assert_eq!((game.number(1, &[SD]), save.exists()), (0, true));
    assert_eq!(game.code(0x410, &[&[SD][..], &title(GAME)].concat()), codes::NOT_FOUND.0);
    assert_eq!(game.code(0x410, &[&[2][..], &title(GAME)].concat()), codes::INVALID_MEDIA_TYPE.0);
    // Then as a console does with it. The player's save stays: native play has it too.
    assert_eq!(game.code(4, &[&[SD][..], &title(GAME)].concat()), OK);
    assert!(save.exists());
}

#[test]
fn dlc() {
    for (service, on_worker) in [("am:app", false), ("am:sys", true)] {
        let mut game = Game::new(service, on_worker, &[dlc_cia()]);
        let [low, high] = low_high(DLC);
        assert_eq!(game.number(0x1001, &[SD, low, high]), 3);
        assert_eq!(game.number(0x1001, &[SD, low + 0x100, high]), 1);
        assert_eq!(game.words(0x1001, &[SD, low, 0x40000], &[]), [INVALID_TITLE.0, 0]);

        const FIRST: (u16, u16, u32, u64, u8) = (0, 0, 0x10, 0x400, 3);
        const SECOND: (u16, u16, u32, u64, u8) = (1, 0x4000, 0x11, 0x400, 2);
        const THIRD: (u16, u16, u32, u64, u8) = (2, 0x4000, 0x12, 0x400, 1);
        let out = game.output(0x48);
        assert_eq!(game.words(0x1003, &[9, SD, low, high, 0], &out), [OK, 3]);
        assert_eq!(game.contents(3), [FIRST, SECOND, THIRD]);
        assert_eq!(game.words(0x1003, &[1, SD, low, high, 1], &out), [OK, 1]);
        assert_eq!(game.contents(1), [SECOND]);
        for (start, count) in [(3, 1), (2, u32::MAX)] {
            assert_eq!(game.words(0x1003, &[count, SD, low, high, start], &out), [OK, 0]);
        }
        assert_eq!(game.words(0x1003, &[1, SD, low + 0x100, high, 0], &out), [OK, 0]);
        assert_eq!(game.words(0x1003, &[1, SD, low, 0x4000E, 0], &out), [INVALID_TITLE_IN_LIST.0, 0]);

        let buffers = [game.input(&[2u16, 0]), game.output(0x30)].concat();
        let reply = game.call(0x1002, &[SD, low, high, 2], &buffers);
        assert_eq!(reply[..2], [header(0x1002, 2, 0), OK]);
        assert_eq!(game.contents(2), [THIRD, FIRST]);
        let buffers = [game.input(&[2u16, 3]), game.output(0x30)].concat();
        assert_eq!(game.call(0x1002, &[SD, low, high, 2], &buffers)[1], u32::MAX);
        assert_eq!(game.get::<u8>(OUT, 1), [0xEE]);

        assert_eq!(game.infos(0x1005, SD, &[DLC]).1[0].version, 0x400);
        assert_eq!(game.infos(0x1005, SD, &[DLC, GAME]).0, INVALID_TITLE_IN_LIST.0);
        assert_eq!(game.infos(0x100D, SD, &[DLC]).0, INVALID_TITLE_IN_LIST.0);
        assert_eq!(game.infos(0x100D, SD, &[UPDATE]).0, codes::NOT_FOUND.0);
        assert_eq!(game.infos(0x100D, SD, &[]).0, OK);

        // The ticket, as data and as rights.
        let out = game.output(0x18);
        assert_eq!(game.words(0x1007, &[5, low, high, 0], &out), [OK, 1]);
        assert_eq!(game.get::<u64>(OUT, 2), [DLC, 8]);
        let size = ticket(DLC, 8, 0).len() as u32;
        assert_eq!(game.get::<u32>(OUT + 0x10, 2), [0x410, size]);
        assert_eq!(game.words(0x1007, &[5, low, high, 1], &out), [OK, 0]);
        assert_eq!(game.words(0x1007, &[0, low, high, 0], &out), [OK, 0]);
        if service == "am:sys" {
            for id in [0x25, 0x2D] {
                assert_eq!([0, 1, 2].map(|i| game.number(id, &[low, high, i])), [1, 1, 0]);
                assert_eq!(game.number(id, &[low + 0x100, high, 2]), 1);
            }
        }
    }
}

#[test]
fn deleted_contents() {
    let mut game = Game::new("am:app", false, &[dlc_cia()]);
    let [low, high] = low_high(DLC);
    game.with(|am, _| {
        let content = |index| am_install::ImportContent {
            content_id: 0,
            index,
            state: ImportState::WaitingForCommit,
            size: 0,
            current_size: 0,
        };
        am.contexts.lock().contents.insert(DLC, vec![content(1), content(2)]);
    });
    let delete = |game: &mut Game, media: u32, high: u32, count: u32, indices: &[u16]| {
        let buffer = game.input(indices);
        let reply = game.call(0x1004, &[media, low, high, count], &buffer);
        assert_eq!((reply[0], &reply[2..4]), (header(0x1004, 1, 2), &buffer[..]));
        reply[1]
    };
    assert_eq!(delete(&mut game, 2, high, 1, &[2]), codes::INVALID_MEDIA_TYPE.0);
    assert_eq!(delete(&mut game, SD, 0x40000, 1, &[2]), INVALID_TITLE.0);
    assert_eq!(delete(&mut game, SD, high, 2, &[2]), INVALID_SIZE.0);
    assert_eq!(delete(&mut game, 0, high, 1, &[2]), codes::NOT_FOUND.0);
    assert_eq!(game.files(DLC).len(), 3);
    // One that is there, one that is not, and one that the title does not have.
    assert_eq!(delete(&mut game, SD, high, 3, &[2, 1, 77]), OK);
    assert_eq!(game.files(DLC), ["00000000.tmd", "00000010.app"]);
    game.with(|am, _| assert!(am.contexts.lock().contents[&DLC].is_empty()));
    let out = game.output(0x48);
    assert_eq!(game.words(0x1003, &[3, SD, low, high, 0], &out), [OK, 3]);
    assert_eq!(game.contents(3).iter().map(|content| content.4).collect::<Vec<_>>(), [3, 2, 0]);
}

#[test]
fn a_bundle_has_dlc() {
    let mut game = Game::new("am:app", false, &[]);
    let (file, path) = (game.root.join("dlc.cia"), game.root.join("bundle"));
    std::fs::write(&file, dlc_cia()).unwrap();
    create_tar(&path, &[(file, "dlc.cia".into())], Z3dsMetadata::default(), &mut |_, _| true).unwrap();
    assert!(game.with(|am, _| am.register_bundle(&path)));
    game.with(Am::scan_for_all_titles);
    let [low, high] = low_high(DLC);
    let owned = |game: &mut Game| {
        let out = game.output(0x48);
        assert_eq!(game.words(0x1003, &[3, SD, low, high, 0], &out), [OK, 3]);
        game.contents(3).iter().map(|content| content.4).collect::<Vec<_>>()
    };
    assert_eq!(owned(&mut game), [3, 2, 1]);
    let buffer = game.input(&[2u16]);
    assert_eq!(game.call(0x1004, &[SD, low, high, 1], &buffer)[1], OK);
    assert_eq!(owned(&mut game), [3, 2, 0]);
    game.with(|am, _| assert_eq!(am.bundle().titles().len(), 1));
}

#[test]
fn tickets() {
    for on_worker in [false, true] {
        let mut game = Game::new("am:net", on_worker, &[]);
        for (title, id) in [(GAME, 5), (DLC, 9), (GAME, 3)] {
            let file = game.open(0x801, &[]);
            assert_eq!(game.write(&file, &ticket(title, id, 1)), OK);
            assert_eq!(game.end(0x803, &[], &file), OK);
        }
        let file = game.open(0x801, &[]);
        assert_eq!((game.write(&file, b"no ticket"), game.end(0x803, &[], &file)), (OK, u32::MAX));
        let service = game.am.clone();
        assert_eq!(game.end(0x803, &[], &service), INVALID_HANDLE.0);

        let [low, high] = low_high(GAME);
        assert_eq!(game.number(8, &[]), 3);
        let out = game.output(0x20);
        let reply = game.call(9, &[2, 1], &out);
        assert_eq!((&reply[..3], &reply[3..5]), (&[header(9, 2, 2), OK, 2][..], &out[..]));
        assert_eq!(game.get::<u64>(OUT, 2), [GAME, DLC]);
        assert_eq!(game.call(9, &[2, 9], &out)[1..3], [OK, 0]);
        assert_eq!((game.number(0x81D, &[low, high]), game.number(0x81F, &[low, high])), (2, 2));
        assert_eq!(game.words(0x81E, &[4, low, high, 0], &out), [OK, 2]);
        assert_eq!(game.get::<u64>(OUT, 2), [3, 5]);
        assert_eq!(game.words(0x81E, &[1, low, high, 0], &out), [OK, 1]);
        let out = game.output(0x30);
        assert_eq!(game.words(0x820, &[2, low, high, 1], &out), [OK, 1]);
        assert_eq!(game.get::<u64>(OUT, 2), [GAME, 5]);
        // None is for this console alone.
        assert_eq!(game.words(0x21, &[2], &out), [OK, 0]);

        let done = ALREADY_DONE.0;
        assert!(!ALREADY_DONE.is_error());
        assert_eq!((game.code(0x81C, &[low, high, 4, 0]), game.code(0x81C, &[low, high, 3, 0])), (done, OK));
        assert!(!ticket_path(&game.dirs(), GAME, 3).exists() && ticket_path(&game.dirs(), GAME, 5).exists());
        std::fs::remove_file(ticket_path(&game.dirs(), GAME, 5)).unwrap();
        assert_eq!(game.code(7, &[low, high]), NOTHING_FOUND.0);
        let [low, high] = low_high(DLC);
        assert_eq!((game.code(7, &[low, high]), game.code(7, &[low, high])), (OK, done));

        // Neither the console nor its keys are here.
        assert_eq!(game.code(0xA, &[]), NOTHING_FOUND.0);
        let out = game.output(0x10);
        assert_eq!(game.words(0x818, &[0x10], &out), [NOTHING_FOUND.0]);
        let buffers = [game.input(b"data"), game.output(8), game.mapped(DATA, 8, WRITE)].concat();
        assert_eq!(game.words(0x816, &[8, 8, low, high, 4], &buffers), [NOTHING_FOUND.0]);
        let export = [game.output(8), game.mapped(DATA, 8, WRITE)].concat();
        let mut wrapped = |high: u32| -> [u32; 1] { game.words(0x829, &[8, 8, low, high, 1, 0], &export) };
        for high in [0x4_8005, 0x4_0001, 0x4_0010] {
            assert_eq!(wrapped(high), [INVALID_TITLE_IN_LIST.0], "{high:#x}");
        }
        assert_eq!(wrapped(0x4_0000), [codes::NOT_FOUND.0]);
    }
}

#[test]
fn device_id_of_either_console() {
    let mut game = Game::new("am:net", false, &[]);
    game.with(|am, _| {
        assert_eq!((am.shown_device_id(5, false), am.shown_device_id(5, true)), (5, 0x8000_0005));
        am.force_device_id(true);
        assert_eq!((am.shown_device_id(5, true), am.shown_device_id(0x8000_0005, true)), (0x8000_0005, 0x8000_0005));
        am.force_device_id(false);
        assert_eq!((am.shown_device_id(5, true), am.shown_device_id(0x8000_0005, true)), (5, 5));
    });
}

#[test]
fn certificates_come_back_with_the_code() {
    let mut game = Game::new("am:net", false, &[]);
    let buffer = game.input(&[7u8; 0x40]);
    let reply = game.call(0x81A, &[0x1000], &buffer);
    assert_eq!((reply[0], &reply[2..4]), (header(0x81A, 1, 2), &buffer[..]));
    assert!(ResultCode(reply[1]).is_error());
    let four = [buffer; 4].concat();
    let reply = game.call(0x819, &[0x40, 0, 1, 9], &four);
    assert_eq!((reply[0], &reply[2..10]), (header(0x819, 1, 8), &four[..]));
    assert!(ResultCode(reply[1]).is_error());
}

#[test]
fn a_cia_in_one_piece() {
    let mut game = Game::new("am:net", false, &[]);
    let cia = game_cia(3);
    assert_eq!(game.code(0x402, &[2]), codes::INVALID_MEDIA_TYPE.0);
    let invalid_state = codes::INVALID_IMPORT_STATE.0;
    let file = game.open(0x402, &[SD]);
    assert_eq!((game.code(0x402, &[SD]), game.code(0x403, &[])), (invalid_state, invalid_state));
    assert_eq!(game.write(&file, &cia[..0x2800]), OK);
    assert_eq!(game.end(0x404, &[], &file), OK);
    assert!(game.files(GAME).is_empty());

    for (end, version) in [(0x405, 3), (0x406, 4)] {
        let file = game.open(0x402, &[SD]);
        assert_eq!(game.write(&file, &game_cia(version)), OK);
        assert_eq!(game.end(end, &[], &file), OK);
        assert_eq!((game.number(1, &[SD]), game.number(8, &[])), (1, 1));
        assert_eq!(game.infos(3, SD, &[GAME]).1[0].version, version);
    }
    // Any handle ends it.
    game.open(0x403, &[]);
    let service = game.am.clone();
    assert_eq!(game.end(0x405, &[], &service), OK);
    let file = game.open(0x402, &[SD]);
    assert_eq!(game.end(0x404, &[], &file), OK);

    let reply = game.call(0x412, &[], &[]);
    assert_eq!(reply[..3], [header(0x412, 1, 2), OK, copy_handles(1)]);
    let mutex = game.rig.m.kernel.resolve(game.rig.process, reply[3]).unwrap();
    assert_eq!(Some(mutex.id()), game.with(|am, _| am.system_updater_mutex.as_ref().map(KRef::id)));
}

#[test]
fn a_cia_of_the_guest() {
    let mut game = Game::new("am:u", false, &[]);
    let cia = game_cia(3);
    let metadata = cia.len() - 0x3AC0;
    // Somewhere in a larger file.
    let all = [vec![0xAB; 0x123], cia.clone(), vec![0xCD; 0x10]].concat();
    let open = |game: &mut Game, data: Vec<u8>| {
        game.rig.m.with::<Fs, _>(|fs, m| fs.open_file_session(m, Box::new(Memory(data)))).unwrap().unwrap()
    };
    let whole = open(&mut game, all);
    let reply = game.send(&whole, 0x0801, &[0x123, 0, cia.len() as u32, 0], &[]);
    assert_eq!(reply[1..3], [OK, move_handles(1)]);
    let part = game.rig.m.kernel.resolve(game.rig.process, reply[3]).unwrap();
    let handle = [copy_handles(1), game.rig.give(&part)];

    let info = game.words::<7>(0x408, &[SD], &handle);
    let expected = TitleInfo { title_id: GAME, size: 0x400, version: 3, unused: 0, kind: 0x40 };
    assert_eq!((info[0], bytemuck::cast_slice::<u32, u8>(&info[1..])), (OK, bytemuck::bytes_of(&expected)));
    assert_eq!(game.words(0x40B, &[], &handle), [OK, metadata as u32, 0]);
    assert_eq!(game.words(0x40C, &[], &handle), [OK, 2]);
    assert_eq!(game.words(0x40D, &[SD], &handle), [OK, 0x400, 0]);
    assert_eq!(game.words(0x413, &[], &handle), [OK, 0x3AC0]);

    let target = game.at(OUT);
    game.rig.receive_static(0, 0x300, target);
    let reply = game.call(0x40A, &[], &handle);
    assert_eq!(reply[..4], [header(0x40A, 1, 2), OK, static_buffer(0x300, 0), target.0]);
    // The reserved half comes along.
    assert_eq!(game.get::<u64>(OUT, 0x60), [vec![UPDATE], vec![0; 0x5E], vec![DLC]].concat());
    let mut bare = cia[..metadata].to_vec();
    put(&mut bare, 0x14, &[0; 4]);
    let bare = open(&mut game, bare);
    let bare = [copy_handles(1), game.rig.give(&bare)];
    assert_eq!(game.call(0x40A, &[], &bare)[1..3], [OK, static_buffer(0x300, 0)]);
    assert_eq!(game.get::<u64>(OUT, 0x60), [0; 0x60]);

    let icon = |game: &mut Game, handle: [u32; 2]| {
        let out = game.output(8);
        let reply = game.call(0x409, &[], &[handle, out].concat());
        assert_eq!((reply[0], &reply[2..4]), (header(0x409, 1, 2), &out[..]));
        (reply[1], game.get::<u8>(OUT, 8))
    };
    assert_eq!(icon(&mut game, handle), (OK, b"SMDH\0\0\0\0".to_vec()));
    let out = game.output(0x10);
    let translate = [handle, out].concat();
    let reply = game.call(0x414, &[8], &translate);
    assert_eq!((&reply[..2], &reply[2..4]), (&[header(0x414, 1, 2), OK][..], &out[..]));
    assert_eq!(game.get::<u64>(OUT, 2), [UPDATE, 0xEEEE_EEEE_EEEE_EEEE]);

    // Damaged, cut off, and no file at all.
    let invalid = codes::INVALID_CIA_HEADER.0;
    let bad = open(&mut game, vec![0; 0x100]);
    let bad = [copy_handles(1), game.rig.give(&bad)];
    assert_eq!(game.words(0x413, &[], &bad), [invalid]);
    assert_eq!(icon(&mut game, bad).0, invalid);
    assert_eq!(game.call(0x414, &[8], &[bad, out].concat())[..2], [header(0x414, 1, 2), invalid]);
    let mut short = cia[..metadata + 0x400].to_vec();
    put(&mut short, 0x14, &0x400u32.to_le_bytes());
    let cut = open(&mut game, short);
    let cut = [copy_handles(1), game.rig.give(&cut)];
    assert_eq!(icon(&mut game, cut).0, invalid);
    let out = game.output(0x500);
    assert_eq!(game.words(0x414, &[0x500], &[cut, out].concat()), [invalid]);
    let service = game.am.clone();
    let service = [copy_handles(1), game.rig.give(&service)];
    assert_eq!(game.words(0x40C, &[], &service), [INVALID_HANDLE.0]);
}

/// Ticket, title, metadata, contents, end, commit, as the shop does it.
#[test]
fn a_title_in_pieces() {
    for on_worker in [false, true] {
        let mut game = Game::new("am:net", on_worker, &[]);
        let invalid_state = codes::INVALID_IMPORT_STATE.0;
        let unknown = u32::MAX;
        let data = [ncch(DLC, 1), ncch(DLC, 2), ncch(DLC, 3)];
        let contents = [(0, &data[0][..]), (Content::OPTIONAL, &data[1]), (Content::OPTIONAL, &data[2])];
        let tmd = tmd(DLC, 2, &contents);
        let [low, high] = low_high(DLC);
        let service = game.am.clone();

        // Nothing is being imported.
        for id in [0x805, 0x807, 0x808, 0x80A, 0x822] {
            assert_eq!(game.code(id, &[]), unknown, "{id:#x}");
        }
        assert_eq!(game.code(0x813, &[]), invalid_state);
        assert_eq!(game.code(0x80E, &[0]), unknown);
        assert_eq!(game.end(0x80C, &[1], &service), invalid_state);
        assert_eq!(game.end(0x812, &[], &service), unknown);
        // Without a ticket, and then with one.
        assert_eq!(game.code(0x804, &[2, low, high, 1]), codes::INVALID_MEDIA_TYPE.0);
        assert_eq!(game.code(0x804, &[SD, low, high, 1]), unknown);
        let file = game.open(0x801, &[]);
        assert_eq!((game.write(&file, &ticket(DLC, 8, 0b101)), game.end(0x803, &[], &file)), (OK, OK));
        assert_eq!(game.code(0x804, &[SD, low, high, 1]), OK);
        assert_eq!(game.number(0x822, &[]), 0);

        let metadata = game.open(0x80A, &[]);
        assert_eq!(game.write(&metadata, &tmd), OK);
        assert_eq!(game.end(0x80C, &[1], &service), INVALID_HANDLE.0);
        assert_eq!(game.end(0x80C, &[1], &metadata), OK);
        assert_eq!((game.number(0x822, &[]), game.number(0x813, &[]), game.number(0xB, &[SD])), (3, 1, 1));
        // A title that is not complete is not there.
        assert_eq!(game.infos(3, SD, &[DLC]).0, codes::NOT_FOUND.0);
        assert_eq!(game.words(0x13, &[SD], &[]), [OK, 1]);
        let indices = game.input(&[2u16, 1]);
        assert_eq!(game.words(0x80D, &[3], &indices), [INVALID_SIZE.0]);
        assert_eq!(game.words(0x80D, &[1], &indices), [OK]);
        let bad = game.input(&[3u16]);
        assert_eq!(game.words(0x80D, &[1], &bad), [unknown]);
        assert_eq!(game.words(0x826, &[1], &bad), [OK]);
        let out = game.output(0x10);
        assert_eq!(game.words(0x814, &[8], &out), [OK, 2]);
        assert_eq!(game.get::<u16>(OUT, 3), [0, 2, 0xEEEE]);
        assert_eq!(game.words(0x10, &[1, SD, low, high], &out), [OK, 1]);
        assert_eq!(game.number(0xF, &[SD, low, high]), 2);
        // Once for each content.
        assert_eq!(game.words(0xC, &[2, SD], &out), [OK, 2]);
        assert_eq!(game.get::<u64>(OUT, 2), [DLC, DLC]);
        assert_eq!((game.words(0x24, &[2, SD, 2], &out), game.words(0x24, &[2, SD, 1], &out)), ([OK, 0], [OK, 2]));

        // The first content, with a break.
        assert_eq!(game.code(0x80E, &[1]), unknown);
        let content = game.open(0x80E, &[0]);
        assert_eq!(game.write(&content, &data[0][..0x250]), OK);
        assert_eq!(game.code(0x810, &[0]), unknown);
        assert_eq!(game.end(0x80F, &[], &content), OK);
        let reply = game.call(0x810, &[0], &[]);
        assert_eq!(reply[..5], [header(0x810, 3, 2), OK, 0x250, 0, copy_handles(1)]);
        let content = game.rig.m.kernel.resolve(game.rig.process, reply[5]).unwrap();
        assert_eq!((game.write(&content, &data[0][0x250..]), game.end(0x812, &[], &content)), (OK, OK));
        // The third one, cancelled and then once more.
        let content = game.open(0x80E, &[2]);
        assert_eq!((game.write(&content, &data[2][..0x300]), game.end(0x811, &[], &content)), (OK, OK));
        let context = |game: &mut Game, index: u16| {
            let buffers = [game.input(&[index]), game.output(0x18)].concat();
            let [code] = game.words(0x815, &[1], &buffers);
            let words = game.get::<u32>(OUT, 6);
            (code, words[0], words[1] & 0xFFFF, words[1] >> 16, words[2], words[4])
        };
        let (waiting, deleting) = (ImportState::WaitingForCommit as u32, ImportState::Deleting as u32);
        assert_eq!(context(&mut game, 0), (OK, 0x10, 0, waiting, 0x400, 0x400));
        assert_eq!(context(&mut game, 2), (OK, 0x12, 2, deleting, 0x400, 0));
        assert_eq!(context(&mut game, 1).0, codes::NOT_FOUND.0);
        let content = game.open(0x80E, &[2]);
        assert_eq!((game.write(&content, &data[2]), game.end(0x812, &[], &content)), (OK, OK));
        assert_eq!(context(&mut game, 2), (OK, 0x12, 2, waiting, 0x400, 0x400));

        // Ownership as the ticket says, and nothing is downloaded before the commit.
        let out = game.output(0x48);
        assert_eq!(game.words(0x824, &[8, 1], &out), [OK, 2]);
        assert_eq!(game.contents(2), [(1, 0x4000, 0x11, 0x400, 0), (2, 0x4000, 0x12, 0x400, 2)]);
        let buffers = [game.input(&[0u16]), game.output(0x18)].concat();
        assert_eq!(game.words(0x823, &[1], &buffers), [OK]);
        assert_eq!(game.contents(1), [(0, 0, 0x10, 0x400, 2)]);
        let buffers = [game.input(&[4u16]), game.output(0x18)].concat();
        assert_eq!(game.words(0x823, &[1], &buffers), [unknown]);

        assert_eq!((game.code(0x806, &[SD, low, high]), game.code(0x805, &[])), (unknown, OK));
        assert_eq!((game.code(0x806, &[0, low, high]), game.code(0x806, &[SD, low, high])), (unknown, OK));
        assert_eq!(game.code(0x808, &[]), OK);
        assert_eq!(game.files(DLC), ["00000000.tmd", "00000010.app", "00000012.app"]);
        assert_eq!((game.number(0x23, &[SD, 1]), game.number(0x23, &[SD, 2])), (0, 1));
        let buffers = [game.input(&[DLC]), game.output(0x18)].concat();
        assert_eq!(game.words(0xD, &[1, SD], &buffers), [OK]);
        assert_eq!(game.get::<u64>(OUT, 1), [DLC]);
        assert_eq!(game.get::<u16>(OUT + 8, 2), [2, waiting as u16]);
        assert_eq!(game.get::<u64>(OUT + 0x10, 1), [0x400]);
        let buffers = [game.input(&[GAME]), game.output(0x18)].concat();
        assert_eq!(game.words(0xD, &[1, SD], &buffers), [codes::NOT_FOUND.0]);

        // Titles are listed after the commit.
        assert_eq!(game.number(1, &[SD]), 0);
        let titles = game.input(&[DLC]);
        assert_eq!(game.words(0x809, &[3, 1, 1], &titles), [codes::INVALID_MEDIA_TYPE.0]);
        assert_eq!(game.words(0x809, &[SD, 1, 1], &titles), [OK]);
        assert_eq!((game.number(1, &[SD]), game.number(0xB, &[SD]), game.number(0xF, &[SD, low, high])), (1, 0, 0));
        assert_eq!(game.infos(3, SD, &[DLC]).0, OK);
        assert_eq!(game.code(0xE, &[SD, low, high]), codes::NOT_FOUND.0);

        // Room for the content that is missing.
        let two = game.input(&[1u16, 2]);
        assert_eq!(game.words(0x825, &[SD, low, high, 2], &two), [OK, 0x800, 0]);
        let needed = game.input(&[0u16]);
        assert_eq!(game.words(0x825, &[SD, low, high, 1], &needed), [unknown]);
        assert_eq!(game.words(0x825, &[0, low, high, 1], &two), [unknown]);

        // It is added to the title that is installed.
        assert_eq!(game.code(0x804, &[SD, low, high, 1]), OK);
        let missing = game.input(&[1u16]);
        assert_eq!(game.words(0x80D, &[1], &missing), [OK]);
        let content = game.open(0x80E, &[1]);
        assert_eq!((game.write(&content, &data[1]), game.end(0x812, &[], &content)), (OK, OK));
        assert_eq!(game.code(0x808, &[]), OK);
        assert_eq!(game.files(DLC).len(), 4);
        let app = game.rig.connect("am:app").unwrap();
        let use_of =
            |game: &mut Game, media: u32, high: u32| game.send(&app, 0x1009, &[media, low, high], &[])[1..3].to_vec();
        assert_eq!(use_of(&mut game, SD, 0x40000), [INVALID_TITLE.0, 0]);
        assert_eq!(use_of(&mut game, 2, high), [codes::INVALID_MEDIA_TYPE.0, 0]);
        // Only the title itself counts, and no metadata came for it.
        assert_eq!(use_of(&mut game, SD, high), [OK, 0]);
    }
}

#[test]
fn imports_that_are_given_up() {
    let mut game = Game::new("am:net", false, &[]);
    let data = ncch(GAME, 1);
    let tmd = tmd(GAME, 2, &[(0, &data)]);
    let [low, high] = low_high(GAME);
    let file = game.open(0x801, &[]);
    assert_eq!((game.write(&file, &ticket(GAME, 8, 1)), game.end(0x803, &[], &file)), (OK, OK));
    let begin = |game: &mut Game| {
        assert_eq!(game.code(0x804, &[SD, low, high, 1]), OK);
        let metadata = game.open(0x80A, &[]);
        assert_eq!((game.write(&metadata, &tmd), game.end(0x80C, &[1], &metadata)), (OK, OK));
        let content = game.open(0x80E, &[0]);
        assert_eq!(game.write(&content, &data), OK);
        (metadata, content)
    };
    let (old_metadata, old_content) = begin(&mut game);
    assert_eq!(game.code(0x807, &[]), OK);
    assert!(game.files(GAME).is_empty());

    begin(&mut game);
    // Files of the first import do nothing to this one.
    let invalid_state = codes::INVALID_IMPORT_STATE.0;
    assert_eq!(game.end(0x80C, &[1], &old_metadata), invalid_state);
    for id in [0x80F, 0x811, 0x812] {
        assert_eq!(game.end(id, &[], &old_content), invalid_state);
    }
    // Only for its own medium.
    assert_eq!((game.code(0x14, &[0]), game.number(0x822, &[])), (OK, 1));
    game.with(|am, _| assert!(am.contexts.lock().titles.is_empty()));
    begin(&mut game);
    assert_eq!((game.code(0x14, &[SD]), game.code(0x822, &[])), (OK, u32::MAX));
    assert!(game.files(GAME).is_empty());
    assert_eq!(game.words(0x13, &[SD], &[]), [OK, 0]);
}

/// NIM may install what is encrypted, and then every signature has to be valid.
#[test]
fn signatures_are_checked_for_nim() {
    let mut game = Game::new("am:net", false, &[]);
    let [low, high] = low_high(GAME);
    let bring_ticket = |game: &mut Game| {
        let file = game.open(0x801, &[]);
        assert_eq!(game.write(&file, &ticket(GAME, 8, 1)), OK);
        game.end(0x803, &[], &file)
    };
    assert_eq!(bring_ticket(&mut game), OK);
    let process = game.rig.m.kernel.get::<Process>(game.rig.process).unwrap().code_set.id();
    game.rig.m.kernel.get_mut::<CodeSet>(process).unwrap().program_id = 0x0004_0130_0000_2C02;
    let refused = bring_ticket(&mut game);
    assert!(refused != OK && refused != u32::MAX, "{refused:#x}");
    assert_eq!(game.code(0x804, &[SD, low, high, 1]), refused);
    // Only one of the two ways to install a whole CIA asks for the permission.
    for (id, media, code) in [(0x403, None, false), (0x402, Some(SD), true)] {
        let file = game.open(id, media.as_slice());
        assert_eq!(game.write(&file, &game_cia(1)) == OK, code);
        assert_eq!(game.end(0x404, &[], &file), OK);
    }
}

#[test]
fn a_frame_that_may_be_thrown_away_changes_nothing() {
    let mut game = Game::new("am:net", true, &[game_cia(1)]);
    let am = game.am.clone();
    let [low, high] = low_high(GAME);
    speculation::set_active(true);
    assert_eq!(game.number(1, &[SD]), 1);
    assert_eq!(game.infos(3, SD, &[GAME]).0, OK);
    assert!(!speculation::take_abort());
    for (id, words) in [(4, vec![SD, low, high]), (7, vec![low, high]), (0x410, vec![SD, low, high])] {
        speculation::set_active(true);
        let head = header(id, words.len() as u32, 0);
        game.rig.send(&am, &[vec![head], words].concat());
        assert!(speculation::take_abort() && game.sleeps(), "{id:#x}");
        // As the rollback does.
        game = {
            speculation::set_active(false);
            assert_eq!(game.files(GAME).len(), 2);
            drop(game);
            Game::new("am:net", true, &[game_cia(1)])
        };
    }
    assert!(ticket_path(&game.dirs(), GAME, 7).exists());
}

#[test]
fn states() {
    let mut game = Game::new("am:net", false, &[]);
    let [low, high] = low_high(GAME);
    let file = game.open(0x801, &[]);
    assert_eq!((game.write(&file, &ticket(GAME, 8, 1)), game.end(0x803, &[], &file)), (OK, OK));
    assert_eq!(game.code(0x804, &[SD, low, high, 1]), OK);
    game.open(0x402, &[SD]);
    game.with(|am, _| am.force_device_id(true));
    for mode in [StateMode::RunAhead, StateMode::SaveState] {
        let mut state = Vec::new();
        game.with(|am, _| {
            am.save(&mut StateWriter::new(&mut state, mode));
            am.cia_installing = false;
            am.forced_new_3ds = None;
            let mut r = StateReader::new(&state, mode);
            let mutex = am.system_updater_mutex.take().unwrap();
            let mut objects = vec![None; mutex.id().index as usize];
            objects.push(Some(mutex));
            r.set_objects(objects);
            am.load(&mut r).unwrap();
            assert!(am.cia_installing && am.forced_new_3ds == Some(true) && am.system_updater_mutex.is_some());
            assert_eq!(am.importing.is_some(), mode == StateMode::RunAhead);
        });
    }
}

/// What a request had: its method and its parameters.
type Question = (String, Vec<Vec<u8>>);
/// An Artic server that answers with `answers`, a result and perhaps a buffer, and tells what it was asked.
fn serve(answers: Vec<(u32, Option<Vec<u8>>)>) -> (String, mpsc::Receiver<Question>) {
    let [control, handler] = [0; 2].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let address = control.local_addr().unwrap().to_string();
    let (asked, questions) = mpsc::channel();
    std::thread::spawn(move || {
        let mut control = control.accept().unwrap().0;
        let mut calls: Option<TcpStream> = None;
        let mut answers = answers.into_iter();
        let mut request = [0; 0x28];
        while control.read_exact(&mut request).is_ok() {
            let mut parameters = vec![0; 0x20 * usize::from(request[0x24])];
            control.read_exact(&mut parameters).unwrap();
            let method = std::str::from_utf8(&request[4..0x24]).unwrap().trim_end_matches('\0');
            let mut packet = request[..4].to_vec();
            let text = match method {
                "$VERSION" => "2".into(),
                "$MAXSIZE" => "262144".into(),
                "$MAXPARAM" => "6".into(),
                "$PORTS" => handler.local_addr().unwrap().port().to_string(),
                "$READY" => "1".into(),
                method if method.starts_with("AM") => {
                    let calls = calls.get_or_insert_with(|| handler.accept().unwrap().0);
                    let parameters = parameters.chunks(0x20).map(|parameter| {
                        // Kind, size of a buffer, value.
                        let size = match parameter[0] {
                            4 => parameter[2].into(),
                            kind => 1 << kind,
                        };
                        parameter[4..][..size].to_vec()
                    });
                    asked.send((method.into(), parameters.collect())).unwrap();
                    let (result, data) = answers.next().unwrap();
                    let data =
                        data.map(|data| [&[0, data.len() as u32].map(u32::to_le_bytes).concat(), &data[..]].concat());
                    let data = data.unwrap_or_default();
                    packet.extend([0u32, result, data.len() as u32].map(u32::to_le_bytes).concat());
                    packet.resize(0x20, 0);
                    packet.extend(data);
                    calls.write_all(&packet).unwrap();
                    continue;
                }
                _ => String::new(),
            };
            packet.extend(text.bytes());
            packet.resize(0x20, 0);
            control.write_all(&packet).unwrap();
        }
    });
    (address, questions)
}

#[test]
fn an_artic_server_knows_the_titles() {
    let info = TitleInfo { title_id: DLC, size: 1, version: 2, unused: 0, kind: 3 };
    let infos = bytemuck::bytes_of(&info).to_vec();
    let refused = codes::NOT_FOUND.0;
    let answers = vec![
        (OK, Some(7u32.to_le_bytes().to_vec())),
        (refused, None),
        (OK, None),
        (OK, Some(bytemuck::cast_slice(&[GAME, DLC]).to_vec())),
        (5, Some(infos.clone())),
        (OK, Some(infos.clone())),
        (OK, Some(9u32.to_le_bytes().to_vec())),
        (OK, Some(infos.clone())),
        (OK, Some([infos.clone(), infos.clone()].concat())),
        (OK, Some(infos.clone())),
        (OK, Some(infos.clone())),
        (OK, Some(infos.clone())),
    ];
    let (address, questions) = serve(answers);
    let mut game = Game::new("am:net", true, &[]);
    let client = Client::connect(&address, Callbacks::default()).unwrap();
    game.with(|am, _| am.use_artic_client(client));
    let asked = |method: &str, parameters: &[&[u8]]| {
        let (name, got) = questions.recv().unwrap();
        assert_eq!((&*name, got.len()), (method, parameters.len()));
        for (got, want) in got.iter().zip(parameters) {
            assert_eq!(got, want, "{method}");
        }
    };
    let [low, high] = low_high(DLC);
    let title = DLC.to_le_bytes();

    assert_eq!(game.number(1, &[SD]), 7);
    asked("AM_GetTitleCount", &[&[1]]);
    assert_eq!(game.words(1, &[SD], &[]), [refused, 0]);
    assert_eq!(game.words(1, &[SD], &[]), [u32::MAX, 0]);
    asked("AM_GetTitleCount", &[&[1]]);
    asked("AM_GetTitleCount", &[&[1]]);
    let out = game.output(0x18);
    assert_eq!(game.words(2, &[3, 0], &out), [OK, 2]);
    assert_eq!(game.get::<u64>(OUT, 2), [GAME, DLC]);
    asked("AM_GetTitleList", &[&[3, 0, 0, 0], &[0]]);
    // The result comes through as it is.
    assert_eq!(game.infos(3, SD, &[DLC]), (5, vec![info]));
    asked("AM_GetTitleInfo", &[&[1], &title, &[0]]);
    let buffers = [game.input(&[DLC]), game.output(0x18)].concat();
    assert_eq!(game.words(0x2C, &[SD, 1], &buffers), [OK]);
    assert_eq!(game.get::<TitleInfo>(OUT, 1), [info]);
    asked("AM_GetTitleInfo", &[&[1], &title, &[1]]);

    game.am = game.rig.connect("am:app").unwrap();
    assert_eq!(game.number(0x1001, &[SD, low, high]), 9);
    asked("AMAPP_GetDLCContentInfoCount", &[&[1], &title]);
    let buffers = [game.input(&[6u16, 1]), game.output(0x18)].concat();
    assert_eq!(game.words(0x1002, &[SD, low, high, 2], &buffers), [OK]);
    assert_eq!(game.get::<TitleInfo>(OUT, 1), [info]);
    asked("AMAPP_FindDLCContentInfos", &[&[1], &title, &[6, 0, 1, 0]]);
    let out = game.output(0x30);
    assert_eq!(game.words(0x1003, &[2, SD, low, high, 5], &out), [OK, 2]);
    asked("AMAPP_ListDLCContentInfos", &[&[2, 0, 0, 0], &[1], &title, &[5, 0, 0, 0]]);
    assert_eq!(game.infos(0x1005, SD, &[DLC]), (OK, vec![info]));
    asked("AMAPP_GetDLCTitleInfos", &[&[1], &title]);
    assert_eq!(game.infos(0x100D, SD, &[DLC]), (OK, vec![info]));
    asked("AMAPP_GetPatchTitleInfos", &[&[1], &title]);
    assert_eq!(game.words(0x1007, &[2, low, high, 0], &out), [OK, 1]);
    asked("AMAPP_ListDataTitleTicketInfos", &[&[2, 0, 0, 0], &title, &[0; 4]]);

    // Not for these two, which answer without the server.
    for service in ["am:u", "am:sys"] {
        game.am = game.rig.connect(service).unwrap();
        assert_eq!(game.number(1, &[SD]), 0);
    }
    assert!(questions.try_recv().is_err());
}
