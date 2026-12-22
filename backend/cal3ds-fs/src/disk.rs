// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-archive-base`: Archive, file and directory traits, guest paths, error codes, delay model, host-disk files, save-data archive semantics.
//!
//! Files and folders on the host under an archive: path checks, `DiskFile`, `DiskDirectory` and the
//! archive of save data that others build on.

use crate::archive::{Archive, ArchiveDirectory, ArchiveFile, ArchivePath, Delays, Mode};
use std::path::{Path, PathBuf};

/// A guest path taken apart. It never leaves the archive's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPath {
    pub parts: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostStatus {
    InvalidMountPoint,
    PathNotFound,
    FileInPath,
    FileFound,
    DirectoryFound,
    NotFound,
}
impl ParsedPath {
    /// `None` if it is not valid or goes above the root.
    pub fn new(path: &ArchivePath) -> Option<Self> {
        todo!("fs-archive-base")
    }
    pub fn is_root(&self) -> bool {
        self.parts.is_empty()
    }
    pub fn status(&self, mount: &Path) -> HostStatus {
        todo!("fs-archive-base")
    }
    pub fn host_path(&self, mount: &Path) -> PathBuf {
        todo!("fs-archive-base")
    }
}

pub fn open_file(path: &Path, mode: Mode, delays: Delays) -> std::io::Result<Box<dyn ArchiveFile>> {
    todo!("fs-archive-base")
}
pub fn open_directory(path: &Path) -> std::io::Result<Box<dyn ArchiveDirectory>> {
    todo!("fs-archive-base")
}
/// `SaveDataArchive` on a folder, with the results that `fs` gives for save data.
pub fn save_archive(mount: PathBuf, delays: Delays) -> Box<dyn Archive> {
    todo!("fs-archive-base")
}
