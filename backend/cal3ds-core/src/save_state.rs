// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-system`: System object: boot, run loop, reset, shutdown and save states.
//!
//! Save states in files: slots, a header that can be read without the title running, zstd, and a write that a crash
//! cannot break. The format is new; states of the C++ emulator do not load.

use cal3ds_api::{StateError, StateMode};
use cal3ds_common::files::UserDirs;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::system::Backend;

/// Goes up with every change of what a module writes.
pub const VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub struct StateInfo {
    pub slot: u32,
    pub time: SystemTime,
    pub build: String,
    /// `false` for another format or another title.
    pub loads: bool,
}

pub fn list(dirs: &UserDirs, title_id: u64, movie: Option<u64>) -> Vec<StateInfo> {
    todo!("core-root-system")
}
pub fn path(dirs: &UserDirs, title_id: u64, movie: Option<u64>, slot: u32) -> PathBuf {
    todo!("core-root-system")
}

impl Backend {
    /// Why no state can be taken now, or nothing. Work of the host in flight goes away by itself; the console's own
    /// DSP program and Artic sessions never save.
    pub fn save_blocker(&self) -> Option<&'static str> {
        todo!("core-root-system")
    }
    /// The whole console. `RunAhead` leaves out what Run-Ahead keeps in another way.
    pub fn write_state(&mut self, mode: StateMode, out: &mut Vec<u8>) {
        todo!("core-root-system")
    }
    /// Checks the payload before it touches the running title. After an error in the middle the title is reset.
    pub fn read_state(&mut self, mode: StateMode, data: &[u8]) -> Result<(), StateError> {
        todo!("core-root-system")
    }
    pub fn save_slot(&mut self, slot: u32) -> std::io::Result<()> {
        todo!("core-root-system")
    }
    pub fn load_slot(&mut self, slot: u32) -> Result<(), StateError> {
        todo!("core-root-system")
    }
}
