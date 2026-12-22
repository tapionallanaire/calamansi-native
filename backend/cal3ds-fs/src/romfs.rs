// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `fs-romfs-layered-patch`: RomFS reader with page cache, IVFC archive, LayeredFS, IPS and BPS patches.
//!
//! RomFS as a byte source, and the IVFC archive that `fs:USER` shows it as.

use crate::archive::{Archive, ArchiveFile, Delays};
use cal3ds_common::files::RandomRead;
use std::path::Path;
use std::sync::Arc;

/// Several sessions read at once, and Run-Ahead asks whether a read would touch the disk.
pub trait RomFs: Send + Sync {
    fn size(&self) -> u64;
    fn read(&self, offset: u64, out: &mut [u8]) -> usize;
    fn allows_cached_reads(&self) -> bool {
        false
    }
    fn is_cached(&self, offset: u64, len: usize) -> bool {
        false
    }
}
pub fn from_file(file: Arc<dyn RandomRead>) -> Arc<dyn RomFs> {
    todo!("fs-romfs-layered-patch")
}
pub fn archive(romfs: Arc<dyn RomFs>, delays: Delays) -> Box<dyn Archive> {
    todo!("fs-romfs-layered-patch")
}
pub fn file(romfs: Arc<dyn RomFs>, delays: Delays) -> Box<dyn ArchiveFile> {
    todo!("fs-romfs-layered-patch")
}
/// Unpacks to a folder.
pub fn dump(romfs: Arc<dyn RomFs>, to: &Path) -> std::io::Result<()> {
    todo!("fs-romfs-layered-patch")
}
