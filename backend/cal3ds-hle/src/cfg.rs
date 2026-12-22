// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-cfg`: CFG system configuration.
//!
//! `cfg:u`, `cfg:s`, `cfg:i` and `cfg:nor`: the configuration save of the console.

use cal3ds_api::{KResult, State, StateError, StateReader, StateWriter};
use cal3ds_common::files::UserDirs;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::Request;
use cal3ds_net::artic::Client;
use std::sync::Arc;

/// The configuration save, `config` in the system save data 0x00010017.
pub struct Config {
    _private: (),
}

impl Config {
    pub fn open(dirs: &UserDirs) -> Self {
        todo!("svc-a-cfg")
    }
    /// `UpdateConfigNANDSavegame`.
    pub fn store(&self) -> KResult {
        todo!("svc-a-cfg")
    }
    pub fn username(&self) -> String {
        todo!("svc-a-cfg")
    }
    pub fn set_username(&mut self, name: &str) {
        todo!("svc-a-cfg")
    }
    /// Month and day.
    pub fn birthday(&self) -> (u8, u8) {
        todo!("svc-a-cfg")
    }
    pub fn set_birthday(&mut self, month: u8, day: u8) {
        todo!("svc-a-cfg")
    }
    pub fn language(&self) -> u8 {
        todo!("svc-a-cfg")
    }
    pub fn set_language(&mut self, language: u8) {
        todo!("svc-a-cfg")
    }
    pub fn sound_output(&self) -> u8 {
        todo!("svc-a-cfg")
    }
    pub fn set_sound_output(&mut self, mode: u8) {
        todo!("svc-a-cfg")
    }
    pub fn country(&self) -> u8 {
        todo!("svc-a-cfg")
    }
    pub fn set_country(&mut self, country: u8) {
        todo!("svc-a-cfg")
    }
    /// Random number and console id.
    pub fn console_id(&self) -> (u32, u64) {
        todo!("svc-a-cfg")
    }
    pub fn set_console_id(&mut self, random: u32, id: u64) {
        todo!("svc-a-cfg")
    }
    pub fn new_console_id() -> (u32, u64) {
        todo!("svc-a-cfg")
    }
    pub fn mac(&self) -> [u8; 6] {
        todo!("svc-a-cfg")
    }
    pub fn set_mac(&mut self, mac: [u8; 6]) {
        todo!("svc-a-cfg")
    }
    pub fn random_mac() -> [u8; 6] {
        todo!("svc-a-cfg")
    }
    pub fn setup_needed(&self) -> bool {
        todo!("svc-a-cfg")
    }
    pub fn set_setup_needed(&mut self, needed: bool) {
        todo!("svc-a-cfg")
    }
    /// Major and minor version of the agreement that was accepted.
    pub fn set_eula_version(&mut self, version: (u8, u8)) {
        todo!("svc-a-cfg")
    }
}

/// Whether the country code exists in the region.
pub fn is_valid_country(region: u32, country: u8) -> bool {
    todo!("svc-a-cfg")
}
/// What multiplayer rooms know this console by.
pub fn console_id_hash(config: &Config) -> String {
    todo!("svc-a-cfg")
}

pub struct Cfg {
    _private: (),
}
impl Module for Cfg {
    const NAME: &'static str = "CFG";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "cfg:u", kind: PortKind::Service, max_sessions: 23, commands: CFG_U },
        Port { name: "cfg:s", kind: PortKind::Service, max_sessions: 23, commands: CFG_S },
        Port { name: "cfg:i", kind: PortKind::Service, max_sessions: 23, commands: CFG_I },
        Port { name: "cfg:nor", kind: PortKind::Service, max_sessions: 23, commands: CFG_NOR },
    ];
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        todo!("svc-a-cfg")
    }
}
impl State for Cfg {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("svc-a-cfg")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("svc-a-cfg")
    }
}
/// What the settings screen and other services ask for. The Android side opens the configuration without a
/// machine, so it lives in [`Config`].
impl Cfg {
    pub fn config(&mut self) -> &mut Config {
        todo!("svc-a-cfg")
    }
    pub fn use_artic_client(&mut self, client: Arc<Client>) {
        todo!("svc-a-cfg")
    }
    /// The region the running title sees, which the automatic setting takes from the title.
    pub fn region(&mut self, m: &Machine) -> u32 {
        todo!("svc-a-cfg")
    }
}

