// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (archive_sdmc, archive_sdmcwriteonly, archive_nand).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! The SD card and the NAND partitions as folders. The console treats both alike, with other results than for save data.

use crate::archive::{
    Archive, ArchiveDirectory, ArchiveFactory, ArchiveFile, ArchiveId, ArchivePath, Delays, FormatInfo, Mode,
};
use crate::disk::{self, HostStatus, ParsedPath, SaveDataArchive};
use crate::errors;
use cal3ds_api::{ErrorModule, KResult, ResultCode};
use cal3ds_common::files::{self, UserDirs, UserPath};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `Sdmc`, `SdmcWriteOnly` and the three NAND ids.
///
/// Makes the folder. The C++ leaves an id out if it cannot, and the two of the SD card without `use_virtual_sd`:
/// [`available_factory`] is for that.
pub fn factory(dirs: &UserDirs, which: ArchiveId, _program_id: u64) -> Arc<dyn ArchiveFactory> {
    let factory = Fat { which, mount: mount(dirs, which) };
    if let Err(error) = files::create_dir_all(&factory.mount) {
        log::error!("could not create {}: {error}", factory.mount.display());
    }
    Arc::new(factory)
}
/// [`factory`], or `None` if the guest is not to find this archive at all (`Initialize`).
pub fn available_factory(dirs: &UserDirs, which: ArchiveId, use_virtual_sd: bool) -> Option<Arc<dyn ArchiveFactory>> {
    if matches!(which, ArchiveId::Sdmc | ArchiveId::SdmcWriteOnly) && !use_virtual_sd {
        log::warn!("the SD card is switched off in the settings");
        return None;
    }
    let factory = factory(dirs, which, 0);
    files::is_dir(&mount(dirs, which)).then_some(factory)
}
fn mount(dirs: &UserDirs, which: ArchiveId) -> PathBuf {
    match which {
        ArchiveId::NandRw => dirs.path(UserPath::Nand).join("rw"),
        ArchiveId::NandRo | ArchiveId::NandRoW => dirs.path(UserPath::Nand).join("ro"),
        _ => dirs.path(UserPath::Sdmc),
    }
}

/// The factory, and the archive it opens.
#[derive(Clone)]
struct Fat {
    which: ArchiveId,
    mount: PathBuf,
}
impl Fat {
    fn is_sd(&self) -> bool {
        matches!(self.which, ArchiveId::Sdmc | ArchiveId::SdmcWriteOnly)
    }
    /// Nobody measured the NAND.
    fn delays(&self) -> Delays {
        if self.is_sd() { Delays::SAVE_DATA } else { Delays::DEFAULT }
    }
    /// The C++ means to refuse these too, but its archive forgets that it is the read-only one.
    fn check_writable(&self) -> KResult {
        if self.which == ArchiveId::NandRo { Err(errors::INVALID_OPEN_FLAGS) } else { Ok(()) }
    }
    fn parse(path: &ArchivePath) -> KResult<ParsedPath> {
        ParsedPath::new(path).ok_or_else(|| {
            log::error!("invalid path {path:?}");
            errors::INVALID_PATH
        })
    }
    /// Path on the host. `result` says what the guest gets for each status, or that it goes on.
    fn find(&self, path: &ParsedPath, result: impl Fn(HostStatus) -> KResult) -> KResult<PathBuf> {
        let host = path.host_path(&self.mount);
        let status = path.status(&self.mount);
        result(status).inspect_err(|_| log::debug!("{}: {status:?}", host.display()))?;
        Ok(host)
    }
    /// What does not depend on whether it is save data or a card. Its results are the same for both.
    fn common(&self) -> SaveDataArchive {
        SaveDataArchive { mount: self.mount.clone(), delays: self.delays(), allow_zero_size_create: true }
    }
}
fn log_failure<T>(result: std::io::Result<T>, path: &Path, code: ResultCode) -> KResult<T> {
    result.map_err(|error| {
        log::error!("{}: {error}", path.display());
        code
    })
}

