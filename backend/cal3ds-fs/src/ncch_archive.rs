// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (archive_ncch, archive_selfncch).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-ncch-container`: NCSD, NCCH and ExeFS container, code patches and external mods, SMDH, NCCH and SelfNCCH archives.
//!
//! `SelfNCCH` (the running title) and `NCCH` (any installed title).
//!
//! The error codes of what these archives cannot do were not checked on a console, unless they are from `errors`.

use crate::archive::{
    Archive, ArchiveDirectory, ArchiveFactory, ArchiveFile, ArchiveId, ArchivePath, Delays, FormatInfo, MediaType, Mode,
};
use crate::ncch::{ModSources, Ncch, Partition};
use crate::romfs::{self, RomFs, romfs_delays};
use crate::{LoadError, LoadResult, artic, errors, smdh, title_paths};
use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode, Settings};
use cal3ds_common::files::{self, RandomRead, UserDirs};
use cal3ds_net::artic::Client;
use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// What a title shows of itself. The loader fills it.
#[derive(Clone, Default)]
pub struct SelfNcchData {
    pub icon: Option<Arc<Vec<u8>>>,
    pub logo: Option<Arc<Vec<u8>>>,
    pub banner: Option<Arc<Vec<u8>>>,
    pub romfs: Option<Arc<dyn RomFs>>,
    pub update_romfs: Option<Arc<dyn RomFs>>,
}

/// Data by program id. It is a factory as well: `Arc<SelfNcch>` goes into the archive manager.
pub struct SelfNcch {
    titles: parking_lot::Mutex<std::collections::BTreeMap<u64, SelfNcchData>>,
    game_card_timing: Arc<AtomicBool>,
}
impl SelfNcch {
    /// `game_card_timing` is the setting `game_card_read_timing`, which its owner keeps up to date. A RomFS takes it when
    /// it is opened, for [`romfs_delays`](crate::romfs::romfs_delays).
    pub fn new(game_card_timing: Arc<AtomicBool>) -> Self {
        Self { titles: Default::default(), game_card_timing }
    }
    /// What is `None` in `data` stays as it was if the title is registered already.
    pub fn register(&self, program_id: u64, data: SelfNcchData) {
        let mut titles = self.titles.lock();
        if titles.contains_key(&program_id) {
            log::warn!("SelfNCCH: {program_id:016X} is registered once more");
        }
        let old = titles.entry(program_id).or_default();
        *old = SelfNcchData {
            icon: data.icon.or_else(|| old.icon.take()),
            logo: data.logo.or_else(|| old.logo.take()),
            banner: data.banner.or_else(|| old.banner.take()),
            romfs: data.romfs.or_else(|| old.romfs.take()),
            update_romfs: data.update_romfs.or_else(|| old.update_romfs.take()),
        };
    }
    pub fn factory(self: &Arc<Self>) -> Arc<dyn ArchiveFactory> {
        self.clone()
    }
}
impl ArchiveFactory for SelfNcch {
    fn name(&self) -> &'static str {
        "SelfNCCH"
    }
    /// The archive of a title that is not registered opens too, and has nothing in it.
    fn open(&self, _path: &ArchivePath, program_id: u64) -> KResult<Box<dyn Archive>> {
        let data = self.titles.lock().get(&program_id).cloned().unwrap_or_default();
        Ok(Box::new(SelfNcchArchive { data, game_card_timing: self.game_card_timing.clone() }))
    }
    fn format(&self, _path: &ArchivePath, _info: &FormatInfo, _program_id: u64, _buckets: (u32, u32)) -> KResult {
        log::error!("SelfNCCH: cannot be formatted");
        Err(errors::INVALID_PATH)
    }
    fn format_info(&self, _path: &ArchivePath, _program_id: u64) -> KResult<FormatInfo> {
        log::error!("SelfNCCH: has no format");
        Err(errors::INVALID_PATH)
    }
}

