// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Installs CIA, TMD, ticket and content files, lists what is installed, and checks signatures (`am.cpp` lines 1 to
//! 2118 and 5896 to 5970, `trust_chain`). Used by `am`, by the app's install screen and by the bundle loader.
//!
//! | C++ | Rust |
//! |---|---|
//! | `CIAFile` | [`CiaWriter`]; as a file for a session, [`CiaFile`] |
//! | `CurrentImportingTitle` | a [`CiaWriter`] too, in an [`ImportSession`] |
//! | `TicketFile`, `TMDFile`, `ContentFile` | [`TicketFile`], [`MetadataFile`], [`ContentFile`] |
//! | `NCCHCryptoFile` | `ncch_writer::NcchWriter` |
//! | `BundleCIAHandler` | [`BundledCias`] |
//! | `Module::ScanFor*`, `am_lists_mutex` | [`TitleLists`] |
//! | the import contexts of `Module` | [`ImportContexts`] |
//!
//! Encrypted titles are only installed for a title of the console that is allowed to ([`may_decrypt`]), with the keys and
//! certificates of the user. What comes out is encrypted for the user's console again. All others get an error.
//!
//! Where this differs from the C++:
//!
//! - No certificates come with the program. The C++ has those of the shop in it; here they come from the first CIA with a
//!   valid chain, or through `am:net`.
//! - After an update all contents that only the old version had are deleted. The C++ stops at the first that both have.
//! - An update that is imported piece by piece takes the place of the old version when it is done and has all it
//!   needs. In the C++ the old metadata stays, and with it the old version.
//! - Contents that are imported piece by piece may take turns, and one that was cancelled can be imported again. The C++
//!   starts the file anew at each change, but goes on counting.
//! - An error of the host while it writes ends the installation. The C++ does not look.

use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, ResultCode};
use cal3ds_common::files::{self, RandomRead, UserDirs};
use cal3ds_common::settings::{Hack, is_listed};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::ncch::{Ncch, Partition};
use cal3ds_fs::title::{Ticket, TitleMetadata, content_index};
use cal3ds_fs::title_paths;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

mod bundle;
mod files_of_am;
mod install;
mod ncch_writer;
mod scan;
#[cfg(test)]
mod tests;
pub mod trust;
mod writer;

pub use bundle::BundledCias;
pub use files_of_am::{
    CiaFile, ContentFile, MetadataFile, TicketFile, cia_file, commit_ticket, content_file, metadata_file, ticket_file,
};
pub use install::{InstallStatus, check_cia, cia_info, install_cia, install_cia_with};
pub use scan::{Lists, TitleLists, installed_tickets, installed_titles};
pub use writer::{CiaWriter, ImportTarget, PreparedMetadata};

/// Results of `am`.
pub mod codes {
    use super::*;

