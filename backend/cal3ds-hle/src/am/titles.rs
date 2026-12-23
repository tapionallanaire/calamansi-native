// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/am/am.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-am-ipc`: AM services am:app, am:net, am:sys, am:u.
//!
//! Titles that are installed, and the contents of DLC.

use super::*;
use crate::am_install::{TitleInfo, game_card_info, metadata, open_content, ticket_or_bundled, title_infos, uninstall};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_fs::ncch::Partition;
use cal3ds_fs::title::TitleMetadata;
use cal3ds_fs::title_paths::{content_folder, content_path_in, title_path};
use std::collections::BTreeSet;

/// A content as `am` describes it to the guest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct ContentInfo {
    pub index: u16,
    pub kind: u16,
    pub content_id: u32,
    pub size: u64,
    pub ownership: u8,
    pub unused: [u8; 7],
}
impl ContentInfo {
    pub const DOWNLOADED: u8 = 1;
    pub const OWNED: u8 = 2;

    /// `index` is less than the title has.
    pub fn new(tmd: &TitleMetadata, index: usize, is_owned: bool) -> Self {
        let content = &tmd.contents[index];
        Self {
            index: index as u16,
            kind: content.kind,
            content_id: content.id,
            size: content.size,
            ownership: if is_owned { Self::OWNED } else { 0 },
            unused: [0; 7],
        }
    }
}

/// Which contents the guest asks for.
pub(super) enum Wanted {
    These(Vec<u16>),
    Range { start: u32, count: u32 },
}
impl Wanted {
    /// Of a title with so many. Fails at an index that it does not have.
    pub fn of(self, contents: usize) -> KResult<Vec<usize>> {
        match self {
            Self::These(indices) => {
                if let Some(index) = indices.iter().find(|index| usize::from(**index) >= contents) {
                    log::error!(target: "Service.AM", "Attempted to get info for non-existent content index {index:04x}.");
                    return Err(ResultCode::UNKNOWN);
                }
                Ok(indices.into_iter().map(usize::from).collect())
            }
            // The end wraps around, as in the C++.
            Self::Range { start, count } => {
                Ok((start as usize..contents.min(start.wrapping_add(count) as usize)).collect())
            }
        }
    }
}

/// To say which contents of a title are there. Those that are being imported are not yet.
pub(super) struct Contents {
    pub dirs: UserDirs,
    /// Empty where bundled titles do not count.
    pub bundle: BundledCias,
    pub media: MediaType,
    pub title_id: u64,
    pub pending: BTreeSet<u16>,
}
impl Contents {
    /// `installed` is the metadata that is on the disk: it says what the files are called.
    pub fn mark_downloaded(&self, installed: Option<&TitleMetadata>, infos: &mut [ContentInfo]) {
        let folder = content_folder(&self.dirs, self.media, self.title_id);
        for info in infos {
            let path = match installed {
                Some(tmd) => content_path_in(&folder, tmd, info.index.into()),
                None => Some(folder.join("00000000.app")),
            };
            let is_there = path.is_some_and(|path| files::exists(&path))
                || self.bundle.has_content(self.title_id, self.media, info.index.into());
            if is_there && !self.pending.contains(&info.index) {
                info.ownership |= ContentInfo::DOWNLOADED;
            }
        }
    }
}

/// `FindDLCContentInfos` and `ListDLCContentInfos`. Nothing if the title is not there.
fn dlc_content_infos(contents: &Contents, lists: &TitleLists, wanted: Wanted) -> KResult<Vec<ContentInfo>> {
    let Contents { dirs, bundle, media, title_id, .. } = contents;
    if title_high(*title_id) != TITLE_HIGH_DLC {
        return Err(INVALID_TITLE_IN_LIST);
    }
    let installed = metadata(dirs, *media, *title_id, false);
    let Some(tmd) = installed.as_ref().or_else(|| bundle.metadata(*title_id, *media)) else { return Ok(Vec::new()) };
    // Without a ticket there should be no contents either. Older builds of the emulator installed none, and what they
    // installed is to go on working.
    let ticket_id = lists.lock().tickets_of(*title_id).next();
    let ticket = ticket_id.and_then(|ticket_id| ticket_or_bundled(dirs, bundle, *title_id, ticket_id));
    let is_owned = |index: usize| ticket.as_ref().is_none_or(|ticket| ticket.has_rights(index as u16));

    let wanted = wanted.of(tmd.contents.len())?;
    let mut infos: Vec<_> = wanted.into_iter().map(|i| ContentInfo::new(tmd, i, is_owned(i))).collect();
    contents.mark_downloaded(installed.as_ref(), &mut infos);
    Ok(infos)
}

