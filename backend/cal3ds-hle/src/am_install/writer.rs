// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! Installs a title: a CIA that arrives as one file, or ticket, metadata and contents that arrive one by one.

use super::files_of_am::MAX_FILE_SIZE;
use super::ncch_writer::{NcchWriter, Target, WriteError};
use super::trust::{self, Trust, verify_ncch_with};
use super::{ImportContexts, codes, is_installable};
use aes::Aes128;
use aes::cipher::block_padding::NoPadding;
use aes::cipher::inout::InOutBuf;
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use cal3ds_api::KResult;
use cal3ds_common::files::{self, HostFile, OpenMode, UserDirs};
use cal3ds_fs::aes_keys::{self, Keys};
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::errors;
use cal3ds_fs::title::{CiaLayout, Ticket, TitleMetadata};
use cal3ds_fs::title_paths::{content_folder, content_path_in, metadata_path, ticket_path};
use cal3ds_fs::unique::{UniqueData, create_unique_crypto};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What comes before the contents of a CIA is kept in memory. A real one has a few KiB there.
const MAX_BEFORE_CONTENTS: u64 = 8 << 20;

/// Where a title goes, and whether it is checked. A copy of it prepares metadata on a worker, because that writes files.
#[derive(Clone)]
pub struct ImportTarget {
    dirs: UserDirs,
    media: MediaType,
    keys: &'static Keys,
    /// Encrypted contents are taken. Then all signatures have to be valid.
    is_authorized: bool,
    is_update: bool,
}
/// The metadata of a title and the files for its contents, which [`CiaWriter::apply_metadata`] takes.
pub struct PreparedMetadata {
    tmd: TitleMetadata,
    is_update: bool,
    /// Where it was saved. `None` if it was installed before.
    path: Option<PathBuf>,
    content_paths: Vec<PathBuf>,
}
impl ImportTarget {
    /// Checks and saves the metadata, beside that of an installed version if there is one.
    pub fn prepare_metadata(&self, data: &[u8]) -> KResult<PreparedMetadata> {
        let tmd = TitleMetadata::parse(data).map_err(|_| {
            log::error!("Could not read title metadata.");
            codes::INVALID_CIA_HEADER
        })?;
        tmd.print();
        self.check(&tmd)?;
        // An installed version keeps its metadata until this one is complete. Then its old contents can go.
        let is_installed = files::exists(&metadata_path(&self.dirs, self.media, tmd.title_id, false));
        let is_update = self.is_update || is_installed;
        let path = metadata_path(&self.dirs, self.media, tmd.title_id, is_update);
        tmd.save(&path).map_err(|_| {
            log::error!("Failed to install the title metadata.");
            errors::FILE_NOT_FOUND
        })?;
        self.with_paths(tmd, is_update, Some(path))
    }
    /// For contents that are added to an installed title. The console checks its metadata again then.
    pub fn prepare_additional_content(&self, tmd: TitleMetadata) -> KResult<PreparedMetadata> {
        self.check(&tmd)?;
        self.with_paths(tmd, self.is_update, None)
    }

    fn check(&self, tmd: &TitleMetadata) -> KResult {
        if !is_installable(self.media) {
            return Err(codes::INVALID_MEDIA_TYPE);
        }
        if self.is_authorized {
            Trust::new(&self.dirs, self.keys).verify_metadata(tmd)?;
        }
        if let Some(content) = tmd.contents.iter().find(|content| content.size > MAX_FILE_SIZE) {
            log::error!("Content {} of title {:016X} is too large: {:#x}", content.index, tmd.title_id, content.size);
            return Err(codes::INVALID_CIA_HEADER);
        }
        Ok(())
    }
    fn with_paths(&self, tmd: TitleMetadata, is_update: bool, path: Option<PathBuf>) -> KResult<PreparedMetadata> {
        let folder = content_folder(&self.dirs, self.media, tmd.title_id);
        let content_paths: Vec<_> = (0..tmd.contents.len()).filter_map(|i| content_path_in(&folder, &tmd, i)).collect();
        if let Some(Err(error)) = content_paths.first().and_then(|path| path.parent()).map(files::create_dir_all) {
            log::error!("Could not create the folder for the contents: {error}");
        }
        Ok(PreparedMetadata { tmd, is_update, path, content_paths })
    }
}

