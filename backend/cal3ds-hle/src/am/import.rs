// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-ipc`: AM services am:app, am:net, am:sys, am:u.
//!
//! Installation, of a CIA through one file or of a title piece by piece: ticket, metadata, contents, end, commit.

use super::titles::{ContentInfo, Contents, Wanted, reply_list};
use super::*;
use crate::am_install::{
    CiaFile, ContentFile, ImportContent, ImportState, ImportTitle, MetadataFile, TicketFile, cia_file, commit_ticket,
    content_file, metadata, metadata_file, ticket_file, trust,
};
use cal3ds_fs::archive::ArchiveFile;
use cal3ds_fs::title::{Ticket, TitleMetadata};
use cal3ds_fs::title_paths::ticket_path;
use cal3ds_kernel::errors::INVALID_HANDLE;
use std::any::Any;
use std::collections::BTreeSet;

/// What a clean-up takes away.
fn is_left_over(state: ImportState) -> bool {
    matches!(state, ImportState::Resumable | ImportState::WaitingForImport | ImportState::NeedsCleanup)
}
/// Returns the titles that were taken away.
fn clean_up(contexts: &mut ImportContexts) -> BTreeSet<u64> {
    contexts.contents.retain(|_, contents| {
        contents.retain(|content| !is_left_over(content.state));
        !contents.is_empty()
    });
    contexts.titles.extract_if(.., |_, title| is_left_over(title.state)).map(|(title_id, _)| title_id).collect()
}
fn new_content(tmd: &TitleMetadata, index: u16) -> ImportContent {
    let content = &tmd.contents[usize::from(index)];
    ImportContent {
        content_id: content.id,
        index,
        state: ImportState::WaitingForImport,
        size: content.size,
        current_size: 0,
    }
}

fn open_session(m: &mut Machine, r: &mut Request, file: Box<dyn ArchiveFile>) -> KResult {
    let session = m.with::<Fs, _>(|fs, m| fs.open_file_session(m, file)).ok_or(INVALID_HANDLE)??;
    r.reply(ResultCode::SUCCESS, 1, 2).copy_object(&session);
    Ok(())
}
/// Reads something from a file that this module has given to the guest.
fn with_file<T: ArchiveFile, R>(m: &mut Machine, session: Option<KRef>, read: impl FnOnce(&T) -> R) -> KResult<R> {
    // On the console an invalid handle hangs the system.
    let session = session.ok_or(INVALID_HANDLE)?;
    let file = m.with::<Fs, _>(|fs, m| fs.session_file(m, session.id())).ok_or(INVALID_HANDLE)??.file;
    let file: &dyn Any = &*file;
    let file = file.downcast_ref::<T>().ok_or_else(|| {
        log::error!(target: "Service.AM", "Failed to cast to file backend!");
        INVALID_HANDLE
    })?;
    Ok(read(file))
}

/// Which titles a program wants to hear of.
#[derive(Clone, Copy)]
struct Filter {
    installing: bool,
    finalizing: bool,
}
impl Filter {
    const ALL: Self = Self { installing: true, finalizing: true };
    fn of(bits: u8) -> Self {
        Self { installing: bits & 1 != 0, finalizing: bits & 2 != 0 }
    }
    fn takes(self, state: ImportState) -> bool {
        match state {
            ImportState::WaitingForImport | ImportState::Resumable => self.installing,
            ImportState::WaitingForCommit => self.finalizing,
            _ => false,
        }
    }
}