/// RomFS and ExeFS of the title itself, without its code.
struct SelfNcchArchive {
    data: SelfNcchData,
    game_card_timing: Arc<AtomicBool>,
}
impl SelfNcchArchive {
    fn romfs(&self, romfs: &Option<Arc<dyn RomFs>>) -> KResult<Box<dyn ArchiveFile>> {
        let romfs = romfs.clone().ok_or(errors::ROMFS_NOT_FOUND)?;
        Ok(romfs::file(romfs, romfs_delays(self.game_card_timing.load(Ordering::Relaxed))))
    }
    fn unsupported<T>(&self, what: &str, path: &ArchivePath) -> KResult<T> {
        log::error!("SelfNCCH: cannot {what} {path:?}");
        Err(errors::UNSUPPORTED_OPEN_FLAGS)
    }
}
impl Archive for SelfNcchArchive {
    fn name(&self) -> String {
        "SelfNCCHArchive".into()
    }
    /// Whatever the mode.
    fn open_file(&self, path: &ArchivePath, _mode: Mode, _attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        let [kind, rest @ ..] = binary_words::<3>(path)?;
        match kind {
            0 => self.romfs(&self.data.romfs),
            // Archive 0x2345678E has it.
            1 => {
                log::error!("SelfNCCH: the code cannot be read");
                Err(errors::COMMAND_NOT_ALLOWED)
            }
            2 => {
                let name = section_name(rest);
                let section = match name.as_str() {
                    "icon" => &self.data.icon,
                    "logo" => &self.data.logo,
                    "banner" => &self.data.banner,
                    _ => {
                        log::error!("SelfNCCH: there is no section {name:?} in an ExeFS");
                        return Err(errors::INVALID_PATH);
                    }
                };
                let data = section.clone().ok_or_else(|| {
                    log::warn!("SelfNCCH: the title has no {name}");
                    errors::EXEFS_SECTION_NOT_FOUND
                })?;
                Ok(Box::new(WholeFile(data)))
            }
            // Probably so: the RomFS of the update.
            5 => self.romfs(&self.data.update_romfs),
            _ => {
                log::error!("SelfNCCH: unknown kind of file {kind}");
                Err(errors::INVALID_PATH)
            }
        }
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        self.unsupported("open the directory", path)
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        self.unsupported("delete the file", path)
    }
    fn rename_file(&self, from: &ArchivePath, _to: &ArchivePath) -> KResult {
        self.unsupported("rename the file", from)
    }
    fn delete_directory(&self, path: &ArchivePath, _recursively: bool) -> KResult {
        self.unsupported("delete the directory", path)
    }
    fn create_file(&self, path: &ArchivePath, _size: u64, _attributes: u32) -> KResult {
        self.unsupported("create the file", path)
    }
    fn create_directory(&self, path: &ArchivePath, _attributes: u32) -> KResult {
        self.unsupported("create the directory", path)
    }
    fn rename_directory(&self, from: &ArchivePath, _to: &ArchivePath) -> KResult {
        self.unsupported("rename the directory", from)
    }
    fn free_bytes(&self) -> u64 {
        0
    }
}

/// `ExeFSSectionFile`: only all of it can be read, at once.
struct WholeFile(Arc<Vec<u8>>);
impl ArchiveFile for WholeFile {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        if offset != 0 {
            log::error!("SelfNCCH: a section is read from {offset:#x}, not from its start");
            return Err(errors::UNSUPPORTED_OPEN_FLAGS);
        }
        if out.len() != self.0.len() {
            log::error!("SelfNCCH: {:#x} bytes are read of a section of {:#x}", out.len(), self.0.len());
            return Err(errors::INCORRECT_EXEFS_READ_SIZE);
        }
        out.copy_from_slice(&self.0);
        Ok(out.len())
    }
    fn write(&self, _offset: u64, _data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        log::error!("SelfNCCH: a section cannot be written to");
        Err(errors::UNSUPPORTED_OPEN_FLAGS)
    }
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn set_size(&self, _size: u64) -> bool {
        false
    }
}

