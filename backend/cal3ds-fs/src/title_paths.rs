// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Where installed titles are. The archives need it, and `am` builds on it, so it is below both.

use crate::archive::MediaType;
use cal3ds_common::files::UserDirs;
use std::path::PathBuf;

/// `None` as media type of a title means the one that its id says.
pub fn media_type(title_id: u64) -> MediaType {
    todo!("svc-a-am-install")
}
pub fn title_path(dirs: &UserDirs, media: MediaType, title_id: u64) -> PathBuf {
    todo!("svc-a-am-install")
}
pub fn metadata_path(dirs: &UserDirs, media: MediaType, title_id: u64, update: bool) -> PathBuf {
    todo!("svc-a-am-install")
}
pub fn content_path(dirs: &UserDirs, media: MediaType, title_id: u64, index: usize, update: bool) -> PathBuf {
    todo!("svc-a-am-install")
}
pub fn ticket_path(dirs: &UserDirs, title_id: u64, ticket_id: u64) -> PathBuf {
    todo!("svc-a-am-install")
}
