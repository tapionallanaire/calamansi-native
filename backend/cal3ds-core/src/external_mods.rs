// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-external-mods`: Managed external mods: import, inspection, several at once, conflict checks.
//!
//! Mods the user imports, in `load/mods/<title>/external/<id>`. The setting `external_mods` holds the ids that are
//! on, joined by `+`, in the order of their RomFS layers.

use cal3ds_common::files::UserDirs;
use std::io;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModContent {
    pub code_patch: bool,
    pub exheader: bool,
    pub romfs: bool,
    pub romfs_ext: bool,
    pub plugin: bool,
}

#[derive(Clone, Debug)]
pub struct ExternalMod {
    pub id: String,
    pub name: String,
    pub content: ModContent,
}

pub fn list(dirs: &UserDirs, title_id: u64) -> Vec<ExternalMod> {
    todo!("rf-delta-external-mods")
}
/// Takes a mod folder, a folder named after the title, `luma/titles/<title>`, or one folder around any of these.
/// Refuses paths that lead out of the source.
pub fn import(dirs: &UserDirs, title_id: u64, from: &Path) -> io::Result<ExternalMod> {
    todo!("rf-delta-external-mods")
}
pub fn remove(dirs: &UserDirs, title_id: u64, id: &str) -> io::Result<()> {
    todo!("rf-delta-external-mods")
}
/// Pairs whose code patches write the same bytes.
pub fn conflicts(dirs: &UserDirs, title_id: u64, enabled: &[String]) -> Vec<(String, String)> {
    todo!("rf-delta-external-mods")
}
