// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-cecd`: tests of the StreetPass boxes and services.

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::{StateMode, VAddr};
use cal3ds_common::files::UserDirs;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{CALLING_PID, COMMAND_WORDS, header, mapped_buffer};
use std::path::PathBuf;

const TITLE: u32 = 0x000E_C300;
/// `CecOpenMode::check`, with create and write.
const CHECK: u32 = 0x1C;

/// A console with a program that has a session, and three buffers of a page.
struct Program {
    rig: Rig,
    session: KRef,
    folder: PathBuf,
}
impl Drop for Program {
    fn drop(&mut self) {
        speculation::set_active(false);
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}
type Answer = [u32; COMMAND_WORDS];

impl Program {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-cecd-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(folder.clone());
        install::<Cecd>(&mut rig.m);
        let session = rig.connect("cecd:s").unwrap();
        Self { rig, session, folder }
    }
    /// With the folders of a title.
    fn with_box(name: &str) -> Self {
        let mut program = Self::new(name);
        for kind in [PathType::MBOX_DIR, PathType::INBOX_DIR, PathType::OUTBOX_DIR] {
            assert_eq!(program.open(kind, 8), [0, 0]);
        }
        program
    }
    fn file(&self, path: &str) -> PathBuf {
        self.folder.join(format!("nand/data/{}/sysdata/00010026/00000000{path}", "0".repeat(32)))
    }
    fn stored(&self, path: &str) -> Vec<u8> {
        std::fs::read(self.file(path)).unwrap()
    }
    fn in_box(&self, path: &str) -> String {
        format!("/CEC/000ec300/{path}")
    }
    fn at(&self, buffer: u32) -> VAddr {
        self.rig.memory().offset(0x1000 * buffer)
    }
    fn put(&self, buffer: u32, data: &[u8]) {
        self.rig.space().write_block(self.at(buffer), data);
    }
    fn get(&self, buffer: u32, len: usize) -> Vec<u8> {
        let mut data = vec![0; len];
        self.rig.space().read_block(self.at(buffer), &mut data);
        data
    }
    /// Words, a process id if it is wanted, and the buffers 0, 1, .. of these sizes. They have to come back in the reply,
    /// behind `reply` words, unless that is 0.
    fn call(&mut self, id: u16, words: &[u32], pid: bool, buffers: &[u32], reply: u32) -> Answer {
        let lent: Vec<u32> =
            buffers.iter().zip(0..).flat_map(|(size, at)| [mapped_buffer(*size, 3), self.at(at).0]).collect();
        let translate = lent.len() as u32 + if pid { 2 } else { 0 };
        let mut command = vec![header(id, words.len() as u32, translate)];
        command.extend(words);
        command.extend(if pid { &[CALLING_PID, 0][..] } else { &[] });
        command.extend(&lent);
        let answer = self.rig.call(&self.session, &command);
        if reply != 0 {
            assert_eq!(answer[0], header(id, reply, lent.len() as u32), "{id:#x}: {:#x}", answer[1]);
            assert_eq!(answer[1 + reply as usize..][..lent.len()], lent, "{id:#x}");
        }
        answer
    }
    fn open(&mut self, kind: PathType, mode: u32) -> [u32; 2] {
        let answer = self.call(1, &[TITLE, kind.0, mode], true, &[], 2);
        [answer[1], answer[2]]
    }
    /// `OpenAndWrite`
    fn store(&mut self, title: u32, kind: PathType, mode: u32, data: &[u8]) -> u32 {
        self.put(0, data);
        self.call(0x11, &[data.len() as u32, title, kind.0, mode], true, &[data.len() as u32], 1)[1]
    }
    /// `WriteMessage` into the outbox.
    fn send(&mut self, id: [u8; 8], data: &[u8]) -> u32 {
        self.put(0, data);
        self.put(1, &id);
        self.call(6, &[TITLE, 1, 8, data.len() as u32], false, &[data.len() as u32, 8], 1)[1]
    }
    fn cecd<R>(&mut self, f: impl FnOnce(&mut Cecd) -> R) -> R {
        self.rig.m.with::<Cecd, _>(|cecd, _| f(cecd)).unwrap()
    }
}

/// Only what the service looks at: magic, sizes, id.
fn message(id: [u8; 8], body: &[u8]) -> Vec<u8> {
    let mut data = vec![0; 0x70];
    data[..2].copy_from_slice(b"``");
    data[8..12].copy_from_slice(&0x70u32.to_le_bytes());
    data[12..16].copy_from_slice(&(body.len() as u32).to_le_bytes());
    data[0x20..0x28].copy_from_slice(&id);
    data.extend(body);
    data.extend([0; HMAC_SIZE]);
    data
}
fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_le_bytes()).collect()
}
/// Ids of an index in order: the host lists a folder as it likes.
fn ids(index: &[u8]) -> Vec<[u8; 8]> {
    assert_eq!(index[..4], *b"gg\0\0");
    let mut ids = index[8..].as_chunks().0.to_vec();
    assert_eq!((ids.len() as u32, index.len() % 8), (word(index, 4), 0));
    ids.sort();
    ids
}