/// Content of a title that came in one file with the game: `BundledCias::open_content`.
pub type BundledContent = dyn Fn(MediaType, u64, usize) -> Option<Arc<dyn RandomRead>> + Send + Sync;

/// The open source replacement for the shared font, a RomFS with `cbf_std.bcfnt.lz`. ASCII is from Montserrat, the rest from
/// GNU Unifont, the symbols of the console are drawn by the authors of `citra_system_archives`. That of the C++ lacks 22
/// characters, "ん" among them; `tools/complete_shared_font.py` added them.
pub const SHARED_FONT: &[u8] = include_bytes!("ncch_archive/shared_font.romfs");

/// What the NCCH archive has to know of the rest. Its owner keeps it up to date; each file that is opened looks here.
pub struct NcchSources {
    /// For `is_new_3ds`, `apply_region_free_patch` and `external_mods`.
    pub settings: RwLock<Arc<Settings>>,
    /// The card in the slot.
    pub game_card: RwLock<Option<PathBuf>>,
    pub bundled: RwLock<Option<Box<BundledContent>>>,
}
impl Default for NcchSources {
    fn default() -> Self {
        Self {
            settings: RwLock::new(Arc::new(Settings::default())),
            game_card: RwLock::default(),
            bundled: RwLock::default(),
        }
    }
}
impl NcchSources {
    /// As [`ncch`], with what is in here.
    pub fn factory(
        self: &Arc<Self>,
        dirs: &UserDirs,
        artic: Option<Arc<Client>>,
        game_card_timing: Arc<AtomicBool>,
    ) -> Arc<dyn ArchiveFactory> {
        let titles = Arc::new(Titles::new(dirs, self, game_card_timing));
        Arc::new(NcchFactory { titles, artic: artic.map(|client| (client, Arc::default())) })
    }
    /// As [`read_shared_romfs`], with what is in here.
    pub fn read_shared_romfs(self: &Arc<Self>, dirs: &UserDirs, title_id: u64) -> KResult<Vec<u8>> {
        Titles::new(dirs, self, Arc::default()).read_shared_romfs(title_id)
    }
    /// The same, without the replacements.
    pub fn read_installed_romfs(self: &Arc<Self>, dirs: &UserDirs, title_id: u64) -> LoadResult<Vec<u8>> {
        let content = Content { media: Some(MediaType::Nand), title_id, index: 0 };
        read_whole(&*Titles::new(dirs, self, Arc::default()).installed_romfs(content)?)
    }
}
fn read_whole(romfs: &dyn RomFs) -> LoadResult<Vec<u8>> {
    let mut data = vec![0; usize::try_from(romfs.size()).map_err(|_| LoadError::Error)?];
    let read = romfs.read(0, &mut data);
    data.truncate(read);
    Ok(data)
}

