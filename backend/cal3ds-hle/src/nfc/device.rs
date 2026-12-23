// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/nfc/nfc_device. Copyright yuzu Emulator Project contributors.
//! The reader, and the amiibo on it.
//!
//! The C++ also has codes for a reader that sleeps or whose radio is off. Nothing there ever sets that state, so it is
//! left out.

use super::Nfc;
use super::tag::*;
use bytemuck::{bytes_of, bytes_of_mut};
use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KRef, KResult, ResultCode, State, StateError, StateReader, StateWriter,
};
use cal3ds_common::base::{Be16, Be32, Be64};
use cal3ds_common::files::{self, HostFile, OpenMode};
use cal3ds_common::speculation;
use cal3ds_fs::aes_keys::{self, Keys};
use cal3ds_fs::mii::MiiData;
use cal3ds_kernel::Machine;
use cal3ds_kernel::objects::Reset;
use cal3ds_kernel::timing::{EventId, ms_to_cycles};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const fn argument_error(description: u32) -> ResultCode {
    ResultCode::new(description, ErrorModule::NFC, ErrorSummary::InvalidArgument, ErrorLevel::Status)
}
const fn state_error(description: u32) -> ResultCode {
    ResultCode::new(description, ErrorModule::NFC, ErrorSummary::InvalidState, ErrorLevel::Status)
}
pub const INVALID_ARGUMENT_VALUE: ResultCode = argument_error(80);
pub const INVALID_ARGUMENT: ResultCode = argument_error(81);
pub const OPERATION_FAILED: ResultCode = state_error(328);
pub const INVALID_OPERATION: ResultCode = state_error(512);
pub const NOT_SUPPORTED: ResultCode = state_error(522);
pub const NEED_FORMAT: ResultCode = state_error(536);
pub const NEED_CREATE: ResultCode = state_error(544);
pub const NEED_REGISTER: ResultCode = state_error(552);
pub const ALREADY_CREATED: ResultCode = state_error(560);
pub const ACCESS_ID_MISMATCH: ResultCode = state_error(568);

/// The amiibo is taken away by itself after this time without a command about it.
const REMOVAL_MS: i64 = 3000;
/// Bits of a title id that say for which console it is.
const VERSION_SHIFT: u32 = 28;
const VERSION_MASK: u64 = 0xF << VERSION_SHIFT;
/// `AppAreaVersion`
const NINTENDO_3DS: u8 = 0;
const WII_U: u8 = 1;
const NINTENDO_3DS_V2: u8 = 2;
const NOT_SET: u8 = 0xFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DeviceState {
    NotInitialized = 0,
    Initialized = 1,
    SearchingForTag = 2,
    TagFound = 3,
    TagRemoved = 4,
    TagMounted = 5,
    TagPartiallyMounted = 6,
}
use DeviceState::*;
const STATES: [DeviceState; 7] =
    [NotInitialized, Initialized, SearchingForTag, TagFound, TagRemoved, TagMounted, TagPartiallyMounted];

/// Where the dump comes from, and where to what the game writes goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    File(PathBuf),
    /// Kept up to date with what is written.
    Memory(Vec<u8>),
}

/// In [`Machine::ext`]: a dump that came from [`Nfc::put_tag`], after the game wrote on it. For the run loop to take after
/// the slice and give to the host, which stores it. A state can bring back an earlier amiibo, so the host has to compare
/// the serial number (the first 8 bytes, or those at 0x1D4 of a plain dump) before it replaces a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenTag(pub Vec<u8>);

pub struct Device {
    pub in_range: KRef,
    pub out_of_range: KRef,
    removal: EventId,
    state: DeviceState,
    is_communicating: bool,
    is_area_open: bool,
    /// The dump is not encrypted, or has to be taken for one.
    is_plain: bool,
    /// Encrypted, and there are no keys: the game may write, but the dump stays as it is.
    is_write_protected: bool,
    /// Of the tag in range. It stays there while the game is not looking for it.
    source: Option<Source>,
    /// Decrypted. Good once the tag is mounted, and before in a plain dump.
    tag: TagFile,
    /// As the reader sees it.
    raw: RawTag,
    pub(super) keys: fn() -> &'static Keys,
}