#[test]
fn paths_of_all_kinds() {
    let path = |kind| PathType(kind).path(0x00AB_CDEF);
    assert_eq!(path(1), "/CEC/MBoxList____");
    assert_eq!(path(2), "/CEC/00abcdef/MBoxInfo____");
    assert_eq!(path(3), "/CEC/00abcdef/InBox___/BoxInfo_____");
    assert_eq!(path(4), "/CEC/00abcdef/OutBox__/BoxInfo_____");
    assert_eq!(path(5), "/CEC/00abcdef/OutBox__/OBIndex_____");
    assert_eq!(path(6), "/CEC/00abcdef/InBox___/_");
    assert_eq!(path(7), "/CEC/00abcdef/OutBox__/_");
    assert_eq!(path(10), "/CEC");
    assert_eq!(path(11), "/CEC/00abcdef");
    assert_eq!(path(12), "/CEC/00abcdef/InBox___");
    assert_eq!(path(13), "/CEC/00abcdef/OutBox__");
    assert_eq!(path(100), "/CEC/00abcdef/MBoxData.000");
    assert_eq!(path(110), "/CEC/00abcdef/MBoxData.010");
    assert_eq!(path(150), "/CEC/00abcdef/MBoxData.050");
    assert_eq!(path(8), "/CEC/00abcdef/MBoxData.4294967204");
    // The last letters of the console's own base64 are + and -, and nothing fills it up.
    let id = [0xFB, 0xEF, 0xFF, 0xFF, 0, 1, 2, 3];
    assert_eq!(PathType::INBOX_DIR.message(1, &id), "/CEC/00000001/InBox___/_++---wABAgM");
}

#[test]
fn results_are_those_of_the_cpp() {
    assert_eq!((NO_DATA.0, NOT_AUTHORIZED.0), (0xC881_0BEF, 0xC881_0BEA));
}

#[test]
fn a_new_console_has_a_log_and_an_empty_list() {
    let program = Program::new("new");
    let log = program.stored("/eventlog.dat");
    assert_eq!((log.len(), &log[..4]), (0x3_0D54, &[1, 0x41, 0x12, 0][..]));
    assert!(log[3..].iter().all(|byte| *byte == 0));
    let list = program.stored("/CEC/MBoxList____");
    assert_eq!((list.len(), &list[..5]), (0x18C, &[0x68, 0x68, 0, 0, 1][..]));
    assert!(list[5..].iter().all(|byte| *byte == 0));

    // It is made once.
    std::fs::write(program.file("/CEC/MBoxList____"), [7]).unwrap();
    Boxes::open(&program.rig.m.dirs);
    assert_eq!(program.stored("/CEC/MBoxList____"), [7]);
}

#[test]
fn without_a_save_every_command_fails() {
    let mut program = Program::new("none");
    let file = program.folder.join("no folder");
    std::fs::write(&file, []).unwrap();
    program.cecd(|cecd| cecd.boxes = Boxes::open(&UserDirs::new(file)));
    assert_eq!(program.open(PathType::MBOX_LIST, 2), [NO_DATA.0, 0]);
    assert_eq!(program.open(PathType::ROOT_DIR, 2), [NO_DATA.0, 0]);
    assert_eq!(program.call(9, &[TITLE, 0, 0], false, &[0], 1)[1], NO_DATA.0);
}

/// `OpenAndRead` of a title that never met anybody.
#[test]
fn the_inbox_reads_empty_offline() {
    let mut program = Program::new("offline");
    program.put(0, &[0xAA; 0x60]);
    let answer = program.call(0x12, &[0x60, TITLE, 2, 0x1012], true, &[0x60], 2);
    assert_eq!(answer[1..3], [NO_DATA.0, 0]);
    assert_eq!(program.get(0, 0x60), [0xAA; 0x60]);

    let answer = program.call(0x12, &[0x200, TITLE, 1, 2], true, &[0x200], 2);
    assert_eq!(answer[1..3], [0, 0x18C]);
    // Zeros behind the end of the file.
    assert_eq!(program.get(0, 0x200), [program.stored("/CEC/MBoxList____"), vec![0; 0x74]].concat());
    let answer = program.call(0x12, &[0x200, TITLE, 10, 2], true, &[0x200], 2);
    assert_eq!(answer[1..3], [NOT_AUTHORIZED.0, 0]);
    // More than the buffer has.
    assert_eq!(program.call(0x12, &[0x201, TITLE, 1, 2], true, &[0x200], 0)[1], INVALID_BUFFER_DESCRIPTOR.0);
}

