// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! CCI, CXI and CIA titles, with update, mods and plugins. Collects the mods as `ModSources`, keeps the code for
//! `cal3ds_hle::boot_code`, and registers the content with `fs`.

use cal3ds_common::files::UserDirs;
use cal3ds_fs::LoadResult;
use cal3ds_fs::ncch::ModSources;
use cal3ds_hle::loader_api::AppLoader;
use std::path::Path;

pub fn open(path: &Path, dirs: &UserDirs) -> LoadResult<Box<dyn AppLoader>> {
    todo!("fs-app-loaders")
}
/// Loose mods in `load/mods/<title>`, then the managed ones that are on, in their order.
pub fn mod_sources(dirs: &UserDirs, title_id: u64, external: &str) -> ModSources {
    todo!("fs-app-loaders")
}
