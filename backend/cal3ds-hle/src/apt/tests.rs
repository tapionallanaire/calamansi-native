// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-apt-ipc`: the commands as a program sends them.

use super::*;
use crate::loader_api::{AppLoader, Chainload, FileType};
use crate::ns::Ns;
use crate::pm::Pm;
use crate::services::testing::Rig;
use cal3ds_api::host::{Host, HostEvent, InputState, button};
use cal3ds_api::{Settings, StateMode};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::title::TitleMetadata;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{
    CALLING_PID, COMMAND_WORDS, copy_handles, header, mapped_buffer, move_handles, static_buffer,
};
use cal3ds_kernel::objects::{Event, LimitCategory, LimitType, Mutex, ResourceLimit};
use std::path::PathBuf;
use std::sync::Arc;

const APPLICATION: u32 = 0x300;
const REQUEST: u32 = SignalType::Request as u32;

#[test]
fn an_application_registers_is_woken_and_gets_its_parameters_once() {
    let mut rig = Rig::new();
    install::<Apt>(&mut rig.m);
    let apt = rig.connect("APT:U").unwrap();
    let at = rig.memory();
    let registered = |rig: &mut Rig| rig.call(&apt, &[header(9, 1, 0), APPLICATION])[1..3].to_vec();
    assert_eq!(registered(&mut rig), [0, 0]);

    let reply = rig.call(&apt, &[header(2, 2, 0), APPLICATION, 0]);
    assert_eq!((reply[1], reply[2]), (0, copy_handles(2)), "{reply:08X?}");
    assert!(reply[3] != 0 && reply[4] != 0 && reply[3] != reply[4]);
    assert_eq!(registered(&mut rig), [0, 1]);
    assert_ne!(rig.call(&apt, &[header(2, 2, 0), APPLICATION, 0])[1], 0, "the slot is taken");

    // The first one to register is woken by the module itself. A glance leaves the parameter there.
    let out = VAddr(at.0 + 0x800);
    rig.receive_static(0, 0x20, out);
    for command in [0xE, 0xE, 0xD] {
        let reply = rig.call(&apt, &[header(command, 2, 0), APPLICATION, 0x20]);
        assert_eq!(reply[1..5], [0, 0, SignalType::Wakeup as u32, 0], "{command:X}");
    }
    assert_ne!(rig.call(&apt, &[header(0xD, 2, 0), APPLICATION, 0x20])[1], 0, "it was received");

    // The reply has the size asked for, and says how much of it was sent.
    rig.space().write_block(at, &[0xAB; 16]);
    rig.space().write_block(out, &[0xFF; 0x20]);
    let message = [header(0xC, 4, 4), APPLICATION, APPLICATION, REQUEST, 16, copy_handles(1), 0];
    let send = [&message[..], &[static_buffer(16, 0), at.0]].concat();
    assert_eq!(rig.call(&apt, &send)[1], 0);
    assert_ne!(rig.call(&apt, &send)[1], 0, "one waits already");
    let reply = rig.call(&apt, &[header(0xD, 2, 0), APPLICATION, 0x20]);
    assert_eq!(reply[1..5], [0, APPLICATION, REQUEST, 16]);
    let mut data = [0; 0x20];
    rig.space().read_block(out, &mut data);
    assert_eq!((data[..16].to_vec(), data[16..].to_vec()), (vec![0xAB; 16], vec![0; 16]));
    let unknown = [&[message[0], APPLICATION, APPLICATION, 0x99], &send[4..]].concat();
    assert_eq!(rig.call(&apt, &unknown)[1], INVALID_ARGUMENT.0);
}

const HOME: u32 = 0x101;
const AS_HOME: u32 = 2 | 1 << 29;
const GAME: u64 = 0x0004_0000_0F70_0000;

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-apt-ipc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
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