// A whole CIA.
impl Am {
    fn begin_cia(&mut self, m: &mut Machine, r: &mut Request, media: MediaType, authorized: bool) -> KResult {
        if self.cia_installing {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        let mut writer = self.new_writer(m, media, false);
        if authorized {
            writer.authorize_decryption();
        }
        open_session(m, r, cia_file(Arc::new(Mutex::new(writer))))?;
        self.cia_installing = true;
        Ok(())
    }
    pub(super) fn begin_import_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let media: u8 = r.args().raw()?;
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media}");
        if put_off(m, r) {
            return Ok(());
        }
        self.begin_cia(m, r, installable(medium(media.into()))?, false)
    }
    /// The console notes the title in `temp_i.db`. Here installed titles are found by their files, so nothing is lost.
    pub(super) fn begin_import_program_temporarily(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.AM", "(STUBBED)");
        if put_off(m, r) {
            return Ok(());
        }
        let authorized = may_decrypt(m, r);
        self.begin_cia(m, r, MediaType::Nand, authorized)
    }
    pub(super) fn cancel_import_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        if put_off(m, r) {
            return Ok(());
        }
        // Whatever the handle is, the installation is over.
        let _ = with_file(m, session, |file: &CiaFile| file.session().lock().cancel());
        self.cia_installing = false;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn end_import_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        if put_off(m, r) {
            return Ok(());
        }
        let _ = with_file(m, session, |file: &CiaFile| file.session().lock().close());
        self.scan_for_all_titles(m);
        self.cia_installing = false;
        r.reply_ok();
        Ok(())
    }
    /// There is no `title.db` or `ticket.db` that would have to be written, so nothing is left to commit.
    pub(super) fn end_import_program_without_commit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.end_import_program(m, r)
    }

    pub(super) fn commit_import_programs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.commit(m, r)
    }
    pub(super) fn commit_import_programs_and_update_firmware_auto(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
    ) -> KResult {
        self.commit(m, r)
    }
    pub(super) fn commit_import_titles(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.commit(m, r)
    }
    pub(super) fn commit_import_titles_and_update_firmware_auto(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
    ) -> KResult {
        self.commit(m, r)
    }
    fn commit(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, _count, cleanup) = (args.raw::<u8>()?, args.raw::<u32>()?, args.flag()?);
        let titles = args.mapped()?;
        log::warn!(target: "Service.AM", "(STUBBED) command={:#06x} cleanup={cleanup}", r.command_id());
        let media = medium(media.into()).ok_or(codes::INVALID_MEDIA_TYPE)?;
        let titles: Vec<u64> = read_list(&titles, titles.len() / 8)?;
        if put_off(m, r) {
            return Ok(());
        }
        let mut contexts = self.contexts.lock();
        let commit = |state: &mut ImportState| {
            if *state == ImportState::WaitingForCommit {
                *state = ImportState::NeedsCleanup;
            }
        };
        for title in &titles {
            contexts.contents.get_mut(title).into_iter().flatten().for_each(|content| commit(&mut content.state));
            contexts.titles.get_mut(title).into_iter().for_each(|title| commit(&mut title.state));
        }
        if cleanup {
            clean_up(&mut contexts);
        }
        drop(contexts);
        self.scan_titles(m, media);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_system_updater_mutex(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mutex = self.system_updater_mutex.as_ref().ok_or(ResultCode::UNKNOWN)?;
        r.reply(ResultCode::SUCCESS, 1, 2).copy_object(mutex);
        Ok(())
    }
}