impl Device {
    pub fn new(m: &mut Machine) -> Self {
        Self {
            in_range: m.kernel.create_event(Reset::OneShot, "NFC::tag_in_range_event"),
            out_of_range: m.kernel.create_event(Reset::OneShot, "NFC::tag_out_range_event"),
            removal: m.register_event("remove amiibo event", |m, _, _| {
                m.with::<Nfc, _>(|nfc, m| nfc.take_tag(m));
            }),
            state: NotInitialized,
            is_communicating: false,
            is_area_open: false,
            is_plain: false,
            is_write_protected: false,
            source: None,
            tag: TagFile::default(),
            raw: [0; TAG_SIZE],
            keys: aes_keys::keys,
        }
    }

    pub fn state(&self) -> DeviceState {
        self.state
    }
    pub fn is_communicating(&self) -> bool {
        self.is_communicating
    }
    pub fn has_tag(&self) -> bool {
        matches!(self.state, TagFound | TagMounted | TagPartiallyMounted)
    }
    fn require(&self, right: bool) -> KResult {
        if !right {
            log::error!(target: "Service.NFC", "Wrong device state {:?}", self.state);
            return Err(INVALID_OPERATION);
        }
        Ok(())
    }
    fn require_mounted(&self) -> KResult {
        self.require(self.state == TagMounted)
    }

    pub fn put(&mut self, m: &mut Machine, source: Source) -> bool {
        if self.state != SearchingForTag {
            log::error!(target: "Service.NFC", "Application is not looking for amiibos, current state {:?}", self.state);
            return false;
        }
        let raw = match &source {
            Source::File(path) => match read_dump(path) {
                Ok(raw) => raw,
                Err(error) => {
                    log::error!(target: "Service.NFC", "Could not read amiibo file {}: {error}", path.display());
                    return false;
                }
            },
            Source::Memory(dump) => match dump.first_chunk() {
                Some(raw) => *raw,
                None => {
                    log::error!(target: "Service.NFC", "An amiibo dump has only {} bytes", dump.len());
                    return false;
                }
            },
        };

        self.source = Some(source);
        self.state = TagFound;
        m.kernel.clear(self.out_of_range.id());
        m.signal(self.in_range.id());
        self.restart_removal(m);

        let plain: TagFile = bytemuck::pod_read_unaligned(&raw);
        self.is_plain = plain.is_valid();
        self.is_write_protected = false;
        if self.is_plain {
            log::info!(target: "Service.NFC", "Using plain amiibo");
            (self.tag, self.raw) = (plain, plain.into_raw());
        } else if (self.keys)().nfc_secret(false).is_none() {
            log::info!(target: "Service.NFC", "Loading amiibo without keys");
            (self.tag, self.raw) = (without_keys(&raw, today(m)), raw);
            self.is_plain = true;
            self.is_write_protected = true;
        } else {
            log::info!(target: "Service.NFC", "Loading amiibo with keys");
            (self.tag, self.raw) = (TagFile::default(), raw);
        }
        true
    }
    pub fn take(&mut self, m: &mut Machine) {
        self.source = None;
        self.lose_tag(m);
    }
    /// The game is told that the tag is gone, which may still be in range.
    fn lose_tag(&mut self, m: &mut Machine) {
        if !self.has_tag() {
            return;
        }
        log::info!(target: "Service.NFC", "Amiibo removed");
        if self.state != TagFound {
            self.is_area_open = false;
        }
        self.state = TagRemoved;
        self.forget_tag();
        m.kernel.clear(self.in_range.id());
        m.signal(self.out_of_range.id());
    }
    fn forget_tag(&mut self) {
        self.tag = TagFile::default();
        self.raw = [0; TAG_SIZE];
    }
    /// Gives the game another 3 seconds with the tag.
    pub fn restart_removal(&mut self, m: &mut Machine) {
        m.timing.unschedule(self.removal, 0);
        if self.has_tag() {
            m.timing.schedule(ms_to_cycles(REMOVAL_MS), self.removal, 0, None);
        }
    }

