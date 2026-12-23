// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/fs/fs_user.{h,cpp}. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-user-service`: the commands of `fs:USER`.

use super::Fs;
use super::archives::{OpenArchive, Source, aborts_speculation, archive_id, creates_in_speculation, media_type};
use super::sessions::{File, Origin, read_buffer, reply_session};
use aes::Aes128;
use aes::cipher::{BlockEncryptMut, KeyIvInit};
use cal3ds_api::{ErrorDescription, ErrorLevel, ErrorModule, ErrorSummary, KResult, Pod, ResultCode, code_of};
use cal3ds_common::speculation;
use cal3ds_fs::archive::{Archive, ArchiveId, ArchivePath, FormatInfo, MediaType, Mode};
use cal3ds_fs::system_save::NewSystemSave;
use cal3ds_fs::title::{TitleMetadata, content_index};
use cal3ds_fs::unique::UniqueData;
use cal3ds_fs::{aes_keys, errors, seed, title_paths};
use cal3ds_kernel::Machine;
use cal3ds_kernel::errors::{INVALID_BUFFER_DESCRIPTOR, INVALID_HANDLE};
use cal3ds_kernel::ipc::{Args, Lane, MappedBuffer, Request, Wake};
use cal3ds_kernel::process::{CodeSet, Process};
use cmac::{Cmac, Mac};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

/// The host's time for work on a worker, which counts as part of the guest's delay. None passes for work that is done at
/// once or has to be the same in each run.
#[derive(Clone, Copy)]
pub(super) struct HostTime(Option<Instant>);
impl HostTime {
    pub fn start(m: &Machine, inline: bool) -> Self {
        Self((!inline && !m.settings.deterministic_async_operations).then(Instant::now))
    }
    pub fn elapsed(self) -> Duration {
        self.0.map_or(Duration::ZERO, |start| start.elapsed())
    }
}

/// Kind and size come first in a command, the text in a static buffer at its end.
fn path((kind, size): (u32, u32), args: &mut Args<'_>) -> KResult<ArchivePath> {
    let data = args.static_buffer()?;
    if data.len() != size as usize {
        // Ends the C++.
        log::error!(target: "Service.FS", "a path of {size:#x} bytes comes in a buffer of {:#x}", data.len());
    }
    Ok(ArchivePath::from_guest(kind, &data))
}
fn kind_and_size(args: &mut Args<'_>) -> KResult<(u32, u32)> {
    Ok((args.raw()?, args.raw()?))
}
fn reply_value<T: Pod>(r: &mut Request, value: T) -> KResult {
    r.reply(ResultCode::SUCCESS, 1 + size_of::<T>().div_ceil(4) as u32, 0).raw(value);
    Ok(())
}
/// Exists, belongs to a game card, value.
fn reply_secure_value(r: &mut Request, value: KResult<(bool, bool, u64)>) -> KResult {
    let (exists, is_gamecard, value) = value?;
    r.reply(ResultCode::SUCCESS, 5, 0).flag(exists).flag(is_gamecard).raw(value);
    Ok(())
}

/// Room for what goes into `buffer`.
fn output_for(buffer: &MappedBuffer, size: u32) -> KResult<Vec<u8>> {
    if size > buffer.len() {
        log::error!(target: "Service.FS", "{size:#x} bytes do not fit into a buffer of {:#x}", buffer.len());
        return Err(INVALID_BUFFER_DESCRIPTOR);
    }
    Ok(vec![0; size as usize])
}

/// Sector size, cluster size, clusters, free clusters: 8 GiB, all of it free.
// TODO of the C++: ask how large the storages are.
const ARCHIVE_RESOURCE: [u32; 4] = [512, 16384, 0x80000, 0x80000];

