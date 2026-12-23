// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/boss/online_service. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-boss`: BOSS (SpotPass).
//!
//! What a session of BOSS works on: properties, tasks, and the files that SpotPass has brought to the title (NsData).

use cal3ds_api::{
    ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, State, StateError, StateReader, StateWriter,
};
use cal3ds_common::files::UserDirs;
use cal3ds_common::math::utf16_to_string;
use cal3ds_common::speculation;
use cal3ds_fs::archive::{Archive, ArchiveFile, ArchiveId, DirEntry, FormatInfo, MediaType, Mode};
use cal3ds_fs::{errors, ext_save, system_save};
use cal3ds_kernel::errors::INVALID_BUFFER_DESCRIPTOR;
use cal3ds_kernel::ipc::MappedBuffer;
use std::collections::BTreeMap;

const LOG: &str = "Service.BOSS";

/// 0xC8A0F833
pub const TASK_NOT_FOUND: ResultCode =
    ResultCode::new(51, ErrorModule::BOSS, ErrorSummary::InvalidState, ErrorLevel::Status);
/// 0xC8A0F840
pub const NS_DATA_NOT_FOUND: ResultCode =
    ResultCode::new(64, ErrorModule::BOSS, ErrorSummary::InvalidState, ErrorLevel::Status);
/// 0xC960F84D
pub const UNKNOWN_PROPERTY: ResultCode =
    ResultCode::new(77, ErrorModule::BOSS, ErrorSummary::Internal, ErrorLevel::Status);

const SAVE_DATA_ID: u32 = 0x0001_0034;
/// Both databases have this header (always 00 80 34 12?) and then entries.
const DB_HEADER_SIZE: u64 = 4;
const DB_ENTRY_SIZE: u64 = 0xC00;

const TASK_ID_SIZE: usize = 8;
const URL_SIZE: usize = 0x200;
const TASK_ID_LIST_SIZE: usize = 0x400;

const URL: u16 = 0x07;
const TOTAL_TASKS: u16 = 0x35;
const TASK_ID_LIST: u16 = 0x36;

/// Size in bytes of a property as it is when nobody has set it, all zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Always has this size.
    Number(usize),
    /// Takes the size of what is sent.
    Block(usize),
}
fn kind_of(property: u16) -> Option<Kind> {
    Some(match property {
        0x00 | 0x01 | 0x05 | 0x06 | 0x09 | 0x12 | 0x18..=0x1A | 0x1D..=0x22 | 0x24 | 0x2C | 0x3F => Kind::Number(1),
        // LoadCert and LoadRootCert
        0x10 | 0x11 => Kind::Number(1),
        0x2D | 0x2E | TOTAL_TASKS => Kind::Number(2),
        // Interval, Duration and CertId
        0x03 | 0x04 | 0x0E => Kind::Number(4),
        0x02 | 0x08 | 0x0C | 0x13 | 0x14 | 0x16 | 0x1B | 0x1C | 0x23 | 0x25..=0x27 | 0x2A | 0x2B | 0x3B => {
            Kind::Number(4)
        }
        0x28 | 0x29 => Kind::Number(8),
        URL => Kind::Block(URL_SIZE),
        0x0A => Kind::Block(0x100),
        0x0B | 0x3E => Kind::Block(0x200),
        // Headers
        0x0D => Kind::Block(0x360),
        // CertIdList, three words. The C++ takes the size that is sent for a number of words, and says it is wrong when it
        // is right.
        0x0F => Kind::Block(12),
        0x15 | 0x2F => Kind::Block(0x40),
        TASK_ID_LIST => Kind::Block(TASK_ID_LIST_SIZE),
        _ => return None,
    })
}

