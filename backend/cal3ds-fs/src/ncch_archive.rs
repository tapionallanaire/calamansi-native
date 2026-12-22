// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-ncch-container`: NCSD, NCCH and ExeFS container, code patches and external mods, SMDH, NCCH and SelfNCCH archives.
//!
//! `SelfNCCH` (the running title) and `NCCH` (any installed title).

use crate::archive::{ArchiveFactory, ArchivePath, MediaType};
use crate::romfs::RomFs;
use cal3ds_api::KResult;
use cal3ds_common::files::UserDirs;
use cal3ds_net::artic::Client;
use std::sync::Arc;

/// What a title shows of itself. The loader fills it.
#[derive(Clone, Default)]
pub struct SelfNcchData {
    pub icon: Option<Arc<Vec<u8>>>,
    pub logo: Option<Arc<Vec<u8>>>,
    pub banner: Option<Arc<Vec<u8>>>,
    pub romfs: Option<Arc<dyn RomFs>>,
    pub update_romfs: Option<Arc<dyn RomFs>>,
}

/// Data by program id. It is a factory as well: `Arc<SelfNcch>` goes into the archive manager.
#[derive(Default)]
pub struct SelfNcch {
    titles: parking_lot::Mutex<std::collections::BTreeMap<u64, SelfNcchData>>,
}
impl SelfNcch {
    pub fn register(&self, program_id: u64, data: SelfNcchData) {
        self.titles.lock().insert(program_id, data);
    }
    pub fn factory(self: &Arc<Self>) -> Arc<dyn ArchiveFactory> {
        todo!("fs-ncch-container")
    }
}

/// Serves the open source replacements for system archives (Mii data, fonts, country list) if the title
/// is not installed.
pub fn ncch(dirs: &UserDirs, artic: Option<Arc<Client>>) -> Arc<dyn ArchiveFactory> {
    todo!("fs-ncch-container")
}
pub fn archive_path(title_id: u64, media: MediaType) -> ArchivePath {
    todo!("fs-ncch-container")
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum NcchPart {
    RomFs = 0,
    Code = 1,
    ExeFs = 2,
}
pub fn file_path(save_data: bool, content: u32, part: NcchPart, section: [u8; 8]) -> ArchivePath {
    todo!("fs-ncch-container")
}
/// The whole file `content` of a title, for services that need a shared resource.
pub fn read_shared_romfs(dirs: &UserDirs, title_id: u64) -> KResult<Vec<u8>> {
    todo!("fs-ncch-container")
}
