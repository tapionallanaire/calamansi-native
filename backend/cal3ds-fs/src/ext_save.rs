// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/archive_extsavedata. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! Extra data of titles on the SD card, the shared one, and the one of BOSS.
//!
//! Each is a folder `extdata/<id>`, the shared one `extdata/shared/<id>`. Beside it are the sizes it was made with,
//! `<id>.format`, what BOSS has for it, `<id>.boss`, and its icon, `<id>.icon`. Not Azahar's places: native play has the
//! same data, `HostArchive` of `engine/core`.

use crate::archive::{
    Archive, ArchiveDirectory, ArchiveFactory, ArchiveFile, ArchiveId, ArchivePath, Delays, FormatInfo, MediaType, Mode,
};
use crate::artic::{self, Caches};
use crate::disk::{ParsedPath, SaveDataArchive};
use crate::errors;
use crate::save::{artic_done, artic_format_info, format_file, format_info_request, read_format_info, words};
use cal3ds_api::{KResult, ResultCode, StateError, StateReader, StateWriter};
use cal3ds_common::files::{self, HostFile, OpenMode, UserDirs, UserPath};
use cal3ds_net::artic::{Client, Request};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a console has for the high word of each shared id, whatever the game gives.
const SHARED_HIGH: u32 = 0x48000;

/// Reading is that of save data: nobody measured it here. Opening is the average of a New 3DS, measured with
/// <https://gist.github.com/FearlessTobi/929b68489f4abb2c6cf81d56970a20b4>.
const DELAYS: Delays = Delays { open_ns: 3_085_068, ..Delays::SAVE_DATA };

/// `which` is one of the three ext save data ids.
pub fn factory(dirs: &UserDirs, which: ArchiveId, artic: Option<Arc<Client>>) -> Arc<dyn ArchiveFactory> {
    let shared = which == ArchiveId::SharedExtSaveData;
    Arc::new(ExtSaveData { which, shared, saves: dirs.path(UserPath::Saves), artic, caches: Arc::default() })
}
pub fn binary_path(media: MediaType, id: u64) -> ArchivePath {
    let words = [media as u32, id as u32, (id >> 32) as u32];
    ArchivePath::Binary(words.iter().flat_map(|word| word.to_le_bytes()).collect())
}
/// The folder with the files of `id`. Shared ext save data is that of [`MediaType::Nand`].
pub fn path(dirs: &UserDirs, media: MediaType, id: u64) -> PathBuf {
    Target { media: media as u32, low: id as u32, high: (id >> 32) as u32 }
        .folder(&dirs.path(UserPath::Saves), media == MediaType::Nand)
}
/// `Format` of ext save data also stores the icon.
pub fn format_with_icon(
    dirs: &UserDirs,
    path: &ArchivePath,
    info: &FormatInfo,
    _program_id: u64,
    unknown: u8,
    icon: &[u8],
) -> KResult {
    create(dirs, None, path, info, unknown, 0, Some(icon))
}