#[test]
fn streetpass_stops_and_says_so() {
    let mut program = Program::new("stop");
    for (id, command) in [(0xB, 1), (0xC, 0xB), (0xC, 0x16)] {
        assert_eq!(program.call(id, &[command], false, &[], 1)[1], 0);
    }
    assert_eq!((command_name(0), command_name(0xB), command_name(0x15)), ("None", "Stop", "End"));
    assert_eq!(command_name(0x16), "Unknown");
    assert_eq!(program.call(0xE, &[], false, &[], 2)[1..3], [0, NDM_STATUS_IDLE]);
    program.put(0, &[5; 8]);
    assert_eq!(program.call(0xD, &[1, 8], false, &[8], 1)[1], 0);
    assert_eq!(program.get(0, 8), [5; 8]);
}

#[test]
fn each_event_has_its_command() {
    let mut program = Program::new("events");
    let events =
        program.cecd(|cecd| [&cecd.info_event, &cecd.change_state_event, &cecd.info_sys_event].map(|event| event.id()));
    for ((id, pid), event) in [(0xF, false), (0x10, false), (0x402, true)].into_iter().zip(events) {
        let answer = program.call(id, &[], pid, &[], 0);
        assert_eq!(answer[..3], [header(id, 1, 2), 0, 0]);
        let process = program.rig.process;
        assert_eq!(program.rig.m.kernel.resolve(process, answer[3]).unwrap().id(), event);
    }
}

#[test]
fn directories_are_opened_and_made() {
    let mut program = Program::new("directories");
    // The list is in there.
    assert_eq!(program.open(PathType::ROOT_DIR, 2), [0, 1]);
    assert_eq!(program.open(PathType::MBOX_DIR, 2), [NO_DATA.0, 0]);
    assert!(!program.file("/CEC/000ec300").exists());
    assert_eq!(program.open(PathType::MBOX_DIR, 8), [0, 0]);
    assert_eq!(program.open(PathType::INBOX_DIR, 8), [0, 0]);
    assert_eq!(program.open(PathType::MBOX_DIR, 2), [0, 1]);
    // One that cannot be made counts as made.
    assert_eq!(program.open(PathType(13), 8), [0, 0]);
    // Files are read and written, not directories.
    assert_eq!(program.call(2, &[8], false, &[8], 2)[1..3], [NOT_AUTHORIZED.0, 0]);
    assert_eq!(program.call(5, &[8], false, &[8], 1)[1], NOT_AUTHORIZED.0);
    assert_eq!(program.store(TITLE, PathType::MBOX_DIR, CHECK, &[1]), NOT_AUTHORIZED.0);
}

#[test]
fn a_file_is_open_for_one_read_or_write() {
    let mut program = Program::with_box("session");
    let icon = PathType(101);
    // Nothing was opened, or the box is missing.
    let other = program.rig.connect("cecd:u").unwrap();
    let first = std::mem::replace(&mut program.session, other);
    assert_eq!(program.call(2, &[8], false, &[8], 0)[..2], [header(2, 1, 0), NO_DATA.0]);
    program.session = first;

    // It is made even if the program only wants to read it.
    assert_eq!(program.open(icon, 2), [0, 0]);
    program.put(0, b"0123456789");
    assert_eq!(program.call(5, &[10], false, &[10], 1)[1], 0);
    assert_eq!(program.stored("/CEC/000ec300/MBoxData.001"), b"0123456789");
    assert_eq!(program.call(5, &[10], false, &[10], 0)[1], NO_DATA.0);

    assert_eq!(program.open(icon, 2), [0, 10]);
    program.put(0, &[0xFF; 12]);
    assert_eq!(program.call(2, &[12], false, &[12], 2)[1..3], [0, 10]);
    assert_eq!(program.get(0, 12), b"0123456789\0\0");
    assert_eq!(program.call(2, &[12], false, &[12], 0)[1], NO_DATA.0);

    // A shorter file does not keep the old end.
    program.open(icon, 4);
    assert_eq!(program.call(5, &[3], false, &[10], 1)[1], 0);
    assert_eq!(program.stored("/CEC/000ec300/MBoxData.001").len(), 3);

    program.open(icon, 2);
    assert_eq!(program.cecd(|cecd| cecd.sessions.len()), 1);
    let session = program.session.id();
    program.cecd(|cecd| assert!(cecd.sessions.values().all(|session| session.file.is_some())));
    // The program closes its session.
    program.session = program.rig.connect("cecd:s").unwrap();
    program.rig.m.collect();
    assert!(program.rig.m.kernel.get::<cal3ds_kernel::ipc::ClientSession>(session).is_none());
    assert_eq!(program.cecd(|cecd| cecd.sessions.len()), 0);
}

