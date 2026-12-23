// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/audio_core/lle/lle.{h,cpp}. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `audio-dsp-lle`: DSP LLE backend and TeakLite peripherals (Teakra port, part 2).
//!
//! The DSP on the real firmware, which comes from the game: peripherals of the Teak core (AHBM, APBP, BTDMP, DMA, ICU,
//! timers) and the pipes that the firmware keeps in shared memory.
//!
//! The DSP runs in slices, on the emulation thread or on one of its own, which is then up to one slice ahead. Whatever
//! it does is behind one lock, which a slice gives up several times. Sound and events wait there for the emulation
//! thread. Only DSP memory and FCRAM are accessed by both sides at once, as on the console.

mod dma;
mod peripherals;
mod pipes;
#[cfg(test)]
mod tests;

use crate::output::Output;
use crate::teak::Teak;
use cal3ds_api::dsp::{DspEvent, DspPipe, DspPort, Record, StereoFrame};
use cal3ds_api::{Settings, State, StateError, StateReader, StateWriter};
use cal3ds_mem::GuestMemory;
use dma::DspRam;
use parking_lot::{Condvar, Mutex, MutexGuard};
use peripherals::Peripherals;
use pipes::{Direction, Firmware, PipeStatus, slot};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Cycles of the DSP in a slice.
const SLICE: u32 = 16384;
/// The DSP runs at half the clock of the ARM11.
const SLICE_ARM11_CYCLES: i64 = SLICE as i64 * 2;
/// The emulation thread gets the lock after at most this many.
const CYCLES_PER_LOCK: u32 = 1024;
/// About one second of the DSP. The C++ waits forever for an answer, and firmware that is broken never gives one.
const MOST_SLICES_TO_WAIT: u32 = 8192;
/// Tells the firmware to end.
const FINALIZE: u16 = 0x8000;

struct Dsp {
    core: Teak,
    peripherals: Peripherals,
}

fn run_slice(dsp: &Mutex<Dsp>) {
    let mut dsp = dsp.lock();
    dsp.peripherals.ram.announce_writes();
    for _ in 0..SLICE / CYCLES_PER_LOCK {
        let Dsp { core, peripherals } = &mut *dsp;
        core.run(peripherals, CYCLES_PER_LOCK);
        MutexGuard::bump(&mut dsp);
    }
    dsp.peripherals.catch_up();
}

/// The thread of the DSP. It runs one slice for each call of `next`, and one at the start.
struct Worker {
    turn: Arc<(Mutex<Turn>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Running,
    Done,
    /// Asked for, or the thread is gone.
    Stop,
}

impl Worker {
    fn new(dsp: Arc<Mutex<Dsp>>) -> Self {
        /// If a slice panics, nobody waits for it.
        struct StopAtEnd(Arc<(Mutex<Turn>, Condvar)>);
        impl Drop for StopAtEnd {
            fn drop(&mut self) {
                *self.0.0.lock() = Turn::Stop;
                self.0.1.notify_all();
            }
        }
        let turn = Arc::new((Mutex::new(Turn::Running), Condvar::new()));
        let shared = StopAtEnd(turn.clone());
        let body = move || {
            let (turn, changed) = &*shared.0;
            loop {
                run_slice(&dsp);
                let mut turn = turn.lock();
                *turn = Turn::Done;
                changed.notify_all();
                changed.wait_while(&mut turn, |turn| *turn == Turn::Done);
                if *turn == Turn::Stop {
                    return;
                }
            }
        };
        let thread = std::thread::Builder::new().name("DSP".into()).spawn(body);
        Self { turn, thread: Some(thread.expect("the host has no more threads")) }
    }
    /// Waits for the slice that runs.
    fn finish(&self) -> MutexGuard<'_, Turn> {
        let mut turn = self.turn.0.lock();
        self.turn.1.wait_while(&mut turn, |turn| *turn == Turn::Running);
        turn
    }
    fn go_on(&self, to: Turn) {
        let mut turn = self.finish();
        if *turn == Turn::Done {
            *turn = to;
            self.turn.1.notify_all();
        }
    }
    /// Waits for the slice that runs, and starts another.
    fn next(&self) {
        self.go_on(Turn::Running);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.go_on(Turn::Stop);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::error!("the thread of the DSP panicked");
        }
    }
}

pub struct DspLle {
    /// Only there while a program runs. It comes first, so that it ends first.
    worker: Option<Worker>,
    dsp: Arc<Mutex<Dsp>>,
    multithreaded: bool,
    in_run_ahead: bool,
    /// See [`DspPort::allow_mix_ahead`]. Off while guest memory is replaced and while a movie runs.
    ahead_allowed: bool,
    output: Output,
    /// Samples on their way to `output`; kept for its memory.
    samples: Vec<[i16; 2]>,
}

