// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (archive_savedata, archive_source_sd_savedata, archive_other_savedata,
// secure_value_backend). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! Save data of the running title and of others, and secure values.
//!
//! Save data is the folder `savedata/<title id>`, with the sizes it was formatted for in `<title id>.format` beside it. A
//! title without the folder has save data that was never formatted, and the game then formats it. Not Azahar's place on
//! the SD card: native play has the same save, `HostArchive` of `engine/core`.

use crate::archive::{Archive, ArchiveFactory, ArchiveId, ArchivePath, Delays, FormatInfo, MediaType};
use crate::artic::{self, Caches};
use crate::{disk, errors};
use bytemuck::Zeroable;
use cal3ds_api::{KResult, ResultCode};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_net::artic::{Client, Request, Response};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The same on every emulated console, unlike on real ones.
pub const SYSTEM_ID: &str = "00000000000000000000000000000000";
pub const SDCARD_ID: &str = "00000000000000000000000000000000";

/// `PerfArticEventBits::ARTIC_SAVE_DATA`.
const ARTIC_EVENT: u32 = 1 << 0;

/// The three ids of save data on the SD card. With `artic` all of them go to the console that runs the server.
///
/// Use this instead of [`save_data`] and [`other_save_data`] with Artic: the three share what was read of the files, so that
/// a title does not get old data after it wrote its own save data through another id.
pub fn factories(dirs: &UserDirs, artic: Option<Arc<Client>>) -> [(ArchiveId, Arc<dyn ArchiveFactory>); 3] {
    let source = Arc::new(Source { saves: dirs.path(UserPath::Saves), artic, caches: Arc::default() });
    [ArchiveId::SaveData, ArchiveId::OtherSaveDataPermitted, ArchiveId::OtherSaveDataGeneral]
        .map(|id| (id, Arc::new(SaveData { id, source: source.clone() }) as Arc<dyn ArchiveFactory>))
}
/// `ArchiveFactory_SaveData`. `artic` redirects to the console that runs the server.
pub fn save_data(dirs: &UserDirs, artic: Option<Arc<Client>>) -> Arc<dyn ArchiveFactory> {
    let [(_, own), ..] = factories(dirs, artic);
    own
}
/// `0x567890B2` and `0x567890B4`.
pub fn other_save_data(dirs: &UserDirs, permitted: bool) -> Arc<dyn ArchiveFactory> {
    let [_, (_, of_permitted), (_, general)] = factories(dirs, None);
    if permitted { of_permitted } else { general }
}
pub fn save_data_path(dirs: &UserDirs, program_id: u64) -> PathBuf {
    folder(&dirs.path(UserPath::Saves), program_id)
}

fn folder(saves: &Path, program_id: u64) -> PathBuf {
    saves.join(format!("savedata/{program_id:016X}"))
}
/// Beside the folder of save data or ext save data: its [`FormatInfo`].
pub(crate) fn format_file(folder: &Path) -> PathBuf {
    folder.with_extension("format")
}

