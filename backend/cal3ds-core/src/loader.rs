// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! Finds the loader for a file. Also the bundle format: a title with its update and DLC in one file.

use cal3ds_common::files::{RandomRead, UserDirs};
use cal3ds_fs::LoadResult;
use cal3ds_hle::loader_api::{AppLoader, FileInfo, FileType, Loaders};
use std::path::{Path, PathBuf};

/// By content. Compressed files count as what is in them.
pub fn identify(file: &dyn RandomRead) -> FileType {
    todo!("fs-app-loaders")
}
pub fn guess_from_extension(extension: &str) -> FileType {
    todo!("fs-app-loaders")
}
pub fn open(path: &Path, dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    todo!("fs-app-loaders")
}
/// For `Machine::ext`.
pub const LOADERS: Loaders = Loaders { open };

pub fn file_info(path: &Path) -> LoadResult<FileInfo> {
    todo!("fs-app-loaders")
}
/// Progress gets done and total bytes, and returns `false` to stop.
pub fn create_bundle(
    out: &Path,
    main: &Path,
    others: &[PathBuf],
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> LoadResult<()> {
    todo!("fs-app-loaders")
}
