// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/file_sys (path_parser, disk_archive, savedata_archive).
// Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-archive-base`: Archive, file and directory traits, guest paths, error codes, delay model, host-disk files, save-data archive semantics.
//!
//! Files and folders on the host under an archive: path checks, `DiskFile`, `DiskDirectory` and the
//! archive of save data that others build on.

use crate::archive::{Archive, ArchiveDirectory, ArchiveFile, ArchivePath, Delays, DirEntry, Mode};
use crate::errors;
use bytemuck::Zeroable;
use cal3ds_api::{KResult, StateError, StateMode, StateReader, StateWriter};
use cal3ds_common::files::{self, HostFile, OpenMode, RandomRead};
use cal3ds_common::speculation;
use parking_lot::{Mutex, RwLock};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// A guest path taken apart. It never leaves the archive's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPath {
    /// `..` is still in here: what is before it has to exist.
    pub parts: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostStatus {
    InvalidMountPoint,
    /// `/a/b/c` when `a` does not exist
    PathNotFound,
    /// `/a/b/c` when `a` is a file
    FileInPath,
    /// `/a/b/c` when `c` is a file
    FileFound,
    /// `/a/b/c` when `c` is a directory
    DirectoryFound,
    /// `/a/b/c` when `/a/b` exists but `c` does not
    NotFound,
}
impl ParsedPath {
    /// `None` if it is not valid or goes above the root: no text, no slash at its start (the console wants one), or a
    /// character that a host refuses. Some of these are fine on a 3DS, but games hardly use them.
    pub fn new(path: &ArchivePath) -> Option<Self> {
        if !matches!(path, ArchivePath::Char(_) | ArchivePath::Wide(_)) {
            return None;
        }
        let text = path.to_string();
        if !text.starts_with('/') || text.contains(['<', '>', '\\', '|', ':', '"', '*', '?']) {
            return None;
        }
        // For the system calls of the C++ a path ends at the first NUL. Games do pass more than one.
        let text = text.split('\0').next().unwrap_or_default();
        let parts: Vec<String> = text.split('/').filter(|part| !matches!(*part, "" | ".")).map(str::to_owned).collect();
        let mut level = 0i32;
        for part in &parts {
            level += if part == ".." { -1 } else { 1 };
            if level < 0 {
                return None;
            }
        }
        Some(Self { parts })
    }
    /// `/a/..` is the root too.
    pub fn is_root(&self) -> bool {
        self.parts.iter().filter(|part| *part == "..").count() * 2 == self.parts.len()
    }
    pub fn status(&self, mount: &Path) -> HostStatus {
        if !files::is_dir(mount) {
            return HostStatus::InvalidMountPoint;
        }
        let Some((last, folders)) = self.parts.split_last() else { return HostStatus::DirectoryFound };
        let mut path = mount.to_owned();
        for folder in folders {
            path.push(folder);
            if !files::exists(&path) {
                return HostStatus::PathNotFound;
            }
            if !files::is_dir(&path) {
                return HostStatus::FileInPath;
            }
        }
        path.push(last);
        if !files::exists(&path) {
            HostStatus::NotFound
        } else if files::is_dir(&path) {
            HostStatus::DirectoryFound
        } else {
            HostStatus::FileFound
        }
    }
    pub fn host_path(&self, mount: &Path) -> PathBuf {
        let mut path = mount.to_owned();
        path.extend(&self.parts);
        path
    }
}

