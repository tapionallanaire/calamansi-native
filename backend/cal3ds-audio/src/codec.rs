// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/codec.{h,cpp} and interpolate.{h,cpp}. Copyright 2016 Citra Emulator Project.
//! Unit `audio-dsp-hle-voices`: DSP HLE shared memory layout, codecs, interpolation, filters and the 24 sources.
//!
//! ADPCM, PCM8 and PCM16 to stereo samples, and rate conversion.
//!
//! Decoders return fewer samples than asked for if `data` ends first.

use bytemuck::{Pod, Zeroable};
use std::collections::VecDeque;

pub type Samples = VecDeque<[i16; 2]>;

const ADPCM_FRAME_BYTES: usize = 8;
const ADPCM_FRAME_SAMPLES: usize = 14;

/// Bytes that `samples` mono ADPCM samples take up.
pub fn adpcm_bytes(samples: usize) -> usize {
    let samples = samples.next_multiple_of(2);
    let rest = samples % ADPCM_FRAME_SAMPLES;
    samples / ADPCM_FRAME_SAMPLES * ADPCM_FRAME_BYTES + if rest == 0 { 0 } else { 1 + rest / 2 }
}

/// GC-ADPCM with scale factor and variable coefficients. Frames are 8 bytes long with 14 samples each.
///
/// `coefficients` have 11 fractional bits. `state` is y[n-1] and y[n-2] of the buffer before. An odd number of
/// `samples` is rounded up: the last byte is always decoded whole.
pub fn decode_adpcm(data: &[u8], samples: usize, coefficients: &[i16; 16], state: &mut [i16; 2]) -> Samples {
    let samples = samples.next_multiple_of(2);
    let mut out = Samples::with_capacity(samples.min(data.len() * 2));
    let [mut yn1, mut yn2] = state.map(i32::from);
    'frames: for frame in data.chunks(ADPCM_FRAME_BYTES) {
        let scale = 1 << (frame[0] & 0xF);
        let predictor = (frame[0] >> 4 & 7) as usize;
        let [c1, c2] = [coefficients[predictor * 2], coefficients[predictor * 2 + 1]].map(i32::from);
        for &byte in &frame[1..] {
            if out.len() >= samples {
                break 'frames;
            }
            for nibble in [byte as i8 >> 4, (byte << 4) as i8 >> 4] {
                // Everything in 11-bit fixed point: y[n] = x[n] + 0.5 + c1 * y[n-1] + c2 * y[n-2].
                // Wild coefficients overflow, and the C++ wraps there in practice.
                let x = (i32::from(nibble) * scale) << 11;
                let sum = (x + 0x400).wrapping_add(c1 * yn1).wrapping_add(c2 * yn2) >> 11;
                yn2 = yn1;
                yn1 = sum.clamp(-32768, 32767);
                out.push_back([yn1 as i16; 2]);
            }
        }
    }
    *state = [yn1 as i16, yn2 as i16];
    out
}

pub fn decode_pcm8(data: &[u8], channels: usize, samples: usize) -> Samples {
    let sample = |byte: u8| i16::from_le_bytes([0, byte]);
    if channels == 2 {
        data.as_chunks().0.iter().take(samples).map(|&[left, right]| [sample(left), sample(right)]).collect()
    } else {
        data.iter().take(samples).map(|&s| [sample(s); 2]).collect()
    }
}

pub fn decode_pcm16(data: &[u8], channels: usize, samples: usize) -> Samples {
    if channels == 2 {
        let stereo = |&[a, b, c, d]: &[u8; 4]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])];
        data.as_chunks().0.iter().take(samples).map(stereo).collect()
    } else {
        data.as_chunks().0.iter().take(samples).map(|&sample| [i16::from_le_bytes(sample); 2]).collect()
    }
}

/// Fractional bits of positions. (This is not verified. The C++ chose it for minimal error.)
const FRACTION_BITS: u32 = 24;
const FRACTION_MASK: u64 = (1 << FRACTION_BITS) - 1;

