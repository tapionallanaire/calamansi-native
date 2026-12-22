// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-teakra-cpu`: TeakLite II processor interpreter (Teakra port, part 1).
//!
//! Interpreter of the TeakLite II core. Private parts go into `teak/`.

use crate::teak_bus::TeakBus;
use cal3ds_api::{State, StateError, StateReader, StateWriter};

pub struct Teak {
    _private: (),
}
impl Teak {
    pub fn new() -> Self {
        todo!("audio-teakra-cpu")
    }
    pub fn reset(&mut self) {
        todo!("audio-teakra-cpu")
    }
    pub fn run(&mut self, bus: &mut impl TeakBus, cycles: u32) {
        todo!("audio-teakra-cpu")
    }
    pub fn pc(&self) -> u32 {
        todo!("audio-teakra-cpu")
    }
}
impl State for Teak {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("audio-teakra-cpu")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("audio-teakra-cpu")
    }
}
