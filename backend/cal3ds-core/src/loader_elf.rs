// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-app-loaders`: Application loaders: identification and bundles, NCCH, 3DSX, ELF.
//!
//! ELF homebrew.

use cal3ds_fs::LoadResult;
use cal3ds_hle::loader_api::AppLoader;
use std::path::Path;

pub fn open(path: &Path) -> LoadResult<Box<dyn AppLoader>> {
    todo!("fs-app-loaders")
}