/// An open file of the host.
///
/// An error does not stick to it. In the C++ one failed access made all later ones of the same `IOFile` fail.
struct DiskFile {
    path: PathBuf,
    mode: Mode,
    delays: Delays,
    /// `None` after it was closed. A write takes the lock alone.
    file: RwLock<Option<HostFile>>,
    /// Set once a checkpoint of Run-Ahead has this file: whom to tell, as `close` runs on a worker.
    checkpoint: Mutex<Option<speculation::Handle>>,
}
impl DiskFile {
    fn open_host(path: &Path, mode: Mode) -> io::Result<HostFile> {
        HostFile::open(path, if mode.write() != 0 { OpenMode::ReadWrite } else { OpenMode::Read })
    }
}
impl ArchiveFile for DiskFile {
    fn read(&self, offset: u64, out: &mut [u8]) -> KResult<usize> {
        if self.mode.read() == 0 {
            return Err(errors::INVALID_OPEN_FLAGS);
        }
        let file = self.file.read();
        let file = file.as_ref().filter(|_| i64::try_from(offset).is_ok()).ok_or(errors::FILE_NOT_FOUND)?;
        file.read_at(offset, out).map_err(|error| {
            log::error!("could not read {} at {offset:#x}: {error}", self.path.display());
            errors::FILE_NOT_FOUND
        })
    }
    /// With `flush` it is on the storage before the game goes on, as in native play: the app may be killed at any time.
    fn write(&self, offset: u64, data: &[u8], flush: bool, _update_time: bool) -> KResult<usize> {
        if self.mode.write() == 0 {
            return Err(errors::INVALID_OPEN_FLAGS);
        }
        speculation::note_abort();
        let mut file = self.file.write();
        let written = match file.as_mut() {
            Some(file) => file
                .seek(SeekFrom::Start(offset))
                .and_then(|_| file.write_all(data))
                .and_then(|()| if flush { file.sync() } else { Ok(()) }),
            None => Err(io::Error::other("it is closed")),
        };
        written.map_err(|error| {
            log::error!("could not write {:#x} bytes to {} at {offset:#x}: {error}", data.len(), self.path.display());
            errors::INSUFFICIENT_SPACE
        })?;
        Ok(data.len())
    }
    fn size(&self) -> u64 {
        self.file.read().as_ref().map_or(0, RandomRead::len)
    }
    fn set_size(&self, size: u64) -> bool {
        // Games set the size of a file that they opened to read, usually to the size it has: Luigi's Mansion does so with
        // every save slot when it starts. That file cannot be resized, and the answer has always been success. After an
        // error the game writes the slot again, empty.
        if self.mode.write() == 0 || self.size() == size {
            return true;
        }
        speculation::note_abort();
        let resized = match self.file.write().as_mut() {
            Some(file) => file.set_len(size),
            None => Err(io::Error::other("it is closed")),
        };
        if let Err(error) = &resized {
            log::error!("could not set the size of {} to {size}: {error}", self.path.display());
        }
        resized.is_ok()
    }
    fn flush(&self) {
        if let Some(Err(error)) = self.file.read().as_ref().map(HostFile::sync) {
            log::error!("could not flush {}: {error}", self.path.display());
        }
    }
    fn close(&self) {
        // The checkpoint has it open. One that was opened in the same frame is not in there.
        if let Some(emulation) = &*self.checkpoint.lock() {
            emulation.note_abort();
        }
        *self.file.write() = None;
    }
    fn delays(&self) -> Delays {
        self.delays
    }
    fn save(&self, w: &mut StateWriter<'_>) {
        if w.mode() == StateMode::RunAhead {
            *self.checkpoint.lock() = Some(speculation::Handle::current());
        }
        w.flag(self.file.read().is_some());
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        *self.checkpoint.get_mut() = (r.mode() == StateMode::RunAhead).then(speculation::Handle::current);
        let file = self.file.get_mut();
        if !r.flag()? {
            *file = None;
        } else if file.is_none() {
            match Self::open_host(&self.path, self.mode) {
                Ok(opened) => *file = Some(opened),
                Err(error) => log::error!("could not open {} of the state: {error}", self.path.display()),
            }
        }
        Ok(())
    }
}

/// What was in a folder when it was opened.
struct DiskDirectory {
    entries: Vec<HostEntry>,
    /// The next one to read.
    position: usize,
}
struct HostEntry {
    name: String,
    is_dir: bool,
    /// 0 for a folder.
    size: u64,
}
impl ArchiveDirectory for DiskDirectory {
    fn read(&mut self, out: &mut [DirEntry]) -> usize {
        let entries = &self.entries[self.position..];
        for (out, entry) in out.iter_mut().zip(entries) {
            *out = entry.for_guest();
        }
        let read = out.len().min(entries.len());
        self.position += read;
        read
    }
    /// The entries as well: the folder may change before the guest has read all of them.
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&(self.entries.len() as u64));
        for entry in &self.entries {
            w.text(&entry.name);
            w.flag(entry.is_dir);
            w.pod(&entry.size);
        }
        w.pod(&(self.position as u64));
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        let count = r.pod::<u64>()?;
        let entries = (0..count)
            .map(|_| Ok(HostEntry { name: r.text()?, is_dir: r.flag()?, size: r.pod()? }))
            .collect::<Result<Vec<_>, StateError>>()?;
        let position = usize::try_from(r.pod::<u64>()?).unwrap_or(usize::MAX);
        if position > entries.len() {
            return Err(StateError::Invalid("a directory was read past its end"));
        }
        *self = Self { entries, position };
        Ok(())
    }
}
impl HostEntry {
    fn for_guest(&self) -> DirEntry {
        let mut entry = DirEntry::zeroed();
        let last = entry.name.len() - 1;
        for (to, unit) in entry.name[..last].iter_mut().zip(self.name.encode_utf16()) {
            *to = unit;
        }
        (entry.short_name, entry.extension) = files::split_filename_83(&self.name);
        entry.is_directory = self.is_dir.into();
        entry.is_hidden = self.name.starts_with('.').into();
        // As on an SD card whose archive bits nobody ever cleared, which is what most have. Some homebrew, blargSNES for
        // one, takes this bit for "is a file".
        entry.is_archive = (!self.is_dir).into();
        entry.size = self.size;
        entry
    }
}

