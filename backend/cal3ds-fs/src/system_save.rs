// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys/archive_systemsavedata. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! System save data in the NAND folder.

use crate::archive::{Archive, ArchiveFactory, ArchiveId, ArchivePath, Delays, FormatInfo};
use crate::artic::{self, Caches};
use crate::save::{SYSTEM_ID, artic_done, words};
use crate::{disk, errors};
use cal3ds_api::{KResult, ResultCode};
use cal3ds_common::files::{self, UserDirs, UserPath};
use cal3ds_net::artic::{Client, Request};
use std::path::PathBuf;
use std::sync::Arc;

/// `PerfArticEventBits::ARTIC_SYSTEM_SAVE_DATA`.
const ARTIC_EVENT: u32 = 1 << 4;

pub fn factory(dirs: &UserDirs) -> Arc<dyn ArchiveFactory> {
    factory_with_artic(dirs, None)
}
/// With `artic`, the save data of applications is on the console that runs the server, and that of the system is here.
pub fn factory_with_artic(dirs: &UserDirs, artic: Option<Arc<Client>>) -> Arc<dyn ArchiveFactory> {
    Arc::new(SystemSaveData { dirs: dirs.clone(), artic, caches: Arc::default() })
}
pub fn binary_path(high: u32, low: u32) -> ArchivePath {
    ArchivePath::Binary([high.to_le_bytes(), low.to_le_bytes()].concat())
}
/// What is missing in a path that is too short is 0.
pub fn path(dirs: &UserDirs, archive: &ArchivePath) -> PathBuf {
    let mut id = archive.as_binary();
    id.resize(id.len().max(8), 0);
    let [high, low] = words(&id).unwrap_or_default();
    // The low word is the outer folder.
    dirs.path(UserPath::Nand).join(format!("data/{SYSTEM_ID}/sysdata/{low:08X}/{high:08X}"))
}

/// What `CreateSystemSaveData` of `fs:USER` asks for. Only a real console looks at more than the id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NewSystemSave {
    pub high: u32,
    pub low: u32,
    pub total_size: u32,
    pub block_size: u32,
    pub directories: u32,
    pub files: u32,
    pub directory_buckets: u32,
    pub file_buckets: u32,
    pub duplicate_data: u8,
}
/// `FormatAsSysData`. What is there already stays.
pub fn create(dirs: &UserDirs, artic: Option<&Client>, new: &NewSystemSave) -> KResult {
    let archive = binary_path(new.high, new.low);
    if let Some(client) = artic.filter(|_| is_of_application(&archive)) {
        return artic_done(client.send(create_request(new)));
    }
    let path = path(dirs, &archive);
    files::create_dir_all(&path).map_err(|error| {
        log::error!("could not create {}: {error}", path.display());
        ResultCode::UNKNOWN
    })
}
fn create_request(new: &NewSystemSave) -> Request {
    let numbers = [
        new.high,
        new.low,
        new.total_size,
        new.block_size,
        new.directories,
        new.files,
        new.directory_buckets,
        new.file_buckets,
    ];
    let request = Request::new("FSUSER_CreateSysSaveData");
    numbers.into_iter().fold(request, |request, number| request.i32(number as i32)).i8(new.duplicate_data as i8)
}
/// `AllowArticSystemSaveData`.
fn is_of_application(archive: &ArchivePath) -> bool {
    matches!(archive, ArchivePath::Binary(id) if id.len() == 8 && id[6] & 2 != 0)
}

