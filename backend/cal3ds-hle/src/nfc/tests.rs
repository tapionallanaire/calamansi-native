// SPDX-License-Identifier: GPL-3.0-or-later
//! Tests of unit `svc-c-nfc`. Keys and amiibo here are made up.

use super::device::*;
use super::tag::*;
use super::*;
use crate::services::testing::Rig;
use bytemuck::{bytes_of, bytes_of_mut};
use cal3ds_api::{KRef, StateMode};
use cal3ds_common::base::{Be16, Be32, Be64};
use cal3ds_common::speculation;
use cal3ds_fs::aes_keys::Keys;
use cal3ds_fs::mii::{ChecksummedMii, MiiData};
use cal3ds_kernel::framework::install;
use cal3ds_kernel::ipc::{COMMAND_WORDS, header, static_buffer};
use cal3ds_kernel::objects::Event;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const AMIIBO: u32 = 2;
/// Its own title id has a version of 0 and bits above.
const TITLE: u64 = 0x0004_0000_F123_4500;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn pattern<const N: usize>(factor: usize, start: usize) -> [u8; N] {
    std::array::from_fn(|i| (i * factor + start) as u8)
}
fn test_keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let key = |factor, start| hex(&pattern::<16>(factor, start));
        Keys::parse(&format!(
            ":AES\nslot0x39KeyX={}\nnfcKeyY={}\ngeneratorConstant={}\nnfcIv={}\n\
             nfcSecret0Phrase={}\nnfcSecret0Seed={}\nnfcSecret0HmacKey={}\n\
             nfcSecret1Phrase={}\nnfcSecret1Seed={}\nnfcSecret1HmacKey={}\n",
            key(17, 3),
            key(29, 200),
            key(245, 255),
            key(11, 240),
            hex(b"first phrase\0\0"),
            hex(&pattern::<14>(3, 1)),
            key(5, 2),
            hex(b"second one\0\0\0\0"),
            key(7, 1),
            key(9, 2),
        ))
    })
}
fn no_keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(Keys::default)
}

/// Every byte of its own, except those that all amiibo share.
fn sample() -> TagFile {
    let mut tag: TagFile = bytemuck::cast(pattern::<TAG_SIZE>(7, 3));
    tag.static_lock = [0x0F, 0xE0];
    tag.capability_container = [0xF1, 0x10, 0xFF, 0xEE];
    (tag.uid, tag.nintendo_id) = ([4, 0x11, 0x22, 0x88 ^ 4 ^ 0x11 ^ 0x22, 0x33, 0x44, 0x55], 0x66);
    tag.lock_bytes[0] = 0x33 ^ 0x44 ^ 0x55 ^ 0x66;
    tag.constant_value = 0xA5;
    tag.amiibo_version = 0;
    tag.model.tag_type = TYPE_2;
    tag.dynamic_lock = [1, 0, 0xF, 0xBD];
    tag.cfg = [[0, 0, 0, 4], [0x5F, 0, 0, 0]];
    tag
}
/// Without an owner and an application area.
fn blank() -> TagFile {
    let mut tag = sample();
    tag.settings = Settings::default();
    tag
}

/// The hash is that of what a second implementation, written in Python after amiitool, makes of the same tag and keys.
#[test]
fn encryption_is_that_of_another_implementation() {
    let raw = sample().encrypt(test_keys()).unwrap();
    assert_eq!(hex(&Sha256::digest(raw)), "e13ed0902c121d8b0b37d1b2d831cddff873ba9945940ea0b9987a9b7f9be884");
    let start = "041122bf33445566440a0fe0f110ffeea522290068439eb962e995f1ef1bc60d7924d1a4";
    assert_eq!(hex(&raw[..start.len() / 2]), start);

    let back = TagFile::decrypt(&raw, test_keys()).unwrap();
    assert_eq!(TagFile { hmac_data: sample().hmac_data, hmac_tag: sample().hmac_tag, ..back }, sample());
    assert_eq!(back.encrypt(test_keys()), Some(raw));
    assert!(TagFile::decrypt(&raw, no_keys()).is_none() && sample().encrypt(no_keys()).is_none());
}

#[test]
fn each_byte_under_the_hashes_is_checked() {
    let raw = sample().encrypt(test_keys()).unwrap();
    for at in 0..TAG_SIZE {
        let mut changed = raw;
        changed[at] ^= 0x20;
        // The locks, the constant and the end of the tag are not hashed.
        let is_free = matches!(at, 0x08..=0x10 | 0x208..);
        assert_eq!(TagFile::decrypt(&changed, test_keys()).is_some(), is_free, "{at:#x}");
    }
}

