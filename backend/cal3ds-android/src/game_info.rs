// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jni-session`: Session glue: boot order, pause, save-state slots, game info, cheats and multiplayer bridges, metadata cache.
//!
//! What the game list shows, read once and cached by path, size and time.

use cal3ds_common::files::UserDirs;
use cal3ds_hle::loader_api::FileType;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct GameInfo {
    pub path: PathBuf,
    pub title_id: u64,
    pub title: String,
    pub company: String,
    pub regions: u32,
    pub kind: FileType,
    /// 48x48, RGB565.
    pub icon: Vec<u16>,
    pub new_3ds_only: bool,
    pub encrypted: bool,
    /// Update and DLC packages are files too, but no games.
    pub executable: bool,
}

pub fn read(path: &Path, dirs: &UserDirs) -> io::Result<GameInfo> {
    todo!("rf-delta-jni-session")
}

pub struct MetadataCache {
    _private: (),
}

impl MetadataCache {
    /// An unreadable cache is an empty one.
    pub fn open(file: &Path) -> Self {
        todo!("rf-delta-jni-session")
    }
    pub fn get(&mut self, path: &Path, dirs: &UserDirs) -> io::Result<GameInfo> {
        todo!("rf-delta-jni-session")
    }
    pub fn store(&self) -> io::Result<()> {
        todo!("rf-delta-jni-session")
    }
}
