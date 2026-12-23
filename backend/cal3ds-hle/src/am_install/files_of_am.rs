// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-install`: AM core: CIA/ticket/TMD install, NCCH write, bundles, title and ticket paths and scans, trust chain.
//!
//! The files `am:net` hands out: what a program writes into them is installed. None of them can be read.
//!
//! `am` gets them back from the session with `(file as &mut dyn Any).downcast_mut()`.

use super::{CiaWriter, ImportSession, codes, trust};
use cal3ds_api::{KResult, ResultCode};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::archive::ArchiveFile;
use cal3ds_fs::title::Ticket;
use cal3ds_fs::unique::UniqueData;
use cal3ds_fs::{errors, title_paths};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The console has these files on FAT32.
pub(super) const MAX_FILE_SIZE: u64 = u32::MAX as u64;

/// Puts data where it belongs in a file that is kept in memory.
fn collect(file: &mut Vec<u8>, offset: u64, data: &[u8]) -> KResult<usize> {
    let end = offset.checked_add(data.len() as u64).filter(|end| *end <= MAX_FILE_SIZE);
    let end = end.ok_or(errors::WRITE_BEYOND_END)? as usize;
    if file.len() < end {
        // The offset is the program's, and may ask for more memory than there is.
        file.try_reserve_exact(end - file.len()).map_err(|_| errors::WRITE_BEYOND_END)?;
        file.resize(end, 0);
    }
    file[offset as usize..end].copy_from_slice(data);
    Ok(data.len())
}

/// What the files have in common.
macro_rules! write_only {
    () => {
        fn read(&self, _: u64, _: &mut [u8]) -> KResult<usize> {
            Err(codes::READ_NOT_SUPPORTED)
        }
        fn set_size(&self, _: u64) -> bool {
            false
        }
    };
}

/// A whole CIA. To close it is to finish the installation, or to give it up if something is missing.
pub struct CiaFile(ImportSession);
impl CiaFile {
    pub fn session(&self) -> &ImportSession {
        &self.0
    }
}
impl ArchiveFile for CiaFile {
    write_only!();
    fn write(&self, offset: u64, data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        self.0.lock().write(offset, data)
    }
    fn size(&self) -> u64 {
        self.0.lock().written()
    }
    fn close(&self) {
        self.0.lock().close();
    }
}

/// Collects title metadata. `am` takes the [`data`](Self::data) and gives it to the writer.
pub struct MetadataFile {
    writer: ImportSession,
    data: Mutex<Vec<u8>>,
    written: AtomicU64,
}
impl MetadataFile {
    /// To see whether the import is still the one the file was made for (`Arc::ptr_eq`).
    pub fn session(&self) -> &ImportSession {
        &self.writer
    }
    /// A copy: the program can go on writing while the first is installed.
    pub fn data(&self) -> Vec<u8> {
        self.data.lock().clone()
    }
}
impl ArchiveFile for MetadataFile {
    write_only!();
    fn write(&self, offset: u64, data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        let len = collect(&mut self.data.lock(), offset, data)?;
        self.written.fetch_add(len as u64, Ordering::Relaxed);
        Ok(len)
    }
    fn size(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }
}

/// One content of a title. The data has to come in order; the offset is not looked at.
pub struct ContentFile {
    writer: ImportSession,
    index: u16,
    /// Before this file was opened.
    written: u64,
}
impl ContentFile {
    /// Goes on with a content of which `written` bytes are there.
    pub fn resumed(writer: ImportSession, index: u16, written: u64) -> Self {
        Self { writer, index, written }
    }
    pub fn session(&self) -> &ImportSession {
        &self.writer
    }
    pub fn index(&self) -> u16 {
        self.index
    }
}
impl ArchiveFile for ContentFile {
    write_only!();
    fn write(&self, _offset: u64, data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        self.writer.lock().import_content(self.index, data)
    }
    /// As in the C++ without what is written through this file.
    fn size(&self) -> u64 {
        self.written
    }
}

/// Collects a ticket.
pub struct TicketFile {
    data: Arc<Mutex<Vec<u8>>>,
    written: AtomicU64,
}
impl TicketFile {
    /// A copy, as in [`MetadataFile::data`].
    pub fn data(&self) -> Vec<u8> {
        self.data.lock().clone()
    }
}
impl ArchiveFile for TicketFile {
    write_only!();
    fn write(&self, offset: u64, data: &[u8], _flush: bool, _update_time: bool) -> KResult<usize> {
        let len = collect(&mut self.data.lock(), offset, data)?;
        self.written.fetch_add(len as u64, Ordering::Relaxed);
        Ok(len)
    }
    fn size(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }
}

/// The files `am:net` hands out, as `Fs::open_file_session` takes them.
pub fn cia_file(writer: ImportSession) -> Box<dyn ArchiveFile> {
    Box::new(CiaFile(writer))
}
pub fn metadata_file(writer: ImportSession) -> Box<dyn ArchiveFile> {
    Box::new(MetadataFile { writer, data: Mutex::default(), written: AtomicU64::new(0) })
}
pub fn content_file(writer: ImportSession, index: u16) -> Box<dyn ArchiveFile> {
    Box::new(ContentFile::resumed(writer, index, 0))
}
/// Collects a ticket; [`commit_ticket`] installs its bytes.
pub fn ticket_file(data: Arc<Mutex<Vec<u8>>>) -> Box<dyn ArchiveFile> {
    Box::new(TicketFile { data, written: AtomicU64::new(0) })
}

/// Installs a ticket. Returns its title id and ticket id.
pub fn commit_ticket(dirs: &UserDirs, data: &[u8], check_signature: bool) -> KResult<(u64, u64)> {
    let mut ticket = Ticket::parse(data).map_err(|_| {
        log::error!("The ticket is not valid");
        ResultCode::UNKNOWN
    })?;
    if ticket.console_id != 0 {
        let console = UniqueData::load(dirs);
        if check_signature && !ticket.is_personal(&console) {
            return Err(trust::CONSOLE_ID_MISMATCH);
        }
        ticket.fix_up_title_key(&console).map_err(|_| ResultCode::UNKNOWN)?;
    }
    if check_signature {
        trust::verify_ticket(dirs, &ticket)?;
    }
    ticket.save(&title_paths::ticket_path(dirs, ticket.title_id, ticket.ticket_id)).map_err(|_| {
        log::error!("Could not write the ticket");
        ResultCode::UNKNOWN
    })?;
    Ok((ticket.title_id, ticket.ticket_id))
}

impl CiaWriter {
    /// A write of the program, which [`CiaWriter::track`]ed contexts hear of.
    fn import_content(&mut self, index: u16, data: &[u8]) -> KResult<usize> {
        if self.metadata_pending {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        let len = self.write_content(index, 0, data)?;
        if let Some((title_id, contexts)) = &self.tracked
            && let Some(context) = contexts.lock().content_mut(*title_id, index)
        {
            context.current_size += len as u64;
        }
        Ok(len)
    }
}
