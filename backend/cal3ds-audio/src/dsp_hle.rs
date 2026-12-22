// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `audio-dsp-hle-core`: DSP HLE state machine, pipes, final mixer, delay effect and AAC binary pipe.
//!
//! The DSP firmware in Rust: state machine, pipes, and frames that the output asks for ahead of time.

use crate::output::{MixAhead, Output};
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, Record, StereoFrame};
use cal3ds_api::{Settings, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;
use parking_lot::Mutex;
use std::sync::Arc;

pub struct DspHle {
    inner: Arc<Mutex<Inner>>,
    output: Output,
}
/// Shared with the audio thread, which mixes ahead when the emulation is late. It uses `try_lock`.
struct Inner {
    memory: Arc<GuestMemory>,
}
impl DspHle {
    pub fn new(memory: Arc<GuestMemory>, output: Output) -> Self {
        todo!("audio-dsp-hle-core")
    }
}
impl MixAhead for Mutex<Inner> {
    fn mix_ahead(&self, out: &mut StereoFrame) -> bool {
        todo!("audio-dsp-hle-core")
    }
}
impl DspPort for DspHle {
    fn load_component(&mut self, program: &[u8]) {
        todo!("audio-dsp-hle-core")
    }
    fn unload_component(&mut self) {
        todo!("audio-dsp-hle-core")
    }
    fn recv_ready(&self, register: u32) -> bool {
        todo!("audio-dsp-hle-core")
    }
    fn recv(&mut self, register: u32) -> u16 {
        todo!("audio-dsp-hle-core")
    }
    fn set_semaphore(&mut self, value: u16) {
        todo!("audio-dsp-hle-core")
    }
    fn pipe_read(&mut self, pipe: DspPipe, len: usize) -> Vec<u8> {
        todo!("audio-dsp-hle-core")
    }
    fn pipe_readable(&self, pipe: DspPipe) -> usize {
        todo!("audio-dsp-hle-core")
    }
    fn pipe_write(&mut self, pipe: DspPipe, data: &[u8]) {
        todo!("audio-dsp-hle-core")
    }
    fn tick(&mut self, frame_time_scale: f64) -> i64 {
        todo!("audio-dsp-hle-core")
    }
    fn take_events(&mut self, out: &mut Vec<DspEvent>) {
        todo!("audio-dsp-hle-core")
    }
    fn output_csnd_frame(&mut self, frame: &StereoFrame) {
        todo!("audio-dsp-hle-core")
    }
    fn set_run_ahead(&mut self, muted: bool, depth: u32) {
        todo!("audio-dsp-hle-core")
    }
    fn allow_mix_ahead(&mut self, allowed: bool) {
        todo!("audio-dsp-hle-core")
    }
    fn set_recording(&mut self, record: Option<Record>) {
        todo!("audio-dsp-hle-core")
    }
    fn apply_settings(&mut self, settings: &Settings) {
        todo!("audio-dsp-hle-core")
    }
}
impl State for DspHle {
    fn save(&self, w: &mut StateWriter<'_>) {
        todo!("audio-dsp-hle-core")
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        todo!("audio-dsp-hle-core")
    }
}
