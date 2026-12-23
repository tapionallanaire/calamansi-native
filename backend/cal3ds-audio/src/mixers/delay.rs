// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/effects.{h,cpp}. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-hle-core`: the delay effect of an auxiliary bus.

use crate::dsp_memory::DelayConfig;
use crate::source::QuadFrame;
use cal3ds_api::dsp::{SAMPLE_RATE, SAMPLES_PER_FRAME};
use cal3ds_api::{StateError, StateReader, StateWriter};

/// 4 seconds, so that garbage does not take up all memory. It is not known whether the hardware has a limit.
const MOST_SAMPLES: usize = 4 * SAMPLE_RATE as usize;

/// An echo with feedback `g`, and a low-pass filter `b` in the way of it:
///
/// `y[n] = b y[n-1] + a v[n-N]`, and `v[n] = x[n] - g y[n]`.
///
/// This is `H(z) = a z^-N / (1 - b z^-1 + a g z^-N)` with one line of memory for `x` and `y`.
#[derive(Clone)]
pub struct Delay {
    g: f32,
    a: f32,
    b: f32,
    /// y[n-1]
    last: [f32; 4],
    /// The last N values of v, the oldest at `position`. Never empty. The memory that the application lends for this is
    /// not used.
    line: Vec<[f32; 4]>,
    position: usize,
}

/// Takes the settings if they are dirty. `None` is a delay that is off.
pub fn configure(delay: &mut Option<Delay>, config: &mut DelayConfig, bus: usize) {
    if std::mem::take(&mut config.dirty) == 0 {
        return;
    }
    let samples = usize::from(config.frame_count) * SAMPLES_PER_FRAME;
    // With no delay the DSP would read the sample it is about to write. What it does then is not known.
    if config.enable == 0 || samples == 0 {
        log::debug!("delay {bus} is off, enable {} and {samples} samples", config.enable);
        *delay = None;
        return;
    }
    if samples > MOST_SAMPLES {
        log::warn!("delay {bus} of {} frames is too long", config.frame_count);
    }
    let samples = samples.min(MOST_SAMPLES);
    // 7 fractional bits
    let [g, a, b] = [config.g, config.a, config.b].map(|value| f32::from(value) / 128.0);
    log::debug!("delay {bus} of {samples} samples, g {g}, a {a}, b {b}, outputs {:#X}", config.outputs);
    match delay {
        // The echo goes on.
        Some(delay) if delay.line.len() == samples => (delay.g, delay.a, delay.b) = (g, a, b),
        _ => *delay = Some(Delay { g, a, b, last: [0.0; 4], line: vec![[0.0; 4]; samples], position: 0 }),
    }
}

impl Delay {
    pub fn process(&mut self, frame: &mut QuadFrame) {
        for sample in frame {
            let delayed = &mut self.line[self.position];
            for channel in 0..4 {
                let y = self.b * self.last[channel] + self.a * delayed[channel];
                delayed[channel] = sample[channel] as f32 - self.g * y;
                self.last[channel] = y;
                // The most is the last float below 2^31.
                sample[channel] = y.clamp(-2147483648.0, 2147483520.0) as i32;
            }
            self.position += 1;
            if self.position == self.line.len() {
                self.position = 0;
            }
        }
    }

    pub fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&[self.g, self.a, self.b]);
        w.pod(&self.last);
        w.pod(&(self.position as u32));
        w.slice(&self.line);
    }
    pub fn load(r: &mut StateReader<'_>) -> Result<Self, StateError> {
        let [g, a, b] = r.pod()?;
        let last = r.pod()?;
        let position = r.pod::<u32>()? as usize;
        let line = r.vec()?;
        if position >= line.len() {
            return Err(StateError::Invalid("a delay is past its end"));
        }
        Ok(Self { g, a, b, last, line, position })
    }
}