impl DspLle {
    pub fn new(memory: Arc<GuestMemory>, output: Output, multithreaded: bool) -> Self {
        let peripherals = Peripherals::new(DspRam::new(memory));
        Self {
            worker: None,
            dsp: Arc::new(Mutex::new(Dsp { core: Teak::new(), peripherals })),
            multithreaded,
            in_run_ahead: false,
            ahead_allowed: true,
            output,
            samples: Vec::new(),
        }
    }

    /// A replay of Run-Ahead has to go as the frame did, so there the DSP runs on the emulation thread, and all it writes
    /// is written between a checkpoint and the return to it. A movie has to go as it was recorded, too.
    fn wants_worker(&self) -> bool {
        self.multithreaded && !self.in_run_ahead && self.ahead_allowed
    }
    /// Starts or ends the thread. A new thread runs a slice at once.
    fn set_running(&mut self, running: bool) {
        if !running || !self.wants_worker() {
            self.worker = None;
        } else if self.worker.is_none() {
            self.worker = Some(Worker::new(self.dsp.clone()));
        }
    }
    /// Once it is wanted again, the next tick starts it.
    fn end_unwanted_worker(&mut self) {
        if !self.wants_worker() {
            self.set_running(false);
        }
    }
    fn is_loaded(&self) -> bool {
        self.dsp.lock().peripherals.link.loaded
    }
    fn run_slice(&self) {
        match &self.worker {
            Some(worker) => worker.next(),
            None => run_slice(&self.dsp),
        }
    }
    /// Runs the DSP until something is so, and keeps the lock then. `None` if it never is.
    fn run_until(&self, mut is_so: impl FnMut(&mut Peripherals) -> bool) -> Option<MutexGuard<'_, Dsp>> {
        for _ in 0..MOST_SLICES_TO_WAIT {
            let mut dsp = self.dsp.lock();
            if is_so(&mut dsp.peripherals) {
                return Some(dsp);
            }
            drop(dsp);
            self.run_slice();
        }
        log::error!("the DSP does not answer");
        None
    }
    /// Command register 2 is where the firmware hears of pipes.
    fn send_command(&self, value: u16) {
        if let Some(mut dsp) = self.run_until(|dsp| !dsp.from_cpu.is_ready(2)) {
            dsp.peripherals.send(2, value);
        }
    }
    fn play(&mut self) {
        std::mem::swap(&mut self.samples, &mut self.dsp.lock().peripherals.samples);
        self.samples.drain(..).for_each(|sample| self.output.sample(sample));
    }

    /// Waits for the program to start and to say where its pipes are.
    fn start(&self, replies_on_start: bool) -> bool {
        if replies_on_start {
            for register in 0..3 {
                if self.run_until(|dsp| dsp.from_dsp.is_ready(register) && dsp.recv(register) == 1).is_none() {
                    return false;
                }
            }
        }
        let Some(mut dsp) = self.run_until(|dsp| dsp.from_dsp.is_ready(2)) else { return false };
        dsp.peripherals.link.pipe_base = dsp.peripherals.recv(2);
        dsp.peripherals.link.loaded = true;
        true
    }

    /// The status of a pipe. Its data may only be touched while the lock is held.
    fn pipe(dsp: &Dsp, pipe: DspPipe, direction: Direction) -> Option<(PipeStatus, &DspRam, u16)> {
        let (ram, base) = (&dsp.peripherals.ram, dsp.peripherals.link.pipe_base);
        Some((PipeStatus::load(ram, base, slot(pipe as u8, direction))?, ram, base))
    }
}

fn channel(register: u32) -> Option<usize> {
    if register >= 3 {
        log::error!("unknown register {register} of the DSP");
        return None;
    }
    Some(register as usize)
}

impl DspPort for DspLle {
    fn load_component(&mut self, program: &[u8]) {
        if self.is_loaded() {
            log::error!("the DSP has a program already");
            return;
        }
        let firmware = match Firmware::parse(program) {
            Ok(firmware) => firmware,
            Err(error) => return log::error!("cannot load the firmware of the DSP: {error}"),
        };
        {
            let dsp = &mut *self.dsp.lock();
            dsp.core.reset();
            dsp.peripherals.reset();
            for (offset, data) in firmware.segments {
                dsp.peripherals.ram.write_bytes(offset, data);
            }
        }
        self.set_running(true);
        if !self.start(firmware.replies_on_start) {
            log::error!("the firmware of the DSP did not start");
            self.set_running(false);
        }
        // The slice in which it started may still run. The game goes on with memory as the slice leaves it.
        if let Some(worker) = &self.worker {
            drop(worker.finish());
        }
        self.play();
    }
    fn unload_component(&mut self) {
        if !self.is_loaded() {
            log::error!("the DSP has no program");
            return;
        }
        self.dsp.lock().peripherals.link.loaded = false;
        self.send_command(FINALIZE);
        if let Some(mut dsp) = self.run_until(|dsp| dsp.from_dsp.is_ready(2)) {
            dsp.peripherals.recv(2);
        }
        self.set_running(false);
        self.play();
    }