/// `movable.sed` as `ImportIntegrityVerificationSeed` of another console takes it: the CMAC of its hash, then the file
/// encrypted with that as the IV.
pub(super) fn seal_movable(movable: &[u8; 0x120], key: &[u8; 16], cmac_key: &[u8; 16]) -> Vec<u8> {
    let mut cmac = <Cmac<Aes128> as Mac>::new(cmac_key.into());
    cmac.update(&Sha256::digest(&movable[..0x110]));
    let cmac = cmac.finalize().into_bytes();
    let mut sealed = [&cmac[..], movable].concat();
    let mut cipher = cbc::Encryptor::<Aes128>::new(key.into(), &cmac);
    sealed[16..].as_chunks_mut::<16>().0.iter_mut().for_each(|block| cipher.encrypt_block_mut(block.into()));
    sealed
}

impl Fs {
    /// Does `work`, on the worker unless `inline`, and then `done` on the emulation thread. The guest waits for the time
    /// that `work` returns.
    pub(super) fn run<T: Send + 'static>(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        inline: bool,
        work: impl FnOnce() -> (T, Duration) + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Machine, &mut Request, T) -> KResult + Send + 'static,
    ) -> KResult {
        // `run_async` would call `done` while this module is on the stack.
        if inline || m.settings.deterministic_async_operations {
            let (value, delay) = work();
            done(self, m, r, value)?;
            if !delay.is_zero() {
                r.sleep(m, "fs_user", Some(delay), Wake::default());
            }
            return Ok(());
        }
        r.run_async(
            m,
            Lane::Files,
            false,
            |_| work(),
            |m, r, value| m.with::<Self, _>(|fs, m| done(fs, m, r, value)).unwrap_or(Err(ResultCode::UNKNOWN)),
        );
        Ok(())
    }
    /// A frame that may be thrown away never waits for a worker.
    fn is_inline(m: &Machine, slow: bool) -> bool {
        !slow && !m.settings.async_fs_operations || speculation::is_active()
    }
    fn program_id(&self, r: &Request) -> u64 {
        self.clients.get(&r.session).copied().unwrap_or_default()
    }
    fn set_client(&mut self, m: &Machine, r: &mut Request, pid: u32) -> KResult {
        let process = m.kernel.process_by_id(pid).and_then(|process| m.kernel.get::<Process>(process));
        let code = process.and_then(|process| m.kernel.get::<CodeSet>(process.code_set.id()));
        self.clients.insert(r.session, code.ok_or(INVALID_HANDLE)?.program_id);
        r.reply_ok();
        Ok(())
    }

    pub(super) fn initialize(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let pid = r.args().pid()?;
        self.set_client(m, r, pid)
    }
    pub(super) fn initialize_with_sdk_version(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (version, pid) = (args.raw::<u32>()?, args.pid()?);
        log::warn!(target: "Service.FS", "(STUBBED) called, version: {version:#010X}");
        self.set_client(m, r, pid)
    }

    pub(super) fn open_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1); // Transaction.
        let archive: u64 = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let (mode, attributes) = (args.raw::<Mode>()?, args.raw::<u32>()?);
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "path={path:?}, mode={} attrs={attributes}", mode.0);

        self.archives.follow_settings(m);
        let inline = Self::is_inline(m, self.archives.is_slow(archive));
        let open = self.archives.get(archive).cloned();
        self.open_and_serve(m, r, inline, move || Ok((open?, false)), path, mode, attributes)
    }
    pub(super) fn open_file_directly(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1); // Transaction.
        let id: u32 = args.raw()?;
        let (archive_name, name) = (kind_and_size(&mut args)?, kind_and_size(&mut args)?);
        let (mode, attributes) = (args.raw::<Mode>()?, args.raw::<u32>()?);
        let archive_path = path(archive_name, &mut args)?;
        let path = path(name, &mut args)?;
        log::debug!(
            target: "Service.FS",
            "archive_id={id:#010X} archive_path={archive_path:?} file_path={path:?}, mode={} attributes={attributes}",
            mode.0
        );

        let inline = Self::is_inline(m, self.archives.is_factory_slow(archive_id(id)));
        let open = self.opener(m, r, id, archive_path);
        self.open_and_serve(m, r, inline, move || Ok((open()?, true)), path, mode, attributes)
    }
    /// Opens an archive, on any thread.
    fn opener(
        &self,
        m: &Machine,
        r: &Request,
        id: u32,
        path: ArchivePath,
    ) -> impl FnOnce() -> KResult<OpenArchive> + Send + 'static {
        self.archives.follow_settings(m);
        let program_id = self.program_id(r);
        let known = archive_id(id).and_then(|id| Some((id, self.archives.factory(id)?.clone())));
        move || {
            let opened = known.ok_or(errors::NOT_FOUND).and_then(|(id, factory)| {
                let archive = factory.open(&path, program_id)?.into();
                Ok(OpenArchive { archive, source: Source { id, path: path.clone(), program_id } })
            });
            opened.inspect_err(|_| {
                log::error!(
                    target: "Service.FS",
                    "failed to get a handle for archive archive_id={id:#010X} archive_path={path:?}"
                );
            })
        }
    }
    /// `archive` runs on the worker as well, and tells whether it is for this file alone.
    #[expect(clippy::too_many_arguments)]
    fn open_and_serve(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        inline: bool,
        archive: impl FnOnce() -> KResult<(OpenArchive, bool)> + Send + 'static,
        path: ArchivePath,
        mode: Mode,
        attributes: u32,
    ) -> KResult {
        let time = HostTime::start(m, inline);
        let work = move || {
            // Without an archive nothing takes time.
            let (OpenArchive { archive, source }, close) = match archive() {
                Ok(archive) => archive,
                Err(code) => return (Err(code), Duration::ZERO),
            };
            let delay = Duration::from_nanos(archive.open_delay_ns());
            let file = if creates_in_speculation(mode) {
                Err(errors::FILE_NOT_FOUND)
            } else {
                archive.open_file(&path, mode, attributes)
            };
            if close {
                archive.close();
            }
            let file = file.inspect_err(|code| {
                log::debug!(target: "Service.FS", "failed to get a handle for file {path:?}: {code:?}");
            });
            let origin = Origin { archive: source, path, mode, attributes };
            let file = file.map(|file| File::new(file.into(), Some(origin)));
            (file, delay.saturating_sub(time.elapsed()))
        };
        self.run(m, r, inline, work, |fs, m, r, file| {
            let session = file.map(|file| fs.serve_file(m, r.target.module, file));
            reply_session(r, session);
            Ok(())
        })
    }

    /// What changes something in archives that are open.
    fn change(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        archive: u64,
        work: impl FnOnce(&dyn Archive) -> KResult + Send + 'static,
    ) -> KResult {
        if aborts_speculation() {
            r.reply_ok();
            return Ok(());
        }
        let inline = Self::is_inline(m, self.archives.is_slow(archive));
        let open = self.archives.get(archive).cloned();
        self.run(
            m,
            r,
            inline,
            move || (open.and_then(|open| work(&*open.archive)), Duration::ZERO),
            |_, _, r, result| {
                result?;
                r.reply_ok();
                Ok(())
            },
        )
    }
    /// Transaction, archive and path, and nothing else.
    fn change_at_path(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        work: fn(&dyn Archive, &ArchivePath) -> KResult,
    ) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let archive = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "command {:#06x} for {path:?}", r.command_id());
        self.change(m, r, archive, move |archive| work(archive, &path))
    }
    pub(super) fn delete_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.change_at_path(m, r, |archive, path| archive.delete_file(path))
    }
    pub(super) fn delete_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.change_at_path(m, r, |archive, path| archive.delete_directory(path, false))
    }
    pub(super) fn delete_directory_recursively(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.change_at_path(m, r, |archive, path| archive.delete_directory(path, true))
    }
    pub(super) fn create_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let archive = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let (attributes, size) = (args.raw()?, args.raw()?);
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "attributes={attributes} size={size:x} data={path:?}");
        self.change(m, r, archive, move |archive| archive.create_file(&path, size, attributes))
    }
    pub(super) fn create_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let archive = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let attributes = args.raw()?;
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "attributes={attributes} data={path:?}");
        self.change(m, r, archive, move |archive| archive.create_directory(&path, attributes))
    }
    fn rename(
        &mut self,
        m: &mut Machine,
        r: &mut Request,
        work: fn(&dyn Archive, &ArchivePath, &ArchivePath) -> KResult,
    ) -> KResult {
        let mut args = r.args();
        args.skip(1);
        let (from, from_name) = (args.raw::<u64>()?, kind_and_size(&mut args)?);
        let (to, to_name) = (args.raw::<u64>()?, kind_and_size(&mut args)?);
        let (from_path, to_path) = (path(from_name, &mut args)?, path(to_name, &mut args)?);
        log::debug!(target: "Service.FS", "from {from_path:?} in {from} to {to_path:?} in {to}");
        let other = self.archives.get(to).map(|_| ());
        self.change(m, r, from, move |archive| {
            other?;
            if from != to {
                // TODO of the C++: renaming across archives.
                return Err(ResultCode::unimplemented(ErrorModule::FS));
            }
            work(archive, &from_path, &to_path)
        })
    }
    pub(super) fn rename_file(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.rename(m, r, |archive, from, to| archive.rename_file(from, to))
    }
    pub(super) fn rename_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        self.rename(m, r, |archive, from, to| archive.rename_directory(from, to))
    }

    pub(super) fn open_directory(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let archive = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "directory {path:?}");
        // The setting is the other way round than elsewhere, as in the C++.
        let inline = !self.archives.is_slow(archive) && m.settings.async_fs_operations;
        let open = self.archives.get(archive).cloned();
        let work = move || {
            let opened = open.and_then(|open| Ok((open.archive.open_directory(&path)?, open.source)));
            let opened = opened.inspect_err(|code| {
                log::debug!(target: "Service.FS", "failed to get a handle for directory {path:?}: {code:?}");
            });
            (opened.map(|(directory, source)| (directory, source, path)), Duration::ZERO)
        };
        self.run(m, r, inline, work, |fs, m, r, opened| {
            let session =
                opened.map(|(directory, source, path)| fs.serve_directory(m, r.target.module, directory, source, path));
            reply_session(r, session);
            Ok(())
        })
    }

    pub(super) fn open_archive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let id: u32 = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "archive_id={id:#010X} archive_path={path:?}");
        let inline = Self::is_inline(m, self.archives.is_factory_slow(archive_id(id)));
        let open = self.opener(m, r, id, path);
        self.run(
            m,
            r,
            inline,
            || (open(), Duration::ZERO),
            |fs, _, r, opened| {
                let (code, handle) = match opened {
                    Ok(archive) => (ResultCode::SUCCESS, fs.archives.insert(archive)),
                    Err(code) => (code, 0),
                };
                r.reply(code, 3, 0).raw(handle);
                Ok(())
            },
        )
    }
    pub(super) fn control_archive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let archive = args.raw()?;
        let [action, in_size, out_size] = args.raw()?;
        let (input, output) = (args.mapped()?, args.mapped()?);
        let inline = Self::is_inline(m, self.archives.is_slow(archive));
        let open = self.archives.get(archive).cloned();
        let work = move || {
            let result = read_buffer(&input, in_size).and_then(|input| {
                let mut out = output_for(&output, out_size)?;
                open?.archive.control(action, &input, &mut out)?;
                if out.is_empty() { Ok(()) } else { output.write(0, &out) }
            });
            (result, Duration::ZERO)
        };
        self.run(m, r, inline, work, |_, _, r, result| {
            result?;
            r.reply_ok();
            Ok(())
        })
    }
    pub(super) fn close_archive(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let archive = r.args().raw()?;
        let inline = Self::is_inline(m, self.archives.is_slow(archive));
        // No later command finds it. Earlier ones have it still, and are done before it is closed.
        let open = self.archives.take(archive)?;
        self.run(
            m,
            r,
            inline,
            move || (open.archive.close(), Duration::ZERO),
            |_, _, r, ()| {
                r.reply_ok();
                Ok(())
            },
        )
    }

    pub(super) fn format_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let id: u32 = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let numbers = args.raw()?;
        let duplicate = args.flag()?;
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "archive_path={path:?}");
        if archive_id(id) != Some(ArchiveId::SaveData) {
            log::error!(target: "Service.FS", "tried to format an archive different than SaveData, {id:#x}");
            return Err(errors::INVALID_PATH);
        }
        if path != ArchivePath::Empty {
            // TODO of the C++: formatting the save data of other games.
            log::error!(target: "Service.FS", "archive LowPath type other than empty is currently unsupported");
            return Err(ResultCode::unimplemented(ErrorModule::FS));
        }
        self.format_own(r, &path, numbers, duplicate)
    }
    pub(super) fn format_this_user_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (numbers, duplicate) = (args.raw()?, args.flag()?);
        self.format_own(r, &ArchivePath::Invalid, numbers, duplicate)
    }
    /// The numbers: blocks of 512 bytes, directories, files, buckets of directories and of files.
    fn format_own(&mut self, r: &mut Request, path: &ArchivePath, numbers: [u32; 5], duplicate: bool) -> KResult {
        let [blocks, directories, files, directory_buckets, file_buckets] = numbers;
        let total_size = blocks.wrapping_mul(512);
        let info = FormatInfo { total_size, directories, files, duplicate_data: duplicate.into(), padding: [0; 3] };
        let (program_id, buckets) = (self.program_id(r), (directory_buckets, file_buckets));
        self.archives.format_with_buckets(ArchiveId::SaveData, path, &info, program_id, buckets)?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_format_info(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let id: u32 = args.raw()?;
        let name = kind_and_size(&mut args)?;
        let path = path(name, &mut args)?;
        log::debug!(target: "Service.FS", "archive_path={path:?}");
        match self.archives.format_info(archive_id(id), &path, self.program_id(r)) {
            Ok(info) => {
                let duplicate = info.duplicate_data != 0;
                let numbers = [info.total_size, info.directories, info.files];
                r.reply(ResultCode::SUCCESS, 5, 0).raw(numbers).flag(duplicate);
            }
            Err(code) => {
                log::error!(target: "Service.FS", "Failed to retrieve the format info");
                r.reply(code, 5, 0).raw([0u32; 4]);
            }
        }
        Ok(())
    }
    pub(super) fn get_free_bytes(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let free = self.archives.free_bytes(r.args().raw()?);
        let (code, free) = free.map_or_else(|code| (code, 0), |free| (ResultCode::SUCCESS, free));
        r.reply(code, 3, 0).raw(free);
        Ok(())
    }

    pub(super) fn is_sdmc_detected(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, u32::from(m.settings.use_virtual_sd))
    }
    pub(super) fn is_sdmc_writeable(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, u32::from(m.settings.use_virtual_sd))
    }
    /// A CTR card.
    pub(super) fn get_card_type(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, 0u32)
    }
    pub(super) fn card_slot_is_inserted(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, u32::from(self.gamecard.is_some()))
    }
    pub(super) fn get_sdmc_archive_resource(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, ARCHIVE_RESOURCE)
    }
    pub(super) fn get_nand_archive_resource(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, ARCHIVE_RESOURCE)
    }
    pub(super) fn get_archive_resource(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, ARCHIVE_RESOURCE)
    }
    /// Not in the C++, whose answer without a value leaves what the command had there. The game runs from a card.
    pub(super) fn get_media_type(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, MediaType::GameCard as u32)
    }
    /// Not in the C++, as [`get_media_type`](Self::get_media_type). Every program may.
    pub(super) fn check_authority(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, 1u32)
    }

    pub(super) fn create_ext_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ([media, unknown, ..], [low, high, _]) = (args.raw::<[u8; 4]>()?, args.raw::<[u32; 3]>()?);
        let ([directories, files], size_limit) = (args.raw()?, args.raw::<u64>()?);
        let icon_size = args.raw()?;
        let icon = args.mapped()?;
        log::debug!(
            target: "Service.FS",
            "savedata_high={high:08X} savedata_low={low:08X} unknown={unknown:02X} files={files:08X} \
             directories={directories:08X} size_limit={size_limit:016x} icon_size={icon_size:08X}"
        );
        let info = FormatInfo { total_size: size_limit as u32, directories, files, ..FormatInfo::default() };
        let id = u64::from(high) << 32 | u64::from(low);
        let data = read_buffer(&icon, icon_size)?;
        let made = self.archives.create_ext_save_data(media.into(), unknown, id, &data, &info, size_limit);
        r.reply(code_of(&made), 1, 2).mapped(&icon);
        Ok(())
    }
    pub(super) fn obsoleted_create_ext_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let media = args.raw::<u32>()? & 0xFF;
        let [low, high, icon_size, directories, files] = args.raw::<[u32; 5]>()?;
        let icon = args.mapped()?;
        log::debug!(
            target: "Service.FS",
            "savedata_high={high:08X} savedata_low={low:08X} icon_size={icon_size:08X} files={files:08X} \
             directories={directories:08X}"
        );
        let info = FormatInfo { total_size: u32::MAX, directories, files, ..FormatInfo::default() };
        let id = u64::from(high) << 32 | u64::from(low);
        let data = read_buffer(&icon, icon_size)?;
        let made = self.archives.create_ext_save_data(media, 0, id, &data, &info, u64::MAX);
        r.reply(code_of(&made), 1, 2).mapped(&icon);
        Ok(())
    }
    pub(super) fn delete_ext_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let ([media, unknown, ..], [low, high]) = (args.raw::<[u8; 4]>()?, args.raw::<[u32; 2]>()?);
        let id = u64::from(high) << 32 | u64::from(low);
        log::debug!(target: "Service.FS", "id={id:016X} media_type={media} unknown={unknown:02X}");
        self.archives.delete_ext_save_data(media.into(), unknown, id)?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn obsoleted_delete_ext_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let [media, low] = r.args().raw::<[u32; 2]>()?;
        log::debug!(target: "Service.FS", "save_low={low:08X} media_type={media:08X}");
        self.archives.delete_ext_save_data(media & 0xFF, 0, low.into())?;
        r.reply_ok();
        Ok(())
    }

    pub(super) fn create_system_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (high, low) = (args.raw()?, args.raw()?);
        self.create_system_save(r, high, low, 2)
    }
    /// Always in the NAND, with 0 for the high part of the id.
    pub(super) fn create_legacy_system_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let low = r.args().raw()?;
        self.create_system_save(r, 0, low, 1)
    }
    /// The rest of the arguments come after `skip` words.
    fn create_system_save(&mut self, r: &mut Request, high: u32, low: u32, skip: usize) -> KResult {
        let mut args = r.args();
        args.skip(skip);
        let [total_size, block_size, directories, files, directory_buckets, file_buckets] = args.raw()?;
        let duplicate_data = args.flag()?.into();
        let new = NewSystemSave {
            high,
            low,
            total_size,
            block_size,
            directories,
            files,
            directory_buckets,
            file_buckets,
            duplicate_data,
        };
        log::warn!(target: "Service.FS", "(STUBBED) {new:X?}");
        self.archives.create_system_save_data(&new)?;
        r.reply_ok();
        Ok(())
    }
    pub(super) fn delete_system_save_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let [high, low] = r.args().raw()?;
        self.archives.delete_system_save_data(high, low)?;
        r.reply_ok();
        Ok(())
    }

    pub(super) fn set_priority_user(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        self.priority = r.args().raw()?;
        log::debug!(target: "Service.FS", "called priority={:#X}", self.priority);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_priority_user(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        if self.priority == u32::MAX {
            log::info!(target: "Service.FS", "priority was not set, priority={:#X}", self.priority);
        }
        reply_value(r, self.priority)
    }

    pub(super) fn get_product_info(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        let process: u32 = r.args().raw()?;
        log::debug!(target: "Service.FS", "called, process_id={process}");
        let Some(product) = self.products.get(&process) else {
            // The header stays that of an answer, and the words after the code are what they were.
            r.reply(errors::INVALID_ARCHIVE_HANDLE, 6, 0).skip(5);
            return Ok(());
        };
        r.reply(ResultCode::SUCCESS, 6, 0).raw(product.code).raw([product.maker, product.remaster]);
        Ok(())
    }
    pub(super) fn get_program_launch_info(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let process: u32 = r.args().raw()?;
        log::debug!(target: "Service.FS", "process_id={process}");
        let Some(info) = self.programs.get(&process) else {
            // As for `GetProductInfo`.
            r.reply(errors::INVALID_ARCHIVE_HANDLE, 5, 0).skip(4);
            return Ok(());
        };
        // `friends` always hears of the SD card. For a game card it would send an identifier of that card with its
        // requests to NASC, and a dump that is online at the same time as its card has caused trouble in the past.
        let client = m.kernel.get::<Process>(r.process).and_then(|p| m.kernel.get::<CodeSet>(p.code_set.id()));
        let is_friends = client.is_some_and(|code| code.name == "friends");
        let media = if is_friends && info.media == MediaType::GameCard { MediaType::Sdmc } else { info.media };
        r.reply(ResultCode::SUCCESS, 5, 0).raw(info.program_id).raw([media as u32, 0]);
        Ok(())
    }

    pub(super) fn get_special_content_index(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const UPDATE: u32 = 1;
        const MANUAL: u32 = 2;
        const DLP_CHILD: u32 = 3;
        let mut args = r.args();
        let (media, title_id) = (args.raw::<u32>()? & 0xFF, args.raw::<u64>()?);
        let kind = args.raw::<u32>()? & 0xFF;
        log::debug!(target: "Service.FS", "media_type={media:08X} type={kind:08X}, title_id={title_id:016X}");
        let media = media_type(media);
        let index = match kind {
            // The partitions of a card. Maybe 4 is its number 6, the update for New 3DS.
            // TODO of the C++: whether a console looks if the partition exists, and what the errors here are.
            MANUAL => content_index::MANUAL as u32,
            DLP_CHILD => content_index::DLP as u32,
            UPDATE if media == Some(MediaType::GameCard) => 7,
            _ => return Err(ResultCode::UNKNOWN),
        };
        if media != Some(MediaType::GameCard) {
            let media = media.ok_or(ResultCode::UNKNOWN)?;
            let metadata = title_paths::metadata_path(&m.dirs, media, title_id, false);
            TitleMetadata::load(&metadata).map_err(|_| ResultCode::UNKNOWN)?;
        }
        reply_value(r, index)
    }

    pub(super) fn export_integrity_verification_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        const NOT_FOUND: ResultCode = ResultCode::new(
            ErrorDescription::NotFound as u32,
            ErrorModule::FS,
            ErrorSummary::NotFound,
            ErrorLevel::Permanent,
        );
        let buffer = r.args().mapped()?;
        let console = UniqueData::load(&m.dirs);
        let movable = console.movable_raw.first_chunk().ok_or(NOT_FOUND)?;
        // Without the keys the C++ ends.
        let keys = aes_keys::keys();
        let (key, cmac_key) = keys.movable(false).zip(keys.movable(true)).ok_or(NOT_FOUND)?;
        let mut sealed = seal_movable(movable, &key, &cmac_key);
        sealed.truncate(buffer.len() as usize);
        buffer.write(0, &sealed)?;
        r.reply_ok();
        Ok(())
    }

    pub(super) fn add_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let title_id = args.raw()?;
        log::info!(target: "Service.FS", "Adding seed for title_id={title_id:016X}");
        seed::add(&m.dirs, title_id, args.raw()?);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let seed = seed::get(&m.dirs, r.args().raw()?).ok_or(errors::ROMFS_NOT_FOUND)?;
        reply_value(r, seed)
    }
    pub(super) fn delete_seed(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        if !seed::delete(&m.dirs, r.args().raw()?) {
            return Err(errors::ROMFS_NOT_FOUND);
        }
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_num_seeds(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        reply_value(r, seed::count(&m.dirs))
    }
    pub(super) fn set_unknown0x80_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FS", "(STUBBED) title_id={:016X}", r.args().raw::<u64>()?);
        r.reply_ok();
        Ok(())
    }
    pub(super) fn get_unknown0x80_data(&mut self, _m: &mut Machine, r: &mut Request) -> KResult {
        log::warn!(target: "Service.FS", "(STUBBED) title_id={:016X}", r.args().raw::<u64>()?);
        r.reply(errors::ROMFS_NOT_FOUND, 0x21, 0).raw([0u32; 0x20]);
        Ok(())
    }

    fn are_secure_values_inline(&self, m: &Machine) -> bool {
        !self.secure_values.is_slow() && !m.settings.async_fs_operations
    }
    pub(super) fn obsoleted_set_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (value, [slot, unique_id]) = (args.raw()?, args.raw::<[u32; 2]>()?);
        let variation = args.raw()?;
        let (store, inline) = (self.secure_values.clone(), self.are_secure_values_inline(m));
        self.run(
            m,
            r,
            inline,
            move || (store.obsolete_set(slot, unique_id, variation, value), Duration::ZERO),
            |_, _, r, result| {
                result?;
                r.reply_ok();
                Ok(())
            },
        )
    }
    pub(super) fn obsoleted_get_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [slot, unique_id] = args.raw::<[u32; 2]>()?;
        let variation = args.raw()?;
        let (store, inline) = (self.secure_values.clone(), self.are_secure_values_inline(m));
        self.run(
            m,
            r,
            inline,
            move || (store.obsolete_get(slot, unique_id, variation), Duration::ZERO),
            |_, _, r, result| {
                let (exists, value) = result?;
                r.reply(ResultCode::SUCCESS, 4, 0).flag(exists).raw(value);
                Ok(())
            },
        )
    }
    pub(super) fn control_secure_save(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let [action, in_size, out_size] = args.raw()?;
        let (input, output) = (args.mapped()?, args.mapped()?);
        let input = read_buffer(&input, in_size)?;
        let mut out = output_for(&output, out_size)?;
        let (store, inline) = (self.secure_values.clone(), self.are_secure_values_inline(m));
        let work = move || (store.control(action, &input, &mut out).map(|()| out), Duration::ZERO);
        self.run(m, r, inline, work, move |_, _, r, out| {
            let out = out?;
            if !out.is_empty() {
                output.write(0, &out)?;
            }
            r.reply_ok();
            Ok(())
        })
    }
    pub(super) fn set_this_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (slot, value) = (args.raw()?, args.raw()?);
        let (store, inline) = (self.secure_values.clone(), self.are_secure_values_inline(m));
        self.run(
            m,
            r,
            inline,
            move || (store.set_this(slot, value), Duration::ZERO),
            |_, _, r, result| {
                result?;
                r.reply_ok();
                Ok(())
            },
        )
    }
    pub(super) fn get_this_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let slot = r.args().raw()?;
        let (store, inline) = (self.secure_values.clone(), self.are_secure_values_inline(m));
        let work = move || (store.get_this(slot), Duration::ZERO);
        self.run(m, r, inline, work, |_, _, r, value| reply_secure_value(r, value))
    }
    pub(super) fn set_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (archive, slot, value) = (args.raw()?, args.raw()?, args.raw()?);
        let flush = args.flag()?;
        self.change(m, r, archive, move |archive| archive.set_secure_value(slot, value, flush))
    }
    pub(super) fn get_save_data_secure_value(&mut self, m: &mut Machine, r: &mut Request) -> KResult {
        let mut args = r.args();
        let (archive, slot) = (args.raw()?, args.raw()?);
        let inline = Self::is_inline(m, self.archives.is_slow(archive));
        let open = self.archives.get(archive).cloned();
        let work = move || (open.and_then(|open| open.archive.secure_value(slot)), Duration::ZERO);
        self.run(m, r, inline, work, |_, _, r, value| reply_secure_value(r, value))
    }
}
