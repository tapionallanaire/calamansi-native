// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cfg/cfg.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-cfg`: CFG system configuration.
//!
//! The configuration as files: the save data, `mcu.dat` for what a console keeps in its MCU, and `mac.txt`.

use super::tables::{DEFAULT_BLOCKS, DEFAULT_EULA_VERSION, DEFAULT_STATES, DefaultBlock, access, block, default_block};
use bytemuck::{Pod, Zeroable};
use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, code_of};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_common::math::{copy_utf16, utf16_until_nul};
use cal3ds_fs::archive::{Archive, FormatInfo, Mode};
use cal3ds_fs::unique::{UniqueData, UniqueFile};
use cal3ds_fs::{errors, system_save};
use cal3ds_net::artic::{Client, Request};
use sha2::{Digest, Sha256};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

const fn error(description: ErrorDescription) -> ResultCode {
    ResultCode::new(description as u32, ErrorModule::Config, ErrorSummary::WrongArgument, ErrorLevel::Permanent)
}
/// 0xD90103FA
pub(super) const NOT_FOUND: ResultCode = error(ErrorDescription::NotFound);
/// 0xD90103EA
pub(super) const NOT_AUTHORIZED: ResultCode = error(ErrorDescription::NotAuthorized);
/// 0xD90103EC
pub(super) const INVALID_SIZE: ResultCode = error(ErrorDescription::InvalidSize);

/// `Config::console_id` of `engine/core`: what native play is until the player asks for another console number.
pub const DEFAULT_CONSOLE_ID: u64 = 0x5A4B_0000_0000_0001;

pub(super) const FILE_SIZE: usize = 0x8000;
const FILE: &str = "/config";
/// Behind the header, which is as long as this. The same on every console.
const DATA_START: u16 = 0x455C;
const MAX_ENTRIES: usize = 1479;
const ENTRIES_START: usize = 4;

/// An entry of the header. The file starts with the number of entries and [`DATA_START`], and after the entries come
/// four bytes that are 0.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Entry {
    id: u32,
    /// Where the data is in the file, or the data itself if it has 4 bytes at most.
    offset_or_data: u32,
    size: u16,
    access: u16,
}
const _: () = assert!(ENTRIES_START + MAX_ENTRIES * size_of::<Entry>() + 4 == DATA_START as usize);

const MCU_MAGIC: u32 = u32::from_le_bytes(*b"MCUD");
const MCU_VERSION: u32 = 1;
/// `MCUData`. Stays as it is, or what the user has is lost.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct McuData {
    magic: u32,
    version: u32,
    reserved: [u32; 2],
    clock_sequence: u32,
    padding: u32,
}

/// The configuration save, `config` in the system save data 0x00010017.
///
/// Changes are in memory until [`store`](Self::store), except for the address and the clock sequence, which have files of
/// their own.
pub struct Config {
    dirs: UserDirs,
    archive: Option<Box<dyn Archive>>,
    /// The whole file.
    pub(super) data: Vec<u8>,
    /// What came of loading it. After an error every access to a block gives that.
    pub(super) loaded: ResultCode,
    clock_sequence: u32,
    pub(super) mac: [u8; 6],
    pub(super) artic: Option<Arc<Client>>,
}

