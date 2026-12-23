// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/cfg. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-cfg`: CFG system configuration.
//!
//! `cfg:u`, `cfg:s`, `cfg:i` and `cfg:nor`: the configuration save of the console.

mod config;
mod tables;
#[cfg(test)]
mod tests;

pub use config::{Config, DEFAULT_CONSOLE_ID, console_id_hash, mac_text};
pub use tables::{access, block, is_valid_country, model};

use cal3ds_api::settings::REGION_AUTO;
use cal3ds_api::{
    ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateMode,
    StateReader, StateWriter, code_of,
};
use cal3ds_common::settings::{Hack, with_hack};
use cal3ds_fs::unique::UniqueData;
use cal3ds_kernel::Machine;
use cal3ds_kernel::framework::{Command, Module, Port, PortKind, RunAheadPolicy};
use cal3ds_kernel::ipc::{MappedBuffer, Request};
use cal3ds_kernel::process::{CodeSet, Process};
use cal3ds_net::artic::Client;
use config::{FILE_SIZE, INVALID_SIZE, NOT_FOUND};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// 0xD8A103FA: the user has no files of a console. That does not happen on one.
const NO_CONSOLE_FILES: ResultCode = ResultCode::new(
    ErrorDescription::NotFound as u32,
    ErrorModule::Config,
    ErrorSummary::InvalidState,
    ErrorLevel::Permanent,
);

/// `CONSOLE_HASH` of `engine/core`: what native play answers to `GetTransferableId`, whatever the salt and the console
/// number. Games tie their saves to it, and players have such saves, so it can be nothing else.
pub const CONSOLE_HASH: u64 = 0x0000_5255_3341_5A55;

/// `AppLoader::preferred_regions` of the running title. Who starts a title puts it into `Machine::ext` once the loader is
/// chosen; without it the title counts as not running yet, and the region is still open.
#[derive(Clone, Debug, Default)]
pub struct PreferredRegions(pub Vec<u32>);

pub struct Cfg {
    config: Config,
    /// The region of the title if the setting is automatic. 0, Japan, if it has none.
    preferred_region: u32,
    preferred_region_chosen: bool,
}
impl Module for Cfg {
    const NAME: &'static str = "CFG";
    const PORTS: &'static [Port<Self>] = &[
        Port { name: "cfg:u", kind: PortKind::Service, max_sessions: 23, commands: CFG_U },
        Port { name: "cfg:s", kind: PortKind::Service, max_sessions: 23, commands: CFG_S },
        Port { name: "cfg:i", kind: PortKind::Service, max_sessions: 23, commands: CFG_I },
        Port { name: "cfg:nor", kind: PortKind::Service, max_sessions: 23, commands: CFG_NOR },
    ];
    /// A checkpoint leaves out the blocks, and `load` leaves them alone, so there is nothing to do in `loaded`.
    const RUN_AHEAD: RunAheadPolicy = RunAheadPolicy { always_active: false, keeps_host_state: true };

    fn create(m: &mut Machine) -> Self {
        Self { config: Config::open(&m.dirs), preferred_region: 0, preferred_region_chosen: false }
    }
}
impl State for Cfg {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"CFG ", 1, |w| {
            if w.mode() == StateMode::SaveState {
                w.bytes(&self.config.data);
            }
            w.pod(&self.config.mac);
            w.pod(&self.config.loaded);
            w.pod(&self.preferred_region);
            w.flag(self.preferred_region_chosen);
        });
    }
    /// In memory only: the files stay as they are.
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"CFG ", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            if r.mode() == StateMode::SaveState {
                self.config.data.copy_from_slice(r.bytes(FILE_SIZE)?);
            }
            self.config.mac = r.pod()?;
            self.config.loaded = r.pod()?;
            self.preferred_region = r.pod()?;
            self.preferred_region_chosen = r.flag()?;
            Ok(())
        })
    }
}
/// What the settings screen and other services ask for. The Android side opens the configuration without a
/// machine, so it lives in [`Config`].
impl Cfg {
    pub fn config(&mut self) -> &mut Config {
        &mut self.config
    }
    pub fn use_artic_client(&mut self, client: Arc<Client>) {
        self.config.artic = Some(client);
    }
    /// The region the running title sees, which the automatic setting takes from the title.
    pub fn region(&mut self, m: &Machine) -> u32 {
        if m.settings.region_value != REGION_AUTO {
            return m.settings.region_value as u32;
        }
        self.choose_region(m);
        self.preferred_region
    }
    /// The region of the user's console, or [`region`](Self::region) without its files (`GetRegionValue(true)`).
    pub fn region_of_console(&mut self, m: &Machine) -> u32 {
        self.config.console_region().map_or_else(|| self.region(m), u32::from)
    }
    /// The language of the console, which is one of the title's region if the region is automatic.
    pub fn language(&mut self, m: &Machine) -> u8 {
        if m.settings.region_value == REGION_AUTO {
            self.choose_region(m);
        }
        self.config.language()
    }

