// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-user-service`: commands as a program sends them.

use super::sessions::{DIRECTORY_PORT, FILE_PORT};
use super::user::seal_movable;
use super::*;
use crate::services::testing::Rig;
use cal3ds_api::{ErrorModule, KRef, ResultCode, Settings, StateMode, VAddr};
use cal3ds_common::speculation;
use cal3ds_fs::archive::{
    Archive, ArchiveDirectory, ArchiveFactory, ArchiveId, ArchivePath, Delays, DirEntry, FormatInfo, Mode,
};
use cal3ds_fs::errors;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{CALLING_PID, COMMAND_WORDS, header, mapped_buffer, move_handles, static_buffer};
use cal3ds_kernel::objects::Thread;
use cal3ds_kernel::process::{CodeSet, Process};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

type Reply = [u32; COMMAND_WORDS];

/// Memory of the program: names, then data.
const NAME: u32 = 0;
const NAME_2: u32 = 0x400;
const DATA: u32 = 0x1000;
const DATA_2: u32 = 0x2800;
const TITLE: u64 = 0x0004_0000_0123_4500;
const SDMC: u32 = ArchiveId::Sdmc as u32;
const SAVE_DATA: u32 = ArchiveId::SaveData as u32;
/// Longer than any open or read here.
const LONG: i64 = 20_000_000;