/// A program with a session to `APT:A`. The first page of its memory is for what it sends, the second one for replies.
struct Program {
    rig: Rig,
    apt: KRef,
}
impl Program {
    fn new() -> Self {
        let mut rig = Rig::new();
        rig.m.settings = Settings { region_value: 1, is_new_3ds: false, ..Settings::default() }.into();
        install::<Apt>(&mut rig.m);
        let apt = rig.connect("APT:A").unwrap();
        Self { rig, apt }
    }
    fn sent(&self) -> VAddr {
        self.rig.memory()
    }
    fn received(&self) -> VAddr {
        self.rig.memory().offset(0x1000)
    }
    fn send(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> [u32; COMMAND_WORDS] {
        let head = [header(id, normal.len() as u32, translate.len() as u32)];
        self.rig.call(&self.apt, &[&head, normal, translate].concat())
    }
    #[track_caller]
    fn ok(&mut self, id: u16, normal: &[u32], translate: &[u32]) -> [u32; COMMAND_WORDS] {
        let reply = self.send(id, normal, translate);
        assert_eq!((reply[0] >> 16, reply[1]), (id.into(), 0), "{id:#06X}");
        reply
    }
    /// The words of a buffer that the program sends, with this in it.
    fn buffer(&self, id: u8, data: &[u8]) -> [u32; 2] {
        let at = self.sent().offset(0x200 * u32::from(id));
        self.rig.space().write_block(at, data);
        [static_buffer(data.len() as u32, id), at.0]
    }
    /// Room for the buffer `id` of the replies, with something in it.
    fn expect(&self, id: u8, size: u32) -> VAddr {
        let at = self.received().offset(0x200 * u32::from(id));
        self.rig.space().write_block(at, &[0xEE; 0x200]);
        self.rig.receive_static(id, size, at);
        at
    }
    fn read(&self, at: VAddr, size: usize) -> Vec<u8> {
        let mut data = vec![0; size];
        self.rig.space().read_block(at, &mut data);
        data
    }
    fn with<R>(&mut self, f: impl FnOnce(&mut Apt, &mut Machine) -> R) -> R {
        self.rig.m.with(f).unwrap()
    }
    fn chainload(&mut self) -> Option<(PathBuf, Option<MemoryMode>)> {
        self.rig.m.ext.take::<Chainload>().map(|chainload| (chainload.path, chainload.memory_mode))
    }
}

/// A buffer with `data`, and `size - data.len()` zeroes behind it.
fn padded(data: &[u8], size: usize) -> Vec<u8> {
    resized(data.to_vec(), size as u32)
}

/// A reply that does not have the words of its header panics in here.
#[test]
fn every_command_of_every_port_replies() {
    for port in Apt::PORTS {
        assert_eq!(port.commands.len(), 93);
        assert!(port.commands.is_sorted_by(|a, b| a.id < b.id));
        for command in port.commands {
            for word in [0, 1, 0x300] {
                let folder = Folder::new("every");
                let mut program = Program::new();
                program.rig.m.dirs = folder.dirs();
                program.apt = program.rig.connect(port.name).unwrap();
                program.ok(2, &[APPLICATION, 0], &[]);
                (0..2).for_each(|id| program.rig.receive_static(id, 0x1000, program.received()));
                let reply = program.send(command.id, &[word; 8], &[]);
                assert_eq!(reply[0] >> 16, u32::from(command.id), "{}", command.name);
                assert!(reply[0] >> 6 & 0x3F != 0, "{}", command.name);
                // What the C++ does not have is no error.
                assert!(command.run.is_some() || reply[..2] == [header(command.id, 1, 0), 0], "{}", command.name);
            }
        }
    }
}

/// Titles answer queries that nobody sent.
#[test]
fn replies_to_sleep_are_acknowledged() {
    let mut program = Program::new();
    for (id, words) in [(0x3E, &[APPLICATION, 0][..]), (0x3F, &[APPLICATION]), (0x43, &[APPLICATION])] {
        assert_eq!(program.send(id, words, &[])[..2], [header(id, 1, 0), 0]);
    }
}

#[test]
fn what_apt_says_of_a_program() {
    let mut program = Program::new();
    assert_eq!(program.send(6, &[APPLICATION], &[])[..2], [header(6, 1, 0), 0xC880_CFFA]);
    program.ok(2, &[APPLICATION, 0x1000_0000], &[]);
    assert_eq!(program.ok(8, &[], &[])[..3], [header(8, 2, 0), 0, 1]);
    assert_eq!(program.ok(0xA, &[APPLICATION], &[])[..3], [header(0xA, 2, 0), 0, 0x1000_0000]);
    assert_eq!(program.ok(5, &[0], &[])[..6], [header(5, 5, 0), 0, 0, APPLICATION, HOME, APPLICATION]);
    assert_eq!(program.ok(5, &[2], &[])[..6], [header(5, 5, 0), 0, 0, 0, HOME, APPLICATION]);
    // The medium is the highest byte. One that does not exist is no error.
    program.ok(0x11, &[APPLICATION, GAME as u32, (GAME >> 32) as u32 | 1 << 24], &[]);
    program.ok(0x11, &[APPLICATION, 5, 3 << 24], &[]);
    let [low, high] = [GAME as u32, (GAME >> 32) as u32];
    assert_eq!(program.ok(6, &[APPLICATION], &[])[..8], [header(6, 7, 0), 0, low, high, 1, 1, 0, 0x1000_0000]);

    assert_eq!(program.ok(0x101, &[], &[])[2], 0);
    assert_eq!(program.ok(0x102, &[], &[])[2], 0);
    assert_eq!(program.ok(0x103, &[], &[])[2], 1);
    assert_eq!(program.ok(0x104, &[], &[])[2], 1);
    assert_eq!(program.ok(0x105, &[0, 0, 0], &[])[2], 1);
    program.rig.m.settings = Settings { is_new_3ds: true, ..Settings::default() }.into();
    assert_eq!(program.ok(0x101, &[], &[])[2], 1);
    assert_eq!(program.ok(0x102, &[], &[])[2], 1);
    program.rig.m.kernel.memory.mode = MemoryMode::NewDev1;
    assert_eq!(program.ok(0x104, &[], &[])[2], 0);

    program.ok(0x55, &[0xF2], &[]);
    assert_eq!(program.ok(0x56, &[], &[])[..3], [header(0x56, 2, 0), 0, 2]);
}

#[test]
fn a_library_applet_belongs_to_who_started_it() {
    let mut program = Program::new();
    program.ok(2, &[APPLICATION, 0], &[]);
    let reply = program.ok(1, &[0x2000_0000], &[]);
    assert_eq!((reply[0], reply[2], reply[3], reply[4]), (header(1, 3, 2), 0x2000_0000, 0, copy_handles(1)));
    assert!(program.rig.m.kernel.get::<Mutex>(program.object(reply[5])).is_some());
    // Nobody has: then it is not the application either.
    assert_eq!(program.ok(1, &[5], &[])[2], 3);
}
impl Program {
    fn object(&self, handle: u32) -> cal3ds_api::ObjId {
        self.rig.m.kernel.resolve(self.rig.process, handle).unwrap().id()
    }
}

#[test]
fn a_message_brings_an_object_and_can_be_cancelled() {
    let mut program = Program::new();
    program.ok(2, &[APPLICATION, 0], &[]);
    program.expect(0, 0x20);
    program.ok(0xD, &[APPLICATION, 0x20], &[]);

    let event = program.rig.m.kernel.create_event(cal3ds_kernel::Reset::OneShot, "test");
    let handle = program.rig.give(&event);
    let [descriptor, address] = program.buffer(0, b"text");
    let message = [copy_handles(1), handle, descriptor, address];
    program.ok(0xC, &[APPLICATION, APPLICATION, REQUEST, 4], &message);
    // Of another sender, to another receiver, and the one that is there.
    assert_eq!(program.ok(0xF, &[1, HOME, 0, 0], &[])[..3], [header(0xF, 2, 0), 0, 0]);
    assert_eq!(program.ok(0xF, &[0, 0, 1, HOME], &[])[2], 0);
    let out = program.expect(0, 2);
    // A smaller buffer gets the beginning.
    let reply = program.ok(0xE, &[APPLICATION, 2], &[]);
    assert_eq!((reply[0], reply[4], reply[5]), (header(0xE, 4, 4), 2, move_handles(1)));
    assert_eq!(program.object(reply[6]), event.id());
    assert_eq!(reply[7..9], [static_buffer(2, 0), out.0]);
    assert_eq!(program.read(out, 4), b"te\xEE\xEE");
    assert_eq!(program.ok(0xF, &[1, APPLICATION, 1, APPLICATION], &[])[2], 1);
    assert_eq!(program.send(0xE, &[APPLICATION, 2], &[])[1], 0xC8A0_CFEF);
}

#[test]
fn a_deliver_argument_is_there_once() {
    let mut program = Program::new();
    let buffers = [program.buffer(0, b"parameter"), program.buffer(1, &[7; 0x20])].concat();
    program.ok(0x34, &[9, 0x20], &buffers);
    for (param, hmac) in [(&b"parameter"[..], &[7; 0x20][..]), (&[], &[])] {
        let (at, hmac_at) = (program.expect(0, 0x100), program.expect(1, 0x20));
        // No more than 0x20 bytes of the hash.
        let reply = program.ok(0x35, &[0x100, 0x100], &[]);
        assert_eq!((reply[0], &reply[2..5]), (header(0x35, 4, 4), &[u32::MAX, u32::MAX, 1][..]));
        assert_eq!(reply[5..9], [static_buffer(0x100, 0), at.0, static_buffer(0x20, 1), hmac_at.0]);
        assert_eq!(program.read(at, 0x100), padded(param, 0x100));
        assert_eq!(program.read(hmac_at, 0x20), padded(hmac, 0x20));
    }
    // A size that no buffer can have does not take the memory of the host.
    assert_eq!(resized(Vec::new(), u32::MAX).len(), 0x3_FFFF);
}

#[test]
fn a_startup_argument_depends_on_the_jump() {
    let game = [GAME as u32, (GAME >> 32) as u32];
    let other = [GAME as u32 + 0x100, (GAME >> 32) as u32];
    // The title runs from the NAND. Its flags are not looked at but for 1 and 2.
    let jumps = [
        (None, [0, 0, 0]),
        (Some([0, other[0], other[1], 0]), [1, 0, 0]),
        (Some([3, other[0], other[1], 0]), [1, 0, 0]),
        (Some([0, other[0], other[1], 1]), [0, 0, 1]),
        (Some([0, game[0], game[1], 1]), [0, 1, 1]),
        (Some([2, 0, 0, 9]), [0, 1, 0]),
    ];
    for (jump, expected) in jumps {
        for (kind, exists) in expected.into_iter().enumerate().chain([(3, 0)]) {
            let mut program = Program::new();
            program.ok(2, &[APPLICATION, 0], &[]);
            program.ok(0x11, &[APPLICATION, game[0], game[1]], &[]);
            if let Some(jump) = jump {
                program.ok(0x31, &jump, &[]);
            }
            let buffers = [program.buffer(0, b"arg"), program.buffer(1, &[0; 0x20])].concat();
            program.ok(0x34, &[3, 0x20], &buffers);
            let at = program.expect(0, 0x10);
            let reply = program.ok(0x51, &[0x10, kind as u32], &[]);
            assert_eq!((reply[0], reply[2]), (header(0x51, 2, 2), exists), "{jump:X?} {kind}");
            // The argument comes even if it is not of the kind.
            let arg: &[u8] = if jump.is_some() { b"arg" } else { &[] };
            assert_eq!(program.read(at, 0x10), padded(arg, 0x10));
            assert_eq!(program.with(|apt, _| apt.manager.take_deliver_arg().is_some()), jump.is_none());
        }
    }
    let mut program = Program::new();
    assert_eq!(program.ok(0x33, &[], &[])[..8], [header(0x33, 7, 0), 0, u32::MAX, u32::MAX, 0, u32::MAX, u32::MAX, 0]);
    // No more than 0x1000 bytes.
    program.rig.receive_static(0, 0x1000, program.received());
    assert_eq!(program.ok(0x51, &[0x5000, 0], &[])[3], static_buffer(0x1000, 0));
}

#[test]
fn small_data_that_apt_keeps() {
    let mut program = Program::new();
    // The argument of the HOME menu. It stays, and is no error if there is none.
    for expected in [&[][..], &[5; 0x30][..]] {
        for _ in 0..2 {
            let at = program.expect(0, 0x40);
            assert_eq!(program.ok(0x36, &[0x100], &[])[..3], [header(0x36, 1, 2), 0, static_buffer(0x40, 0)]);
            assert_eq!(program.read(at, 0x40), padded(expected, 0x40));
        }
        let buffer = program.buffer(0, &[5; 0x30]);
        program.ok(0x37, &[0x30], &buffer);
    }

    // The layout of the screens. `ReceiveCaptureBufferInfo` takes it.
    let info: Vec<u8> = (0..0x20).collect();
    let buffer = program.buffer(0, &info);
    program.ok(0x40, &[0x20], &buffer);
    for expected in [&info[..], &[]] {
        let at = program.expect(0, 0x30);
        let reply = program.ok(0x41, &[0x30], &[]);
        assert_eq!(reply[2..4], [expected.len() as u32, static_buffer(0x30, 0)]);
        assert_eq!(program.read(at, 0x30), padded(expected, 0x30));
    }
    let short = program.buffer(0, &info[..0x1F]);
    assert_ne!(program.send(0x40, &[0x1F], &short)[1], 0);
    let suspended = bytemuck::pod_read_unaligned(&info);
    program.with(|apt, _| *apt.manager.suspended_capture_info() = Some(suspended));
    for _ in 0..2 {
        let at = program.expect(0, 8);
        assert_eq!(program.ok(0x4A, &[8], &[])[2], 8);
        assert_eq!(program.read(at, 8), info[..8]);
    }

    let at = program.expect(0, 4);
    assert_eq!(program.ok(0x4B, &[6, 0, 4], &[static_buffer(0, 0), 0])[..3], [header(0x4B, 2, 2), 0, 0]);
    assert_eq!(program.read(at, 4), [1, 0, 0, 0]);
    program.ok(0x4B, &[5, 0, 4], &[static_buffer(0, 0), 0]);
    assert_eq!(program.read(at, 4), [0; 4]);
}

#[test]
fn wrapped_data_comes_back() {
    let text: Vec<u8> = (0..61).collect();
    // Where the nonce is, the size that is asked for, and the one that it has then.
    for (offset, asked, size) in [(0, 12, 12), (7, 12, 12), (49, 12, 12), (20, 7, 4), (5, 3, 0), (3, 0x100, 12)] {
        let mut program = Program::new();
        let (at, wrapped_at) = (program.sent(), program.received());
        let len = text.len() as u32;
        let sealed = len + CCM_MAC_SIZE as u32;
        program.rig.space().write_block(at, &text);
        let wrap = [mapped_buffer(len, 1), at.0, mapped_buffer(sealed, 2), wrapped_at.0];
        let reply = program.ok(0x46, &[sealed, len, offset, asked], &wrap);
        assert_eq!((reply[0], &reply[2..6]), (header(0x46, 1, 4), &wrap[..]));

        let at_nonce = offset as usize..offset as usize + size;
        let mut nonce = [0; 12];
        nonce[..size].copy_from_slice(&text[at_nonce.clone()]);
        let mut rest = text.clone();
        rest.drain(at_nonce);
        let expected = [&nonce[..size], &ccm_encrypt(&wrap_key(), &nonce, &rest)].concat();
        assert_eq!(program.read(wrapped_at, sealed as usize), expected, "{offset} {asked}");

        program.rig.space().write_block(at, &[0; 61]);
        let unwrap = [mapped_buffer(sealed, 1), wrapped_at.0, mapped_buffer(len, 2), at.0];
        program.ok(0x47, &[len, sealed, offset, asked], &unwrap);
        assert_eq!(program.read(at, text.len()), text, "{offset} {asked}");

        // Damaged: nothing is written.
        program.rig.space().write_block(wrapped_at.offset(sealed - 1), &[!expected[expected.len() - 1]]);
        program.rig.space().write_block(at, &[0; 61]);
        let reply = program.send(0x47, &[len, sealed, offset, asked], &unwrap);
        assert_eq!((reply[0], reply[1]), (header(0x47, 1, 4), 0xC901_0401), "{:08X}", reply[1]);
        assert_eq!(program.read(at, text.len()), [0; 61]);
        // Sizes that do not fit.
        assert_ne!(program.send(0x46, &[sealed, len, len, 12], &wrap)[1], 0);
        assert_ne!(program.send(0x46, &[sealed - 1, len, offset, asked], &wrap)[1], 0);
        assert_ne!(program.send(0x47, &[len, len, offset, asked], &unwrap)[1], 0);
    }
}

/// A RomFS with one file.
fn romfs(name: &str, data: &[u8]) -> Vec<u8> {
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let words = |words: &[u32]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>();
    let files_at = 0x28 + 0x18;
    let data_at = (files_at + 0x20 + name.len()).next_multiple_of(4) as u32;
    let mut out =
        words(&[0x28, u32::MAX, 0, 0x28, 0x18, u32::MAX, 0, files_at as u32, data_at - files_at as u32, data_at]);
    out.extend(words(&[0, u32::MAX, u32::MAX, 0, u32::MAX, 0]));
    out.extend(words(&[0, u32::MAX, 0, 0, data.len() as u32, 0, u32::MAX, name.len() as u32]));
    out.extend(name);
    out.resize(data_at as usize, 0);
    [out, data.to_vec()].concat()
}
/// A title that has only this RomFS, not encrypted.
fn title_with(title_id: u64, romfs: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 0x1200];
    let units = (0x1000 + romfs.len()).div_ceil(0x200) as u32;
    out[0x100..0x104].copy_from_slice(b"NCCH");
    out[0x104..0x108].copy_from_slice(&(units + 1).to_le_bytes());
    out[0x118..0x120].copy_from_slice(&title_id.to_le_bytes());
    // Only data, without encryption.
    (out[0x18D], out[0x18F]) = (1, 4);
    out[0x1B0] = 1;
    out[0x1B4..0x1B8].copy_from_slice(&units.to_le_bytes());
    out.extend(romfs);
    out.resize(0x200 * (units as usize + 1), 0);
    out
}
/// Without any compression.
fn packed(data: &[u8]) -> Vec<u8> {
    let mut out = (0x11 | (data.len() as u32) << 8).to_le_bytes().to_vec();
    data.chunks(8).for_each(|chunk| out.extend([&[0], chunk].concat()));
    out
}