impl ArchiveFactory for Fat {
    fn name(&self) -> &'static str {
        match self.which {
            ArchiveId::SdmcWriteOnly => "SDMCWriteOnly",
            ArchiveId::NandRw => "NAND RW",
            ArchiveId::NandRo => "NAND RO",
            ArchiveId::NandRoW => "NAND RO W",
            _ => "SDMC",
        }
    }
    fn open(&self, _path: &ArchivePath, _program_id: u64) -> KResult<Box<dyn Archive>> {
        Ok(Box::new(self.clone()))
    }
    fn format(&self, _path: &ArchivePath, _info: &FormatInfo, _program_id: u64, _buckets: (u32, u32)) -> KResult {
        if self.which == ArchiveId::Sdmc {
            // Nobody wants to lose the card, so it only looks as if.
            return Ok(());
        }
        log::error!("tried to format {}", ArchiveFactory::name(self));
        Err(if self.is_sd() { ResultCode::UNKNOWN } else { ResultCode::unimplemented(ErrorModule::FS) })
    }
    fn format_info(&self, _path: &ArchivePath, _program_id: u64) -> KResult<FormatInfo> {
        log::error!("the format of {} is not implemented", ArchiveFactory::name(self));
        Err(if self.is_sd() { ResultCode::UNKNOWN } else { ResultCode::unimplemented(ErrorModule::FS) })
    }
}