static CFG_U: &[Command<Cfg>] = &[
    Command { id: 0x0001, name: "GetConfig", run: Some(Cfg::get_config) },
    Command { id: 0x0002, name: "GetRegion", run: Some(Cfg::get_region) },
    Command { id: 0x0003, name: "GetTransferableId", run: Some(Cfg::get_transferable_id) },
    Command { id: 0x0004, name: "IsCoppacsSupported", run: Some(Cfg::is_coppacs_supported) },
    Command { id: 0x0005, name: "GetSystemModel", run: Some(Cfg::get_system_model) },
    Command { id: 0x0006, name: "GetModelNintendo2DS", run: Some(Cfg::get_model_nintendo2_ds) },
    Command { id: 0x0007, name: "WriteToFirstByteCfgSavegame", run: None },
    Command { id: 0x0008, name: "TranslateCountryInfo", run: Some(Cfg::translate_country_info) },
    Command { id: 0x0009, name: "GetCountryCodeString", run: Some(Cfg::get_country_code_string) },
    Command { id: 0x000A, name: "GetCountryCodeID", run: Some(Cfg::get_country_code_id) },
    Command { id: 0x000B, name: "IsFangateSupported", run: None },
];

static CFG_S: &[Command<Cfg>] = &[
    Command { id: 0x0001, name: "GetConfig", run: Some(Cfg::get_config) },
    Command { id: 0x0002, name: "GetRegion", run: Some(Cfg::get_region) },
    Command { id: 0x0003, name: "GetTransferableId", run: Some(Cfg::get_transferable_id) },
    Command { id: 0x0004, name: "IsCoppacsSupported", run: Some(Cfg::is_coppacs_supported) },
    Command { id: 0x0005, name: "GetSystemModel", run: Some(Cfg::get_system_model) },
    Command { id: 0x0006, name: "GetModelNintendo2DS", run: Some(Cfg::get_model_nintendo2_ds) },
    Command { id: 0x0007, name: "WriteToFirstByteCfgSavegame", run: None },
    Command { id: 0x0008, name: "TranslateCountryInfo", run: Some(Cfg::translate_country_info) },
    Command { id: 0x0009, name: "GetCountryCodeString", run: Some(Cfg::get_country_code_string) },
    Command { id: 0x000A, name: "GetCountryCodeID", run: Some(Cfg::get_country_code_id) },
    Command { id: 0x000B, name: "IsFangateSupported", run: None },
    Command { id: 0x0401, name: "GetSystemConfig", run: Some(Cfg::get_system_config) },
    Command { id: 0x0402, name: "SetSystemConfig", run: Some(Cfg::set_system_config) },
    Command { id: 0x0403, name: "UpdateConfigNANDSavegame", run: Some(Cfg::update_config_nand_savegame) },
    Command { id: 0x0404, name: "GetLocalFriendCodeSeedData", run: Some(Cfg::get_local_friend_code_seed_data) },
    Command { id: 0x0405, name: "GetLocalFriendCodeSeed", run: Some(Cfg::get_local_friend_code_seed) },
    Command { id: 0x0406, name: "GetRegion", run: Some(Cfg::get_region) },
    Command { id: 0x0407, name: "SecureInfoGetByte101", run: Some(Cfg::secure_info_get_byte101) },
    Command { id: 0x0408, name: "SecureInfoGetSerialNo", run: Some(Cfg::secure_info_get_serial_no) },
    Command { id: 0x0409, name: "UpdateConfigBlk00040003", run: None },
    Command { id: 0x040D, name: "SetUUIDClockSequence", run: Some(Cfg::set_uuid_clock_sequence) },
    Command { id: 0x040E, name: "GetUUIDClockSequence", run: Some(Cfg::get_uuid_clock_sequence) },
];

