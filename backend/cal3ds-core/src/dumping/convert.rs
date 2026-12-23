// SPDX-License-Identifier: GPL-3.0-or-later
//! What FFmpeg does by itself and the encoders of Android do not: an even frame rate, YUV pictures, and resampling.

use super::FRAME_RATE;
use cal3ds_api::dsp::SAMPLE_RATE;
use cal3ds_api::gpu::FRAME_TICKS;
use cal3ds_kernel::timing::CLOCK_HZ;
use std::f64::consts::PI;

/// The frame of the video that the console's frame `index` is first shown in. It is shown until the next one's, so some
/// are shown twice. The same as the filter `fps` of FFmpeg.
pub fn video_frame(index: u64) -> u64 {
    (2 * index * FRAME_TICKS * FRAME_RATE as u64 + CLOCK_HZ) / (2 * CLOCK_HZ)
}

/// Where the encoder wants the planes, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Planes {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    /// Rows from the first plane to the second.
    pub rows: usize,
    /// Cb and Cr by turns (NV12), instead of a plane each (I420).
    pub interleaved: bool,
}

impl Planes {
    pub fn len(&self) -> usize {
        let chroma_rows = if self.interleaved { self.height / 2 } else { self.rows.div_ceil(2) };
        self.stride * (self.rows + chroma_rows)
    }

    /// From RGBA of `source_width`, which may be a column wider than the video. BT.601 with a limited range, as `swscale`.
    pub fn fill(&self, rgba: &[u8], source_width: usize, out: &mut [u8]) {
        let row = |y: usize| &rgba[y * source_width * 4..][..self.width * 4];
        let (luma, chroma) = out.split_at_mut(self.stride * self.rows);
        for y in 0..self.height {
            for (pixel, out) in row(y).chunks_exact(4).zip(&mut luma[y * self.stride..]) {
                let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(i32::from);
                *out = (((16829 * r + 33039 * g + 6416 * b + (1 << 15)) >> 16) + 16) as u8;
            }
        }
        let second_plane = self.stride / 2 * self.rows.div_ceil(2);
        for y in 0..self.height / 2 {
            let pairs = row(2 * y).chunks_exact(8).zip(row(2 * y + 1).chunks_exact(8));
            for (x, (upper, lower)) in pairs.enumerate() {
                // Sums of four pixels, hence the shift by two more
                let [r, g, b] = [0, 1, 2].map(|c| [upper[c], upper[c + 4], lower[c], lower[c + 4]].map(i32::from));
                let [r, g, b] = [r, g, b].map(|c| c.iter().sum::<i32>());
                let cb = (((-9714 * r - 19070 * g + 28784 * b + (1 << 17)) >> 18) + 128) as u8;
                let cr = (((28784 * r - 24103 * g - 4681 * b + (1 << 17)) >> 18) + 128) as u8;
                if self.interleaved {
                    chroma[y * self.stride + 2 * x..][..2].copy_from_slice(&[cb, cr]);
                } else {
                    let at = y * (self.stride / 2) + x;
                    (chroma[at], chroma[second_plane + at]) = (cb, cr);
                }
            }
        }
    }
}

/// Rate of the sound in the file. AAC and Opus both have it.
pub const OUTPUT_RATE: u32 = 48000;
const TAPS: usize = 32;
/// 32728 / 48000 in lowest terms: so many steps of 1/`PHASES` input samples from one output sample to the next.
const STEP: usize = SAMPLE_RATE as usize / 8;
const PHASES: usize = OUTPUT_RATE as usize / 8;

/// From the rate of the console to [`OUTPUT_RATE`], with a windowed sinc. The sound is neither delayed nor cut.
pub struct Resampler {
    /// A filter for each place that an output sample can have between two input samples.
    filters: Vec<[f32; TAPS]>,
    /// Input that is still needed, the oldest first.
    input: Vec<[i16; 2]>,
    /// Of the next output sample, behind the start of `input`.
    phase: usize,
    taken: u64,
    made: u64,
}

impl Resampler {
    pub fn new() -> Self {
        const HALF: f64 = (TAPS / 2) as f64;
        let filter = |phase: usize| {
            let weights: [f64; TAPS] = std::array::from_fn(|tap| {
                let x = tap as f64 - (HALF - 1.0) - phase as f64 / PHASES as f64;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) };
                let blackman = 0.42 + 0.5 * (PI * x / HALF).cos() + 0.08 * (2.0 * PI * x / HALF).cos();
                sinc * blackman
            });
            let total: f64 = weights.iter().sum();
            weights.map(|weight| (weight / total) as f32)
        };
        let filters = (0..PHASES).map(filter).collect();
        // Silence before the first sample, for the first half of its filter
        Self { filters, input: vec![[0; 2]; TAPS / 2 - 1], phase: 0, taken: 0, made: 0 }
    }

    pub fn process(&mut self, samples: &[[i16; 2]]) -> Vec<[i16; 2]> {
        self.taken += samples.len() as u64;
        self.input.extend_from_slice(samples);
        let mut out = Vec::with_capacity(samples.len() * PHASES / STEP + 1);
        while let Some(input) = self.input.get(self.phase / PHASES..).and_then(|rest| rest.first_chunk::<TAPS>()) {
            let filter = &self.filters[self.phase % PHASES];
            out.push([0, 1].map(|channel| {
                let sum: f32 = input.iter().zip(filter).map(|(sample, weight)| sample[channel] as f32 * weight).sum();
                sum.round() as i16
            }));
            self.phase += STEP;
        }
        self.input.drain(..(self.phase / PHASES).min(self.input.len()));
        self.phase %= PHASES;
        self.made += out.len() as u64;
        out
    }

    /// The rest, for which there is no more input to wait for.
    pub fn flush(&mut self) -> Vec<[i16; 2]> {
        let total = (self.taken * PHASES as u64).div_ceil(STEP as u64);
        let missing = (total - self.made) as usize;
        let mut rest = self.process(&[[0; 2]; TAPS / 2]);
        rest.truncate(missing);
        rest
    }
}