#[test]
fn the_shared_font_is_for_one_address() {
    let word = |font: &[u8], at: usize| u32::from_le_bytes(*font[at..].first_chunk().unwrap());
    let built_in =
        romfs_file::find(SHARED_FONT, &["cbf_std.bcfnt.lz"]).and_then(|font| bcfnt::unpack(font, 1)).unwrap();
    // Marked, to know it again.
    let marked = |mark: u8| {
        let mut font = built_in.clone();
        font[0x100] = mark;
        font
    };
    let folder = Folder::new("font");
    let sysdata = folder.dirs().path(UserPath::SysData);
    std::fs::create_dir_all(&sysdata).unwrap();
    // Where it comes from: nothing, a dump, one that is too big, the title of the region, one with the font of another region,
    // and one without a font.
    let archive = |name: &str, mark: u8| Some(romfs(name, &packed(&marked(mark)[0x80..])));
    let cases = [
        (None, None, 1, (0, 1)),
        (Some(marked(1)), None, 1, (1, 1)),
        (Some(vec![1; FONT_SIZE as usize + 1]), None, 1, (0, 1)),
        (Some(marked(1)), archive("cbf_std.bcfnt.lz", 2), 1, (2, 1)),
        (None, archive("cbf_zh-Hans-CN.bcfnt.lz", 2), 4, (2, 2)),
        (None, archive("cbf_std.bcfnt.lz", 2), 5, (2, 3)),
        (Some(marked(1)), archive("another", 2), 1, (1, 1)),
        (None, archive("another", 2), 6, (0, 4)),
    ];
    for (dump, archive, region, (mark, of)) in cases {
        let _ = std::fs::remove_file(sysdata.join("shared_font.bin"));
        if let Some(dump) = &dump {
            std::fs::write(sysdata.join("shared_font.bin"), dump).unwrap();
        }
        let title_id = 0x0004_009B_0001_4002 | if region < 4 { 0 } else { u64::from(region as u32 - 3) << 8 };
        let installed = title_paths::content_path(&folder.dirs(), MediaType::Nand, title_id, 0, false);
        let _ = std::fs::remove_file(&installed);
        let has_archive = archive.is_some();
        if let Some(archive) = archive {
            std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
            std::fs::write(&installed, title_with(title_id, &archive)).unwrap();
        }
        let mut program = Program::new();
        program.rig.m.dirs = folder.dirs();
        program.rig.m.settings = Settings { region_value: region, ..Settings::default() }.into();
        install::<Fs>(&mut program.rig.m);
        install::<Cfg>(&mut program.rig.m);
        let reply = program.ok(0x44, &[], &[]);
        assert_eq!((reply[0], reply[3]), (header(0x44, 2, 2), copy_handles(1)));
        let address = reply[2];
        assert!((LINEAR_HEAP_VADDR..LINEAR_HEAP_VADDR + 0x0800_0000).contains(&address), "{address:#X}");
        let memory = program.object(reply[4]);
        let read = |program: &Program| {
            let mut font = vec![0; FONT_SIZE as usize];
            program.rig.m.kernel.read_shared(memory, 0, &mut font);
            font
        };
        let font = read(&program);
        assert_eq!((font[0x100], word(&font, 0), word(&font, 4)), (mark, 2, of), "{region} {has_archive}");
        assert_eq!((word(&font, 8) as usize, &font[0x80..0x84]), (built_in.len() - 0x80, &b"CFNU"[..]));
        // The pointer of FINF to TGLP. In the file it counts from behind the header.
        assert_eq!(word(&font, 0x94 + 0x10), word(&built_in, 0x94 + 0x10) + 0x80 + address);
        // Once is enough.
        assert_eq!(program.ok(0x44, &[], &[])[2], address);
        assert!(read(&program) == font);
    }
}