// Piece by piece.
impl Am {
    pub(super) fn begin_import_ticket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if put_off(m, r) {
            return Ok(());
        }
        open_session(m, r, ticket_file(Arc::default()))
    }
    pub(super) fn end_import_ticket(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let session = r.args().object()?;
        if put_off(m, r) {
            return Ok(());
        }
        // A copy. The program can still write to the file, or close it, while the ticket is installed.
        let data = with_file(m, session, TicketFile::data)?;
        let check_signature = may_decrypt(m, r);
        let (dirs, lists) = (m.dirs.clone(), self.lists.clone());
        let work = move || {
            let (title_id, ticket_id) = commit_ticket(&dirs, &data, check_signature)?;
            lists.lock().tickets.insert((title_id, ticket_id));
            log::debug!(target: "Service.AM", "title_id={title_id:016X} ticket_id={ticket_id:016X}");
            Ok(())
        };
        self.run(m, r, work, |_, _, r, result: KResult| {
            result?;
            r.reply_ok();
            Ok(())
        })
    }

    pub(super) fn begin_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id, _database) = (args.raw::<u8>()?, args.raw::<u64>()?, args.raw::<u8>()?);
        log::debug!(target: "Service.AM", "title_id={title_id:016X} media_type={media}");
        let media = installable(medium(media.into()))?;
        if put_off(m, r) {
            return Ok(());
        }
        self.give_up_import();
        let mut writer = self.new_writer(m, media, true);
        writer.track(title_id, self.contexts.clone());
        let session = Arc::new(Mutex::new(writer));
        self.importing = Some(Importing { session: session.clone(), title_id, media });

        let ticket = self.usable_ticket(m, title_id, may_decrypt(m, r))?;
        let mut writer = session.lock();
        writer.set_ticket(&ticket)?;
        if may_decrypt(m, r) {
            writer.authorize_decryption();
        }
        r.reply_ok();
        Ok(())
    }
    /// The console checks the ticket again whenever it is used. A title can have several, for example one that came with
    /// a CIA before, so this looks for one that is valid.
    fn usable_ticket(&self, m: &Machine, title_id: u64, check_signature: bool) -> KResult<Ticket> {
        let mut result = Err(ResultCode::UNKNOWN);
        let tickets: Vec<_> = self.lists.lock().tickets_of(title_id).collect();
        for ticket_id in tickets {
            let Ok(ticket) = Ticket::load(&ticket_path(&m.dirs, title_id, ticket_id)) else { continue };
            if check_signature && let Err(code) = trust::verify_ticket(&m.dirs, &ticket) {
                log::warn!(target: "Service.AM", "Installed ticket {ticket_id:016X} of {title_id:016X} does not verify");
                result = Err(code);
                continue;
            }
            return Ok(ticket);
        }
        result
    }
    fn set_title_state(&self, title_id: u64, state: ImportState) {
        if let Some(title) = self.contexts.lock().titles.get_mut(&title_id) {
            title.state = state;
        }
    }
    pub(super) fn stop_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if put_off(m, r) {
            return Ok(());
        }
        log::warn!(target: "Service.AM", "(STUBBED)");
        self.set_title_state(self.importing()?.title_id, ImportState::Resumable);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn resume_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u8>()?, args.raw::<u64>()?);
        log::warn!(target: "Service.AM", "(STUBBED) title_id={title_id:016X}");
        if put_off(m, r) {
            return Ok(());
        }
        let importing = self.importing()?;
        if importing.title_id != title_id || Some(importing.media) != medium(media.into()) {
            return Err(ResultCode::UNKNOWN);
        }
        let mut contexts = self.contexts.lock();
        let title = contexts.titles.get_mut(&title_id).filter(|title| title.state == ImportState::Resumable);
        title.ok_or(ResultCode::UNKNOWN)?.state = ImportState::WaitingForImport;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn cancel_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if put_off(m, r) {
            return Ok(());
        }
        self.set_title_state(self.importing()?.title_id, ImportState::Deleting);
        self.give_up_import();
        r.reply_ok();
        Ok(())
    }
    pub(super) fn end_import_title(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if put_off(m, r) {
            return Ok(());
        }
        let importing = self.importing.take().ok_or(ResultCode::UNKNOWN)?;
        self.set_title_state(importing.title_id, ImportState::WaitingForCommit);
        let mut writer = importing.session.lock();
        writer.set_done();
        writer.close();
        r.reply_ok();
        Ok(())
    }

    pub(super) fn begin_import_tmd(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if put_off(m, r) {
            return Ok(());
        }
        let session = self.importing()?.session.clone();
        open_session(m, r, metadata_file(session))
    }
    pub(super) fn end_import_tmd(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (_create_context, file) = (args.flag()?, args.object()?);
        if put_off(m, r) {
            return Ok(());
        }
        let Importing { session, .. } = self.importing.clone().ok_or(codes::INVALID_IMPORT_STATE)?;
        let (owner, data) = with_file(m, file, |file: &MetadataFile| (file.session().clone(), file.data()))?;
        let mut writer = session.lock();
        if !Arc::ptr_eq(&owner, &session) || writer.metadata_pending {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        // This writes files, so a worker does it. The import itself changes on this thread, when that is done. Until then
        // whatever needs the metadata is refused.
        writer.metadata_pending = true;
        let target = writer.target();
        drop(writer);
        self.run(
            m,
            r,
            move || target.prepare_metadata(&data),
            move |am, _, r, prepared| {
                let mut writer = session.lock();
                writer.metadata_pending = false;
                // It may have been cancelled or replaced in the meantime.
                if !am.importing.as_ref().is_some_and(|importing| importing.is(&session)) {
                    return Err(codes::INVALID_IMPORT_STATE);
                }
                writer.apply_metadata(prepared?)?;
                writer.metadata_provided = true;
                let tmd = writer.metadata().ok_or(ResultCode::UNKNOWN)?;
                let needed = (0..tmd.contents.len()).filter(|index| !tmd.contents[*index].is_optional());
                let needed: Vec<_> = needed.map(|index| new_content(tmd, index as u16)).collect();
                let title = ImportTitle {
                    title_id: tmd.title_id,
                    version: tmd.title_version,
                    state: ImportState::WaitingForImport,
                    kind: 0,
                    size: needed.iter().fold(0, |size: u64, content| size.wrapping_add(content.size)),
                };
                let mut contexts = am.contexts.lock();
                contexts.titles.insert(tmd.title_id, title);
                if !needed.is_empty() {
                    contexts.contents.entry(tmd.title_id).or_default().extend(needed);
                }
                r.reply_ok();
                Ok(())
            },
        )
    }

    /// For optional contents.
    pub(super) fn create_import_content_contexts(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let count: u32 = args.raw()?;
        let indices = args.mapped()?;
        if put_off(m, r) {
            return Ok(());
        }
        let Importing { session, title_id, media } = self.importing.clone().ok_or(codes::INVALID_IMPORT_STATE)?;
        if count > indices.len() / 2 {
            return Err(INVALID_SIZE);
        }
        let indices: Vec<u16> = read_list(&indices, count)?;
        let mut writer = session.lock();
        if writer.metadata_pending {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        // Without new metadata they are for the title as it is installed.
        let target = (!writer.metadata_provided).then(|| writer.target());
        let is_loading = target.is_some();
        writer.metadata_pending = is_loading;
        drop(writer);
        let dirs = m.dirs.clone();
        let work = move || {
            let target = target?;
            // TODO of the C++: find the right error code.
            let tmd = metadata(&dirs, media, title_id, false).ok_or_else(|| {
                log::error!(target: "Service.AM", "Couldn't load TMD for title_id={title_id:016X}, mediatype={media:?}");
                ResultCode::UNKNOWN
            });
            Some(tmd.and_then(|tmd| target.prepare_additional_content(tmd)))
        };
        self.run(m, r, work, move |am, _, r, prepared| {
            let mut writer = session.lock();
            if is_loading {
                writer.metadata_pending = false;
            }
            if !am.importing.as_ref().is_some_and(|importing| importing.is(&session)) {
                return Err(codes::INVALID_IMPORT_STATE);
            }
            if let Some(prepared) = prepared {
                writer.apply_additional_content(prepared?)?;
                writer.metadata_provided = true;
            }
            let mut contexts = am.contexts.lock();
            for index in indices {
                let tmd = writer.metadata().filter(|tmd| usize::from(index) < tmd.contents.len());
                let tmd = tmd.ok_or_else(|| {
                    log::error!(
                        target: "Service.AM",
                        "Tried to create context for invalid index title_id={title_id:016x} index={index}"
                    );
                    ResultCode::UNKNOWN
                })?;
                contexts.contents.entry(title_id).or_default().push(new_content(tmd, index));
            }
            r.reply_ok();
            Ok(())
        })
    }
    pub(super) fn update_import_content_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.AM", "(STUBBED)");
        r.reply_ok();
        Ok(())
    }

    pub(super) fn begin_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let index: u16 = r.args().raw()?;
        log::debug!(target: "Service.AM", "content_index={index}");
        if put_off(m, r) {
            return Ok(());
        }
        let Importing { session, title_id, .. } = self.importing()?.clone();
        self.contexts.lock().content_mut(title_id, index).ok_or(ResultCode::UNKNOWN)?;
        open_session(m, r, content_file(session, index))
    }
    pub(super) fn resume_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let index: u16 = r.args().raw()?;
        log::debug!(target: "Service.AM", "content_index={index}");
        if put_off(m, r) {
            return Ok(());
        }
        let Importing { session, title_id, .. } = self.importing()?.clone();
        let written = {
            let mut contexts = self.contexts.lock();
            let content = contexts.content_mut(title_id, index);
            let content = content.filter(|content| content.state == ImportState::Resumable);
            let content = content.ok_or(ResultCode::UNKNOWN)?;
            content.state = ImportState::WaitingForImport;
            content.current_size
        };
        let file = Box::new(ContentFile::resumed(session, index, written));
        let session = m.with::<Fs, _>(|fs, m| fs.open_file_session(m, file)).ok_or(INVALID_HANDLE)??;
        r.reply(ResultCode::SUCCESS, 3, 2).raw(written).copy_object(&session);
        Ok(())
    }
    /// The content that a file of the guest is for.
    fn imported_content(&self, m: &mut Machine, file: Option<KRef>) -> KResult<(Importing, u16)> {
        let importing = self.importing()?.clone();
        let (session, index) = with_file(m, file, |file: &ContentFile| (file.session().clone(), file.index()))?;
        if !importing.is(&session) {
            return Err(codes::INVALID_IMPORT_STATE);
        }
        Ok((importing, index))
    }
    fn set_content_state(&self, title_id: u64, index: u16, state: ImportState) {
        if let Some(content) = self.contexts.lock().content_mut(title_id, index) {
            content.state = state;
        }
    }
    fn discard(&self, importing: &Importing, index: u16) {
        importing.session.lock().discard_content(index);
        if let Some(content) = self.contexts.lock().content_mut(importing.title_id, index) {
            content.state = ImportState::Deleting;
            content.current_size = 0;
        }
    }
    pub(super) fn stop_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let file = r.args().object()?;
        if put_off(m, r) {
            return Ok(());
        }
        let (importing, index) = self.imported_content(m, file)?;
        self.set_content_state(importing.title_id, index, ImportState::Resumable);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn cancel_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let file = r.args().object()?;
        if put_off(m, r) {
            return Ok(());
        }
        let (importing, index) = self.imported_content(m, file)?;
        self.discard(&importing, index);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn end_import_content(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let file = r.args().object()?;
        if put_off(m, r) {
            return Ok(());
        }
        let (importing, index) = self.imported_content(m, file)?;
        let verified = {
            let mut writer = importing.session.lock();
            if writer.is_authorized() { writer.verify_content(index) } else { Ok(()) }
        };
        if verified.is_err() {
            self.discard(&importing, index);
            return verified;
        }
        self.set_content_state(importing.title_id, index, ImportState::WaitingForCommit);
        r.reply_ok();
        Ok(())
    }
}

