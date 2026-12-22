// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-lle`: DSP LLE backend and TeakLite peripherals (Teakra port, part 2).
//!
//! The DSP on the real firmware: peripherals of the Teak core (AHBM, APBP, BTDMP, DMA, ICU, timers) and
//! the pipes that the firmware keeps in shared memory. Private parts go into `dsp_lle/`.

use crate::output::Output;
use crate::teak::Teak;
use crate::teak_bus::{TeakBus, TeakInterrupts};
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, Record, StereoFrame};
use cal3ds_api::{Settings, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;
use std::sync::Arc;

pub struct DspLle {
    core: Teak,
    peripherals: Peripherals,
    output: Output,
}
struct Peripherals {
    memory: Arc<GuestMemory>,
}
impl DspLle {
    pub fn new(memory: Arc<GuestMemory>, output: Output, multithreaded: bool) -> Self {
        todo!("audio-dsp-lle")
    }
}
impl TeakBus for Peripherals {
    fn program_read(&self, address: u32) -> u16 {
        todo!("audio-dsp-lle")
    }
    fn program_write(&mut self, address: u32, value: u16) {
        todo!("audio-dsp-lle")
    }
    fn data_read(&mut self, address: u16) -> u16 {
        todo!("audio-dsp-lle")
    }
    fn data_write(&mut self, address: u16, value: u16) {
        todo!("audio-dsp-lle")
    }
    fn tick(&mut self) {
        todo!("audio-dsp-lle")
    }
    fn skip(&mut self, max: u64) -> u64 {
        todo!("audio-dsp-lle")
    }
    fn take_interrupts(&mut self) -> TeakInterrupts {
        todo!("audio-dsp-lle")
    }
}
impl DspPort for DspLle {
    fn load_component(&mut self, program: &[u8]) {
        todo!("audio-dsp-lle")
    }
    fn unload_component(&mut self) {
        todo!("audio-dsp-lle")
    }
    fn recv_ready(&self, register: u32) -> bool {
        todo!("audio-dsp-lle")
    }
    fn recv(&mut self, register: u32) -> u16 {
        todo!("audio-dsp-lle")
    }
    fn set_semaphore(&mut self, value: u16) {
        todo!("audio-dsp-lle")
    }
    fn pipe_read(&mut self, pipe: DspPipe, len: usize) -> Vec<u8> {
        todo!("audio-dsp-lle")
    }
    fn pipe_readable(&self, pipe: DspPipe) -> usize {
        todo!("audio-dsp-lle")
    }
    fn pipe_write(&mut self, pipe: DspPipe, data: &[u8]) {
        todo!("audio-dsp-lle")
    }
    fn tick(&mut self, frame_time_scale: f64) -> i64 {
        todo!("audio-dsp-lle")
    }
    fn take_events(&mut self, out: &mut Vec<DspEvent>) {
        todo!("audio-dsp-lle")
    }
    fn output_csnd_frame(&mut self, frame: &StereoFrame) {
        todo!("audio-dsp-lle")
    }
    fn set_run_ahead(&mut self, muted: bool, depth: u32) {
        todo!("audio-dsp-lle")
    }
    fn allow_mix_ahead(&mut self, allowed: bool) {
        todo!("audio-dsp-lle")
    }
    fn set_recording(&mut self, record: Option<Record>) {
        todo!("audio-dsp-lle")
    }
    fn apply_settings(&mut self, settings: &Settings) {
        todo!("audio-dsp-lle")
    }
}
impl State for DspLle {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("audio-dsp-lle")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("audio-dsp-lle")
    }
}
