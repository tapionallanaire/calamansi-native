// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-core`: DSP HLE state machine, pipes, final mixer, delay effect and AAC binary pipe.
//!
//! The AAC decoder behind the binary pipe. symphonia decodes; faad2's source is the reference for the
//! replies that games see.

use cal3ds_mem::GuestMemory;

pub struct AacDecoder {
    _private: (),
}
impl AacDecoder {
    pub fn new() -> Self {
        todo!("audio-dsp-hle-core")
    }
    pub fn reset(&mut self) {
        todo!("audio-dsp-hle-core")
    }
    /// Request and reply are 32-byte messages of the pipe. Samples go to guest memory.
    pub fn request(&mut self, memory: &GuestMemory, request: &[u8; 32]) -> [u8; 32] {
        todo!("audio-dsp-hle-core")
    }
}