/// Steps over the input at a rate, across buffers. The output is two samples late.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Interpolator {
    /// The last two samples taken from the input, the older one first.
    pub previous: [[i16; 2]; 2],
    /// 40.24 fixed point, from the first of `previous`.
    pub position: u64,
}
impl Interpolator {
    /// Fills `out` from `filled` on, as far as `input` lasts, and removes from `input` what is used up.
    ///
    /// `rate` is above 0: over 1 leaves samples out, under 1 stretches. Without `linear` a sample is held until the
    /// next one. Some values are off by one from the firmware's.
    pub fn run(&mut self, input: &mut Samples, rate: f32, linear: bool, out: &mut [[i16; 2]], filled: &mut usize) {
        debug_assert!(rate > 0.0);
        if input.is_empty() {
            return;
        }
        let step = Self::step(rate);
        let samples = input.make_contiguous();
        let previous = self.previous;
        let at = |index: usize| if index < 2 { previous[index] } else { samples[index - 2] };

        let mut index = 0;
        while *filled < out.len() {
            index = (self.position >> FRACTION_BITS) as usize;
            if index >= samples.len() {
                index = samples.len();
                break;
            }
            let from = at(index);
            out[*filled] = if linear {
                let (to, fraction) = (at(index + 1), (self.position & FRACTION_MASK) as i64);
                std::array::from_fn(|channel| {
                    // The subtraction saturates. (Verified by black-box fuzzing of the firmware.)
                    let delta = i64::from(to[channel].saturating_sub(from[channel]));
                    // The shift rounds down, also for a falling signal.
                    (i64::from(from[channel]) + ((fraction * delta) >> FRACTION_BITS)) as i16
                })
            } else {
                from
            };
            *filled += 1;
            // Saturates only at rates that no sound has.
            self.position = self.position.saturating_add(step);
        }
        self.previous = [at(index), at(index + 1)];
        self.position -= (index as u64) << FRACTION_BITS;
        input.drain(..index);
    }

    /// How many samples of its input a run for `outputs` samples looks at, at most.
    pub fn reach(&self, rate: f32, outputs: usize) -> usize {
        let end = self.position.saturating_add(Self::step(rate).saturating_mul(outputs as u64));
        (end >> FRACTION_BITS) as usize + 1
    }