#[test]
fn the_two_orders_have_the_same_parts() {
    let raw: RawTag = std::array::from_fn(|i| (i % 251) as u8);
    let file = TagFile::from_raw(&raw);
    assert_eq!(file.into_raw(), raw);
    // Offsets of `EncryptedNTAG215File`.
    assert_eq!((&file.uid[..], file.nintendo_id, file.lock_bytes), (&raw[..7], raw[7], [raw[8], raw[9]]));
    assert_eq!(
        (file.static_lock, file.capability_container),
        ([raw[0xA], raw[0xB]], raw[0xC..0x10].try_into().unwrap())
    );
    assert_eq!((file.constant_value, file.write_counter.get(), file.amiibo_version), (raw[0x10], 0x1112, raw[0x13]));
    assert_eq!(bytes_of(&file.settings), &raw[0x14..0x34]);
    assert_eq!((&file.hmac_tag[..], bytes_of(&file.model)), (&raw[0x34..0x54], &raw[0x54..0x60]));
    assert_eq!(
        (file.keygen_salt, file.hmac_data),
        (raw[0x60..0x80].try_into().unwrap(), raw[0x80..0xA0].try_into().unwrap())
    );
    assert_eq!(
        (bytes_of(&file.owner_mii), file.application_area),
        (&raw[0xA0..0x100], raw[0x130..0x208].try_into().unwrap())
    );
    assert_eq!(
        (file.dynamic_lock, file.password),
        (raw[0x208..0x20C].try_into().unwrap(), raw[0x214..].try_into().unwrap())
    );
}

#[test]
fn a_tag_is_checked_for_what_all_amiibo_share() {
    assert!(sample().is_valid());
    let mut checked = Vec::new();
    for at in 0..TAG_SIZE {
        let mut tag = sample();
        bytes_of_mut(&mut tag)[at] ^= 1;
        if !tag.is_valid() {
            checked.push(at);
        }
    }
    let expected =
        [0].into_iter().chain(2..8).chain(0x1D4..0x1DC).chain([0x1E3]).chain(0x208..0x20B).chain(0x20C..0x214);
    assert_eq!(checked, expected.collect::<Vec<_>>());
}