// How far imports are. The medium does not matter to any of these, as in the C++.
impl Am {
    fn reply_num_titles(&self, r: &mut Request, filter: Filter) {
        let contexts = self.contexts.lock();
        let count = contexts.titles.values().filter(|title| filter.takes(title.state)).count();
        r.reply(ResultCode::SUCCESS, 2, 0).raw(count as u32);
    }
    pub(super) fn get_num_import_title_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let media: u8 = r.args().raw()?;
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media}");
        self.reply_num_titles(r, Filter::ALL);
        Ok(())
    }
    pub(super) fn get_num_import_title_contexts_filtered(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, filter) = (args.raw::<u8>()?, args.raw::<u8>()?);
        log::warn!(target: "Service.AM", "(STUBBED) called, media_type={media}, filter={filter}");
        self.reply_num_titles(r, Filter::of(filter));
        Ok(())
    }
    /// The C++ goes through the contents here, so a title is there once for each of its contents.
    fn reply_titles(&self, r: &mut Request, out: &MappedBuffer, count: u32, filter: Filter) {
        let contexts = self.contexts.lock();
        let contents = contexts.contents.iter().flat_map(|(title, contents)| contents.iter().map(move |c| (*title, c)));
        let titles = contents.filter(|(_, content)| filter.takes(content.state)).map(|(title, _)| title);
        let titles: Vec<u64> = titles.take(count as usize).collect();
        reply_list(r, out, Ok(titles));
    }
    pub(super) fn get_import_title_context_list(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media) = (args.raw::<u32>()?, args.raw::<u8>()?);
        let out = args.mapped()?;
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media}");
        self.reply_titles(r, &out, count, Filter::ALL);
        Ok(())
    }
    pub(super) fn get_import_title_context_list_filtered(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media, filter) = (args.raw::<u32>()?, args.raw::<u8>()?, args.raw::<u8>()?);
        let out = args.mapped()?;
        log::warn!(target: "Service.AM", "(STUBBED) called, media_type={media}, filter={filter}");
        self.reply_titles(r, &out, count, Filter::of(filter));
        Ok(())
    }
    pub(super) fn get_import_title_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media) = (args.raw::<u32>()?, args.raw::<u8>()?);
        let (titles, out) = (args.mapped()?, args.mapped()?);
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media} list_count={count}");
        let titles: Vec<u64> = read_list(&titles, count)?;
        let contexts = self.contexts.lock();
        let found = titles.iter().map(|title| contexts.titles.get(title).map(ImportTitle::to_bytes));
        let found: Vec<_> = found.collect::<Option<_>>().ok_or(codes::NOT_FOUND)?;
        write_list(&out, &found)?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn delete_import_title_context(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u8>()?, args.raw::<u64>()?);
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media} title_id={title_id:016X}");
        if put_off(m, r) {
            return Ok(());
        }
        self.contexts.lock().titles.remove(&title_id).ok_or(codes::NOT_FOUND)?;
        r.reply_ok();
        Ok(())
    }

    fn reply_num_contents(&self, r: &mut Request, title_id: u64) {
        let count = self.contexts.lock().contents.get(&title_id).map_or(0, Vec::len);
        r.reply(ResultCode::SUCCESS, 2, 0).raw(count as u32);
    }
    fn reply_content_indices(&self, r: &mut Request, out: &MappedBuffer, title_id: u64, count: u32) {
        let contexts = self.contexts.lock();
        let contents = contexts.contents.get(&title_id).into_iter().flatten().take(count as usize);
        reply_list(r, out, Ok(contents.map(|content| content.index).collect::<Vec<_>>()));
    }
    /// The arguments are those behind the title.
    fn reply_contents(&self, r: &mut Request, title_id: u64, count: u32, buffers: [MappedBuffer; 2]) -> KResult {
        let [indices, out] = buffers;
        let indices: Vec<u16> = read_list(&indices, count)?;
        let mut contexts = self.contexts.lock();
        let found = indices.into_iter().map(|index| contexts.content_mut(title_id, index).map(|c| c.to_bytes()));
        let found: Vec<_> = found.collect::<Option<_>>().ok_or(codes::NOT_FOUND)?;
        write_list(&out, &found)?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_num_import_content_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u8>()?, args.raw::<u64>()?);
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media} title_id={title_id:016X}");
        self.reply_num_contents(r, title_id);
        Ok(())
    }
    pub(super) fn get_import_content_context_list(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media, title_id) = (args.raw::<u32>()?, args.raw::<u8>()?, args.raw::<u64>()?);
        let out = args.mapped()?;
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media} title_id={title_id:016X}");
        self.reply_content_indices(r, &out, title_id, count);
        Ok(())
    }
    pub(super) fn get_import_content_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media, title_id) = (args.raw::<u32>()?, args.raw::<u8>()?, args.raw::<u64>()?);
        let buffers = [args.mapped()?, args.mapped()?];
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media} title_id={title_id:016X}");
        self.reply_contents(r, title_id, count, buffers)
    }
    fn current_title(&self) -> KResult<u64> {
        let importing = self.importing.as_ref().ok_or(codes::INVALID_IMPORT_STATE)?;
        log::warn!(target: "Service.AM", "(STUBBED) title_id={:016X}", importing.title_id);
        Ok(importing.title_id)
    }
    pub(super) fn get_num_current_import_content_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.reply_num_contents(r, self.current_title()?);
        Ok(())
    }
    pub(super) fn get_current_import_content_context_list(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let title_id = self.current_title()?;
        let mut args = r.args();
        let count: u32 = args.raw()?;
        let out = args.mapped()?;
        self.reply_content_indices(r, &out, title_id, count);
        Ok(())
    }
    pub(super) fn get_current_import_content_contexts(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let title_id = self.current_title()?;
        let mut args = r.args();
        let count: u32 = args.raw()?;
        let buffers = [args.mapped()?, args.mapped()?];
        self.reply_contents(r, title_id, count, buffers)
    }

    pub(super) fn needs_cleanup(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let media: u8 = r.args().raw()?;
        log::debug!(target: "Service.AM", "(STUBBED) media_type={media:#04x}");
        let contexts = self.contexts.lock();
        let titles = contexts.titles.values().map(|title| title.state);
        let mut states = titles.chain(contexts.contents.values().flatten().map(|content| content.state));
        let needed = states.any(|state| matches!(state, ImportState::Resumable | ImportState::WaitingForImport));
        r.reply(ResultCode::SUCCESS, 2, 0).flag(needed);
        Ok(())
    }
    pub(super) fn do_cleanup(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let media: u8 = r.args().raw()?;
        log::debug!(target: "Service.AM", "(STUBBED) called, media_type={media:#04x}");
        if put_off(m, r) {
            return Ok(());
        }
        let removed = clean_up(&mut self.contexts.lock());
        let is_removed = |i: &Importing| removed.contains(&i.title_id) && Some(i.media) == medium(media.into());
        if self.importing.as_ref().is_some_and(is_removed) {
            self.give_up_import();
        }
        r.reply_ok();
        Ok(())
    }
}

