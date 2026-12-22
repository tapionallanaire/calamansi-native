// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-boss`: BOSS (SpotPass).

use super::online::{NS_DATA_NOT_FOUND, TASK_NOT_FOUND, UNKNOWN_PROPERTY};
use super::*;
use crate::fs::ProgramInfo;
use crate::loader_api::{AppLoader, FileType};
use crate::services::testing::Rig;
use cal3ds_api::StateMode;
use cal3ds_common::files::UserDirs;
use cal3ds_common::speculation;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{CALLING_PID, copy_handles, header, mapped_buffer};
use cal3ds_kernel::process::Process;
use std::path::{Path, PathBuf};

/// Header of each command and of its reply on success, made from the comments in `boss.h` and the code in `boss.cpp`.
#[rustfmt::skip]
const COMMANDS: &[(u32, u32)] = &[
    (0x00010082, 0x00010040), (0x00020100, 0x00020040), (0x00030000, 0x00030040), (0x00040000, 0x00040080),
    (0x00050042, 0x00050042), (0x00060084, 0x00060044), (0x00070000, 0x00070080), (0x00080002, 0x00080040),
    (0x00090040, 0x00090040), (0x000A0000, 0x000A0080), (0x000B00C2, 0x000B0042), (0x000C0082, 0x000C0042),
    (0x000D0082, 0x000D0042), (0x000E0000, 0x000E0040), (0x000F0042, 0x000F0042), (0x00100102, 0x001000C2),
    (0x00110102, 0x001100C2), (0x00120102, 0x001200C2), (0x00130102, 0x001300C2), (0x00140082, 0x00140042),
    (0x00150042, 0x00150040), (0x00160082, 0x00160082), (0x00170082, 0x00170042), (0x00180082, 0x00180042),
    (0x00190042, 0x00190082), (0x001A0042, 0x001A0082), (0x001B0042, 0x001B0082), (0x001C0042, 0x001C0042),
    (0x001D0042, 0x001D0042), (0x001E0042, 0x001E0042), (0x001F0000, 0x001F0042), (0x00200082, 0x00200102),
    (0x00210042, 0x00210102), (0x00220042, 0x00220102), (0x002300C2, 0x00230082), (0x00240082, 0x00240082),
    (0x00250082, 0x00250042), (0x00260040, 0x00260040), (0x002700C2, 0x00270042), (0x00280102, 0x002800C2),
    (0x00290080, 0x00290040), (0x002A0040, 0x002A0080), (0x002B0080, 0x002B0040), (0x002C0040, 0x002C0080),
    (0x002D0040, 0x002D00C0), (0x002E0040, 0x002E0080), (0x002F0140, 0x002F0040), (0x00300000, 0x003000C0),
    (0x00310100, 0x00310040), (0x00320000, 0x00320140), (0x00330042, 0x00330042), (0x00340042, 0x00340082),
    (0x003500C2, 0x00350042), (0x00360084, 0x00360044), (0x00370084, 0x00370044), (0x04010082, 0x04010040),
    (0x04040080, 0x04040080), (0x040D0182, 0x040D00C2), (0x040E0182, 0x040E00C2), (0x04130082, 0x04130042),
    (0x041500C0, 0x04150040), (0x04160142, 0x04160042), (0x04170182, 0x041700C2), (0x041A0100, 0x041A0040),
    (0x041B00C0, 0x041B0080),
];
/// Number and size of the properties in `online_service.h`, first the numbers and then what is a vector there.
#[rustfmt::skip]
const NUMBERS: &[(u16, usize)] = &[
    (0x00, 1), (0x01, 1), (0x02, 4), (0x03, 4), (0x04, 4), (0x05, 1), (0x06, 1), (0x08, 4), (0x09, 1), (0x0C, 4),
    (0x0E, 4), (0x10, 1), (0x11, 1), (0x12, 1), (0x13, 4), (0x14, 4), (0x16, 4), (0x18, 1), (0x19, 1), (0x1A, 1),
    (0x1B, 4), (0x1C, 4), (0x1D, 1), (0x1E, 1), (0x1F, 1), (0x20, 1), (0x21, 1), (0x22, 1), (0x23, 4), (0x24, 1),
    (0x25, 4), (0x26, 4), (0x27, 4), (0x28, 8), (0x29, 8), (0x2A, 4), (0x2B, 4), (0x2C, 1), (0x2D, 2), (0x2E, 2),
    (0x35, 2), (0x3B, 4), (0x3F, 1),
];
#[rustfmt::skip]
const BLOCKS: &[(u16, usize)] = &[
    (0x07, 0x200), (0x0A, 0x100), (0x0B, 0x200), (0x0D, 0x360), (0x0F, 0xC), (0x15, 0x40), (0x2F, 0x40), (0x36, 0x400), (0x3E, 0x200),
];

