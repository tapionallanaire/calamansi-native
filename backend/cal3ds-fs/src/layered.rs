// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-romfs-layered-patch`: RomFS reader with page cache, IVFC archive, LayeredFS, IPS and BPS patches.
//!
//! LayeredFS: a RomFS with files replaced, added, patched or removed from folders.

use crate::romfs::RomFs;
use std::path::PathBuf;
use std::sync::Arc;

/// Later folders win. `patches` is `romfs_ext`, with `.ips`, `.bps` and `.stub`.
pub fn layered(base: Arc<dyn RomFs>, folders: Vec<PathBuf>, patches: Vec<PathBuf>) -> Arc<dyn RomFs> {
    todo!("fs-romfs-layered-patch")
}