    const fn permanent(description: u32, summary: ErrorSummary) -> ResultCode {
        ResultCode::new(description, ErrorModule::AM, summary, ErrorLevel::Permanent)
    }
    pub const INVALID_CIA_HEADER: ResultCode = permanent(104, ErrorSummary::InvalidArgument);
    pub const INVALID_IMPORT_STATE: ResultCode = permanent(4, ErrorSummary::InvalidState);
    /// The same for a call that names the wrong content, or comes before the ticket.
    pub const INVALID_IMPORT_ARGUMENT: ResultCode = permanent(4, ErrorSummary::InvalidArgument);
    pub const NOT_AUTHORIZED: ResultCode =
        permanent(ErrorDescription::NotAuthorized as u32, ErrorSummary::InvalidState);
    pub const NOT_FOUND: ResultCode = permanent(ErrorDescription::NotFound as u32, ErrorSummary::InvalidState);
    pub const READ_NOT_SUPPORTED: ResultCode = ResultCode::unimplemented(ErrorModule::AM);
    pub const INVALID_MEDIA_TYPE: ResultCode = ResultCode::new(
        ErrorDescription::InvalidEnumValue as u32,
        ErrorModule::AM,
        ErrorSummary::InvalidArgument,
        ErrorLevel::Usage,
    );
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
impl ImportState {
    pub fn is_pending(self) -> bool {
        matches!(self, Self::WaitingForImport | Self::WaitingForCommit | Self::Resumable)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ImportTitle {
    pub title_id: u64,
    pub version: u16,
    pub state: ImportState,
    pub kind: u32,
    pub size: u64,
}
impl ImportTitle {
    /// As the guest reads it.
    pub fn to_bytes(&self) -> [u8; 0x18] {
        let mut out = [0; 0x18];
        out[..8].copy_from_slice(&self.title_id.to_le_bytes());
        out[8..10].copy_from_slice(&self.version.to_le_bytes());
        out[10] = self.state as u8;
        out[12..16].copy_from_slice(&self.kind.to_le_bytes());
        out[16..].copy_from_slice(&self.size.to_le_bytes());
        out
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ImportContent {
    pub content_id: u32,
    pub index: u16,
    pub state: ImportState,
    pub size: u64,
    pub current_size: u64,
}
impl ImportContent {
    /// As the guest reads it.
    pub fn to_bytes(&self) -> [u8; 0x18] {
        let mut out = [0; 0x18];
        out[..4].copy_from_slice(&self.content_id.to_le_bytes());
        out[4..6].copy_from_slice(&self.index.to_le_bytes());
        out[6] = self.state as u8;
        out[8..16].copy_from_slice(&self.size.to_le_bytes());
        out[16..].copy_from_slice(&self.current_size.to_le_bytes());
        out
    }
}

/// What is being imported piece by piece. `am` shares it with the files it hands out ([`CiaWriter::track`]), because a
/// context can go while its file is open.
#[derive(Default)]
pub struct ImportContexts {
    pub titles: BTreeMap<u64, ImportTitle>,
    /// Of each title in the order in which they were added.
    pub contents: BTreeMap<u64, Vec<ImportContent>>,
}
impl ImportContexts {
    /// The first of this title with the index.
    pub fn content_mut(&mut self, title_id: u64, index: u16) -> Option<&mut ImportContent> {
        self.contents.get_mut(&title_id)?.iter_mut().find(|content| content.index == index)
    }
    pub fn pending_contents(&self, title_id: u64) -> BTreeSet<u16> {
        let contents = self.contents.get(&title_id).into_iter().flatten();
        contents.filter(|content| content.state.is_pending()).map(|content| content.index).collect()
    }
    pub fn is_title_pending(&self, title_id: u64) -> bool {
        self.titles.get(&title_id).is_some_and(|title| title.state.is_pending())
    }
}

/// An import through single tickets, TMDs and contents, shared by the files `am` hands out for it.
pub type ImportSession = Arc<Mutex<CiaWriter>>;

/// Whether this title of the console may install what is encrypted. Its imports are checked in return
/// ([`CiaWriter::authorize_decryption`]).
pub fn may_decrypt(title_id: u64) -> bool {
    is_listed(Hack::DecryptionAuthorized, title_id)
}
/// Nothing is installed on a game card.
pub fn is_installable(media: MediaType) -> bool {
    media != MediaType::GameCard
}

/// Deletes the contents of a title. Its save data stays.
pub fn uninstall(dirs: &UserDirs, media: MediaType, title_id: u64) -> KResult {
    if !is_installable(media) {
        return Err(codes::INVALID_MEDIA_TYPE);
    }
    let folder = title_paths::content_folder(dirs, media, title_id);
    if !files::exists(&folder) {
        return Err(codes::NOT_FOUND);
    }
    files::delete_dir_all(&folder).map_err(|error| {
        log::error!("could not delete {}: {error}", folder.display());
        codes::NOT_FOUND
    })
}

/// `GetTitleInfoFromList`. Fails at the first title that is not there. For a game card there is [`game_card_info`].
pub fn title_infos(dirs: &UserDirs, bundle: &BundledCias, media: MediaType, titles: &[u64]) -> KResult<Vec<TitleInfo>> {
    let info = |title_id: &u64| {
        let tmd = metadata_or_bundled(dirs, bundle, media, *title_id, false).ok_or_else(|| {
            log::debug!("title {title_id:016X} was not found");
            codes::NOT_FOUND
        })?;
        // On the console it is the size of all that the title has, with its save data.
        Ok(TitleInfo { size: main_size(&tmd), ..info_of(*title_id, &tmd) })
    };
    titles.iter().map(info).collect()
}
/// What `am` says of the title on the game card. `card` is the file that stands for it.
pub fn game_card_info(card: Option<&Path>, title_id: u64) -> KResult<TitleInfo> {
    let ncch = card.and_then(|card| Ncch::open(card, 0).ok()).filter(|ncch| ncch.is_ncsd);
    let exheader = ncch.and_then(|ncch| ncch.exheader).filter(|exheader| exheader.program_id == title_id);
    let Some(exheader) = exheader else {
        log::debug!("title {title_id:016X} is not on the game card");
        return Err(codes::NOT_FOUND);
    };
    // What Process9 does. What the numbers mean is not known.
    Ok(TitleInfo { title_id, size: 0, version: exheader.remaster_version << 10, unused: 0, kind: 0x40 })
}
/// The program id of a game card.
pub fn game_card_title(card: &Path) -> Option<u64> {
    Some(Partition::open(files::open_random(card).ok()?, 0).ok()?.header.program_id())
}
fn info_of(title_id: u64, tmd: &TitleMetadata) -> TitleInfo {
    TitleInfo { title_id, size: 0, version: tmd.title_version, unused: 0, kind: tmd.title_type }
}
fn main_size(tmd: &TitleMetadata) -> u64 {
    tmd.contents.get(content_index::MAIN).map_or(0, |content| content.size)
}

/// Of an installed title. `update` is for a version that is being installed over it.
pub fn metadata(dirs: &UserDirs, media: MediaType, title_id: u64, update: bool) -> Option<TitleMetadata> {
    if !is_installable(media) {
        return None;
    }
    TitleMetadata::load(&title_paths::metadata_path(dirs, media, title_id, update)).ok()
}
/// `GetTitleMetadata`: installed, or else from the bundle that is running.
pub fn metadata_or_bundled(
    dirs: &UserDirs,
    bundle: &BundledCias,
    media: MediaType,
    title_id: u64,
    update: bool,
) -> Option<TitleMetadata> {
    metadata(dirs, media, title_id, update).or_else(|| bundle.metadata(title_id, media).filter(|_| !update).cloned())
}
/// `GetTicket`: installed, or else from the bundle.
pub fn ticket_or_bundled(dirs: &UserDirs, bundle: &BundledCias, title_id: u64, ticket_id: u64) -> Option<Ticket> {
    let installed = Ticket::load(&title_paths::ticket_path(dirs, title_id, ticket_id));
    installed.ok().or_else(|| bundle.ticket(title_id).cloned())
}
/// `TitleContentExists`
pub fn content_exists(dirs: &UserDirs, bundle: &BundledCias, media: MediaType, title_id: u64, index: u16) -> bool {
    installed_content(dirs, media, title_id, index).is_some() || bundle.has_content(title_id, media, index.into())
}
/// `GetTitleContent`: installed, or else from the bundle.
pub fn open_content(
    dirs: &UserDirs,
    bundle: &BundledCias,
    media: MediaType,
    title_id: u64,
    index: u16,
) -> Option<Arc<dyn RandomRead>> {
    match installed_content(dirs, media, title_id, index) {
        Some(path) => files::open_random(&path).ok(),
        None => bundle.open_content(title_id, media, index.into()),
    }
}
fn installed_content(dirs: &UserDirs, media: MediaType, title_id: u64, index: u16) -> Option<std::path::PathBuf> {
    let path = title_paths::content_path(dirs, media, title_id, index.into(), false);
    // An empty path is the top folder of the storage of Android.
    (!path.as_os_str().is_empty() && files::exists(&path)).then_some(path)
}