/// Files that are named after a title. The one on the card has another core version, so that they are told apart.
struct Title(bool);
impl Title {
    fn open(path: &Path, _: &UserDirs, _: &Settings) -> LoadResult<Box<dyn AppLoader>> {
        let is_card = path == Path::new("running.3ds");
        if is_card || path.ends_with("0f700000/content/00000000.app") {
            Ok(Box::new(Self(is_card)))
        } else {
            Err(LoadError::Error)
        }
    }
}
impl AppLoader for Title {
    fn file_type(&self) -> FileType {
        FileType::Cxi
    }
    fn path(&self) -> &Path {
        Path::new("")
    }
    fn core_version(&mut self) -> LoadResult<Option<u32>> {
        Ok(Some(if self.0 { 7 } else { 2 }))
    }
    fn memory_mode(&mut self) -> LoadResult<Option<MemoryMode>> {
        Ok(Some(MemoryMode::Dev2))
    }
    fn load(&mut self, _: &mut Machine) -> LoadResult<KRef> {
        Err(LoadError::Error)
    }
}

#[test]
fn what_apt_says_of_a_title() {
    let folder = Folder::new("title");
    let mut program = Program::new();
    program.rig.m.dirs = folder.dirs();
    program.rig.m.ext.insert(Loaders { open: Title::open });
    install::<Fs>(&mut program.rig.m);
    install::<Cfg>(&mut program.rig.m);
    let [low, high] = [GAME as u32, (GAME >> 32) as u32];
    assert_eq!(program.ok(0x48, &[low, high, 1, 0], &[])[..4], [header(0x48, 3, 0), 0, MemoryMode::Dev2 as u32, 2]);
    // Another title, no card, no such medium.
    for (low, medium) in [(low + 1, 1), (low, 2), (low, 3)] {
        assert_eq!(program.send(0x48, &[low, high, medium, 0], &[])[..2], [header(0x48, 1, 0), ResultCode::UNKNOWN.0]);
    }
    // The card is the title that runs, not what is in the slot.
    let process = program.rig.m.kernel.get::<cal3ds_kernel::process::Process>(program.rig.process).unwrap().id;
    let path = PathBuf::from("running.3ds");
    let info = crate::fs::ProgramInfo { program_id: GAME, ext_data_id: 0, media: MediaType::GameCard, path };
    assert_eq!(program.ok(0x58, &[], &[CALLING_PID, 0])[..4], [header(0x58, 3, 0), 0, 0, 0]);
    program.rig.m.with::<Fs, _>(|fs, _| {
        fs.register_program(process, info);
        fs.set_gamecard(Some("slot.3ds".into()));
    });
    assert_eq!(program.ok(0x48, &[low, high, 2, 0], &[])[3], 7);
    assert_eq!(program.ok(0x58, &[], &[CALLING_PID, 0])[2..4], [low, high]);

    // Neither kind of number, no medium, and what is not installed. An applet that the region does not have is not either.
    let not_installed = 0xD8A0_83FA;
    for (flags, code) in [
        (1, ResultCode::UNKNOWN.0),
        (1 << 5, ResultCode::UNKNOWN.0),
        (1 << 5 | 7, not_installed),
        (0x11, not_installed),
    ] {
        let reply = program.send(0x4D, &[low, flags], &[]);
        assert_eq!(reply[..3], [header(0x4D, 2, 0), code, 0], "{flags:#X} {:08X}", reply[1]);
    }
}

