// SPDX-License-Identifier: GPL-3.0-or-later
//! The DSP as the kernel and `dsp::DSP` see it. `cal3ds-audio` implements it twice: HLE and LLE (Teakra).

use crate::{Settings, State};

pub const SAMPLE_RATE: u32 = 32728;
pub const SAMPLES_PER_FRAME: usize = 160;
/// One frame of stereo samples.
pub type StereoFrame = [[i16; 2]; SAMPLES_PER_FRAME];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DspPipe {
    Debug = 0,
    Dma = 1,
    Audio = 2,
    Binary = 3,
}

/// `InterruptType` of `dsp::DSP`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DspInterrupt {
    Zero = 0,
    One = 1,
    Pipe = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DspEvent {
    pub kind: DspInterrupt,
    pub pipe: DspPipe,
}

/// Takes the sound of a video that is recorded. Called on the emulation thread.
pub type Record = Box<dyn FnMut(&[[i16; 2]]) + Send>;

/// Every call raises interrupts, not only `tick`: a pipe write answers with one before it returns in
/// the C++. So events are queued, and `Machine::pump_ports` takes them after each DSP call and at the
/// end of a slice.
pub trait DspPort: State + Send {
    fn load_component(&mut self, program: &[u8]);
    fn unload_component(&mut self);
    fn recv_ready(&self, register: u32) -> bool;
    fn recv(&mut self, register: u32) -> u16;
    fn set_semaphore(&mut self, value: u16);
    fn pipe_read(&mut self, pipe: DspPipe, len: usize) -> Vec<u8>;
    fn pipe_readable(&self, pipe: DspPipe) -> usize;
    fn pipe_write(&mut self, pipe: DspPipe, data: &[u8]);
    /// Runs the DSP up to now and returns the cycles until the next call: one 160-sample frame scaled by
    /// `frame_time_scale` for HLE, a fixed 32768-cycle slice for LLE.
    fn tick(&mut self, frame_time_scale: f64) -> i64;
    fn take_events(&mut self, out: &mut Vec<DspEvent>);
    /// Mixes a frame of the CSND channels into the output.
    fn output_csnd_frame(&mut self, frame: &StereoFrame);
    /// `muted` while a Run-Ahead replay runs; `depth` 0 turns Run-Ahead audio off.
    fn set_run_ahead(&mut self, muted: bool, depth: u32);
    /// Off while a movie is recorded or played back: frames mixed ahead depend on how the host happens to run.
    fn allow_mix_ahead(&mut self, allowed: bool);
    /// Hands over each sample the game makes, for the video dumper. `None` ends it.
    fn set_recording(&mut self, record: Option<Record>);
    /// Sink, stretching and volume may have changed.
    fn apply_settings(&mut self, settings: &Settings);
    /// Lets go of the device while the emulation stands still. What waits to be heard goes on after it.
    fn pause(&mut self, _on: bool) {}
}