/// Offset in the CIA and size of all contents. `CiaLayout::content` starts to add from the first for each.
pub(super) fn content_ranges(layout: &CiaLayout, tmd: &TitleMetadata) -> Vec<(u64, u64)> {
    let mut offset = layout.contents.0;
    let range = |(i, content): (usize, &cal3ds_fs::title::Content)| {
        let size = if layout.is_present(i as u16) { content.size } else { 0 };
        let start = offset;
        offset = offset.saturating_add(size);
        (start, size)
    };
    tmd.contents.iter().enumerate().map(range).collect()
}

/// A content that is being written.
struct ContentState {
    path: PathBuf,
    /// In the CIA. Of a single content only the size counts.
    offset: u64,
    size: u64,
    written: u64,
    is_encrypted: bool,
    decryptor: Option<Decryptor>,
    /// Of the content without the encryption with the title key. `None` if it is not checked.
    hash: Option<Sha256>,
    /// From the first write on. Knows the headers when all is written.
    writer: Option<NcchWriter>,
}

/// AES-CBC over writes of any length. The C++ takes for granted that they are whole blocks.
struct Decryptor {
    cipher: cbc::Decryptor<Aes128>,
    rest: Vec<u8>,
}
impl Decryptor {
    fn new(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self { cipher: cbc::Decryptor::new(key.into(), iv.into()), rest: Vec::new() }
    }
    fn decrypt(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.rest);
        out.extend_from_slice(data);
        self.rest = out.split_off(out.len() & !0xF);
        let (blocks, _) = InOutBuf::from(&mut out[..]).into_chunks();
        self.cipher.decrypt_blocks_inout_mut(blocks);
        out
    }
}

/// `Ticket::decrypted_title_key` with these keys.
fn title_key(keys: &Keys, ticket: &Ticket) -> Option<[u8; 16]> {
    let iv = (u128::from(ticket.title_id) << 64).to_be_bytes();
    let mut key = ticket.title_key;
    let cipher = cbc::Decryptor::<Aes128>::new(&keys.common(ticket.common_key_index)?.into(), &iv.into());
    cipher.decrypt_padded_mut::<NoPadding>(&mut key).ok()?;
    Some(key)
}

/// Makes a file for a content; `true` if only this console may read it.
type CreateFile = fn(&Path, bool) -> io::Result<Box<dyn Target>>;
fn create_file(path: &Path, for_console: bool) -> io::Result<Box<dyn Target>> {
    Ok(if for_console {
        // So that this is no tool to get contents of the shop in a form that can be passed on.
        Box::new(create_unique_crypto(path)?)
    } else {
        Box::new(HostFile::open(path, OpenMode::Write)?)
    })
}

/// Installs a title while it arrives.
///
/// [`close`](Self::close), or dropping it, ends the installation. If the title is not complete then, its contents are
/// deleted, also those of an older version, but never its save data. A CIA is complete if all its contents are; with
/// `from_cdn` the caller says so with [`set_done`](Self::set_done), because a title may do without optional contents.
pub struct CiaWriter {
    target: ImportTarget,
    /// Ticket, metadata and contents come one by one.
    from_cdn: bool,
    compress: bool,
    pub(super) create_file: CreateFile,

    is_done: bool,
    is_cancelled: bool,
    is_additional: bool,
    verification_failed: bool,
    /// Whether it is over, and then whether the title is installed.
    closed: Option<bool>,

    written: u64,
    /// Of the CIA up to its contents.
    data: Vec<u8>,
    layout: Option<CiaLayout>,
    ticket: Option<Ticket>,
    tmd: Option<TitleMetadata>,
    /// If this wrote it. Only then is there anything to delete.
    metadata_path: Option<PathBuf>,
    title_key: Option<[u8; 16]>,
    /// Contents can come.
    is_ready: bool,
    contents: Vec<ContentState>,

    /// `am` sets it while a worker prepares the metadata. Until then no content is taken.
    pub metadata_pending: bool,
    /// For `am`: metadata was applied, so contents are not additional ones.
    pub metadata_provided: bool,
    pub(super) tracked: Option<(u64, Arc<Mutex<ImportContexts>>)>,
}

