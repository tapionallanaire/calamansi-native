// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `applets-misc-dumping`: Video and audio dumping.
//!
//! Records picture and sound with FFmpeg, opened at runtime. Frames come from `GpuPort::screenshot`, sound from the
//! DSP output.

use cal3ds_api::gpu::Screenshot;
use cal3ds_api::settings::VideoEncoderSettings;
use std::path::Path;

pub struct Dumper {
    _private: (),
}

impl Dumper {
    /// Encoders FFmpeg has: name and description.
    pub fn encoders(audio: bool) -> Vec<(String, String)> {
        todo!("applets-misc-dumping")
    }
    pub fn start(path: &Path, settings: &VideoEncoderSettings, width: u32, height: u32) -> Result<Self, String> {
        todo!("applets-misc-dumping")
    }
    pub fn video(&mut self, frame: Screenshot) {
        todo!("applets-misc-dumping")
    }
    /// Stereo samples at 32728 Hz.
    pub fn audio(&mut self, samples: &[[i16; 2]]) {
        todo!("applets-misc-dumping")
    }
    /// Writes the rest and closes the file.
    pub fn finish(self) {
        todo!("applets-misc-dumping")
    }
}