pub fn open_file(path: &Path, mode: Mode, delays: Delays) -> io::Result<Box<dyn ArchiveFile>> {
    let file = RwLock::new(Some(DiskFile::open_host(path, mode)?));
    Ok(Box::new(DiskFile { path: path.to_owned(), mode, delays, file, checkpoint: Mutex::new(None) }))
}
/// A folder that cannot be read is an empty one for the guest, not an error.
pub fn open_directory(path: &Path) -> io::Result<Box<dyn ArchiveDirectory>> {
    let entries = files::scan_tree(path, 0, None).unwrap_or_else(|error| {
        log::error!("could not list {}: {error}", path.display());
        Vec::new()
    });
    let entries = entries.into_iter().map(|e| HostEntry { name: e.name, is_dir: e.is_dir, size: e.size }).collect();
    Ok(Box::new(DiskDirectory { entries, position: 0 }))
}

/// `SaveDataArchive`: save data and system save data. Ext save data is this one with other files in it.
pub struct SaveDataArchive {
    pub mount: PathBuf,
    /// Of the files. The archive itself has the default ones.
    pub delays: Delays,
    /// Not in ext save data, where a file keeps the size it was made with.
    pub allow_zero_size_create: bool,
}
/// `SaveDataArchive` on a folder, with the results that `fs` gives for save data. `delays` are those of its files.
pub fn save_archive(mount: PathBuf, delays: Delays) -> Box<dyn Archive> {
    Box::new(SaveDataArchive { mount, delays, allow_zero_size_create: true })
}

impl SaveDataArchive {
    fn parse(path: &ArchivePath) -> KResult<ParsedPath> {
        ParsedPath::new(path).ok_or_else(|| {
            log::error!("invalid path {path:?}");
            errors::INVALID_PATH
        })
    }
    /// Path and status on the host.
    fn find(&self, path: &ArchivePath) -> KResult<(PathBuf, HostStatus)> {
        let path = Self::parse(path)?;
        let status = path.status(&self.mount);
        if status == HostStatus::InvalidMountPoint {
            log::error!("the folder {} of the archive is gone", self.mount.display());
        }
        Ok((path.host_path(&self.mount), status))
    }
    /// The C++ asks for nothing but valid paths, and did not check the results on a console.
    fn rename(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        let from = Self::parse(from)?.host_path(&self.mount);
        let to = Self::parse(to)?.host_path(&self.mount);
        files::rename(&from, &to).map_err(|error| {
            log::error!("could not rename {} to {}: {error}", from.display(), to.display());
            errors::RENAME_FAILED
        })
    }
}

fn refuse<T>(path: &Path, status: HostStatus, result: cal3ds_api::ResultCode) -> KResult<T> {
    log::error!("{}: {status:?}", path.display());
    Err(result)
}

/// A file of `size` zeros, sparse where the host can do that: only the last byte is written. `size` is not 0.
fn create_sized(path: &Path, size: u64) -> io::Result<()> {
    let mut file = HostFile::open(path, OpenMode::Write)?;
    file.seek(SeekFrom::Start(size - 1))?;
    file.write_all(&[0])
}

/// Files, and folders for the names in them.
fn sync_tree(folder: &Path) -> io::Result<()> {
    for entry in files::scan_tree(folder, 0, None)? {
        if entry.is_dir { sync_tree(&entry.path)? } else { HostFile::open(&entry.path, OpenMode::ReadWrite)?.sync()? }
    }
    files::sync_directory(folder)
}