impl Config {
    /// Makes the files that are missing.
    pub fn open(dirs: &UserDirs) -> Self {
        let mut config = Self {
            dirs: dirs.clone(),
            archive: None,
            data: vec![0; FILE_SIZE],
            loaded: ResultCode::SUCCESS,
            clock_sequence: 0,
            mac: [0; 6],
            artic: None,
        };
        config.loaded = code_of(&config.load());
        config.load_mcu_data();
        config.load_mac();
        // So that users never get a prompt to accept the agreement.
        if config.eula_version() != DEFAULT_EULA_VERSION {
            log::info!(target: "Service.CFG", "Updating accepted EULA version to {DEFAULT_EULA_VERSION:?}");
            config.set_eula_version(DEFAULT_EULA_VERSION);
            let _ = config.store();
        }
        config
    }
    fn load(&mut self) -> KResult {
        let factory = system_save::factory(&self.dirs);
        let path = system_save::binary_path(0, 0x0001_0017);
        let archive = match factory.open(&path, 0) {
            Err(errors::NOT_FOUND) => {
                factory.format(&path, &FormatInfo::default(), 0, (0, 0))?;
                factory.open(&path, 0)
            }
            other => other,
        };
        let archive = archive.inspect_err(|_| {
            log::error!(target: "Service.CFG", "Could not open the CFG SystemSaveData archive!");
        })?;
        let file = archive.open_file(&FILE.into(), Mode::READ_ONLY, 0);
        self.archive = Some(archive);
        if let Ok(file) = file {
            file.read(0, &mut self.data)?;
            // The C++ uses any file and writes over its own header, or out of bounds, if this one is damaged.
            if self.half_word(2) == DATA_START && self.entry_count() <= MAX_ENTRIES {
                return Ok(());
            }
            log::error!(target: "Service.CFG", "The configuration is damaged, making a new one");
        }
        self.format()
    }
    /// `UpdateConfigNANDSavegame`.
    pub fn store(&self) -> KResult {
        self.check_loaded()?;
        let mut mode = Mode(0);
        mode.set_write(1);
        mode.set_create(1);
        // The C++ ends the program if the file cannot be opened.
        let file = self.archive()?.open_file(&FILE.into(), mode, 0)?;
        // As in the C++, the program does not hear of a full disk. The log has it.
        let _ = file.write(0, &self.data, true, false);
        Ok(())
    }
    /// A new configuration. Its console is the one that native play is.
    pub fn format(&mut self) -> KResult {
        self.check_loaded()?;
        match self.archive()?.delete_file(&FILE.into()) {
            Ok(()) | Err(errors::FILE_NOT_FOUND) => {}
            error => return error,
        }
        self.data.fill(0);
        self.data[2..4].copy_from_slice(&DATA_START.to_le_bytes());
        for block in DEFAULT_BLOCKS {
            self.create_block(block)?;
        }
        self.set_console_id(0, DEFAULT_CONSOLE_ID);
        self.store()
    }