/// Replies of the commands with a list of titles and one of what is known of them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Titles {
    Programs { ignore_platform: bool },
    Dlc,
    Update,
}

impl Am {
    pub(super) fn get_num_programs(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let media: u8 = r.args().raw()?;
        log::debug!(target: "Service.AM", "media_type={media}");
        if let Some(client) = self.artic(r) {
            return ask_count(m, r, client, artic::Request::new("AM_GetTitleCount").i8(media as i8));
        }
        let (code, count) = match medium(media.into()) {
            Some(media) => (ResultCode::SUCCESS, self.lists.lock().titles[media as usize].len() as u32),
            None => (codes::INVALID_MEDIA_TYPE, 0),
        };
        r.reply(code, 2, 0).raw(count);
        Ok(())
    }
    pub(super) fn get_program_list(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media) = (args.raw::<u32>()?, args.raw::<u8>()?);
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "media_type={media}");
        if let Some(client) = self.artic(r) {
            let question = artic::Request::new("AM_GetTitleList").i32(count as i32).i8(media as i8);
            return ask(m, r, client, question, move |r, answer| {
                let written = answer.and_then(|answer| {
                    let titles = first_buffer(&answer)?;
                    write_list(&out, titles)?;
                    Ok((answer.0, titles.len() / 8))
                });
                let (code, written) = written.unwrap_or_else(|code| (code, 0));
                r.reply(code, 2, 0).raw(written as u32);
                Ok(())
            });
        }
        let Some(media) = medium(media.into()) else {
            r.reply(codes::INVALID_MEDIA_TYPE, 2, 0).raw(0u32);
            return Ok(());
        };
        let written = {
            let lists = self.lists.lock();
            let titles = &lists.titles[media as usize];
            let titles = &titles[..titles.len().min(count as usize)];
            write_list(&out, titles)?;
            titles.len() as u32
        };
        r.reply(ResultCode::SUCCESS, 2, 0).raw(written);
        Ok(())
    }

    pub(super) fn get_program_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.title_infos(m, r, Titles::Programs { ignore_platform: false })
    }
    pub(super) fn get_program_infos_ignore_platform(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.title_infos(m, r, Titles::Programs { ignore_platform: true })
    }
    pub(super) fn get_dlc_title_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.title_infos(m, r, Titles::Dlc)
    }
    pub(super) fn get_patch_title_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.title_infos(m, r, Titles::Update)
    }
    fn title_infos(&mut self, m: &mut Machine, r: &mut Request, which: Titles) -> KResult {
        let mut args = r.args();
        let (media, count) = (args.raw::<u8>()?, args.raw::<u32>()?);
        let (ids, out) = (args.mapped()?, args.mapped()?);
        let titles: Vec<u64> = read_list(&ids, count)?;
        log::debug!(target: "Service.AM", "media_type={media}, {count} titles");

        if let Some(client) = self.artic(r) {
            let method = match which {
                Titles::Programs { .. } => "AM_GetTitleInfo",
                Titles::Dlc => "AMAPP_GetDLCTitleInfos",
                Titles::Update => "AMAPP_GetPatchTitleInfos",
            };
            let titles: &[u8] = bytemuck::cast_slice(&titles);
            let mut question = artic::Request::new(method).i8(media as i8).buffer(titles);
            if let Titles::Programs { ignore_platform } = which {
                question = question.i8(ignore_platform.into());
            }
            return ask(m, r, client, question, move |r, answer| {
                let written = answer.and_then(|answer| {
                    write_list(&out, first_buffer(&answer)?)?;
                    Ok(answer.0)
                });
                let code = written.unwrap_or_else(|code| code);
                // Only here, the reply of this command is a short one.
                if which == (Titles::Programs { ignore_platform: true }) {
                    r.reply(code, 1, 0);
                } else {
                    r.reply(code, 1, 4).mapped(&ids).mapped(&out);
                }
                Ok(())
            });
        }

        let expected = match which {
            Titles::Programs { .. } => None,
            Titles::Dlc => Some(TITLE_HIGH_DLC),
            Titles::Update => Some(TITLE_HIGH_UPDATE),
        };
        let mut check = Ok(());
        if titles.iter().any(|title| expected.is_some_and(|expected| title_high(*title) != expected)) {
            check = Err(INVALID_TITLE_IN_LIST);
        }
        // nim looks during an installation whether the title is there already. The metadata is, but on the console a title
        // is not found before it was committed.
        let contexts = self.contexts.lock();
        if let Some(title) = titles.iter().find(|title| contexts.is_title_pending(**title)) {
            log::debug!(target: "Service.AM", "title pending commit title_id={title:016X}");
            check = Err(codes::NOT_FOUND);
        }
        drop(contexts);

        let media = medium(media.into());
        let card = if media == Some(MediaType::GameCard) { game_card(m) } else { None };
        let (dirs, bundle) = (m.dirs.clone(), self.bundle.clone());
        let work = move || -> KResult<Vec<TitleInfo>> {
            check?;
            match media {
                Some(MediaType::GameCard) => {
                    titles.iter().map(|title| game_card_info(card.as_deref(), *title)).collect()
                }
                Some(media) => title_infos(&dirs, &bundle, media, &titles),
                None if titles.is_empty() => Ok(Vec::new()),
                None => Err(codes::NOT_FOUND),
            }
        };
        self.run(m, r, work, move |_, _, r, infos| {
            let code = infos.and_then(|infos| write_list(&out, &infos)).err().unwrap_or(ResultCode::SUCCESS);
            r.reply(code, 1, 4).mapped(&ids).mapped(&out);
            Ok(())
        })
    }

    /// On a console with its save data too. That is not in the folder of the title here, and stays.
    pub(super) fn delete_user_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const CATEGORY_SYSTEM: u32 = 0x10;
        const CATEGORY_DLP: u32 = 0x01;
        const VARIATION_SYSTEM: u64 = 0x02;
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u32>()?, args.raw::<u64>()?);
        let media = installable(medium(media))?;
        if title_high(title_id) & (CATEGORY_SYSTEM | CATEGORY_DLP) != 0 || title_id & VARIATION_SYSTEM != 0 {
            log::error!(target: "Service.AM", "Trying to uninstall system app");
            return Err(SYSTEM_TITLE);
        }
        if put_off(m, r) {
            return Ok(());
        }
        log::info!(target: "Service.AM", "Deleting title 0x{title_id:016x}");
        let path = title_path(&m.dirs, media, title_id);
        if !files::exists(&path) {
            log::error!(target: "Service.AM", "Title not found");
            return Err(codes::NOT_FOUND);
        }
        if let Err(error) = files::delete_dir_all(&path) {
            log::error!(target: "Service.AM", "Could not delete {}: {error}", path.display());
        }
        self.scan_for_all_titles(m);
        r.reply_ok();
        Ok(())
    }
    /// Without its save data.
    pub(super) fn delete_program(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u32>()?, args.raw::<u64>()?);
        log::info!(target: "Service.AM", "called, title={title_id:016x}");
        if put_off(m, r) {
            return Ok(());
        }
        let result = installable(medium(media)).and_then(|media| uninstall(&m.dirs, media, title_id));
        self.scan_for_all_titles(m);
        result?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_product_code(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u32>()?, args.raw::<u64>()?);
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        let content = match medium(media).ok_or(codes::NOT_FOUND)? {
            // Whatever title was asked for.
            MediaType::GameCard => m
                .with::<Fs, _>(|fs, _| fs.registered_gamecard().map(Path::to_path_buf))
                .flatten()
                .and_then(|path| files::open_random(&path).ok()),
            media => open_content(&m.dirs, &self.bundle, media, title_id, 0),
        };
        let content = content.ok_or(codes::NOT_FOUND)?;
        // Zeros if it is damaged.
        let code: [u8; 0x10] = Partition::open(content, 0).map_or([0; 0x10], |ncch| ncch.header.product_code);
        r.reply(ResultCode::SUCCESS, 5, 0).raw(code);
        Ok(())
    }

    pub(super) fn get_dlc_content_info_count(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u8>()?, args.raw::<u64>()?);
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        if let Some(client) = self.artic(r) {
            let question = artic::Request::new("AMAPP_GetDLCContentInfoCount").i8(media as i8).i64(title_id as i64);
            return ask_count(m, r, client, question);
        }
        if title_high(title_id) != TITLE_HIGH_DLC {
            r.reply(INVALID_TITLE, 2, 0).raw(0u32);
            return Ok(());
        }
        let tmd = medium(media.into())
            .and_then(|media| am_install::metadata_or_bundled(&m.dirs, &self.bundle, media, title_id, false));
        let count = tmd.map_or_else(
            || {
                log::warn!(target: "Service.AM", "missing TMD media_type={media}, title_id=0x{title_id:016x}");
                // Number of content infos plus one.
                1
            },
            |tmd| tmd.contents.len() as u32,
        );
        r.reply(ResultCode::SUCCESS, 2, 0).raw(count);
        Ok(())
    }
    pub(super) fn find_dlc_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id, count) = (args.raw::<u8>()?, args.raw::<u64>()?, args.raw::<u32>()?);
        let (indices, out) = (args.mapped()?, args.mapped()?);
        let indices: Vec<u16> = read_list(&indices, count)?;
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        if let Some(client) = self.artic(r) {
            let indices: &[u8] = bytemuck::cast_slice(&indices);
            let question =
                artic::Request::new("AMAPP_FindDLCContentInfos").i8(media as i8).i64(title_id as i64).buffer(indices);
            return ask(m, r, client, question, move |r, answer| {
                write_list(&out, first_buffer(&answer?)?)?;
                r.reply_ok();
                Ok(())
            });
        }
        self.dlc_content_infos(m, r, media, title_id, Wanted::These(indices), move |r, infos| {
            let code = infos.and_then(|infos| write_list(&out, &infos)).err().unwrap_or(ResultCode::SUCCESS);
            // The header of the C++ has one word more than it writes.
            r.reply(code, 2, 0).skip(1);
            Ok(())
        })
    }
    pub(super) fn list_dlc_content_infos(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (count, media) = (args.raw::<u32>()?, args.raw::<u8>()?);
        let (title_id, start) = (args.raw::<u64>()?, args.raw::<u32>()?);
        let out = args.mapped()?;
        log::debug!(target: "Service.AM", "title_id={title_id:016X}");
        if let Some(client) = self.artic(r) {
            let question = artic::Request::new("AMAPP_ListDLCContentInfos")
                .i32(count as i32)
                .i8(media as i8)
                .i64(title_id as i64)
                .i32(start as i32);
            return ask_list(m, r, client, question, out, size_of::<ContentInfo>());
        }
        self.dlc_content_infos(m, r, media, title_id, Wanted::Range { start, count }, move |r, infos| {
            reply_list(r, &out, infos);
            Ok(())
        })
    }
    fn dlc_content_infos(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        media: u8,
        title_id: u64,
        wanted: Wanted,
        done: impl FnOnce(&mut Request, KResult<Vec<ContentInfo>>) -> KResult + Send + 'static,
    ) -> KResult {
        let contents = Contents {
            dirs: m.dirs.clone(),
            bundle: self.bundle.clone(),
            // Another medium has no metadata either.
            media: medium(media.into()).unwrap_or(MediaType::GameCard),
            title_id,
            pending: self.contexts.lock().pending_contents(title_id),
        };
        let lists = self.lists.clone();
        self.run(m, r, move || dlc_content_infos(&contents, &lists, wanted), |_, _, r, infos| done(r, infos))
    }

    pub(super) fn delete_contents(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id, count) = (args.raw::<u8>()?, args.raw::<u64>()?, args.raw::<u32>()?);
        let indices = args.mapped()?;
        log::info!(target: "Service.AM", "called, media_type={media}, title_id=0x{title_id:016x}, content_count={count}");
        if put_off(m, r) {
            return Ok(());
        }
        let result = self.delete_contents_of(m, medium(media.into()), title_id, count, &indices);
        r.reply(cal3ds_api::code_of(&result), 1, 2).mapped(&indices);
        Ok(())
    }
    fn delete_contents_of(
        &mut self,
        m: &Machine,
        media: Option<MediaType>,
        title_id: u64,
        count: u32,
        indices: &MappedBuffer,
    ) -> KResult {
        let media = installable(media)?;
        if title_high(title_id) != TITLE_HIGH_DLC {
            return Err(INVALID_TITLE);
        }
        if count > indices.len() / 2 {
            log::error!(target: "Service.AM", "content_count={count} exceeds the buffer of {:#x} bytes", indices.len());
            return Err(INVALID_SIZE);
        }
        let indices: Vec<u16> = read_list(indices, count)?;
        let tmd = am_install::metadata_or_bundled(&m.dirs, &self.bundle, media, title_id, false).ok_or_else(|| {
            log::warn!(target: "Service.AM", "Title metadata not found for title_id=0x{title_id:016x}");
            codes::NOT_FOUND
        })?;
        let folder = content_folder(&m.dirs, media, title_id);
        let mut result = Ok(());
        for index in indices {
            let Some(path) = content_path_in(&folder, &tmd, index.into()) else {
                log::warn!(target: "Service.AM", "Requested deletion of content {index:04x} of 0x{title_id:016x}, which it does not have");
                continue;
            };
            if files::exists(&path) {
                match files::delete(&path) {
                    Ok(()) => log::info!(target: "Service.AM", "Deleted DLC content index {index:04x}"),
                    Err(error) => {
                        log::error!(target: "Service.AM", "Failed to delete {}: {error}", path.display());
                        result = Err(codes::NOT_FOUND);
                    }
                }
            }
            self.bundle.delete_content(title_id, media, index.into());
            if let Some(contents) = self.contexts.lock().contents.get_mut(&title_id) {
                contents.retain(|content| content.index != index);
            }
        }
        result
    }
    pub(super) fn is_data_title_in_use(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u8>()?, args.raw::<u64>()?);
        log::debug!(target: "Service.AM", "media_type={media}, title_id=0x{title_id:016x}");
        let result = installable(medium(media.into())).and_then(|_| {
            if !matches!(title_high(title_id), TITLE_HIGH_DLC | TITLE_HIGH_DATA) {
                return Err(INVALID_TITLE);
            }
            Ok(self.contexts.lock().is_title_pending(title_id))
        });
        r.reply(cal3ds_api::code_of(&result), 2, 0).flag(result == Ok(true));
        Ok(())
    }

    pub(super) fn query_available_title_database(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let media: u8 = r.args().raw()?;
        log::warn!(target: "Service.AM", "(STUBBED) media_type={media}");
        r.reply(ResultCode::SUCCESS, 2, 0).flag(true);
        Ok(())
    }
}

