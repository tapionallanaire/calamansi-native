// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-artic`: Artic Base: remote archives, cache, secure values and network loader.
//!
//! Archives, RomFS and secure values of a console that runs Artic Base.

use crate::LoadResult;
use crate::archive::{Archive, ArchiveId, ArchivePath};
use crate::romfs::RomFs;
use crate::save::SecureValueBackend;
use cal3ds_api::KResult;
use cal3ds_net::artic::Client;
use std::collections::BTreeMap;
use std::sync::Arc;

/// `ArticCache`: pages of a remote file that were read.
pub struct FileCache {
    _private: (),
}
/// Caches by archive and file path. A factory keeps one, so that reopening a file is fast.
#[derive(Default)]
pub struct Caches {
    files: parking_lot::Mutex<BTreeMap<Vec<u8>, Arc<FileCache>>>,
}
impl Caches {
    pub fn clear(&self) {
        self.files.lock().clear();
    }
}

/// `event` is the traffic bit shown while a file is open.
pub fn open_archive(
    client: &Arc<Client>,
    id: ArchiveId,
    path: &ArchivePath,
    event: u32,
    caches: &Arc<Caches>,
    clear_on_close: bool,
) -> KResult<Box<dyn Archive>> {
    todo!("fs-artic")
}
pub fn romfs(client: &Arc<Client>, update: bool) -> LoadResult<Arc<dyn RomFs>> {
    todo!("fs-artic")
}
pub fn secure_values(client: &Arc<Client>) -> Arc<dyn SecureValueBackend> {
    todo!("fs-artic")
}