    fn check_loaded(&self) -> KResult {
        if self.loaded.is_error() { Err(self.loaded) } else { Ok(()) }
    }
    fn archive(&self) -> KResult<&dyn Archive> {
        self.archive.as_deref().ok_or(errors::NOT_FOUND)
    }
    fn half_word(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.data[at], self.data[at + 1]])
    }
    fn entry_count(&self) -> usize {
        self.half_word(0).into()
    }
    fn entry_place(index: usize) -> Range<usize> {
        let start = ENTRIES_START + index * size_of::<Entry>();
        start..start + size_of::<Entry>()
    }
    fn entry(&self, index: usize) -> Entry {
        bytemuck::pod_read_unaligned(&self.data[Self::entry_place(index)])
    }
    /// Looks at unused entries too, as the C++ does. They have the id 0, so that block is refused and not missing.
    fn find(&self, id: u32) -> Option<usize> {
        (0..MAX_ENTRIES).find(|index| self.entry(*index).id == id)
    }
    /// Where the data of an entry is in the file, for somebody who may use it and knows its size.
    fn place(&self, index: usize, size: usize, access: u16) -> KResult<Range<usize>> {
        let entry = self.entry(index);
        if entry.access & access == 0 {
            log::error!(target: "Service.CFG", "Invalid access flag {access:X} for config block {:#X} with size {size}", entry.id);
            return Err(NOT_AUTHORIZED);
        }
        if usize::from(entry.size) != size {
            log::error!(target: "Service.CFG", "Invalid size {size} for config block {:#X} with flags {access}", entry.id);
            return Err(INVALID_SIZE);
        }
        let start = if size <= 4 { Self::entry_place(index).start + 4 } else { entry.offset_or_data as usize };
        let place = start..start + size;
        if place.end > FILE_SIZE {
            log::error!(target: "Service.CFG", "Config block {:#X} is outside of the file", entry.id);
            return Err(ResultCode::UNKNOWN);
        }
        Ok(place)
    }
    /// [`place`](Self::place) of a block that is made if it is missing and has a default.
    fn block(&mut self, id: u32, size: usize, access: u16) -> KResult<Range<usize>> {
        self.check_loaded()?;
        let index = match self.find(id) {
            Some(index) => index,
            None => {
                let Some(default) = default_block(id) else {
                    log::error!(target: "Service.CFG", "Config block {id:#X} with flags {access} and size {size} was not found, and no default exists.");
                    return Err(NOT_FOUND);
                };
                log::warn!(target: "Service.CFG", "Config block {id:#X} with flags {access} and size {size} was not found, creating from defaults.");
                let index = self.create_block(default)?;
                self.store()?;
                index
            }
        };
        self.place(index, size, access)
    }
    /// In memory. Returns the index of the entry.
    fn create_block(&mut self, block: &DefaultBlock) -> KResult<usize> {
        let index = self.entry_count();
        let size = block.data.len();
        if index >= MAX_ENTRIES {
            return Err(ResultCode::UNKNOWN); // TODO of the C++: find the right error code.
        }
        let mut entry = Entry { id: block.id, offset_or_data: 0, size: size as u16, access: block.access };
        if size <= 4 {
            bytemuck::bytes_of_mut(&mut entry.offset_or_data)[..size].copy_from_slice(block.data);
        } else {
            // The C++ goes behind the last block that has data outside of the header. That is this one, unless the
            // blocks of a console are not in order.
            let outside = (0..index).map(|index| self.entry(index)).filter(|entry| entry.size > 4);
            let end = outside.map(|entry| entry.offset_or_data as usize + usize::from(entry.size)).max();
            let start = end.unwrap_or(self.half_word(2).into());
            let Some(place) = self.data.get_mut(start..start + size) else {
                log::error!(target: "Service.CFG", "No room for config block {:#X}", block.id);
                return Err(ResultCode::UNKNOWN);
            };
            place.copy_from_slice(block.data);
            entry.offset_or_data = start as u32;
        }
        self.data[Self::entry_place(index)].copy_from_slice(bytemuck::bytes_of(&entry));
        self.data[..2].copy_from_slice(&(index as u16 + 1).to_le_bytes());
        Ok(index)
    }

    /// `GetConfigBlock`.
    pub fn get_block(&mut self, id: u32, size: usize, access: u16) -> KResult<Vec<u8>> {
        self.check_loaded()?;
        if let Some(client) = self.artic_for(id, access) {
            return ask_console(client, id, size);
        }
        let place = self.block(id, size, access)?;
        Ok(self.data[place].to_vec())
    }
    /// `SetConfigBlock`.
    pub fn set_block(&mut self, id: u32, access: u16, data: &[u8]) -> KResult {
        let place = self.block(id, data.len(), access)?;
        self.data[place].copy_from_slice(data);
        Ok(())
    }
    /// The console id of a program that an Artic server holds is that of its console.
    fn artic_for(&self, id: u32, access: u16) -> Option<&Client> {
        self.artic.as_deref().filter(|_| id == block::CONSOLE_ID_2 && access & access::USER_READ != 0)
    }

    /// Of a block that has a default, which is what a missing one gives. Zeroes after an error.
    fn read<T: Pod>(&self, id: u32) -> T {
        let place = || {
            self.check_loaded()?;
            self.find(id)
                .map(|index| self.place(index, size_of::<T>(), own_access(id, access::SYSTEM_READ)))
                .transpose()
        };
        match place() {
            Ok(Some(place)) => bytemuck::pod_read_unaligned(&self.data[place]),
            Ok(None) => default_block(id).map_or_else(T::zeroed, |block| bytemuck::pod_read_unaligned(block.data)),
            Err(_) => T::zeroed(),
        }
    }
    /// The settings screen does not hear of an error, only the log.
    fn write<T: Pod>(&mut self, id: u32, value: T) {
        let _ = self.set_block(id, own_access(id, access::SYSTEM_WRITE), bytemuck::bytes_of(&value));
    }

    pub fn username(&self) -> String {
        // Ten characters, without a terminator if all are used.
        utf16_until_nul(&self.read::<[u16; 14]>(block::USERNAME)[..10])
    }
    /// Cut after ten characters of UTF-16.
    pub fn set_username(&mut self, name: &str) {
        let mut units = [0; 14];
        copy_utf16(&mut units[..11], name);
        self.write(block::USERNAME, units);
    }
    /// Month and day.
    pub fn birthday(&self) -> (u8, u8) {
        let [month, day] = self.read(block::BIRTHDAY);
        (month, day)
    }
    pub fn set_birthday(&mut self, month: u8, day: u8) {
        self.write(block::BIRTHDAY, [month, day]);
    }
    /// What is stored. `Cfg::language` is what fits the region of the running title.
    pub fn language(&self) -> u8 {
        self.read(block::LANGUAGE)
    }
    pub fn set_language(&mut self, language: u8) {
        self.write(block::LANGUAGE, language);
    }
    /// 0 mono, 1 stereo, 2 surround.
    pub fn sound_output(&self) -> u8 {
        self.read(block::SOUND_OUTPUT)
    }
    pub fn set_sound_output(&mut self, mode: u8) {
        self.write(block::SOUND_OUTPUT, mode);
    }
    pub fn country(&self) -> u8 {
        self.read::<[u8; 4]>(block::COUNTRY)[3]
    }
    /// Also sets the state to the usual one there.
    pub fn set_country(&mut self, country: u8) {
        let state = DEFAULT_STATES.get(usize::from(country)).copied().unwrap_or(0);
        self.set_country_and_state(country, state);
    }
    pub fn state(&self) -> u8 {
        self.read::<[u8; 4]>(block::COUNTRY)[2]
    }
    pub fn set_country_and_state(&mut self, country: u8, state: u8) {
        self.write(block::COUNTRY, [0, 0, state, country]);
    }
    /// Random number and console id. The id is the one of the console that an Artic server runs on, if there is one.
    pub fn console_id(&self) -> (u32, u64) {
        let id = match self.artic_for(block::CONSOLE_ID_2, access::GLOBAL) {
            Some(client) => ask_console(client, block::CONSOLE_ID_2, 8)
                .map_or(0, |id| u64::from_le_bytes(id.try_into().unwrap_or_default())),
            None => self.read(block::CONSOLE_ID_2),
        };
        (self.read(block::CONSOLE_ID_3), id)
    }
    pub fn set_console_id(&mut self, random: u32, id: u64) {
        self.write(block::CONSOLE_ID_1, id);
        self.write(block::CONSOLE_ID_2, id);
        self.write(block::CONSOLE_ID_3, random);
    }
    /// For a console without a friend code seed. [`generate_console_id`](Self::generate_console_id) knows if there is one.
    pub fn new_console_id() -> (u32, u64) {
        console_id_of(u64::from_le_bytes(random()))
    }
    /// A new random number, and the id that it makes with the user's friend code seed or, without one, with a random one.
    pub fn generate_console_id(&self) -> (u32, u64) {
        self.console_files().friend_code_seed.map_or_else(Self::new_console_id, console_id_of)
    }
    /// The major and minor version of the agreement that was accepted.
    pub fn eula_version(&self) -> (u8, u8) {
        let [minor, major, ..] = self.read::<[u8; 4]>(block::EULA_VERSION);
        (major, minor)
    }
    /// Major and minor version of the agreement that was accepted.
    pub fn set_eula_version(&mut self, (major, minor): (u8, u8)) {
        self.write(block::EULA_VERSION, [minor, major, 0, 0]);
    }
    /// Whether the first setup of the console is still to be done.
    pub fn setup_needed(&self) -> bool {
        self.read::<u32>(block::SETUP_REQUIRED) & 0xFFFF == 0
    }
    pub fn set_setup_needed(&mut self, needed: bool) {
        self.write(block::SETUP_REQUIRED, u32::from(!needed));
    }

    /// SecureInfo and friend code seed of the user's console. They are looked up each time, so that files that were just
    /// installed count. Only few programs ask.
    pub(super) fn console_files(&self) -> UniqueData {
        let none = UniqueData::default();
        let is_there = |which| none.status(&self.dirs, which) as i32 >= 0;
        // Loading sets the console for the whole process, so it is not done for nothing.
        if is_there(UniqueFile::SecureInfo) || is_there(UniqueFile::LocalFriendCodeSeed) {
            return UniqueData::load(&self.dirs);
        }
        none
    }
    /// The region in the SecureInfo of the user's console.
    pub fn console_region(&self) -> Option<u8> {
        self.console_files().region
    }

    pub fn clock_sequence(&self) -> u16 {
        self.clock_sequence as u16
    }
    pub fn set_clock_sequence(&mut self, sequence: u16) {
        self.clock_sequence = sequence.into();
        self.save_mcu_data();
    }
    fn mcu_path(&self) -> PathBuf {
        self.dirs.path(UserPath::SysData).join("mcu.dat")
    }
    fn load_mcu_data(&mut self) {
        let file = files::read(&self.mcu_path()).unwrap_or_default();
        let data = file.get(..size_of::<McuData>()).map(bytemuck::pod_read_unaligned::<McuData>);
        match data.filter(|data| data.magic == MCU_MAGIC && data.version == MCU_VERSION) {
            Some(data) => self.clock_sequence = data.clock_sequence,
            None => self.save_mcu_data(),
        }
    }
    fn save_mcu_data(&self) {
        let data = McuData {
            magic: MCU_MAGIC,
            version: MCU_VERSION,
            clock_sequence: self.clock_sequence,
            ..McuData::zeroed()
        };
        if let Err(error) = files::write_atomic(&self.mcu_path(), bytemuck::bytes_of(&data)) {
            log::error!(target: "Service.CFG", "Cannot write the MCU data: {error}");
        }
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }
    /// Stores it as well.
    pub fn set_mac(&mut self, mac: [u8; 6]) {
        self.mac = mac;
        if let Err(error) = files::write_atomic(&self.mac_path(), mac_text(mac).as_bytes()) {
            log::error!(target: "Service.CFG", "Cannot write the mac address file: {error}");
        }
    }
    /// From the ranges of Nintendo.
    pub fn random_mac() -> [u8; 6] {
        const VENDORS: [[u8; 3]; 16] = [
            [0x18, 0x2A, 0x7B],
            [0x2C, 0x10, 0xC1],
            [0x34, 0x2F, 0xBD],
            [0x34, 0xAF, 0x2C],
            [0x40, 0xD2, 0x8A],
            [0x40, 0xF4, 0x07],
            [0x48, 0xA5, 0xE7],
            [0x58, 0x2F, 0x40],
            [0x68, 0xBD, 0x13],
            [0x58, 0xBD, 0xA3],
            [0x5C, 0x52, 0x1E],
            [0x60, 0x6B, 0xFF],
            [0x64, 0xB5, 0xC6],
            [0x78, 0xA2, 0xA0],
            [0x7C, 0xBB, 0x8A],
            [0x8C, 0xCD, 0xE8],
        ];
        let [vendor, d, e, f] = random();
        let [a, b, c] = VENDORS[usize::from(vendor % 16)];
        [a, b, c, d, e, f]
    }
    fn mac_path(&self) -> PathBuf {
        self.dirs.path(UserPath::SysData).join("mac.txt")
    }
    fn load_mac(&mut self) {
        match files::read(&self.mac_path()).ok().map(|text| parse_mac(&text)) {
            Some(Some(mac)) => self.mac = mac,
            found => {
                let problem = if found.is_some() { "Invalid saved" } else { "No saved" };
                log::info!(target: "Service.CFG", "{problem} MAC address, generating a new one");
                self.set_mac(Self::random_mac());
            }
        }
    }
}

