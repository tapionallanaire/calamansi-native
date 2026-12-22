// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: Gateway cheats, CTM movies and the Y2R converter.
//!
//! Gateway cheats. An extension of the machine that runs at VBlank.

use cal3ds_common::files::UserDirs;
use cal3ds_kernel::Machine;
use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cheat {
    pub name: String,
    pub comments: String,
    /// Lines as the user typed them, also the wrong ones.
    pub code: String,
    pub enabled: bool,
}

impl Cheat {
    /// Number of the first line that is no code.
    pub fn first_error(&self) -> Option<usize> {
        todo!("core-root-cheats-movie-y2r")
    }
}

#[derive(Default)]
pub struct Cheats {
    pub list: Vec<Cheat>,
    /// The process they change.
    pub process: Option<u32>,
}

impl Cheats {
    /// Without a running title too, for the editor.
    pub fn load(dirs: &UserDirs, title_id: u64) -> io::Result<Vec<Cheat>> {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn save(dirs: &UserDirs, title_id: u64, cheats: &[Cheat]) -> io::Result<()> {
        todo!("core-root-cheats-movie-y2r")
    }
    /// Reads the list and adds the VBlank hook.
    pub fn install(m: &mut Machine) {
        todo!("core-root-cheats-movie-y2r")
    }
    /// The process of the title, also after a state was loaded.
    pub fn connect(&mut self, process: u32) {
        self.process = Some(process);
    }
}