    /// `UpdatePreferredRegionCode`: once per title. A language that the title's regions do not have is replaced, in memory.
    fn choose_region(&mut self, m: &Machine) {
        if self.preferred_region_chosen {
            return;
        }
        let Some(PreferredRegions(regions)) = m.ext.get() else { return };
        self.preferred_region_chosen = true;
        let Some(first) = regions.first() else { return };
        let language = self.config.language();
        let fitting = regions.iter().find(|region| tables::languages_of(**region).contains(&language));
        self.preferred_region = *fitting.unwrap_or(first);
        log::info!(target: "Service.CFG", "Preferred region code set to {}", self.preferred_region);
        if fitting.is_none()
            && let Some(usual) = tables::languages_of(*first).first()
        {
            log::warn!(target: "Service.CFG", "System language {language} does not fit the region. Adjusted to {usual}");
            self.config.set_language(*usual);
        }
    }
    /// For a program: some of the system's want the region of the user's console.
    fn region_for(&mut self, m: &Machine, r: &Request) -> u8 {
        let process = m.kernel.get::<Process>(r.process);
        let code = process.and_then(|process| m.kernel.get::<CodeSet>(process.code_set.id()));
        let title = code.map_or(0, |code| code.program_id);
        let of_console = with_hack(Hack::RegionFromSecure, title, false);
        (if of_console { self.region_of_console(m) } else { self.region(m) }) as u8
    }
    /// SecureInfo and friend code seed. An error unless both are there.
    fn console_files(&self) -> KResult<(UniqueData, u64)> {
        let files = self.config.console_files();
        let seed = files.friend_code_seed.filter(|_| files.region.is_some()).ok_or(NO_CONSOLE_FILES)?;
        Ok((files, seed))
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

/// The C++ ends the program if the buffer is smaller than the command says.
fn check_size(buffer: &MappedBuffer, size: u32) -> KResult {
    if size > buffer.len() {
        log::error!(target: "Service.CFG", "{size:#X} bytes for a buffer of {:#X}", buffer.len());
        return Err(INVALID_SIZE);
    }
    Ok(())
}

// Handlers of the tables above.
impl Cfg {
    /// A program that asks `cfg:u` for the second console id gets 0, as in native play and for the same reason as with
    /// [`CONSOLE_HASH`]. What the system does with the id has it from [`Config::console_id`].
    fn reply_block(&mut self, r: &mut Request, access: u16) -> KResult {
        let mut args = r.args();
        let [size, id] = args.raw::<[u32; 2]>()?;
        let buffer = args.mapped()?;
        check_size(&buffer, size)?;
        let result = self.config.get_block(id, size as usize, access);
        let code = code_of(&result);
        let hidden = id == block::CONSOLE_ID_2 && access == access::USER_READ && self.config.artic.is_none();
        // After an error the program gets zeroes.
        buffer.write(0, &result.ok().filter(|_| !hidden).unwrap_or_else(|| vec![0; size as usize]))?;
        r.reply(code, 1, 2).mapped(&buffer);
        Ok(())
    }
    fn get_config(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.reply_block(r, access::USER_READ)
    }
    fn get_system_config(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.reply_block(r, access::SYSTEM_READ)
    }
    /// Id and size are the other way round than in `GetSystemConfig`.
    fn set_system_config(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [id, size] = args.raw::<[u32; 2]>()?;
        let buffer = args.mapped()?;
        check_size(&buffer, size)?;
        let mut data = vec![0; size as usize];
        buffer.read(0, &mut data)?;
        let result = self.config.set_block(id, access::SYSTEM_WRITE, &data);
        r.reply(code_of(&result), 1, 2).mapped(&buffer);
        Ok(())
    }
    fn update_config_nand_savegame(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.store()?;
        r.reply_ok();
        Ok(())
    }
    fn format_config(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        self.config.format()?;
        r.reply_ok();
        Ok(())
    }

    fn get_region(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let region = self.region_for(m, r);
        r.reply(ResultCode::SUCCESS, 2, 0).raw(region);
        Ok(())
    }
    /// Whether this is a console of the USA or Canada.
    fn is_coppacs_supported(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let region = self.region_for(m, r);
        r.reply(ResultCode::SUCCESS, 2, 0).flag(region == 1);
        Ok(())
    }
    /// A hash of console and application, which knows the console again without telling which it is. Only with Artic, whose
    /// saves are those of a real console, is it made as the console does.
    fn get_transferable_id(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let salt = r.args().raw::<u32>()? & 0x000F_FFFF;
        if self.config.artic.is_none() {
            r.reply(ResultCode::SUCCESS, 3, 0).raw(CONSOLE_HASH);
            return Ok(());
        }
        let id = self.config.get_block(block::CONSOLE_ID_2, 8, access::GLOBAL);
        let hash = id.as_ref().map_or([0; 8], |id| {
            let hash = Sha256::new().chain_update(id).chain_update(salt.to_le_bytes()).finalize();
            std::array::from_fn(|i| hash[24 + i])
        });
        r.reply(code_of(&id), 3, 0).raw(hash);
        log::debug!(target: "Service.CFG", "GetTransferableId app_id_salt={salt:#X}");
        Ok(())
    }
    /// Result and model as they are in the configuration. A missing model is 0.
    // TODO of the C++: find out the correct error codes.
    fn model(&mut self) -> (ResultCode, u8) {
        let model = self.config.get_block(block::CONSOLE_MODEL, 4, access::SYSTEM_READ);
        (code_of(&model), model.map_or(0, |model| model[0]))
    }
    /// The model follows the setting, new or old.
    fn get_system_model(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let (result, stored) = self.model();
        let model = match (stored, m.settings.is_new_3ds) {
            (model::N3DS | model::N3DS_XL | model::N2DS, true) => model::NEW_3DS_XL,
            (model::NEW_3DS | model::NEW_3DS_XL | model::NEW_2DS_XL, false) => model::N3DS_XL,
            _ => stored,
        };
        r.reply(result, 2, 0).raw(model);
        Ok(())
    }
    /// 0 for a 2DS, and 1 for every other one.
    fn get_model_nintendo2_ds(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let (result, model) = self.model();
        r.reply(result, 2, 0).flag(model != model::N2DS);
        Ok(())
    }

    /// Some states of the United Kingdom have other numbers in other versions.
    fn translate_country_info(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        const UNITED_KINGDOM: u8 = 110;
        let mut args = r.args();
        let country = args.raw::<[u8; 4]>()?;
        let direction = args.raw::<u8>()?;
        let [_, _, state, _] = country;
        // From 3, 4, 5, 6, 7 to 4, 5, 6, 7, 3, or back.
        let state = match (direction, state) {
            _ if country != [0, 0, state, UNITED_KINGDOM] => state,
            (0, 3) => 7,
            (0, 4..=7) => state - 1,
            (1, 7) => 3,
            (1, 3..=6) => state + 1,
            _ => state,
        };
        r.reply(ResultCode::SUCCESS, 2, 0).raw([country[0], country[1], state, country[3]]);
        Ok(())
    }
    fn get_country_code_string(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let id = r.args().raw::<u16>()?;
        match tables::COUNTRY_CODES.get(usize::from(id)).filter(|code| **code != [0; 2]) {
            // The console copies only three bytes, with the terminator.
            Some(code) => {
                r.reply(ResultCode::SUCCESS, 2, 0).raw(*code);
            }
            None => {
                log::error!(target: "Service.CFG", "requested country code id={id} is invalid");
                r.reply(NOT_FOUND, 2, 0).skip(1);
            }
        }
        Ok(())
    }
    fn get_country_code_id(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let code = r.args().raw::<[u8; 2]>()?;
        let id = tables::COUNTRY_CODES.iter().position(|known| *known == code).filter(|id| *id != 0);
        match id {
            Some(id) => {
                r.reply(ResultCode::SUCCESS, 2, 0).raw(id as u16);
            }
            None => {
                log::error!(target: "Service.CFG", "requested country code name={} is invalid", code.escape_ascii());
                r.reply(NOT_FOUND, 2, 0).raw(0x00FFu16);
            }
        }
        Ok(())
    }

    // Without the files of a console these give an error. In the C++ the first, the third and the last forget to return
    // after it, and answer with success and zeroes instead.
    fn secure_info_get_byte101(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let (files, _) = self.console_files()?;
        r.reply(ResultCode::SUCCESS, 2, 0).raw(files.secure_info[0x101]);
        Ok(())
    }
    fn get_local_friend_code_seed_data(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1); // Size of the buffer
        let buffer = args.mapped()?;
        let (files, _) = self.console_files_for(&buffer, 0x110)?;
        buffer.write(0, &files.friend_code_seed_raw)?;
        r.reply_ok();
        Ok(())
    }
    fn secure_info_get_serial_no(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1); // Size of the buffer
        let buffer = args.mapped()?;
        let (files, _) = self.console_files_for(&buffer, 0xF)?;
        buffer.write(0, &files.serial)?;
        r.reply(ResultCode::SUCCESS, 1, 2).mapped(&buffer);
        Ok(())
    }
    fn get_local_friend_code_seed(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let (_, seed) = self.console_files()?;
        r.reply(ResultCode::SUCCESS, 3, 0).raw(seed);
        Ok(())
    }
    fn console_files_for(&self, buffer: &MappedBuffer, size: u32) -> KResult<(UniqueData, u64)> {
        check_size(buffer, size)?;
        self.console_files()
    }

    fn set_uuid_clock_sequence(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        let sequence = r.args().raw::<u16>()?;
        self.config.set_clock_sequence(sequence);
        r.reply_ok();
        Ok(())
    }
    fn get_uuid_clock_sequence(&mut self, _: &mut Machine, r: &mut Request) -> KResult {
        r.reply(ResultCode::SUCCESS, 2, 0).raw(self.config.clock_sequence());
        Ok(())
    }
}