    pub fn initialize(&mut self) {
        self.state = Initialized;
        self.forget_tag();
    }
    pub fn finalize(&mut self, m: &mut Machine) {
        if self.state == TagMounted {
            self.is_area_open = false;
        }
        if matches!(self.state, SearchingForTag | TagRemoved) {
            let _ = self.stop_detection(m);
        }
        self.state = NotInitialized;
        self.is_communicating = false;
    }
    pub fn start_communication(&mut self) -> KResult {
        self.require(self.state == Initialized && !self.is_communicating)?;
        // The console looks for the adapter first. This is a hack of the C++: it is found at once.
        self.is_communicating = true;
        Ok(())
    }
    pub fn stop_communication(&mut self) -> KResult {
        self.require(self.is_communicating)?;
        if matches!(self.state, TagMounted | TagPartiallyMounted) {
            self.is_area_open = false;
        }
        self.state = Initialized;
        self.is_communicating = false;
        Ok(())
    }
    /// With communication on, this starts a new search from any state.
    pub fn start_detection(&mut self, m: &mut Machine) -> KResult {
        self.require(matches!(self.state, Initialized | TagRemoved) || self.is_communicating)?;
        // In `TagRemoved` it stays off, as in the C++.
        if self.state == Initialized {
            self.is_communicating = true;
        }
        self.state = SearchingForTag;
        if let Some(source) = self.source.clone() {
            self.put(m, source);
        }
        Ok(())
    }
    pub fn stop_detection(&mut self, m: &mut Machine) -> KResult {
        self.lose_tag(m);
        self.require(matches!(self.state, SearchingForTag | TagRemoved))?;
        self.state = Initialized;
        Ok(())
    }

    /// `state` is `TagMounted` or `TagPartiallyMounted`.
    pub fn mount(&mut self, state: DeviceState) -> KResult {
        self.require(self.state == TagFound)?;
        if !TagFile::from_raw(&self.raw).is_valid() {
            log::error!(target: "Service.NFC", "Not an amiibo");
            return Err(NOT_SUPPORTED);
        }
        if !self.is_plain {
            self.tag = TagFile::decrypt(&self.raw, (self.keys)()).ok_or_else(|| {
                log::error!(target: "Service.NFC", "Can't decode amiibo");
                NEED_FORMAT
            })?;
        }
        self.state = state;
        Ok(())
    }
    pub fn unmount(&mut self) -> KResult {
        self.require(matches!(self.state, TagMounted | TagPartiallyMounted))?;
        self.state = TagFound;
        self.is_area_open = false;
        Ok(())
    }

    /// Writes the tag into the dump.
    pub fn flush(&mut self, m: &mut Machine) -> KResult {
        self.require_mounted()?;
        // The tag must not go in the middle of a write.
        self.restart_removal(m);

        let today = today(m);
        if self.tag.settings.write_date != today {
            self.tag.settings.write_date = today;
            self.tag.update_settings_crc();
        }
        // Unlike the other counters this one starts again at 0.
        self.tag.write_counter = Be16::new(self.tag.write_counter.get().wrapping_add(1));

        if self.is_write_protected {
            log::error!(target: "Service.NFC", "No keys available skipping write request");
            return Ok(());
        }
        let mut dump: RawTag = bytemuck::cast(self.tag);
        if !self.is_plain {
            self.raw = self.tag.encrypt((self.keys)()).ok_or_else(|| {
                log::error!(target: "Service.NFC", "Failed to encode data");
                OPERATION_FAILED
            })?;
            dump = self.raw;
        }
        // Nothing outside of the machine may change in a frame that is emulated again.
        speculation::note_abort();
        if speculation::is_active() {
            return Ok(());
        }
        match &mut self.source {
            Some(Source::File(path)) => write_dump(path, &dump).map_err(|error| {
                log::error!(target: "Service.NFC", "Could not write to amiibo file {}: {error}", path.display());
                OPERATION_FAILED
            }),
            Some(Source::Memory(kept)) => {
                *kept = dump.to_vec();
                m.ext.insert(WrittenTag(dump.to_vec()));
                Ok(())
            }
            None => Err(OPERATION_FAILED),
        }
    }