/// Serves the open source replacements for system archives (Mii data, bad words, country list, shared font)
/// if the title is not installed. `game_card_timing` as for [`SelfNcch::new`].
///
/// With the default settings, no card and no bundle. The emulator itself uses [`NcchSources::factory`].
pub fn ncch(dirs: &UserDirs, artic: Option<Arc<Client>>, game_card_timing: Arc<AtomicBool>) -> Arc<dyn ArchiveFactory> {
    Arc::<NcchSources>::default().factory(dirs, artic, game_card_timing)
}
pub fn archive_path(title_id: u64, media: MediaType) -> ArchivePath {
    let mut path = title_id.to_le_bytes().to_vec();
    path.extend((media as u32).to_le_bytes());
    path.extend([0; 4]);
    ArchivePath::Binary(path)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum NcchPart {
    RomFs = 0,
    Code = 1,
    ExeFs = 2,
}
pub fn file_path(save_data: bool, content: u32, part: NcchPart, section: [u8; 8]) -> ArchivePath {
    let mut path: Vec<u8> = [save_data.into(), content, part as u32].into_iter().flat_map(u32::to_le_bytes).collect();
    path.extend(section);
    ArchivePath::Binary(path)
}
/// The whole RomFS of a title in the NAND, or its replacement, for services that need a shared resource.
/// [`romfs_file::find`](crate::romfs_file::find) finds the files in it.
pub fn read_shared_romfs(dirs: &UserDirs, title_id: u64) -> KResult<Vec<u8>> {
    Arc::<NcchSources>::default().read_shared_romfs(dirs, title_id)
}

/// A path of `N` words of 32 bits.
fn binary_words<const N: usize>(path: &ArchivePath) -> KResult<[u32; N]> {
    let ArchivePath::Binary(data) = path else {
        log::error!("the path of an NCCH must be binary, not {path:?}");
        return Err(errors::INVALID_PATH);
    };
    let words: Vec<u32> = data.as_chunks().0.iter().map(|&word| u32::from_le_bytes(word)).collect();
    words.try_into().ok().filter(|_| data.len() == N * 4).ok_or_else(|| {
        log::error!("the path of an NCCH has {} bytes instead of {}", data.len(), N * 4);
        errors::INVALID_PATH
    })
}
fn section_name(words: [u32; 2]) -> String {
    let bytes = words.map(u32::to_le_bytes).concat();
    let len = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..len]).into_owned()
}

/// Of a title; `media` is `None` for a number that stands for none.
#[derive(Clone, Copy)]
struct Content {
    media: Option<MediaType>,
    title_id: u64,
    index: u32,
}

/// Finds and opens content.
struct Titles {
    dirs: UserDirs,
    sources: Arc<NcchSources>,
    game_card_timing: Arc<AtomicBool>,
    /// [`title_paths::content_path`]; tests have one of their own.
    content_path: fn(&UserDirs, MediaType, u64, usize) -> PathBuf,
}
impl Titles {
    fn new(dirs: &UserDirs, sources: &Arc<NcchSources>, game_card_timing: Arc<AtomicBool>) -> Self {
        Self {
            dirs: dirs.clone(),
            sources: sources.clone(),
            game_card_timing,
            content_path: |dirs, media, title_id, index| title_paths::content_path(dirs, media, title_id, index, false),
        }
    }

    /// `GetTitleContent`: installed, or else from the bundle that is running.
    fn installed(&self, media: MediaType, title_id: u64, index: u32) -> Option<(Arc<dyn RandomRead>, PathBuf)> {
        let path = (self.content_path)(&self.dirs, media, title_id, index as usize);
        if files::exists(&path) {
            return Some((files::open_random(&path).ok()?, path));
        }
        let bundled = self.sources.bundled.read();
        // No path, so nothing beside the bundle counts for what is in it.
        Some((bundled.as_ref()?(media, title_id, index as usize)?, PathBuf::new()))
    }
    fn game_card(&self, title_id: u64) -> Option<(Arc<dyn RandomRead>, PathBuf)> {
        let path = self.sources.game_card.read().clone()?;
        let file = files::open_random(&path).ok()?;
        let title = Partition::open(file.clone(), 0).ok()?;
        (title.header.program_id() == title_id && !title.header.is_encrypted()).then_some((file, path))
    }

    fn open(&self, content: Content, settings: &Settings) -> LoadResult<(Ncch, ModSources)> {
        let Content { media, title_id, index } = content;
        let found = match media {
            Some(MediaType::GameCard) => self.game_card(title_id),
            Some(media) => {
                // Some system archives have another variant for the New 3DS.
                let new_3ds = settings.is_new_3ds.then(|| self.installed(media, title_id | 0x2000_0000, index));
                new_3ds.flatten().or_else(|| self.installed(media, title_id, index))
            }
            None => {
                log::error!("NCCH: unknown media type");
                None
            }
        };
        let (file, path) = found.ok_or(LoadError::Error)?;
        let mut ncch = Ncch::from_file(file, path, index)?;
        let mods = ncch.find_mods(&self.dirs, &settings.external_mods);
        Ok((ncch, mods))
    }