#[test]
fn the_program_id_is_written_when_its_file_is_opened() {
    let mut program = Program::with_box("program-id");
    let code = program.rig.m.kernel.get::<Process>(program.rig.process).unwrap().code_set.id();
    program.rig.m.kernel.get_mut::<CodeSet>(code).unwrap().program_id = 0x0004_0000_000E_C300;
    assert_eq!(program.open(PathType::MBOX_PROGRAM_ID, 2), [0, 0]);
    assert_eq!(program.stored("/CEC/000ec300/MBoxData.050"), 0x0004_0000_000E_C300u64.to_le_bytes());
    assert_eq!(program.open(PathType::MBOX_PROGRAM_ID, 2), [0, 8]);
    // Without the box there is nowhere to write it.
    let answer = program.call(1, &[5, 150, 2], true, &[], 2);
    assert_eq!(answer[1..3], [NO_DATA.0, 0]);
}

#[test]
fn messages_there_and_back() {
    let mut program = Program::with_box("messages");
    let id = [1, 2, 3, 4, 5, 6, 7, 0xFF];
    let sent = message(id, b"hello");
    assert_eq!(program.send(id, &sent), 0);
    assert_eq!(program.stored("/CEC/000ec300/OutBox__/_AQIDBAUGB-8"), sent);
    // What is shorter than the old one leaves its end.
    assert_eq!(program.send(id, &sent[..0x70]), 0);
    assert_eq!(program.stored("/CEC/000ec300/OutBox__/_AQIDBAUGB-8"), sent);

    // ReadMessage(title, outbox, size of the id, size), id, buffer
    program.put(0, &id);
    program.put(1, &[0xEE; 0x200]);
    let answer = program.call(3, &[TITLE, 1, 8, 0x100], false, &[8, 0x200], 2);
    assert_eq!(answer[1..3], [0, sent.len() as u32]);
    let got = program.get(1, 0x200);
    assert_eq!((&got[..sent.len()], &got[sent.len()..0x100]), (&sent[..], &vec![0; 0x100 - sent.len()][..]));
    assert_eq!(got[0x100..], [0xEE; 0x100]);
    // Only a part, shorter than a header.
    assert_eq!(program.call(3, &[TITLE, 1, 8, 4], false, &[8, 0x200], 2)[1..3], [0, 4]);

    // Nothing in the inbox, nor in the box of another title.
    assert_eq!(program.call(3, &[TITLE, 0, 8, 0x100], false, &[8, 0x200], 2)[1..3], [NO_DATA.0, 0]);
    assert_eq!(program.call(6, &[5, 1, 8, 8], false, &[8, 8], 1)[1], NO_DATA.0);

    // Delete(title, kind, outbox, size of the id), id
    assert_eq!(program.call(8, &[TITLE, 7, 1, 8], false, &[8], 1)[1], 0);
    assert!(!program.file("/CEC/000ec300/OutBox__/_AQIDBAUGB-8").exists());
    assert_ne!(program.call(8, &[TITLE, 7, 1, 8], false, &[8], 1)[1], 0);
    assert_eq!(program.store(TITLE, PathType(110), 4, b"title"), 0);
    assert_eq!(program.call(8, &[TITLE, 110, 0, 0], false, &[8], 1)[1], 0);
    assert!(!program.file("/CEC/000ec300/MBoxData.010").exists());
    assert_eq!(program.call(8, &[TITLE, 11, 0, 0], false, &[8], 1)[1], 0);
    assert!(!program.file("/CEC/000ec300").exists());
}

/// RFC 4231, test case 1 with its key filled up with zeros, which is the same key for HMAC.
#[test]
fn messages_are_signed() {
    let mut program = Program::with_box("hmac");
    let mut key = [0; HMAC_SIZE];
    key[..20].fill(0x0B);
    let digest = [
        0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b, 0xf1, 0x2b, 0x88, 0x1d,
        0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c, 0x2e, 0x32, 0xcf, 0xf7,
    ];
    let id = [0; 8];
    let mut data = message(id, b"Hi There");
    let size = data.len() as u32;
    program.put(0, &data);
    program.put(1, &key);
    program.put(2, &id);
    // WriteMessageWithHMAC: message, key, id
    let sizes = [size, HMAC_SIZE as u32, 8];
    assert_eq!(program.call(7, &[TITLE, 1, 8, size], false, &sizes, 1)[1], 0);
    data[0x78..].copy_from_slice(&digest);
    let path = "/CEC/000ec300/OutBox__/_AAAAAAAAAAA";
    assert_eq!(program.stored(path), data);
    // Only the file is signed.
    assert_eq!(program.get(0, size as usize)[0x78..], [0; HMAC_SIZE]);

    let (body, hmac) = signed_parts(&data).unwrap();
    assert_eq!((&data[body], &data[hmac]), (&b"Hi There"[..], &digest[..]));

    // ReadMessageWithHMAC: id, key, buffer. A message that somebody changed is handed over all the same.
    program.put(0, &id);
    for changed in [false, true] {
        data[0x70] ^= changed as u8;
        std::fs::write(program.file(path), &data).unwrap();
        let answer = program.call(4, &[TITLE, 1, 8, size], false, &[8, HMAC_SIZE as u32, 0x200], 2);
        assert_eq!((answer[1], answer[2]), (0, size));
        assert_eq!(program.get(2, size as usize), data);
    }
    let answer = program.call(4, &[TITLE, 0, 8, size], false, &[8, HMAC_SIZE as u32, 0x200], 2);
    assert_eq!(answer[1..3], [NO_DATA.0, 0]);
}