    pub fn tag_info(&self) -> KResult<TagInfo> {
        self.require(self.has_tag())?;
        Ok(self.tag_info2().tag)
    }
    /// There is an answer without a tag as well, on purpose.
    pub fn tag_info2(&self) -> TagInfo2 {
        let uid: Uid = *self.raw.first_chunk().expect("a tag is longer than that");
        let tag = TagInfo { uid_length: uid.len() as u16, protocol: 0, tag_type: TYPE_2, uid, extra_data: [0; 0x21] };
        TagInfo2 { tag, protocol: 0, extra_data: [0; 0x30] }
    }
    pub fn common_info(&self) -> KResult<CommonInfo> {
        self.require_mounted()?;
        let model = &self.tag.model;
        Ok(CommonInfo {
            last_write_date: self.tag.settings.write_date.to_info(),
            application_write_counter: self.tag.application_write_counter.get(),
            character_id: model.character_id,
            character_variant: model.character_variant,
            series: model.series,
            model_number: model.model_number.get(),
            amiibo_type: model.amiibo_type,
            version: self.tag.amiibo_version,
            application_area_size: size_of::<ApplicationArea>() as u16,
            padding: [0; 0x30],
        })
    }
    pub fn model_info(&self) -> KResult<ModelInfo> {
        self.require(matches!(self.state, TagMounted | TagPartiallyMounted))?;
        let model = TagFile::from_raw(&self.raw).model;
        Ok(ModelInfo {
            character_id: model.character_id,
            character_variant: model.character_variant,
            series: model.series,
            model_number: model.model_number.get(),
            amiibo_type: model.amiibo_type,
            padding: [0; 0x2D],
        })
    }
    pub fn register_info(&self) -> KResult<RegisterInfo> {
        self.require_mounted()?;
        let settings = &self.tag.settings;
        if settings.flags.amiibo_initialized() == 0 {
            return Err(NEED_REGISTER);
        }
        Ok(RegisterInfo {
            mii: self.tag.owner_mii,
            amiibo_name: settings.amiibo_name,
            name_end: 0,
            flags: settings.flags.font_region(),
            font_region: settings.country_code_id,
            creation_date: settings.init_date.to_info(),
        })
    }
    pub fn admin_info(&self) -> KResult<AdminInfo> {
        self.require_mounted()?;
        let tag = &self.tag;
        // Bit 0 says that there is an owner, bit 1 that there is an application area.
        let flags = tag.settings.flags;
        let mut info = AdminInfo {
            application_id: Be64::default(),
            application_area_id: Be32::default(),
            crc_counter: tag.settings.crc_counter.get(),
            flags: flags.0 >> 4,
            tag_type: TYPE_2,
            app_area_version: NOT_SET,
            padding: [0; 0x2F],
        };
        if flags.appdata_initialized() != 0 {
            let mut id = tag.application_id.get();
            info.app_area_version = match (id >> VERSION_SHIFT & 0xF) as u8 {
                NINTENDO_3DS | NINTENDO_3DS_V2 => NINTENDO_3DS,
                WII_U => WII_U,
                _ => NOT_SET,
            };
            // The title id as it was before the version was put into it.
            if id >> 56 != 0 {
                id = id & !VERSION_MASK | u64::from(tag.application_id_byte & 0xF) << VERSION_SHIFT;
            }
            info.application_id = Be64::new(id);
            info.application_area_id = tag.application_area_id;
        }
        Ok(info)
    }

    /// The changes go into the file at once. That is true of all commands but `WriteApplicationArea`.
    pub fn set_register_info(&mut self, m: &mut Machine, info: &RegisterInfo) -> KResult {
        self.require_mounted()?;
        let today = today(m);
        let tag = &mut self.tag;
        if tag.settings.flags.amiibo_initialized() == 0 {
            tag.settings.init_date = today;
            tag.settings.write_date = today;
        }
        tag.settings.amiibo_name = info.amiibo_name;
        tag.owner_mii = info.mii;
        tag.owner_mii.fix_checksum();
        tag.mii_extension = [0; 8];
        tag.unknown = 0;
        tag.unknown2 = [[0; 4]; 5];
        tag.settings.country_code_id = 0;
        tag.settings.flags.set_font_region(0);
        tag.settings.flags.set_amiibo_initialized(1);
        tag.update_register_info_crc();
        self.flush(m)
    }
    pub fn delete_register_info(&mut self, m: &mut Machine) -> KResult {
        self.mount_if_found();
        self.require_mounted()?;
        let tag = &mut self.tag;
        if tag.settings.flags.amiibo_initialized() == 0 {
            return Err(NEED_REGISTER);
        }
        fill_random(bytes_of_mut(&mut tag.owner_mii));
        let name = size_of::<AmiiboName>();
        bytes_of_mut(&mut tag.settings.amiibo_name).copy_from_slice(&bytes_of(&tag.owner_mii)[..name]);
        fill_random(bytes_of_mut(&mut tag.unknown));
        // Only the first two of five.
        fill_random(tag.unknown2[..2].as_flattened_mut());
        fill_random(bytes_of_mut(&mut tag.register_info_crc));
        fill_random(bytes_of_mut(&mut tag.settings.init_date));
        tag.settings.flags.set_font_region(0);
        tag.settings.flags.set_amiibo_initialized(0);
        tag.settings.country_code_id = 0;
        self.flush(m)
    }
    /// Deletes both, or what there is of them, and then says that something was missing.
    pub fn format(&mut self, m: &mut Machine) -> KResult {
        let area = self.delete_application_area(m);
        let register_info = self.delete_register_info(m);
        area.and(register_info)
    }
    /// A hack of the C++ for a problem of the hardware.
    fn mount_if_found(&mut self) {
        if self.state == TagFound {
            let _ = self.mount(TagMounted);
        }
    }