impl CiaWriter {
    pub fn new(dirs: &UserDirs, media: MediaType, from_cdn: bool) -> Self {
        Self::with_keys(dirs, media, from_cdn, aes_keys::keys())
    }
    pub(super) fn with_keys(dirs: &UserDirs, media: MediaType, from_cdn: bool, keys: &'static Keys) -> Self {
        Self {
            target: ImportTarget { dirs: dirs.clone(), media, keys, is_authorized: false, is_update: false },
            from_cdn,
            compress: false,
            create_file,
            is_done: false,
            is_cancelled: false,
            is_additional: false,
            verification_failed: false,
            closed: None,
            written: 0,
            data: Vec::new(),
            layout: None,
            ticket: None,
            tmd: None,
            metadata_path: None,
            title_key: None,
            is_ready: false,
            contents: Vec::new(),
            metadata_pending: false,
            metadata_provided: false,
            tracked: None,
        }
    }
    /// The setting `compress_cia_installs`. Before the first content.
    pub fn set_compression(&mut self, compress: bool) {
        self.compress = compress;
    }
    /// For the program that [`may_decrypt`](super::may_decrypt): encrypted contents are taken, and signatures are checked.
    /// Before anything is written.
    pub fn authorize_decryption(&mut self) {
        log::info!("Authorized encrypted CIA installation.");
        self.target.is_authorized = true;
    }
    /// Whether signatures are checked. `am` calls [`verify_content`](Self::verify_content) then.
    pub fn is_authorized(&self) -> bool {
        self.target.is_authorized
    }
    /// The size of a content's import context grows with each write through its file.
    pub fn track(&mut self, title_id: u64, contexts: Arc<Mutex<ImportContexts>>) {
        self.tracked = Some((title_id, contexts));
    }

    /// Of the CIA. Metadata and contents are only known when what comes before them is complete, so what comes first is
    /// kept: header, certificates, ticket and metadata. Whatever lies behind that must come in order.
    pub fn write(&mut self, offset: u64, data: &[u8]) -> KResult<usize> {
        if self.from_cdn || self.closed.is_some() {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        self.written += data.len() as u64;
        if self.layout.is_none() {
            self.keep(offset, data, CiaLayout::HEADER_SIZE as u64);
            let Ok(layout) = CiaLayout::parse(&self.data) else { return Ok(data.len()) };
            layout.print(None);
            self.layout = Some(layout);
        }
        let layout = self.layout.as_ref().expect("it was set");
        let (certificates, tmd_offset, before_contents) = (layout.certificates, layout.tmd.0, layout.contents.0);
        if before_contents > MAX_BEFORE_CONTENTS {
            log::error!("CIA content offset {before_contents:#x} is too large");
            return Err(codes::INVALID_CIA_HEADER);
        }
        self.keep(offset, data, before_contents);
        if self.data.len() as u64 >= before_contents && !self.is_ready {
            // Otherwise nobody needs them.
            if self.target.is_authorized {
                let (start, size) = (certificates.0 as usize, certificates.1 as usize);
                let chain =
                    self.data.get(start..).and_then(|data| data.get(..size)).ok_or(codes::INVALID_CIA_HEADER)?;
                self.trust().import_certificates(chain)?;
            }
            self.install_ticket()?;
            let prepared = self.target.prepare_metadata(self.data.get(tmd_offset as usize..).unwrap_or_default())?;
            self.apply_metadata(prepared)?;
        }
        if self.is_ready {
            self.write_contents(offset, data)?;
        }
        Ok(data.len())
    }
    /// The part of a write that is before `limit`.
    fn keep(&mut self, offset: u64, data: &[u8], limit: u64) {
        let end = offset.saturating_add(data.len() as u64).min(limit) as usize;
        if offset >= limit {
            return;
        }
        if self.data.len() < end {
            self.data.resize(end, 0);
        }
        let start = offset as usize;
        self.data[start..end].copy_from_slice(&data[..end - start]);
    }
    fn trust(&self) -> Trust<'static> {
        Trust::new(&self.target.dirs, self.target.keys)
    }

    fn install_ticket(&mut self) -> KResult {
        let offset = self.layout.as_ref().map_or(0, |layout| layout.ticket.0) as usize;
        let mut ticket = Ticket::parse(self.data.get(offset..).unwrap_or_default()).map_err(|_| {
            log::error!("Could not read ticket from CIA.");
            codes::INVALID_CIA_HEADER
        })?;
        let dirs = &self.target.dirs;
        if self.target.is_authorized {
            // Such a ticket is only good on the console it was issued to.
            if ticket.console_id != 0 {
                let console = UniqueData::load(dirs);
                if !ticket.is_personal(&console) {
                    return Err(trust::CONSOLE_ID_MISMATCH);
                }
                ticket.fix_up_title_key(&console).map_err(|_| trust::VERIFICATION_FAILED)?;
            }
            self.trust().verify_ticket(&ticket)?;
        }
        ticket.save(&ticket_path(dirs, ticket.title_id, ticket.ticket_id)).map_err(|_| {
            log::error!("Failed to install ticket file from CIA.");
            errors::FILE_NOT_FOUND
        })?;
        self.ticket = Some(ticket);
        Ok(())
    }