    fn recv_ready(&self, register: u32) -> bool {
        channel(register).is_some_and(|channel| self.dsp.lock().peripherals.from_dsp.is_ready(channel))
    }
    /// Runs the DSP until it has replied.
    fn recv(&mut self, register: u32) -> u16 {
        let Some(channel) = channel(register) else { return 0 };
        let reply = self.run_until(|dsp| dsp.from_dsp.is_ready(channel)).map(|mut dsp| dsp.peripherals.recv(channel));
        self.play();
        reply.unwrap_or(0)
    }
    fn set_semaphore(&mut self, value: u16) {
        self.dsp.lock().peripherals.set_semaphore(value);
    }

    /// At most what is there, and 65,535 bytes.
    fn pipe_read(&mut self, pipe: DspPipe, len: usize) -> Vec<u8> {
        let data = {
            let dsp = self.dsp.lock();
            let Some((status, ram, base)) = Self::pipe(&dsp, pipe, Direction::DspToCpu) else { return Vec::new() };
            status.take(ram, base, len as u16)
        };
        if !data.is_empty() {
            self.send_command(slot(pipe as u8, Direction::DspToCpu).into());
            self.play();
        }
        data
    }
    fn pipe_readable(&self, pipe: DspPipe) -> usize {
        let dsp = self.dsp.lock();
        Self::pipe(&dsp, pipe, Direction::DspToCpu).map_or(0, |(status, ..)| status.readable().into())
    }
    fn pipe_write(&mut self, pipe: DspPipe, data: &[u8]) {
        let done = {
            let dsp = self.dsp.lock();
            let Some((status, ram, base)) = Self::pipe(&dsp, pipe, Direction::CpuToDsp) else { return };
            status.put(ram, base, &data[..usize::from(data.len() as u16)])
        };
        if done != 0 {
            self.send_command(slot(pipe as u8, Direction::CpuToDsp).into());
            self.play();
        }
    }

    /// The time scale is for HLE. The first slice after a load comes with the next tick, where the C++ has it 16,384
    /// cycles after the load.
    fn tick(&mut self, _frame_time_scale: f64) -> i64 {
        if self.is_loaded() {
            if self.worker.is_none() && self.wants_worker() {
                self.set_running(true);
            } else {
                self.run_slice();
            }
            self.play();
        }
        SLICE_ARM11_CYCLES
    }
    fn take_events(&mut self, out: &mut Vec<DspEvent>) {
        out.append(&mut self.dsp.lock().peripherals.link.events);
    }

    fn output_csnd_frame(&mut self, frame: &StereoFrame) {
        self.output.csnd_frame(frame);
    }
    fn set_run_ahead(&mut self, muted: bool, depth: u32) {
        self.in_run_ahead = depth > 0;
        self.end_unwanted_worker();
        self.output.set_run_ahead(muted, depth);
    }
    fn allow_mix_ahead(&mut self, allowed: bool) {
        self.ahead_allowed = allowed;
        self.end_unwanted_worker();
        self.output.allow_mix_ahead(allowed);
    }
    fn set_recording(&mut self, record: Option<Record>) {
        self.output.set_recording(record);
    }
    fn apply_settings(&mut self, settings: &Settings) {
        self.output.apply_settings(settings);
    }
    fn pause(&mut self, on: bool) {
        self.output.pause(on);
    }
}

/// The C++ refuses to save with LLE. DSP memory is saved with guest memory.
///
/// Saving waits for the slice of the thread, and no other starts before the next call that runs the DSP. So the DSP is saved
/// before guest memory, or a slice may still write there. Loading ends the thread, and the next tick starts it again. Guest
/// memory may be replaced before that only after `allow_mix_ahead(false)`, which ends the thread as well.
impl State for DspLle {
    fn save(&self, w: &mut StateWriter<'_>) {
        if let Some(worker) = &self.worker {
            drop(worker.finish());
        }
        let dsp = self.dsp.lock();
        w.section(*b"DSPl", 1, |w| {
            dsp.core.save(w);
            dsp.peripherals.save(w);
        });
    }
    fn load(&mut self, r: &mut StateReader<'_>) -> Result<(), StateError> {
        self.set_running(false);
        let dsp = &mut *self.dsp.lock();
        // What it stays at if the state is bad
        dsp.peripherals.link = Default::default();
        r.section(*b"DSPl", |r, version| {
            if version != 1 {
                return Err(StateError::Version { found: version, want: 1 });
            }
            dsp.core.load(r)?;
            dsp.peripherals.load(r)
        })
    }
}