#[test]
fn the_version_of_an_installed_title() {
    let folder = Folder::new("version");
    let mut program = Program::new();
    program.rig.m.dirs = folder.dirs();
    install::<Cfg>(&mut program.rig.m);
    let install_title = |medium, title_id: u64, title_version| {
        let path = title_paths::metadata_path(&folder.dirs(), medium, title_id, false);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut tmd = TitleMetadata::default();
        tmd.signature_type = cal3ds_fs::title::signature_type::RSA_2048_SHA256;
        tmd.signature = vec![0; 0x100];
        (tmd.title_id, tmd.title_version) = (title_id, title_version);
        tmd.save(&path).unwrap();
    };
    let low = GAME as u32;
    install_title(MediaType::Nand, GAME, 0x410);
    install_title(MediaType::Sdmc, GAME, 0x820);
    install_title(MediaType::Sdmc, GAME + 0x100, 0xC30);
    // A title of the system with the same lower half, and the HOME menu of America.
    install_title(MediaType::Nand, 0x0004_0010_0000_0000 | u64::from(low), 0x1040);
    install_title(MediaType::Nand, 0x0004_0030_0000_8F02, 0x7000);
    // NAND is 1, SD is 2, card is 4. The NAND comes first, and the next one if it does not have the title.
    for (number, flags, version) in [
        (low, 0x21, 0x410),
        (low, 0x22, 0x820),
        (low, 0x27, 0x410),
        (low + 0x100, 0x27, 0xC30),
        (low, 0x121, 0x1040),
        (HOME, 0x11, 0x7000),
        // Both kinds: it is an applet.
        (HOME, 0x31, 0x7000),
    ] {
        assert_eq!(program.ok(0x4D, &[number, flags], &[])[..3], [header(0x4D, 2, 0), 0, version], "{flags:#X}");
    }
}

