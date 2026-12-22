// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-files`: File access, user folders and the Android storage bridge.
//!
//! `std::fs` covers most of `file_util`. This has the emulator's folders, positioned reads and the
//! Android storage access (content URIs) that `std` cannot open.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Folders below the user folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UserPath {
    User,
    Config,
    Cache,
    Shader,
    Nand,
    Sdmc,
    SysData,
    LoadDir,
    DumpDir,
    Cheats,
    States,
    Log,
    Amiibo,
    Icons,
    Dlls,
}

/// Set once per run. Passed down, unlike the C++ global, so that two runs in one process (tests) do not
/// share folders.
#[derive(Clone, Debug)]
pub struct UserDirs {
    root: PathBuf,
}

impl UserDirs {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    /// Creates the folder if it is missing.
    pub fn get(&self, which: UserPath) -> PathBuf {
        todo!("common-files")
    }
}

/// Opens paths that `std::fs` cannot. The Android frontend installs one for `content://` paths.
pub trait StorageProvider: Send + Sync {
    fn open(&self, path: &str, write: bool) -> io::Result<std::fs::File>;
    fn list(&self, path: &str) -> io::Result<Vec<String>>;
}
pub fn set_storage_provider(provider: Arc<dyn StorageProvider>) {
    todo!("common-files")
}

/// A dump, patch or container that several threads read at once.
pub trait RandomRead: Send + Sync {
    fn len(&self) -> u64;
    /// Returns the bytes read; fewer than asked only at the end.
    fn read_at(&self, offset: u64, out: &mut [u8]) -> io::Result<usize>;
    fn read_exact_at(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        match self.read_at(offset, out)? {
            n if n == out.len() => Ok(()),
            _ => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}
/// Goes through the storage provider for paths it handles.
pub fn open_random(path: &Path) -> io::Result<Arc<dyn RandomRead>> {
    todo!("common-files")
}
/// Writes a new file beside the old one and renames it, so a crash cannot leave half a save.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    todo!("common-files")
}
