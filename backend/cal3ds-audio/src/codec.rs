// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-voices`: DSP HLE shared memory layout, codecs, interpolation, filters and the 24 sources.
//!
//! ADPCM, PCM8 and PCM16 to stereo samples, and rate conversion.

use std::collections::VecDeque;

pub type Samples = VecDeque<[i16; 2]>;

pub fn decode_adpcm(data: &[u8], samples: usize, coefficients: &[i16; 16], state: &mut [i16; 2]) -> Samples {
    todo!("audio-dsp-hle-voices")
}
pub fn decode_pcm8(data: &[u8], channels: usize, samples: usize) -> Samples {
    todo!("audio-dsp-hle-voices")
}
pub fn decode_pcm16(data: &[u8], channels: usize, samples: usize) -> Samples {
    todo!("audio-dsp-hle-voices")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interpolator {
    pub previous: [[i16; 2]; 2],
    /// 40.24 fixed point.
    pub position: u64,
}
impl Interpolator {
    /// Fills `out` from `filled` on, as far as `input` lasts.
    pub fn run(&mut self, input: &mut Samples, rate: f32, linear: bool, out: &mut [[i16; 2]], filled: &mut usize) {
        todo!("audio-dsp-hle-voices")
    }
}