const TITLE: u64 = 0x0004_0000_1234_5678;
const EXT_DATA: u64 = 0x0000_0001_0000_0ABC;
const UNKNOWN: u32 = ResultCode::UNKNOWN.0;
const BAD_BUFFER: u32 = INVALID_BUFFER_DESCRIPTOR.0;

struct Title;
impl AppLoader for Title {
    fn file_type(&self) -> FileType {
        FileType::Cxi
    }
    fn path(&self) -> &Path {
        Path::new("")
    }
    fn load(&mut self, _: &mut Machine) -> LoadResult<KRef> {
        Err(LoadError::NotImplemented)
    }
    fn ext_data_id(&mut self) -> LoadResult<u64> {
        Ok(EXT_DATA)
    }
}

/// A file of SpotPass as the console writes it.
fn spotpass_file(program: u64, datatype: u32, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut file = vec![0; 0x34];
    file[0] = 0x18;
    file[0x10..0x14].copy_from_slice(&0x5566_7788u32.to_be_bytes());
    file[0x18..0x20].copy_from_slice(&program.to_be_bytes());
    for (at, value) in [(0x24, datatype), (0x28, payload.len() as u32), (0x2C, id), (0x30, 3)] {
        file[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    file.extend_from_slice(payload);
    file
}

/// A console in a folder, with a title that uses `boss:U`. The folder goes with it.
struct Console {
    folder: PathBuf,
    rig: Rig,
    session: KRef,
}
impl Console {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("cal3ds-boss-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut rig = Rig::new();
        rig.m.dirs = UserDirs::new(folder.clone());
        install::<Fs>(&mut rig.m);
        install::<Boss>(&mut rig.m);
        rig.m.ext.insert(Loaders {
            open: |path, _| if path == Path::new("title.cxi") { Ok(Box::new(Title)) } else { Err(LoadError::Error) },
        });
        let process = rig.m.kernel.get::<Process>(rig.process).unwrap().id;
        let info = ProgramInfo { program_id: TITLE, media: MediaType::Sdmc, path: "title.cxi".into() };
        rig.m.with::<Fs, _>(|fs, _| fs.register_program(process, info));
        let session = rig.connect("boss:U").unwrap();
        Self { folder, rig, session }
    }
    fn started(name: &str) -> Self {
        let mut console = Self::new(name);
        assert_eq!(console.initialize(0), 0);
        console
    }
    fn initialize(&mut self, program: u64) -> u32 {
        let command = [header(1, 2, 2), program as u32, (program >> 32) as u32, CALLING_PID, 0];
        let reply = self.rig.call(&self.session, &command);
        assert_eq!(reply[0], header(1, 1, 0));
        reply[1]
    }
    /// The words, then a buffer of 0x1000 bytes at the start of the memory. The words of the reply before the buffer.
    fn call(&mut self, id: u16, words: &[u32], reply_words: u32) -> Vec<u32> {
        let buffer = [mapped_buffer(0x1000, 3), self.rig.memory().0];
        let command = [&[header(id, words.len() as u32, 2)], words, &buffer].concat();
        let reply = self.rig.call(&self.session, &command);
        assert_eq!(reply[0], header(id, reply_words, 2), "{id:#x}: {:x?}", &reply[..6]);
        let end = 1 + reply_words as usize;
        assert_eq!(reply[end..end + 2], buffer, "{id:#x}");
        reply[1..end].to_vec()
    }
    /// Without buffers in the reply.
    fn plain<const N: usize>(&mut self, command: &[u32], reply_words: u32) -> [u32; N] {
        let reply = self.rig.call(&self.session, command);
        assert_eq!(reply[0], header((command[0] >> 16) as u16, reply_words, 0));
        reply[1..=N].try_into().unwrap()
    }
    fn put(&self, data: &[u8]) {
        self.rig.space().write_block(self.rig.memory(), data);
    }
    fn get(&self, size: usize) -> Vec<u8> {
        let mut data = vec![0; size];
        self.rig.space().read_block(self.rig.memory(), &mut data);
        data
    }
    fn register(&mut self, id: &[u8]) -> u32 {
        self.put(id);
        self.call(0x0B, &[id.len() as u32, 0, 0], 1)[0]
    }
    fn unregister(&mut self, id: &[u8]) -> u32 {
        self.put(id);
        self.call(0x0C, &[id.len() as u32, 0], 1)[0]
    }
    fn send(&mut self, property: u16, value: &[u8]) -> u32 {
        self.put(value);
        self.call(0x14, &[property.into(), value.len() as u32], 1)[0]
    }
    fn receive(&mut self, property: u16, size: u32) -> Vec<u8> {
        self.put(&vec![0xAA; size as usize]);
        assert_eq!(self.call(0x16, &[property.into(), size], 2), [0, size]);
        self.get(size as usize)
    }
    /// Asks for the tasks as a title does.
    fn tasks(&mut self) -> Vec<[u8; 8]> {
        assert_eq!(self.plain::<1>(&[header(0x0E, 0, 0)], 1), [0]);
        let count = self.receive(0x35, 2);
        let list = self.receive(0x36, 0x400);
        let list = list.as_chunks::<8>().0;
        list[..usize::from(u16::from_le_bytes([count[0], count[1]])).min(128)].to_vec()
    }
    /// The ids for a filter, and the memory after them stays as it is.
    fn ns_data_ids(&mut self, filter: u32, max: u32) -> Vec<u32> {
        self.put(&[0xAA; 0x1000]);
        let [result, count, last] = self.call(0x10, &[filter, max, 0, 0], 3)[..] else { unreachable!() };
        assert_eq!((result, last), (0, 0));
        let data = self.get(0x1000);
        let (ids, rest) = data.split_at(4 * count as usize);
        assert!(rest.iter().all(|byte| *byte == 0xAA));
        let mut ids: Vec<u32> = ids.as_chunks().0.iter().map(|id| u32::from_le_bytes(*id)).collect();
        ids.sort_unstable();
        ids
    }
    fn spotpass_folder(&self) -> PathBuf {
        let zeroes = "0".repeat(32);
        let folder = format!("sdmc/Nintendo 3DS/{zeroes}/{zeroes}/extdata/00000001/00000ABC/boss");
        let folder = self.folder.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }
    fn save_data(&self) -> PathBuf {
        self.folder.join(format!("nand/data/{}/sysdata/00010034/00000000", "0".repeat(32)))
    }
    fn write_databases(&self, values: &[u8], strings: &[u8]) {
        std::fs::create_dir_all(self.save_data()).unwrap();
        std::fs::write(self.save_data().join("BOSS_SV.db"), values).unwrap();
        std::fs::write(self.save_data().join("BOSS_SS.db"), strings).unwrap();
    }
    fn state(&mut self, mode: StateMode) -> Vec<u8> {
        let mut state = Vec::new();
        self.rig.m.with::<Boss, _>(|boss, _| boss.save(&mut StateWriter::new(&mut state, mode)));
        state
    }
    fn load(&mut self, state: &[u8], mode: StateMode) -> Result<(), StateError> {
        self.rig
            .m
            .with::<Boss, _>(|boss, _| {
                let event = boss.task_finish_event.clone().unwrap();
                let mut objects = vec![None; event.id().index as usize + 1];
                objects[event.id().index as usize] = Some(event.clone());
                let mut r = StateReader::new(state, mode);
                r.set_objects(objects);
                boss.load(&mut r)
            })
            .unwrap()
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn error_codes() {
    assert_eq!(
        [TASK_NOT_FOUND, NS_DATA_NOT_FOUND, UNKNOWN_PROPERTY].map(|code| code.0),
        [0xC8A0_F833, 0xC8A0_F840, 0xC960_F84D]
    );
}

/// Each command of both ports gives the reply that the C++ gives, with its buffers, and with zeroes where it is a stub.
#[test]
fn every_command_answers_in_its_shape() {
    let mut console = Console::started("commands");
    std::fs::write(console.spotpass_folder().join("a"), spotpass_file(TITLE, 1, 1, &[7; 8])).unwrap();
    let privileged = console.rig.connect("boss:P").unwrap();
    let normal = console.session.clone();
    for port in ["boss:U", "boss:P"] {
        console.session = if port == "boss:P" { privileged.clone() } else { normal.clone() };
        assert_eq!(console.initialize(0), 0);
        let commands = COMMANDS.iter().filter(|(command, _)| port == "boss:P" || command >> 16 < 0x400);
        assert_eq!(commands.clone().count(), if port == "boss:P" { 65 } else { 55 });
        for &(command, answer) in commands {
            let id = (command >> 16) as u16;
            assert!(console.register(&[1]) == 0 && console.send(1, &[1]) == 0);
            let (words, translate) = (command >> 6 & 0x3F, (command & 0x3F) as usize);
            // Mostly right with ones: a task `[1]`, property 1, NsData 1.
            let mut sent = vec![command];
            sent.extend((0..words).map(|_| 1));
            match id {
                0x0027 => sent[2..4].copy_from_slice(&[0, 8]),
                0x0028 => sent[2..5].copy_from_slice(&[4, 0, 4]),
                _ => {}
            }
            let buffers = match id {
                0x0001 | 0x0401 => vec![CALLING_PID, 0],
                0x0008 | 0x0015 => vec![copy_handles(1), 0],
                _ => {
                    let memory = console.rig.memory().0;
                    (0..translate as u32 / 2).flat_map(|at| [mapped_buffer(0x100, 3), memory + 0x200 * at]).collect()
                }
            };
            sent.extend(&buffers);
            let session = console.session.clone();
            let reply = console.rig.call(&session, &sent);
            assert_eq!(reply[..2], [answer, 0], "{port} {command:#010X}");
            let end = 1 + (answer >> 6 & 0x3F) as usize;
            let expected: &[u32] = match id {
                0x000A | 0x002C | 0x041B => &[1],
                0x0010..=0x0013 => &[1, 0],
                0x0016 | 0x001B => &[1],
                0x0028 => &[4, 0],
                0x002D => &[0, 0x5566_7788],
                0x0417 => &[1, 0],
                _ => &[0; 4][..end - 2],
            };
            assert_eq!(&reply[2..end], expected, "{port} {command:#010X}");
            if id == 0x001F {
                assert_eq!(reply[end], copy_handles(1));
            } else {
                let back = (answer & 0x3F) as usize;
                assert_eq!(reply[end..end + back], buffers[..back], "{port} {command:#010X}");
            }
        }
    }
    for port in Boss::PORTS {
        let ids = port.commands.iter().map(|command| u32::from(command.id));
        let has = COMMANDS.iter().map(|(command, _)| command >> 16).filter(|id| port.name == "boss:P" || *id < 0x400);
        assert!(ids.eq(has) && port.commands.iter().all(|command| command.run.is_some()));
        assert_eq!(port.commands[1].name, if port.name == "boss:P" { "RegisterStorage" } else { "SetStorageInfo" });
    }
}

#[test]
fn a_session_has_to_be_initialized() {
    let mut console = Console::new("uninitialized");
    let memory = console.rig.memory().0;
    for (command, _) in COMMANDS {
        let id = (command >> 16) as u16;
        if matches!(id, 0x0B | 0x0C | 0x0E | 0x10..=0x14 | 0x16 | 0x27 | 0x28 | 0x2D) {
            let mut sent = vec![*command; 1 + (command >> 6 & 0x3F) as usize];
            sent.extend(if command & 0x3F == 0 { vec![] } else { vec![mapped_buffer(0x100, 3), memory] });
            assert_eq!(console.plain::<1>(&sent, 1), [UNKNOWN], "{command:#010X}");
        }
    }
    // Each session has tasks of its own, which go when it is closed.
    assert_eq!((console.initialize(0), console.register(b"TASK01\0\0")), (0, 0));
    let first = std::mem::replace(&mut console.session, console.rig.connect("boss:U").unwrap());
    assert_eq!(console.plain::<1>(&[header(0x0E, 0, 0)], 1), [UNKNOWN]);
    assert_eq!((console.initialize(0), console.tasks().len()), (0, 0));
    let sessions = |console: &mut Console| console.rig.m.with::<Boss, _>(|boss, _| boss.sessions.len()).unwrap();
    assert_eq!(sessions(&mut console), 2);
    drop(first);
    console.rig.m.collect();
    assert_eq!(sessions(&mut console), 1);
}

/// Taking away a task that is not there is an error, as in the C++. The engine of native play answers with success, for New
/// Super Mario Bros. 2, which takes its task away when it starts with a save.
#[test]
fn registered_tasks_are_listed() {
    let mut console = Console::started("tasks");
    assert_eq!(console.tasks(), [[0; 8]; 0]);
    for id in [&b"TASK02\0\0"[..], b"TASK01\0\0", b"TASK01\0\0", b"\xFFabc"] {
        assert_eq!(console.register(id), 0);
    }
    assert_eq!(console.tasks(), [*b"TASK01\0\0", *b"TASK02\0\0", *b"\xFFabc\0\0\0\0"]);
    // Too long for the list, but counted.
    assert_eq!(console.register(b"AAAAAAAAA"), 0);
    assert_eq!(console.tasks(), [*b"TASK01\0\0", *b"TASK02\0\0", *b"\xFFabc\0\0\0\0", [0; 8]]);
    assert_eq!(console.unregister(b"AAAAAAAAA"), UNKNOWN);

    assert_eq!(console.unregister(b"TASK01\0\0"), 0);
    assert_eq!(console.unregister(b"TASK01\0\0"), TASK_NOT_FOUND.0);
    // Another number of NULs is another task.
    assert_eq!(console.unregister(b"TASK02"), TASK_NOT_FOUND.0);

    for id in 0..200u32 {
        assert_eq!(console.register(&id.to_be_bytes()), 0);
    }
    assert_eq!(console.receive(0x35, 2), [0, 0], "a registered task takes the list with it");
    let tasks = console.tasks();
    assert_eq!((tasks.len(), tasks[127]), (128, [0, 0, 0, 127, 0, 0, 0, 0]));
    assert_eq!(console.receive(0x35, 2), 203u16.to_le_bytes());
}

#[test]
fn properties_have_the_sizes_of_the_cpp() {
    let mut console = Console::started("properties");
    let sized = NUMBERS.iter().map(|p| (p, true)).chain(BLOCKS.iter().map(|p| (p, false)));
    let mut known = Vec::new();
    for (&(property, size), is_number) in sized {
        known.push(property);
        assert_eq!(console.receive(property, size as u32), vec![0; size], "{property:#x}");
        let value: Vec<u8> = (0..size + 8).map(|at| (at as u8).wrapping_add(1)).collect();
        assert_eq!(console.send(property, &value[..size]), 0);
        assert_eq!(console.receive(property, size as u32), value[..size], "{property:#x}");
        // A number is cut off, a block grows.
        assert_eq!(console.send(property, &value), 0);
        let mut expected = value.clone();
        if is_number {
            expected[size..].fill(0);
        }
        assert_eq!(console.receive(property, size as u32 + 8), expected, "{property:#x}");
        // Too few bytes: the rest is 0.
        assert_eq!(console.send(property, &[]), 0);
        assert_eq!(console.receive(property, size as u32), vec![0; size], "{property:#x}");
    }
    for property in (0..0x200).chain([0xFFFF]).filter(|property| !known.contains(property)) {
        assert_eq!(console.send(property, &[1]), UNKNOWN_PROPERTY.0, "{property:#x}");
        assert_eq!(console.call(0x16, &[property.into(), 1], 2), [UNKNOWN_PROPERTY.0, 1], "{property:#x}");
    }
    // Both a new task and a new start of the session begin with none.
    for next in [|console: &mut Console| console.register(b"1"), |console: &mut Console| console.initialize(0)] {
        assert_eq!((console.send(3, &[1, 2, 3, 4]), next(&mut console)), (0, 0));
        assert_eq!(console.receive(3, 4), [0; 4]);
    }
    // A list of another size is left alone.
    assert_eq!((console.send(0x36, &[9; 16]), console.plain::<1>(&[header(0x0E, 0, 0)], 1)), (0, [0]));
    assert_eq!((console.receive(0x35, 2), console.receive(0x36, 16)), (vec![1, 0], vec![9; 16]));
}

#[test]
fn sizes_that_a_program_lies_about() {
    let mut console = Console::started("sizes");
    assert_eq!(console.call(0x0B, &[u32::MAX, 0, 0], 1), [BAD_BUFFER]);
    for size in [0x1001, u32::MAX] {
        assert_eq!(console.call(0x14, &[7, size], 1), [BAD_BUFFER]);
        assert_eq!(console.call(0x16, &[7, size], 2), [BAD_BUFFER, size]);
    }
    assert!(console.tasks().is_empty());
}

#[test]
fn flags_and_the_event() {
    let mut console = Console::new("flags");
    // One byte each. The two of NsData are not the same.
    assert_eq!(console.plain::<1>(&[header(9, 1, 0), 0xFFFF_FF05], 1), [0]);
    assert_eq!(console.plain::<2>(&[header(0x0A, 0, 0)], 2), [0, 5]);
    assert_eq!(console.plain::<1>(&[header(0x2B, 2, 0), 77, 0x102], 1), [0]);
    assert_eq!(console.plain::<2>(&[header(0x2C, 1, 0), 78], 2), [0, 2]);
    console.session = console.rig.connect("boss:P").unwrap();
    assert_eq!(console.plain::<2>(&[header(0x41B, 3, 0), 0, 0, 0], 2), [0, 0]);
    assert_eq!(console.plain::<1>(&[header(0x41A, 4, 0), 1, 2, 3, 4], 1), [0]);
    assert_eq!(console.plain::<2>(&[header(0x41B, 3, 0), 0, 0, 0], 2), [0, 4]);
    assert_eq!(console.plain::<2>(&[header(0x2C, 1, 0), 78], 2), [0, 2]);

    // A program that closes its handle does not take the event away.
    for _ in 0..2 {
        let session = console.session.clone();
        let reply = console.rig.call(&session, &[header(0x1F, 0, 0)]);
        assert_eq!(reply[..3], [header(0x1F, 1, 2), 0, copy_handles(1)]);
        let (process, handle) = (console.rig.process, reply[3]);
        console.rig.m.kernel.close_handle(process, handle).unwrap();
        console.rig.m.collect();
    }
}

/// Databases with tasks of two programs: a header, then entries of 0xC00 bytes.
fn databases(tasks: &[(u64, &[u8; 8])]) -> [Vec<u8>; 2] {
    let mut files = [vec![0, 0x80, 0x34, 0x12], vec![0, 0x80, 0x34, 0x12]];
    for (at, (program, id)) in tasks.iter().enumerate() {
        let mut values = [0xEE; 0xC00];
        values[0x10..0x18].copy_from_slice(&program.to_le_bytes());
        values[0x18..0x20].copy_from_slice(*id);
        let mut strings = [0xEE; 0xC00];
        strings[0x21C..0x41C].fill(at as u8 + 1);
        files[0].extend(values);
        files[1].extend(strings);
    }
    files
}

#[test]
fn tasks_of_the_console_are_there() {
    let mut console = Console::new("databases");
    let other = TITLE + 1;
    let [values, strings] = databases(&[(TITLE, b"ONE\0junk"), (other, b"OTHER\0\0\0"), (TITLE, b"12345678")]);
    console.write_databases(&values, &strings);
    assert_eq!(console.initialize(0), 0);
    assert_eq!(console.tasks(), [*b"12345678", *b"ONE\0\0\0\0\0"]);
    let urls = |console: &mut Console| {
        let service = |boss: &mut Boss, _: &mut Machine| {
            boss.sessions.values().next().unwrap().tasks().map(|(id, task)| (id.to_vec(), task.get(7, 0x200))).collect()
        };
        console.rig.m.with::<Boss, Vec<_>>(service).unwrap()
    };
    let with = |id: &[u8], fill: u8| (id.to_vec(), vec![fill; 0x200]);
    assert_eq!(urls(&mut console), [with(b"12345678", 3), with(b"ONE", 1)]);
    // Another program's, by its id. Those that are there stay.
    assert_eq!(console.initialize(other), 0);
    assert_eq!(urls(&mut console), [with(b"12345678", 3), with(b"ONE", 1), with(b"OTHER", 2)]);
}

#[test]
fn databases_that_do_not_fit_are_left_out() {
    let [values, strings] = databases(&[(TITLE, b"ONE\0\0\0\0\0"), (TITLE, b"TWO\0\0\0\0\0")]);
    let mut console = Console::new("bad-databases");
    let short = values.len() - 1;
    let one = values.len() - 0xC00;
    for (values, strings) in [
        (&values[..short], &strings[..short]),
        (&values[..], &strings[..one]),
        (&values[..4], &strings[..4]),
        (&values[..0], &strings[..0]),
    ] {
        console.write_databases(values, strings);
        assert_eq!((console.initialize(0), console.tasks().len()), (0, 0));
    }
    console.write_databases(&values, &strings);
    std::fs::remove_file(console.save_data().join("BOSS_SS.db")).unwrap();
    assert_eq!((console.initialize(0), console.tasks().len()), (0, 0));
    console.write_databases(&values[..one], &strings[..one]);
    assert_eq!((console.initialize(0), console.tasks().len()), (0, 1));
}

#[test]
fn the_folder_of_the_save_data_is_made() {
    let mut console = Console::new("folder");
    speculation::set_active(true);
    assert_eq!(console.initialize(0), 0);
    speculation::set_active(false);
    assert!(speculation::take_abort() && !console.save_data().exists());
    assert_eq!(console.initialize(0), 0);
    assert!(console.save_data().is_dir());

    // It cannot be made where a file is. The session is there all the same.
    let mut console = Console::new("no-folder");
    let nand = console.folder.join("nand");
    let _ = std::fs::remove_dir_all(&nand);
    std::fs::write(nand, []).unwrap();
    assert_eq!(console.initialize(0), UNKNOWN);
    assert_eq!(console.register(b"1"), 0);
}

#[test]
fn files_of_spotpass() {
    let mut console = Console::started("spotpass");
    // No folder, then an empty one.
    assert_eq!(console.ns_data_ids(u32::MAX, 0x400), [0; 0]);
    let folder = console.spotpass_folder();
    assert_eq!(console.ns_data_ids(u32::MAX, 0x400), [0; 0]);

    let payload: Vec<u8> = (0..100).collect();
    let good = spotpass_file(TITLE, 0x0001_0006, 0x1122_3344, &payload);
    std::fs::write(folder.join("good"), &good).unwrap();
    std::fs::write(folder.join("empty"), spotpass_file(TITLE, 0x0002_0001, 2, &[])).unwrap();
    // What is not taken: another title, another header, another size, too short, a folder.
    std::fs::write(folder.join("other"), spotpass_file(TITLE + 1, 1, 3, &payload)).unwrap();
    std::fs::write(folder.join("header"), [&[0x19], &good[1..]].concat()).unwrap();
    std::fs::write(folder.join("size"), &good[..good.len() - 1]).unwrap();
    std::fs::write(folder.join("short"), &good[..0x33]).unwrap();
    std::fs::create_dir(folder.join("folder")).unwrap();

    assert_eq!(console.ns_data_ids(u32::MAX, 0x400), [2, 0x1122_3344]);
    assert_eq!(console.ns_data_ids(u32::MAX, 1).len(), 1);
    assert_eq!(console.ns_data_ids(u32::MAX, 0), [0; 0]);
    for (filter, ids) in [
        (0x0001_0002, &[0x1122_3344][..]),
        (0x0001_FFFF, &[0x1122_3344]),
        (0x0001_0009, &[]),
        (0x0002_0001, &[2]),
        (0x0003_FFFF, &[]),
        (0x0001_0000, &[]),
    ] {
        assert_eq!(console.ns_data_ids(filter, 0x400), ids, "{filter:#x}");
    }

    let id = 0x1122_3344u32;
    let everything = [
        &TITLE.to_le_bytes()[..],
        &[0; 4],
        &0x0001_0006u32.to_le_bytes(),
        &100u32.to_le_bytes(),
        &id.to_le_bytes(),
        &3u32.to_le_bytes(),
        &[0; 4],
    ]
    .concat();
    let infos = [&everything[..8], &[0; 4], &everything[12..16], &everything[16..20], &everything[20..24]];
    let infos = infos.into_iter().chain([&everything[24..28], &everything[..]]);
    for (kind, info) in infos.enumerate() {
        let (kind, size) = (kind as u32, info.len() as u32);
        console.put(&[0xAA; 0x40]);
        assert_eq!(console.call(0x27, &[id, kind, size], 1), [0]);
        assert_eq!(console.get(0x40), [info, &vec![0xAA; 0x40 - info.len()]].concat(), "type {kind}");
        assert_eq!(console.call(0x27, &[id, kind, size + 1], 1), [UNKNOWN]);
    }
    assert_eq!(console.call(0x27, &[id, 7, 4], 1), [UNKNOWN]);
    // The file counts before the size.
    assert_eq!(console.call(0x27, &[9, 0, 1], 1), [NS_DATA_NOT_FOUND.0]);

    console.put(&[0; 0x40]);
    assert_eq!(console.call(0x28, &[id, 10, 0, 20], 3), [0, 20, 0]);
    assert_eq!(console.get(21), [&payload[10..30], &[0]].concat());
    assert_eq!(console.call(0x28, &[id, 0, 0, 100], 3), [0, 100, 0]);
    assert_eq!(console.get(100), payload);
    assert_eq!(console.call(0x28, &[id, 100, 0, 0], 3), [0, 0, 0]);
    // Errors come without the buffer.
    let buffer = [mapped_buffer(0x1000, 3), console.rig.memory().0];
    let mut fails = |words: [u32; 4]| console.plain::<1>(&[&[header(0x28, 4, 2)], &words[..], &buffer].concat(), 1)[0];
    assert_eq!(fails([9, 0, 0, 4]), NS_DATA_NOT_FOUND.0);
    assert_eq!(fails([id, 1, 0, 100]), UNKNOWN);
    assert_eq!(fails([id, 0, 1, 1]), UNKNOWN);
    // An end that wraps round to 0.
    assert_eq!(fails([id, u32::MAX, u32::MAX, 1]), UNKNOWN);

    assert_eq!(console.plain::<3>(&[header(0x2D, 1, 0), id], 3), [0, 0, 0x5566_7788]);
    assert_eq!(console.plain::<1>(&[header(0x2D, 1, 0), 9], 1), [UNKNOWN]);
}

/// The C++ stops after the first 32 files.
#[test]
fn more_than_32_files() {
    let mut console = Console::started("many");
    let folder = console.spotpass_folder();
    for id in 0..70u32 {
        std::fs::write(folder.join(format!("{id:03}")), spotpass_file(TITLE, 1, id, &id.to_le_bytes())).unwrap();
        if [32, 33, 64, 70].contains(&(id + 1)) {
            assert_eq!(console.ns_data_ids(u32::MAX, 0x400), (0..=id).collect::<Vec<_>>());
        }
    }
    assert_eq!(console.call(0x28, &[69, 0, 0, 4], 3), [0, 4, 0]);
    assert_eq!(console.get(4), [69, 0, 0, 0]);
    assert_eq!(console.ns_data_ids(u32::MAX, 40).len(), 40);
}

#[test]
fn ids_of_the_title() {
    let mut console = Console::new("ids");
    let mut ids = |path: &str| {
        let info = ProgramInfo { program_id: TITLE, media: MediaType::Sdmc, path: path.into() };
        console.rig.m.with::<Fs, _>(|fs, _| fs.register_program(99, info));
        ids_of_title(&mut console.rig.m, 99)
    };
    assert_eq!((ids("title.cxi"), ids("other.3dsx")), ((TITLE, EXT_DATA), (TITLE, 0)));
    assert_eq!(ids_of_title(&mut console.rig.m, 98), (0, 0));
    console.rig.m.ext.insert(Loaders { open: |_, _| panic!("a loader was asked") });
    let info = ProgramInfo { program_id: TITLE, media: MediaType::Sdmc, path: "articbase://".into() };
    console.rig.m.with::<Fs, _>(|fs, _| fs.register_program(99, info));
    assert_eq!(ids_of_title(&mut console.rig.m, 99), (TITLE, 0));
}

#[test]
fn a_state_brings_everything_back() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let mut console = Console::started("state");
        assert_eq!(console.send(7, b"http://"), 0);
        assert_eq!(console.register(b"TASK01\0\0"), 0);
        assert_eq!(console.send(3, &[1, 2, 3, 4]), 0);
        assert_eq!(console.plain::<1>(&[header(9, 1, 0), 5], 1), [0]);
        assert_eq!(console.plain::<1>(&[header(0x2B, 2, 0), 0, 6], 1), [0]);
        let state = console.state(mode);

        assert_eq!((console.register(b"TASK02\0\0"), console.unregister(b"TASK01\0\0")), (0, 0));
        console.session = console.rig.connect("boss:U").unwrap();
        assert_eq!(console.initialize(0), 0);
        assert_eq!(console.plain::<1>(&[header(9, 1, 0), 0], 1), [0]);
        assert_ne!(console.state(mode), state);
        console.load(&state, mode).unwrap();
        assert_eq!(console.state(mode), state);
        assert_eq!(console.plain::<2>(&[header(0x0A, 0, 0)], 2), [0, 5]);

        for end in 0..state.len() {
            assert!(console.load(&state[..end], mode).is_err(), "{end}");
        }
        assert_eq!(console.state(mode), state, "a state that does not load changes nothing");
        // Property 7 becomes one that does not exist, then a number with seven bytes.
        let at = state.windows(10).position(|w| w == [7, 0, 7, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        for property in [0x17, 3] {
            let mut bad = state.clone();
            bad[at] = property;
            assert!(matches!(console.load(&bad, mode), Err(StateError::Invalid(_))));
        }
    }
}
