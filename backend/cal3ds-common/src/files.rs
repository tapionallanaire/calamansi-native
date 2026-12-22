// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-files`: File access, user folders and the Android storage bridge.
//!
//! `std::fs` covers most of `file_util`. This has the emulator's folders, positioned reads and the
//! Android storage access (content URIs) that `std` cannot open.
//!
//! The functions here take every path the emulator knows: one of the host, one that the [`StorageProvider`] handles,
//! `fd://N` for a file that the app opened (only to open it), and on Android `!/path`, the app's way to write a path of
//! the host. `std::fs` alone is enough for a path that can only be on the host.
//!
//! | C++ | Rust |
//! |---|---|
//! | `IOFile` | [`HostFile`], or [`open_random`] for a file that is only read |
//! | `IsGood`, `Clear`, `Close` | the `io::Result` of each call. Nothing is buffered here, so closing cannot fail |
//! | `OpenCopy` | a clone of the `Arc<dyn RandomRead>`, or [`HostFile::reopen`] |
//! | `GetType` | [`RandomRead::layers`] |
//! | `ReadLine`, `WriteLine`, `OpenFStream` | `BufReader::new(file).lines()`, `writeln!`, `File` |
//! | `CreateFullPath` | [`create_dir_all`]. The C++ makes the folders up to the last slash, this the last part as well |
//! | `ForeachDirectoryEntry` | a loop over [`list`] |
//! | `GetCurrentDir`, `GetExeDirectory` | `std::env::current_dir`, `current_exe` |
//! | `SliceVector`, `MakeMagic` | slicing, `u32::from_le_bytes(*b"NCCH")` |
//!
//! There is no text mode: line ends are written as they are given, on Windows too.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod host_file;
#[cfg(any(target_os = "android", test))]
mod jni;
mod paths;
mod storage;

pub use host_file::{HostFile, OpenMode};
#[cfg(any(target_os = "android", test))]
pub use jni::JavaStorage;
pub use paths::*;
use storage::{Place, place};
pub use storage::{StorageProvider, set_storage_provider};

/// What a file is made of, for the log and for the callers that must know that a dump is compressed, encrypted with the
/// keys of the console or part of a bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileLayer {
    Host,
    Range,
    Crypto,
    Z3ds,
    Tar,
}

/// A dump, patch or container that several threads read at once.
pub trait RandomRead: Send + Sync {
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Returns the bytes read; fewer than asked only at the end.
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize>;
    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        match self.read_at(offset, out)? {
            n if n == out.len() => Ok(()),
            _ => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
    /// The outermost first. A file around another one puts itself before the layers of that one.
    fn layers(&self) -> Vec<FileLayer> {
        Vec::new()
    }
}

/// Goes through the storage provider for paths it handles.
pub fn open_random(path: &Path) -> io::Result<Arc<dyn RandomRead>> {
    Ok(Arc::new(HostFile::open(path, OpenMode::Read)?))
}

/// Writes a new file beside the old one and renames it, so a crash cannot leave half a save.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    replace_file(path, |file| file.write_all(data))
}

/// [`write_atomic`] for data that is made while it is written, like a save state: holding a whole one in memory was
/// enough for Android to end the app on devices with little of it. If `body` fails, the old file stays.
///
/// Where [`can_atomic_rename`] is false the file is written in place.
pub fn replace_file(path: &Path, body: impl FnOnce(&mut HostFile) -> io::Result<()>) -> io::Result<()> {
    let folder = path.parent().filter(|folder| !folder.as_os_str().is_empty());
    if let Some(folder) = folder {
        create_dir_all(folder)?;
    }
    let write = |to: &Path| {
        let mut file = HostFile::open(to, OpenMode::Write)?;
        body(&mut file)?;
        file.sync()
    };
    if !can_atomic_rename(path) {
        return write(path);
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".cal3ds_tmp");
    let temporary = PathBuf::from(temporary);
    if let Err(error) = write(&temporary).and_then(|()| rename(&temporary, path)) {
        let _ = delete(&temporary);
        return Err(error);
    }
    // The new file is in place either way.
    if let Err(error) = sync_directory(folder.unwrap_or(Path::new("."))) {
        log::error!("could not flush the folder of {}: {error}", path.display());
    }
    Ok(())
}

/// The whole file.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = HostFile::open(path, OpenMode::Read)?;
    let len = usize::try_from(file.len()).map_err(|_| io::ErrorKind::FileTooLarge)?;
    let mut data = vec![0; len];
    let read = file.read_at(0, &mut data)?;
    data.truncate(read);
    Ok(data)
}

