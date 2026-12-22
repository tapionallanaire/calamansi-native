// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Installs CIA, TMD, ticket and content files, lists what is installed, and checks signatures (`am.cpp` lines 1 to
//! 2118 and 5896 to 5970, `trust_chain`). Used by `am`, by the app's install screen and by the bundle loader.

use cal3ds_api::KResult;
use cal3ds_common::files::{RandomRead, UserDirs};
use cal3ds_fs::archive::{ArchiveFile, MediaType};
use cal3ds_fs::ncch::{ExHeader, NcchHeader};
use cal3ds_fs::smdh::Smdh;
use cal3ds_fs::title::{Ticket, TitleMetadata};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstallStatus {
    Success,
    FailedToOpen,
    NotFound,
    Aborted,
    Invalid,
    Encrypted,
    CannotCheckBundle,
}

/// `TitleInfo` as `am` returns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TitleInfo {
    pub title_id: u64,
    pub size: u64,
    pub version: u16,
    pub unused: u16,
    pub kind: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ImportState {
    None,
    WaitingForImport,
    Resumable,
    WaitingForCommit,
    AlreadyExists,
    Deleting,
    NeedsCleanup,
}

#[derive(Clone, Copy, Debug)]
pub struct ImportTitle {
    pub title_id: u64,
    pub version: u16,
    pub state: ImportState,
    pub kind: u32,
    pub size: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ImportContent {
    pub content_id: u32,
    pub index: u16,
    pub state: ImportState,
    pub size: u64,
    pub current_size: u64,
}

/// A file a guest writes a CIA into. Installs while it arrives; `Drop` without `commit` removes what was written.
pub struct CiaWriter {
    _private: (),
}

impl CiaWriter {
    pub fn new(dirs: &UserDirs, media: MediaType, from_cdn: bool) -> Self {
        todo!("svc-a-am-install")
    }
    pub fn write(&mut self, offset: u64, data: &[u8]) -> KResult<usize> {
        todo!("svc-a-am-install")
    }
    pub fn set_ticket(&mut self, ticket: &Ticket) -> KResult {
        todo!("svc-a-am-install")
    }
    pub fn set_metadata(&mut self, tmd: &[u8]) -> KResult {
        todo!("svc-a-am-install")
    }
    pub fn write_content(&mut self, index: u16, offset: u64, data: &[u8]) -> KResult<usize> {
        todo!("svc-a-am-install")
    }
    pub fn metadata(&self) -> Option<&TitleMetadata> {
        todo!("svc-a-am-install")
    }
    /// The guest may import content it could not decrypt itself.
    pub fn authorize_decryption(&mut self) {
        todo!("svc-a-am-install")
    }
    pub fn commit(self) -> KResult {
        todo!("svc-a-am-install")
    }
}

/// An import through single tickets, TMDs and contents, shared by the files `am` hands out for it.
pub type ImportSession = Arc<Mutex<CiaWriter>>;

/// The files `am:net` hands out, as `Fs::open_file_session` takes them.
pub fn cia_file(writer: ImportSession) -> Box<dyn ArchiveFile> {
    todo!("svc-a-am-install")
}
pub fn metadata_file(writer: ImportSession) -> Box<dyn ArchiveFile> {
    todo!("svc-a-am-install")
}
pub fn content_file(writer: ImportSession, index: u16) -> Box<dyn ArchiveFile> {
    todo!("svc-a-am-install")
}
/// Collects a ticket; `commit_ticket` installs its bytes.
pub fn ticket_file(data: Arc<Mutex<Vec<u8>>>) -> Box<dyn ArchiveFile> {
    todo!("svc-a-am-install")
}
/// Title id and ticket id.
pub fn commit_ticket(dirs: &UserDirs, data: &[u8], check_signature: bool) -> KResult<(u64, u64)> {
    todo!("svc-a-am-install")
}

/// Progress gets done and total bytes, and returns `false` to stop.
pub fn install_cia(dirs: &UserDirs, path: &Path, progress: &mut dyn FnMut(u64, u64) -> bool) -> InstallStatus {
    todo!("svc-a-am-install")
}
/// Status, whether the file is compressed, and whether it is a bundle.
pub fn check_cia(path: &Path) -> (InstallStatus, bool, bool) {
    todo!("svc-a-am-install")
}
pub fn cia_info(path: &Path) -> KResult<(TitleInfo, Option<Smdh>)> {
    todo!("svc-a-am-install")
}
pub fn uninstall(dirs: &UserDirs, media: MediaType, title_id: u64) -> KResult {
    todo!("svc-a-am-install")
}
pub fn installed_titles(dirs: &UserDirs, media: MediaType) -> Vec<u64> {
    todo!("svc-a-am-install")
}
/// Title id and ticket id of each installed ticket.
pub fn installed_tickets(dirs: &UserDirs) -> Vec<(u64, u64)> {
    todo!("svc-a-am-install")
}
pub fn title_infos(dirs: &UserDirs, bundle: &BundledCias, media: MediaType, titles: &[u64]) -> KResult<Vec<TitleInfo>> {
    todo!("svc-a-am-install")
}
pub fn metadata(dirs: &UserDirs, media: MediaType, title_id: u64, update: bool) -> Option<TitleMetadata> {
    todo!("svc-a-am-install")
}

/// Update and DLC packed beside a game; `am` shows them as installed.
#[derive(Default)]
pub struct BundledCias {
    _private: (),
}

impl BundledCias {
    pub fn register(&mut self, path: &Path) -> bool {
        todo!("svc-a-am-install")
    }
    pub fn titles(&self) -> Vec<(u64, MediaType)> {
        todo!("svc-a-am-install")
    }
    pub fn has(&self, title_id: u64, media: MediaType, content: Option<u64>) -> bool {
        todo!("svc-a-am-install")
    }
    pub fn delete_content(&mut self, title_id: u64, media: MediaType, content: u64) -> bool {
        todo!("svc-a-am-install")
    }
    pub fn ticket(&self, title_id: u64) -> Option<&Ticket> {
        todo!("svc-a-am-install")
    }
    pub fn metadata(&self, title_id: u64, media: MediaType) -> Option<&TitleMetadata> {
        todo!("svc-a-am-install")
    }
    pub fn open_content(&self, title_id: u64, media: MediaType, index: u64) -> Option<Arc<dyn RandomRead>> {
        todo!("svc-a-am-install")
    }
}

/// `trust_chain`: signatures against the certificates of the user's console. None come with the app.
pub mod trust {
    use super::*;

    pub fn certificates_dir(dirs: &UserDirs) -> PathBuf {
        todo!("svc-a-am-install")
    }
    pub fn import_certificates(dirs: &UserDirs, chain: &[u8]) -> KResult {
        todo!("svc-a-am-install")
    }
    pub fn verify_ticket(dirs: &UserDirs, ticket: &Ticket) -> KResult {
        todo!("svc-a-am-install")
    }
    pub fn verify_metadata(dirs: &UserDirs, tmd: &TitleMetadata) -> KResult {
        todo!("svc-a-am-install")
    }
    pub fn verify_ncch(header: &NcchHeader, exheader: Option<&ExHeader>) -> KResult {
        todo!("svc-a-am-install")
    }
}
