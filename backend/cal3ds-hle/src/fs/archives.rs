// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/fs/archive.{h,cpp}. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `fs-user-service`: the open archives, and what makes them.
//!
//! What changes files on the host does nothing in a frame of Run-Ahead that may be thrown away: it aborts the frame and
//! says that all went well, and the real frame does it then.

use cal3ds_api::{ErrorModule, KResult, ResultCode, State, StateError, StateReader, StateWriter};
use cal3ds_common::files::{self, UserDirs};
use cal3ds_common::speculation;
use cal3ds_fs::archive::{
    Archive, ArchiveDirectory, ArchiveFactory, ArchiveFile, ArchiveId, ArchivePath, FormatInfo, MediaType, Mode,
};
use cal3ds_fs::ncch_archive::{NcchSources, SelfNcch};
use cal3ds_fs::system_save::NewSystemSave;
use cal3ds_fs::{errors, ext_save, save, sdmc, system_save};
use cal3ds_kernel::Machine;
use cal3ds_net::artic::Client;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const IDS: [ArchiveId; 14] = [
    ArchiveId::SelfNcch,
    ArchiveId::SaveData,
    ArchiveId::ExtSaveData,
    ArchiveId::SharedExtSaveData,
    ArchiveId::SystemSaveData,
    ArchiveId::Sdmc,
    ArchiveId::SdmcWriteOnly,
    ArchiveId::BossExtSaveData,
    ArchiveId::NandRw,
    ArchiveId::NandRo,
    ArchiveId::NandRoW,
    ArchiveId::Ncch,
    ArchiveId::OtherSaveDataGeneral,
    ArchiveId::OtherSaveDataPermitted,
];
pub(super) fn archive_id(id: u32) -> Option<ArchiveId> {
    IDS.into_iter().find(|known| *known as u32 == id)
}
pub(super) fn media_type(media: u32) -> Option<MediaType> {
    [MediaType::Nand, MediaType::Sdmc, MediaType::GameCard].into_iter().find(|known| *known as u32 == media)
}

/// Whether the frame may be thrown away. If so it will be, because the caller wants to change the host.
pub(super) fn aborts_speculation() -> bool {
    speculation::note_abort();
    speculation::is_active()
}

/// What an archive was opened with, for opening it again when a state is loaded.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Source {
    pub id: ArchiveId,
    pub path: ArchivePath,
    pub program_id: u64,
}
impl Source {
    pub fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&(self.id as u32));
        self.path.save(w);
        w.pod(&self.program_id);
    }
    pub fn read(r: &mut StateReader<'_>) -> Result<Self, StateError> {
        let id = archive_id(r.pod()?).ok_or(StateError::Invalid("unknown archive"))?;
        let mut path = ArchivePath::Invalid;
        path.load(r)?;
        Ok(Self { id, path, program_id: r.pod()? })
    }
}

/// An open archive. A worker keeps its own reference, so that it can go on after the handle was closed.
#[derive(Clone)]
pub(super) struct OpenArchive {
    pub source: Source,
    pub archive: Arc<dyn Archive>,
}

/// Open archives and the factories behind their ids.
pub struct ArchiveManager {
    pub(super) dirs: UserDirs,
    factories: BTreeMap<ArchiveId, Arc<dyn ArchiveFactory>>,
    self_ncch: Arc<SelfNcch>,
    ncch: Arc<NcchSources>,
    game_card_timing: Arc<AtomicBool>,
    artic: Option<Arc<Client>>,
    open: BTreeMap<u64, OpenArchive>,
    next_handle: u64,
}

