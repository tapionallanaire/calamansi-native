// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! System save data in the NAND folder.

use crate::archive::{ArchiveFactory, ArchivePath};
use cal3ds_common::files::UserDirs;
use std::path::PathBuf;
use std::sync::Arc;

pub fn factory(dirs: &UserDirs) -> Arc<dyn ArchiveFactory> {
    todo!("fs-writable-archives")
}
pub fn binary_path(high: u32, low: u32) -> ArchivePath {
    todo!("fs-writable-archives")
}
pub fn path(dirs: &UserDirs, archive: &ArchivePath) -> PathBuf {
    todo!("fs-writable-archives")
}