/// `ArchiveSource_SDSaveData`.
struct Source {
    /// [`UserPath::Saves`].
    saves: PathBuf,
    artic: Option<Arc<Client>>,
    caches: Arc<Caches>,
}
struct SaveData {
    id: ArchiveId,
    source: Arc<Source>,
}
impl SaveData {
    /// Whose save data it is.
    // The C++ has a TODO here: the storage info of the exheader should be checked first.
    fn title(&self, path: &ArchivePath, program_id: u64) -> KResult<u64> {
        if self.id == ArchiveId::SaveData {
            return Ok(program_id);
        }
        let words: Option<[u32; 3]> = match path {
            ArchivePath::Binary(data) if data.len() == 12 => words(data),
            _ => None,
        };
        let Some([media, low, high]) = words else {
            log::error!("{path:?} does not name save data");
            return Err(errors::INVALID_PATH);
        };
        if media == MediaType::GameCard as u32 {
            log::warn!("save data on a game card is not implemented");
            return Err(errors::GAMECARD_NOT_INSERTED);
        }
        if media != MediaType::Sdmc as u32 {
            log::error!("no save data on media type {media}");
            // This is strange, but the error code was verified with a real 3DS.
            return Err(errors::UNSUPPORTED_OPEN_FLAGS);
        }
        Ok(if self.id == ArchiveId::OtherSaveDataPermitted {
            // The path has the unique id, for an application.
            u64::from(low << 8) | 0x0004_0000_0000_0000
        } else {
            u64::from(low) | u64::from(high) << 32
        })
    }
    /// The id that the console gets to format and to ask for sizes: the C++ gives it the permitted one for both others.
    fn artic_id(&self) -> ArchiveId {
        if self.id == ArchiveId::SaveData { self.id } else { ArchiveId::OtherSaveDataPermitted }
    }
}
impl ArchiveFactory for SaveData {
    fn name(&self) -> &'static str {
        match self.id {
            ArchiveId::SaveData => "SaveData",
            ArchiveId::OtherSaveDataPermitted => "OtherSaveDataPermitted",
            _ => "OtherSaveDataGeneral",
        }
    }
    fn open(&self, path: &ArchivePath, program_id: u64) -> KResult<Box<dyn Archive>> {
        let title = self.title(path, program_id)?;
        if let Some(client) = &self.source.artic {
            let clear_on_close = self.id != ArchiveId::SaveData;
            return artic::open_archive(client, self.id, path, ARTIC_EVENT, &self.source.caches, clear_on_close);
        }
        let folder = folder(&self.source.saves, title);
        if !files::exists(&folder) {
            // The game then makes the files and folders that it expects.
            return Err(errors::NOT_FORMATTED);
        }
        Ok(disk::save_archive(folder, Delays::SAVE_DATA))
    }
    fn format(&self, path: &ArchivePath, info: &FormatInfo, program_id: u64, buckets: (u32, u32)) -> KResult {
        if self.id == ArchiveId::OtherSaveDataPermitted {
            log::error!("tried to format save data of a permitted title");
            return Err(errors::INVALID_PATH);
        }
        let title = self.title(path, program_id)?;
        if let Some(client) = &self.source.artic {
            self.source.caches.clear();
            return artic_done(client.send(format_request(self.artic_id(), path, info, buckets)));
        }
        let folder = folder(&self.source.saves, title);
        if files::exists(&folder)
            && let Err(error) = files::delete_dir_all(&folder)
        {
            log::error!("could not empty {}: {error}", folder.display());
        }
        if let Err(error) = files::create_dir_all(&folder) {
            log::error!("could not create {}: {error}", folder.display());
        }
        // In one step: the app may be killed at any time, and with half a file the save data has no sizes.
        let metadata = format_file(&folder);
        files::write_atomic(&metadata, bytemuck::bytes_of(info)).map_err(|error| {
            log::error!("could not write {}: {error}", metadata.display());
            errors::INSUFFICIENT_SPACE
        })
    }
    fn format_info(&self, path: &ArchivePath, program_id: u64) -> KResult<FormatInfo> {
        let title = self.title(path, program_id)?;
        match &self.source.artic {
            Some(client) => artic_format_info(client.send(format_info_request(self.artic_id(), path))),
            None => read_format_info(&folder(&self.source.saves, title)),
        }
    }
    /// The C++ forgot the general one, which then waited for the network on the emulation thread.
    fn is_slow(&self) -> bool {
        self.source.artic.is_some()
    }
}

/// Little-endian words at the start of `bytes`, or `None` if there are fewer.
pub(crate) fn words<const N: usize>(bytes: &[u8]) -> Option<[u32; N]> {
    let words = bytes.as_chunks().0.get(..N)?;
    Some(std::array::from_fn(|i| u32::from_le_bytes(words[i])))
}
/// Of the data in `folder`. What is missing in a file that is too short is 0, and all of it if there is no file, as in
/// native play: told that its save was never formatted, the game would format it, and lose it.
pub(crate) fn read_format_info(folder: &Path) -> KResult<FormatInfo> {
    if !files::exists(folder) {
        return Err(errors::NOT_FORMATTED);
    }
    let path = format_file(folder);
    let data = files::read(&path).unwrap_or_else(|error| {
        log::error!("could not read {}: {error}", path.display());
        Vec::new()
    });
    let mut info = FormatInfo::zeroed();
    let len = data.len().min(size_of::<FormatInfo>());
    bytemuck::bytes_of_mut(&mut info)[..len].copy_from_slice(&data[..len]);
    Ok(info)
}

// Artic Base: what the factories ask of the console.

