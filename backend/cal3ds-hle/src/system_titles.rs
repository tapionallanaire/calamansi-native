// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-system-titles`: System title tables and Nintendo update-server download.
//!
//! Which system titles a console has, per region and model, and their download from the update server.

use cal3ds_common::files::UserDirs;
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SystemTitleSet {
    Minimal,
    Old3ds,
    New3ds,
}

pub fn title_ids(set: SystemTitleSet, region: u32) -> Vec<u64> {
    todo!("core-root-system-titles")
}
pub fn home_menu_id(region: u32) -> Option<u64> {
    todo!("core-root-system-titles")
}
pub fn home_menu_path(dirs: &UserDirs, region: u32) -> Option<PathBuf> {
    todo!("core-root-system-titles")
}
pub fn region_of(title_id: u64) -> Option<u32> {
    todo!("core-root-system-titles")
}
/// Old and New 3DS sets.
pub fn installed(dirs: &UserDirs) -> (bool, bool) {
    todo!("core-root-system-titles")
}
pub fn uninstall(dirs: &UserDirs, set: SystemTitleSet) {
    todo!("core-root-system-titles")
}
/// `nus_download`: one file of the update server.
pub fn download(path: &str) -> Option<Vec<u8>> {
    todo!("core-root-system-titles")
}