    fn installed_romfs(&self, content: Content) -> LoadResult<Arc<dyn RomFs>> {
        let settings = self.sources.settings.read().clone();
        let (ncch, mods) = self.open(content, &settings)?;
        ncch.romfs(Some(&mods))
    }
    fn romfs(&self, content: Content) -> KResult<Arc<dyn RomFs>> {
        self.installed_romfs(content).or_else(|_| self.replacement(content))
    }
    fn section(&self, content: Content, name: &str) -> LoadResult<Vec<u8>> {
        let settings = self.sources.settings.read().clone();
        let (ncch, mods) = self.open(content, &settings)?;
        let mut data = ncch.exefs_section_with(name, Some(&mods))?;
        // By the first four letters, as in the C++.
        if settings.apply_region_free_patch && name.starts_with("icon") {
            smdh::make_region_free(&mut data);
        }
        Ok(data)
    }

    /// Replacements for archives of the console that many games need, from <https://github.com/B3n30/citra_system_archives>.
    fn replacement(&self, content: Content) -> KResult<Arc<dyn RomFs>> {
        let embedded = |name: &str, data: &'static [u8]| -> KResult<Arc<dyn RomFs>> {
            log::warn!("{name} is not installed. An open source replacement is used");
            Ok(Arc::new(data))
        };
        let title_id = content.title_id;
        match title_id {
            _ if content.media == Some(MediaType::GameCard) => Err(errors::NOT_FOUND),
            0x0004_009B_0001_0202 => embedded("the Mii data", include_bytes!("ncch_archive/mii.romfs")),
            0x0004_009B_0001_0402 => embedded("the country list", include_bytes!("ncch_archive/country_list.romfs")),
            0x0004_00DB_0001_0302 => {
                embedded("the list of bad words", include_bytes!("ncch_archive/bad_word_list.romfs"))
            }
            // The general one, and those of China, Korea and Taiwan, whose text the replacement cannot show.
            0x0004_009B_0001_4002 | 0x0004_009B_0001_4102 | 0x0004_009B_0001_4202 | 0x0004_009B_0001_4302 => {
                embedded("the shared font", SHARED_FONT)
            }
            _ => Err(errors::NOT_FOUND),
        }
    }

    fn read_shared_romfs(&self, title_id: u64) -> KResult<Vec<u8>> {
        let romfs = self.romfs(Content { media: Some(MediaType::Nand), title_id, index: 0 })?;
        read_whole(&*romfs).map_err(|_| errors::NOT_FOUND)
    }
}

struct NcchFactory {
    titles: Arc<Titles>,
    artic: Option<(Arc<Client>, Arc<artic::Caches>)>,
}
impl ArchiveFactory for NcchFactory {
    fn name(&self) -> &'static str {
        "NCCH"
    }
    fn open(&self, path: &ArchivePath, _program_id: u64) -> KResult<Box<dyn Archive>> {
        if let Some((client, caches)) = &self.artic {
            return artic::open_archive(client, ArchiveId::Ncch, path, 0, caches, false);
        }
        let [low, high, media, _] = binary_words(path)?;
        let media = match media & 0xFF {
            0 => Some(MediaType::Nand),
            1 => Some(MediaType::Sdmc),
            2 => Some(MediaType::GameCard),
            _ => None,
        };
        let title_id = u64::from(high) << 32 | u64::from(low);
        Ok(Box::new(NcchArchive { titles: self.titles.clone(), title_id, media }))
    }
    fn format(&self, _path: &ArchivePath, _info: &FormatInfo, _program_id: u64, _buckets: (u32, u32)) -> KResult {
        log::error!("NCCH: cannot be formatted");
        Err(NOT_AUTHORIZED)
    }
    fn format_info(&self, _path: &ArchivePath, _program_id: u64) -> KResult<FormatInfo> {
        log::error!("NCCH: has no format");
        Err(ResultCode::UNKNOWN)
    }
    fn is_slow(&self) -> bool {
        self.artic.is_some()
    }
}

