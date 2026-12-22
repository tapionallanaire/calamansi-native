// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-core`: DSP HLE state machine, pipes, final mixer, delay effect and AAC binary pipe.
//!
//! Aux busses, delay effect and the mix down to stereo.

use crate::dsp_memory::{DspConfig, MixBuffers};
use crate::source::QuadFrame;
use cal3ds_api::dsp::StereoFrame;
use cal3ds_api::{State, StateError, StateReader, StateWriter};

pub struct Mixers {
    _private: (),
}
impl Mixers {
    pub fn new() -> Self {
        todo!("audio-dsp-hle-core")
    }
    pub fn reset(&mut self) {
        todo!("audio-dsp-hle-core")
    }
    pub fn sleep(&mut self) {
        todo!("audio-dsp-hle-core")
    }
    pub fn wake(&mut self) {
        todo!("audio-dsp-hle-core")
    }
    /// `sent` is what the application gives back in the aux busses.
    pub fn tick(
        &mut self,
        config: &mut DspConfig,
        sent: &MixBuffers,
        returned: &mut MixBuffers,
        input: &[QuadFrame; 3],
    ) {
        todo!("audio-dsp-hle-core")
    }
    pub fn tick_without_frame(&mut self, config: &mut DspConfig) {
        todo!("audio-dsp-hle-core")
    }
    pub fn tick_ahead(&mut self, input: &[QuadFrame; 3]) {
        todo!("audio-dsp-hle-core")
    }
    pub fn output(&self) -> &StereoFrame {
        todo!("audio-dsp-hle-core")
    }
}
impl State for Mixers {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("audio-dsp-hle-core")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("audio-dsp-hle-core")
    }
}