pub fn exists(path: &Path) -> bool {
    match place(path) {
        Place::Host(path) => path.exists(),
        Place::Provider(provider, path) => provider.exists(path),
    }
}
pub fn is_dir(path: &Path) -> bool {
    match place(path) {
        Place::Host(path) => path.is_dir(),
        Place::Provider(provider, path) => provider.is_dir(path),
    }
}
/// An error if there is no file, or a folder.
pub fn size(path: &Path) -> io::Result<u64> {
    if is_dir(path) {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    match place(path) {
        Place::Host(path) => Ok(path.metadata()?.len()),
        Place::Provider(provider, path) if provider.exists(path) => provider.size(path),
        Place::Provider(..) => Err(io::ErrorKind::NotFound.into()),
    }
}

/// Leaves an existing file empty.
pub fn create_empty(path: &Path) -> io::Result<()> {
    HostFile::open(path, OpenMode::Write).map(drop)
}
/// Fine if the folder is there already.
pub fn create_dir_all(path: &Path) -> io::Result<()> {
    match place(path) {
        Place::Host(path) => std::fs::create_dir_all(path),
        Place::Provider(provider, path) => storage::create_dir_all(&*provider, path),
    }
}

/// Fine if there is no such file: what counts is that it is gone. A folder is refused.
pub fn delete(path: &Path) -> io::Result<()> {
    if !exists(path) {
        return Ok(());
    }
    if is_dir(path) {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    match place(path) {
        Place::Host(path) => delete_host_file(path),
        Place::Provider(provider, path) => provider.delete(path),
    }
}

/// The 3DS, like Linux, lets a name be used again while the old file is still open. Windows keeps the name until the last
/// handle is closed, so the file gets another name first.
#[cfg(windows)]
fn delete_host_file(path: &Path) -> io::Result<()> {
    let mut deleted = path.as_os_str().to_owned();
    deleted.push(format!(".deleted.{}.{}", std::process::id(), storage::next_number()));
    std::fs::rename(path, &deleted)?;
    // Not gone until it is closed, but out of the way.
    if let Err(error) = std::fs::remove_file(&deleted) {
        log::debug!("{} stays for now: {error}", Path::new(&deleted).display());
    }
    Ok(())
}
#[cfg(not(windows))]
fn delete_host_file(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}

/// Only an empty folder, unless a storage provider has it: Android deletes what is inside as well.
pub fn delete_dir(path: &Path) -> io::Result<()> {
    if !is_dir(path) {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    match place(path) {
        Place::Host(path) => std::fs::remove_dir(path),
        Place::Provider(provider, path) => provider.delete(path),
    }
}
/// The folder and what is in it. A link to a folder is removed and not followed; the C++ emptied its target.
pub fn delete_dir_all(path: &Path) -> io::Result<()> {
    if let Place::Host(path) = place(path) {
        return std::fs::remove_dir_all(path);
    }
    for name in list(path)? {
        let path = path.join(name);
        if is_dir(&path) { delete_dir_all(&path)? } else { delete(&path)? }
    }
    delete_dir(path)
}

/// Replaces a file at `to`.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    match (place(from), place(to)) {
        (Place::Host(from), Place::Host(to)) => std::fs::rename(from, to),
        (Place::Provider(provider, from), Place::Provider(_, to)) => storage::rename(&*provider, from, to),
        _ => Err(io::ErrorKind::CrossesDevices.into()),
    }
}
/// Whether [`rename`] replaces a file in one step, so that a crash leaves the old or the new one.
pub fn can_atomic_rename(path: &Path) -> bool {
    matches!(place(path), Place::Host(_))
}
/// Makes a rename in this folder last through a power loss. Does nothing where the host cannot do it.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    match place(path) {
        #[cfg(unix)]
        Place::Host(path) => host_file::sync(&std::fs::File::open(path)?),
        _ => Ok(()),
    }
}

/// Replaces a file at `to`, also from or to a storage provider. Only the contents: Android may refuse the permissions that
/// `std::fs::copy` sets.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    // Not the `File` inside: the system's position of a duplicated descriptor can be anywhere.
    let mut from = io::BufReader::with_capacity(1 << 16, HostFile::open(from, OpenMode::Read)?);
    io::copy(&mut from, &mut HostFile::open(to, OpenMode::Write)?)?;
    Ok(())
}
/// Adds what `to` does not have. Goes on after an error and returns the first one.
pub fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    if from == to || !exists(from) {
        return Ok(());
    }
    if to.starts_with(from) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a folder cannot be copied into itself"));
    }
    create_dir_all(to)?;
    let mut result = Ok(());
    for name in list(from)? {
        let (from, to) = (from.join(&name), to.join(&name));
        let copied = if is_dir(&from) {
            copy_dir(&from, &to)
        } else if !exists(&to) {
            copy(&from, &to)
        } else {
            Ok(())
        };
        if let Err(error) = &copied {
            log::error!("could not copy {} to {}: {error}", from.display(), to.display());
        }
        result = result.and(copied);
    }
    result
}

/// The names in a folder, in no order, without `.` and `..`.
pub fn list(path: &Path) -> io::Result<Vec<String>> {
    let mut names = match place(path) {
        Place::Host(path) => std::fs::read_dir(path)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<Vec<_>>>()?,
        Place::Provider(provider, path) => provider.list(path)?,
    };
    names.retain(|name| name != "." && name != "..");
    Ok(names)
}

/// `FSTEntry` of the C++.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    /// Bytes of a file. For a folder, the number of files and folders in it that the scan saw.
    pub size: u64,
    pub children: Vec<TreeEntry>,
}

/// What is in `folder`, and `depth` folders further down. A folder further down that cannot be read is empty.
/// [`io::ErrorKind::Interrupted`] when `stop` becomes true.
pub fn scan_tree(folder: &Path, depth: u32, stop: Option<&AtomicBool>) -> io::Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    for name in list(folder)? {
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let path = folder.join(&name);
        let is_dir = is_dir(&path);
        let children = match is_dir && depth > 0 {
            true => match scan_tree(&path, depth - 1, stop) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                children => children.unwrap_or_default(),
            },
            false => Vec::new(),
        };
        let size = if is_dir { count_entries(&children) } else { size(&path).unwrap_or(0) };
        entries.push(TreeEntry { name, path, is_dir, size, children });
    }
    Ok(entries)
}
/// Files and folders of a scan, with those further down.
pub fn count_entries(entries: &[TreeEntry]) -> u64 {
    entries.iter().map(|entry| if entry.is_dir { 1 + entry.size } else { 1 }).sum()
}
/// The files of a scan, without the folders.
pub fn files_in(entries: &[TreeEntry]) -> Vec<&TreeEntry> {
    let mut files = Vec::new();
    for entry in entries {
        if entry.is_dir { files.extend(files_in(&entry.children)) } else { files.push(entry) }
    }
    files
}

#[cfg(test)]
mod tests;