/// `FormatAsExtData`. `path` is a [`binary_path`], and with [`MediaType::Nand`] in it the data is the shared one. What is
/// there already stays. `unknown` and `total_size` are for `artic`, which cannot do without an icon.
pub fn create(
    dirs: &UserDirs,
    artic: Option<&Client>,
    path: &ArchivePath,
    info: &FormatInfo,
    unknown: u8,
    total_size: u64,
    icon: Option<&[u8]>,
) -> KResult {
    let target = Target::new(path)?;
    if let Some(client) = artic {
        let Some(icon) = icon else {
            log::error!("a console makes no ext save data without an icon");
            return Err(ResultCode::UNKNOWN);
        };
        return artic_done(client.send(create_request(target, info, unknown, total_size, icon)));
    }
    let shared = target.media == MediaType::Nand as u32;
    let folder = target.folder(&dirs.path(UserPath::Saves), shared);
    let is_new = !files::exists(&folder);
    if let Err(error) = files::create_dir_all(&folder) {
        log::error!("could not create {}: {error}", folder.display());
    }
    // Data that is there keeps its sizes as well, unlike in the C++ and as in native play.
    if is_new {
        files::write_atomic(&format_file(&folder), bytemuck::bytes_of(info)).map_err(|error| {
            log::error!("could not write the format of {}: {error}", folder.display());
            ResultCode::UNKNOWN
        })?;
    }
    if let Some(icon) = icon {
        let icon_file = folder.with_extension("icon");
        if let Err(error) = HostFile::open(&icon_file, OpenMode::Write).and_then(|mut file| file.write_all(icon)) {
            log::error!("could not write {}: {error}", icon_file.display());
        }
    }
    Ok(())
}
/// `DeleteExtData`: files, sizes and icon. Fine if there are none.
pub fn delete(dirs: &UserDirs, artic: Option<&Client>, media: MediaType, unknown: u8, id: u64) -> KResult {
    if let Some(client) = artic {
        let target = Target { media: media as u32, low: id as u32, high: (id >> 32) as u32 };
        return artic_done(client.send(delete_request(target, unknown)));
    }
    if media == MediaType::GameCard {
        log::error!("no ext save data on a game card");
        return Err(ResultCode::UNKNOWN);
    }
    let path = path(dirs, media, id);
    if !files::exists(&path) {
        return Ok(());
    }
    files::delete_dir_all(&path).map_err(|error| {
        log::error!("could not delete {}: {error}", path.display());
        ResultCode::UNKNOWN
    })?;
    // Whichever of these there are.
    let _ = files::delete_dir_all(&path.with_extension("boss"));
    let _ = files::delete(&format_file(&path));
    let _ = files::delete(&path.with_extension("icon"));
    Ok(())
}

/// `ExtSaveDataArchivePath`.
#[derive(Clone, Copy)]
struct Target {
    media: u32,
    low: u32,
    high: u32,
}
impl Target {
    /// The C++ reads past the end of a path that is too short.
    fn new(path: &ArchivePath) -> KResult<Self> {
        let [media, low, high] = words(&path.as_binary()).ok_or_else(|| {
            log::error!("{path:?} does not name ext save data");
            errors::INVALID_PATH
        })?;
        Ok(Self { media, low, high })
    }
    /// Games give the high word of a shared id as they like, and there is one folder for all: the one that is there, or
    /// else the one with the word as given. `HostArchive::ext_data` of native play finds the same one.
    fn folder(self, saves: &Path, shared: bool) -> PathBuf {
        let extdata = saves.join("extdata");
        if !shared {
            return extdata.join(format!("{:08X}{:08X}", self.high, self.low));
        }
        let folder = |high: u32| extdata.join("shared").join(format!("{high:08X}{:08X}", self.low));
        [self.high, 0, SHARED_HIGH]
            .map(folder)
            .into_iter()
            .find(|f| files::exists(f))
            .unwrap_or_else(|| folder(self.high))
    }
    /// `ExtSaveDataInfo` of `fs:USER`.
    fn for_artic(self, unknown: u8) -> Vec<u8> {
        [[self.media as u8, unknown, 0, 0], self.low.to_le_bytes(), self.high.to_le_bytes(), [0; 4]].concat()
    }
}
fn create_request(target: Target, info: &FormatInfo, unknown: u8, total_size: u64, icon: &[u8]) -> Request {
    Request::new("FSUSER_CreateExtSaveData")
        .buffer(target.for_artic(unknown))
        .i32(info.directories as i32)
        .i32(info.files as i32)
        .i64(total_size as i64)
        .buffer(icon)
}
fn delete_request(target: Target, unknown: u8) -> Request {
    Request::new("FSUSER_DeleteExtSaveData").buffer(target.for_artic(unknown))
}

