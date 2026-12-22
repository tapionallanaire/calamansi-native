// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-csnd`: CSND sound hardware model (32 channels).
//!
//! The CSND sound hardware: 32 channels. `cal3ds_hle::csnd` owns one and calls `render` from its tick.

use cal3ds_api::{PAddr, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;

/// Bits of a channel's `cnt`.
pub mod cnt {
    pub const LINEAR: u16 = 1 << 6;
    pub const HOLD: u16 = 1 << 7;
    pub const LOOP_SHIFT: u32 = 10;
    pub const FORMAT_SHIFT: u32 = 12;
    pub const RUN: u16 = 1 << 14;
    pub const ENABLE: u16 = 1 << 15;
}

pub struct Csnd {
    _private: (),
}
impl Csnd {
    pub const CHANNELS: usize = 32;
    pub const CAPTURE_UNITS: usize = 2;

    pub fn new() -> Self {
        todo!("audio-csnd")
    }
    pub fn cnt(&self, channel: usize) -> u16 {
        todo!("audio-csnd")
    }
    pub fn set_cnt(&mut self, channel: usize, value: u16) {
        todo!("audio-csnd")
    }
    pub fn set_timer(&mut self, channel: usize, value: u16) {
        todo!("audio-csnd")
    }
    pub fn set_volume(&mut self, channel: usize, left: u16, right: u16) {
        todo!("audio-csnd")
    }
    pub fn set_capture_volume(&mut self, channel: usize, left: u16, right: u16) {
        todo!("audio-csnd")
    }
    pub fn set_start(&mut self, channel: usize, address: PAddr) {
        todo!("audio-csnd")
    }
    pub fn set_size(&mut self, channel: usize, size: u32) {
        todo!("audio-csnd")
    }
    pub fn set_loop(&mut self, channel: usize, address: PAddr) {
        todo!("audio-csnd")
    }
    /// The state, or that at the loop point.
    pub fn adpcm(&self, channel: usize, at_loop: bool) -> u32 {
        todo!("audio-csnd")
    }
    pub fn set_adpcm(&mut self, channel: usize, at_loop: bool, value: u32) {
        todo!("audio-csnd")
    }
    pub fn capture_cnt(&self, unit: usize) -> u16 {
        todo!("audio-csnd")
    }
    pub fn set_capture_cnt(&mut self, unit: usize, value: u16) {
        todo!("audio-csnd")
    }
    pub fn set_capture_timer(&mut self, unit: usize, value: u16) {
        todo!("audio-csnd")
    }
    pub fn set_capture_address(&mut self, unit: usize, address: PAddr, size: u32) {
        todo!("audio-csnd")
    }
    pub fn set_master_volume(&mut self, value: u16) {
        todo!("audio-csnd")
    }
    pub fn channel_mask(&self) -> u32 {
        todo!("audio-csnd")
    }
    pub fn set_channel_mask(&mut self, value: u32) {
        todo!("audio-csnd")
    }
    pub fn set_capture_mask(&mut self, value: u8) {
        todo!("audio-csnd")
    }
    pub fn is_busy(&self) -> bool {
        todo!("audio-csnd")
    }
    pub fn render(&mut self, memory: &GuestMemory, out: &mut [[i16; 2]]) {
        todo!("audio-csnd")
    }
}
impl State for Csnd {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("audio-csnd")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("audio-csnd")
    }
}
