// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-output`: Output stage: CSND mix, FIFO, OutputPacer, time stretch, host sinks and microphone inputs.
//!
//! From the DSP's frames to the speaker: CSND mix, FIFO, pacer, volume, time stretch, streams. Also the
//! microphone. Android uses AAudio; elsewhere the output is silent and only keeps time.

use cal3ds_api::Settings;
use cal3ds_api::dsp::StereoFrame;
use cal3ds_api::host::Host;
use cal3ds_api::pacing::Pacing;
use std::sync::Arc;

/// Makes one more frame on the audio thread when the emulation is late. `false` if it cannot now.
pub trait MixAhead: Send + Sync {
    fn mix_ahead(&self, out: &mut StereoFrame) -> bool;
}

pub struct Output {
    _private: (),
}
impl Output {
    pub fn new(settings: &Settings, pacing: Arc<Pacing>) -> Self {
        todo!("audio-output")
    }
    pub fn set_mix_ahead(&mut self, source: Option<Arc<dyn MixAhead>>) {
        todo!("audio-output")
    }
    /// Keeps the stream open if type and device stay the same.
    pub fn apply_settings(&mut self, settings: &Settings) {
        todo!("audio-output")
    }
    pub fn frame(&mut self, frame: &StereoFrame) {
        todo!("audio-output")
    }
    pub fn sample(&mut self, sample: [i16; 2]) {
        todo!("audio-output")
    }
    pub fn csnd_frame(&mut self, frame: &StereoFrame) {
        todo!("audio-output")
    }
    /// Frames mixed ahead that the DSP must leave out to be on time again.
    pub fn take_spare_frames(&mut self) -> u32 {
        todo!("audio-output")
    }
    pub fn set_run_ahead(&mut self, muted: bool, depth: u32) {
        todo!("audio-output")
    }
}
/// Names for the settings.
pub fn output_devices() -> Vec<String> {
    todo!("audio-output")
}
pub fn input_devices() -> Vec<String> {
    todo!("audio-output")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicFormat {
    pub signed: bool,
    /// 8 or 16.
    pub bits: u8,
    pub rate: u32,
}
/// What `mic:u` samples: the host's microphone, noise, or silence.
pub struct Microphone {
    _private: (),
}
impl Microphone {
    pub fn open(host: Arc<dyn Host>, settings: &Settings) -> Self {
        todo!("audio-output")
    }
    pub fn start(&mut self, format: MicFormat) {
        todo!("audio-output")
    }
    pub fn stop(&mut self) {
        todo!("audio-output")
    }
    pub fn is_sampling(&self) -> bool {
        todo!("audio-output")
    }
    pub fn set_rate(&mut self, rate: u32) {
        todo!("audio-output")
    }
    /// Samples since the last call, in the format asked for.
    pub fn read(&mut self) -> Vec<u8> {
        todo!("audio-output")
    }
}