/// What the emulator itself asks for when it reads or writes a block. One of the bits is enough, so console ids and
/// agreement can be read and set whatever a console's file allows.
fn own_access(id: u32, usual: u16) -> u16 {
    match id {
        block::CONSOLE_ID_1 | block::CONSOLE_ID_2 | block::CONSOLE_ID_3 | block::EULA_VERSION => access::GLOBAL,
        block::SETUP_REQUIRED => access::SYSTEM,
        _ => usual,
    }
}

/// As users see it and as it is in the file.
pub fn mac_text(mac: [u8; 6]) -> String {
    mac.map(|byte| format!("{byte:02X}")).join(":")
}
/// Only what [`mac_text`] makes.
fn parse_mac(text: &[u8]) -> Option<[u8; 6]> {
    let text = std::str::from_utf8(text).ok()?;
    let bytes: Result<Vec<u8>, _> = text.split(':').map(|part| u8::from_str_radix(part, 16)).collect();
    let mac = bytes.ok()?.try_into().ok()?;
    (mac_text(mac) == text).then_some(mac)
}

/// What multiplayer rooms know this console by. A room takes no two of the same, and the console number is
/// [`DEFAULT_CONSOLE_ID`] for most players, so the MAC address, which is random, is in it too.
pub fn console_id_hash(config: &Config) -> String {
    let (_, id) = config.console_id();
    Sha256::new()
        .chain_update(id.to_le_bytes())
        .chain_update(config.mac())
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn console_id_of(friend_code_seed: u64) -> (u32, u64) {
    let random = u16::from_le_bytes(random());
    (random.into(), friend_code_seed & 0x3_FFFF_FFFF | u64::from(random) << 48)
}
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    bytes
}

/// A block of the console that runs the Artic server. What it leaves out is 0.
fn ask_console(client: &Client, id: u32, size: usize) -> KResult<Vec<u8>> {
    let request = Request::new("CFGU_GetConfigInfoBlk2").i32(id as i32).i32(size as i32);
    let response = client.send(request).ok_or(ResultCode::UNKNOWN)?;
    let result = ResultCode(response.result as u32);
    if result.is_error() {
        return Err(result);
    }
    let mut data = response.buffer(0).filter(|data| data.len() <= size).ok_or(ResultCode::UNKNOWN)?.to_vec();
    data.resize(size, 0);
    Ok(data)
}