/// Result and number, 0 with an error.
fn ask_count(m: &mut Machine, r: &mut Request, client: Arc<Client>, question: artic::Request) -> KResult {
    ask(m, r, client, question, |r, answer| {
        let count = answer.and_then(|(_, answer)| answer.value::<i32>(0).ok_or(ResultCode::UNKNOWN));
        r.reply(cal3ds_api::code_of(&count), 2, 0).raw(count.unwrap_or(0));
        Ok(())
    })
}
/// Result and number of elements, which go into the buffer.
pub(super) fn ask_list(
    m: &mut Machine,
    r: &mut Request,
    client: Arc<Client>,
    question: artic::Request,
    out: MappedBuffer,
    element: usize,
) -> KResult {
    ask(m, r, client, question, move |r, answer| {
        let count = answer.and_then(|answer| {
            let data = first_buffer(&answer)?;
            write_list(&out, data)?;
            Ok(data.len() / element)
        });
        r.reply(cal3ds_api::code_of(&count), 2, 0).raw(count.unwrap_or(0) as u32);
        Ok(())
    })
}
pub(super) fn reply_list<T: Pod>(r: &mut Request, out: &MappedBuffer, items: KResult<Vec<T>>) {
    let count = items.and_then(|items| write_list(out, &items).map(|()| items.len()));
    r.reply(cal3ds_api::code_of(&count), 2, 0).raw(count.unwrap_or(0) as u32);
}