// Contents of the title that is being imported.
impl Am {
    pub(super) fn get_num_current_content_infos(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let count = self.importing()?.session.lock().metadata().map_or(0, |tmd| tmd.contents.len());
        r.reply(ResultCode::SUCCESS, 2, 0).raw(count as u32);
        Ok(())
    }
    fn current_content_infos(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        wanted: Wanted,
        done: impl FnOnce(&mut Request, KResult<Vec<ContentInfo>>) -> KResult + Send + 'static,
    ) -> KResult {
        let Importing { session, title_id, media } = self.importing()?.clone();
        let infos = {
            let writer = session.lock();
            let has_rights = |i: usize| writer.ticket().is_some_and(|ticket| ticket.has_rights(i as u16));
            wanted.of(writer.metadata().map_or(0, |tmd| tmd.contents.len())).map(|wanted| {
                let new = |i| writer.metadata().map(|tmd| ContentInfo::new(tmd, i, has_rights(i)));
                wanted.into_iter().filter_map(new).collect::<Vec<_>>()
            })
        };
        let contents = Contents {
            dirs: m.dirs.clone(),
            bundle: BundledCias::default(),
            media,
            title_id,
            pending: self.contexts.lock().pending_contents(title_id),
        };
        let work = move || {
            let mut infos = infos?;
            contents.mark_downloaded(metadata(&contents.dirs, media, title_id, false).as_ref(), &mut infos);
            Ok(infos)
        };
        self.run(m, r, work, |_, _, r, infos| done(r, infos))
    }
    pub(super) fn find_current_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.importing()?;
        let mut args = r.args();
        let count: u32 = args.raw()?;
        let (indices, out) = (args.mapped()?, args.mapped()?);
        let wanted = Wanted::These(read_list(&indices, count)?);
        self.current_content_infos(m, r, wanted, move |r, infos| {
            write_list(&out, &infos?)?;
            r.reply_ok();
            Ok(())
        })
    }
    pub(super) fn list_current_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.importing()?;
        let mut args = r.args();
        let (count, start) = (args.raw::<u32>()?, args.raw::<u32>()?);
        let out = args.mapped()?;
        self.current_content_infos(m, r, Wanted::Range { start, count }, move |r, infos| {
            reply_list(r, &out, infos);
            Ok(())
        })
    }
    /// How much room optional contents of an installed title need.
    pub(super) fn calculate_context_required_size(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id, count) = (args.raw::<u8>()?, args.raw::<u64>()?, args.raw::<u32>()?);
        let indices = args.mapped()?;
        let indices: Vec<u16> = read_list(&indices, count)?;
        // TODO of the C++: find the right error codes.
        let tmd =
            medium(media.into()).and_then(|media| metadata(&m.dirs, media, title_id, false)).ok_or_else(|| {
                log::error!(target: "Service.AM", "Couldn't load TMD for title_id={title_id:016X}, mediatype={media}");
                ResultCode::UNKNOWN
            })?;
        let mut size = 0u64;
        for index in indices {
            let content = tmd.contents.get(usize::from(index)).filter(|content| content.is_optional());
            let content = content.ok_or_else(|| {
                log::error!(target: "Service.AM", "Content index {index:04x} does not exist or is not optional");
                ResultCode::UNKNOWN
            })?;
            size = size.wrapping_add(content.size);
        }
        r.reply(ResultCode::SUCCESS, 3, 0).raw(size);
        Ok(())
    }
}
