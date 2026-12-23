// SPDX-License-Identifier: GPL-3.0-or-later
//! Sound: the DSP in two versions (HLE, and LLE on a Teak interpreter), CSND, and the output stream.
//!
//! `teak_bus` is a contract of wave 0; the other modules belong to units.
#![cfg_attr(not(target_os = "android"), allow(unused_variables, dead_code))] // What only the handheld uses.

pub mod aac;
pub mod codec;
pub mod csnd;
pub mod dsp_hle;
pub mod dsp_lle;
pub mod dsp_memory;
pub mod mixers;
pub mod output;
pub mod source;
pub mod teak;
pub mod teak_bus;

use cal3ds_api::Settings;
use cal3ds_api::dsp::DspPort;
use cal3ds_api::pacing::Pacing;
use cal3ds_api::settings::AudioEmulation;
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

/// The DSP the settings ask for.
pub fn open(memory: Arc<GuestMemory>, settings: &Settings, pacing: Arc<Pacing>) -> Box<dyn DspPort> {
    let output = output::Output::new(settings, pacing);
    let mut dsp: Box<dyn DspPort> = match settings.audio_emulation {
        AudioEmulation::Hle => Box::new(dsp_hle::DspHle::new(memory, output)),
        kind => Box::new(dsp_lle::DspLle::new(memory, output, kind == AudioEmulation::LleMultithreaded)),
    };
    dsp.apply_settings(settings);
    dsp
}