#[test]
fn a_reboot_keeps_what_the_next_title_needs() {
    let folder = Folder::new("reboot");
    let mut program = Program::new();
    program.rig.m.dirs = folder.dirs();
    install::<Fs>(&mut program.rig.m);
    install::<Ns>(&mut program.rig.m);
    program.rig.m.with::<Fs, _>(|fs, _| fs.set_gamecard(Some("slot.3ds".into())));
    let installed = title_paths::content_path(&folder.dirs(), MediaType::Sdmc, GAME, 0, false);
    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, []).unwrap();
    let [low, high] = [GAME as u32, (GAME >> 32) as u32];
    let ns = program.rig.connect("ns:s").unwrap();
    // The running title starts again if the other one is not there, or if there is no such medium.
    for (medium, path) in [(1, installed.clone()), (0, PathBuf::new()), (3, PathBuf::new())] {
        let expected = Some((path, Some(MemoryMode::Dev2)));
        program.ok(0x49, &[low, high, medium, 0, MemoryMode::Dev2 as u32, 2], &[]);
        assert_eq!(program.chainload(), expected, "{medium}");
        let command = [header(0x10, 6, 0), 1, low, high, medium, 0, MemoryMode::Dev2 as u32];
        assert_eq!(program.rig.call(&ns, &command)[..2], [header(0x10, 1, 0), 0]);
        assert_eq!(program.chainload(), expected, "{medium}");
    }
    let again = Some((PathBuf::new(), None));
    assert_eq!(program.rig.call(&ns, &[header(0x10, 6, 0), 0, low, high, 1, 0, 3])[1], 0);
    assert_eq!(program.chainload(), again);
    assert_eq!(program.rig.call(&ns, &[header(0x16, 0, 0)])[1], 0);
    assert_eq!(program.chainload(), again);
    program.ok(0x4E, &[], &[]);
    assert_eq!(program.chainload(), again);

    assert_eq!(
        program.rig.call(&ns, &[header(7, 2, 2), 0, 0, copy_handles(1), 0])[..2],
        [header(7, 1, 0), 0xC821_180B]
    );
    assert_eq!(program.rig.call(&ns, &[header(0xE, 0, 0)])[1], 0);
    assert!(program.rig.m.ext.take::<cal3ds_kernel::machine::ShutdownRequest>().is_some());

    // Of Download Play.
    let [descriptor, address] = program.buffer(0, &[3; 0xC]);
    assert_eq!(program.rig.call(&ns, &[header(6, 1, 2), 0xC, descriptor, address])[..2], [header(6, 1, 0), 0]);
    assert_eq!(program.with(|apt, _| apt.wireless_reboot_info().to_vec()), [3; 0xC]);
    let at = program.expect(0, 0x10);
    assert_eq!(program.ok(0x45, &[0x100], &[])[..3], [header(0x45, 1, 2), 0, static_buffer(0x10, 0)]);
    assert_eq!(program.read(at, 0x10), padded(&[3; 0xC], 0x10));
}