/// `ArticArchive::BuildFSPath`: kind, size and bytes. Text gets its terminator back, and an empty path has one as well.
pub(crate) fn artic_path(path: &ArchivePath) -> Vec<u8> {
    let mut data = path.as_binary();
    let terminator = match path {
        ArchivePath::Invalid | ArchivePath::Binary(_) => 0,
        ArchivePath::Empty | ArchivePath::Char(_) => 1,
        ArchivePath::Wide(_) => 2,
    };
    data.resize(data.len() + terminator, 0);
    [&path.kind().to_le_bytes()[..], &(data.len() as u32).to_le_bytes(), &data].concat()
}
/// `ArticArchive::RespResult`, for a method that gives nothing but its result.
pub(crate) fn artic_done(response: Option<Response>) -> KResult {
    match response.map(|response| ResultCode(response.result as u32)) {
        Some(ResultCode::SUCCESS) => Ok(()),
        code => Err(code.unwrap_or(ResultCode::UNKNOWN)),
    }
}
pub(crate) fn format_info_request(id: ArchiveId, path: &ArchivePath) -> Request {
    Request::new("FSUSER_GetFormatInfo").i32(id as i32).buffer(artic_path(path))
}
pub(crate) fn artic_format_info(response: Option<Response>) -> KResult<FormatInfo> {
    let response = response.ok_or(ResultCode::UNKNOWN)?;
    let code = ResultCode(response.result as u32);
    if code.is_error() { Err(code) } else { response.value(0).ok_or(ResultCode::UNKNOWN) }
}
fn format_request(id: ArchiveId, path: &ArchivePath, info: &FormatInfo, buckets: (u32, u32)) -> Request {
    Request::new("FSUSER_FormatSaveData")
        .i32(id as i32)
        .buffer(artic_path(path))
        // In blocks.
        .i32((info.total_size / 512) as i32)
        .i32(info.directories as i32)
        .i32(info.files as i32)
        .i32(buckets.0 as i32)
        .i32(buckets.1 as i32)
        .i8(info.duplicate_data as i8)
}

/// Where `fs:USER` keeps secure values.
pub trait SecureValueBackend: Send + Sync {
    /// Exists, value.
    fn obsolete_get(&self, slot: u32, title_unique_id: u32, title_variation: u8) -> KResult<(bool, u64)>;
    fn obsolete_set(&self, slot: u32, title_unique_id: u32, title_variation: u8, value: u64) -> KResult;
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult;
    /// Exists, belongs to a game card, value.
    fn get_this(&self, slot: u32) -> KResult<(bool, bool, u64)>;
    fn set_this(&self, slot: u32, value: u64) -> KResult;
    fn is_slow(&self) -> bool {
        false
    }
}
/// Keeps nothing, as in the C++: each value can be set, and none exists.
pub fn default_secure_values(_dirs: &UserDirs) -> Arc<dyn SecureValueBackend> {
    Arc::new(NoSecureValues)
}
struct NoSecureValues;
impl SecureValueBackend for NoSecureValues {
    fn obsolete_get(&self, slot: u32, title_unique_id: u32, _title_variation: u8) -> KResult<(bool, u64)> {
        log::warn!("secure value {slot:#x} of title {title_unique_id:#x} is not implemented");
        Ok((false, 0))
    }
    fn obsolete_set(&self, slot: u32, title_unique_id: u32, _title_variation: u8, value: u64) -> KResult {
        log::warn!("secure value {slot:#x} = {value:#018x} of title {title_unique_id:#x} is not kept");
        Ok(())
    }
    fn control(&self, action: u32, input: &[u8], output: &mut [u8]) -> KResult {
        let (input, output) = (input.len(), output.len());
        log::warn!("control {action:#010x} of secure saves is not implemented, {input:#x} bytes in, {output:#x} out");
        Ok(())
    }
    fn get_this(&self, slot: u32) -> KResult<(bool, bool, u64)> {
        log::warn!("secure value {slot:#x} is not implemented");
        Ok((false, true, 0))
    }
    fn set_this(&self, slot: u32, value: u64) -> KResult {
        log::warn!("secure value {slot:#x} = {value:#018x} is not kept");
        Ok(())
    }
}