    /// `CIAFile::ProvideTicket`: one that is installed already.
    pub fn set_ticket(&mut self, ticket: &Ticket) -> KResult {
        if !self.from_cdn {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        self.ticket = Some(ticket.clone());
        Ok(())
    }
    /// Prepares and applies it. To write the files on a worker, use [`target`](Self::target) and
    /// [`apply_metadata`](Self::apply_metadata).
    pub fn set_metadata(&mut self, tmd: &[u8]) -> KResult {
        let prepared = self.target.prepare_metadata(tmd)?;
        self.apply_metadata(prepared)
    }
    pub fn target(&self) -> ImportTarget {
        self.target.clone()
    }
    pub fn apply_metadata(&mut self, prepared: PreparedMetadata) -> KResult {
        self.metadata_path.clone_from(&prepared.path);
        self.apply(prepared)
    }
    /// Contents for a title that is installed. If the import is given up, those that it has stay.
    pub fn apply_additional_content(&mut self, prepared: PreparedMetadata) -> KResult {
        if !self.from_cdn || self.ticket.is_none() || self.is_ready {
            log::error!("Ticket not provided yet");
            return Err(codes::INVALID_IMPORT_ARGUMENT);
        }
        self.is_additional = true;
        self.apply(prepared)
    }
    fn apply(&mut self, prepared: PreparedMetadata) -> KResult {
        let PreparedMetadata { tmd, is_update, content_paths, .. } = prepared;
        self.target.is_update = is_update;
        self.is_ready = false;
        let ranges = match &self.layout {
            Some(layout) => content_ranges(layout, &tmd),
            None => tmd.contents.iter().map(|content| (0, content.size)).collect(),
        };
        let has_encrypted = tmd.has_encrypted_content(self.layout.as_ref());
        self.contents = content_paths
            .into_iter()
            .zip(ranges)
            .map(|(path, (offset, size))| ContentState {
                path,
                offset,
                size,
                written: 0,
                is_encrypted: false,
                decryptor: None,
                hash: None,
                writer: None,
            })
            .collect();
        let title_id = tmd.title_id;
        self.tmd = Some(tmd);

        let ticket = self.ticket.as_ref();
        if self.target.is_authorized && ticket.is_none_or(|ticket| ticket.title_id != title_id) {
            log::error!("Ticket and title metadata are for different titles.");
            return Err(trust::INVALID_ARGUMENT);
        }
        let mut key = None;
        if has_encrypted {
            if !self.target.is_authorized {
                log::error!("Blocked unauthorized encrypted CIA installation.");
                return Err(codes::NOT_AUTHORIZED);
            }
            key = ticket.and_then(|ticket| title_key(self.target.keys, ticket));
            if key.is_none() {
                log::error!("Could not read title key from ticket for encrypted CIA.");
                return Err(errors::FILE_NOT_FOUND);
            }
        }
        for index in 0..self.contents.len() {
            self.start_over(index, key.as_ref());
        }
        self.title_key = key;
        self.is_ready = true;
        Ok(())
    }
    fn start_over(&mut self, index: usize, key: Option<&[u8; 16]>) {
        let Some(tmd) = &self.tmd else { return };
        let content = &mut self.contents[index];
        content.written = 0;
        content.is_encrypted = tmd.contents[index].is_encrypted();
        content.decryptor = key.map(|key| Decryptor::new(key, &tmd.content_iv(index)));
        content.hash = self.target.is_authorized.then(Sha256::new);
        content.writer = None;
    }

    /// A write can have the end of one content and the start of the next, or a part of one.
    fn write_contents(&mut self, offset: u64, data: &[u8]) -> KResult {
        let end = offset.saturating_add(data.len() as u64);
        // Contents lie one after the other.
        let first = self.contents.partition_point(|content| content.offset.saturating_add(content.size) <= offset);
        for index in first..self.contents.len() {
            let content = &self.contents[index];
            if content.offset >= end {
                break;
            }
            let start = content.offset.saturating_add(content.written);
            // Something between what is there and this write was left out, or it is all there.
            if content.written >= content.size || start < offset || start >= end {
                continue;
            }
            let stop = end.min(content.offset.saturating_add(content.size));
            self.store(index, &data[(start - offset) as usize..(stop - offset) as usize])?;
            // The console finishes each content as soon as all of it is there.
            let content = &self.contents[index];
            if self.target.is_authorized && content.written == content.size {
                self.verify_content(index as u16)?;
            }
        }
        Ok(())
    }
    /// The next part of a content that comes by itself. The offset is not looked at, as in the C++. What is more than the
    /// content has is left out.
    pub fn write_content(&mut self, index: u16, _offset: u64, data: &[u8]) -> KResult<usize> {
        if !self.from_cdn || self.closed.is_some() {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        let Some(content) = self.contents.get(usize::from(index)).filter(|_| self.is_ready) else {
            log::error!("Invalid content index {index} for write");
            return Err(codes::INVALID_IMPORT_ARGUMENT);
        };
        let len = (content.size - content.written).min(data.len() as u64) as usize;
        self.store(index.into(), &data[..len])?;
        Ok(len)
    }
    /// Not more than is missing.
    fn store(&mut self, index: usize, data: &[u8]) -> KResult {
        if data.is_empty() {
            return Ok(());
        }
        let ImportTarget { dirs, keys, is_authorized, .. } = &self.target;
        let content = &mut self.contents[index];
        let writer = match &mut content.writer {
            Some(writer) => writer,
            none => {
                let writer = (self.create_file)(&content.path, *is_authorized)
                    .and_then(|file| NcchWriter::new(file, *is_authorized, self.compress));
                none.insert(writer.map_err(|error| {
                    log::error!("Could not create {}: {error}", content.path.display());
                    codes::INVALID_IMPORT_STATE
                })?)
            }
        };
        let mut plain = None;
        if content.is_encrypted {
            let Some(decryptor) = &mut content.decryptor else {
                log::error!("No key for content {index}");
                return Err(codes::INVALID_IMPORT_STATE);
            };
            plain = Some(decryptor.decrypt(data));
        }
        let plain = plain.as_deref().unwrap_or(data);
        if let Some(hash) = &mut content.hash {
            hash.update(plain);
        }
        let is_complete = content.written + data.len() as u64 == content.size;
        let mut result = writer.write(keys, dirs, plain);
        if is_complete && result.is_ok() {
            result = writer.finish();
            // Not a whole number of blocks.
            if content.decryptor.as_ref().is_some_and(|decryptor| !decryptor.rest.is_empty()) {
                result = Err(WriteError::Failed);
            }
        }
        result.map_err(|error| match error {
            WriteError::Encrypted => codes::NOT_AUTHORIZED,
            WriteError::Failed => codes::INVALID_IMPORT_STATE,
        })?;
        content.written += data.len() as u64;
        log::debug!("Wrote {:#x} to content {index}, total {:#x}", data.len(), content.written);
        Ok(())
    }
    /// Checks a content that is complete. If it is not what the metadata says, the title will not be installed.
    pub fn verify_content(&mut self, index: u16) -> KResult {
        let result = self.check_content(index.into());
        self.verification_failed |= result.is_err();
        result
    }
    fn check_content(&mut self, index: usize) -> KResult {
        let (Some(tmd), Some(content)) = (&self.tmd, self.contents.get_mut(index)) else {
            return Err(trust::INVALID_ARGUMENT);
        };
        let expected = &tmd.contents[index];
        let hash = content.hash.take().filter(|_| content.written == expected.size).ok_or_else(|| {
            log::error!("Content {index} has the wrong size");
            trust::INVALID_ARGUMENT
        })?;
        if hash.finalize()[..] != expected.hash {
            log::error!("Content {index} hash does not match the title metadata");
            return Err(trust::VERIFICATION_FAILED);
        }
        // Programs of the DSi are no NCCH.
        if tmd.title_id >> 46 == 0x12 {
            return Ok(());
        }
        let Some((header, exheader)) = content.writer.as_ref().and_then(NcchWriter::headers) else {
            log::error!("Content {index} is not an NCCH");
            return Err(trust::INVALID_NCCH);
        };
        verify_ncch_with(self.target.keys, &header, exheader)
    }
    /// Deletes what was written of a content, which can then be imported from its start again.
    ///
    /// The C++ looks its path up as that of a content of the next update, which is often another one.
    pub fn discard_content(&mut self, index: u16) {
        let index = usize::from(index);
        if index >= self.contents.len() || self.closed.is_some() {
            return;
        }
        // The title may have had this content before, and nothing has come to replace it.
        if self.contents[index].writer.is_none() {
            return;
        }
        let key = self.title_key;
        self.start_over(index, key.as_ref());
        let path = &self.contents[index].path;
        if let Err(error) = files::delete(path) {
            log::error!("Could not delete {}: {error}", path.display());
        }
    }

    pub fn metadata(&self) -> Option<&TitleMetadata> {
        self.tmd.as_ref()
    }
    pub fn ticket(&self) -> Option<&Ticket> {
        self.ticket.as_ref()
    }
    /// Bytes of the CIA that came in, whether they were of use or not.
    pub fn written(&self) -> u64 {
        self.written
    }
    /// Files of the contents that came.
    pub fn installed_contents(&self) -> impl Iterator<Item = &Path> {
        self.contents.iter().filter(|content| content.written != 0).map(|content| &*content.path)
    }

    /// All contents that were wanted are there.
    pub fn set_done(&mut self) {
        self.is_done = true;
    }
    /// Gives the installation up.
    pub fn cancel(&mut self) {
        self.is_cancelled = true;
        self.close();
    }
    /// Ends the installation. Whether the title is installed, also if it was closed before.
    pub fn close(&mut self) -> bool {
        if let Some(installed) = self.closed {
            return installed;
        }
        let is_complete = if self.from_cdn {
            self.is_done
        } else {
            self.is_ready && self.contents.iter().all(|content| content.written >= content.size)
        };
        let installed = is_complete && !self.is_cancelled && !self.verification_failed;
        self.closed = Some(installed);
        // Windows does not delete open files.
        self.contents.iter_mut().for_each(|content| content.writer = None);
        if !installed {
            self.remove_contents()
        } else if self.is_usable() {
            self.remove_old_version()
        }
        installed
    }
    /// [`set_done`](Self::set_done) and [`close`](Self::close).
    pub fn commit(mut self) -> KResult {
        self.set_done();
        if self.close() { Ok(()) } else { Err(codes::INVALID_IMPORT_STATE) }
    }

    /// Whether the new version can take the place of the old one. `am` can call an import done whose metadata was refused,
    /// or that is without a content it needs. Then the old version stays, as it always does in the C++.
    fn is_usable(&self) -> bool {
        let Some(tmd) = self.tmd.as_ref().filter(|_| self.is_ready) else { return false };
        self.contents.iter().zip(&tmd.contents).all(|(content, info)| {
            info.is_optional()
                || content.written >= content.size
                // Both versions have it.
                || content.written == 0 && files::exists(&content.path)
        })
    }
    fn remove_contents(&self) {
        log::error!("The installation was not completed");
        let (Some(tmd), Some(_), false) = (&self.tmd, &self.metadata_path, self.is_additional) else { return };
        // Only this folder: the save data of the user is beside it.
        let folder = content_folder(&self.target.dirs, self.target.media, tmd.title_id);
        if let Err(error) = files::delete_dir_all(&folder) {
            log::error!("Could not delete {}: {error}", folder.display());
        }
    }
    fn remove_old_version(&self) {
        let (Some(tmd), Some(path)) = (&self.tmd, &self.metadata_path) else { return };
        let old_path = metadata_path(&self.target.dirs, self.target.media, tmd.title_id, false);
        if old_path == *path || !files::exists(path) {
            return;
        }
        let delete = |path: &Path| {
            if let Err(error) = files::delete(path) {
                log::error!("Could not delete {}: {error}", path.display());
            }
        };
        // A content that both versions have was written anew, or did not have to be.
        let folder = content_folder(&self.target.dirs, self.target.media, tmd.title_id);
        let kept: std::collections::HashSet<_> =
            (0..tmd.contents.len()).filter_map(|index| content_path_in(&folder, tmd, index)).collect();
        if let Ok(old) = TitleMetadata::load(&old_path) {
            let old = (0..old.contents.len()).filter_map(|index| content_path_in(&folder, &old, index));
            old.filter(|path| !kept.contains(path)).for_each(|path| delete(&path));
        }
        delete(&old_path);
    }
}
impl Drop for CiaWriter {
    fn drop(&mut self) {
        self.close();
    }
}
