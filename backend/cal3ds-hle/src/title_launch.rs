// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/hle/service/apt/ns.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `svc-a-apt-manager`: AppletManager and NS title launch.
//!
//! `NS::LaunchTitle` and `RebootToTitle`.

use cal3ds_api::KRef;
use cal3ds_common::files;
use cal3ds_common::speculation;
use cal3ds_fs::archive::MediaType;
use cal3ds_fs::title_paths::content_path;
use cal3ds_fs::{LoadError, LoadResult};
use cal3ds_kernel::Machine;
use cal3ds_kernel::process::MemoryMode;
use std::path::{Path, PathBuf};

use crate::fs::Fs;
use crate::loader_api::{AppLoader, Chainload, Loaders};
use crate::plgldr::{MemoryStrategy, Plgldr};

/// Starts a title beside the running one and returns its process.
///
/// In a frame of Run-Ahead it fails, and the frame is emulated again: a loader changes more than a checkpoint has.
pub fn launch(m: &mut Machine, media: MediaType, title_id: u64) -> LoadResult<KRef> {
    if speculation::is_active() {
        speculation::note_abort();
        return Err(LoadError::NotLoaded);
    }
    let mut loader = open(m, media, title_id).inspect_err(|error| {
        log::warn!(target: "Service.NS", "Could not load title={title_id:016X} media_type={media:?}: {error:?}");
    })?;
    if loader.program_id() != Ok(title_id) {
        log::warn!(target: "Service.NS", "Could not load title={title_id:016X} media_type={media:?}: another title is there");
        return Err(LoadError::InvalidFormat);
    }

    // On the console the process manager does this.
    let mode = loader.memory_mode().ok().flatten().unwrap_or_default();
    let capabilities = loader.new_3ds_capabilities().unwrap_or_default();
    if m.settings.is_new_3ds {
        m.kernel.set_running_804mhz(&mut m.timing, capabilities.clock_804mhz);
    }
    m.kernel.apply_memory_layout(title_id, mode, capabilities);

    loader.load(m).inspect_err(|error| {
        log::warn!(target: "Service.NS", "Error loading .app for title {title_id:016X}: {error:?}");
    })
}

/// Asks for a reset into another title, by putting a [`Chainload`] into `Machine::ext`. Its path is empty if the title is
/// not there, and then the running one starts again.
///
/// `Backend` takes the arguments that outlive the reset from `AppletManager` and the plugin loader itself.
pub fn reboot(m: &mut Machine, media: MediaType, title_id: u64, memory_mode: Option<MemoryMode>) {
    // The request would outlive the frame.
    if speculation::is_active() {
        return speculation::note_abort();
    }
    // TODO of the C++: titles that are not installed, but in the list of games.
    let path = title_path(m, media, title_id).filter(|path| files::exists(path)).unwrap_or_else(|| {
        log::error!("Failed to find title {title_id:016X} to jump to, resetting current title instead.");
        PathBuf::new()
    });
    m.ext.insert(Chainload { path, memory_mode });
}

/// The console starts the running title again.
pub(crate) fn reset(m: &mut Machine) {
    if speculation::is_active() {
        return speculation::note_abort();
    }
    m.ext.insert(Chainload { path: PathBuf::new(), memory_mode: None });
}

/// `None` without a card, or if the metadata of the title is damaged. An empty path means the top folder of the
/// storage on Android, so nobody gets one.
fn title_path(m: &mut Machine, media: MediaType, title_id: u64) -> Option<PathBuf> {
    let path = match media {
        MediaType::GameCard => m.with::<Fs, _>(|fs, _| fs.gamecard().map(Path::to_path_buf))??,
        _ => content_path(&m.dirs, media, title_id, 0, false),
    };
    (!path.as_os_str().is_empty()).then_some(path)
}

/// The file of the title, whatever its program id is. A plugin that was chosen for its next start may need another memory
/// mode.
pub(crate) fn open(m: &mut Machine, media: MediaType, title_id: u64) -> LoadResult<Box<dyn AppLoader>> {
    let path = title_path(m, media, title_id).ok_or(LoadError::Error)?;
    let loaders = *m.ext.get::<Loaders>().ok_or(LoadError::NotLoaded)?;
    let mut loader = (loaders.open)(&path, &m.dirs, &m.settings)?;
    let for_plugin = m.with::<Plgldr, _>(|plugins, _| {
        let context = plugins.context();
        let user = context.user.as_ref().filter(|_| context.enabled);
        user.is_some_and(|user| user.low_title_id == title_id as u32 && user.strategy == MemoryStrategy::Mode3)
    });
    if for_plugin == Some(true) {
        loader.set_memory_mode(MemoryMode::Dev2);
    }
    Ok(loader)
}