/// Properties of a task. Only those that somebody has set are in here, so a state is small (the fork has a flag for that).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Properties(BTreeMap<u16, Vec<u8>>);
impl Properties {
    /// The first `size` bytes, with zeroes behind the end. The C++ passes on what is in memory there.
    pub(super) fn get(&self, property: u16, size: usize) -> Vec<u8> {
        let mut value = self.0.get(&property).cloned().unwrap_or_default();
        value.resize(size, 0);
        value
    }
    fn len_of(&self, property: u16, kind: Kind) -> usize {
        let (Kind::Number(default) | Kind::Block(default)) = kind;
        self.0.get(&property).map_or(default, Vec::len)
    }
}
impl State for Properties {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&(self.0.len() as u32));
        for (property, value) in &self.0 {
            w.pod(property);
            w.slice(value);
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let entries = (0..r.pod::<u32>()?).map(|_| {
            let (property, value) = (r.pod()?, r.vec::<u8>()?);
            match kind_of(property) {
                Some(Kind::Block(_)) => Ok((property, value)),
                Some(Kind::Number(size)) if size == value.len() => Ok((property, value)),
                _ => Err(StateError::Invalid("a property of BOSS that does not exist")),
            }
        });
        self.0 = entries.collect::<Result<_, StateError>>()?;
        Ok(())
    }
}

/// Header of a file of SpotPass. It is big endian in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NsDataHeader {
    pub download_date: u32,
    pub program_id: u64,
    pub datatype: u32,
    pub payload_size: u32,
    pub ns_data_id: u32,
    pub version: u32,
}
impl NsDataHeader {
    /// In the file, with the length byte.
    const SIZE: usize = 0x34;
    /// What the first byte says.
    const LENGTH: u8 = 0x18;

    fn parse(raw: &[u8; Self::SIZE]) -> Self {
        let word = |at: usize| u32::from_be_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
        Self {
            download_date: word(0x10),
            program_id: u64::from(word(0x18)) << 32 | u64::from(word(0x1C)),
            datatype: word(0x24),
            payload_size: word(0x28),
            ns_data_id: word(0x2C),
            version: word(0x30),
        }
    }
    /// What `GetNsDataHeaderInfo` gives for a type, `None` if there is no such type.
    fn info(&self, kind: u8) -> Option<Vec<u8>> {
        Some(match kind {
            0 => self.program_id.to_le_bytes().to_vec(),
            // TODO of the C++: find out what this is.
            1 => vec![0; 4],
            2 => self.datatype.to_le_bytes().to_vec(),
            3 => self.payload_size.to_le_bytes().to_vec(),
            4 => self.ns_data_id.to_le_bytes().to_vec(),
            5 => self.version.to_le_bytes().to_vec(),
            6 => {
                let words = [0, self.datatype, self.payload_size, self.ns_data_id, self.version, 0];
                let words = words.into_iter().flat_map(u32::to_le_bytes);
                self.program_id.to_le_bytes().into_iter().chain(words).collect()
            }
            _ => return None,
        })
    }
}
struct NsData {
    /// Path in the archive.
    path: String,
    header: NsDataHeader,
}

/// One session after `InitializeSession`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OnlineService {
    /// Of the running title, whatever a program says it is.
    program_id: u64,
    ext_data_id: u64,
    /// What `SendProperty` and `ReceiveProperty` work on. A task takes them when it is registered.
    current: Properties,
    /// By id: the bytes that the program gave, NULs included.
    tasks: BTreeMap<Vec<u8>, Properties>,
}
impl State for OnlineService {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&[self.program_id, self.ext_data_id]);
        self.current.save(w);
        w.pod(&(self.tasks.len() as u32));
        for (id, properties) in &self.tasks {
            w.slice(id);
            properties.save(w);
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        [self.program_id, self.ext_data_id] = r.pod()?;
        self.current.load(r)?;
        let tasks = (0..r.pod::<u32>()?).map(|_| {
            let (id, mut properties) = (r.vec()?, Properties::default());
            properties.load(r)?;
            Ok((id, properties))
        });
        self.tasks = tasks.collect::<Result<_, StateError>>()?;
        Ok(())
    }
}