#[test]
fn sizes_of_a_message_are_checked() {
    let mut program = Program::with_box("sizes");
    program.put(1, &[1; HMAC_SIZE]);
    let good = message([0; 8], b"body");
    let len = good.len() as u32;
    let file = program.file("/CEC/000ec300/OutBox__/_AAAAAAAAAAA");
    for (header_size, body_size) in [(u32::MAX, 4), (0x70, u32::MAX), (u32::MAX, u32::MAX), (0x70, 5), (0x80, 0)] {
        let mut bad = good.clone();
        bad[8..16].copy_from_slice(&words(&[header_size, body_size]));
        assert_eq!(signed_parts(&bad), None);
        program.put(0, &bad);
        let answer = program.call(7, &[TITLE, 1, 8, len], false, &[len, HMAC_SIZE as u32, 8], 0);
        assert_eq!(answer[..2], [header(7, 1, 0), BAD_MESSAGE.0]);
        assert!(!file.exists());

        // One that is there already can be read.
        std::fs::write(&file, &bad).unwrap();
        program.put(0, &[0; 8]);
        let answer = program.call(4, &[TITLE, 1, 8, len], false, &[8, HMAC_SIZE as u32, 0x200], 2);
        assert_eq!(answer[1..3], [0, len]);
        std::fs::remove_file(&file).unwrap();
    }
    // Sizes above those of the buffers.
    for (id, sizes) in [(6, vec![0x100, 8]), (7, vec![0x100, 0x20, 8])] {
        for normal in [[TITLE, 1, 8, u32::MAX], [TITLE, 1, u32::MAX, 0x100]] {
            assert_eq!(program.call(id, &normal, false, &sizes, 0)[1], INVALID_BUFFER_DESCRIPTOR.0);
        }
    }
    assert!(!file.exists());
    // A message without anything in it.
    assert_eq!(program.send([0; 8], &[]), 0);
    assert!(program.stored("/CEC/000ec300/OutBox__/_AAAAAAAAAAA").is_empty());
}

/// "New Game" of Ridge Racer 3D: the index is empty, and the game asks until it is in order.
#[test]
fn an_index_is_made_from_the_messages() {
    let mut program = Program::with_box("index");
    let index = "/CEC/000ec300/OutBox__/OBIndex_____";
    let set_data = |program: &mut Program| program.call(9, &[TITLE, 0, 0], false, &[0], 1)[1];
    assert_eq!(program.open(PathType::OUTBOX_INDEX, 2), [0, 0]);
    assert_eq!(set_data(&mut program), 0);
    assert_eq!(program.stored(index), b"gg\0\0\0\0\0\0");
    assert_eq!(program.open(PathType::OUTBOX_INDEX, 2), [0, 8]);

    // More than one reading of the folder has.
    let all: Vec<[u8; 8]> = (0..40).map(|number| [number; 8]).collect();
    for id in &all {
        assert_eq!(program.send(*id, &message(*id, b"")), 0);
    }
    // What is no message: too short for an id, and a folder.
    std::fs::write(program.file("/CEC/000ec300/OutBox__/_short"), [0; 0x27]).unwrap();
    std::fs::create_dir(program.file("/CEC/000ec300/OutBox__/_folder")).unwrap();
    // An old index that is longer.
    std::fs::write(program.file(index), [0xFF; 0x400]).unwrap();
    assert_eq!(set_data(&mut program), 0);
    assert_eq!(ids(&program.stored(index)), all);

    // As many as the box takes. An info that is not one does not count.
    let info = program.file("/CEC/000ec300/OutBox__/BoxInfo_____");
    let mut data = words(&[0x6262, 0x20, 0, 0, 5, 0, 5, 0]);
    for (bytes, count) in [(0x20, 5), (0x1F, 40)] {
        std::fs::write(&info, &data[..bytes]).unwrap();
        assert_eq!(set_data(&mut program), 0);
        assert_eq!(ids(&program.stored(index)).len(), count);
    }
    data[0] = 0;
    std::fs::write(&info, &data).unwrap();
    assert_eq!(set_data(&mut program), 0);
    assert_eq!(ids(&program.stored(index)).len(), 40);

    // Other options do nothing, and a title without an outbox hears of it.
    std::fs::remove_file(program.file(index)).unwrap();
    for (option, size) in [(1, 0), (2, 0), (0, 8), (1, 8)] {
        assert_eq!(program.call(9, &[TITLE, size, option], false, &[8], 1)[1], 0);
    }
    assert!(!program.file(index).exists());
    assert_eq!(program.call(9, &[5, 0, 0], false, &[0], 1)[1], NO_DATA.0);
}