#[test]
fn the_share_of_the_second_core() {
    let mut program = Program::new();
    assert_eq!(program.send(0x50, &[1], &[])[..3], [header(0x50, 2, 0), ResultCode::UNKNOWN.0, 0]);
    assert_eq!(program.send(0x4F, &[1, 30], &[])[..2], [header(0x4F, 1, 0), ResultCode::UNKNOWN.0]);
    install::<Pm>(&mut program.rig.m);
    let limit = program.rig.m.kernel.limit(LimitCategory::Application).unwrap();
    program.rig.m.kernel.get_mut::<ResourceLimit>(limit).unwrap().max[LimitType::CpuTime as usize] = 80;
    let before = program.ok(0x50, &[1], &[])[2];
    assert_ne!(before, 25);
    program.ok(0x4F, &[1, 25], &[]);
    assert_eq!(program.ok(0x50, &[1], &[])[2], 25);
    // Above the maximum it stays.
    program.ok(0x4F, &[1, 1000], &[]);
    assert_eq!(program.ok(0x50, &[1], &[])[2], 25);
}

struct Pad;
impl Host for Pad {
    fn input(&self) -> InputState {
        InputState { buttons: button::HOME, ..Default::default() }
    }
    fn event(&self, _: HostEvent) {}
}

/// Events of APT schedule themselves again, so a single one that finds the module busy would be the last. Commands come
/// while they are due, for 0.2 seconds.
#[test]
fn the_events_of_apt_go_on_between_commands() {
    let mut program = Program::new();
    program.ok(2, &[APPLICATION, 0], &[]);
    for _ in 0..5_000 {
        program.ok(9, &[APPLICATION], &[]);
    }
    program.ok(2, &[HOME, AS_HOME], &[]);
    program.ok(3, &[AS_HOME], &[]);
    program.rig.reply_after(20_000_000);
    program.rig.m.host = Arc::new(Pad);
    program.rig.reply_after(20_000_000);
    // To the active program, and once for each press.
    assert_eq!(program.ok(0xB, &[APPLICATION], &[])[..3], [header(0xB, 2, 0), 0, 1]);
    program.rig.reply_after(20_000_000);
    assert_eq!(program.ok(0xB, &[APPLICATION], &[])[2], 0);
}