#[test]
fn dates_counters_and_checksums() {
    for (days, year, month, day) in [
        (0, 2000, 1, 1),
        (59, 2000, 2, 29),
        (60, 2000, 3, 1),
        (366, 2001, 1, 1),
        (9_488, 2025, 12, 23),
        (46_385, 2126, 12, 31),
    ] {
        let date = AmiiboDate::from_days_since_2000(days);
        assert_eq!(date.to_info(), DateInfo { year, month, day }, "{days}");
        assert_eq!(date, AmiiboDate::new(year, month, day));
    }
    assert_eq!(bytes_of(&AmiiboDate::new(2024, 11, 5)), [0x31, 0x65]);
    let first = DateInfo { year: 2000, month: 1, day: 1 };
    for broken in [0u16, 5 << 5, 13 << 5 | 1, 7] {
        assert_eq!(AmiiboDate(Be16::new(20 << 9 | broken)).to_info(), first);
    }

    let mut counter = Be16::new(0xFFFE);
    increment(&mut counter);
    increment(&mut counter);
    assert_eq!(counter.get(), 0xFFFF);

    let mut tag = sample();
    tag.update_settings_crc();
    assert_eq!(tag.settings.crc.get(), 0x6522_DF69);
    assert_eq!(tag.settings.crc_counter.get(), sample().settings.crc_counter.get() + 1);
    tag.update_register_info_crc();
    let covered = [&bytes_of(&tag)[0x4C..0xAC], &bytes_of(&tag)[0xBA..0xD8]].concat();
    assert_eq!(tag.register_info_crc.get(), crc32fast::hash(&covered));
}

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("cal3ds-nfc-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, content: &[u8]) -> PathBuf {
        let path = self.0.join("amiibo.bin");
        std::fs::write(&path, content).unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Game {
    rig: Rig,
    session: KRef,
}
impl Game {
    fn new(keys: fn() -> &'static Keys) -> Self {
        let mut rig = Rig::new();
        install::<Nfc>(&mut rig.m);
        rig.m.title_id = TITLE;
        let session = rig.connect("nfc:m").unwrap();
        let mut game = Self { rig, session };
        game.nfc(|nfc, _| nfc.device.keys = keys);
        game
    }
    /// Looks for amiibo.
    fn searching(keys: fn() -> &'static Keys) -> Self {
        let mut game = Self::new(keys);
        for (id, args) in [(1, &[AMIIBO][..]), (3, &[]), (5, &[0])] {
            assert_eq!(game.code(id, args), 0, "{id}");
        }
        game
    }
    fn mounted(tag: &TagFile) -> Self {
        let mut game = Self::searching(test_keys);
        assert!(game.put(bytes_of(tag)));
        assert_eq!(game.code(7, &[]), 0);
        game
    }
    fn nfc<R>(&mut self, f: impl FnOnce(&mut Nfc, &mut Machine) -> R) -> R {
        self.rig.m.with(f).unwrap()
    }
    fn put(&mut self, dump: &[u8]) -> bool {
        self.nfc(|nfc, m| nfc.put_tag(m, dump.to_vec()))
    }
    fn call(&mut self, id: u16, args: &[u32]) -> [u32; COMMAND_WORDS] {
        self.send(id, args, &[])
    }
    fn send(&mut self, id: u16, args: &[u32], translated: &[u32]) -> [u32; COMMAND_WORDS] {
        let mut command = vec![header(id, args.len() as u32, translated.len() as u32)];
        command.extend_from_slice(args);
        command.extend_from_slice(translated);
        self.rig.call(&self.session, &command)
    }
    fn code(&mut self, id: u16, args: &[u32]) -> u32 {
        self.call(id, args)[1]
    }
    fn state(&mut self) -> u32 {
        self.call(0xD, &[])[2]
    }
    fn create_area(&mut self, id: u32, size: u32, data: &[u8]) -> u32 {
        let memory = self.rig.memory();
        self.rig.space().write_block(memory, data);
        self.send(0x14, &[id, size], &[static_buffer(data.len() as u32, 0), memory.0])[1]
    }
    fn write_area(&mut self, size: u32, data: &[u8]) -> u32 {
        let memory = self.rig.memory();
        self.rig.space().write_block(memory, data);
        let buffers = [static_buffer(4, 0), memory.0, static_buffer(data.len() as u32, 1), memory.0];
        self.send(0x16, &[size], &buffers)[1]
    }
    fn read_area(&mut self, size: u32) -> (u32, Vec<u8>) {
        let to = self.rig.memory().offset(0x1000);
        self.rig.receive_static(0, 0x400, to);
        let words = self.call(0x15, &[size]);
        assert_eq!(words[0], header(0x15, 1, 2));
        let mut data = vec![0; (words[2] >> 14) as usize];
        self.rig.space().read_block(to, &mut data);
        (words[1], data)
    }
    fn format(&mut self) -> u32 {
        let memory = self.rig.memory();
        self.send(0x401, &[0; 3], &[static_buffer(4, 0), memory.0])[1]
    }
    fn tag(&mut self) -> TagFile {
        let WrittenTag(dump) = *self.rig.m.ext.take().expect("nothing was written");
        bytemuck::pod_read_unaligned(&dump)
    }
    /// Whether tags came and went.
    fn events(&mut self) -> (bool, bool) {
        self.nfc(|nfc, m| {
            let mut take = |event: &KRef| std::mem::take(&mut m.kernel.get_mut::<Event>(event.id()).unwrap().signalled);
            (take(&nfc.device.in_range), take(&nfc.device.out_of_range))
        })
    }
    fn save(&mut self) -> Vec<u8> {
        let mut state = Vec::new();
        self.nfc(|nfc, _| nfc.save(&mut StateWriter::new(&mut state, StateMode::SaveState)));
        state
    }
    fn load(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.nfc(|nfc, _| {
            let events = [nfc.device.in_range.clone(), nfc.device.out_of_range.clone()];
            let mut objects = vec![None; 1 + events.iter().map(|event| event.id().index).max().unwrap() as usize];
            events.into_iter().for_each(|event| {
                let index = event.id().index as usize;
                objects[index] = Some(event);
            });
            let mut r = StateReader::new(state, StateMode::SaveState);
            r.set_objects(objects);
            nfc.load(&mut r)
        })
    }
}

#[test]
fn error_codes_are_those_of_the_console() {
    let codes = [INVALID_ARGUMENT_VALUE, INVALID_ARGUMENT, OPERATION_FAILED, INVALID_OPERATION, NOT_SUPPORTED];
    assert_eq!(codes.map(|code| code.0), [0xC8E1_7450, 0xC8E1_7451, 0xC8A1_7548, 0xC8A1_7600, 0xC8A1_760A]);
    let codes = [NEED_FORMAT, NEED_CREATE, NEED_REGISTER, ALREADY_CREATED, ACCESS_ID_MISMATCH];
    assert_eq!(codes.map(|code| code.0), [0xC8A1_7618, 0xC8A1_7620, 0xC8A1_7628, 0xC8A1_7630, 0xC8A1_7638]);
}

/// Each command in each mode with no tag: header and code, as `nfc.cpp` has them.
#[test]
fn commands_ask_for_the_mode() {
    let (op, value) = (INVALID_OPERATION.0, INVALID_ARGUMENT_VALUE.0);
    // Command, words it takes, words of the reply if the mode is right, and the codes for no mode, NTAG, amiibo and trains.
    #[rustfmt::skip]
    let rows: [(u16, usize, u32, [u32; 4]); 23] = [
        (0x05, 1, 1, [value, 0, 0, value]),
        (0x06, 0, 1, [op, 0, 0, 0]),
        (0x07, 0, 1, [op, op, op, op]),
        (0x08, 0, 1, [op, op, op, op]),
        (0x09, 0, 1, [op, 0, op, op]),
        (0x0D, 0, 2, [0, 0, 0, 0]),
        (0x0F, 0, 2, [0, 0, 0, 0]),
        (0x10, 0, 25, [0, 0, 0, 0]),
        (0x11, 0, 12, [op, op, op, 0]),
        (0x12, 0, 2, [0, 0, 0, 0]),
        (0x13, 1, 1, [op, op, op, op]),
        (0x17, 0, 43, [op, op, op, op]),
        (0x18, 0, 17, [op, op, op, op]),
        (0x19, 0, 16, [op, op, 0, op]),
        (0x1A, 0, 1, [op, op, op, op]),
        (0x1B, 0, 14, [op, op, op, op]),
        (0x402, 0, 17, [op, op, op, op]),
        (0x403, 0, 43, [op, op, 0, op]),
        (0x404, 41, 1, [op, op, op, op]),
        (0x405, 0, 1, [op, op, op, op]),
        (0x406, 0, 1, [op, op, op, op]),
        (0x407, 0, 2, [op, op, op, op]),
        // The search has connected.
        (0x04, 0, 1, [op, 0, 0, 0]),
    ];
    // Those that ask for the mode answer with the code alone if it is not amiibo.
    let asks = |id| matches!(id, 0x13..=0x19 | 0x1B | 0x402..);
    for mode in 0..4 {
        let mut game = Game::new(no_keys);
        if mode != 0 {
            assert_eq!(game.code(1, &[mode]), 0);
        }
        for (id, args, reply, codes) in rows {
            let words = game.call(id, &vec![0x55; args]);
            let reply = if asks(id) && mode != AMIIBO { 1 } else { reply };
            assert_eq!((words[0], words[1]), (header(id, reply, 0), codes[mode as usize]), "{id:#x} in mode {mode}");
            assert!(
                words[2..=reply as usize].iter().all(|word| *word == 0) || matches!(id, 0xD | 0xF | 0x10),
                "{id:#x}"
            );
        }
        for id in [0xB, 0xC] {
            let expected = if mode == 3 { (header(id, 1, 0), op) } else { (header(id, 1, 2), 0) };
            let words = game.call(id, &[]);
            assert_eq!((words[0], words[1]), expected, "{id:#x} in mode {mode}");
        }
    }
}

#[test]
fn opening_and_closing() {
    let mut game = Game::new(no_keys);
    let (op, value) = (INVALID_OPERATION.0, INVALID_ARGUMENT_VALUE.0);
    assert_eq!(
        (game.code(1, &[0]), game.code(1, &[4]), game.code(2, &[0]), game.code(2, &[1])),
        (value, value, value, op)
    );
    // Only the low byte counts.
    assert_eq!((game.code(1, &[0x102]), game.code(1, &[2]), game.state()), (0, op, 1));
    assert_eq!((game.call(0xF, &[])[2], game.code(3, &[]), game.call(0xF, &[])[2], game.code(3, &[])), (0, 0, 2, op));
    assert_eq!((game.code(5, &[0]), game.state()), (0, 2));
    assert!(game.nfc(|nfc, _| nfc.is_searching() && !nfc.is_tag_active()));
    // A new search from any state while connected.
    assert_eq!((game.code(5, &[0]), game.code(6, &[]), game.state(), game.code(6, &[])), (0, 0, 1, op));
    assert_eq!((game.code(4, &[]), game.code(4, &[]), game.call(0xF, &[])[2]), (0, op, 0));
    // The search connects by itself.
    assert_eq!((game.code(5, &[0]), game.call(0xF, &[])[2], game.state()), (0, 2, 2));
    assert_eq!((game.code(2, &[1]), game.code(2, &[2]), game.state(), game.call(0xF, &[])[2]), (op, 0, 0, 0));
    // Trains have no device.
    assert_eq!((game.code(1, &[3]), game.state(), game.code(3, &[]), game.code(2, &[3])), (0, 0, 0, 0));
}

#[test]
fn a_tag_comes_and_goes() {
    let mut game = Game::new(test_keys);
    let raw = sample().encrypt(test_keys()).unwrap();
    assert!(!game.put(&raw));
    game = Game::searching(test_keys);
    assert!(!game.put(&raw[1..]), "too short");
    assert_eq!((game.events(), game.state()), ((false, false), 2));
    assert!(game.put(&raw));
    assert!(!game.put(&raw), "there is one");
    assert_eq!((game.events(), game.state()), ((true, false), 3));

    // `GetTagInfo` and `GetTagInfo2`
    let words = game.call(0x11, &[]);
    assert_eq!(words[1..5], [0, 0x0200_0007, 0xBF22_1104, 0x0055_4433]);
    assert!(words[5..=12].iter().all(|word| *word == 0));
    assert_eq!(game.call(0x10, &[])[1..5], [0, 0x0200_0007, 0xBF22_1104, 0x0055_4433]);

    // 3 seconds without a command.
    game.rig.reply_after(2_900_000_000);
    assert_eq!(game.code(0x11, &[]), 0);
    game.rig.reply_after(2_900_000_000);
    assert_eq!((game.events(), game.state()), ((false, false), 3));
    game.rig.reply_after(200_000_000);
    assert_eq!((game.events(), game.state()), ((false, true), 4));
    assert_eq!(
        (game.code(0x11, &[]), game.call(0x10, &[])[1..5].to_vec()),
        (INVALID_OPERATION.0, vec![0, 0x0200_0007, 0, 0])
    );
    // It is not in range any more.
    assert_eq!((game.code(5, &[0]), game.state()), (0, 2));

    // The end of a search does not take it out of range: the next one finds it.
    assert!(game.put(&raw));
    assert_eq!((game.code(7, &[]), game.state(), game.code(6, &[]), game.state()), (0, 5, 0, 1));
    assert_eq!(game.events(), (false, true));
    assert_eq!((game.code(5, &[0]), game.state(), game.events()), (0, 3, (true, false)));
    game.nfc(|nfc, m| nfc.take_tag(m));
    assert_eq!((game.state(), game.code(6, &[]), game.code(5, &[0]), game.state()), (4, 0, 0, 2));
}

#[test]
fn mounting() {
    let mut game = Game::searching(test_keys);
    let op = INVALID_OPERATION.0;
    assert!(game.put(&sample().encrypt(test_keys()).unwrap()));
    assert_eq!((game.code(8, &[]), game.code(0x18, &[]), game.code(0x1B, &[])), (op, op, op));
    // `MountRom`: the model and nothing else.
    assert_eq!((game.code(0x1A, &[]), game.state(), game.code(0x18, &[]), game.code(0x13, &[1])), (0, 6, op, op));
    let model = sample().model;
    let words = game.call(0x1B, &[]);
    assert_eq!(words[1], 0);
    let info: &[u8] = &bytemuck::cast_slice(&words[2..])[..8];
    let number = model.model_number.get().to_le_bytes();
    let [low, high] = model.character_id;
    assert_eq!(info, [low, high, model.character_variant, model.series, number[0], number[1], model.amiibo_type, 0]);
    assert_eq!((game.code(7, &[]), game.code(8, &[]), game.code(7, &[]), game.state()), (op, 0, 0, 5));

    let mut other = sample().encrypt(test_keys()).unwrap();
    other[0x100] ^= 1;
    let mut not_amiibo = other;
    not_amiibo[0] ^= 1;
    for (dump, code) in [(other, NEED_FORMAT), (not_amiibo, NOT_SUPPORTED)] {
        let mut game = Game::searching(test_keys);
        assert!(game.put(&dump));
        assert_eq!((game.code(7, &[]), game.code(0x1A, &[]), game.state()), (code.0, code.0, 3));
    }
}

#[test]
fn an_encrypted_amiibo_without_keys_can_be_used_but_not_written() {
    let raw = sample().encrypt(test_keys()).unwrap();
    let folder = Folder::new("without-keys");
    let path = folder.file(&raw);
    let mut game = Game::searching(no_keys);
    assert!(game.nfc(|nfc, m| nfc.put_tag_file(m, &path)));
    assert_eq!(game.code(7, &[]), 0);
    let words = game.call(0x17, &[]);
    let info: RegisterInfo = bytemuck::pod_read_unaligned(&bytemuck::cast_slice(&words[2..])[..0x7C]);
    assert_eq!((words[1], info.mii), (0, ChecksummedMii::from(MiiData::standard())));
    assert_eq!((info.amiibo_name, info.flags), (b"citrAmiibo".map(|c| Be16::new(c.into())), 0));
    assert_eq!(info.creation_date, DateInfo { year: 2000, month: 1, day: 1 });
    assert_eq!(game.code(0x13, &[1]), NEED_CREATE.0);
    assert_eq!(game.create_area(9, 4, b"save"), 0);
    assert_eq!((game.code(0x13, &[9]), game.read_area(4)), (0, (0, b"save".to_vec())));
    assert_eq!((game.code(9, &[]), std::fs::read(&path).unwrap() == raw), (0, true));
}

#[test]
fn application_area() {
    let mut game = Game::mounted(&blank());
    let op = INVALID_OPERATION.0;
    assert_eq!((game.call(0x407, &[])[1..3].to_vec(), game.code(0x13, &[7])), (vec![0, 0], NEED_CREATE.0));
    assert_eq!((game.read_area(4), game.write_area(4, b"abcd")), ((op, vec![0; 4]), op));
    assert_eq!(game.create_area(7, 0x1000, &[1; 0xD9]), INVALID_ARGUMENT_VALUE.0);
    // The buffer is longer than the size.
    assert_eq!(game.create_area(7, 4, b"abcdefgh"), 0);
    let tag = game.tag();
    assert_eq!((&tag.application_area[..4], &tag.application_area[4..8] == b"efgh"), (&b"abcd"[..], false));
    assert_ne!(tag.application_area[8..0x28], tag.application_area[0x28..0x48], "random");
    assert_eq!((tag.application_id, tag.application_id_byte), (Be64::new(0x0004_0000_2123_4500), 0xF));
    assert_eq!((tag.application_area_id, tag.unknown, tag.unknown2), (Be32::new(7), 0, [[0; 4]; 5]));
    assert_eq!(tag.application_write_counter.get(), blank().application_write_counter.get() + 1);
    let mut summed = tag;
    summed.update_register_info_crc();
    assert_eq!(summed, tag);
    assert_eq!(game.create_area(7, 4, b"abcd"), ALREADY_CREATED.0);

    // `GetAdminInfo` with the title id as it was: its top byte is 0, so the version stays in it.
    let words = game.call(0x402, &[]);
    let info: AdminInfo = bytemuck::pod_read_unaligned(bytemuck::cast_slice(&words[2..18]));
    assert_eq!((info.application_id.get(), info.application_area_id.get()), (0x0004_0000_2123_4500, 7));
    assert_eq!((info.flags, info.app_area_version, info.tag_type, info.crc_counter), (2, 0, 2, 1));

    assert_eq!((game.code(0x13, &[8]), game.read_area(4).0, game.code(0x13, &[7])), (ACCESS_ID_MISMATCH.0, op, 0));
    assert_eq!((game.read_area(4), game.read_area(0x400).1.len()), ((0, b"abcd".to_vec()), 0xD8));
    assert_eq!(
        (game.write_area(4, b""), game.write_area(0x400, &[1; 0xD9])),
        (INVALID_ARGUMENT.0, INVALID_ARGUMENT_VALUE.0)
    );
    assert_eq!(game.write_area(3, b"xyz!"), 0);
    assert!(game.rig.m.ext.get::<WrittenTag>().is_none(), "written by Flush");
    assert_eq!((game.code(9, &[]), game.read_area(3).1), (0, b"xyz".to_vec()));
    assert_eq!(&game.tag().application_area[..3], b"xyz");

    // Unmounting closes it.
    assert_eq!((game.code(8, &[]), game.code(7, &[]), game.read_area(4).0), (0, 0, op));
    // Deleting works on a tag that is only found.
    assert_eq!((game.code(8, &[]), game.code(0x406, &[]), game.state()), (0, 0, 5));
    let tag = game.tag();
    assert_eq!((tag.settings.flags.0, bytes_of(&tag.application_id)), (0, &tag.application_area[..8]));
    assert_eq!((game.code(0x406, &[]), game.call(0x407, &[])[2]), (NEED_CREATE.0, 0));
}

#[test]
fn the_admin_info_has_the_title_id_that_was() {
    let mut tag = sample();
    tag.settings.flags = TagFlags(0x35);
    (tag.application_id, tag.application_id_byte) = (Be64::new(0x0100_0000_1ABC_DEF0), 0xF7);
    let mut game = Game::mounted(&tag);
    let info = |game: &mut Game| -> AdminInfo {
        bytemuck::pod_read_unaligned(bytemuck::cast_slice(&game.call(0x402, &[])[2..18]))
    };
    let found = info(&mut game);
    assert_eq!((found.application_id.get(), found.app_area_version, found.flags), (0x0100_0000_7ABC_DEF0, 1, 3));
    tag.application_id = Be64::new(0x3ABC_DEF0);
    let found = info(&mut Game::mounted(&tag));
    assert_eq!((found.application_id.get(), found.app_area_version), (0x3ABC_DEF0, 0xFF));
    tag.settings.flags = TagFlags(0x10);
    let found = info(&mut Game::mounted(&tag));
    assert_eq!((found.application_id.get(), found.application_area_id.get(), found.app_area_version), (0, 0, 0xFF));
}

#[test]
fn register_info_and_format() {
    let mut game = Game::mounted(&blank());
    assert_eq!((game.code(0x17, &[]), game.code(0x405, &[])), (NEED_REGISTER.0, NEED_REGISTER.0));
    let mut mii = ChecksummedMii::from(MiiData::standard());
    mii.crc = [0; 2];
    let name = pattern::<10>(3, 0x41).map(|c| Be16::new(c.into()));
    let creation_date = DateInfo { year: 1, month: 2, day: 3 };
    let info = RegisterInfo { mii, amiibo_name: name, name_end: 0, flags: 0xF, font_region: 9, creation_date };
    let mut args: Vec<u32> = bytemuck::pod_collect_to_vec(bytes_of(&info));
    args.resize(41, 0x55);
    assert_eq!(game.code(0x404, &args), 0);
    let tag = game.tag();
    assert_eq!((tag.owner_mii.is_valid(), tag.settings.flags.0, tag.settings.country_code_id), (true, 0x10, 0));
    assert_eq!(
        (tag.settings.init_date, tag.settings.write_date),
        (AmiiboDate::new(2000, 1, 1), AmiiboDate::new(2000, 1, 1))
    );
    assert_eq!((tag.mii_extension, tag.unknown, tag.unknown2), ([0; 8], 0, [[0; 4]; 5]));
    // The date is that of today already, so the settings did not get another checksum.
    assert_eq!((tag.settings.crc_counter.get(), tag.write_counter.get()), (0, blank().write_counter.get() + 1));
    let words = game.call(0x17, &[]);
    let found: RegisterInfo = bytemuck::pod_read_unaligned(&bytemuck::cast_slice(&words[2..])[..0x7C]);
    assert_eq!((found.mii, found.amiibo_name, found.flags, found.font_region), (tag.owner_mii, name, 0, 0));

    // There is no application area, but the owner is gone all the same.
    assert_eq!((game.format(), game.code(0x17, &[])), (NEED_CREATE.0, NEED_REGISTER.0));
    let tag = game.tag();
    assert_eq!(bytes_of(&tag.settings.amiibo_name), &bytes_of(&tag.owner_mii)[..20]);
    assert_eq!((&tag.unknown2[2..], tag.unknown2[..2] == [[0; 4]; 2]), (&[[0; 4]; 3][..], false));
    assert_eq!((game.code(0x404, &args), game.create_area(1, 1, b"x"), game.format()), (0, 0, 0));
}

#[test]
fn common_info() {
    let mut tag = sample();
    tag.settings.write_date = AmiiboDate::new(2024, 11, 5);
    let words = Game::mounted(&tag).call(0x18, &[]);
    let info: CommonInfo = bytemuck::pod_read_unaligned(bytemuck::cast_slice(&words[2..18]));
    assert_eq!((words[1], info.last_write_date), (0, DateInfo { year: 2024, month: 11, day: 5 }));
    assert_eq!(
        (info.application_write_counter, info.model_number),
        (tag.application_write_counter.get(), tag.model.model_number.get())
    );
    assert_eq!((info.character_id, info.version, info.application_area_size), (tag.model.character_id, 0, 0xD8));
    assert_eq!(bytes_of(&info)[0x10..], [0; 0x30]);
}

#[test]
fn flush_replaces_the_file() {
    let folder = Folder::new("flush");
    let mut tag = sample();
    tag.write_counter = Be16::new(0xFFFF);
    let mut longer = tag.encrypt(test_keys()).unwrap().to_vec();
    longer.extend([0xEE; 32]);
    let path = folder.file(&longer);
    let mut game = Game::searching(test_keys);
    assert!(!game.nfc(|nfc, m| nfc.put_tag_file(m, &folder.0.join("missing"))));
    assert!(game.nfc(|nfc, m| nfc.put_tag_file(m, &path)));
    assert_eq!((game.code(9, &[]), game.code(7, &[]), game.code(9, &[])), (INVALID_OPERATION.0, 0, 0));
    let written = std::fs::read(&path).unwrap();
    let back = TagFile::decrypt(&written.try_into().unwrap(), test_keys()).unwrap();
    // The counter wraps, the date is today's, and the checksum of the settings was made anew.
    assert_eq!((back.write_counter.get(), back.settings.write_date), (0, AmiiboDate::new(2000, 1, 1)));
    assert_eq!(back.settings.crc_counter.get(), tag.settings.crc_counter.get() + 1);
    assert_eq!((back.owner_mii, back.application_area), (tag.owner_mii, tag.application_area));
    assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 1, "no temporary file stays");

    // A frame of Run-Ahead leaves the file alone and is given up.
    let before = std::fs::read(&path).unwrap();
    speculation::set_active(true);
    let code = game.code(9, &[]);
    speculation::set_active(false);
    assert!(code == 0 && speculation::take_abort() && std::fs::read(&path).unwrap() == before);

    // What cannot be written is an error, and what is there stays.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!((game.code(9, &[]), path.is_dir()), (OPERATION_FAILED.0, true));
}

