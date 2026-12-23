//! writable archives, kept as dirs on the host

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use zakuro_common::result::{errors, ResultCode};

/// how an archive was formatted, what GetFormatInfo reports
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FormatInfo {
    pub total_size: u32,
    pub directories: u32,
    pub files: u32,
    pub duplicate_data: bool,
}

impl FormatInfo {
    fn encode(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&self.total_size.to_le_bytes());
        out[4..8].copy_from_slice(&self.directories.to_le_bytes());
        out[8..12].copy_from_slice(&self.files.to_le_bytes());
        out[12] = self.duplicate_data as u8;
        out
    }

    fn decode(data: &[u8]) -> Option<FormatInfo> {
        let word = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
        Some(FormatInfo {
            total_size: word(0)?,
            directories: word(4)?,
            files: word(8)?,
            duplicate_data: *data.get(12)? != 0,
        })
    }
}

/// one entry of a dir listing
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    pub is_directory: bool,
    pub size: u64,
}

/// a writable archive, a host dir standing in for one of the console's save filesystems
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostArchive {
    root: PathBuf,
}

impl HostArchive {
    pub fn at(root: impl Into<PathBuf>) -> HostArchive {
        HostArchive { root: root.into() }
    }

    /// the running title's own save data
    pub fn save_data(base: &Path, program_id: u64) -> HostArchive {
        HostArchive::at(base.join("savedata").join(format!("{program_id:016X}")))
    }

    /// extra data, titles keep it outside their save (caches, downloaded content, data shared between versions of a game)
    ///
    /// titles give the high word of a shared id as they like (a console puts 0x48000 there), so shared data is the folder
    /// that's there, whichever of them it was made under. emulated play looks for the same ones (`Target::folder` in
    /// backend/cal3ds-fs/src/ext_save.rs)
    pub fn ext_data(base: &Path, id: u64, shared: bool) -> HostArchive {
        if !shared {
            return HostArchive::at(base.join("extdata").join(format!("{id:016X}")));
        }
        let low = id & 0xFFFF_FFFF;
        let folder = |id: u64| HostArchive::at(base.join("extdata/shared").join(format!("{id:016X}")));
        [id, low, 0x0004_8000 << 32 | low].map(folder).into_iter().find(HostArchive::exists).unwrap_or_else(|| folder(id))
    }

    pub fn system_save_data(base: &Path, id: u64) -> HostArchive {
        HostArchive::at(base.join("nand/system-save").join(format!("{id:016X}")))
    }

    pub fn sdmc(base: &Path) -> HostArchive {
        HostArchive::at(base.join("sdmc"))
    }

    pub fn exists(&self) -> bool {
        self.root.is_dir()
    }

    /// makes the archive empty, tossing anything already in it, that's how a title makes its save the first time and how it wipes one
    pub fn format(&self, info: FormatInfo) -> Result<(), ResultCode> {
        if self.root.exists() {
            std::fs::remove_dir_all(&self.root).map_err(io_error)?;
        }
        std::fs::create_dir_all(&self.root).map_err(io_error)?;
        std::fs::write(self.format_path(), info.encode()).map_err(io_error)?;
        log::info!("fs: formatted {:?}", self.root);
        Ok(())
    }

    /// removes the archive entirely, so it reads as never created
    pub fn delete(&self) -> Result<(), ResultCode> {
        if !self.exists() {
            return Err(errors::FS_NOT_FOUND_INVALID_STATE);
        }
        std::fs::remove_dir_all(&self.root).map_err(io_error)?;
        let _ = std::fs::remove_file(self.format_path());
        Ok(())
    }

    /// what the archive was formatted w/, None if it never was
    pub fn format_info(&self) -> Option<FormatInfo> {
        if !self.exists() {
            return None;
        }
        let data = std::fs::read(self.format_path()).unwrap_or_default();
        Some(FormatInfo::decode(&data).unwrap_or_default())
    }

    fn format_path(&self) -> PathBuf {
        let mut name = self.root.clone().into_os_string();
        name.push(".format");
        PathBuf::from(name)
    }