/// The emulator's folders for one test, gone at its end.
#[cfg(test)]
pub(crate) struct TestDirs(pub PathBuf, pub UserDirs);
#[cfg(test)]
impl TestDirs {
    pub fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("cal3ds-archives-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root.clone(), UserDirs::new(root))
    }
}
#[cfg(test)]
impl Drop for TestDirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::Mode;
    use cal3ds_net::artic::Parameter;

    const TITLE: u64 = 0x0004_0000_0F70_0A00;
    const DATA: &str = "user/savedata";
    const NAME: &str = "000400000F700A00";
    const INFO: FormatInfo =
        FormatInfo { total_size: 0x8_0000, directories: 10, files: 0x1_0002, duplicate_data: 1, padding: [0; 3] };

    fn binary(words: &[u32]) -> ArchivePath {
        ArchivePath::Binary(words.iter().flat_map(|word| word.to_le_bytes()).collect())
    }
    fn error<T>(result: KResult<T>) -> ResultCode {
        result.err().expect("an error")
    }

    #[test]
    fn save_data_is_formatted_and_opened() {
        let dirs = TestDirs::new("save");
        let factory = save_data(&dirs.1, None);
        let path = ArchivePath::Empty;
        assert_eq!(save_data_path(&dirs.1, TITLE), dirs.0.join(DATA).join(NAME));
        assert_eq!(error(factory.open(&path, TITLE)), errors::NOT_FORMATTED);
        assert_eq!(error(factory.format_info(&path, TITLE)), errors::NOT_FORMATTED);

        factory.format(&path, &INFO, TITLE, (1, 2)).unwrap();
        // Numbers in little endian, and nothing else in the folder.
        assert_eq!(
            std::fs::read(dirs.0.join(DATA).join(NAME.to_owned() + ".format")).unwrap(),
            [0, 0, 8, 0, 10, 0, 0, 0, 2, 0, 1, 0, 1, 0, 0, 0]
        );
        assert_eq!(std::fs::read_dir(dirs.0.join(DATA)).unwrap().count(), 2);
        assert_eq!(factory.format_info(&path, TITLE), Ok(INFO));

        let archive = factory.open(&path, TITLE).unwrap();
        archive.create_file(&"/main".into(), 4, 0).unwrap();
        let file = archive.open_file(&"/main".into(), Mode(3), 0).unwrap();
        assert_eq!(file.delays(), Delays::SAVE_DATA);
        file.write(0, b"save", true, false).unwrap();
        file.close();
        assert_eq!(std::fs::read(dirs.0.join(DATA).join(NAME).join("main")).unwrap(), b"save");
        assert_eq!(error(factory.open(&path, TITLE + 0x100)), errors::NOT_FORMATTED);

        // Formatting again empties it.
        factory.format(&path, &FormatInfo::zeroed(), TITLE, (0, 0)).unwrap();
        assert!(!dirs.0.join(DATA).join(NAME).join("main").exists());
        assert_eq!(factory.format_info(&path, TITLE), Ok(FormatInfo::zeroed()));
        assert!(!factory.is_slow());
    }

    /// What a kill leaves behind while the sizes are written, and what an old version may have left.
    #[test]
    fn interrupted_metadata() {
        let dirs = TestDirs::new("metadata");
        let factory = save_data(&dirs.1, None);
        factory.format(&ArchivePath::Empty, &INFO, TITLE, (1, 2)).unwrap();
        let metadata = dirs.0.join(DATA).join(NAME.to_owned() + ".format");
        std::fs::write(metadata.with_extension("format.cal3ds_tmp"), [9; 5]).unwrap();
        assert_eq!(factory.format_info(&ArchivePath::Empty, TITLE), Ok(INFO));
        factory.format(&ArchivePath::Empty, &INFO, TITLE, (1, 2)).unwrap();
        assert!(!metadata.with_extension("format.cal3ds_tmp").exists());

        std::fs::write(&metadata, [0, 0, 8, 0, 10]).unwrap();
        let short = FormatInfo { total_size: 0x8_0000, directories: 10, ..FormatInfo::zeroed() };
        assert_eq!(factory.format_info(&ArchivePath::Empty, TITLE), Ok(short));

        // Without the file the save is still there, not one to format.
        std::fs::remove_file(&metadata).unwrap();
        assert_eq!(factory.format_info(&ArchivePath::Empty, TITLE), Ok(FormatInfo::zeroed()));
        assert!(factory.open(&ArchivePath::Empty, TITLE).is_ok());

        // A folder in its place is an error, and nothing stays.
        std::fs::create_dir_all(metadata.join("x")).unwrap();
        let result = factory.format(&ArchivePath::Empty, &INFO, TITLE, (1, 2));
        assert_eq!(result, Err(errors::INSUFFICIENT_SPACE));
        assert!(!metadata.with_extension("format.cal3ds_tmp").exists());
    }

    #[test]
    fn save_data_of_others() {
        let dirs = TestDirs::new("other");
        let [own, permitted, general] = factories(&dirs.1, None).map(|(_, factory)| factory);
        own.format(&ArchivePath::Empty, &INFO, TITLE, (1, 2)).unwrap();

        // The top byte of the unique id falls out, as in the 32-bit shift of the C++.
        for path in [binary(&[1, 0x000F_700A, 0]), binary(&[1, 0xAB0F_700A, 7])] {
            assert!(permitted.open(&path, 0).is_ok());
            assert_eq!(permitted.format_info(&path, 0), Ok(INFO));
            assert_eq!(permitted.format(&path, &INFO, 0, (0, 0)), Err(errors::INVALID_PATH));
        }
        let path = binary(&[1, TITLE as u32, (TITLE >> 32) as u32]);
        assert!(general.open(&path, 0).is_ok());
        assert_eq!(general.format_info(&path, 0), Ok(INFO));
        let other = binary(&[1, 5, 6]);
        assert_eq!(error(general.open(&other, TITLE)), errors::NOT_FORMATTED);
        general.format(&other, &INFO, TITLE, (0, 0)).unwrap();
        assert!(save_data_path(&dirs.1, 0x6_0000_0005).is_dir());

        let bad = [
            (binary(&[0, 5, 6]), errors::UNSUPPORTED_OPEN_FLAGS),
            (binary(&[3, 5, 6]), errors::UNSUPPORTED_OPEN_FLAGS),
            (binary(&[2, 5, 6]), errors::GAMECARD_NOT_INSERTED),
            (binary(&[1, 5]), errors::INVALID_PATH),
            (binary(&[1, 5, 6, 0]), errors::INVALID_PATH),
            ("/twelve char".into(), errors::INVALID_PATH),
            (ArchivePath::Empty, errors::INVALID_PATH),
        ];
        for (path, expected) in bad {
            assert_eq!(error(general.format(&path, &INFO, TITLE, (0, 0))), expected, "{path:?}");
            for factory in [&permitted, &general] {
                assert_eq!(error(factory.open(&path, TITLE)), expected, "{path:?}");
                assert_eq!(error(factory.format_info(&path, TITLE)), expected, "{path:?}");
            }
        }
        assert!(other_save_data(&dirs.1, true).name().ends_with("Permitted"));
        assert!(other_save_data(&dirs.1, false).name().ends_with("General"));
    }

    #[test]
    fn requests_to_the_console() {
        assert_eq!(artic_path(&ArchivePath::Empty), [1, 0, 0, 0, 1, 0, 0, 0, 0]);
        assert_eq!(artic_path(&ArchivePath::Binary(vec![7, 8])), [2, 0, 0, 0, 2, 0, 0, 0, 7, 8]);
        assert_eq!(artic_path(&"/a".into()), [3, 0, 0, 0, 3, 0, 0, 0, b'/', b'a', 0]);
        assert_eq!(artic_path(&ArchivePath::Wide(vec![0x2F])), [4, 0, 0, 0, 4, 0, 0, 0, 0x2F, 0, 0, 0]);
        assert_eq!(artic_path(&ArchivePath::Invalid), [0; 8]);

        let request = format_request(ArchiveId::SaveData, &ArchivePath::Empty, &INFO, (3, 5));
        let numbers = [0x400, 10, 0x1_0002, 3, 5].map(Parameter::I32);
        let mut expected = vec![Parameter::I32(4), Parameter::Buffer(artic_path(&ArchivePath::Empty))];
        expected.extend(numbers);
        expected.push(Parameter::I8(1));
        assert_eq!((request.method.as_str(), request.parameters), ("FSUSER_FormatSaveData", expected));
        let id = Parameter::I32(0x5678_90B4);
        assert_eq!(format_info_request(ArchiveId::OtherSaveDataPermitted, &ArchivePath::Empty).parameters[0], id);

        let response =
            |code: u32, data: &[u8]| Some(Response { result: code as i32, buffers: vec![(0, data.to_vec())] });
        assert_eq!(artic_done(response(0, &[])), Ok(()));
        assert_eq!(artic_done(response(0xC8A0_4554, &[])), Err(errors::NOT_FORMATTED));
        assert_eq!(artic_done(None), Err(ResultCode::UNKNOWN));
        assert_eq!(artic_format_info(response(0, bytemuck::bytes_of(&INFO))), Ok(INFO));
        assert_eq!(artic_format_info(response(0, &[0; 15])), Err(ResultCode::UNKNOWN));
        assert_eq!(artic_format_info(response(0xC8A0_4554, &[0; 16])), Err(errors::NOT_FORMATTED));
        assert_eq!(artic_format_info(None), Err(ResultCode::UNKNOWN));
    }

    #[test]
    fn no_secure_value_exists() {
        let dirs = TestDirs::new("secure");
        let values = default_secure_values(&dirs.1);
        assert_eq!((values.obsolete_set(0x1000, 5, 0, 7), values.set_this(0x1000, 7)), (Ok(()), Ok(())));
        assert_eq!(values.obsolete_get(0x1000, 5, 0), Ok((false, 0)));
        assert_eq!(values.get_this(0x1000), Ok((false, true, 0)));
        let mut output = [5; 4];
        assert_eq!(values.control(0, &[1], &mut output), Ok(()));
        assert_eq!((output, values.is_slow()), ([5; 4], false));
    }
}
