// SPDX-License-Identifier: GPL-3.0-or-later
//! What the services need from a loader. The loaders themselves are in `cal3ds-core`, above this crate, which puts
//! a [`Loaders`] into `Machine::ext`: `am`, `pm`, `fs`, `title_launch` and the service table open titles with it.

use cal3ds_api::{KRef, Settings};
use cal3ds_common::files::UserDirs;
use cal3ds_fs::romfs::RomFs;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::{MemoryMode, New3dsCapabilities};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileType {
    Unknown,
    Cci,
    Cxi,
    Cia,
    Elf,
    Threedsx,
    Artic,
}

/// A file as the compress and bundle tools see it.
#[derive(Clone, Debug)]
pub struct FileInfo {
    pub kind: FileType,
    pub can_compress: bool,
    pub can_bundle: bool,
    pub compressed: bool,
    pub bundled: bool,
    pub underlying_magic: [u8; 4],
    pub compressed_extension: &'static str,
    pub bundle_extension: &'static str,
    pub plain_extension: &'static str,
    pub metadata: Vec<(String, Vec<u8>)>,
    pub frame_size: usize,
}

/// One title that can be started. The reads work before `load`, for the game list.
pub trait AppLoader: Send {
    fn file_type(&self) -> FileType;
    fn path(&self) -> &Path;
    /// Creates the process and runs it (`Machine::run_process`), with the priority and stack size of the title. The console's
    /// own modules are started by nothing else. Also registers the title with `Fs` and, if patches are used, applies
    /// them.
    fn load(&mut self, m: &mut Machine) -> LoadResult<KRef>;

    /// Region numbers the title is for, best one first. Empty if any will do.
    fn preferred_regions(&mut self) -> Vec<u32> {
        Vec::new()
    }
    /// Version of the system libraries, for titles that need a certain one.
    fn core_version(&mut self) -> LoadResult<Option<u32>> {
        Ok(None)
    }
    fn memory_mode(&mut self) -> LoadResult<Option<MemoryMode>> {
        Ok(None)
    }
    /// In place of the one the title asks for (`SetKernelMemoryModeOverride`), for a plugin that wants more memory.
    fn set_memory_mode(&mut self, _mode: MemoryMode) {}
    fn new_3ds_capabilities(&mut self) -> LoadResult<New3dsCapabilities> {
        Ok(New3dsCapabilities::default())
    }
    fn is_new_3ds_exclusive(&mut self) -> bool {
        false
    }
    fn is_executable(&mut self) -> LoadResult<bool> {
        Ok(true)
    }
    fn code(&mut self) -> LoadResult<Vec<u8>> {
        Err(LoadError::NotImplemented)
    }
    fn icon(&mut self, _prefer_update: bool) -> LoadResult<Vec<u8>> {
        Err(LoadError::NotImplemented)
    }
    fn banner(&mut self) -> LoadResult<Vec<u8>> {
        Err(LoadError::NotImplemented)
    }
    fn logo(&mut self) -> LoadResult<Vec<u8>> {
        Err(LoadError::NotImplemented)
    }
    fn program_id(&mut self) -> LoadResult<u64> {
        Err(LoadError::NotImplemented)
    }
    fn ext_data_id(&mut self) -> LoadResult<u64> {
        Err(LoadError::NotImplemented)
    }
    fn romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        Err(LoadError::NotImplemented)
    }
    fn update_romfs(&mut self) -> LoadResult<Arc<dyn RomFs>> {
        Err(LoadError::NotImplemented)
    }
    fn title(&mut self, _prefer_update: bool) -> LoadResult<String> {
        Err(LoadError::NotImplemented)
    }
    /// `false` when a server holds the title.
    fn supports_save_states(&self) -> bool {
        true
    }
    /// The Artic setup title, which only configures the console.
    fn is_initial_setup(&self) -> bool {
        false
    }
}

/// Installed by `cal3ds-core` as an extension of the machine.
#[derive(Clone, Copy)]
pub struct Loaders {
    /// `LoadError::InvalidFormat` for a file no loader takes. The settings say which mods of the user are on, and those can
    /// ask for another memory mode.
    pub open: fn(&Path, &UserDirs, &Settings) -> LoadResult<Box<dyn AppLoader>>,
}

/// A title another one asked for, on a reset. `Backend::run_frame` performs it after the running slice, and takes what
/// outlives the reset (deliver argument, plugin context and so on) from `Apt` and `Plgldr` itself.
#[derive(Clone, Debug, Default)]
pub struct Chainload {
    pub path: PathBuf,
    /// Memory layout for the next title, if the launcher chose one.
    pub memory_mode: Option<MemoryMode>,
}
