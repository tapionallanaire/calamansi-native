// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/hle/{mixers,effects}.{h,cpp}. Copyright Citra / Azahar Emulator Project
// contributors.
//! Unit `audio-dsp-hle-core`: DSP HLE state machine, pipes, final mixer, delay effect and AAC binary pipe.
//!
//! Aux busses, delay effect and the mix down to stereo.
//!
//! What reverb, compressor and limiter do is not known, so the sound goes past them, as in the C++.

mod delay;
#[cfg(test)]
mod tests;

use crate::dsp_memory::{DspConfig, MixBuffers, Word, dsp_dirty as dirty};
use crate::source::QuadFrame;
use cal3ds_api::dsp::{SAMPLES_PER_FRAME, StereoFrame};
use cal3ds_api::{State, StateError, StateReader, StateWriter};
use delay::Delay;

const SILENCE: StereoFrame = [[0; 2]; SAMPLES_PER_FRAME];
/// Samples over which an auxiliary bus goes silent and comes back.
const AUX_RAMP: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum OutputFormat {
    Mono,
    Stereo,
    /// Played as stereo. How the firmware does it is not known.
    Surround,
}
impl OutputFormat {
    fn from_raw(value: u16) -> Option<Self> {
        [Self::Mono, Self::Stereo, Self::Surround].get(usize::from(value)).copied()
    }
}

#[derive(Clone)]
struct Mixing {
    /// Of the mix without effects, which is the master volume according to symbols of Fire Emblem Fates, and of what
    /// comes back from the two busses.
    volumes: [f32; 3],
    /// The bus goes by way of the application, which gets a frame and gives it back a frame later.
    aux_enabled: [bool; 2],
    mixes: [QuadFrame; 3],
    /// Of `mixes[1..]`.
    delays: [Option<Delay>; 2],
    format: OutputFormat,
}
impl Default for Mixing {
    fn default() -> Self {
        Self {
            volumes: [0.0; 3],
            aux_enabled: [false; 2],
            mixes: [[[0; 4]; SAMPLES_PER_FRAME]; 3],
            delays: [None, None],
            format: OutputFormat::Stereo,
        }
    }
}

pub struct Mixers {
    now: Mixing,
    frame: StereoFrame,
    /// Both as they were when the DSP went to sleep.
    asleep: Option<Box<(Mixing, StereoFrame)>>,
    /// The bus was silent in the last frame, because that was mixed ahead of the application. Not part of a state: it
    /// lasts for a hold-up.
    aux_silent: [bool; 2],
}

impl Mixers {
    pub fn new() -> Self {
        Self { now: Mixing::default(), frame: SILENCE, asleep: None, aux_silent: [false; 2] }
    }
    pub fn reset(&mut self) {
        self.now = Mixing::default();
        self.frame = SILENCE;
    }
    pub fn sleep(&mut self) {
        self.asleep = Some(Box::new((self.now.clone(), self.frame)));
    }
    /// Goes back to what [`Self::sleep`] kept, or to the state after a reset if there was no sleep.
    pub fn wake(&mut self) {
        (self.now, self.frame) = self.asleep.take().map_or((Mixing::default(), SILENCE), |kept| *kept);
    }

    /// Reads `config`, clears its dirty bits, and makes a frame. `sent` is what the application gives back in the aux
    /// busses. `returned` is what it gets, and only changes for the busses of [`Self::aux_enabled`].
    pub fn tick(
        &mut self,
        config: &mut DspConfig,
        sent: &MixBuffers,
        returned: &mut MixBuffers,
        input: &[QuadFrame; 3],
    ) {
        self.take_config(config);
        self.now.mixes[0] = input[0];
        for bus in 0..2 {
            let (mix, input) = (&mut self.now.mixes[bus + 1], &input[bus + 1]);
            let was_silent = std::mem::take(&mut self.aux_silent[bus]);
            if !self.now.aux_enabled[bus] {
                *mix = *input;
                continue;
            }
            // The application has the samples of a channel together.
            for channel in 0..4 {
                for (n, sample) in mix.iter_mut().enumerate() {
                    sample[channel] = sent[bus][channel][n].get() as i32;
                    returned[bus][channel][n] = Word::new(input[n][channel] as u32);
                }
            }
            if was_silent {
                // Back from frames mixed ahead of the application
                for (n, sample) in mix[..AUX_RAMP].iter_mut().enumerate() {
                    *sample = sample.map(|s| weighted(s, n));
                }
            }
        }
        self.mix();
    }
    /// As [`Self::tick`], without a frame, because the device has more than enough waiting.
    pub fn tick_without_frame(&mut self, config: &mut DspConfig) {
        self.take_config(config);
    }
    /// Mixes a frame the application was not asked for yet, see `Source::tick_ahead`. A bus that goes by way of the
    /// application is silent for it: the application had nothing to send back.
    pub fn tick_ahead(&mut self, input: &[QuadFrame; 3]) {
        self.now.mixes[0] = input[0];
        for bus in 0..2 {
            let mix = &mut self.now.mixes[bus + 1];
            if !self.now.aux_enabled[bus] {
                *mix = input[bus + 1];
                continue;
            }
            // Down from where the last frame ended, rather than at once
            let last = mix[SAMPLES_PER_FRAME - 1];
            *mix = [[0; 4]; SAMPLES_PER_FRAME];
            if !std::mem::replace(&mut self.aux_silent[bus], true) {
                for (n, sample) in mix[..AUX_RAMP].iter_mut().enumerate() {
                    *sample = last.map(|s| weighted(s, AUX_RAMP - n));
                }
            }
        }
        self.mix();
    }
    pub fn output(&self) -> &StereoFrame {
        &self.frame
    }
    /// The busses that go by way of the application.
    pub fn aux_enabled(&self) -> [bool; 2] {
        self.now.aux_enabled
    }