    /// maps a path inside the archive to a host path, refusing anything that'd step outside it
    pub fn resolve(&self, path: &str) -> Result<PathBuf, ResultCode> {
        let mut host = self.root.clone();
        for part in path.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => return Err(errors::FS_INVALID_PATH),
                name => host.push(name),
            }
        }
        Ok(host)
    }

    fn parent_exists(host: &Path) -> bool {
        host.parent().is_some_and(Path::is_dir)
    }

    /// the host file behind path, created empty first if create is set and it doesn't exist yet
    pub fn open_file(&self, path: &str, create: bool) -> Result<PathBuf, ResultCode> {
        let host = self.resolve(path)?;
        if host.is_file() {
            return Ok(host);
        }
        if host.is_dir() {
            return Err(errors::FS_UNEXPECTED_FILE_OR_DIRECTORY);
        }
        if !Self::parent_exists(&host) {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        if !create {
            return Err(errors::FS_FILE_NOT_FOUND);
        }
        std::fs::File::create(&host).map_err(io_error)?;
        Ok(host)
    }

    pub fn create_file(&self, path: &str, size: u64) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if host.exists() {
            return Err(errors::FS_FILE_ALREADY_EXISTS);
        }
        if !Self::parent_exists(&host) {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        let file = std::fs::File::create(&host).map_err(io_error)?;
        file.set_len(size).map_err(io_error)
    }

    /// the same archive under another user folder (a saved state's, made where the user folder
    /// was then, loaded where it is now); None when the root is not under a user folder
    pub fn rebased(&self, user_dir: &Path) -> Option<HostArchive> {
        rebase(&self.root, user_dir).map(HostArchive::at)
    }

    pub fn delete_file(&self, path: &str) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if !host.is_file() {
            return Err(errors::FS_FILE_NOT_FOUND);
        }
        std::fs::remove_file(host).map_err(io_error)
    }

    pub fn rename_file(&self, from: &str, to: &str) -> Result<(), ResultCode> {
        let (from, to) = (self.resolve(from)?, self.resolve(to)?);
        if !from.is_file() {
            return Err(errors::FS_FILE_NOT_FOUND);
        }
        if to.exists() {
            return Err(errors::FS_FILE_ALREADY_EXISTS);
        }
        std::fs::rename(from, to).map_err(io_error)
    }

    pub fn create_directory(&self, path: &str) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if host.exists() {
            return Err(errors::FS_DIRECTORY_ALREADY_EXISTS);
        }
        if !Self::parent_exists(&host) {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        std::fs::create_dir(host).map_err(io_error)
    }

    pub fn delete_directory(&self, path: &str, recursive: bool) -> Result<(), ResultCode> {
        let host = self.resolve(path)?;
        if !host.is_dir() || host == self.root {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        if recursive {
            return std::fs::remove_dir_all(host).map_err(io_error);
        }
        if std::fs::read_dir(&host).map_err(io_error)?.next().is_some() {
            return Err(errors::FS_DIRECTORY_NOT_EMPTY);
        }
        std::fs::remove_dir(host).map_err(io_error)
    }

    pub fn rename_directory(&self, from: &str, to: &str) -> Result<(), ResultCode> {
        let (from, to) = (self.resolve(from)?, self.resolve(to)?);
        if !from.is_dir() {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        if to.exists() {
            return Err(errors::FS_DIRECTORY_ALREADY_EXISTS);
        }
        std::fs::rename(from, to).map_err(io_error)
    }

    /// lists a dir, sorted by name so the order stays stable
    pub fn list(&self, path: &str) -> Result<Vec<DirectoryEntry>, ResultCode> {
        let host = self.resolve(path)?;
        if !host.is_dir() {
            return Err(errors::FS_PATH_NOT_FOUND);
        }
        let mut entries: Vec<DirectoryEntry> = std::fs::read_dir(host)
            .map_err(io_error)?
            .flatten()
            .filter_map(|entry| {
                let metadata = entry.metadata().ok()?;
                Some(DirectoryEntry {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    is_directory: metadata.is_dir(),
                    size: if metadata.is_dir() { 0 } else { metadata.len() },
                })
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    /// what the title asks for when it commits its save: every file of the archive, and the
    /// record of its format, on the storage rather than in the host's cache. An error when any
    /// of it is not, so the title does not take its save as kept.
    pub fn commit(&self) -> Result<(), ResultCode> {
        sync_tree(&self.root)?;
        // an archive need not have the record (the SD card's, one made without formatting it,
        // see format_info); one that is there and can't be synced is an error
        let format = self.format_path();
        match std::fs::OpenOptions::new().write(true).open(&format) {
            Ok(file) => file.sync_all().map_err(|error| io_error_at("flushing", &format, error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_error_at("opening", &format, error)),
        }
    }
}

/// syncs every file under dir, and on Unix the directories too, whose entries a new or
/// renamed file needs to be found after a power loss (Windows cannot open a directory to
/// flush it, and NTFS journals its entries itself).
fn sync_tree(dir: &Path) -> Result<(), ResultCode> {
    let entries = std::fs::read_dir(dir).map_err(|error| io_error_at("listing", dir, error))?;
    for entry in entries {
        let path = entry.map_err(|error| io_error_at("listing", dir, error))?.path();
        if path.is_dir() {
            sync_tree(&path)?;
        } else {
            sync(&path)?;
        }
    }
    #[cfg(unix)]
    std::fs::File::open(dir)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| io_error_at("flushing", dir, error))?;
    Ok(())
}

/// a host path of a writable archive, or a file in one, put under another user folder: what
/// follows the user folder it was under (the first `user` component that one of the archives'
/// own folders, savedata, extdata, nand or sdmc, comes right after; a later one is inside an
/// archive) joined to `user_dir`. None for a path under no user folder.
pub fn rebase(path: &Path, user_dir: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let parts: Vec<Component> = path.components().collect();
    let at = (0..parts.len().saturating_sub(1)).find(|&i| {
        parts[i].as_os_str() == "user"
            && matches!(parts[i + 1].as_os_str().to_str(), Some("savedata" | "extdata" | "nand" | "sdmc"))
    })?;
    let mut rebased = user_dir.to_path_buf();
    rebased.extend(&parts[at + 1..]);
    Some(rebased)
}

/// reads up to buffer.len() bytes at offset, how many were there to read: fewer only where the
/// file ends. A host error is the guest's error, never a short read it would take as the data.
pub fn read_at(path: &Path, offset: u64, buffer: &mut [u8]) -> Result<usize, ResultCode> {
    let mut file = std::fs::File::open(path).map_err(|error| io_error_at("opening", path, error))?;
    file.seek(SeekFrom::Start(offset)).map_err(|error| io_error_at("seeking in", path, error))?;
    let mut total = 0;
    while total < buffer.len() {
        match file.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io_error_at("reading", path, error)),
        }
    }
    Ok(total)
}

/// writes data at offset, growing the file if needed, and with flush has it on the storage
/// before returning. A failure can leave part of data written (storage filling up mid-write):
/// the guest is told, so it does not go on as though its save were whole.
pub fn write_at(path: &Path, offset: u64, data: &[u8], flush: bool) -> Result<(), ResultCode> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| io_error_at("opening", path, error))?;
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.write_all(data))
        .map_err(|error| io_error_at("writing", path, error))?;
    if flush {
        file.sync_data().map_err(|error| io_error_at("flushing", path, error))?;
    }
    Ok(())
}