struct ExtSaveData {
    which: ArchiveId,
    shared: bool,
    /// [`UserPath::Saves`].
    saves: PathBuf,
    artic: Option<Arc<Client>>,
    caches: Arc<Caches>,
}
impl ExtSaveData {
    /// Bit of `PerfArticEventBits`.
    fn artic_event(&self) -> u32 {
        match self.which {
            ArchiveId::BossExtSaveData => 1 << 2,
            ArchiveId::SharedExtSaveData => 1 << 3,
            _ => 1 << 1,
        }
    }
}
impl ArchiveFactory for ExtSaveData {
    fn name(&self) -> &'static str {
        "ExtSaveData"
    }
    fn open(&self, path: &ArchivePath, _program_id: u64) -> KResult<Box<dyn Archive>> {
        if let Some(client) = &self.artic {
            let clear_on_close = self.which != ArchiveId::ExtSaveData;
            return artic::open_archive(client, self.which, path, self.artic_event(), &self.caches, clear_on_close);
        }
        let mut mount = Target::new(path)?.folder(&self.saves, self.shared);
        if !files::exists(&mount) {
            return Err(if self.shared { errors::NOT_FORMATTED } else { errors::NOT_FOUND_INVALID_STATE });
        }
        if self.which == ArchiveId::BossExtSaveData {
            // Data that native play made has none yet.
            mount.set_extension("boss");
            if let Err(error) = files::create_dir_all(&mount) {
                log::error!("could not create {}: {error}", mount.display());
            }
        }
        Ok(Box::new(ExtSaveDataArchive(SaveDataArchive { mount, delays: DELAYS, allow_zero_size_create: false })))
    }
    /// `fs:USER` has a call of its own for this, see [`create`].
    fn format(&self, _path: &ArchivePath, _info: &FormatInfo, _program_id: u64, _buckets: (u32, u32)) -> KResult {
        Err(ResultCode::unimplemented(cal3ds_api::ErrorModule::FS))
    }
    fn format_info(&self, path: &ArchivePath, _program_id: u64) -> KResult<FormatInfo> {
        match &self.artic {
            Some(client) => artic_format_info(client.send(format_info_request(self.which, path))),
            None => read_format_info(&Target::new(path)?.folder(&self.saves, self.shared)),
        }
    }
    fn is_slow(&self) -> bool {
        self.artic.is_some()
    }
}

/// Save data whose files keep the size they were made with. So none can be made empty or by opening it, and each opens to
/// read and write.
struct ExtSaveDataArchive(SaveDataArchive);
impl Archive for ExtSaveDataArchive {
    fn name(&self) -> String {
        format!("ExtSaveDataArchive: {}", self.0.mount.display())
    }
    fn open_file(&self, path: &ArchivePath, mode: Mode, attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        // A bad path counts first; the archive below reports it.
        if ParsedPath::new(path).is_some() && (mode.0 == 0 || mode.create() != 0) {
            log::error!("mode {:x} does not open {path:?} in ext save data", mode.0);
            return Err(errors::UNSUPPORTED_OPEN_FLAGS);
        }
        let file = self.0.open_file(path, Mode(3), attributes)?;
        Ok(Box::new(FixedSizeFile { size: file.size(), file }))
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        self.0.open_directory(path)
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        self.0.delete_file(path)
    }
    fn rename_file(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        self.0.rename_file(from, to)
    }
    fn delete_directory(&self, path: &ArchivePath, recursively: bool) -> KResult {
        self.0.delete_directory(path, recursively)
    }
    fn create_file(&self, path: &ArchivePath, size: u64, attributes: u32) -> KResult {
        self.0.create_file(path, size, attributes)
    }
    fn create_directory(&self, path: &ArchivePath, attributes: u32) -> KResult {
        self.0.create_directory(path, attributes)
    }
    fn rename_directory(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        self.0.rename_directory(from, to)
    }
    fn free_bytes(&self) -> u64 {
        self.0.free_bytes()
    }
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult {
        self.0.control(action, input, output)
    }
    fn open_delay_ns(&self) -> u64 {
        DELAYS.open_ns
    }
}