impl Archive for SaveDataArchive {
    fn name(&self) -> String {
        format!("SaveDataArchive: {}", self.mount.display())
    }
    fn open_file(&self, path: &ArchivePath, mode: Mode, _attributes: u32) -> KResult<Box<dyn ArchiveFile>> {
        log::debug!("open {path:?} with mode {:x}", mode.0);
        let parsed = Self::parse(path)?;
        if mode.0 == 0 || (mode.create() != 0 && mode.write() == 0) {
            log::error!("mode {:x} does not open {path:?}", mode.0);
            return Err(errors::UNSUPPORTED_OPEN_FLAGS);
        }
        let host = parsed.host_path(&self.mount);
        match parsed.status(&self.mount) {
            HostStatus::FileFound => {}
            HostStatus::NotFound if mode.create() != 0 => {
                // If it fails, so does opening it.
                let _ = files::create_empty(&host);
            }
            status @ (HostStatus::InvalidMountPoint | HostStatus::NotFound) => {
                return refuse(&host, status, errors::FILE_NOT_FOUND);
            }
            status @ HostStatus::PathNotFound => return refuse(&host, status, errors::PATH_NOT_FOUND),
            status @ (HostStatus::FileInPath | HostStatus::DirectoryFound) => {
                return refuse(&host, status, errors::UNEXPECTED_FILE_OR_DIRECTORY);
            }
        }
        open_file(&host, mode, self.delays).map_err(|error| {
            log::error!("could not open {}: {error}", host.display());
            errors::FILE_NOT_FOUND
        })
    }
    fn open_directory(&self, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        let (host, status) = self.find(path)?;
        match status {
            HostStatus::DirectoryFound => {}
            HostStatus::InvalidMountPoint => return refuse(&host, status, errors::FILE_NOT_FOUND),
            HostStatus::PathNotFound | HostStatus::NotFound => return refuse(&host, status, errors::PATH_NOT_FOUND),
            HostStatus::FileInPath | HostStatus::FileFound => {
                return refuse(&host, status, errors::UNEXPECTED_FILE_OR_DIRECTORY);
            }
        }
        open_directory(&host).map_err(|_| errors::PATH_NOT_FOUND)
    }
    fn delete_file(&self, path: &ArchivePath) -> KResult {
        let (host, status) = self.find(path)?;
        match status {
            HostStatus::FileFound => {}
            HostStatus::PathNotFound => return refuse(&host, status, errors::PATH_NOT_FOUND),
            HostStatus::InvalidMountPoint
            | HostStatus::FileInPath
            | HostStatus::DirectoryFound
            | HostStatus::NotFound => return refuse(&host, status, errors::FILE_NOT_FOUND),
        }
        files::delete(&host).map_err(|error| {
            log::error!("could not delete {}: {error}", host.display());
            errors::FILE_NOT_FOUND
        })
    }
    fn rename_file(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        self.rename(from, to)
    }
    fn delete_directory(&self, path: &ArchivePath, recursively: bool) -> KResult {
        if Self::parse(path)?.is_root() {
            return Err(errors::DIRECTORY_NOT_EMPTY);
        }
        let (host, status) = self.find(path)?;
        match status {
            HostStatus::DirectoryFound => {}
            HostStatus::InvalidMountPoint | HostStatus::PathNotFound | HostStatus::NotFound => {
                return refuse(&host, status, errors::PATH_NOT_FOUND);
            }
            HostStatus::FileInPath | HostStatus::FileFound => {
                return refuse(&host, status, errors::UNEXPECTED_FILE_OR_DIRECTORY);
            }
        }
        let deleted = if recursively { files::delete_dir_all(&host) } else { files::delete_dir(&host) };
        deleted.map_err(|error| {
            log::error!("could not delete the folder {}: {error}", host.display());
            errors::DIRECTORY_NOT_EMPTY
        })
    }
    fn create_file(&self, path: &ArchivePath, size: u64, _attributes: u32) -> KResult {
        let (host, status) = self.find(path)?;
        match status {
            HostStatus::NotFound => {}
            HostStatus::InvalidMountPoint => return refuse(&host, status, errors::FILE_NOT_FOUND),
            HostStatus::PathNotFound => return refuse(&host, status, errors::PATH_NOT_FOUND),
            HostStatus::FileInPath => return refuse(&host, status, errors::UNEXPECTED_FILE_OR_DIRECTORY),
            HostStatus::DirectoryFound | HostStatus::FileFound => {
                return refuse(&host, status, errors::FILE_ALREADY_EXISTS);
            }
        }
        if size == 0 {
            if !self.allow_zero_size_create {
                log::debug!("{}: a file without a size is not supported", host.display());
                return Err(errors::UNSUPPORTED_OPEN_FLAGS);
            }
            return files::create_empty(&host).map_err(|error| {
                log::error!("could not create {}: {error}", host.display());
                errors::INSUFFICIENT_SPACE
            });
        }
        create_sized(&host, size).map_err(|error| {
            log::error!("could not create {} with {size} bytes: {error}", host.display());
            // Half a file would be found the next time.
            let _ = files::delete(&host);
            errors::TOO_LARGE
        })
    }
    fn create_directory(&self, path: &ArchivePath, _attributes: u32) -> KResult {
        let (host, status) = self.find(path)?;
        match status {
            HostStatus::NotFound => {}
            HostStatus::InvalidMountPoint => return refuse(&host, status, errors::FILE_NOT_FOUND),
            HostStatus::PathNotFound => return refuse(&host, status, errors::PATH_NOT_FOUND),
            HostStatus::FileInPath => return refuse(&host, status, errors::UNEXPECTED_FILE_OR_DIRECTORY),
            HostStatus::DirectoryFound | HostStatus::FileFound => {
                return refuse(&host, status, errors::DIRECTORY_ALREADY_EXISTS);
            }
        }
        files::create_dir_all(&host).map_err(|error| {
            log::error!("could not create the folder {}: {error}", host.display());
            errors::CREATE_DIRECTORY_FAILED
        })
    }
    fn rename_directory(&self, from: &ArchivePath, to: &ArchivePath) -> KResult {
        self.rename(from, to)
    }
    /// 32 MiB, whatever there is.
    fn free_bytes(&self) -> u64 {
        32 << 20
    }
    /// The one action that games use is to commit the save: all that was written is on the storage before they go on. An
    /// error is one for the game too, so that it does not take the save as kept.
    fn control(&self, action: u32, _input: &[u8], _output: &mut [u8]) -> KResult {
        const COMMIT_SAVE_DATA: u32 = 0;
        if action != COMMIT_SAVE_DATA {
            log::warn!("{}: control {action:#010x} is not implemented", self.name());
            return Ok(());
        }
        sync_tree(&self.mount).map_err(|error| {
            log::error!("could not commit {}: {error}", self.mount.display());
            errors::INSUFFICIENT_SPACE
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cal3ds_api::{ResultCode, code_of};
    use errors::*;

    /// A mount point of a test, gone at its end: `/a` is a file of 3 bytes, `/z` a folder with `/z/f` in it.
    struct Mount(PathBuf);
    impl Mount {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cal3ds-disk-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("z")).unwrap();
            std::fs::write(path.join("a"), [1, 2, 3]).unwrap();
            std::fs::write(path.join("z/f"), []).unwrap();
            Self(path)
        }
        fn archive(&self) -> SaveDataArchive {
            SaveDataArchive { mount: self.0.clone(), delays: Delays::SAVE_DATA, allow_zero_size_create: true }
        }
    }
    impl Drop for Mount {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn parse(path: &str) -> Option<ParsedPath> {
        ParsedPath::new(&path.into())
    }
    const R: Mode = Mode(1);
    const W: Mode = Mode(2);
    const RW: Mode = Mode(3);
    const RWC: Mode = Mode(7);

    // The two C++ tests of the path parser.

    #[test]
    fn path_parser() {
        assert!(ParsedPath::new(&ArchivePath::Binary(Vec::new())).is_none());
        assert!(parse("a").is_none());
        assert!(parse("/|").is_none());
        assert!(parse("/a").is_some());
        assert!(parse("/a/b/../../c/../../d").is_none());
        assert!(parse("/a/b/../c/../../d").is_some());
        assert!(parse("/").unwrap().is_root());
        assert!(!parse("/a").unwrap().is_root());
        assert!(parse("/a/..").unwrap().is_root());
    }
    #[test]
    fn path_parser_on_the_host() {
        let mount = Mount::new("parser");
        let status = |path: &str| parse(path).unwrap().status(&mount.0);
        assert_eq!(status("/a"), HostStatus::FileFound);
        assert_eq!(status("/b"), HostStatus::NotFound);
        assert_eq!(status("/z"), HostStatus::DirectoryFound);
        assert_eq!(status("/a/c"), HostStatus::FileInPath);
        assert_eq!(status("/b/c"), HostStatus::PathNotFound);
        // More than the C++ checks.
        assert_eq!(status("/"), HostStatus::DirectoryFound);
        assert_eq!(status("//./z//f"), HostStatus::FileFound);
        assert_eq!(status("/z/../a"), HostStatus::FileFound);
        assert_eq!(status("/b/../a"), HostStatus::PathNotFound);
        assert_eq!(status("/a/../a"), HostStatus::FileInPath);
        assert_eq!(parse("/a").unwrap().status(&mount.0.join("a")), HostStatus::InvalidMountPoint);
        assert_eq!(parse("/a").unwrap().status(&mount.0.join("none")), HostStatus::InvalidMountPoint);
        assert_eq!(parse("/./z/../a/").unwrap().host_path(&mount.0), mount.0.join("z").join("..").join("a"));
    }
    #[test]
    fn more_paths() {
        for path in ["", "/..", "/a/../../b", "/<", "/>", "/\\", "/:", "/\"", "/*", "/?"] {
            assert!(parse(path).is_none(), "{path}");
        }
        assert!(ParsedPath::new(&ArchivePath::Empty).is_none());
        assert!(ParsedPath::new(&ArchivePath::Invalid).is_none());
        assert_eq!(ParsedPath::new(&ArchivePath::Wide("/é/b".encode_utf16().collect())).unwrap().parts, ["é", "b"]);
        // A name that fills its buffer with NULs, and one that wants to get out behind them.
        assert_eq!(parse("/a/b\0\0\0").unwrap().parts, ["a", "b"]);
        assert!(parse("/..\0").is_none());
        assert!(parse("/\0").unwrap().is_root());
    }

    /// The C++ test "SaveDataArchive read, write, and resize error handling".
    #[test]
    fn save_data_read_write_resize() {
        let mount = Mount::new("rw");
        let archive = save_archive(mount.0.clone(), Delays::SAVE_DATA);
        let path = ArchivePath::from("/Chapter0");
        archive.create_file(&path, 16, 0).unwrap();
        let data: Vec<u8> = (0..16).collect();

        let file = archive.open_file(&path, RW, 0).unwrap();
        assert_eq!(file.write(0, &data, true, false), Ok(16));
        assert!(file.set_size(32));
        assert_eq!(file.size(), 32);
        file.close();

        let file = archive.open_file(&path, R, 0).unwrap();
        let mut out = [0xFF; 16];
        assert_eq!(file.read(0, &mut out), Ok(16));
        assert_eq!(out[..], data);
        assert_eq!(file.read(32, &mut out), Ok(0));
        assert_eq!(file.read(28, &mut out), Ok(4));
        assert_eq!(out[..4], [0; 4]);
        assert_eq!(file.delays(), Delays::SAVE_DATA);
        assert_eq!(archive.open_delay_ns(), 9_438_006);
        assert_eq!(archive.free_bytes(), 33_554_432);
    }

    #[test]
    fn file_errors_and_set_size() {
        let mount = Mount::new("errors");
        let archive = mount.archive();
        let read_only = archive.open_file(&"/a".into(), R, 0).unwrap();
        assert_eq!(read_only.write(0, &[9], false, false), Err(INVALID_OPEN_FLAGS));
        // Success, and nothing happens: or Luigi's Mansion loses its saves.
        assert!(read_only.set_size(3));
        assert!(read_only.set_size(0));
        assert_eq!(read_only.size(), 3);

        let write_only = archive.open_file(&"/a".into(), W, 0).unwrap();
        assert_eq!(write_only.read(0, &mut [0]), Err(INVALID_OPEN_FLAGS));
        assert!(write_only.set_size(3));
        assert_eq!(write_only.write(5, &[9], false, false), Ok(1));
        assert_eq!(std::fs::read(mount.0.join("a")).unwrap(), [1, 2, 3, 0, 0, 9]);
        assert!(write_only.set_size(2));
        assert_eq!(read_only.size(), 2);
        assert!(!write_only.set_size(u64::MAX));
        assert_eq!(write_only.write(u64::MAX, &[9], false, false), Err(INSUFFICIENT_SPACE));
        assert_eq!(read_only.read(u64::MAX, &mut [0]), Err(FILE_NOT_FOUND));
        // It still works after an error.
        assert_eq!(write_only.write(0, &[7], true, false), Ok(1));

        write_only.close();
        assert_eq!(write_only.write(0, &[9], false, false), Err(INSUFFICIENT_SPACE));
        assert_eq!((write_only.size(), write_only.set_size(0), write_only.set_size(1)), (0, true, false));
        read_only.close();
        assert_eq!(read_only.read(0, &mut [0]), Err(FILE_NOT_FOUND));
    }

    /// Each operation with each status. The expected results are read off the `switch` statements of the C++.
    #[test]
    fn results_of_save_data() {
        let mount = Mount::new("results");
        let archive = mount.archive();
        let gone = SaveDataArchive { mount: mount.0.join("none"), ..mount.archive() };
        // Bad path, no mount point, PathNotFound, FileInPath, FileFound, DirectoryFound, NotFound.
        let run = |operation: &dyn Fn(&SaveDataArchive, &ArchivePath) -> KResult| {
            let all = [(&archive, "a"), (&gone, "/a"), (&archive, "/b/c"), (&archive, "/a/c"), (&archive, "/a")];
            let all = all.into_iter().chain([(&archive, "/z"), (&archive, "/b")]);
            all.map(|(archive, path)| code_of(&operation(archive, &path.into()))).collect::<Vec<_>>()
        };
        const OK: ResultCode = ResultCode::SUCCESS;
        const UNEXPECTED: ResultCode = UNEXPECTED_FILE_OR_DIRECTORY;
        const EXISTS: ResultCode = FILE_ALREADY_EXISTS;
        const DIR_EXISTS: ResultCode = DIRECTORY_ALREADY_EXISTS;

        assert_eq!(
            run(&|archive, path| archive.open_file(path, RW, 0).map(drop)),
            [INVALID_PATH, FILE_NOT_FOUND, PATH_NOT_FOUND, UNEXPECTED, OK, UNEXPECTED, FILE_NOT_FOUND]
        );
        assert_eq!(
            run(&|archive, path| archive.open_directory(path).map(drop)),
            [INVALID_PATH, FILE_NOT_FOUND, PATH_NOT_FOUND, UNEXPECTED, UNEXPECTED, OK, PATH_NOT_FOUND]
        );
        assert_eq!(
            run(&|archive, path| archive.create_file(path, 1 << 20, 0)),
            [INVALID_PATH, FILE_NOT_FOUND, PATH_NOT_FOUND, UNEXPECTED, EXISTS, EXISTS, OK]
        );
        assert_eq!(std::fs::read(mount.0.join("b")).unwrap(), vec![0; 1 << 20]);
        assert_eq!(archive.delete_file(&"/b".into()), Ok(()));
        assert_eq!(
            run(&|archive, path| archive.create_directory(path, 0)),
            [INVALID_PATH, FILE_NOT_FOUND, PATH_NOT_FOUND, UNEXPECTED, DIR_EXISTS, DIR_EXISTS, OK]
        );
        for recursively in [false, true] {
            assert_eq!(
                run(&|archive, path| match archive.delete_directory(path, recursively) {
                    Ok(()) if path == &"/z".into() => {
                        archive.create_directory(path, 0)
                    }
                    result => result,
                }),
                [
                    INVALID_PATH,
                    PATH_NOT_FOUND,
                    PATH_NOT_FOUND,
                    UNEXPECTED,
                    UNEXPECTED,
                    if recursively { OK } else { DIRECTORY_NOT_EMPTY },
                    if recursively { PATH_NOT_FOUND } else { OK }
                ]
            );
            assert_eq!(archive.delete_directory(&"/z/..".into(), recursively), Err(DIRECTORY_NOT_EMPTY));
        }
        assert_eq!(
            run(&|archive, path| archive.delete_file(path)),
            [INVALID_PATH, FILE_NOT_FOUND, PATH_NOT_FOUND, FILE_NOT_FOUND, OK, FILE_NOT_FOUND, FILE_NOT_FOUND]
        );
    }

    #[test]
    fn modes_and_creation() {
        let mount = Mount::new("create");
        let mut archive = mount.archive();
        assert_eq!(archive.open_file(&"/a".into(), Mode(0), 0).err(), Some(UNSUPPORTED_OPEN_FLAGS));
        assert_eq!(archive.open_file(&"/a".into(), Mode(5), 0).err(), Some(UNSUPPORTED_OPEN_FLAGS));
        assert_eq!(archive.open_file(&"/new".into(), RWC, 0).unwrap().size(), 0);
        // `create` does not empty a file that is there.
        assert_eq!(archive.open_file(&"/a".into(), RWC, 0).unwrap().size(), 3);

        assert_eq!(archive.create_file(&"/empty".into(), 0, 0), Ok(()));
        assert!(mount.0.join("empty").exists());
        archive.allow_zero_size_create = false;
        assert_eq!(archive.create_file(&"/none".into(), 0, 0), Err(UNSUPPORTED_OPEN_FLAGS));
        assert!(!mount.0.join("none").exists());
        // No host has room for this one, and nothing stays of it.
        for size in [u64::MAX, i64::MAX as u64] {
            assert_eq!(archive.create_file(&"/huge".into(), size, 0), Err(TOO_LARGE));
            assert!(!mount.0.join("huge").exists());
        }
    }

    #[test]
    fn renames() {
        let mount = Mount::new("rename");
        let archive = mount.archive();
        assert_eq!(archive.rename_file(&"a".into(), &"/b".into()), Err(INVALID_PATH));
        assert_eq!(archive.rename_directory(&"/z".into(), &"b".into()), Err(INVALID_PATH));
        assert_eq!(archive.rename_file(&"/none".into(), &"/b".into()), Err(RENAME_FAILED));
        assert_eq!(archive.rename_file(&"/a".into(), &"/z/f".into()), Ok(()));
        assert_eq!(archive.rename_directory(&"/z".into(), &"/y".into()), Ok(()));
        assert_eq!(std::fs::read(mount.0.join("y/f")).unwrap(), [1, 2, 3]);
    }

    fn read_all(directory: &mut dyn ArchiveDirectory, at_once: usize) -> Vec<(String, DirEntry)> {
        let mut all = Vec::new();
        loop {
            let mut entries = vec![DirEntry::zeroed(); at_once];
            let read = directory.read(&mut entries);
            let name = |entry: &DirEntry| cal3ds_common::math::utf16_until_nul(&entry.name);
            all.extend(entries[..read].iter().map(|entry| (name(entry), *entry)));
            if read < at_once {
                all.sort_by(|a, b| a.0.cmp(&b.0));
                return all;
            }
        }
    }

    #[test]
    fn directory_entries() {
        let mount = Mount::new("entries");
        std::fs::write(mount.0.join(".hidden_file_name.data"), [0; 5]).unwrap();
        let mut directory = mount.archive().open_directory(&"/".into()).unwrap();
        let entries = read_all(&mut *directory, 1);
        assert_eq!(directory.read(&mut [DirEntry::zeroed()]), 0);
        assert_eq!(entries.iter().map(|entry| &*entry.0).collect::<Vec<_>>(), [".hidden_file_name.data", "a", "z"]);

        let bytes = bytemuck::bytes_of(&entries[0].1);
        assert_eq!(bytes[..4], [b'.', 0, b'h', 0]);
        assert_eq!(bytes[0x20C..0x215], *b"HIDDEN~1\0");
        assert_eq!(bytes[0x216..0x21A], *b"DAT\0");
        assert_eq!(bytes[0x21C..0x228], [0, 1, 1, 0, 5, 0, 0, 0, 0, 0, 0, 0]);
        // The size of a folder is 0, whatever is in it.
        let bytes = bytemuck::bytes_of(&entries[2].1);
        assert_eq!(bytes[0x20C..0x21A], *b"Z       \0\0   \0");
        assert_eq!(bytes[0x21C..0x228], [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
    #[test]
    fn long_names_end_with_a_nul() {
        let entry = HostEntry { name: "é".repeat(0x200), is_dir: false, size: 1 }.for_guest();
        assert_eq!(entry.name[0x104..], [0xE9, 0]);
    }

    #[test]
    fn directory_state() {
        let mount = Mount::new("dirstate");
        let archive = mount.archive();
        let mut directory = archive.open_directory(&"/".into()).unwrap();
        directory.read(&mut [DirEntry::zeroed()]);
        let mut out = Vec::new();
        directory.save(&mut StateWriter::new(&mut out, StateMode::SaveState));
        let left = read_all(&mut *directory, 8);
        assert_eq!(left.len(), 1);
        // Neither the folder of today nor what was read since counts.
        std::fs::write(mount.0.join("later"), []).unwrap();
        let mut loaded = archive.open_directory(&"/".into()).unwrap();
        loaded.load(&mut StateReader::new(&out, StateMode::SaveState)).unwrap();
        assert_eq!(read_all(&mut *loaded, 8)[0].0, left[0].0);

        let end = out.len() - 8;
        out[end] = 9;
        assert!(loaded.load(&mut StateReader::new(&out, StateMode::SaveState)).is_err());
    }

    #[test]
    fn run_ahead_and_files() {
        let mount = Mount::new("ahead");
        let archive = mount.archive();
        let mut file = archive.open_file(&"/a".into(), RW, 0).unwrap();
        // Whether what is done in a speculative frame aborts it.
        let aborts = |change: &dyn Fn()| {
            speculation::set_active(true);
            change();
            speculation::set_active(false);
            speculation::take_abort()
        };
        assert!(aborts(&|| assert_eq!(file.write(0, &[4], false, false), Ok(1))));
        assert!(aborts(&|| assert!(file.set_size(4))));
        assert!(!aborts(&|| assert!(file.set_size(4))));
        assert!(!aborts(&|| assert_eq!(file.read(0, &mut [0; 4]), Ok(4))));
        let read_only = archive.open_file(&"/a".into(), R, 0).unwrap();
        assert!(!aborts(&|| assert!(read_only.write(0, &[4], false, false).is_err() && read_only.set_size(9))));
        // Opened and closed in the same frame: no checkpoint has it.
        assert!(!aborts(&|| archive.open_file(&"/a".into(), RW, 0).unwrap().close()));

        let mut checkpoint = Vec::new();
        file.save(&mut StateWriter::new(&mut checkpoint, StateMode::RunAhead));
        // `fs` closes on a worker.
        assert!(aborts(&|| std::thread::scope(|scope| scope.spawn(|| file.close()).join().unwrap())));
        assert_eq!(file.size(), 0);
        file.load(&mut StateReader::new(&checkpoint, StateMode::RunAhead)).unwrap();
        assert_eq!(file.size(), 4);
        // Loaded from a checkpoint means it is still in one.
        assert!(aborts(&|| file.close()));

        // One that was closed when the state was made is closed again.
        let mut state = Vec::new();
        file.save(&mut StateWriter::new(&mut state, StateMode::SaveState));
        let mut opened = archive.open_file(&"/a".into(), RW, 0).unwrap();
        opened.load(&mut StateReader::new(&state, StateMode::SaveState)).unwrap();
        assert_eq!(opened.read(0, &mut [0]), Err(FILE_NOT_FOUND));
    }
}
