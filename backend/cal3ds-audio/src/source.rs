// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-voices`: DSP HLE shared memory layout, codecs, interpolation, filters and the 24 sources.
//!
//! One of the 24 voices: buffer queue, decoding, filters, and gain into the three mixes.

use crate::dsp_memory::{SourceConfig, SourceStatus};
use cal3ds_api::{State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;

/// Four channels of one frame.
pub type QuadFrame = [[i32; 4]; 160];

/// What became of a voice that mixing ahead had to guess about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaitOutcome {
    #[default]
    None,
    WentOn,
    Ended,
}

pub struct Source {
    _private: (),
}
impl Source {
    pub fn new(index: usize) -> Self {
        todo!("audio-dsp-hle-voices")
    }
    pub fn reset(&mut self) {
        todo!("audio-dsp-hle-voices")
    }
    pub fn sleep(&mut self) {
        todo!("audio-dsp-hle-voices")
    }
    pub fn wake(&mut self) {
        todo!("audio-dsp-hle-voices")
    }
    /// Reads `config`, clears its dirty bits, and makes a frame.
    pub fn tick(&mut self, memory: &GuestMemory, config: &mut SourceConfig, coefficients: &[i16; 16]) -> SourceStatus {
        todo!("audio-dsp-hle-voices")
    }
    /// Takes the configuration but makes no frame, because one was mixed ahead.
    pub fn tick_without_frame(&mut self, config: &mut SourceConfig, coefficients: &[i16; 16]) -> SourceStatus {
        todo!("audio-dsp-hle-voices")
    }
    /// A frame with the configuration of the last one.
    pub fn tick_ahead(&mut self, memory: &GuestMemory) {
        todo!("audio-dsp-hle-voices")
    }
    pub fn mix_into(&mut self, mix: usize, out: &mut QuadFrame) {
        todo!("audio-dsp-hle-voices")
    }
    pub fn is_enabled(&self) -> bool {
        todo!("audio-dsp-hle-voices")
    }
    pub fn is_waiting(&self) -> bool {
        todo!("audio-dsp-hle-voices")
    }
    /// `None` if it is off or has more queued.
    pub fn frames_left(&self) -> Option<u32> {
        todo!("audio-dsp-hle-voices")
    }
    pub fn take_wait_outcome(&mut self) -> WaitOutcome {
        todo!("audio-dsp-hle-voices")
    }
}
impl State for Source {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("audio-dsp-hle-voices")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("audio-dsp-hle-voices")
    }
}