    fn take_config(&mut self, config: &mut DspConfig) {
        let flags = std::mem::take(&mut config.dirty).get();
        if flags == 0 {
            return;
        }
        let is_dirty = |bit: u32| flags & bit != 0;
        let now = &mut self.now;
        for bus in 0..2 {
            if is_dirty(dirty::AUX_BUS_ENABLE << bus) {
                let enabled = config.aux_bus_enable[bus] != 0;
                if std::mem::replace(&mut now.aux_enabled[bus], enabled) != enabled {
                    let goes = if enabled { "goes" } else { "no longer goes" };
                    log::info!("auxiliary bus {bus} {goes} by way of the application");
                }
            }
            if is_dirty(dirty::AUX_RETURN_VOLUME << bus) {
                now.volumes[bus + 1] = config.aux_return_volume[bus].float();
            }
            if is_dirty(dirty::DELAY << bus) {
                delay::configure(&mut now.delays[bus], &mut config.delay[bus], bus);
            }
            if is_dirty(dirty::REVERB << bus) {
                log::debug!("reverb {bus} is not implemented: {:04x?}", config.reverb[bus]);
            }
        }
        if is_dirty(dirty::MASTER_VOLUME) {
            now.volumes[0] = config.master_volume.float();
        }
        if is_dirty(dirty::OUTPUT_FORMAT) {
            // The C++ ends the program at a format that does not exist.
            now.format = OutputFormat::from_raw(config.output_format).unwrap_or_else(|| {
                log::error!("unknown output format {}", config.output_format);
                OutputFormat::Stereo
            });
        }
        // Headphones change the coefficients of surround sound, which is not implemented.
        const KNOWN: u32 = (3 * (dirty::AUX_BUS_ENABLE | dirty::AUX_RETURN_VOLUME | dirty::DELAY | dirty::REVERB))
            | dirty::MASTER_VOLUME
            | dirty::OUTPUT_FORMAT
            | dirty::HEADPHONES_CONNECTED;
        if flags & !KNOWN != 0 {
            log::debug!("mixer settings that do nothing: {:#010X}", flags & !KNOWN);
        }
    }

    fn mix(&mut self) {
        let Mixing { volumes, mixes, delays, format, .. } = &mut self.now;
        for (delay, mix) in delays.iter_mut().zip(&mut mixes[1..]) {
            if let Some(delay) = delay {
                delay.process(mix);
            }
        }
        self.frame = SILENCE;
        for (&volume, mix) in volumes.iter().zip(&*mixes) {
            // Most games have no effects.
            if volume == 0.0 {
                continue;
            }
            // Clipped twice: each mix, and each sum.
            for (out, sample) in self.frame.iter_mut().zip(mix) {
                let [a, b, c, d] = sample.map(|s| volume * s as f32);
                let new = match format {
                    OutputFormat::Mono => [(a + b + c + d) / 2.0; 2],
                    OutputFormat::Stereo | OutputFormat::Surround => [a + c, b + d],
                };
                *out = [out[0].saturating_add(new[0] as i16), out[1].saturating_add(new[1] as i16)];
            }
        }
    }
}

/// `sample` times `weight` out of [`AUX_RAMP`], rounded towards 0.
fn weighted(sample: i32, weight: usize) -> i32 {
    (i64::from(sample) * weight as i64 / AUX_RAMP as i64) as i32
}

impl State for Mixing {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.pod(&self.volumes);
        self.aux_enabled.iter().for_each(|&enabled| w.flag(enabled));
        w.pod(&self.mixes);
        w.pod(&(self.format as u16));
        for delay in &self.delays {
            w.flag(delay.is_some());
            if let Some(delay) = delay {
                delay.save(w);
            }
        }
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.volumes = r.pod()?;
        self.aux_enabled = [r.flag()?, r.flag()?];
        self.mixes = r.pod()?;
        self.format = OutputFormat::from_raw(r.pod()?).ok_or(StateError::Invalid("unknown output format"))?;
        for delay in &mut self.delays {
            *delay = if r.flag()? { Some(Delay::load(r)?) } else { None };
        }
        Ok(())
    }
}
impl State for Mixers {
    fn save(&self, w: &mut StateWriter<'_>) {
        w.section(*b"DSPm", 1, |w| {
            self.now.save(w);
            w.pod(&self.frame);
            w.flag(self.asleep.is_some());
            if let Some((mixing, frame)) = self.asleep.as_deref() {
                mixing.save(w);
                w.pod(frame);
            }
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        r.section(*b"DSPm", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            self.now.load(r)?;
            self.frame = r.pod()?;
            self.asleep = None;
            if r.flag()? {
                let mut mixing = Mixing::default();
                mixing.load(r)?;
                self.asleep = Some(Box::new((mixing, r.pod()?)));
            }
            self.aux_silent = [false; 2];
            Ok(())
        })
    }
}