/// has what was written to the file on the storage, not only in the host's cache.
pub fn sync(path: &Path) -> Result<(), ResultCode> {
    // write access, which Windows' FlushFileBuffers needs
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| io_error_at("flushing", path, error))
}

pub fn size_of(path: &Path) -> Result<u64, ResultCode> {
    std::fs::metadata(path).map(|m| m.len()).map_err(|error| io_error_at("measuring", path, error))
}

pub fn set_size(path: &Path, size: u64) -> Result<(), ResultCode> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(size))
        .map_err(io_error)
}

/// a host error on path, logged with what was being done, as the guest's error.
fn io_error_at(action: &str, path: &Path, error: std::io::Error) -> ResultCode {
    log::error!("fs: {action} {path:?} failed: {error}");
    errors::FS_NOT_IMPLEMENTED
}

fn io_error(error: std::io::Error) -> ResultCode {
    log::error!("fs: host filesystem error: {error}");
    errors::FS_NOT_IMPLEMENTED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_states_archives_move_to_this_runs_user_folder() {
        let old = Path::new("/files/imports/d2a7/data/user");
        let now = Path::new("/files/imports/3ec6/data/user");
        let save = HostArchive::save_data(old, 0x0004_0000_000A_0500);
        assert_eq!(save.rebased(now), Some(HostArchive::save_data(now, 0x0004_0000_000A_0500)));
        let file = old.join("savedata/00040000000A0500/Chapter0");
        assert_eq!(rebase(&file, now), Some(now.join("savedata/00040000000A0500/Chapter0")));
        assert_eq!(rebase(&old.join("extdata/shared/0000000000000001"), now), Some(now.join("extdata/shared/0000000000000001")));
        // a folder named user inside an archive is not the user folder
        assert_eq!(rebase(&old.join("sdmc/user/savedata/x"), now), Some(now.join("sdmc/user/savedata/x")));
        // Android's own /data/user/0 is not one
        let android = Path::new("/data/user/0/io.github.exaltds/files/imports/d2a7/data/user/savedata/X");
        assert_eq!(rebase(android, now), Some(now.join("savedata/X")));
        assert_eq!(rebase(Path::new("/somewhere/else"), now), None);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zakuro-archive-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn an_archive_that_was_never_formatted_does_not_exist() {
        let base = scratch("fresh");
        let archive = HostArchive::save_data(&base, 0x0004_0000_0011_C500);
        assert!(!archive.exists());
        assert_eq!(archive.format_info(), None);
    }

    #[test]
    fn format_records_its_parameters_and_empties_the_archive() {
        let base = scratch("format");
        let archive = HostArchive::save_data(&base, 1);
        let info = FormatInfo { total_size: 0x10_0000, directories: 4, files: 8, duplicate_data: true };
        archive.format(info).unwrap();
        archive.create_file("/main", 0x100).unwrap();
        assert_eq!(archive.format_info(), Some(info));

        archive.format(info).unwrap();
        assert_eq!(archive.open_file("/main", false), Err(errors::FS_FILE_NOT_FOUND));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn files_round_trip_through_the_host() {
        let base = scratch("files");
        let archive = HostArchive::ext_data(&base, 0x11C5, false);
        archive.format(FormatInfo::default()).unwrap();
        archive.create_directory("/dir").unwrap();
        archive.create_file("/dir/data.bin", 4).unwrap();
        assert_eq!(archive.create_file("/dir/data.bin", 4), Err(errors::FS_FILE_ALREADY_EXISTS));
        assert_eq!(archive.create_file("/missing/x", 4), Err(errors::FS_PATH_NOT_FOUND));

        let host = archive.open_file("/dir/data.bin", false).unwrap();
        write_at(&host, 2, b"abcd", false).unwrap();
        assert_eq!(size_of(&host), Ok(6));
        let mut buffer = [0u8; 8];
        assert_eq!(read_at(&host, 0, &mut buffer), Ok(6));
        assert_eq!(&buffer[..6], b"\0\0abcd");

        let listing = archive.list("/dir").unwrap();
        assert_eq!(listing, vec![DirectoryEntry { name: "data.bin".into(), is_directory: false, size: 6 }]);
        assert_eq!(archive.delete_directory("/dir", false), Err(errors::FS_DIRECTORY_NOT_EMPTY));
        archive.delete_directory("/dir", true).unwrap();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn shared_extra_data_is_one_folder_whatever_the_high_word() {
        let base = scratch("shared");
        let (given, console) = (0xF000_000B, 0x0004_8000_F000_000B);
        HostArchive::ext_data(&base, console, true).format(FormatInfo::default()).unwrap();
        assert_eq!(HostArchive::ext_data(&base, given, true), HostArchive::ext_data(&base, console, true));
        // a player who has both keeps both
        std::fs::create_dir_all(base.join("extdata/shared/00000000F000000B")).unwrap();
        assert_ne!(HostArchive::ext_data(&base, given, true), HostArchive::ext_data(&base, console, true));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn commit_syncs_an_archive_with_or_without_its_format_record() {
        let base = scratch("commit");
        let archive = HostArchive::save_data(&base, 1);
        archive.format(FormatInfo::default()).unwrap();
        archive.create_file("/save", 4).unwrap();
        archive.commit().unwrap();
        std::fs::remove_file(archive.format_path()).unwrap();
        archive.commit().unwrap();
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn paths_cannot_escape_the_archive() {
        let archive = HostArchive::at("/tmp/zakuro-never-created");
        assert_eq!(archive.resolve("/../etc/passwd"), Err(errors::FS_INVALID_PATH));
    }
}
