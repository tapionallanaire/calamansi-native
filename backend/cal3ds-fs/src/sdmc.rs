// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-writable-archives`: Save data, other-title save data, extdata, system save data, SDMC, NAND archives and secure-value backend.
//!
//! The SD card and the NAND partitions as folders.

use crate::archive::{ArchiveFactory, ArchiveId};
use cal3ds_common::files::UserDirs;
use std::sync::Arc;

/// `Sdmc`, `SdmcWriteOnly` and the three NAND ids.
pub fn factory(dirs: &UserDirs, which: ArchiveId, program_id: u64) -> Arc<dyn ArchiveFactory> {
    todo!("fs-writable-archives")
}