struct SystemSaveData {
    dirs: UserDirs,
    artic: Option<Arc<Client>>,
    caches: Arc<Caches>,
}
impl ArchiveFactory for SystemSaveData {
    fn name(&self) -> &'static str {
        "SystemSaveData"
    }
    fn open(&self, path: &ArchivePath, _program_id: u64) -> KResult<Box<dyn Archive>> {
        if let Some(client) = self.artic.as_ref().filter(|_| is_of_application(path)) {
            return artic::open_archive(client, ArchiveId::SystemSaveData, path, ARTIC_EVENT, &self.caches, false);
        }
        id_of(path)?;
        let folder = self::path(&self.dirs, path);
        if !files::exists(&folder) {
            return Err(errors::NOT_FOUND);
        }
        Ok(disk::save_archive(folder, Delays::SAVE_DATA))
    }
    fn format(&self, path: &ArchivePath, info: &FormatInfo, _program_id: u64, buckets: (u32, u32)) -> KResult {
        let [high, low] = id_of(path)?;
        let new = NewSystemSave {
            high,
            low,
            total_size: info.total_size,
            block_size: 0x1000,
            directories: info.directories,
            files: info.files,
            directory_buckets: buckets.0,
            file_buckets: buckets.1,
            duplicate_data: info.duplicate_data,
        };
        create(&self.dirs, self.artic.as_deref(), &new)
    }
    fn format_info(&self, path: &ArchivePath, _program_id: u64) -> KResult<FormatInfo> {
        log::error!("the format of system save data {path:?} is not implemented");
        Err(ResultCode::UNKNOWN)
    }
    fn is_slow(&self) -> bool {
        self.artic.is_some()
    }
}
/// High and low word. The C++ reads past the end of a path that is too short.
fn id_of(path: &ArchivePath) -> KResult<[u32; 2]> {
    words(&path.as_binary()).ok_or_else(|| {
        log::error!("{path:?} does not name system save data");
        errors::INVALID_PATH
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::TestDirs;
    use cal3ds_net::artic::Parameter;

    #[test]
    fn system_save_data() {
        let dirs = TestDirs::new("system");
        let factory = factory(&dirs.1);
        let id = binary_path(0x1A, 0x0001_00FB);
        assert_eq!(id, ArchivePath::Binary(vec![0x1A, 0, 0, 0, 0xFB, 0, 1, 0]));
        let folder = dirs.0.join("nand/data/00000000000000000000000000000000/sysdata/000100FB/0000001A");
        assert_eq!(path(&dirs.1, &id), folder);

        let info = FormatInfo::default();
        assert_eq!(factory.open(&id, 0).err(), Some(errors::NOT_FOUND));
        factory.format(&id, &info, 0, (0, 0)).unwrap();
        let archive = factory.open(&id, 0).unwrap();
        archive.create_file(&"/config".into(), 3, 0).unwrap();
        assert_eq!(std::fs::read(folder.join("config")).unwrap(), [0; 3]);
        // Unlike other save data it keeps its files.
        factory.format(&id, &info, 0, (0, 0)).unwrap();
        assert!(folder.join("config").exists());
        assert_eq!(factory.format_info(&id, 0), Err(ResultCode::UNKNOWN));
        assert!(!factory.is_slow());

        let short = ArchivePath::Binary(vec![0; 7]);
        assert_eq!(factory.open(&short, 0).err(), Some(errors::INVALID_PATH));
        assert_eq!(factory.format(&short, &info, 0, (0, 0)), Err(errors::INVALID_PATH));

        // A file where the folder should be.
        std::fs::write(folder.with_file_name("00000005"), []).unwrap();
        let new = NewSystemSave { high: 5, low: 0x0001_00FB, ..Default::default() };
        assert_eq!(create(&dirs.1, None, &new), Err(ResultCode::UNKNOWN));
    }

    #[test]
    fn requests_to_the_console() {
        assert!(is_of_application(&binary_path(0, 0x0002_0000)));
        assert!(!is_of_application(&binary_path(0x0002_0000, 0x0001_00FB)));
        assert!(!is_of_application(&ArchivePath::Binary(vec![0xFF; 9])));
        assert!(!is_of_application(&"/2345678".into()));
        let new = NewSystemSave {
            high: 1,
            low: 2,
            total_size: 3,
            block_size: 4,
            directories: 5,
            files: 6,
            directory_buckets: 7,
            file_buckets: 8,
            duplicate_data: 9,
        };
        let expected: Vec<_> = (1..=8).map(Parameter::I32).chain([Parameter::I8(9)]).collect();
        let request = create_request(&new);
        assert_eq!((request.method.as_str(), request.parameters), ("FSUSER_CreateSysSaveData", expected));
    }
}