struct Game {
    rig: Rig,
    fs: KRef,
    root: PathBuf,
}
impl Drop for Game {
    fn drop(&mut self) {
        speculation::set_active(false);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Game {
    fn new(async_fs_operations: bool) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("cal3ds-fs-user-{}-{number}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(root.clone());
        rig.m.settings = Arc::new(Settings { async_fs_operations, ..Settings::default() });
        let code = rig.m.kernel.get::<Process>(rig.process).unwrap().code_set.id();
        rig.m.kernel.get_mut::<CodeSet>(code).unwrap().program_id = TITLE;
        install::<Fs>(&mut rig.m);
        let fs = rig.connect("fs:USER").unwrap();
        let mut game = Self { rig, fs, root };
        assert_eq!(game.user(0x0801, &[], &[CALLING_PID, 0])[..2], [header(0x0801, 1, 0), 0]);
        game
    }
    fn with<R>(&mut self, f: impl FnOnce(&mut Fs, &mut Machine) -> R) -> R {
        self.rig.m.with::<Fs, _>(f).unwrap()
    }
    fn sleeps(&self) -> bool {
        self.rig.m.kernel.get::<Thread>(self.rig.thread).unwrap().request.is_some()
    }
    fn send(&mut self, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) {
        let head = header(id, normal.len() as u32, translate.len() as u32);
        self.rig.send(session, &[&[head], normal, translate].concat());
    }
    /// The reply, however long it takes on the host and for the guest.
    fn call(&mut self, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) -> Reply {
        self.send(session, id, normal, translate);
        for _ in 0..10_000 {
            let reply = self.rig.reply_after(LONG);
            if !self.sleeps() {
                return reply;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("command {id:#x} never ends");
    }
    fn user(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> Reply {
        let fs = self.fs.clone();
        self.call(&fs, id, normal, translate)
    }
    fn at(&self, offset: u32) -> VAddr {
        self.rig.memory().offset(offset)
    }
    fn put(&mut self, offset: u32, data: &[u8]) {
        self.rig.space().write_block(self.at(offset), data);
    }
    fn get(&self, offset: u32, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        self.rig.space().read_block(self.at(offset), &mut data);
        data
    }
    /// Kind and size, and the static buffer.
    fn text(&mut self, id: u8, place: u32, text: &str) -> ([u32; 2], [u32; 2]) {
        let text = format!("{text}\0");
        self.put(place, text.as_bytes());
        let size = text.len() as u32;
        ([3, size], [static_buffer(size, id), self.at(place).0])
    }
    fn mapped(&self, offset: u32, size: u32, permissions: u32) -> [u32; 2] {
        [mapped_buffer(size, permissions), self.at(offset).0]
    }
    fn open_archive(&mut self, id: u32) -> [u32; 2] {
        let name = [static_buffer(1, 0), self.at(NAME).0];
        let reply = self.user(0x080C, &[id, 1, 1], &name);
        assert_eq!(reply[..2], [header(0x080C, 3, 0), 0]);
        [reply[2], reply[3]]
    }
    fn open_file_reply(&mut self, archive: [u32; 2], path: &str, mode: u32) -> Reply {
        let ([kind, size], name) = self.text(0, NAME, path);
        self.user(0x0802, &[0, archive[0], archive[1], kind, size, mode, 0], &name)
    }
    fn session_of(&self, reply: &Reply) -> KRef {
        assert_eq!(reply[1..3], [0, move_handles(1)]);
        self.rig.m.kernel.resolve(self.rig.process, reply[3]).unwrap()
    }
    fn open_file(&mut self, archive: [u32; 2], path: &str, mode: u32) -> KRef {
        let reply = self.open_file_reply(archive, path, mode);
        assert_eq!(reply[0], header(0x0802, 1, 2));
        self.session_of(&reply)
    }
    /// A command with a transaction, an archive and a path. `more` comes behind the path's size.
    fn at_path(&mut self, id: u16, archive: [u32; 2], path: &str, more: &[u32]) -> u32 {
        let (name, buffer) = self.text(0, NAME, path);
        let normal = [&[0, archive[0], archive[1]], &name[..], more].concat();
        let reply = self.user(id, &normal, &buffer);
        assert_eq!(reply[0], header(id, 1, 0));
        reply[1]
    }
    fn write(&mut self, file: &KRef, offset: u32, data: &[u8]) -> [u32; 2] {
        self.put(DATA, data);
        let len = data.len() as u32;
        let buffer = self.mapped(DATA, len, 1);
        let reply = self.call(file, 0x0803, &[offset, 0, len, 1], &buffer);
        assert_eq!((reply[0], &reply[3..5]), (header(0x0803, 2, 2), &buffer[..]));
        [reply[1], reply[2]]
    }
    fn read(&mut self, file: &KRef, offset: u32, len: u32) -> Result<Vec<u8>, u32> {
        let buffer = self.mapped(DATA_2, 0x800, 2);
        let reply = self.call(file, 0x0802, &[offset, 0, len], &buffer);
        assert_eq!((reply[0], &reply[3..5]), (header(0x0802, 2, 2), &buffer[..]));
        if reply[1] == 0 { Ok(self.get(DATA_2, reply[2] as usize)) } else { Err(reply[1]) }
    }
    fn size(&mut self, file: &KRef) -> u32 {
        let reply = self.call(file, 0x0804, &[], &[]);
        assert_eq!((reply[..2].to_vec(), reply[3]), (vec![header(0x0804, 3, 0), 0], 0));
        reply[2]
    }
    /// Closes the handle of a session, and what nobody else holds.
    fn let_go(&mut self, session: KRef) {
        let handles: Vec<u32> = (0..0x4_0000u32)
            .filter(|handle| self.rig.m.kernel.resolve(self.rig.process, *handle).is_ok_and(|object| object == session))
            .collect();
        for handle in handles {
            self.rig.m.kernel.close_handle(self.rig.process, handle).unwrap();
        }
        drop(session);
        self.rig.m.collect();
    }
    fn state(&mut self, mode: StateMode) -> Vec<u8> {
        let mut out = Vec::new();
        self.with(|fs, _| fs.save(&mut StateWriter::new(&mut out, mode)));
        out
    }
    fn load(&mut self, state: &[u8], mode: StateMode) {
        self.with(|fs, _| {
            let mut r = StateReader::new(state, mode);
            fs.load(&mut r).unwrap();
            assert_eq!(r.remaining(), 0);
        });
    }
}

/// Everything about a file, at once and through the worker.
#[test]
fn files() {
    for on_worker in [false, true] {
        let mut game = Game::new(on_worker);
        let sd = game.open_archive(SDMC);
        assert_eq!(sd, [1, 0]);
        assert_eq!(game.at_path(0x0809, sd, "/dir", &[0]), 0);
        assert_eq!(game.at_path(0x0809, sd, "/dir", &[0]), errors::ALREADY_EXISTS.0);
        // Attributes, then the size in two words.
        assert_eq!(game.at_path(0x0808, sd, "/dir/a", &[0, 5, 0]), 0);
        assert_eq!(
            std::fs::metadata(game.with(|fs, _| fs.archives.dirs.path(UserPath::Sdmc)).join("dir/a")).unwrap().len(),
            5
        );

        let file = game.open_file(sd, "/dir/a", 3);
        assert_eq!(game.size(&file), 5);
        assert_eq!(game.write(&file, 2, b"hello"), [0, 5]);
        assert_eq!(game.size(&file), 7);
        assert_eq!(game.read(&file, 1, 0x100).unwrap(), b"\0hello");
        assert_eq!(game.call(&file, 0x0805, &[4, 0], &[])[..2], [header(0x0805, 1, 0), 0]);
        assert_eq!(game.size(&file), 4);
        assert_eq!(game.read(&file, 0, 0x100).unwrap(), b"\0\0he");
        // The priority belongs to the session.
        assert_eq!(game.call(&file, 0x080B, &[], &[])[..3], [header(0x080B, 2, 0), 0, 0]);
        assert_eq!(game.call(&file, 0x080A, &[9], &[])[..2], [header(0x080A, 1, 0), 0]);
        assert_eq!(game.call(&file, 0x080B, &[], &[])[2], 9);
        assert_eq!(game.call(&file, 0x0809, &[], &[])[..2], [header(0x0809, 1, 0), 0]);
        assert_eq!(game.call(&file, 0x0808, &[], &[])[..2], [header(0x0808, 1, 0), 0]);
        assert_eq!(game.read(&file, 0, 4), Err(errors::FILE_NOT_FOUND.0));
        game.let_go(file);
        assert_eq!(game.with(|fs, _| (fs.files.len(), fs.slots.len())), (0, 0));

        // An error comes with a null handle.
        let reply = game.open_file_reply(sd, "/nothing", 1);
        assert_eq!(reply[..4], [header(0x0802, 1, 2), errors::NOT_FOUND.0, move_handles(1), 0]);
        let reply = game.open_file_reply([77, 0], "/dir/a", 1);
        assert_eq!(reply[1], errors::INVALID_ARCHIVE_HANDLE.0);

        let rename = |game: &mut Game, id, from: [u32; 2], to: [u32; 2], paths: [&str; 2]| {
            let (from_name, from_buffer) = game.text(0, NAME, paths[0]);
            let (to_name, to_buffer) = game.text(1, NAME_2, paths[1]);
            let normal = [&[0], &from[..], &from_name, &to, &to_name].concat();
            let reply = game.user(id, &normal, &[from_buffer, to_buffer].concat());
            assert_eq!(reply[0], header(id, 1, 0));
            reply[1]
        };
        assert_eq!(rename(&mut game, 0x0805, sd, sd, ["/dir/a", "/dir/b"]), 0);
        assert_eq!(rename(&mut game, 0x080A, sd, sd, ["/dir", "/folder"]), 0);
        let other = game.open_archive(SDMC);
        let across = rename(&mut game, 0x0805, sd, other, ["/folder/b", "/b"]);
        assert_eq!(across, ResultCode::unimplemented(ErrorModule::FS).0);
        let across = rename(&mut game, 0x0805, sd, [77, 0], ["/folder/b", "/b"]);
        assert_eq!(across, errors::INVALID_ARCHIVE_HANDLE.0);

        assert_eq!(game.at_path(0x0806, sd, "/folder", &[]), errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC.0);
        assert_eq!(game.at_path(0x0804, sd, "/folder/b", &[]), 0);
        assert_eq!(game.at_path(0x0806, sd, "/folder", &[]), 0);
        game.at_path(0x0809, sd, "/x", &[0]);
        game.at_path(0x0809, sd, "/x/y", &[0]);
        assert_eq!(game.at_path(0x0807, sd, "/x", &[]), 0);

        assert_eq!(game.user(0x0812, &sd, &[])[..4], [header(0x0812, 3, 0), 0, 0x4000_0000, 0]);
        assert_eq!(game.user(0x080E, &sd, &[])[..2], [header(0x080E, 1, 0), 0]);
        assert_eq!(game.user(0x080E, &sd, &[])[1], errors::INVALID_ARCHIVE_HANDLE.0);
        assert_eq!(game.at_path(0x0804, sd, "/b", &[]), errors::INVALID_ARCHIVE_HANDLE.0);
        assert_eq!(game.user(0x0812, &sd, &[])[1..4], [errors::INVALID_ARCHIVE_HANDLE.0, 0, 0]);
    }
}

#[test]
fn archives_and_files_without_an_archive_handle() {
    for on_worker in [false, true] {
        let mut game = Game::new(on_worker);
        let name = [static_buffer(1, 0), game.at(NAME).0];
        // Unknown ids and save data that does not exist.
        for (id, code) in [(0x55, errors::NOT_FOUND), (SAVE_DATA, errors::NOT_FORMATTED)] {
            assert_eq!(game.user(0x080C, &[id, 1, 1], &name)[..4], [header(0x080C, 3, 0), code.0, 0, 0]);
        }
        std::fs::write(game.with(|fs, _| fs.archives.dirs.get(UserPath::Sdmc)).join("a"), b"abc").unwrap();
        let direct = |game: &mut Game, id: u32, path: &str| {
            let empty = [static_buffer(1, 2), game.at(NAME_2).0];
            let ([kind, size], buffer) = game.text(0, NAME, path);
            game.user(0x0803, &[0, id, 1, 1, kind, size, 1, 0], &[empty, buffer].concat())
        };
        let reply = direct(&mut game, SDMC, "/a");
        assert_eq!(reply[0], header(0x0803, 1, 2));
        let file = game.session_of(&reply);
        assert_eq!(game.read(&file, 1, 9).unwrap(), b"bc");
        assert!(game.with(|fs, _| fs.archives.get(1).is_err()), "its archive is closed");
        assert_eq!(direct(&mut game, SDMC, "/b")[1..4], [errors::NOT_FOUND.0, move_handles(1), 0]);
        assert_eq!(direct(&mut game, 0x55, "/a")[1..4], [errors::NOT_FOUND.0, move_handles(1), 0]);
    }
}

#[test]
fn directories() {
    for on_worker in [false, true] {
        let mut game = Game::new(on_worker);
        let sd = game.open_archive(SDMC);
        for name in ["/d/", "/d/one", "/d/two", "/d/three"] {
            match name.strip_suffix('/') {
                Some(name) => game.at_path(0x0809, sd, name, &[0]),
                None => game.at_path(0x0808, sd, name, &[0, 3, 0]),
            };
        }
        let ([kind, size], name) = game.text(0, NAME, "/d");
        let reply = game.user(0x080B, &[sd[0], sd[1], kind, size], &name);
        assert_eq!(reply[0], header(0x080B, 1, 2));
        let directory = game.session_of(&reply);
        let entry = size_of::<DirEntry>() as u32;
        let read = |game: &mut Game, room: u32, count| {
            let buffer = game.mapped(DATA, room * entry, 2);
            let reply = game.call(&directory, 0x0801, &[count], &buffer);
            assert_eq!((reply[0], reply[1], &reply[3..5]), (header(0x0801, 2, 2), 0, &buffer[..]));
            reply[2]
        };
        assert_eq!(read(&mut game, 4, 1), 1);
        let first: Vec<u8> = game.get(DATA, 0x21C + 12);
        assert_eq!(first[0x220..], [3, 0, 0, 0, 0, 0, 0, 0]);
        // One that has no room is not lost.
        assert_eq!(read(&mut game, 1, 9), 1);
        assert_eq!(read(&mut game, 4, 9), 1);
        assert_eq!(read(&mut game, 4, 9), 0);
        assert_eq!(game.call(&directory, 0x0802, &[], &[])[..2], [header(0x0802, 1, 0), 0]);
        game.let_go(directory.clone());
        drop(directory);
        game.rig.m.collect();
        assert!(game.with(|fs, _| fs.directories.is_empty()));

        let ([kind, size], name) = game.text(0, NAME, "/e");
        let reply = game.user(0x080B, &[sd[0], sd[1], kind, size], &name);
        assert_ne!(reply[1], 0);
        assert_eq!((reply[0], &reply[2..4]), (header(0x080B, 1, 2), &[move_handles(1), 0][..]));
    }
}

#[test]
fn subfiles_and_links() {
    let mut game = Game::new(false);
    let sd = game.open_archive(SDMC);
    game.at_path(0x0808, sd, "/a", &[0, 8, 0]);
    let file = game.open_file(sd, "/a", 3);
    game.write(&file, 0, b"01234567");
    game.call(&file, 0x080A, &[5], &[]);

    let open = |game: &mut Game, file: &KRef, offset: i64, size: i64| {
        let words = [offset as u32, (offset >> 32) as u32, size as u32, (size >> 32) as u32];
        let reply = game.call(file, 0x0801, &words, &[]);
        assert_eq!(reply[0], header(0x0801, 1, 2));
        reply
    };
    let part = open(&mut game, &file, 2, 4);
    let part = game.session_of(&part);
    assert_eq!(game.size(&part), 4);
    assert_eq!(game.call(&part, 0x080B, &[], &[])[2], 5, "the priority of the file");
    assert_eq!(game.read(&part, 0, 0x100).unwrap(), b"2345");
    // Only the length is cut off, as in the C++.
    assert_eq!(game.read(&part, 1, 4).unwrap(), b"3456");
    let refused = errors::UNSUPPORTED_OPEN_FLAGS.0;
    assert_eq!(game.write(&part, 0, b"x"), [refused, 0]);
    assert_eq!(game.call(&part, 0x0805, &[1, 0], &[])[..2], [header(0x0805, 1, 0), refused]);
    assert_eq!(game.call(&part, 0x0809, &[], &[])[..2], [header(0x0809, 1, 0), refused]);
    assert_eq!(open(&mut game, &part, 0, 1)[1..4], [refused, move_handles(1), 0]);
    let beyond = errors::WRITE_BEYOND_END.0;
    for (offset, size) in [(-1, 1), (0, -1), (5, 4), (i64::MAX, i64::MAX)] {
        assert_eq!(open(&mut game, &file, offset, size)[1], beyond, "{offset} {size}");
    }
    let whole = open(&mut game, &file, 0, 8);
    assert_eq!(whole[1], 0, "up to the end");

    // Also from a part, a link has the whole file.
    let reply = game.call(&part, 0x080C, &[], &[]);
    assert_eq!(reply[0], header(0x080C, 1, 2));
    let link = game.session_of(&reply);
    assert_eq!((game.size(&link), game.read(&link, 0, 3).unwrap()), (8, b"012".to_vec()));
    assert_eq!(game.call(&link, 0x080B, &[], &[])[2], 5);
    assert_eq!(game.write(&link, 8, b"8"), [0, 1]);
    assert_eq!((game.size(&link), game.size(&file)), (9, 8), "a session knows of its own writes");

    // The file stays open as long as one of them does.
    game.let_go(file);
    game.let_go(link);
    assert_eq!(game.read(&part, 0, 1).unwrap(), b"2");
    let SessionFile { offset, size, .. } = game.with(|fs, m| fs.session_file(m, part.id())).unwrap();
    assert_eq!((offset, size), (2, 4));
}

/// An archive with one file, which counts what is done with it.
struct Fake {
    slow: bool,
    cached: bool,
    log: Mutex<Vec<String>>,
}
const FAKE_DELAYS: Delays =
    Delays { open_ns: 3_000_000, read_ns_per_byte: 1000.0, read_offset_ns: 0.0, read_minimum_ns: 0 };
struct FakeHandle(Arc<Fake>);
impl ArchiveFactory for FakeHandle {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn open(&self, path: &ArchivePath, program_id: u64) -> KResult<Box<dyn Archive>> {
        self.0.log.lock().push(format!("open {path:?} {program_id:x}"));
        Ok(Box::new(FakeHandle(self.0.clone())))
    }
    fn format(&self, path: &ArchivePath, info: &FormatInfo, program_id: u64, buckets: (u32, u32)) -> KResult {
        self.0.log.lock().push(format!("format {path:?} {program_id:x} {buckets:?} {info:?}"));
        Ok(())
    }
    fn format_info(&self, _path: &ArchivePath, _program_id: u64) -> KResult<FormatInfo> {
        Ok(FormatInfo { total_size: 1, directories: 2, files: 3, duplicate_data: 4, padding: [0; 3] })
    }
    fn is_slow(&self) -> bool {
        self.0.slow
    }
}
#[rustfmt::skip]
impl Archive for FakeHandle {
    fn name(&self) -> String { "fake".into() }
    fn open_file(&self, _: &ArchivePath, mode: Mode, _: u32) -> KResult<Box<dyn ArchiveFile>> {
        self.0.log.lock().push(format!("file {}", mode.0));
        Ok(Box::new(FakeHandle(self.0.clone())))
    }
    fn open_directory(&self, _: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> { Err(errors::NOT_FOUND) }
    fn delete_file(&self, _: &ArchivePath) -> KResult { self.0.log.lock().push("delete".into()); Ok(()) }
    fn rename_file(&self, _: &ArchivePath, _: &ArchivePath) -> KResult { Ok(()) }
    fn delete_directory(&self, _: &ArchivePath, _: bool) -> KResult { Ok(()) }
    fn create_file(&self, _: &ArchivePath, _: u64, _: u32) -> KResult { Ok(()) }
    fn create_directory(&self, _: &ArchivePath, _: u32) -> KResult { Ok(()) }
    fn rename_directory(&self, _: &ArchivePath, _: &ArchivePath) -> KResult { Ok(()) }
    fn free_bytes(&self) -> u64 { 0 }
    fn close(&self) { self.0.log.lock().push("close".into()); }
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult {
        if action == 0 { return Err(errors::COMMAND_NOT_ALLOWED); }
        output.iter_mut().zip(input).for_each(|(out, byte)| *out = byte + 1);
        Ok(())
    }
    fn set_secure_value(&self, slot: u32, value: u64, flush: bool) -> KResult {
        self.0.log.lock().push(format!("secure {slot} {value:x} {flush}"));
        Ok(())
    }
    fn secure_value(&self, slot: u32) -> KResult<(bool, bool, u64)> {
        if slot == 0 { Err(errors::NOT_FOUND) } else { Ok((true, false, 0x1_0000_0002)) }
    }
    fn open_delay_ns(&self) -> u64 { FAKE_DELAYS.open_ns }
    fn is_slow(&self) -> bool { self.0.slow }
}
#[rustfmt::skip]
impl ArchiveFile for FakeHandle {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        if offset == 1 { return Err(errors::NOT_FOUND); }
        out.fill(7);
        Ok(out.len())
    }
    fn write(&self, _: u64, _: &[u8], _: bool, _: bool) -> KResult<usize> { Err(errors::INSUFFICIENT_SPACE) }
    fn size(&self) -> u64 { 0x1000 }
    fn set_size(&self, size: u64) -> bool { size < 9 }
    fn delays(&self) -> Delays { FAKE_DELAYS }
    fn is_slow(&self) -> bool { self.0.slow }
    fn is_cached(&self, _: u64, _: usize) -> bool { self.0.cached }
}
fn game_with_fake(on_worker: bool, slow: bool, cached: bool) -> (Game, Arc<Fake>) {
    let mut game = Game::new(on_worker);
    let fake = Arc::new(Fake { slow, cached, log: Mutex::default() });
    let factory = Arc::new(FakeHandle(fake.clone()));
    game.with(|fs, _| fs.archives().register(ArchiveId::SaveData, factory));
    (game, fake)
}

/// How long the guest waits, to a tenth of a millisecond, and what it reads before and after.
fn wait_of(game: &mut Game, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) -> i64 {
    game.send(session, id, normal, translate);
    let mut waited = 0;
    while game.sleeps() {
        assert!(waited < LONG);
        game.rig.reply_after(100_000);
        waited += 1;
    }
    waited
}
#[test]
fn delays() {
    // At once on the host, and as long as it takes on the console for the guest.
    for (slow, cached) in [(false, false), (true, true)] {
        let (mut game, _) = game_with_fake(false, slow, cached);
        Arc::make_mut(&mut game.rig.m.settings).deterministic_async_operations = slow;
        let archive = game.open_archive(SAVE_DATA);
        let ([kind, size], name) = game.text(0, NAME, "/a");
        let fs = game.fs.clone();
        let wait = wait_of(&mut game, &fs, 0x0802, &[0, archive[0], archive[1], kind, size, 1, 0], &name);
        assert!((30..=31).contains(&wait), "{wait}");
        let reply: Reply = game.rig.reply_after(0);
        let file = game.session_of(&reply);
        game.put(DATA_2, &[0; 4]);
        let buffer = game.mapped(DATA_2, 0x800, 2);
        game.send(&file, 0x0802, &[0, 0, 0x7D0], &buffer);
        // From a cache the data comes with the reply, else before it.
        assert_eq!(game.get(DATA_2, 1)[0], if cached { 0 } else { 7 });
        let mut waited = 0;
        while game.sleeps() {
            game.rig.reply_after(100_000);
            waited += 1;
        }
        assert!((20..=21).contains(&waited), "{waited}");
        assert_eq!(game.get(DATA_2 + 0x7CF, 2), [7, 0]);
        // An error takes as long.
        let wait = wait_of(&mut game, &file, 0x0802, &[1, 0, 0x7D0], &buffer);
        assert!((20..=21).contains(&wait), "{wait}");
        assert_eq!(game.rig.reply_after(0)[1..3], [errors::NOT_FOUND.0, 0]);
    }
}

#[test]
fn run_ahead_reads_small_pieces_at_once() {
    let (mut game, _) = game_with_fake(true, true, false);
    let archive = game.open_archive(SAVE_DATA);
    let file = game.open_file(archive, "/a", 1);
    game.with(|fs, _| fs.set_run_ahead(true));
    let buffer = game.mapped(DATA_2, 0x800, 2);
    assert_eq!(wait_of(&mut game, &file, 0x0802, &[0, 0, 0x7D0], &buffer), 0);
    assert_eq!(game.rig.reply_after(40_000)[1..3], [0, 0x7D0]);
    // The guest would see the difference to a run without Run-Ahead.
    Arc::make_mut(&mut game.rig.m.settings).deterministic_async_operations = true;
    assert!((20..=21).contains(&wait_of(&mut game, &file, 0x0802, &[0, 0, 0x7D0], &buffer)));
    game.rig.reply_after(0);
    Arc::make_mut(&mut game.rig.m.settings).deterministic_async_operations = false;
    game.with(|fs, _| fs.set_run_ahead(false));
    assert_eq!(game.read(&file, 0, 4).unwrap(), [7; 4], "a worker does it");
}

#[test]
fn errors_of_files_and_what_goes_to_archives() {
    for (on_worker, slow) in [(false, false), (true, false), (false, true)] {
        let (mut game, fake) = game_with_fake(on_worker, slow, false);
        let archive = game.open_archive(SAVE_DATA);
        let file = game.open_file(archive, "/a", 3);
        assert_eq!(game.write(&file, 0, b"abc"), [errors::INSUFFICIENT_SPACE.0, 0]);
        assert_eq!(game.call(&file, 0x0805, &[9, 0], &[])[..2], [header(0x0805, 1, 0), errors::INSUFFICIENT_SPACE.0]);
        assert_eq!(game.size(&file), 0x1000);
        assert_eq!(game.call(&file, 0x0805, &[8, 0], &[])[1], 0);
        assert_eq!(game.size(&file), 8);

        game.put(DATA, &[1, 2, 3, 4]);
        game.put(DATA_2, &[9; 4]);
        let buffers = [game.mapped(DATA, 4, 1), game.mapped(DATA_2, 4, 2)].concat();
        let control = |game: &mut Game, action, out| {
            let reply = game.user(0x080D, &[archive[0], archive[1], action, 4, out], &buffers);
            assert_eq!(reply[0], header(0x080D, 1, 0));
            (reply[1], game.get(DATA_2, 4))
        };
        assert_eq!(control(&mut game, 0, 4), (errors::COMMAND_NOT_ALLOWED.0, vec![9; 4]));
        assert_eq!(control(&mut game, 1, 0), (0, vec![9; 4]));
        assert_eq!(control(&mut game, 1, 2), (0, vec![2, 3, 9, 9]));
        assert_ne!(control(&mut game, 1, 5).0, 0, "more than the buffer");

        let reply = game.user(0x0875, &[archive[0], archive[1], 3, 0x11, 0x22, 1], &[]);
        assert_eq!(reply[..2], [header(0x0875, 1, 0), 0]);
        let reply = game.user(0x0876, &[archive[0], archive[1], 3], &[]);
        assert_eq!(reply[..6], [header(0x0876, 5, 0), 0, 1, 0, 2, 1]);
        let reply = game.user(0x0876, &[archive[0], archive[1], 0], &[]);
        assert_eq!(reply[..2], [header(0x0876, 1, 0), errors::NOT_FOUND.0]);

        game.user(0x080E, &archive, &[]);
        let log = fake.log.lock().clone();
        assert_eq!(log, ["open [Empty] 4000001234500", "file 3", "secure 3 2200000011 true", "close"]);
    }
}

#[test]
fn save_data_is_formatted() {
    let (mut game, fake) = game_with_fake(true, false, false);
    let info = "FormatInfo { total_size: 1024, directories: 3, files: 4, duplicate_data: 1, padding: [0, 0, 0] }";
    let reply = game.user(0x080F, &[2, 3, 4, 5, 6, 1], &[]);
    assert_eq!(reply[..2], [header(0x080F, 1, 0), 0]);
    assert_eq!(fake.log.lock().pop().unwrap(), format!("format [Invalid] 4000001234500 (5, 6) {info}"));
    let name = [static_buffer(1, 0), game.at(NAME).0];
    let reply = game.user(0x084C, &[SAVE_DATA, 1, 1, 2, 3, 4, 5, 6, 1], &name);
    assert_eq!(reply[..2], [header(0x084C, 1, 0), 0]);
    assert_eq!(fake.log.lock().pop().unwrap(), format!("format [Empty] 4000001234500 (5, 6) {info}"));
    let reply = game.user(0x084C, &[SDMC, 1, 1, 2, 3, 4, 5, 6, 1], &name);
    assert_eq!(reply[1], errors::INVALID_PATH.0);
    let reply = game.user(0x084C, &[SAVE_DATA, 2, 1, 2, 3, 4, 5, 6, 1], &name);
    assert_eq!(reply[1], ResultCode::unimplemented(ErrorModule::FS).0);

    let reply = game.user(0x0845, &[SAVE_DATA, 1, 1], &name);
    assert_eq!(reply[..6], [header(0x0845, 5, 0), 0, 1, 2, 3, 1]);
    let reply = game.user(0x0845, &[0x55, 1, 1], &name);
    let unimplemented = ResultCode::unimplemented(ErrorModule::FS).0;
    assert_eq!(reply[..6], [header(0x0845, 5, 0), unimplemented, 0, 0, 0, 0]);
}

#[test]
fn ext_and_system_save_data() {
    let mut game = Game::new(true);
    game.put(DATA, b"icon");
    let icon = game.mapped(DATA, 4, 1);
    let info = |media: u32, id: u32| [media | 0x500, id, 0, 0];
    let create = |game: &mut Game, media| {
        let reply = game.user(0x0851, &[&info(media, 0x77)[..], &[1, 2, 0x4000, 0, 4]].concat(), &icon);
        assert_eq!((reply[0], &reply[2..4]), (header(0x0851, 1, 2), &icon[..]));
        reply[1]
    };
    assert_eq!(create(&mut game, 1), 0);
    let dirs = game.with(|fs, _| fs.archives.dirs.clone());
    let path = |media, id| cal3ds_fs::ext_save::path(&dirs, media, id);
    assert_eq!(std::fs::read(path(MediaType::Sdmc, 0x77).with_extension("icon")).unwrap(), b"icon");
    // The format of an ext save data can be asked for.
    game.put(NAME, bytemuck::cast_slice(&[1u32, 0x77, 0]));
    let name = [static_buffer(12, 0), game.at(NAME).0];
    let reply = game.user(0x0845, &[ArchiveId::ExtSaveData as u32, 2, 12], &name);
    assert_eq!(reply[..6], [header(0x0845, 5, 0), 0, 0x4000, 1, 2, 0]);
    for _ in 0..2 {
        assert_eq!(game.user(0x0852, &info(1, 0x77), &[])[..2], [header(0x0852, 1, 0), 0]);
        assert!(!path(MediaType::Sdmc, 0x77).exists());
    }
    assert_eq!(game.user(0x0852, &info(2, 0x77), &[])[1], ResultCode::UNKNOWN.0);
    assert_eq!(game.user(0x0852, &info(9, 0x77), &[])[1], ResultCode::UNKNOWN.0);
    // The old commands. More of an icon than the buffer has is refused.
    let reply = game.user(0x0830, &[0, 0x78, 0, 4, 1, 2], &icon);
    assert_eq!(reply[..4], [header(0x0830, 1, 2), 0, icon[0], icon[1]]);
    let shared = path(MediaType::Nand, 0x0004_8000_0000_0078);
    assert!(shared.exists(), "shared data is found under any high id");
    assert_ne!(game.user(0x0830, &[0, 0x79, 0, 5, 1, 2], &icon)[1], 0);
    assert_eq!(game.user(0x0835, &[0, 0x78], &[])[..2], [header(0x0835, 1, 0), 0]);
    assert!(!shared.exists(), "the command has no high id either");
    assert_eq!(game.user(0x0830, &[0, 0x78, 0, 4, 1, 2], &icon)[1], 0);
    assert_eq!(game.user(0x0852, &[0, 0x78, 0x4_8000, 0], &[])[1], 0);
    assert!(!shared.exists());

    let system = |high, low| cal3ds_fs::system_save::path(&dirs, &cal3ds_fs::system_save::binary_path(high, low));
    let reply = game.user(0x0856, &[1, 0x2_0001, 0x1000, 0x200, 1, 2, 3, 4, 0], &[]);
    assert_eq!(reply[..2], [header(0x0856, 1, 0), 0]);
    assert!(system(1, 0x2_0001).is_dir());
    let reply = game.user(0x0810, &[0x2_0002, 0x1000, 0x200, 1, 2, 3, 4, 0], &[]);
    assert_eq!(reply[..2], [header(0x0810, 1, 0), 0]);
    assert!(system(0, 0x2_0002).is_dir());
    assert_eq!(game.user(0x0857, &[1, 0x2_0001], &[])[..2], [header(0x0857, 1, 0), 0]);
    assert!(!system(1, 0x2_0001).exists());
    assert_eq!(game.user(0x0857, &[1, 0x2_0001], &[])[1], ResultCode::UNKNOWN.0);
}

#[test]
fn facts() {
    let mut game = Game::new(true);
    let resource = [0, 512, 16384, 0x80000, 0x80000];
    let answers: &[(u16, &[u32], &[u32])] = &[
        (0x0813, &[], &[0, 0]),
        (0x0814, &[], &resource),
        (0x0815, &[], &resource),
        (0x0849, &[0], &resource),
        (0x0817, &[], &[0, 1]),
        (0x0818, &[], &[0, 1]),
        (0x0821, &[], &[0, 0]),
        (0x083D, &[], &[0, 1]),
        (0x0840, &[], &[0]),
        (0x085A, &[1], &[0]),
        (0x085D, &[1], &[0]),
        (0x0868, &[], &[0, 2]),
        (0x0863, &[], &[0, u32::MAX]),
        (0x0862, &[6], &[0]),
        (0x0863, &[], &[0, 6]),
        // Secure values: none exists, and all can be set.
        (0x0865, &[1, 2, 3, 4, 5], &[0]),
        (0x0866, &[3, 4, 5], &[0, 0, 0, 0]),
        (0x086E, &[3, 1, 2], &[0]),
        (0x086F, &[3], &[0, 0, 1, 0, 0]),
        // Seeds, by title.
        (0x087D, &[], &[0, 0]),
        (0x087B, &[7, 8], &[errors::ROMFS_NOT_FOUND.0]),
        (0x087A, &[7, 8, 1, 2, 3, 4], &[0]),
        (0x087D, &[], &[0, 1]),
        (0x087B, &[7, 8], &[0, 1, 2, 3, 4]),
        (0x087C, &[7, 8], &[0]),
        (0x087C, &[7, 8], &[errors::ROMFS_NOT_FOUND.0]),
        (0x0880, &[7, 8], &[0]),
        // Partitions of a card: update, manual, download play.
        (0x083A, &[2, 7, 8, 1], &[0, 7]),
        (0x083A, &[2, 7, 8, 2], &[0, 1]),
        (0x083A, &[2, 7, 8, 3], &[0, 2]),
        (0x083A, &[2, 7, 8, 4], &[ResultCode::UNKNOWN.0]),
        (0x083A, &[1, 7, 8, 1], &[ResultCode::UNKNOWN.0]),
        (0x083A, &[9, 7, 8, 2], &[ResultCode::UNKNOWN.0]),
    ];
    for (id, words, answer) in answers {
        let reply = game.user(*id, words, &[]);
        assert_eq!(reply[0], header(*id, answer.len() as u32, 0), "{id:#x}");
        assert_eq!(&reply[1..=answer.len()], *answer, "{id:#x} {words:?}");
    }
    let reply = game.user(0x0881, &[7, 8], &[]);
    assert_eq!(reply[..2], [header(0x0881, 0x21, 0), errors::ROMFS_NOT_FOUND.0]);
    assert_eq!(reply[2..0x22], [0; 0x20]);
    let reply = game.user(0x0861, &[0x0B05_0000], &[CALLING_PID, 0]);
    assert_eq!(reply[..2], [header(0x0861, 1, 0), 0]);

    Arc::make_mut(&mut game.rig.m.settings).use_virtual_sd = false;
    assert_eq!(game.user(0x0817, &[], &[])[2], 0);
    assert_eq!(game.user(0x0818, &[], &[])[2], 0);
    game.with(|fs, _| fs.set_gamecard(Some("card.3ds".into())));
    assert_eq!(game.user(0x0821, &[], &[])[2], 1);
}

#[test]
fn control_of_secure_saves() {
    let mut game = Game::new(true);
    game.put(DATA_2, &[9; 4]);
    let buffers = [game.mapped(DATA, 4, 1), game.mapped(DATA_2, 4, 2)].concat();
    assert_eq!(game.user(0x0867, &[1, 4, 2], &buffers)[..2], [header(0x0867, 1, 0), 0]);
    assert_eq!(game.get(DATA_2, 4), [0, 0, 9, 9]);
}

#[test]
fn programs_and_products() {
    let mut game = Game::new(true);
    let dirs = game.with(|fs, _| fs.archives.dirs.clone());
    let installed = dirs.path(UserPath::Sdmc).join("Nintendo 3DS/0/0/title/a.app");
    let media = game.with(|fs, _| {
        fs.set_gamecard(Some(installed.join("card")));
        [installed.clone(), dirs.path(UserPath::Nand).join("title/a.app"), "game.3ds".into(), installed.join("card")]
            .map(|path| fs.media_of(&path))
    });
    assert_eq!(installed_on(&dirs, &installed), Some(MediaType::Sdmc));
    assert_eq!(installed_on(&dirs, Path::new("game.3ds")), None);
    assert_eq!(media, [MediaType::Sdmc, MediaType::Nand, MediaType::GameCard, MediaType::GameCard]);

    // What is unknown keeps the header of an answer, and the word of the command.
    assert_eq!(game.user(0x082F, &[44], &[])[..2], [header(0x082F, 5, 0), 0xC880_4465]);
    assert_eq!(game.user(0x082E, &[44], &[])[..2], [header(0x082E, 6, 0), 0xC880_4465]);
    game.with(|fs, _| {
        fs.register_program(
            44,
            ProgramInfo { program_id: TITLE, ext_data_id: 0, media: MediaType::Sdmc, path: installed },
        );
        assert_eq!(fs.registered_gamecard(), None);
        fs.register_program(
            45,
            ProgramInfo { program_id: TITLE, ext_data_id: 0, media: MediaType::GameCard, path: "a.3ds".into() },
        );
        assert_eq!(fs.registered_gamecard(), Some(Path::new("a.3ds")));
        assert_eq!(fs.program(44).unwrap().program_id, TITLE);
        fs.register_product(44, ProductInfo { code: *b"CTR-P-ABCD\0\0\0\0\0\0", maker: 1, remaster: 2 });
    });
    let title = [TITLE as u32, (TITLE >> 32) as u32];
    assert_eq!(game.user(0x082F, &[44], &[])[..6], [header(0x082F, 5, 0), 0, title[0], title[1], 1, 0]);
    assert_eq!(game.user(0x082F, &[45], &[])[4], 2);
    let reply = game.user(0x082E, &[44], &[]);
    assert_eq!(reply[..2], [header(0x082E, 6, 0), 0]);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&reply[2..6]), b"CTR-P-ABCD\0\0\0\0\0\0");
    assert_eq!(reply[6], 0x0002_0001);

    // `friends` must not tell a server of the card.
    let code = game.rig.m.kernel.get::<Process>(game.rig.process).unwrap().code_set.id();
    game.rig.m.kernel.get_mut::<CodeSet>(code).unwrap().name = "friends".into();
    assert_eq!(game.user(0x082F, &[45], &[])[4], 1);
}

#[test]
fn a_frame_that_may_be_thrown_away_changes_nothing() {
    for on_worker in [false, true] {
        let mut game = Game::new(on_worker);
        let sd = game.open_archive(SDMC);
        game.at_path(0x0808, sd, "/a", &[0, 4, 0]);
        let file = game.open_file(sd, "/a", 3);
        let folder = game.with(|fs, _| fs.archives.dirs.path(UserPath::Sdmc));
        speculation::set_active(true);
        assert_eq!(game.read(&file, 0, 4).unwrap(), [0; 4]);
        assert!(!speculation::take_abort(), "a read is fine");
        let aborts = |what: &str, game: &mut Game, run: &mut dyn FnMut(&mut Game) -> u32, code: u32| {
            speculation::set_active(true);
            assert_eq!(run(game), code, "{what}");
            assert!(speculation::take_abort(), "{what}");
        };
        aborts("write", &mut game, &mut |game| game.write(&file, 0, b"abcdef")[0], 0);
        assert_eq!(game.size(&file), 4);
        aborts("size", &mut game, &mut |game| game.call(&file, 0x0805, &[1, 0], &[])[1], 0);
        aborts("delete", &mut game, &mut |game| game.at_path(0x0804, sd, "/a", &[]), 0);
        aborts("create", &mut game, &mut |game| game.at_path(0x0808, sd, "/b", &[0, 4, 0]), 0);
        aborts("folder", &mut game, &mut |game| game.at_path(0x0809, sd, "/c", &[0]), 0);
        let not_found = errors::FILE_NOT_FOUND.0;
        aborts("open", &mut game, &mut |game| game.open_file_reply(sd, "/d", 7)[1], not_found);
        aborts("format", &mut game, &mut |game| game.user(0x080F, &[2, 3, 4, 5, 6, 1], &[])[1], 0);
        aborts("system", &mut game, &mut |game| game.user(0x0857, &[1, 2], &[])[1], 0);
        speculation::set_active(false);
        assert_eq!(std::fs::read(folder.join("a")).unwrap(), [0; 4]);
        assert!(["b", "c", "d"].iter().all(|name| !folder.join(name).exists()));
    }
}

#[test]
fn states() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut game = Game::new(false);
        let sd = game.open_archive(SDMC);
        game.at_path(0x0808, sd, "/a", &[0, 8, 0]);
        // Opened with `create`, which must not happen again.
        let file = game.open_file(sd, "/a", 7);
        game.write(&file, 0, b"01234567");
        let part = game.call(&file, 0x0801, &[2, 0, 4, 0], &[]);
        let part = game.session_of(&part);
        let ([kind, size], name) = game.text(0, NAME, "/");
        let reply = game.user(0x080B, &[sd[0], sd[1], kind, size], &name);
        let directory = game.session_of(&reply);
        game.user(0x0862, &[6], &[]);
        game.with(|fs, _| {
            fs.register_program(
                4,
                ProgramInfo { program_id: 5, ext_data_id: 0, media: MediaType::GameCard, path: "a.3ds".into() },
            );
            fs.register_product(4, ProductInfo { code: [1; 16], maker: 2, remaster: 3 });
        });
        let state = game.state(mode);

        // One that is open stays as it is.
        let open = |fs: &Fs| Arc::as_ptr(&fs.files.values().next().unwrap().file).cast::<u8>();
        let before = game.with(|fs, _| open(fs));
        game.load(&state, mode);
        assert_eq!(game.with(|fs, _| open(fs)), before);

        // Others are opened again.
        game.with(|fs, _| {
            *fs.archives() = ArchiveManager::new(&{
                let mut rig = Rig::new();
                rig.m.dirs = fs.archives.dirs.clone();
                rig.m
            });
            fs.files.clear();
            fs.slots.clear();
            fs.directories.clear();
            fs.clients.clear();
            fs.programs.clear();
            fs.products.clear();
            fs.registered_gamecard = None;
            fs.priority = 0;
        });
        game.load(&state, mode);
        assert_eq!(game.read(&part, 0, 9).unwrap(), b"2345");
        assert_eq!(game.write(&file, 8, b"8"), [0, 1]);
        let buffer = game.mapped(DATA, 0x228, 2);
        assert_eq!(game.call(&directory, 0x0801, &[1], &buffer)[1..3], [0, 1]);
        assert_eq!(game.user(0x0863, &[], &[])[2], 6);
        assert_eq!(game.user(0x082F, &[4], &[])[1..5], [0, 5, 0, 2]);
        assert_eq!(game.user(0x082E, &[4], &[])[6], 0x0003_0002);
        assert_eq!(game.with(|fs, _| fs.registered_gamecard().map(Path::to_owned)), Some("a.3ds".into()));
        assert_eq!(game.with(|fs, _| *fs.clients.values().next().unwrap()), TITLE);
        assert_eq!(game.at_path(0x0808, sd, "/new", &[0, 1, 0]), 0, "the archive's handle is there");
        let next = game.open_archive(SDMC);
        assert_eq!(next, [2, 0]);

        // A file that is gone is not made again.
        game.with(|fs, _| fs.files.clear());
        let folder = game.with(|fs, _| fs.archives.dirs.path(UserPath::Sdmc));
        std::fs::remove_file(folder.join("a")).unwrap();
        game.load(&state, mode);
        assert!(!folder.join("a").exists());
        assert_eq!(game.read(&file, 0, 1), Err(errors::FILE_NOT_FOUND.0));
    }
}

/// Another thread of the game closes the session while a worker is busy with a command of it.
#[test]
fn a_session_closed_under_a_command() {
    let mut game = Game::new(true);
    let (sd, folder) = (game.open_archive(SDMC), game.with(|fs, _| fs.archives.dirs.path(UserPath::Sdmc)));
    game.at_path(0x0808, sd, "/a", &[0, 8, 0]);
    let file = game.open_file(sd, "/a", 3);
    game.send(&file, 0x0805, &[3, 0], &[]);
    assert!(game.sleeps());
    game.let_go(file);
    assert_eq!(game.with(|fs, _| (fs.files.len(), fs.slots.len())), (0, 0));
    while game.sleeps() {
        std::thread::sleep(std::time::Duration::from_millis(1));
        game.rig.reply_after(LONG);
    }
    assert_eq!(game.rig.reply_after(0)[..2], [header(0x0805, 1, 0), 0]);
    assert_eq!(std::fs::metadata(folder.join("a")).unwrap().len(), 3);
}

#[test]
fn a_file_for_a_guest_and_back() {
    let mut game = Game::new(true);
    let fake = Arc::new(Fake { slow: false, cached: false, log: Mutex::default() });
    let session = game.with(|fs, m| fs.open_file_session(m, Box::new(FakeHandle(fake)))).unwrap();
    assert_eq!(game.size(&session), 0x1000);
    assert_eq!(game.read(&session, 0, 2).unwrap(), [7, 7]);
    game.with(|fs, m| {
        let file: &mut dyn std::any::Any = fs.file_of_session(m, session.id()).unwrap();
        assert!(file.downcast_mut::<FakeHandle>().is_some());
        assert_eq!(fs.session_file(m, session.id()).unwrap().size, 0x1000);
    });
    let user = game.fs.id();
    let thread = game.rig.thread;
    game.with(|fs, m| {
        assert_eq!(fs.file_of_session(m, user).err(), Some(INVALID_HANDLE));
        assert_eq!(fs.file_of_session(m, thread).err(), Some(INVALID_HANDLE));
    });
}

#[test]
fn ports_are_in_their_places() {
    assert_eq!(Fs::PORTS[usize::from(FILE_PORT)].commands[0].name, "OpenSubFile");
    assert_eq!(Fs::PORTS[usize::from(DIRECTORY_PORT)].commands[0].name, "Read");
    for port in Fs::PORTS {
        assert!(port.commands.is_sorted_by_key(|command| command.id));
    }
}

/// With numbers from the Python package `cryptography`.
#[test]
fn movable_is_sealed() {
    let movable = std::array::from_fn(|i| (i * 7 + 3) as u8);
    let sealed = seal_movable(&movable, &std::array::from_fn(|i| i as u8), &std::array::from_fn(|i| i as u8 + 16));
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert_eq!(sealed.len(), 0x130);
    assert_eq!(hex(&sealed[..16]), "92310927bfb6bc8cd233c57bd5280947");
    assert_eq!(hex(&sealed[16..32]), "8a70c262d9ba07d6d1cbcb8896d06da0");
    assert_eq!(hex(&sealed[0x120..]), "3d91d62097337c9cef04e81b3343337c");

    let mut game = Game::new(true);
    let buffer = game.mapped(DATA, 0x130, 2);
    let reply = game.user(0x084A, &[], &buffer);
    assert_eq!(reply[..2], [header(0x084A, 1, 0), 0xD880_47FA], "there is no file");
}
