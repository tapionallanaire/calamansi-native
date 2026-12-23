// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-cfg`: tests of the configuration and its services.

use super::*;
use crate::services::testing::Rig;
use cal3ds_api::{KRef, Settings, VAddr};
use cal3ds_common::files::UserDirs;
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, header, mapped_buffer};
use cal3ds_net::artic::Callbacks;
use config::NOT_AUTHORIZED;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;

/// The user folder of one test.
struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-cfg-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
    fn dirs(&self) -> UserDirs {
        UserDirs::new(self.0.clone())
    }
    fn open(&self) -> Config {
        Config::open(&self.dirs())
    }
    fn save(&self) -> PathBuf {
        self.0.join("user/nand/system-save/0000000000010017/config")
    }
    fn write(&self, path: &str, data: &[u8]) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }
    /// What a console has in its NAND, without valid signatures. Nothing of it is of a real one.
    fn add_console(&self, region: u8, seed: u64) {
        let mut secure_info = vec![0; 0x111];
        secure_info[0x100] = region;
        secure_info[0x101] = 0x5A;
        secure_info[0x102..].copy_from_slice(b"XYZ000000001\0\0\0");
        self.write("user/nand/rw/sys/SecureInfo_A", &secure_info);
        let mut friend_code_seed = vec![0x77; 0x110];
        friend_code_seed[0x108..].copy_from_slice(&seed.to_le_bytes());
        self.write("user/nand/rw/sys/LocalFriendCodeSeed_B", &friend_code_seed);
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Reads the file without the code under test: id, access and data of each block in order.
fn blocks(file: &[u8]) -> Vec<(u32, u16, Vec<u8>)> {
    let half = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
    let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
    let block = |at: usize| {
        let size = usize::from(half(at + 8));
        let start = if size <= 4 { at + 4 } else { word(at + 4) as usize };
        (word(at), half(at + 10), file[start..start + size].to_vec())
    };
    (0..usize::from(half(0))).map(|index| block(4 + 12 * index)).collect()
}

#[test]
fn a_new_configuration_has_the_default_blocks() {
    let folder = Folder::new("new");
    let config = folder.open();
    let file = std::fs::read(folder.save()).unwrap();
    assert_eq!((file.len(), &file[2..4]), (0x8000, &[0x5C, 0x45][..]));
    let stored = blocks(&file);
    assert_eq!(stored.len(), 28);
    let (random, id) = config.console_id();
    assert_eq!((random, id), (0, DEFAULT_CONSOLE_ID));
    for ((id, access, data), default) in stored.iter().zip(tables::DEFAULT_BLOCKS) {
        assert_eq!((*id, *access), (default.id, default.access));
        match *id {
            block::CONSOLE_ID_1 | block::CONSOLE_ID_2 => assert_eq!(*data, config.console_id().1.to_le_bytes()),
            block::CONSOLE_ID_3 => assert_eq!(*data, random.to_le_bytes()),
            _ => assert_eq!(data, default.data),
        }
    }
    // The first data is behind the header, and no two blocks overlap.
    assert_eq!(&file[0x455C..0x4564], &[0; 8]);
    assert_eq!(&file[0x4564..0x4568], &62f32.to_le_bytes());
    assert_eq!(config.username(), "AZAHAR");
    assert_eq!((config.birthday(), config.language(), config.sound_output()), ((11, 7), 1, 1));
    assert_eq!((config.country(), config.state(), config.setup_needed()), (49, 2, false));
    assert_eq!(config.eula_version(), (0x7F, 0x7F));
}

#[test]
fn settings_come_back() {
    let folder = Folder::new("settings");
    let mut config = folder.open();
    let ids = (0x12, 0x0012_3456_789A_BCDE);
    config.set_console_id(ids.0, ids.1);
    config.set_username("Ten letters and more");
    config.set_birthday(2, 29);
    config.set_language(3);
    config.set_sound_output(2);
    config.set_country(74); // Denmark, with state 18
    config.set_setup_needed(true);
    config.set_eula_version((1, 2));
    config.set_mac([0x40, 0xF4, 0x07, 0xAB, 0xCD, 0x0F]);
    config.set_clock_sequence(0xBEEF);
    assert_eq!(folder.open().username(), "AZAHAR", "nothing is stored before `store`");
    config.store().unwrap();

    let mut config = folder.open();
    assert_eq!(config.username(), "Ten letter");
    assert_eq!((config.birthday(), config.language(), config.sound_output()), ((2, 29), 3, 2));
    assert_eq!((config.country(), config.state(), config.setup_needed()), (74, 18, true));
    assert_eq!(config.console_id(), ids);
    assert_eq!(config.eula_version(), (0x7F, 0x7F), "opening accepts every agreement");
    assert_eq!((config.mac(), config.clock_sequence()), ([0x40, 0xF4, 0x07, 0xAB, 0xCD, 0x0F], 0xBEEF));
    config.set_username("Ana");
    assert_eq!(config.get_block(block::USERNAME, 0x1C, access::USER_READ).unwrap()[..8], *b"A\0n\0a\0\0\0");
    config.set_country(255);
    assert_eq!((config.country(), config.state()), (255, 0));

    config.format().unwrap();
    assert_eq!(config.username(), "AZAHAR");
    assert_eq!(config.console_id(), (0, DEFAULT_CONSOLE_ID));
}

#[test]
fn access_and_size_are_checked() {
    let folder = Folder::new("access");
    let mut config = folder.open();
    assert_eq!([NOT_FOUND.0, NOT_AUTHORIZED.0, INVALID_SIZE.0], [0xD901_03FA, 0xD901_03EA, 0xD901_03EC]);
    assert_eq!(NO_CONSOLE_FILES.0, 0xD8A1_03FA);
    assert_eq!(config.get_block(block::LANGUAGE, 1, access::USER_READ), Ok(vec![1]));
    assert_eq!(config.get_block(block::LANGUAGE, 2, access::USER_READ), Err(INVALID_SIZE));
    assert_eq!(config.get_block(block::CONSOLE_MODEL, 4, access::USER_READ), Err(NOT_AUTHORIZED));
    // The access comes before the size.
    assert_eq!(config.get_block(block::CONSOLE_MODEL, 9, access::USER_READ), Err(NOT_AUTHORIZED));
    assert_eq!(config.get_block(block::CONSOLE_MODEL, 4, access::SYSTEM_READ), Ok(vec![4, 0, 0, 0]));
    assert_eq!(config.get_block(0x0004_0000, 0x10, access::SYSTEM_READ), Err(NOT_FOUND));
    // The id of the entries that are not used.
    assert_eq!(config.get_block(0, 4, access::SYSTEM_READ), Err(NOT_AUTHORIZED));
    assert_eq!(config.set_block(block::USERNAME, access::SYSTEM_WRITE, &[0; 0x1B]), Err(INVALID_SIZE));
    assert_eq!(config.set_block(block::USERNAME, access::SYSTEM_WRITE, &[0; 0x1C]), Ok(()));
    assert_eq!(config.username(), "");
}

/// A file with these blocks, one after the other.
fn file_of(blocks: &[(u32, u16, &[u8])]) -> Vec<u8> {
    let mut file = vec![0; FILE_SIZE];
    file[..2].copy_from_slice(&(blocks.len() as u16).to_le_bytes());
    file[2..4].copy_from_slice(&0x455Cu16.to_le_bytes());
    let mut end = 0x455C;
    for (index, (id, access, data)) in blocks.iter().enumerate() {
        let entry = &mut file[4 + 12 * index..][..12];
        entry[..4].copy_from_slice(&id.to_le_bytes());
        entry[8..10].copy_from_slice(&(data.len() as u16).to_le_bytes());
        entry[10..].copy_from_slice(&access.to_le_bytes());
        if data.len() <= 4 {
            entry[4..4 + data.len()].copy_from_slice(data);
        } else {
            entry[4..8].copy_from_slice(&(end as u32).to_le_bytes());
            file[end..end + data.len()].copy_from_slice(data);
            end += data.len();
        }
    }
    file
}
impl Folder {
    fn with_file(name: &str, file: &[u8]) -> Self {
        let folder = Self::new(name);
        std::fs::create_dir_all(folder.save().parent().unwrap()).unwrap();
        std::fs::write(folder.save(), file).unwrap();
        folder
    }
}

#[test]
fn a_missing_block_is_made_when_a_program_asks() {
    let calibration = [9; 0x10];
    let of_console: [(u32, u16, &[u8]); 2] =
        [(0x0004_0000, access::SYSTEM, &calibration), (block::EULA_VERSION, access::GLOBAL, &[0x7F, 0x7F, 0, 0])];
    let folder = Folder::with_file("missing", &file_of(&of_console));
    let mut config = folder.open();
    // The settings screen gets the default without a change of the file.
    assert_eq!((config.username(), config.country()), ("AZAHAR".into(), 49));
    assert_eq!(blocks(&std::fs::read(folder.save()).unwrap()).len(), 2);

    config.set_username("Ana");
    assert_eq!(config.get_block(block::LANGUAGE, 1, access::USER_READ), Ok(vec![1]));
    let stored = blocks(&std::fs::read(folder.save()).unwrap());
    assert_eq!(stored.iter().map(|block| block.0).collect::<Vec<_>>(), [0x40000, 0xD0000, 0xA0000, 0xA0002]);
    assert_eq!(stored[0].2, calibration);
    assert_eq!(&stored[2].2[..6], b"A\0n\0a\0");
}

#[test]
fn the_emulator_accepts_the_agreement_in_a_file_that_is_read_only() {
    let blocks: [(u32, u16, &[u8]); 3] = [
        (block::EULA_VERSION, access::USER_READ, &[1, 0, 0, 0]),
        (block::SETUP_REQUIRED, access::SYSTEM_READ, &[1, 0, 0, 0]),
        (block::LANGUAGE, access::SYSTEM_READ, &[2]),
    ];
    let folder = Folder::with_file("read-only", &file_of(&blocks));
    let mut config = folder.open();
    assert_eq!(config.eula_version(), (0x7F, 0x7F));
    config.set_setup_needed(true);
    assert!(config.setup_needed());
    config.set_language(3);
    assert_eq!(config.language(), 2);
    assert_eq!(config.set_block(block::EULA_VERSION, access::SYSTEM_WRITE, &[0; 4]), Err(NOT_AUTHORIZED));
}

#[test]
fn a_damaged_file_does_no_harm() {
    // Nothing in it, too many entries, and data somewhere else.
    let mut full = file_of(&[]);
    full[..2].copy_from_slice(&1480u16.to_le_bytes());
    for (name, file) in [("empty", Vec::new()), ("zeroes", vec![0; FILE_SIZE]), ("full", full)] {
        let folder = Folder::with_file(name, &file);
        assert_eq!(folder.open().username(), "AZAHAR");
        assert_eq!(blocks(&std::fs::read(folder.save()).unwrap()).len(), 28);
    }

    let mut outside = file_of(&[(block::USERNAME, access::GLOBAL, &[1; 0x1C]), (1, access::GLOBAL, &[1; 8])]);
    outside[8..12].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
    let folder = Folder::with_file("outside", &outside);
    let mut config = folder.open();
    assert_eq!(config.get_block(block::USERNAME, 0x1C, access::USER_READ), Err(ResultCode::UNKNOWN));
    assert_eq!(config.username(), "");
    // There is no room behind it.
    assert_eq!(config.get_block(0x000B_0001, 0x800, access::USER_READ), Err(ResultCode::UNKNOWN));
    assert_eq!(config.get_block(block::LANGUAGE, 1, access::USER_READ), Ok(vec![1]));

    // No entry left.
    let blocks: Vec<(u32, u16, &[u8])> = (0..1479).map(|id| (id + 1, access::GLOBAL, &[7u8][..])).collect();
    let folder = Folder::with_file("no-entry", &file_of(&blocks));
    let mut config = folder.open();
    assert_eq!(config.get_block(1479, 1, access::USER_READ), Ok(vec![7]));
    assert_eq!(config.get_block(0, 1, access::USER_READ), Err(NOT_FOUND));
    assert_eq!(config.get_block(block::LANGUAGE, 1, access::USER_READ), Err(ResultCode::UNKNOWN));
}

#[test]
fn without_a_folder_every_block_fails() {
    let folder = Folder::new("no-folder");
    folder.write("user/nand/system-save", b"in the way");
    let mut config = folder.open();
    assert!(config.loaded.is_error());
    assert_eq!(config.get_block(block::LANGUAGE, 1, access::USER_READ), Err(config.loaded));
    assert_eq!(config.set_block(block::LANGUAGE, access::SYSTEM_WRITE, &[1]), Err(config.loaded));
    assert_eq!((config.store(), config.format()), (Err(config.loaded), Err(config.loaded)));
    assert_eq!(config.username(), "");
}

#[test]
fn mac_addresses_and_mcu_data() {
    let folder = Folder::new("mac");
    let mac_file = folder.0.join("sysdata/mac.txt");
    let mac = folder.open().mac();
    assert_eq!(std::fs::read_to_string(&mac_file).unwrap(), mac_text(mac));
    assert_eq!(folder.open().mac(), mac);
    folder.write("sysdata/mac.txt", b"18:2A:7B:00:0A:FF");
    assert_eq!(folder.open().mac(), [0x18, 0x2A, 0x7B, 0, 0x0A, 0xFF]);
    let bad =
        ["", "18:2a:7b:00:0a:ff", "18:2A:7B:00:0A", "18:2A:7B:00:0A:FF\n", "18:2A:7B:0:0A:FF", "+8:2A:7B:00:0A:FF"];
    for text in bad.into_iter().chain(["18:2A:7B:00:0A:FF:00", "18-2A-7B-00-0A-FF"]) {
        folder.write("sysdata/mac.txt", text.as_bytes());
        let mac = folder.open().mac();
        assert_ne!(mac, [0x18, 0x2A, 0x7B, 0, 0x0A, 0xFF], "{text:?}");
        assert_eq!(std::fs::read_to_string(&mac_file).unwrap(), mac_text(mac));
    }

    let mcu = |version: u8, sequence: u8| {
        [b"MCUD", &[version, 0, 0, 0][..], &[0; 8], &[sequence, 2, 0, 0, 0, 0, 0, 0]].concat()
    };
    assert_eq!(std::fs::read(folder.0.join("sysdata/mcu.dat")).unwrap(), [&mcu(1, 0)[..17], &[0; 7]].concat());
    folder.write("sysdata/mcu.dat", &mcu(1, 1));
    assert_eq!(folder.open().clock_sequence(), 0x201);
    folder.write("sysdata/mcu.dat", &mcu(2, 1));
    assert_eq!(folder.open().clock_sequence(), 0);
    folder.write("sysdata/mcu.dat", &mcu(1, 1)[..23]);
    assert_eq!(folder.open().clock_sequence(), 0);
}

#[test]
fn the_console_id_has_the_friend_code_seed() {
    let folder = Folder::new("seed");
    folder.add_console(2, 0xFFFF_FFFF_1234_5678);
    let mut config = folder.open();
    // Only when the player asks for a new one: saves are tied to the one of native play.
    assert_eq!(config.console_id(), (0, DEFAULT_CONSOLE_ID));
    let (random, id) = config.generate_console_id();
    assert_eq!(id, 0x3_1234_5678 | u64::from(random) << 48);
    assert_eq!(config.console_region(), Some(2));
    config.set_console_id(1, 0x0102_0304_0506_0708);
    // SHA-256 of 08 07 06 05 04 03 02 01.
    // Two players with the same number are two consoles in a room.
    let known_by = console_id_hash(&config);
    assert_eq!((known_by.len(), &known_by), (64, &console_id_hash(&folder.open())));
    config.set_mac([0x40, 0xF4, 0x07, 1, 2, 3]);
    assert_ne!(console_id_hash(&config), known_by);
}

/// A program and `cfg` with its files in `folder`.
fn rig(folder: &Folder) -> Rig {
    let mut rig = Rig::new();
    rig.m.dirs = folder.dirs();
    install::<Cfg>(&mut rig.m);
    rig
}
const BUFFER: VAddr = VAddr(0x0800_0000);
/// Lends `len` bytes to read and write.
fn lend(len: u32) -> [u32; 2] {
    [mapped_buffer(len, 3), BUFFER.0]
}
fn call(rig: &mut Rig, session: &KRef, id: u16, normal: &[u32], translate: &[u32]) -> [u32; COMMAND_WORDS] {
    let start = [header(id, normal.len() as u32, translate.len() as u32)];
    rig.call(session, &[&start, normal, translate].concat())
}

#[test]
fn blocks_through_the_services() {
    let folder = Folder::new("ipc");
    let mut rig = rig(&folder);
    assert_eq!(rig.memory(), BUFFER);
    let [user, system] = ["cfg:u", "cfg:s"].map(|name| rig.connect(name).unwrap());
    let space = rig.space();

    let reply = call(&mut rig, &user, 0x0001, &[4, block::COUNTRY], &lend(4));
    assert_eq!(reply[..4], [&[header(1, 1, 2), 0][..], &lend(4)].concat());
    assert_eq!(space.read::<[u8; 4]>(BUFFER), [0, 0, 2, 49]);
    // After an error the size that was asked for is zero, and no more.
    space.write(BUFFER, [0xFFFF_FFFFu32; 2]);
    let reply = call(&mut rig, &user, 0x0001, &[4, block::CONSOLE_MODEL], &lend(8));
    assert_eq!(reply[..4], [&[header(1, 1, 2), NOT_AUTHORIZED.0][..], &lend(8)].concat());
    assert_eq!(space.read::<[u32; 2]>(BUFFER), [0, 0xFFFF_FFFF]);
    let reply = call(&mut rig, &user, 0x0001, &[u32::MAX, block::COUNTRY], &lend(8));
    assert_eq!(reply[..2], [header(1, 1, 0), INVALID_SIZE.0]);

    space.write(BUFFER, *b"\x05");
    let reply = call(&mut rig, &system, 0x0402, &[block::LANGUAGE, 1], &lend(1));
    assert_eq!(reply[..4], [&[header(0x402, 1, 2), 0][..], &lend(1)].concat());
    assert_eq!(folder.open().language(), 1);
    assert_eq!(call(&mut rig, &system, 0x0403, &[], &[])[..2], [header(0x403, 1, 0), 0]);
    assert_eq!(folder.open().language(), 5);
    space.write(BUFFER, 0u32);
    call(&mut rig, &system, 0x0401, &[1, block::LANGUAGE], &lend(4));
    assert_eq!(space.read::<u32>(BUFFER), 5);

    let internal = rig.connect("cfg:i").unwrap();
    assert_eq!(call(&mut rig, &internal, 0x0806, &[], &[])[..2], [header(0x806, 1, 0), 0]);
    assert_eq!(folder.open().language(), 1);
}

#[test]
fn countries_and_models() {
    let folder = Folder::new("countries");
    let mut rig = rig(&folder);
    let user = rig.connect("cfg:u").unwrap();
    let fr = u32::from_le_bytes(*b"FR\0\0");
    assert_eq!(call(&mut rig, &user, 9, &[77], &[])[..3], [header(9, 2, 0), 0, fr]);
    // What was in the third word stays.
    assert_eq!(call(&mut rig, &user, 9, &[2, 0xABCD], &[])[..3], [header(9, 2, 0), NOT_FOUND.0, 0xABCD]);
    assert_eq!(call(&mut rig, &user, 9, &[187], &[])[1], NOT_FOUND.0);
    assert_eq!(call(&mut rig, &user, 0xA, &[fr], &[])[..3], [header(0xA, 2, 0), 0, 77]);
    for unknown in [0, u32::from_le_bytes(*b"XX\0\0")] {
        assert_eq!(call(&mut rig, &user, 0xA, &[unknown], &[])[..3], [header(0xA, 2, 0), NOT_FOUND.0, 0xFF]);
    }

    let mut translated = |state: u8, country: u8, direction: u32| {
        let reply = call(&mut rig, &user, 8, &[u32::from_le_bytes([0, 0, state, country]), direction], &[]);
        assert_eq!(reply[..2], [header(8, 2, 0), 0]);
        let [0, 0, state, same] = reply[2].to_le_bytes() else { panic!() };
        assert_eq!(same, country);
        state
    };
    assert_eq!([2, 3, 4, 5, 6, 7, 8].map(|state| translated(state, 110, 0)), [2, 7, 3, 4, 5, 6, 8]);
    assert_eq!([2, 3, 4, 5, 6, 7, 8].map(|state| translated(state, 110, 1)), [2, 4, 5, 6, 7, 3, 8]);
    assert_eq!((translated(4, 110, 2), translated(4, 111, 0)), (4, 4));

    for (stored, new, shown, not_2ds) in [
        (4, true, 4, 1),
        (4, false, 1, 1),
        (3, true, 4, 0),
        (3, false, 3, 0),
        (0, false, 0, 1),
        (2, true, 2, 1),
        (9, true, 9, 1),
    ] {
        rig.m.settings = Arc::new(Settings { is_new_3ds: new, ..Settings::default() });
        rig.m.with::<Cfg, _>(|cfg, _| cfg.config().set_block(block::CONSOLE_MODEL, access::SYSTEM, &[stored, 0, 0, 0]));
        assert_eq!(call(&mut rig, &user, 5, &[], &[])[..3], [header(5, 2, 0), 0, shown], "{stored}");
        assert_eq!(call(&mut rig, &user, 6, &[], &[])[..3], [header(6, 2, 0), 0, not_2ds], "{stored}");
    }
}

#[test]
fn transferable_id() {
    let folder = Folder::new("transferable");
    let mut rig = rig(&folder);
    let user = rig.connect("cfg:u").unwrap();
    rig.m.with::<Cfg, _>(|cfg, _| cfg.config().set_console_id(0, 0x0102_0304_0506_0708));
    // That of native play, whatever number and salt are.
    let reply = call(&mut rig, &user, 3, &[0xFFF1_2345], &[]);
    assert_eq!(reply[..4], [header(3, 3, 0), 0, 0x3341_5A55, 0x5255]);

    // On the console of an Artic server, the end of the SHA-256 of 08 07 06 05 04 03 02 01 45 23 01 00. The upper twelve
    // bits of the salt do not count.
    let console = serve(vec![(0, vec![8, 7, 6, 5, 4, 3, 2, 1])]);
    let client = Client::connect(&console, Callbacks::default()).unwrap();
    rig.m.with::<Cfg, _>(|cfg, _| cfg.config().artic = Some(client));
    let reply = call(&mut rig, &user, 3, &[0xFFF1_2345], &[]);
    assert_eq!(reply[..4], [header(3, 3, 0), 0, 0x3321_1E85, 0x156A_8FD1]);
}

#[test]
fn files_of_the_console() {
    let folder = Folder::new("console");
    let mut rig = rig(&folder);
    let system = rig.connect("cfg:s").unwrap();
    for (id, normal, translate) in
        [(0x407, &[][..], &[][..]), (0x405, &[], &[]), (0x408, &[15], &lend(15)), (0x404, &[0x110], &lend(0x110))]
    {
        let reply = call(&mut rig, &system, id, normal, translate);
        assert_eq!(reply[..2], [header(id, 1, 0), NO_CONSOLE_FILES.0], "{id:#X}");
    }

    // They count as soon as they are there.
    folder.add_console(5, 0x0123_4567_89AB_CDEF);
    assert_eq!(call(&mut rig, &system, 0x407, &[], &[])[..3], [header(0x407, 2, 0), 0, 0x5A]);
    assert_eq!(call(&mut rig, &system, 0x405, &[], &[])[..4], [header(0x405, 3, 0), 0, 0x89AB_CDEF, 0x0123_4567]);
    let space = rig.space();
    let reply = call(&mut rig, &system, 0x408, &[15], &lend(15));
    assert_eq!(reply[..4], [&[header(0x408, 1, 2), 0][..], &lend(15)].concat());
    assert_eq!(&space.read::<[u8; 15]>(BUFFER), b"XYZ000000001\0\0\0");
    assert_eq!(call(&mut rig, &system, 0x408, &[14], &lend(14))[1], INVALID_SIZE.0);
    assert_eq!(call(&mut rig, &system, 0x404, &[0x110], &lend(0x110))[..2], [header(0x404, 1, 0), 0]);
    let mut seed = [0; 0x110];
    space.read_block(BUFFER, &mut seed);
    assert_eq!((seed[0], &seed[0x108..]), (0x77, &0x0123_4567_89AB_CDEFu64.to_le_bytes()[..]));

    // A program of the user sees the region of the settings, one of the system's that of the console.
    rig.m.settings = Arc::new(Settings { region_value: 1, ..Settings::default() });
    assert_eq!(call(&mut rig, &system, 2, &[], &[])[..3], [header(2, 2, 0), 0, 1]);
    assert_eq!(call(&mut rig, &system, 4, &[], &[])[..3], [header(4, 2, 0), 0, 1]);
    assert_eq!(rig.m.with::<Cfg, _>(|cfg, m| cfg.region_of_console(m)), Some(5));
    let code = rig.m.kernel.get::<Process>(rig.process).unwrap().code_set.id();
    rig.m.kernel.get_mut::<CodeSet>(code).unwrap().program_id = 0x0004_0130_2000_3203;
    assert_eq!(call(&mut rig, &system, 2, &[], &[])[..3], [header(2, 2, 0), 0, 5]);
    assert_eq!(call(&mut rig, &system, 4, &[], &[])[..3], [header(4, 2, 0), 0, 0]);
}

#[test]
fn clock_sequence() {
    let folder = Folder::new("clock");
    let mut rig = rig(&folder);
    let system = rig.connect("cfg:s").unwrap();
    assert_eq!(call(&mut rig, &system, 0x40E, &[], &[])[..3], [header(0x40E, 2, 0), 0, 0]);
    assert_eq!(call(&mut rig, &system, 0x40D, &[0xAAAA_1234], &[])[..2], [header(0x40D, 1, 0), 0]);
    assert_eq!(call(&mut rig, &system, 0x40E, &[], &[])[..3], [header(0x40E, 2, 0), 0, 0x1234]);
    assert_eq!(folder.open().clock_sequence(), 0x1234);
}

#[test]
fn the_title_gives_the_region() {
    // The regions of a title, the language that is set, and the region and language that come of it.
    let cases: [(&[u32], u8, u32, u8); 7] = [
        (&[2], 1, 2, 1),
        (&[1, 2], 3, 2, 3),
        (&[0], 1, 0, 0),
        (&[5, 6], 1, 5, 7),
        (&[2, 1, 0], 0, 0, 0),
        (&[], 4, 0, 4),
        (&[9], 1, 9, 1),
    ];
    for (regions, language, region, adjusted) in cases {
        let folder = Folder::new("region");
        let mut rig = rig(&folder);
        rig.m.with::<Cfg, _>(|cfg, m| {
            cfg.config().set_language(language);
            // Before the title is known the region is open.
            assert_eq!((cfg.region(m), cfg.language(m)), (0, language));
            m.ext.insert(PreferredRegions(regions.into()));
            assert_eq!((cfg.region(m), cfg.language(m)), (region, adjusted), "{regions:?}");
            // Chosen once.
            m.ext.insert(PreferredRegions(vec![4]));
            assert_eq!(cfg.region(m), region);
            m.settings = Arc::new(Settings { region_value: 6, ..Settings::default() });
            assert_eq!((cfg.region(m), cfg.language(m)), (6, adjusted));
        });
        assert_eq!(folder.open().language(), 1, "only in memory");
    }
}

#[test]
fn states() {
    let folder = Folder::new("state");
    let mut rig = rig(&folder);
    rig.m.with::<Cfg, _>(|cfg, m| {
        m.ext.insert(PreferredRegions(vec![2]));
        cfg.config().set_username("Ana");
        cfg.region(m);
        let mac = cfg.config().mac();
        for (mode, name) in [(StateMode::SaveState, "Ana"), (StateMode::RunAhead, "Bo")] {
            cfg.config().set_username("Ana");
            let mut state = Vec::new();
            cfg.save(&mut StateWriter::new(&mut state, mode));
            // A checkpoint of Run-Ahead is small: the blocks are not in it.
            assert_eq!(state.len() > FILE_SIZE, mode == StateMode::SaveState);

            let mut other = Cfg { config: folder.open(), preferred_region: 0, preferred_region_chosen: false };
            other.config().set_username("Bo");
            other.config().mac = [1; 6];
            other.load(&mut StateReader::new(&state, mode)).unwrap();
            assert_eq!((other.config().username(), other.config().mac()), (name.into(), mac));
            assert_eq!((other.preferred_region, other.preferred_region_chosen), (2, true));
            let cut = &state[..state.len() - 1];
            assert_eq!(other.load(&mut StateReader::new(cut, mode)), Err(StateError::Truncated));
        }
    });
}

/// An Artic server that answers each request with the next of `answers`, a result and a buffer.
fn serve(answers: Vec<(i32, Vec<u8>)>) -> String {
    let [control, handler] = [0; 2].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let address = control.local_addr().unwrap().to_string();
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
                "CFGU_GetConfigInfoBlk2" => {
                    assert_eq!((parameters[0], &parameters[4..8]), (2, &block::CONSOLE_ID_2.to_le_bytes()[..]));
                    assert_eq!((parameters[0x20], &parameters[0x24..0x28]), (2, &8u32.to_le_bytes()[..]));
                    let (result, data) = answers.next().unwrap();
                    let calls = calls.get_or_insert_with(|| handler.accept().unwrap().0);
                    packet.extend([0u32, result as u32, data.len() as u32 + 8].map(u32::to_le_bytes).concat());
                    packet.resize(0x20, 0);
                    packet.extend([0, data.len() as u32].map(u32::to_le_bytes).concat());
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
    address
}

#[test]
fn an_artic_server_knows_the_console_id() {
    let folder = Folder::new("artic");
    let mut config = folder.open();
    let refused = 0xD901_03FAu32 as i32;
    let long = vec![1; 9];
    let answers =
        vec![(0, vec![1, 2, 3, 4, 5, 6, 7, 8]), (0, vec![9; 3]), (refused, vec![0; 8]), (0, long), (0, vec![7; 8])];
    config.artic = Some(Client::connect(&serve(answers), Callbacks::default()).unwrap());
    let mut ask = || config.get_block(block::CONSOLE_ID_2, 8, access::USER_READ);
    assert_eq!(ask(), Ok(vec![1, 2, 3, 4, 5, 6, 7, 8]));
    assert_eq!(ask(), Ok(vec![9, 9, 9, 0, 0, 0, 0, 0]));
    assert_eq!(ask(), Err(NOT_FOUND));
    assert_eq!(ask(), Err(ResultCode::UNKNOWN));
    assert_eq!(config.console_id().1, 0x0707_0707_0707_0707);
    // Everything else, and what only the system reads, is here.
    assert_eq!(config.get_block(block::LANGUAGE, 1, access::USER_READ), Ok(vec![1]));
    let own = config.get_block(block::CONSOLE_ID_1, 8, access::USER_READ);
    assert_eq!(config.get_block(block::CONSOLE_ID_2, 8, access::SYSTEM_READ), own);
}