static CFG_I: &[Command<Cfg>] = &[
    Command { id: 0x0001, name: "GetConfig", run: Some(Cfg::get_config) },
    Command { id: 0x0002, name: "GetRegion", run: Some(Cfg::get_region) },
    Command { id: 0x0003, name: "GetTransferableId", run: Some(Cfg::get_transferable_id) },
    Command { id: 0x0004, name: "IsCoppacsSupported", run: Some(Cfg::is_coppacs_supported) },
    Command { id: 0x0005, name: "GetSystemModel", run: Some(Cfg::get_system_model) },
    Command { id: 0x0006, name: "GetModelNintendo2DS", run: Some(Cfg::get_model_nintendo2_ds) },
    Command { id: 0x0007, name: "WriteToFirstByteCfgSavegame", run: None },
    Command { id: 0x0008, name: "TranslateCountryInfo", run: Some(Cfg::translate_country_info) },
    Command { id: 0x0009, name: "GetCountryCodeString", run: Some(Cfg::get_country_code_string) },
    Command { id: 0x000A, name: "GetCountryCodeID", run: Some(Cfg::get_country_code_id) },
    Command { id: 0x000B, name: "IsFangateSupported", run: None },
    Command { id: 0x0401, name: "GetSystemConfig", run: Some(Cfg::get_system_config) },
    Command { id: 0x0402, name: "SetSystemConfig", run: Some(Cfg::set_system_config) },
    Command { id: 0x0403, name: "UpdateConfigNANDSavegame", run: Some(Cfg::update_config_nand_savegame) },
    Command { id: 0x0404, name: "GetLocalFriendCodeSeedData", run: Some(Cfg::get_local_friend_code_seed_data) },
    Command { id: 0x0405, name: "GetLocalFriendCodeSeed", run: Some(Cfg::get_local_friend_code_seed) },
    Command { id: 0x0406, name: "GetRegion", run: Some(Cfg::get_region) },
    Command { id: 0x0407, name: "SecureInfoGetByte101", run: Some(Cfg::secure_info_get_byte101) },
    Command { id: 0x0408, name: "SecureInfoGetSerialNo", run: Some(Cfg::secure_info_get_serial_no) },
    Command { id: 0x0409, name: "UpdateConfigBlk00040003", run: None },
    Command { id: 0x0801, name: "GetSystemConfig", run: Some(Cfg::get_system_config) },
    Command { id: 0x0802, name: "SetSystemConfig", run: Some(Cfg::set_system_config) },
    Command { id: 0x0803, name: "UpdateConfigNANDSavegame", run: Some(Cfg::update_config_nand_savegame) },
    Command { id: 0x0804, name: "CreateConfigInfoBlk", run: None },
    Command { id: 0x0805, name: "DeleteConfigNANDSavefile", run: None },
    Command { id: 0x0806, name: "FormatConfig", run: Some(Cfg::format_config) },
    Command { id: 0x0808, name: "UpdateConfigBlk1", run: None },
    Command { id: 0x0809, name: "UpdateConfigBlk2", run: None },
    Command { id: 0x080A, name: "UpdateConfigBlk3", run: None },
    Command { id: 0x080B, name: "SetGetLocalFriendCodeSeedData", run: None },
    Command { id: 0x080C, name: "SetLocalFriendCodeSeedSignature", run: None },
    Command { id: 0x080D, name: "DeleteCreateNANDLocalFriendCodeSeed", run: None },
    Command { id: 0x080E, name: "VerifySigLocalFriendCodeSeed", run: None },
    Command { id: 0x080F, name: "GetLocalFriendCodeSeedData", run: None },
    Command { id: 0x0810, name: "GetLocalFriendCodeSeed", run: None },
    Command { id: 0x0811, name: "SetSecureInfo", run: None },
    Command { id: 0x0812, name: "DeleteCreateNANDSecureInfo", run: None },
    Command { id: 0x0813, name: "VerifySigSecureInfo", run: None },
    Command { id: 0x0814, name: "SecureInfoGetData", run: None },
    Command { id: 0x0815, name: "SecureInfoGetSignature", run: None },
    Command { id: 0x0816, name: "GetRegion", run: Some(Cfg::get_region) },
    Command { id: 0x0817, name: "SecureInfoGetByte101", run: Some(Cfg::secure_info_get_byte101) },
    Command { id: 0x0818, name: "SecureInfoGetSerialNo", run: None },
];

static CFG_NOR: &[Command<Cfg>] = &[
    Command { id: 0x0001, name: "Initialize", run: None },
    Command { id: 0x0002, name: "Shutdown", run: None },
    Command { id: 0x0005, name: "ReadData", run: None },
    Command { id: 0x0006, name: "WriteData", run: None },
];

// Handlers of the tables above.
impl Cfg {
    fn get_config(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_region(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_transferable_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn is_coppacs_supported(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_system_model(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_model_nintendo2_ds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn translate_country_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_country_code_string(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_country_code_id(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_system_config(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn set_system_config(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn update_config_nand_savegame(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_local_friend_code_seed_data(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_local_friend_code_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn secure_info_get_byte101(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn secure_info_get_serial_no(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn set_uuid_clock_sequence(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn get_uuid_clock_sequence(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
    fn format_config(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        todo!("svc-a-cfg")
    }
}