#[test]
fn an_index_that_is_handed_over_is_corrected() {
    let mut program = Program::with_box("set-index");
    let index = "/CEC/000ec300/OutBox__/OBIndex_____";
    let set_data = |program: &mut Program, data: &[u8]| {
        program.put(0, data);
        assert_eq!(program.call(9, &[TITLE, data.len() as u32, 2], false, &[data.len() as u32], 1)[1], 0);
    };
    // No messages: the length stays, and the count is that of the folder.
    set_data(&mut program, &words(&[0x1234_0000, 7, 8, 9]));
    assert_eq!(program.stored(index), words(&[0x1234_6767, 0, 8, 9]));
    set_data(&mut program, &[1]);
    assert_eq!(program.stored(index), b"gg\0\0\0\0\0\0");

    let sent: Vec<[u8; 8]> = (0..9).map(|number| [number; 8]).collect();
    for id in &sent {
        program.send(*id, &message(*id, b""));
    }
    for data in [words(&[0x6767, 1, 5, 5]), words(&[0, 0]), words(&[0x6767, 0, 1, 2, 3, 4]), vec![9; 0x100]] {
        std::fs::write(program.file(index), [0xFF; 0x400]).unwrap();
        set_data(&mut program, &data);
        let stored = program.stored(index);
        assert_eq!(ids(&[&stored[..2], &[0, 0], &stored[4..]].concat()), sent);
    }
    // A title without an outbox does not hear of it here.
    program.put(0, &[0; 8]);
    assert_eq!(program.call(9, &[5, 8, 2], false, &[8], 1)[1], 0);
}

fn names(list: &[u8]) -> Vec<String> {
    let count = usize::from(u16::from_le_bytes([list[8], list[9]]));
    let names = list[12..].as_chunks::<16>().0;
    assert!(names[count..].iter().all(|name| *name == [0; 16]));
    names[..count].iter().map(|name| String::from_utf8(name.to_vec()).unwrap().replace('\0', "")).collect()
}

#[test]
fn the_list_of_boxes_is_repaired() {
    let mut program = Program::with_box("list");
    let path = "/CEC/MBoxList____";
    let list = |program: &mut Program, title: u32, mode: u32, data: &[u8]| {
        assert_eq!(program.store(title, PathType::MBOX_LIST, mode, data), 0);
        program.stored(path)
    };
    // As it is without the bit.
    assert_eq!(list(&mut program, TITLE, 0xC, &[9; 0x18C]), [9; 0x18C]);

    // A wrong magic number costs the list its titles.
    let stored = list(&mut program, TITLE, CHECK, &[9; 0x18C]);
    assert_eq!((stored.len(), &stored[..8]), (0x18C, b"hh\0\0\x01\0\0\0".as_slice()));
    assert_eq!(names(&stored), ["000ec300"]);
    // A second title, and the first one again.
    let stored = list(&mut program, 0xAB, CHECK, &stored);
    assert_eq!(names(&stored), ["000ec300", "000000ab"]);
    assert_eq!(list(&mut program, TITLE, CHECK, &stored), stored);
    // The version is put right without a loss.
    let mut old = stored.clone();
    old[4] = 7;
    assert_eq!(list(&mut program, TITLE, CHECK, &old), stored);

    // It is full at 24, and one with more is left alone.
    let mut full = stored.clone();
    for number in 2..30 {
        full = list(&mut program, 0x1000 + number, CHECK, &full);
    }
    assert_eq!((names(&full).len(), full.len()), (24, 0x18C));
    let mut broken = full.clone();
    broken[8] = 25;
    assert_eq!(list(&mut program, TITLE, CHECK, &broken), broken);

    // Without a title: the folders.
    std::fs::create_dir(program.file("/CEC/ab")).unwrap();
    std::fs::create_dir(program.file("/CEC/0123456789")).unwrap();
    let stored = list(&mut program, 0, CHECK, &[0; 0x18C]);
    let mut found = names(&stored);
    found.sort();
    assert_eq!(found, ["000ec300", "01234567", "ab"]);
    // They come after those that are there, as far as there is room.
    assert_eq!(names(&list(&mut program, 0, CHECK, &stored)).len(), 6);
    let mut most = full.clone();
    most[8] = 23;
    most[12 + 16 * 23..].fill(0);
    assert_eq!(names(&list(&mut program, 0, CHECK, &most)).len(), 24);
    // A file that is too short gets all of its header.
    assert_eq!(names(&list(&mut program, TITLE, CHECK, b"hh")), ["000ec300"]);
    assert_eq!(program.stored(path).len(), 0x18C);
}