#[test]
fn a_written_tag_is_found_again() {
    let mut game = Game::mounted(&blank());
    assert_eq!(game.create_area(3, 5, b"hello"), 0);
    let written = game.tag();
    assert_eq!((game.code(6, &[]), game.code(5, &[0]), game.code(7, &[]), game.code(0x13, &[3])), (0, 0, 0, 0));
    assert_eq!(game.read_area(5).1, b"hello");
    assert_eq!(written.write_counter.get(), blank().write_counter.get() + 1);
}

#[test]
fn a_state_has_the_tag() {
    let mut game = Game::mounted(&blank());
    assert_eq!((game.create_area(3, 5, b"hello"), game.code(0x13, &[3])), (0, 0));
    let state = game.save();
    assert_eq!(game.code(2, &[AMIIBO]), 0);
    let closed = game.save();
    game.load(&state).unwrap();
    assert_eq!((game.state(), game.read_area(5), game.call(0xF, &[])[2]), (5, (0, b"hello".to_vec()), 2));
    assert_eq!(game.save(), state);
    game.load(&closed).unwrap();
    assert_eq!((game.state(), game.code(7, &[])), (0, INVALID_OPERATION.0));

    // With a file, and damaged.
    let folder = Folder::new("state");
    let path = folder.file(bytes_of(&blank()));
    let mut game = Game::searching(test_keys);
    assert!(game.nfc(|nfc, m| nfc.put_tag_file(m, &path)));
    let state = game.save();
    game.nfc(|nfc, m| nfc.take_tag(m));
    game.load(&state).unwrap();
    assert_eq!((game.code(7, &[]), game.code(9, &[])), (0, 0));
    assert_ne!(std::fs::read(&path).unwrap(), bytes_of(&blank()));
    assert!(game.load(&state[..state.len() - 1]).is_err());
}