impl Archive for Fat {
    fn name(&self) -> String {
        format!("{}: {}", ArchiveFactory::name(self), self.mount.display())
    }
    fn open_file(&self, path: &ArchivePath, mut mode: Mode, _attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        log::debug!("open {path:?} with mode {:x}", mode.0);
        match self.which {
            // It can always be read.
            ArchiveId::Sdmc => mode.set_read(1),
            ArchiveId::SdmcWriteOnly if mode.read() != 0 => {
                log::error!("{path:?} cannot be opened to read");
                return Err(errors::INVALID_READ_FLAG);
            }
            _ if mode != Mode::READ_ONLY => self.check_writable()?,
            _ => {}
        }
        let path = Self::parse(path)?;
        if mode.0 == 0 || (mode.create() != 0 && mode.write() == 0) {
            log::error!("mode {:x} opens nothing", mode.0);
            return Err(errors::INVALID_OPEN_FLAGS);
        }
        let host = self.find(&path, |status| match status {
            HostStatus::FileFound => Ok(()),
            HostStatus::NotFound if mode.create() != 0 => Ok(()),
            HostStatus::DirectoryFound => Err(errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC),
            _ => Err(errors::NOT_FOUND),
        })?;
        if mode.create() != 0 && !files::exists(&host) {
            // If it fails, so does opening it.
            let _ = files::create_empty(&host);
        }
        log_failure(disk::open_file(&host, mode, self.delays()), &host, errors::NOT_FOUND)
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        if self.which == ArchiveId::SdmcWriteOnly {
            log::error!("{path:?} cannot be listed");
            return Err(errors::UNSUPPORTED_OPEN_FLAGS);
        }
        let host = self.find(&Self::parse(path)?, |status| match status {
            HostStatus::DirectoryFound => Ok(()),
            HostStatus::FileInPath => Err(errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC),
            _ => Err(errors::NOT_FOUND),
        })?;
        log_failure(disk::open_directory(&host), &host, errors::NOT_FOUND)
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        self.check_writable()?;
        let host = self.find(&Self::parse(path)?, |status| match status {
            HostStatus::FileFound => Ok(()),
            HostStatus::DirectoryFound => Err(errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC),
            _ => Err(errors::NOT_FOUND),
        })?;
        log_failure(files::delete(&host), &host, errors::NOT_FOUND)
    }
    fn rename_file(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        self.check_writable()?;
        self.common().rename_file(from, to)
    }
    fn delete_directory(&self, path: &ArchivePath, recursively: bool) -> KResult {
        self.check_writable()?;
        let path = Self::parse(path)?;
        if path.is_root() {
            return Err(errors::INVALID_OPEN_FLAGS);
        }
        let host = self.find(&path, |status| match status {
            HostStatus::DirectoryFound => Ok(()),
            HostStatus::FileInPath | HostStatus::FileFound => Err(errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC),
            _ => Err(errors::NOT_FOUND),
        })?;
        let deleted = if recursively { files::delete_dir_all(&host) } else { files::delete_dir(&host) };
        log_failure(deleted, &host, errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC)
    }
    fn create_file(&self, path: &ArchivePath, size: u64, attributes: u32) -> KResult {
        self.check_writable()?;
        self.find(&Self::parse(path)?, |status| match status {
            HostStatus::NotFound => Ok(()),
            HostStatus::DirectoryFound => Err(errors::UNEXPECTED_FILE_OR_DIRECTORY_SDMC),
            HostStatus::FileFound => Err(errors::ALREADY_EXISTS),
            _ => Err(errors::NOT_FOUND),
        })?;
        self.common().create_file(path, size, attributes)
    }
    fn create_directory(&self, path: &ArchivePath, _attributes: u32) -> KResult {
        self.check_writable()?;
        let host = self.find(&Self::parse(path)?, |status| match status {
            HostStatus::NotFound => Ok(()),
            HostStatus::DirectoryFound | HostStatus::FileFound => Err(errors::ALREADY_EXISTS),
            _ => Err(errors::NOT_FOUND),
        })?;
        log_failure(files::create_dir_all(&host), &host, errors::CREATE_DIRECTORY_FAILED)
    }
    fn rename_directory(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        self.check_writable()?;
        self.common().rename_directory(from, to)
    }
    /// 1 GiB, whatever there is.
    fn free_bytes(&self) -> u64 {
        1 << 30
    }
    fn open_delay_ns(&self) -> u64 {
        self.delays().open_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save::TestDirs;
    use cal3ds_api::code_of;
    use errors::*;

    const ALL: [ArchiveId; 5] =
        [ArchiveId::Sdmc, ArchiveId::SdmcWriteOnly, ArchiveId::NandRw, ArchiveId::NandRo, ArchiveId::NandRoW];
    const OK: ResultCode = ResultCode::SUCCESS;
    const UNEXPECTED: ResultCode = UNEXPECTED_FILE_OR_DIRECTORY_SDMC;

    /// `/a` is a file of 3 bytes, `/z` a folder with `/z/f` in it.
    fn archive(dirs: &TestDirs, which: ArchiveId) -> Box<dyn Archive> {
        let archive = factory(&dirs.1, which, 0).open(&ArchivePath::Empty, 0).unwrap();
        let mount = mount(&dirs.1, which);
        std::fs::create_dir_all(mount.join("z")).unwrap();
        std::fs::write(mount.join("a"), [1, 2, 3]).unwrap();
        std::fs::write(mount.join("z/f"), []).unwrap();
        archive
    }

    #[test]
    fn folders_and_formats() {
        let dirs = TestDirs::new("fat");
        let unimplemented = ResultCode::unimplemented(ErrorModule::FS);
        let expected = [
            ("user/sdmc", "SDMC", OK, ResultCode::UNKNOWN, 269_082),
            ("user/sdmc", "SDMCWriteOnly", ResultCode::UNKNOWN, ResultCode::UNKNOWN, 269_082),
            ("user/nand/rw", "NAND RW", unimplemented, unimplemented, 9_438_006),
            ("user/nand/ro", "NAND RO", unimplemented, unimplemented, 9_438_006),
            ("user/nand/ro", "NAND RO W", unimplemented, unimplemented, 9_438_006),
        ];
        for (which, (folder, name, format, info, delay)) in ALL.into_iter().zip(expected) {
            let factory = available_factory(&dirs.1, which, true).unwrap();
            assert!(dirs.0.join(folder).is_dir());
            assert_eq!(factory.name(), name);
            let path = ArchivePath::Empty;
            assert_eq!(code_of(&factory.format(&path, &FormatInfo::default(), 0, (0, 0))), format, "{name}");
            assert_eq!(code_of(&factory.format_info(&path, 0)), info, "{name}");
            let archive = factory.open(&path, 0).unwrap();
            assert_eq!((archive.open_delay_ns(), archive.free_bytes()), (delay, 0x4000_0000));
            let is_sd = folder == "user/sdmc";
            assert_eq!(available_factory(&dirs.1, which, false).is_none(), is_sd);
        }
        std::fs::remove_dir_all(dirs.0.join("user/nand/ro")).unwrap();
        std::fs::write(dirs.0.join("user/nand/ro"), []).unwrap();
        assert!(available_factory(&dirs.1, ArchiveId::NandRo, true).is_none());
    }

    #[test]
    fn modes() {
        let dirs = TestDirs::new("modes");
        // Of modes 0 to 7, for a file that is there. Bit 0 reads, bit 1 writes, bit 2 creates.
        let (flags, read) = (INVALID_OPEN_FLAGS, INVALID_READ_FLAG);
        let expected = [
            [OK, OK, OK, OK, flags, flags, OK, OK],
            [flags, read, OK, read, flags, read, OK, read],
            [flags, OK, OK, OK, flags, flags, OK, OK],
            [flags, OK, flags, flags, flags, flags, flags, flags],
            [flags, OK, OK, OK, flags, flags, OK, OK],
        ];
        for (which, expected) in ALL.into_iter().zip(expected) {
            let archive = archive(&dirs, which);
            let open = |path: &str, mode| code_of(&archive.open_file(&path.into(), Mode(mode), 0));
            assert_eq!(std::array::from_fn(|mode| open("/a", mode as u32)), expected, "{which:?}");
            // Which of two errors counts.
            let bad_path = match which {
                ArchiveId::NandRo => INVALID_OPEN_FLAGS,
                _ => INVALID_PATH,
            };
            assert_eq!(open("a", 4), bad_path, "{which:?}");
        }

        // Opened to write only, and read all the same.
        let sd = archive(&dirs, ArchiveId::Sdmc);
        let mut out = [0; 3];
        let file = sd.open_file(&"/a".into(), Mode(2), 0).unwrap();
        assert_eq!((file.read(0, &mut out), out), (Ok(3), [1, 2, 3]));
        assert_eq!(file.delays(), Delays::SAVE_DATA);
        let write_only = archive(&dirs, ArchiveId::SdmcWriteOnly);
        let file = write_only.open_file(&"/a".into(), Mode(2), 0).unwrap();
        assert_eq!(file.read(0, &mut out), Err(INVALID_OPEN_FLAGS));
        assert_eq!(write_only.open_directory(&"/".into()).err(), Some(UNSUPPORTED_OPEN_FLAGS));
        let nand = archive(&dirs, ArchiveId::NandRw);
        assert_eq!(nand.open_file(&"/a".into(), Mode(1), 0).unwrap().delays(), Delays::DEFAULT);

        assert_eq!(sd.open_file(&"/new".into(), Mode(6), 0).unwrap().size(), 0);
        assert_eq!(sd.open_file(&"/a".into(), Mode(6), 0).unwrap().size(), 3);
    }

    /// Each operation with each status. The expected results are read off the `switch` statements of the C++.
    #[test]
    fn results() {
        for which in [ArchiveId::Sdmc, ArchiveId::NandRw, ArchiveId::NandRoW] {
            let dirs = TestDirs::new(&format!("results-{which:?}"));
            let archive = archive(&dirs, which);
            let gone = Fat { which, mount: dirs.0.join("none") };
            // Bad path, no mount point, PathNotFound, FileInPath, FileFound, DirectoryFound, NotFound.
            let run = |operation: &dyn Fn(&dyn Archive, &ArchivePath) -> KResult| {
                let archive = &*archive;
                let all: [(&dyn Archive, &str); 7] = [
                    (archive, "a"),
                    (&gone, "/a"),
                    (archive, "/b/c"),
                    (archive, "/a/c"),
                    (archive, "/a"),
                    (archive, "/z"),
                    (archive, "/b"),
                ];
                all.map(|(archive, path)| code_of(&operation(archive, &path.into())))
            };
            assert_eq!(
                run(&|archive, path| archive.open_file(path, Mode(3), 0).map(drop)),
                [INVALID_PATH, NOT_FOUND, NOT_FOUND, NOT_FOUND, OK, UNEXPECTED, NOT_FOUND]
            );
            assert_eq!(
                run(&|archive, path| archive.open_directory(path).map(drop)),
                [INVALID_PATH, NOT_FOUND, NOT_FOUND, UNEXPECTED, NOT_FOUND, OK, NOT_FOUND]
            );
            assert_eq!(
                run(&|archive, path| archive.create_file(path, 9, 0)),
                [INVALID_PATH, NOT_FOUND, NOT_FOUND, NOT_FOUND, ALREADY_EXISTS, UNEXPECTED, OK]
            );
            assert_eq!(archive.open_file(&"/b".into(), Mode(1), 0).unwrap().size(), 9);
            archive.delete_file(&"/b".into()).unwrap();
            assert_eq!(
                run(&|archive, path| archive.create_directory(path, 0)),
                [INVALID_PATH, NOT_FOUND, NOT_FOUND, NOT_FOUND, ALREADY_EXISTS, ALREADY_EXISTS, OK]
            );
            archive.delete_directory(&"/b".into(), false).unwrap();
            for (recursively, full) in [(false, UNEXPECTED), (true, OK)] {
                assert_eq!(
                    run(&|archive, path| archive.delete_directory(path, recursively)),
                    [INVALID_PATH, NOT_FOUND, NOT_FOUND, UNEXPECTED, UNEXPECTED, full, NOT_FOUND]
                );
                assert_eq!(archive.delete_directory(&"/".into(), recursively), Err(INVALID_OPEN_FLAGS));
            }
            archive.create_directory(&"/z".into(), 0).unwrap();
            assert_eq!(
                run(&|archive, path| archive.delete_file(path)),
                [INVALID_PATH, NOT_FOUND, NOT_FOUND, NOT_FOUND, OK, UNEXPECTED, NOT_FOUND]
            );

            archive.create_file(&"/empty".into(), 0, 0).unwrap();
            assert_eq!(archive.create_file(&"/huge".into(), u64::MAX, 0), Err(TOO_LARGE));
            assert_eq!(archive.rename_file(&"/empty".into(), &"/z/e".into()), Ok(()));
            assert_eq!(archive.rename_directory(&"/z".into(), &"/y".into()), Ok(()));
            assert_eq!(archive.rename_file(&"/none".into(), &"/x".into()), Err(RENAME_FAILED));
            assert_eq!(archive.rename_directory(&"/y".into(), &"x".into()), Err(INVALID_PATH));
            assert!(archive.open_file(&"/y/e".into(), Mode(1), 0).is_ok());
        }
    }

    #[test]
    fn read_only_nand() {
        let dirs = TestDirs::new("ro");
        let archive = archive(&dirs, ArchiveId::NandRo);
        let (a, z) = (ArchivePath::from("/a"), ArchivePath::from("/z"));
        let refused = [
            archive.delete_file(&a),
            archive.rename_file(&a, &"/b".into()),
            archive.delete_directory(&z, false),
            archive.delete_directory(&z, true),
            archive.create_file(&"/b".into(), 1, 0),
            archive.create_directory(&"/b".into(), 0),
            archive.rename_directory(&z, &"/b".into()),
        ];
        assert_eq!(refused, [Err(INVALID_OPEN_FLAGS); 7]);
        assert!(archive.open_directory(&z).is_ok());
        assert_eq!(archive.open_file(&a, Mode(1), 0).unwrap().size(), 3);
        // The same folder through the id that may write.
        let writable = factory(&dirs.1, ArchiveId::NandRoW, 0).open(&ArchivePath::Empty, 0).unwrap();
        writable.delete_file(&a).unwrap();
        assert_eq!(archive.open_file(&a, Mode(1), 0).err(), Some(NOT_FOUND));
    }
}