    pub fn open_application_area(&mut self, id: u32) -> KResult {
        self.require_mounted()?;
        if self.tag.settings.flags.appdata_initialized() == 0 {
            log::warn!(target: "Service.NFC", "Application area is not initialized");
            return Err(NEED_CREATE);
        }
        if self.tag.application_area_id.get() != id {
            log::warn!(target: "Service.NFC", "Wrong application area id");
            return Err(ACCESS_ID_MISMATCH);
        }
        self.is_area_open = true;
        Ok(())
    }
    fn require_open_area(&self) -> KResult {
        if !self.is_area_open {
            log::error!(target: "Service.NFC", "Application area is not open");
            return Err(INVALID_OPERATION);
        }
        if self.tag.settings.flags.appdata_initialized() == 0 {
            log::error!(target: "Service.NFC", "Application area is not initialized");
            return Err(NEED_CREATE);
        }
        Ok(())
    }
    pub fn application_area(&self) -> KResult<&ApplicationArea> {
        self.require_mounted()?;
        self.require_open_area()?;
        Ok(&self.tag.application_area)
    }
    /// Only in memory: a game calls `Flush` next.
    pub fn set_application_area(&mut self, data: &[u8]) -> KResult {
        self.require_mounted()?;
        if data.is_empty() {
            log::error!(target: "Service.NFC", "Data buffer is null");
            return Err(INVALID_ARGUMENT);
        }
        require_fits(data)?;
        self.require_open_area()?;
        self.fill_area(data);
        Ok(())
    }
    pub fn create_application_area(&mut self, m: &mut Machine, id: u32, data: &[u8]) -> KResult {
        self.require_mounted()?;
        if self.tag.settings.flags.appdata_initialized() != 0 {
            log::error!(target: "Service.NFC", "Application area already exist");
            return Err(ALREADY_CREATED);
        }
        require_fits(data)?;
        if self.is_area_open {
            log::error!(target: "Service.NFC", "Application area is open");
            return Err(INVALID_OPERATION);
        }
        self.fill_area(data);
        let tag = &mut self.tag;
        // Homebrew without a title id leaves the one that is there.
        if m.title_id != 0 {
            tag.application_id_byte = (m.title_id >> VERSION_SHIFT & 0xF) as u8;
            let id = m.title_id & !VERSION_MASK | u64::from(NINTENDO_3DS_V2) << VERSION_SHIFT;
            tag.application_id = Be64::new(id);
        }
        tag.settings.flags.set_appdata_initialized(1);
        tag.application_area_id = Be32::new(id);
        tag.unknown = 0;
        tag.unknown2 = [[0; 4]; 5];
        tag.update_register_info_crc();
        self.flush(m)
    }
    pub fn delete_application_area(&mut self, m: &mut Machine) -> KResult {
        self.mount_if_found();
        self.require_mounted()?;
        if self.tag.settings.flags.appdata_initialized() == 0 {
            return Err(NEED_CREATE);
        }
        self.fill_area(&[]);
        let tag = &mut self.tag;
        let id = size_of_val(&tag.application_id);
        bytes_of_mut(&mut tag.application_id).copy_from_slice(&tag.application_area[..id]);
        fill_random(bytes_of_mut(&mut tag.application_area_id));
        fill_random(bytes_of_mut(&mut tag.application_id_byte));
        tag.settings.flags.set_appdata_initialized(0);
        tag.unknown = 0;
        tag.unknown2 = [[0; 4]; 5];
        self.is_area_open = false;
        tag.update_register_info_crc();
        self.flush(m)
    }
    pub fn has_application_area(&self) -> KResult<bool> {
        self.require_mounted()?;
        Ok(self.tag.settings.flags.appdata_initialized() != 0)
    }
    /// The rest is random, as on the console.
    fn fill_area(&mut self, data: &[u8]) {
        let (start, rest) = self.tag.application_area.split_at_mut(data.len());
        start.copy_from_slice(data);
        fill_random(rest);
        increment(&mut self.tag.application_write_counter);
    }
}