/// The size comes from the program, and so do the bytes. The C++ ends the program if there are not as many.
fn check_size(size: u32, buffer: &MappedBuffer) -> KResult<usize> {
    if size > buffer.len() {
        log::error!(target: LOG, "{size:#X} bytes for a buffer of {:#X}", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    Ok(size as usize)
}
fn read_sized(size: u32, buffer: &MappedBuffer) -> KResult<Vec<u8>> {
    let mut data = vec![0; check_size(size, buffer)?];
    buffer.read(0, &mut data)?;
    Ok(data)
}
/// `None` if the file ends before `N` bytes or cannot be read.
fn read_exact<const N: usize>(file: &dyn ArchiveFile, offset: u64) -> Option<[u8; N]> {
    let mut data = [0; N];
    (file.read(offset, &mut data) == Ok(N)).then_some(data)
}

impl OnlineService {
    pub fn new(program_id: u64, ext_data_id: u64) -> Self {
        Self { program_id, ext_data_id, ..Self::default() }
    }

    #[cfg(test)]
    pub(super) fn tasks(&self) -> impl Iterator<Item = (&[u8], &Properties)> {
        self.tasks.iter().map(|(id, properties)| (&id[..], properties))
    }

    /// Adds the tasks of `program_id` that the console had. 0 is the running title.
    ///
    /// BOSS has three databases: BOSS_A (a list of programs with some properties, in entries of 0x800 bytes), BOSS_SS
    /// (saved strings: the url and other properties by task) and BOSS_SV (saved values: the id of the task and most
    /// properties).
    // TODO of the C++: read BOSS_A.db.
    pub fn initialize_session(&mut self, dirs: &UserDirs, program_id: u64) -> KResult {
        self.current = Properties::default();
        let program_id = if program_id == 0 { self.program_id } else { program_id };

        let (factory, path) = (system_save::factory(dirs), system_save::binary_path(0, SAVE_DATA_ID));
        let mut archive = factory.open(&path, 0);
        if archive.as_ref().err() == Some(&errors::NOT_FOUND) {
            if speculation::is_active() {
                speculation::note_abort();
                return Ok(());
            }
            // An error shows when it is opened.
            let _ = factory.format(&path, &FormatInfo::default(), 0, (0, 0));
            archive = factory.open(&path, 0);
        }
        let archive = archive.map_err(|code| {
            log::error!(target: LOG, "Could not open the save data of BOSS: {code:?}");
            ResultCode::UNKNOWN
        })?;

        let [values, strings] =
            ["/BOSS_SV.db", "/BOSS_SS.db"].map(|name| archive.open_file(&name.into(), Mode::READ_ONLY, 0));
        let (Ok(values), Ok(strings)) = (values, strings) else {
            log::error!(target: LOG, "Could not open the databases of BOSS");
            return Ok(());
        };
        let size = values.size();
        let entries = size.saturating_sub(DB_HEADER_SIZE);
        if entries == 0 || entries % DB_ENTRY_SIZE != 0 || size != strings.size() {
            log::error!(target: LOG, "The databases of BOSS have {size:#X} and {:#X} bytes", strings.size());
            return Ok(());
        }
        for entry in (DB_HEADER_SIZE..size).step_by(DB_ENTRY_SIZE as usize) {
            // Program and task are at 0x10, the url is at 0x21C.
            let id = read_exact::<{ 8 + TASK_ID_SIZE }>(&*values, entry + 0x10);
            let url = read_exact::<URL_SIZE>(&*strings, entry + 0x21C);
            let (Some(id), Some(url)) = (id, url) else {
                log::error!(target: LOG, "Could not read the databases of BOSS at {entry:#X}");
                break;
            };
            let (program, task) = id.split_at(8);
            if program != program_id.to_le_bytes() {
                continue;
            }
            // Up to the first NUL. A program that gives all eight bytes means another task.
            let task = task.split(|byte| *byte == 0).next().unwrap_or_default();
            self.add_task(task.to_vec(), Properties([(URL, url.to_vec())].into()));
        }
        Ok(())
    }

    fn add_task(&mut self, id: Vec<u8>, properties: Properties) {
        if let Some((id, _)) = self.tasks.remove_entry(&id) {
            log::warn!(target: LOG, "Task '{}' is there already and is replaced", id.escape_ascii());
        }
        self.tasks.insert(id, properties);
    }
    /// The task takes the current properties, and new ones begin.
    pub fn register_task(&mut self, size: u32, buffer: &MappedBuffer) -> KResult {
        let id = read_sized(size, buffer)?;
        let properties = std::mem::take(&mut self.current);
        self.add_task(id, properties);
        Ok(())
    }
    pub fn unregister_task(&mut self, size: u32, buffer: &MappedBuffer) -> KResult {
        if size as usize > TASK_ID_SIZE {
            log::warn!(target: LOG, "The id of a task cannot have {size:#X} bytes");
            // TODO of the C++: proper error code.
            return Err(ResultCode::UNKNOWN);
        }
        let id = read_sized(size, buffer)?;
        if self.tasks.remove(&id).is_none() {
            log::warn!(target: LOG, "There is no task '{}'", id.escape_ascii());
            return Err(TASK_NOT_FOUND);
        }
        Ok(())
    }
    /// Puts number and ids of the tasks into the current properties, where the program asks for them.
    pub fn list_tasks(&mut self) {
        let mut list = [[0u8; TASK_ID_SIZE]; TASK_ID_LIST_SIZE / TASK_ID_SIZE];
        let mut free = list.iter_mut();
        for id in self.tasks.keys() {
            match free.as_slice().first() {
                Some(_) if id.len() <= TASK_ID_SIZE => free.next().unwrap()[..id.len()].copy_from_slice(id),
                _ => {
                    log::warn!(target: LOG, "Task '{}' has too long an id, or there are too many", id.escape_ascii());
                }
            }
        }
        let total = self.tasks.len() as u16;
        self.current.0.insert(TOTAL_TASKS, total.to_le_bytes().to_vec());
        // Not if the program has sent one of another size.
        if self.current.len_of(TASK_ID_LIST, Kind::Block(TASK_ID_LIST_SIZE)) == TASK_ID_LIST_SIZE {
            self.current.0.insert(TASK_ID_LIST, list.as_flattened().to_vec());
        }
    }

    fn known_property(&self, property: u16, size: u32) -> KResult<Kind> {
        let Some(kind) = kind_of(property) else {
            log::error!(target: LOG, "Unknown property {property:#06x} with {size:#X} bytes");
            return Err(UNKNOWN_PROPERTY);
        };
        let expected = self.current.len_of(property, kind);
        if expected != size as usize {
            log::error!(target: LOG, "Property {property:#06x} has {expected:#X} bytes, not {size:#X}");
        }
        Ok(kind)
    }
    /// A size that is wrong is only logged. The rest of a number is 0 then.
    pub fn send_property(&mut self, property: u16, size: u32, buffer: &MappedBuffer) -> KResult {
        let kind = self.known_property(property, size)?;
        let mut value = read_sized(size, buffer)?;
        if let Kind::Number(size) = kind {
            value.resize(size, 0);
        }
        self.current.0.insert(property, value);
        Ok(())
    }
    pub fn receive_property(&self, property: u16, size: u32, buffer: &MappedBuffer) -> KResult {
        self.known_property(property, size)?;
        buffer.write(0, &self.current.get(property, check_size(size, buffer)?))
    }

    fn open_ext_data(&self, dirs: &UserDirs) -> KResult<Box<dyn Archive>> {
        let path = ext_save::binary_path(MediaType::Sdmc, self.ext_data_id);
        ext_save::factory(dirs, ArchiveId::BossExtSaveData, None).open(&path, 0).inspect_err(|code| {
            log::warn!(target: LOG, "No SpotPass data with the id {:#010x}: {code:?}", self.ext_data_id);
        })
    }
    /// The files that are for this title and whole. A file with something wrong is left out, and only logged.
    fn ns_data(&self, dirs: &UserDirs) -> Vec<NsData> {
        let Ok(archive) = self.open_ext_data(dirs) else { return Vec::new() };
        let Ok(mut folder) = archive.open_directory(&"/".into()) else {
            log::warn!(target: LOG, "Could not open the folder of the SpotPass data {:#010x}", self.ext_data_id);
            return Vec::new();
        };
        // 32 at a time. The C++ means to go on after them too, but stops: it waits for more than it asked for.
        let mut files = Vec::new();
        loop {
            let mut part: [DirEntry; 32] = bytemuck::Zeroable::zeroed();
            let read = folder.read(&mut part);
            files.extend(part[..read].iter().filter_map(|entry| self.ns_data_of(&*archive, entry)));
            if read < part.len() {
                return files;
            }
        }
    }
    fn ns_data_of(&self, archive: &dyn Archive, entry: &DirEntry) -> Option<NsData> {
        let name = utf16_to_string(entry.name.split(|unit| *unit == 0).next()?);
        if entry.is_directory != 0 || entry.size < NsDataHeader::SIZE as u64 {
            log::warn!(target: LOG, "'{name}' in the SpotPass data is a folder or too short");
            return None;
        }
        let path = format!("/{name}");
        let file = archive.open_file(&path.as_str().into(), Mode::READ_ONLY, 0);
        let Some(raw) = file.ok().and_then(|file| read_exact(&*file, 0)) else {
            log::warn!(target: LOG, "Could not read the SpotPass file '{name}'");
            return None;
        };
        let header = NsDataHeader::parse(&raw);
        if raw[0] != NsDataHeader::LENGTH {
            log::warn!(target: LOG, "'{name}' is not from SpotPass: its header has {:#x} bytes", raw[0]);
            return None;
        }
        if header.program_id != self.program_id {
            let (found, want) = (header.program_id, self.program_id);
            log::warn!(target: LOG, "'{name}' is SpotPass data of {found:#018x}, not of {want:#018x}");
            return None;
        }
        let payload = entry.size - NsDataHeader::SIZE as u64;
        if u64::from(header.payload_size) != payload {
            log::warn!(target: LOG, "'{name}' has {payload:#x} bytes, its header says {:#x}", header.payload_size);
            return None;
        }
        Some(NsData { path, header })
    }
    fn find_ns_data(&self, dirs: &UserDirs, id: u32) -> KResult<NsData> {
        self.ns_data(dirs).into_iter().find(|data| data.header.ns_data_id == id).ok_or_else(|| {
            log::warn!(target: LOG, "There is no NsData {id:#010X}");
            NS_DATA_NOT_FOUND
        })
    }

    /// Writes the ids that fit `filter`, at most `max`, and returns how many. The upper half of a filter is the upper half
    /// of the data type, the lower half has bits of which one must be there; all ones takes everything.
    pub fn ns_data_ids(&self, dirs: &UserDirs, filter: u32, max: u32, buffer: &MappedBuffer) -> KResult<u16> {
        let fits =
            |datatype: u32| filter == u32::MAX || (filter >> 16 == datatype >> 16 && filter & datatype & 0xFFFF != 0);
        let found = self.ns_data(dirs).into_iter().map(|data| data.header).filter(|header| fits(header.datatype));
        let mut ids: Vec<u32> = found.map(|header| header.ns_data_id).collect();
        if ids.len() > max as usize {
            log::warn!(target: LOG, "{} files of SpotPass, and the program takes {max}", ids.len());
            ids.truncate(max as usize);
        }
        buffer.write(0, bytemuck::cast_slice(&ids))?;
        Ok(ids.len() as u16)
    }
    pub fn ns_data_header(&self, dirs: &UserDirs, id: u32) -> KResult<NsDataHeader> {
        self.find_ns_data(dirs, id).map(|data| data.header)
    }
    pub fn ns_data_header_info(&self, dirs: &UserDirs, id: u32, kind: u8, size: u32, buffer: &MappedBuffer) -> KResult {
        let info = self.ns_data_header(dirs, id)?.info(kind);
        // TODO of the C++: proper error code.
        let info = info.filter(|info| info.len() == size as usize).ok_or_else(|| {
            log::warn!(target: LOG, "{size:#X} bytes for type {kind} of the header");
            ResultCode::UNKNOWN
        })?;
        buffer.write(0, &info)
    }
    /// Copies `size` bytes of what comes after the header, and returns how many the file had.
    // TODO of the C++: proper error codes.
    pub fn read_ns_data(
        &self,
        dirs: &UserDirs,
        id: u32,
        offset: u64,
        size: u32,
        buffer: &MappedBuffer,
    ) -> KResult<u32> {
        let NsData { path, header } = self.find_ns_data(dirs, id)?;
        if offset.checked_add(size.into()).is_none_or(|end| end > header.payload_size.into()) {
            let all = header.payload_size;
            log::warn!(target: LOG, "NsData {id:#010X} has {all:#X} bytes, no {size:#X} at {offset:#X}");
            return Err(ResultCode::UNKNOWN);
        }
        let mut data = vec![0; check_size(size, buffer)?];
        let archive = self.open_ext_data(dirs).map_err(|_| ResultCode::UNKNOWN)?;
        let file = archive.open_file(&path.as_str().into(), Mode::READ_ONLY, 0);
        let read = file.and_then(|file| file.read(NsDataHeader::SIZE as u64 + offset, &mut data)).map_err(|code| {
            log::warn!(target: LOG, "Could not read the SpotPass file '{path}': {code:?}");
            ResultCode::UNKNOWN
        })?;
        buffer.write(0, &data)?;
        Ok(read as u32)
    }
}