#[test]
fn infos_of_boxes_are_repaired() {
    let mut program = Program::with_box("info");
    let mut store = |kind: PathType, path: &str, data: &[u8]| {
        assert_eq!(program.store(TITLE, kind, CHECK, data), 0);
        program.stored(&program.in_box(path))
    };
    // The box: only its magic number.
    let mut info = vec![7; 0x64];
    let stored = store(PathType::MBOX_INFO, "MBoxInfo____", &info);
    info[..2].copy_from_slice(b"cc");
    assert_eq!(stored, info);
    assert_eq!(store(PathType::MBOX_INFO, "MBoxInfo____", b"cc").len(), 0x60);

    // magic, info size, max box size, box size, max messages, messages, max batch, max message size
    let inbox = "InBox___/BoxInfo_____";
    let stored = store(PathType::INBOX_INFO, inbox, &words(&[0xABCD_0001, 5, 1, 2, 30, 4, 0, 6]));
    assert_eq!(stored, words(&[0xABCD_6262, 0x20, 1, 2, 30, 4, 30, 6]));
    let good = words(&[0x6262, 0x20, 1, 2, 30, 4, 10, 6]);
    assert_eq!(store(PathType::INBOX_INFO, inbox, &good), good);
    let longer = [words(&[0x6262, 0x28, 1, 2, 30, 4, 10, 6]), vec![3; 8]].concat();
    assert_eq!(store(PathType::INBOX_INFO, inbox, &longer), longer);

    let outbox = "OutBox__/BoxInfo_____";
    let stored = store(PathType::OUTBOX_INFO, outbox, &words(&[0, 0, 1, 2, 30, 4, 0, 6]));
    assert_eq!(stored, words(&[0x6262, 0x20, 1, 2, 30, 0, 30, 6]));
}

#[test]
fn the_info_of_an_outbox_has_the_headers_of_its_messages() {
    let mut program = Program::with_box("outbox");
    // More than the eight that the C++ has room for.
    let sent: Vec<Vec<u8>> = (1..=10).map(|number| message([number; 8], &[number; 5])).collect();
    for data in &sent {
        program.send(data[0x20..0x28].try_into().unwrap(), data);
    }
    let headers = |stored: &[u8], count: usize| {
        assert_eq!(stored.len(), 0x20 + 0x70 * count);
        assert_eq!((word(stored, 4) as usize, word(stored, 0x14) as usize), (stored.len(), count));
        let mut headers = stored[0x20..].as_chunks::<0x70>().0.to_vec();
        headers.sort();
        headers
    };
    let expected: Vec<[u8; 0x70]> = sent.iter().map(|data| *data.first_chunk().unwrap()).collect();
    let outbox = program.in_box("OutBox__/BoxInfo_____");
    assert_eq!(program.store(TITLE, PathType::OUTBOX_INFO, CHECK, &words(&[0x6262, 0x20, 0, 0, 30, 0, 30, 0])), 0);
    let stored = program.stored(&outbox);
    assert_eq!(headers(&stored, 10), expected);
    // The same again changes nothing, though its count is not 0 any more. This time with Open and Write.
    assert_eq!(program.open(PathType::OUTBOX_INFO, CHECK), [0, stored.len() as u32]);
    program.put(0, &stored);
    assert_eq!(program.call(5, &[stored.len() as u32], false, &[stored.len() as u32], 1)[1], 0);
    assert_eq!(program.stored(&outbox), stored);
    // As many as the box takes.
    assert_eq!(program.store(TITLE, PathType::OUTBOX_INFO, CHECK, &words(&[0x6262, 0x20, 0, 0, 3, 0, 3, 0])), 0);
    headers(&program.stored(&outbox), 3);
}

#[test]
fn data_of_the_system() {
    let mut program = Program::new("system");
    let read = |program: &mut Program, kind: u32, size: u32| {
        program.put(1, &[0xAA; 4]);
        assert_eq!(program.call(0xA, &[size, kind, 4], false, &[4, 4], 1)[1], 0);
        program.get(1, 4)
    };
    assert_eq!(read(&mut program, 1, 4), [0x7F, 0x7F, 0xAA, 0xAA]);
    install::<Cfg>(&mut program.rig.m);
    program.rig.m.with::<Cfg, _>(|cfg, _| cfg.config().set_eula_version((3, 9))).unwrap();
    // The minor one comes first.
    assert_eq!(read(&mut program, 1, 4), [9, 3, 0xAA, 0xAA]);
    assert_eq!(read(&mut program, 1, 1), [9, 0xAA, 0xAA, 0xAA]);
    assert_eq!(read(&mut program, 2, 4), [1, 0xAA, 0xAA, 0xAA]);
    assert_eq!(read(&mut program, 3, 4), [0, 0xAA, 0xAA, 0xAA]);
    assert_eq!(read(&mut program, 4, 4), [0xAA; 4]);
}

