// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-cheats-movie-y2r`: Gateway cheats, CTM movies and the Y2R converter.
//!
//! CTM movies: records what `hid` and `ir` give the guest, or replaces it. An extension of the machine; the services
//! call the `handle_*` methods with what they are about to write.

use cal3ds_api::{State, StateError, StateReader, StateWriter};
use std::io;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u32)]
pub enum PlayMode {
    #[default]
    None,
    Recording,
    Playing,
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Validation {
    Ok,
    OtherRevision,
    OtherInputCount,
    Invalid,
}

#[derive(Clone, Debug)]
pub struct Metadata {
    pub program_id: u64,
    pub author: String,
    pub rerecords: u32,
    pub inputs: u64,
}

pub struct Movie {
    _private: (),
}

impl State for Movie {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("core-root-cheats-movie-y2r")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("core-root-cheats-movie-y2r")
    }
}

impl Movie {
    pub fn new() -> Self {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn metadata(path: &Path) -> io::Result<Metadata> {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn validate(path: &Path) -> Validation {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn play(&mut self, path: &Path) -> io::Result<()> {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn record(&mut self, path: &Path, author: &str) {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn set_read_only(&mut self, on: bool) {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn save_file(&self) -> io::Result<()> {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn stop(&mut self) {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn mode(&self) -> PlayMode {
        todo!("core-root-cheats-movie-y2r")
    }
    /// Current and total input.
    pub fn progress(&self) -> (u64, u64) {
        todo!("core-root-cheats-movie-y2r")
    }
    /// The clock the title starts with, and its first tick, so that a run repeats.
    pub fn start_time(&self) -> Option<(u64, i64)> {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn handle_pad(&mut self, pad: &mut u32, circle: &mut (i16, i16)) {
        todo!("core-root-cheats-movie-y2r")
    }
    /// Position and whether the screen is touched.
    pub fn handle_touch(&mut self, touch: &mut (u16, u16, bool)) {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn handle_accelerometer(&mut self, value: &mut [i16; 3]) {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn handle_gyroscope(&mut self, value: &mut [i16; 3]) {
        todo!("core-root-cheats-movie-y2r")
    }
    pub fn handle_ir_rst(&mut self, pad: &mut u32, c_stick: &mut (i16, i16)) {
        todo!("core-root-cheats-movie-y2r")
    }
    /// The six bytes a Circle Pad Pro answers.
    pub fn handle_extra_hid(&mut self, response: &mut [u8; 6]) {
        todo!("core-root-cheats-movie-y2r")
    }
}

impl Default for Movie {
    fn default() -> Self {
        Self::new()
    }
}