impl ArchiveManager {
    pub(super) fn new(m: &Machine) -> Self {
        let game_card_timing = Arc::<AtomicBool>::default();
        let mut manager = Self {
            dirs: m.dirs.clone(),
            factories: BTreeMap::new(),
            self_ncch: Arc::new(SelfNcch::new(game_card_timing.clone())),
            ncch: Arc::default(),
            game_card_timing,
            artic: None,
            open: BTreeMap::new(),
            next_handle: 1,
        };
        manager.follow_settings(m);
        // TODO of the C++: the other types of http://3dbrew.org/wiki/FS:OpenArchive#Archive_idcodes.
        use ArchiveId as Id;
        for id in [Id::Sdmc, Id::SdmcWriteOnly, Id::NandRw, Id::NandRo, Id::NandRoW] {
            match sdmc::available_factory(&m.dirs, id, m.settings.use_virtual_sd) {
                Some(factory) => manager.register(id, factory),
                None => log::error!(target: "Service.FS", "The archive {id:?} is not available"),
            }
        }
        manager.register_titles();
        manager.register(Id::SelfNcch, manager.self_ncch.factory());
        manager
    }
    /// The archives that Artic replaces.
    fn register_titles(&mut self) {
        for (id, factory) in save::factories(&self.dirs, self.artic.clone()) {
            self.register(id, factory);
        }
        for id in [ArchiveId::ExtSaveData, ArchiveId::SharedExtSaveData, ArchiveId::BossExtSaveData] {
            self.register(id, ext_save::factory(&self.dirs, id, self.artic.clone()));
        }
        let ncch = self.ncch.factory(&self.dirs, self.artic.clone(), self.game_card_timing.clone());
        self.register(ArchiveId::Ncch, ncch);
        let system = system_save::factory_with_artic(&self.dirs, self.artic.clone());
        self.register(ArchiveId::SystemSaveData, system);
    }
    /// Save data, ext save data, titles and the system's save data of applications come from the console that runs the
    /// server from now on (`RegisterArtic...`). Secure values have their own way: `Fs::set_secure_values`.
    pub fn set_artic(&mut self, client: Arc<Client>) {
        self.artic = Some(client);
        self.register_titles();
    }
    /// For what is opened from now on.
    pub(super) fn follow_settings(&self, m: &Machine) {
        self.game_card_timing.store(m.settings.game_card_read_timing, Ordering::Relaxed);
        if !Arc::ptr_eq(&self.ncch.settings.read(), &m.settings) {
            *self.ncch.settings.write() = m.settings.clone();
        }
    }
    /// Titles register their own content here for `SelfNCCH`.
    pub fn self_ncch(&self) -> &Arc<SelfNcch> {
        &self.self_ncch
    }
    /// For bundled titles and the replacement of the shared font. Settings and game card are kept up to date here.
    pub fn ncch_sources(&self) -> &Arc<NcchSources> {
        &self.ncch
    }
    /// Replaces the factory of an id; Artic does.
    pub fn register(&mut self, id: ArchiveId, factory: Arc<dyn ArchiveFactory>) {
        log::debug!(target: "Service.FS", "Registered archive {} with id code {:#010X}", factory.name(), id as u32);
        self.factories.insert(id, factory);
    }
    pub(super) fn factory(&self, id: ArchiveId) -> Option<&Arc<dyn ArchiveFactory>> {
        self.factories.get(&id)
    }
    /// An archive of an id that does not exist is not slow.
    pub(super) fn is_factory_slow(&self, id: Option<ArchiveId>) -> bool {
        id.and_then(|id| self.factory(id)).is_some_and(|factory| factory.is_slow())
    }
    pub(super) fn is_slow(&self, archive: u64) -> bool {
        self.open.get(&archive).is_some_and(|open| open.archive.is_slow())
    }

    pub fn open(&mut self, id: ArchiveId, path: &ArchivePath, program_id: u64) -> KResult<u64> {
        let source = Source { id, path: path.clone(), program_id };
        let archive = self.factory(id).ok_or(errors::NOT_FOUND)?.open(path, program_id)?.into();
        Ok(self.insert(OpenArchive { source, archive }))
    }
    pub(super) fn insert(&mut self, archive: OpenArchive) -> u64 {
        let handle = self.next_handle;
        self.next_handle += 1;
        self.open.insert(handle, archive);
        handle
    }
    pub(super) fn get(&self, archive: u64) -> KResult<&OpenArchive> {
        self.open.get(&archive).ok_or(errors::INVALID_ARCHIVE_HANDLE)
    }
    /// Its handle is gone. The caller closes it.
    pub(super) fn take(&mut self, archive: u64) -> KResult<OpenArchive> {
        self.open.remove(&archive).ok_or(errors::INVALID_ARCHIVE_HANDLE)
    }
    pub fn close(&mut self, archive: u64) -> KResult {
        self.take(archive)?.archive.close();
        Ok(())
    }
    pub fn open_file(
        &mut self,
        archive: u64,
        path: &ArchivePath,
        mode: Mode,
        attributes: u32,
    ) -> KResult<Box<dyn ArchiveFile>> {
        let open = self.get(archive)?;
        if creates_in_speculation(mode) {
            return Err(errors::FILE_NOT_FOUND);
        }
        open.archive.open_file(path, mode, attributes)
    }
    pub fn open_directory(&mut self, archive: u64, path: &ArchivePath) -> KResult<Box<dyn ArchiveDirectory>> {
        self.get(archive)?.archive.open_directory(path)
    }
    pub fn free_bytes(&self, archive: u64) -> KResult<u64> {
        Ok(self.get(archive)?.archive.free_bytes())
    }

