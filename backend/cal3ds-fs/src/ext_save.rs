// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! Extra data of titles on the SD card, the shared one, and the one of BOSS.

use crate::archive::{ArchiveFactory, ArchiveId, ArchivePath, FormatInfo, MediaType};
use cal3ds_api::KResult;
use cal3ds_common::files::UserDirs;
use cal3ds_net::artic::Client;
use std::path::PathBuf;
use std::sync::Arc;

/// `which` is one of the three ext save data ids.
pub fn factory(dirs: &UserDirs, which: ArchiveId, artic: Option<Arc<Client>>) -> Arc<dyn ArchiveFactory> {
    todo!("fs-writable-archives")
}
pub fn binary_path(media: MediaType, id: u64) -> ArchivePath {
    todo!("fs-writable-archives")
}
pub fn path(dirs: &UserDirs, media: MediaType, id: u64) -> PathBuf {
    todo!("fs-writable-archives")
}
/// `Format` of ext save data also stores the icon.
pub fn format_with_icon(
    dirs: &UserDirs,
    path: &ArchivePath,
    info: &FormatInfo,
    program_id: u64,
    unknown: u8,
    icon: &[u8],
) -> KResult {
    todo!("fs-writable-archives")
}