impl State for Device {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.object(Some(&self.in_range));
        w.object(Some(&self.out_of_range));
        w.pod(&(self.state as u32));
        for flag in [self.is_communicating, self.is_area_open, self.is_plain, self.is_write_protected] {
            w.flag(flag);
        }
        match &self.source {
            None => w.pod(&0u8),
            Some(Source::File(path)) => {
                w.pod(&1u8);
                w.text(&path.to_string_lossy());
            }
            Some(Source::Memory(dump)) => {
                w.pod(&2u8);
                w.slice(dump);
            }
        }
        w.pod(&self.tag);
        w.pod(&self.raw);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        const NO_EVENT: StateError = StateError::Invalid("nfc has no event");
        self.in_range = r.object()?.ok_or(NO_EVENT)?;
        self.out_of_range = r.object()?.ok_or(NO_EVENT)?;
        let state: u32 = r.pod()?;
        self.state = *STATES.get(state as usize).ok_or(StateError::Invalid("unknown state of nfc"))?;
        self.is_communicating = r.flag()?;
        self.is_area_open = r.flag()?;
        self.is_plain = r.flag()?;
        self.is_write_protected = r.flag()?;
        self.source = match r.pod::<u8>()? {
            0 => None,
            1 => Some(Source::File(r.text()?.into())),
            2 => Some(Source::Memory(r.vec()?)),
            _ => return Err(StateError::Invalid("unknown source of an amiibo")),
        };
        self.tag = r.pod()?;
        self.raw = r.pod()?;
        Ok(())
    }
}

/// What a game gets of an encrypted amiibo without keys: which one it is, and for the rest an owner made up here.
fn without_keys(raw: &RawTag, today: AmiiboDate) -> TagFile {
    let mut tag = TagFile::from_raw(raw);
    tag.write_counter = Be16::new(0);
    tag.amiibo_version = 0;
    tag.settings.write_date = today;
    tag.settings.init_date = today;
    tag.settings.amiibo_name = b"citrAmiibo".map(|letter| Be16::new(letter.into()));
    tag.settings.flags.set_font_region(0);
    tag.settings.flags.set_amiibo_initialized(1);
    tag.settings.flags.set_appdata_initialized(0);
    tag.owner_mii = MiiData::standard().into();
    tag
}

/// By the clock of the console.
fn today(m: &Machine) -> AmiiboDate {
    AmiiboDate::from_days_since_2000(m.kernel.console_time_since_2000_ms(&m.timing) / 86_400_000)
}
fn require_fits(data: &[u8]) -> KResult {
    if data.len() > size_of::<ApplicationArea>() {
        log::error!(target: "Service.NFC", "Wrong data size {}", data.len());
        return Err(INVALID_ARGUMENT_VALUE);
    }
    Ok(())
}
fn fill_random(bytes: &mut [u8]) {
    getrandom::fill(bytes).expect("the system has random numbers");
}

fn read_dump(path: &Path) -> io::Result<RawTag> {
    files::read(path)?.first_chunk().copied().ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}
/// The C++ empties the file before it writes. Where the host can replace a file, a crash leaves the old one here.
fn write_dump(path: &Path, dump: &RawTag) -> io::Result<()> {
    if files::can_atomic_rename(path) {
        return files::write_atomic(path, dump);
    }
    let mut file = HostFile::open(path, OpenMode::Write)?;
    file.write_all(dump)?;
    file.sync()
}