    pub fn format(&mut self, id: ArchiveId, path: &ArchivePath, info: &FormatInfo, program_id: u64) -> KResult {
        self.format_with_buckets(id, path, info, program_id, (0, 0))
    }
    /// `buckets`: of directories and of files. Only a real console looks at them.
    pub fn format_with_buckets(
        &mut self,
        id: ArchiveId,
        path: &ArchivePath,
        info: &FormatInfo,
        program_id: u64,
        buckets: (u32, u32),
    ) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        // TODO of the C++: find the right error, also below.
        let factory = self.factory(id).ok_or(ResultCode::unimplemented(ErrorModule::FS))?;
        factory.format(path, info, program_id, buckets)
    }
    pub(super) fn format_info(
        &self,
        id: Option<ArchiveId>,
        path: &ArchivePath,
        program_id: u64,
    ) -> KResult<FormatInfo> {
        let factory = id.and_then(|id| self.factory(id)).ok_or(ResultCode::unimplemented(ErrorModule::FS))?;
        factory.format_info(path, program_id)
    }

    /// `media` as the guest gives it: with NAND it is shared ext save data.
    pub fn create_ext_save_data(
        &mut self,
        media: u32,
        unknown: u8,
        id: u64,
        icon: &[u8],
        info: &FormatInfo,
        total_size: u64,
    ) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        let words = [media, id as u32, (id >> 32) as u32];
        let path = ArchivePath::Binary(words.iter().flat_map(|word| word.to_le_bytes()).collect());
        ext_save::create(&self.dirs, self.artic.as_deref(), &path, info, unknown, total_size, Some(icon))
    }
    pub fn delete_ext_save_data(&mut self, media: u32, unknown: u8, id: u64) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        let Some(media) = media_type(media) else {
            log::error!(target: "Service.FS", "Unsupported media type {media}");
            return Err(ResultCode::UNKNOWN);
        };
        ext_save::delete(&self.dirs, self.artic.as_deref(), media, unknown, id)
    }
    pub fn create_system_save_data(&mut self, new: &NewSystemSave) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        system_save::create(&self.dirs, self.artic.as_deref(), new)
    }
    /// An error if there is none.
    pub fn delete_system_save_data(&mut self, high: u32, low: u32) -> KResult {
        if aborts_speculation() {
            return Ok(());
        }
        let folder = system_save::path(&self.dirs, &system_save::binary_path(high, low));
        files::delete_dir_all(&folder).map_err(|error| {
            log::error!(target: "Service.FS", "could not delete {}: {error}", folder.display());
            // TODO of the C++: find the right error.
            ResultCode::UNKNOWN
        })
    }

    /// The archive of something in a state: one that is open, or else a new one.
    pub(super) fn reopen(&self, source: &Source) -> KResult<Arc<dyn Archive>> {
        if let Some(open) = self.open.values().find(|open| open.source == *source) {
            return Ok(open.archive.clone());
        }
        let factory = self.factory(source.id).ok_or(errors::NOT_FOUND)?;
        Ok(factory.open(&source.path, source.program_id)?.into())
    }
}

/// Never creates files in a frame that may be thrown away: the real one does it.
pub(super) fn creates_in_speculation(mode: Mode) -> bool {
    mode.create() != 0 && aborts_speculation()
}

/// The handles. Factories are not in it: who starts the title registers them.
impl State for ArchiveManager {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.next_handle);
        w.pod(&(self.open.len() as u32));
        for (handle, open) in &self.open {
            w.pod(handle);
            open.source.save(w);
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.next_handle = r.pod()?;
        let mut open = BTreeMap::new();
        for _ in 0..r.pod::<u32>()? {
            let handle = r.pod()?;
            let source = Source::read(r)?;
            let archive = match self.open.get(&handle).filter(|open| open.source == source) {
                Some(open) => Ok(open.archive.clone()),
                None => self.reopen(&source),
            };
            match archive {
                Ok(archive) => drop(open.insert(handle, OpenArchive { source, archive })),
                Err(code) => log::error!(target: "Service.FS", "could not open {source:?} of the state: {code:?}"),
            }
        }
        self.open = open;
        Ok(())
    }
}