/// Nothing runs events while a module is out, but for a test. If something ever does, HOME must still work after it.
#[test]
fn an_event_that_finds_apt_taken_out_comes_again() {
    let mut program = Program::new();
    program.ok(2, &[APPLICATION, 0], &[]);
    program.ok(2, &[HOME, AS_HOME], &[]);
    program.ok(3, &[AS_HOME], &[]);
    let Program { rig, .. } = &mut program;
    let apt = rig.m.with::<Apt, _>(|_, m| {
        for _ in 0..1000 {
            m.timing.begin_slice(0, 20_000);
            m.timing.add_instructions(m.timing.downcount() as u64);
            m.run_events(0);
        }
    });
    assert!(apt.is_some());
    rig.m.host = Arc::new(Pad);
    rig.reply_after(20_000_000);
    assert_eq!(program.ok(0xB, &[APPLICATION], &[])[2], 1);
}

#[test]
fn a_state_has_all_that_apt_knows() {
    for mode in [StateMode::SaveState, StateMode::RunAhead] {
        let folder = Folder::new("state");
        let mut program = Program::new();
        program.rig.m.dirs = folder.dirs();
        program.ok(2, &[APPLICATION, 0], &[]);
        let address = program.ok(0x44, &[], &[])[2];
        program.ok(0x55, &[3], &[]);
        program.with(|apt, _| apt.set_wireless_reboot_info(vec![9; 5]));
        let mut state = Vec::new();
        program.with(|apt, _| apt.save(&mut StateWriter::new(&mut state, mode)));

        program.ok(4, &[APPLICATION], &[]);
        program.ok(0x55, &[1], &[]);
        program.with(|apt, _| {
            apt.set_wireless_reboot_info(Vec::new());
            (apt.font_loaded, apt.font_relocated) = (false, false);
        });
        let kernel = &program.rig.m.kernel;
        let mut ids: Vec<_> = kernel.all::<Event>().map(|(id, _)| id).collect();
        ids.extend(kernel.all::<Mutex>().map(|(id, _)| id));
        ids.extend(kernel.all::<SharedMemory>().map(|(id, _)| id));
        let mut objects = vec![None; 1 + ids.iter().map(|id| id.index as usize).max().unwrap()];
        ids.into_iter().for_each(|id| objects[id.index as usize] = kernel.strong(id));
        let mut r = StateReader::new(&state, mode);
        r.set_objects(objects);
        program.with(|apt, _| apt.load(&mut r)).unwrap();
        assert_eq!(r.remaining(), 0);

        assert_eq!(program.ok(9, &[APPLICATION], &[])[2], 1);
        assert_eq!(program.ok(0x56, &[], &[])[2], 3);
        program.with(|apt, _| assert!(apt.font_loaded && apt.font_relocated && apt.wireless_reboot_info() == [9; 5]));
        assert_eq!(program.ok(0x44, &[], &[])[2], address);
    }
}