/// `FixSizeDiskFile`.
struct FixedSizeFile {
    file: Box<dyn ArchiveFile>,
    /// When it was opened.
    size: u64,
}
impl ArchiveFile for FixedSizeFile {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        self.file.read(offset, out)
    }
    fn write(&self, offset: u64, data: &[u8], flush: bool, update_time: bool) -> KResult<usize> {
        let left = self.size.checked_sub(offset).ok_or(errors::WRITE_BEYOND_END)?;
        if left == 0 {
            return Ok(0);
        }
        let len = data.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        self.file.write(offset, &data[..len], flush, update_time)
    }
    fn size(&self) -> u64 {
        self.file.size()
    }
    fn set_size(&self, _size: u64) -> bool {
        false
    }
    fn flush(&self) {
        self.file.flush();
    }
    fn close(&self) {
        self.file.close();
    }
    fn delays(&self) -> Delays {
        self.file.delays()
    }
    fn is_slow(&self) -> bool {
        self.file.is_slow()
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        self.file.is_cached(offset, len)
    }
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.size);
        self.file.save(w);
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.size = r.pod()?;
        self.file.load(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::TestDirs;
    use cal3ds_api::StateMode;
    use cal3ds_net::artic::Parameter;
    use errors::*;

    const INFO: FormatInfo =
        FormatInfo { total_size: 0, directories: 10, files: 0xABCD, duplicate_data: 0, padding: [0; 3] };
    const ID: u64 = 0x0000_00AB_0000_0C5A;
    const EXT: &str = "user/extdata";

    #[test]
    fn ext_save_data_is_created_and_deleted() {
        let dirs = TestDirs::new("ext");
        let [ext, boss] =
            [ArchiveId::ExtSaveData, ArchiveId::BossExtSaveData].map(|which| factory(&dirs.1, which, None));
        let id = binary_path(MediaType::Sdmc, ID);
        assert_eq!(id, ArchivePath::Binary(vec![1, 0, 0, 0, 0x5A, 0x0C, 0, 0, 0xAB, 0, 0, 0]));
        let folder = dirs.0.join(EXT).join("000000AB00000C5A");
        assert_eq!(path(&dirs.1, MediaType::Sdmc, ID), folder);
        assert_eq!(ext.open(&id, 0).err(), Some(NOT_FOUND_INVALID_STATE));
        assert_eq!(boss.open(&id, 0).err(), Some(NOT_FOUND_INVALID_STATE));
        assert_eq!(ext.format_info(&id, 0), Err(NOT_FORMATTED));
        assert_eq!(ext.format(&id, &INFO, 0, (0, 0)), Err(ResultCode(0xD8C0_47F4)));

        format_with_icon(&dirs.1, &id, &INFO, 0, 0, b"SMDH").unwrap();
        assert_eq!(std::fs::read(folder.with_extension("icon")).unwrap(), b"SMDH");
        assert_eq!(std::fs::read(folder.with_extension("format")).unwrap(), bytemuck::bytes_of(&INFO));
        assert_eq!((ext.format_info(&id, 0), boss.format_info(&id, 0)), (Ok(INFO), Ok(INFO)));

        for (factory, folder) in [(&ext, folder.clone()), (&boss, folder.with_extension("boss"))] {
            let archive = factory.open(&id, 0).unwrap();
            archive.create_file(&"/f".into(), 2, 0).unwrap();
            assert!(folder.join("f").exists());
            assert_eq!((archive.open_delay_ns(), archive.free_bytes()), (3_085_068, 32 << 20));
        }
        // Once more: files and sizes stay.
        create(&dirs.1, None, &id, &FormatInfo::default(), 0, 0, None).unwrap();
        assert!(folder.join("f").exists() && folder.with_extension("icon").exists());
        assert_eq!(ext.format_info(&id, 0), Ok(INFO));

        assert_eq!(delete(&dirs.1, None, MediaType::GameCard, 0, ID), Err(ResultCode::UNKNOWN));
        assert_eq!(delete(&dirs.1, None, MediaType::Nand, 0, ID), Ok(()));
        assert!(folder.exists());
        assert_eq!(delete(&dirs.1, None, MediaType::Sdmc, 0, ID), Ok(()));
        assert_eq!(std::fs::read_dir(dirs.0.join(EXT)).unwrap().count(), 0);

        let short = ArchivePath::Binary(vec![1; 11]);
        assert_eq!(ext.open(&short, 0).err(), Some(INVALID_PATH));
        assert_eq!(ext.format_info(&short, 0), Err(INVALID_PATH));
        assert_eq!(format_with_icon(&dirs.1, &short, &INFO, 0, 0, &[]), Err(INVALID_PATH));
    }

    #[test]
    fn shared_ext_save_data() {
        let dirs = TestDirs::new("shared");
        let shared = factory(&dirs.1, ArchiveId::SharedExtSaveData, None);
        let given = binary_path(MediaType::Nand, 0xF000_000B);
        let right = binary_path(MediaType::Nand, 0x0004_8000_F000_000B);
        assert_eq!(shared.open(&given, 0).err(), Some(NOT_FORMATTED));
        format_with_icon(&dirs.1, &given, &INFO, 0, 0, b"SMDH").unwrap();
        let folder = dirs.0.join(EXT).join("shared/00000000F000000B");
        // One folder, whatever the high word.
        for id in [0xF000_000B, 0x0004_8000_F000_000B, 0x7_F000_000B] {
            assert_eq!(path(&dirs.1, MediaType::Nand, id), folder);
        }
        assert!(folder.is_dir() && folder.with_extension("icon").exists());
        assert!(shared.open(&given, 0).is_ok() && shared.open(&right, 0).is_ok());
        assert_eq!((shared.format_info(&given, 0), shared.format_info(&right, 0)), (Ok(INFO), Ok(INFO)));
        std::fs::rename(&folder, folder.with_file_name("00048000F000000B")).unwrap();
        assert!(shared.open(&given, 0).is_ok(), "one that was made under the other word");
    }

    #[test]
    fn files_keep_their_size() {
        let dirs = TestDirs::new("fixed");
        let id = binary_path(MediaType::Sdmc, ID);
        format_with_icon(&dirs.1, &id, &INFO, 0, 0, &[]).unwrap();
        let archive = factory(&dirs.1, ArchiveId::ExtSaveData, None).open(&id, 0).unwrap();
        assert_eq!(archive.create_file(&"/none".into(), 0, 0), Err(UNSUPPORTED_OPEN_FLAGS));
        archive.create_file(&"/f".into(), 8, 0).unwrap();
        archive.create_directory(&"/d".into(), 0).unwrap();

        let open = |path: &str, mode| archive.open_file(&path.into(), Mode(mode), 0).map(drop).err();
        assert_eq!(open("f", 0), Some(INVALID_PATH));
        for mode in [0, 4, 6, 7] {
            assert_eq!(open("/f", mode), Some(UNSUPPORTED_OPEN_FLAGS), "{mode}");
        }
        assert_eq!(open("/none", 1), Some(FILE_NOT_FOUND));
        assert_eq!(open("/none/f", 1), Some(PATH_NOT_FOUND));
        assert_eq!(open("/d", 1), Some(UNEXPECTED_FILE_OR_DIRECTORY));
        assert_eq!(open("/f/g", 1), Some(UNEXPECTED_FILE_OR_DIRECTORY));

        // Opened to read, and written.
        let file = archive.open_file(&"/f".into(), Mode(1), 0).unwrap();
        assert_eq!(file.write(6, &[1, 2, 3], true, false), Ok(2));
        assert_eq!(file.write(8, &[1], true, false), Ok(0));
        assert_eq!(file.write(9, &[1], true, false), Err(WRITE_BEYOND_END));
        assert_eq!(file.write(u64::MAX, &[], true, false), Err(WRITE_BEYOND_END));
        assert_eq!((file.set_size(8), file.set_size(4), file.size()), (false, false, 8));
        let mut out = [9; 9];
        assert_eq!(file.read(0, &mut out), Ok(8));
        assert_eq!(out, [0, 0, 0, 0, 0, 0, 1, 2, 9]);
        assert_eq!(file.delays().open_ns, 3_085_068);
        assert_eq!(file.delays().read_ns(0x1000), 183 * 0x1000 + 524_879);
        assert_eq!(file.delays().read_ns(1), 631_826);

        // The size is part of a state, as in the C++.
        let mut state = Vec::new();
        file.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        file.close();
        std::fs::write(path(&dirs.1, MediaType::Sdmc, ID).join("f"), [5; 20]).unwrap();
        let mut file = archive.open_file(&"/f".into(), Mode(1), 0).unwrap();
        file.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        assert_eq!(file.write(9, &[1], true, false), Err(WRITE_BEYOND_END));
    }

    #[test]
    fn requests_to_the_console() {
        let target = Target::new(&binary_path(MediaType::Sdmc, ID)).unwrap();
        let info = vec![1, 7, 0, 0, 0x5A, 0x0C, 0, 0, 0xAB, 0, 0, 0, 0, 0, 0, 0];
        let request = create_request(target, &INFO, 7, u64::MAX, b"icon");
        let expected = [
            Parameter::Buffer(info.clone()),
            Parameter::I32(10),
            Parameter::I32(0xABCD),
            Parameter::I64(-1),
            Parameter::Buffer(b"icon".to_vec()),
        ];
        assert_eq!((request.method.as_str(), &request.parameters[..]), ("FSUSER_CreateExtSaveData", &expected[..]));
        let request = delete_request(target, 7);
        assert_eq!(request, Request::new("FSUSER_DeleteExtSaveData").buffer(info));
    }
}