fn saved(cecd: &Cecd, mode: StateMode) -> Vec<u8> {
    let mut state = Vec::new();
    cecd.save(&mut StateWriter::new(&mut state, mode));
    state
}
fn load(cecd: &mut Cecd, state: &[u8], mode: StateMode) -> Result<(), StateError> {
    let mut r = StateReader::new(state, mode);
    let events = [&cecd.info_event, &cecd.info_sys_event, &cecd.change_state_event];
    let mut objects = vec![None; events.iter().map(|event| event.id().index as usize + 1).max().unwrap()];
    for event in events {
        objects[event.id().index as usize] = Some(event.clone());
    }
    r.set_objects(objects);
    cecd.load(&mut r)
}

#[test]
fn a_file_is_open_again_after_a_state() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut program = Program::with_box(&format!("state-{mode:?}"));
        program.store(TITLE, PathType(101), 4, b"icon");
        assert_eq!(program.open(PathType(101), 2), [0, 4]);
        let state = program.cecd(|cecd| saved(cecd, mode));
        assert_eq!(program.call(2, &[4], false, &[4], 2)[1..3], [0, 4]);
        program.open(PathType::ROOT_DIR, 2);

        program.cecd(|cecd| load(cecd, &state, mode)).unwrap();
        program.put(0, &[0; 4]);
        assert_eq!(program.call(2, &[4], false, &[4], 2)[1..3], [0, 4]);
        assert_eq!(program.get(0, 4), b"icon");

        // A file that is gone is not made again.
        let path = program.file("/CEC/000ec300/MBoxData.001");
        std::fs::remove_file(&path).unwrap();
        program.cecd(|cecd| load(cecd, &state, mode)).unwrap();
        assert_eq!(program.call(2, &[4], false, &[4], 0)[1], NO_DATA.0);
        assert!(!path.exists());
        program.cecd(|cecd| assert_eq!(load(cecd, &state[..state.len() - 1], mode), Err(StateError::Truncated)));
    }
}

#[test]
fn a_frame_that_is_thrown_away_changes_no_file() {
    let mut program = Program::with_box("speculation");
    program.store(TITLE, PathType(101), 4, b"icon");
    program.open(PathType(101), 2);
    let state = program.cecd(|cecd| saved(cecd, StateMode::RunAhead));

    let aborts = |program: &mut Program, id: u16, words: &[u32], pid: bool, buffers: &[u32]| {
        speculation::set_active(true);
        program.call(id, words, pid, buffers, 0);
        speculation::set_active(false);
        speculation::take_abort()
    };
    assert!(!aborts(&mut program, 0x12, &[4, TITLE, 101, 2], true, &[4]), "reading is fine");
    assert!(!aborts(&mut program, 1, &[TITLE, 10, 8], true, &[]), "so is a directory that is there");
    // A file that is there is opened and read in one frame, while the checkpoint has the same one open.
    assert!(!aborts(&mut program, 1, &[TITLE, 101, 2], true, &[]), "Open of a file that is there");
    assert!(!aborts(&mut program, 2, &[4], false, &[4]), "Read of what the same frame opened");
    assert_eq!(program.get(0, 4), b"icon");
    // The frame before the state is read again.
    program.cecd(|cecd| load(cecd, &state, StateMode::RunAhead)).unwrap();
    assert!(aborts(&mut program, 5, &[4], false, &[4]), "Write");
    assert!(aborts(&mut program, 2, &[4], false, &[4]), "Read closes a file of the checkpoint");
    assert!(aborts(&mut program, 1, &[TITLE, 110, 2], true, &[]), "Open");
    std::fs::write(program.file("/CEC/000ec300/MBoxData.050"), [7; 8]).unwrap();
    assert!(aborts(&mut program, 1, &[TITLE, 150, 2], true, &[]), "Open of the program id, which writes it");
    assert_eq!(program.stored("/CEC/000ec300/MBoxData.050"), [7; 8]);
    assert!(aborts(&mut program, 1, &[5, 11, 8], true, &[]), "Open of a new directory");
    assert!(aborts(&mut program, 6, &[TITLE, 1, 8, 8], false, &[8, 8]), "WriteMessage");
    assert!(aborts(&mut program, 8, &[TITLE, 101, 0, 0], false, &[8]), "Delete");
    assert!(aborts(&mut program, 9, &[TITLE, 0, 0], false, &[0]), "SetData");
    assert!(aborts(&mut program, 9, &[TITLE, 8, 2], false, &[8]), "SetData with an index");
    assert!(aborts(&mut program, 0x11, &[4, TITLE, 101, 4], true, &[4]), "OpenAndWrite");
    assert_eq!(program.stored("/CEC/000ec300/MBoxData.001"), b"icon");
    for path in ["OutBox__", "InBox___"] {
        assert_eq!(std::fs::read_dir(program.file(&program.in_box(path))).unwrap().count(), 0);
    }
    assert!(!program.file("/CEC/00000005").exists() && !program.file("/CEC/000ec300/MBoxData.010").exists());

    program.cecd(|cecd| load(cecd, &state, StateMode::RunAhead)).unwrap();
    assert_eq!(program.call(2, &[4], false, &[4], 2)[1..3], [0, 4]);
}