const NOT_AUTHORIZED: ResultCode = ResultCode::new(
    ErrorDescription::NotAuthorized as u32,
    ErrorModule::FS,
    ErrorSummary::NotSupported,
    ErrorLevel::Permanent,
);

struct NcchArchive {
    titles: Arc<Titles>,
    title_id: u64,
    media: Option<MediaType>,
}
impl NcchArchive {
    fn refuse<T>(&self, what: &str, path: &ArchivePath, code: ResultCode) -> KResult<T> {
        log::error!("NCCH {:016X}: cannot {what} {path:?}", self.title_id);
        Err(code)
    }
}
impl Archive for NcchArchive {
    fn name(&self) -> String {
        "NCCHArchive".into()
    }
    fn open_file(&self, path: &ArchivePath, _mode: Mode, _attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        // The first word says whether it is content or save data, which the C++ does not look at either.
        let [_, index, part, name @ ..] = binary_words::<5>(path)?;
        let romfs_file = |romfs| romfs::file(romfs, romfs_delays(self.titles.game_card_timing.load(Ordering::Relaxed)));
        let content = Content { media: self.media, title_id: self.title_id, index };
        let result = match part {
            0 => self.titles.romfs(content).map(romfs_file),
            1 | 2 => match self.titles.section(content, &section_name(name)) {
                Ok(data) => Ok(Box::new(NcchFile(data)) as Box<dyn ArchiveFile>),
                Err(_) => self.titles.replacement(content).map(romfs_file),
            },
            _ => {
                log::error!("NCCH: unknown kind of file {part}");
                self.titles.replacement(content).map(romfs_file)
            }
        };
        result.inspect_err(|_| log::debug!("NCCH {:016X}: there is no {path:?}", self.title_id))
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        self.refuse("open the directory", path, ResultCode::UNKNOWN)
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        let code = ResultCode::new(
            ErrorDescription::NoData as u32,
            ErrorModule::FS,
            ErrorSummary::Canceled,
            ErrorLevel::Status,
        );
        self.refuse("delete the file", path, code)
    }
    fn rename_file(&self, from: &ArchivePath, _to: &ArchivePath) -> KResult {
        self.refuse("rename the file", from, ResultCode::UNKNOWN)
    }
    fn delete_directory(&self, path: &ArchivePath, _recursively: bool) -> KResult {
        self.refuse("delete the directory", path, ResultCode::UNKNOWN)
    }
    fn create_file(&self, path: &ArchivePath, _size: u64, _attributes: u32) -> KResult {
        self.refuse("create the file", path, NOT_AUTHORIZED)
    }
    fn create_directory(&self, path: &ArchivePath, _attributes: u32) -> KResult {
        self.refuse("create the directory", path, ResultCode::UNKNOWN)
    }
    fn rename_directory(&self, from: &ArchivePath, _to: &ArchivePath) -> KResult {
        self.refuse("rename the directory", from, ResultCode::UNKNOWN)
    }
    fn free_bytes(&self) -> u64 {
        log::warn!("NCCH: asked for its free space");
        0
    }
}

/// `NCCHFile`: a section of the ExeFS, unpacked.
struct NcchFile(Vec<u8>);
impl ArchiveFile for NcchFile {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        // The C++ reads outside of the section if the offset is.
        Ok(RomFs::read(&self.0, offset, out))
    }
    fn write(&self, _offset: u64, _data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        // The code of the console is not known.
        log::error!("NCCH: a section cannot be written to");
        Ok(0)
    }
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn set_size(&self, _size: u64) -> bool {
        log::error!("NCCH: a section cannot be resized");
        false
    }
    /// `ExeFSDelayGenerator`, which has the numbers of the default.
    fn delays(&self) -> Delays {
        Delays::DEFAULT
    }
}

#[cfg(test)]
mod tests;