    fn step(rate: f32) -> u64 {
        (rate * (1 << FRACTION_BITS) as f32) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_with_no_prediction_is_the_scaled_nibbles() {
        // Scale 1 << 4, and a second frame that is cut short.
        let data = [0x04, 0x12, 0x7F, 0x80, 0, 0, 0, 0, 0x00, 0x3D];
        let mut state = [5, 6];
        let out = decode_adpcm(&data, 16, &[0; 16], &mut state);
        assert_eq!(
            out.iter().map(|s| s[0]).collect::<Vec<_>>(),
            [16, 32, 112, -16, -128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, -3]
        );
        assert!(out.iter().all(|s| s[0] == s[1]));
        assert_eq!(state, [-3, 3]);
    }

    #[test]
    fn adpcm_predicts_from_the_buffer_before() {
        // Predictor 1: y[n] = x[n] + 1.0 * y[n-1] - 0.5 * y[n-2], rounded.
        let mut coefficients = [0; 16];
        coefficients[2] = 0x800;
        coefficients[3] = -0x400;
        let mut state = [100, 40];
        let out = decode_adpcm(&[0x10, 0x10], 2, &coefficients, &mut state);
        assert_eq!(out, [[81, 81], [31, 31]]);
        assert_eq!(state, [31, 81]);
    }

    #[test]
    fn an_odd_number_of_adpcm_samples_is_rounded_up() {
        let mut state = [0, 0];
        let out = decode_adpcm(&[0x00, 0x12, 0x34, 0x56], 3, &[0; 16], &mut state);
        assert_eq!(out, [[1, 1], [2, 2], [3, 3], [4, 4]]);
        assert_eq!(state, [4, 3], "the sample too many is part of the history");
        for (samples, bytes) in [(0, 0), (1, 2), (2, 2), (13, 8), (14, 8), (15, 10), (28, 16)] {
            assert_eq!(adpcm_bytes(samples), bytes);
            let data = vec![0; bytes];
            assert_eq!(decode_adpcm(&data, samples, &[0; 16], &mut [0; 2]).len(), samples.next_multiple_of(2));
        }
    }

    #[test]
    fn adpcm_overflow_wraps() {
        // -32768 * -32768 twice is 1 << 31.
        let out = decode_adpcm(&[0x00, 0x00], 1, &[-32768; 16], &mut [-32768, -32768]);
        assert_eq!(out[0], [-32768; 2]);
    }

    #[test]
    fn pcm_keeps_its_channels() {
        let data = [0x01, 0x80, 0xFF, 0x7F, 0x55];
        assert_eq!(decode_pcm8(&data, 1, 3), [[0x100; 2], [-0x8000; 2], [-0x100; 2]]);
        assert_eq!(decode_pcm8(&data, 2, 9), [[0x100, -0x8000], [-0x100, 0x7F00]]);
        assert_eq!(decode_pcm16(&data, 1, 9), [[-0x7FFF; 2], [0x7FFF; 2]]);
        assert_eq!(decode_pcm16(&data, 2, 9), [[-0x7FFF, 0x7FFF]]);
    }

    #[test]
    fn known_steps_at_half_rate() {
        for (linear, want) in [(true, [0, 0, 0, 5, 10, 2, -5, -20]), (false, [0, 0, 0, 0, 10, 10, -5, -5])] {
            let mut interpolator = Interpolator::default();
            let mut input = Samples::from([[10, 0], [-5, 0], [-35, 0], [7, 0]]);
            let (mut out, mut filled) = ([[0; 2]; 8], 0);
            interpolator.run(&mut input, 0.5, linear, &mut out, &mut filled);
            assert_eq!((out.map(|s| s[0]), filled), (want, 8));
            // The last output was made from x[3], so that one and x[4] stay behind.
            assert_eq!(interpolator, Interpolator { previous: [[-5, 0], [-35, 0]], position: 1 << 24 });
            assert_eq!(input, [[7, 0]]);
        }
    }

    #[test]
    fn a_jump_over_the_range_saturates() {
        let mut interpolator = Interpolator { previous: [[-30000, 30000], [30000, -30000]], position: 1 << 23 };
        let (mut out, mut filled) = ([[0; 2]; 1], 0);
        interpolator.run(&mut Samples::from([[0; 2]]), 1.0, true, &mut out, &mut filled);
        assert_eq!(out[0], [-30000 + 16383, 30000 - 16384]);
    }

    #[test]
    fn falling_signals_round_as_the_unsigned_division_of_the_cpp_does() {
        for (from, to, fraction) in [(0i16, -1i16, 1u64), (5, -900, 0xABCDEF), (-3, -4, 0xFFFFFF), (-7, 90, 0x123456)] {
            let mut interpolator = Interpolator { previous: [[from; 2], [to; 2]], position: fraction };
            let (mut out, mut filled) = ([[0; 2]; 1], 0);
            interpolator.run(&mut Samples::from([[0; 2]]), 1.0, true, &mut out, &mut filled);
            let delta = i64::from(to) - i64::from(from);
            let product = fraction.wrapping_mul(delta as u64) / (1 << 24);
            assert_eq!(out[0][0], (from as u64).wrapping_add(product) as i16);
        }
    }

    #[test]
    fn a_stream_in_pieces_sounds_like_the_whole() {
        let sound: Vec<[i16; 2]> = (0..4000i32).map(|n| [(n * 7919) as i16, (n * n) as i16]).collect();
        for rate in [0.01, 0.37, 1.0, 1.7, 3.0, 45.5] {
            let step = (rate * 16777216.0) as u64;
            // x[n] with the two samples of silence that come first.
            let x = |n: usize| if n < 2 { [0; 2] } else { sound[n - 2] };
            let mut interpolator = Interpolator::default();
            let (mut out, mut filled) = (vec![[0; 2]; 5000], 0);
            let (mut rest, mut size) = (&sound[..], 1);
            while !rest.is_empty() {
                let (piece, later) = rest.split_at(size.min(rest.len()));
                let mut input = piece.iter().copied().collect();
                let end = out.len().min(filled + 160);
                while !Samples::is_empty(&input) && filled < out.len() {
                    interpolator.run(&mut input, rate, true, &mut out[..end.max(filled + 1)], &mut filled);
                }
                (rest, size) = (later, size * 5 % 97 + 1);
            }
            assert!(filled > 80);
            for (n, out) in out[..filled].iter().enumerate() {
                let position = n as u64 * step;
                let (index, fraction) = ((position >> 24) as usize, (position & 0xFFFFFF) as f64 / 16777216.0);
                for channel in 0..2 {
                    let (from, to) = (f64::from(x(index)[channel]), f64::from(x(index + 1)[channel]));
                    let want = from + (fraction * (to - from).clamp(-32768.0, 32767.0)).floor();
                    assert_eq!(f64::from(out[channel]), want, "rate {rate} sample {n}");
                }
            }
        }
    }

    #[test]
    fn absurd_rates_use_up_the_input() {
        let mut interpolator = Interpolator::default();
        let (mut out, mut filled) = ([[9; 2]; 4], 0);
        for _ in 0..3 {
            let mut input = Samples::from([[1; 2]; 5]);
            interpolator.run(&mut input, f32::INFINITY, true, &mut out, &mut filled);
            assert!(input.is_empty());
        }
        assert_eq!(filled, 1);
        assert_eq!(interpolator.reach(1.0, 0), (interpolator.position >> 24) as usize + 1);
    }
}
