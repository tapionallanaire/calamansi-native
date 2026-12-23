// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/arm_nce.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: Native code execution, emulator side (AArch32 child process control).
//!
//! Runs guest code on the host's processor as it is, in a 32-bit process (`cal3ds-nce-runner`), since the emulator is a
//! 64-bit one. Android on arm64 with 32-bit support only; everywhere else no session starts.
//!
//! - [`shared`]: the memory both processes write, and its rules. The runner compiles that file too.
//! - [`support`]: whether the host can do it, and on which of its processors.
//! - [`host`]: starts the runner and runs its cores. Knows nothing of the emulator.
//! - [`session`]: keeps the runner's address space like that of the process that runs.
//! - [`NceCore`]: one core: the time that passes, supervisor calls, and what the JIT has to do instead.
//!
//! # What the backend has to do
//!
//! 1. If [`native_execution_wanted`], make the guest's memory with `GuestMemory::with_descriptor`.
//! 2. [`NceSession::start`], and then `GuestMemory::close_backing_descriptor`, both before the renderer is made.
//! 3. If there is a session, each core is an [`NceCore::with_session`] around the core that would run otherwise. The
//!    session goes away with the last of them.
//! 4. Before the emulation thread sleeps for the next frame, [`NceSession::before_wait`].

mod access;
pub mod host;
mod patch;
mod report;
pub mod session;
pub mod shared;
pub mod support;
mod sys;
#[cfg(test)]
mod tests;

pub use session::NceSession;
pub use support::{native_execution_wanted, runner_path};

use crate::{CpuCore, CpuEnv, RunContext};
use access::emulate_access;
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_common::logging::{Experiment, PROFILING};
use cal3ds_mem::AddressSpace;
use host::{Answers, Host, Stop};
use patch::is_vector_mode;
use report::{CameBefore, Counts, Figure};
use session::Patched;
use shared::stop;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use support::tunable;

/// Guest time for the time the program ran natively. The JIT counts the console's cycles for each instruction it runs (one
/// for most, seven for a branch taken); how many instructions ran here is not known, only for how long, and how fast the
/// runner's processor was (it measures its clock). The same code takes longer at a lower clock, but not in proportion: a
/// game's code waits for memory for a good part of its time, which no clock shortens. So the ticks for a nanosecond are a
/// part that goes with the clock ([`TICKS_PER_GHZ`] for each GHz) and a part that does not (this).
///
/// Set by what the JIT counts for the same scene (one session, the two switched while the game runs, Snapdragon 865, the
/// runner's processor at 1.4 GHz), to come out a little below it: a game is to find at least the processor the JIT gives
/// it. With 0.30 and 0.12 the guest's core was busy for 8 to 9% of the time in Mario Kart 7 where the JIT has it at 11 to
/// 12%, and for 10% against 15% in Monster Hunter 4 Ultimate; Star Fox 64 3D, which waits by polling, polled 19% more often
/// than with the JIT. At four ticks a nanosecond, which an early build had, Mario Kart 7 saw its core busy for 62% of the
/// time, went past a frame's time whenever the scene got heavier, and fell from 60 to 35 frames a second.
const TICKS_PER_NS: f64 = 0.39;
const TICKS_PER_GHZ: f64 = 0.156;
/// The clock taken for the runner's processor for as long as it has not measured it, in GHz.
const UNMEASURED_CLOCK: f64 = 2.0;

/// What a stop costs in the time counted as the program's, left out of the guest's time. That time is from the runner's
/// read of the clock before it returns into the program to the emulator's seeing the stop, so the way into the program, the
/// way out of it and the stop's hand-over are in it: through a signal (the kernel's way in and out) and through a stub.
/// Measured on a Snapdragon 865 for a program that does nothing but call: 1.31 us counted for a call through a signal, 0.14
/// to 0.21 us for one through a stub. A little less is taken than was measured, since a run that began one way may end the
/// other.
const STOP_OVERHEAD_NS: f64 = 1000.0;
const STUB_STOP_OVERHEAD_NS: f64 = 150.0;

/// Guest time for a supervisor call's way in and out, which the time the program ran does not hold: the JIT counts every
/// instruction of it, a taken branch at seven ticks, and here those few instructions run in no time. Fitted to the JIT's
/// count in one session each: with 650 cycles for a call handed over and 150 for one the runner answers itself, Monster
/// Hunter 4 Ultimate, which asks for a thread's id 52,000 times a second, comes to the JIT's 41.7 M ticks a second from
/// 32.8 M, and Star Fox 64 3D's wait, which polls with two calls handed over and three answered a round, to its 21,600
/// rounds a second from 25,300 (each round is work for the host, so the wait cost a sixth more than with the JIT).
const SVC_STOP_CYCLES: u64 = 650;

/// What is left of a slice below this many ticks is run by the JIT, not the runner: none. (The JIT took 7 to 30 us for such
/// a remainder of 1,000 to 4,000 ticks, in three games; the runner takes about 4 us to start and to be stopped, and runs
/// the code itself two to three times as fast.) A run is given its slice's time, and [`MIN_NATIVE_NS`] at the least, since
/// it cannot be ended much sooner: the core then runs past its slice by that.
const JIT_BELOW_TICKS: i64 = 0;
const MIN_NATIVE_NS: i64 = 2_000;

/// After a second access in one run that only the JIT can make, it takes over for about this many ticks: enough to get
/// through a stretch of such code, short enough that the rest goes back to the host's processor with the next slice. (The
/// whole rest of the slice cost Xenoblade 181 ms a second in the JIT.)
const JIT_AFTER_FAULTS_TICKS: f64 = 20_000.0;

const SVC_GET_THREAD_ID: u32 = 0x37;
/// The handle that means the calling thread.
const HANDLE_CURRENT_THREAD: u32 = 0xFFFF_8000;

/// Runs the guest's code on the host's processor. Supervisor calls come back here and go to the emulated kernel as from the
/// JIT. An instruction the runner cannot run as the console would (an access to memory the emulator has to see, an
/// undefined one, floating-point short vectors) is run by `fallback` on the same registers, and should the runner end,
/// `fallback` runs the rest of the session.
pub struct NceCore {
    fallback: Box<dyn CpuCore>,
    session: Arc<NceSession>,
    /// The runner is not gone, and has not failed.
    native: bool,
    /// The last run was the JIT's: for a debugger, or because a test asked for it.
    emulated: bool,
    /// The memory of the process on this core that may hold code.
    areas: Vec<Area>,
    /// [`NceSession::changes`] when the runner was last told of the code in `areas`; `None` if there are new ones.
    prepared_at: Option<u64>,
    rates: Rates,
    counts: Counts,
}

struct Area {
    range: Range<u32>,
    /// Code was seen to run there, or it is known to be allowed to.
    has_code: bool,
}

/// The constants of the same names, unless a test of a profiling build sets them.
struct Rates {
    ticks_per_ns: f64,
    ticks_per_ghz: f64,
    jit_below_ticks: u64,
    min_native_ns: u64,
}

impl Rates {
    fn read() -> Self {
        // In whole hundredths, as in the C++: 0.156 is 0.15 here, and that is what games were measured with.
        let of = |name, value: f64| tunable(name, (value * 100.0) as i64) as f64 / 100.0;
        Self {
            ticks_per_ns: of("ticks_x100", TICKS_PER_NS),
            ticks_per_ghz: of("ticks_per_ghz_x100", TICKS_PER_GHZ),
            jit_below_ticks: tunable("jit_below", JIT_BELOW_TICKS).max(0) as u64,
            min_native_ns: tunable("min_ns", MIN_NATIVE_NS).max(0) as u64,
        }
    }
    /// Guest ticks for a nanosecond the program runs, with the runner's processor at the clock `speed` (in GHz).
    fn ticks_per_ns(&self, speed: Option<f64>) -> f64 {
        self.ticks_per_ns + self.ticks_per_ghz * speed.unwrap_or(UNMEASURED_CLOCK)
    }
}

/// What the kernel knows, for the runner to answer some supervisor calls itself.
#[derive(Clone, Copy, Debug)]
struct KernelFacts {
    /// Of the core that runs.
    ticks: u64,
    /// Console cycles for a tick that a core reports: a third where a title has asked for the clock of the New 3DS.
    clock_scale: f64,
    /// 0 for none.
    thread_id: u32,
    /// Of the handles of the process that runs: a number that changes when one of them closes.
    handle_epoch: Option<u64>,
}

/// `None` as long as [`CpuEnv`] does not say: then each `GetSystemTick` and `GetThreadId` comes to the kernel, which is
/// right too, and slower.
fn kernel_facts(_env: &dyn CpuEnv) -> Option<KernelFacts> {
    None
}

/// `overhead_counts`: what a stop costs at the most, or a tick count that the runner answers would be ahead of what is
/// counted later.
fn prepare_answers(facts: Option<KernelFacts>, host: &Host, ticks_per_count: f64, overhead_counts: u32) -> Answers {
    let Some(facts) = facts else { return Answers::default() };
    Answers {
        current_thread_id: facts.thread_id,
        thread_handles_usable: facts.handle_epoch.is_some_and(|epoch| host.has_thread_handles_of(epoch)),
        tick_base: facts.ticks,
        ticks_per_count: ticks_per_count * facts.clock_scale,
        ticks_per_cycle: facts.clock_scale,
        stop_overhead_counts: overhead_counts,
    }
}

impl NceCore {
    /// Always `None`, since the runner needs the guest's memory and serves all cores: see [`Self::with_session`].
    pub fn new(_runner: &Path, _fallback: Box<dyn CpuCore>) -> Option<Self> {
        log::warn!("Native code execution: this core was made without a session, the JIT runs the game");
        None
    }

    /// `fallback` runs what the host's processor cannot.
    pub fn with_session(session: Arc<NceSession>, fallback: Box<dyn CpuCore>) -> Self {
        Self {
            fallback,
            session,
            native: true,
            emulated: false,
            areas: Vec::new(),
            prepared_at: None,
            rates: Rates::read(),
            counts: Counts::default(),
        }
    }

    /// The runner is gone or failed: the JIT runs from here on.
    fn give_up(&mut self, core: usize, why: &str) {
        let said = self.session.host().message();
        let said = if said.is_empty() { said } else { format!("; the runner said: {said}") };
        log::error!("Native code execution stops on core {core}: {why}{said}. The JIT runs the game from here on.");
        self.native = false;
    }

    /// All code may have changed. The runner has its own copy of any page it put a word into, and shows the old code there
    /// until it is told, also in areas that are not looked through again before the program gets there.
    fn drop_code(&self) {
        for area in &self.areas {
            self.session.invalidate(area.range.start, area.range.end - area.range.start);
        }
        self.session.invalidate_all();
    }

    /// Has the runner replace, in its copy of the process's code, what must not run as it is.
    fn prepare_code(&mut self, core: usize, pc: u32) {
        let here = self.areas.iter_mut().find(|area| area.range.contains(&pc));
        if let Some(area) = here.filter(|area| !area.has_code) {
            area.has_code = true;
            self.prepared_at = None;
        }
        let changes = self.session.changes();
        if self.prepared_at.replace(changes) == Some(changes) {
            return;
        }
        let mut found = Patched::default();
        for area in self.areas.iter().filter(|area| area.has_code) {
            let patched = self.session.prepare(area.range.clone());
            found.replaced += patched.replaced;
            found.fpscr_writes += patched.fpscr_writes;
        }
        if found != Patched::default() {
            log::info!(
                "Native code execution, core {core}: {} instructions in the program's code that the host's kernel would run \
                 in the processor's stead are replaced by their like, and {} writes of the floating-point status register \
                 are looked at for short vectors, which the JIT runs",
                found.replaced,
                found.fpscr_writes
            );
        }
    }

    /// The rest of the slice by the JIT, or up to `limit` ticks of it.
    fn run_with_jit(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>, limit: Option<u64>) -> Halt {
        let from = self.counts.now();
        let halt = match limit {
            None => self.fallback.run(state, cx),
            Some(left) => {
                let env = &mut Limited { env: &mut *cx.env, left };
                self.fallback.run(state, &mut RunContext { core: cx.core, space: cx.space, monitor: cx.monitor, env })
            }
        };
        self.counts.took(Figure::Jit, from);
        self.counts.jit_slices += 1;
        halt
    }

    fn run_natively(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        let core = cx.core;
        let session = self.session.clone();
        let host = session.host();
        if !session.attach(cx.space) {
            self.give_up(core, "the host cannot show an address space");
            return self.fallback.run(state, cx);
        }
        let mut undone_accesses = 0;
        // What the last stop of this run was, for the counts.
        let mut came_before = CameBefore::Nothing;
        loop {
            let ticks_left = cx.env.ticks_left();
            if ticks_left == 0 {
                return Halt::SliceEnd;
            }
            if is_vector_mode(state.ctx.fpscr) {
                // Until the program leaves the mode, the JIT runs it. The host's own register never says so, it keeps those
                // fields at zero: the mode begins with a write the runner caught, or with a thread's saved registers.
                self.counts.vector_slices += 1;
                return self.run_with_jit(state, cx, None);
            }
            if ticks_left < self.rates.jit_below_ticks {
                let from = self.counts.now();
                let halt = self.run_with_jit(state, cx, None);
                self.counts.short_slice(came_before, ticks_left, from);
                return halt;
            }
            let from = self.counts.now();
            self.prepare_code(core, state.ctx.r[15]);
            // Ticks for the time the program runs, at the speed its processor has now. The run is timed in rounds of the
            // clock the two sides share, whose length the host knows.
            let speed = host.runner_speed();
            let ticks_per_ns = self.rates.ticks_per_ns(speed);
            let ns_per_count = host.ns_per_count();
            let ticks_per_count = ticks_per_ns * ns_per_count;
            let budget_ns = ((ticks_left as f64 / ticks_per_ns) as u64).max(self.rates.min_native_ns);
            if !host.flush() {
                self.give_up(core, "the runner ended or refused a change of the address space");
                return self.fallback.run(state, cx);
            }
            let facts = kernel_facts(&*cx.env);
            let answers = prepare_answers(facts, host, ticks_per_count, (STOP_OVERHEAD_NS / ns_per_count) as u32);
            store_registers(host.core(core), state);
            self.counts.took(Figure::Prepare, from);
            let answered_before = host.core(core).answered_cycles.load(Relaxed);
            let Some(stop) = host.run(core, budget_ns, &answers) else {
                self.give_up(core, "the runner ended");
                return self.fallback.run(state, cx);
            };
            load_registers(host.core(core), state);

            // What the calls the runner answered itself cost, counted as the kernel would have.
            let answered = stop.answered_cycles.wrapping_sub(answered_before);
            let ticks = u64::from(answered) + ticks_of(&stop, ns_per_count, ticks_per_count);
            cx.env.add_ticks(ticks);
            self.counts.ran(&stop, ns_per_count, speed, ticks);

            match stop.reason {
                stop::SVC => {
                    came_before = CameBefore::Svc;
                    cx.env.add_ticks(SVC_STOP_CYCLES);
                    // The kernel adds what the call costs on the console, as with the JIT.
                    let from = self.counts.now();
                    let handle = state.ctx.r[1];
                    let exit = cx.env.svc(state, stop.arg);
                    if stop.arg == SVC_GET_THREAD_ID && handle != HANDLE_CURRENT_THREAD && state.ctx.r[0] == 0 {
                        // The runner answers for this handle itself from now on, until a handle of the process closes (some
                        // games ask for the id of the same thread by its handle tens of thousands of times a second:
                        // Monster Hunter 4 Ultimate).
                        if let Some(epoch) = kernel_facts(&*cx.env).and_then(|facts| facts.handle_epoch) {
                            host.note_thread_handle(epoch, handle, state.ctx.r[1]);
                        }
                    }
                    self.counts.took(Figure::Svc, from);
                    if exit == SvcExit::Stop {
                        return Halt::Reschedule;
                    }
                }
                stop::PREEMPT => came_before = CameBefore::SliceEnd,
                stop::VECTOR_MODE => {
                    // The program is about to ask for short vectors, which the host leaves out: the JIT runs the write and
                    // what follows it, to the end of the slice. (The program leaves the mode again after a few instructions
                    // as a rule; the next slice then is the host's again, since the mode is looked at before each.)
                    self.counts.vector_stops += 1;
                    self.counts.vector_slices += 1;
                    return self.run_with_jit(state, cx, None);
                }
                stop::FAULT | stop::UNDEFINED => {
                    came_before = CameBefore::Fault;
                    let is_fault = stop.reason == stop::FAULT;
                    let page = self.counts.stopped_at(&stop, state, cx.space);
                    // A load or store of memory the emulator has to see (what the renderer keeps, mostly: Monster Hunter 4
                    // Ultimate writes there 1,500 times a second) is made here, and the program goes on behind it.
                    if is_fault && let Some(is_load) = emulate_access(state, cx.space, stop.arg) {
                        self.counts.emulated(&stop, page, is_load);
                        continue;
                    }
                    // Anything else the JIT runs: the first one in a slice alone. A second means the program is in a stretch
                    // of such instructions (an exclusive store retried in a loop, which one at a time would never succeed):
                    // the JIT runs on for a while.
                    undone_accesses += 1;
                    if undone_accesses >= 2 {
                        let scale = facts.map_or(1.0, |facts| facts.clock_scale);
                        let limit = (JIT_AFTER_FAULTS_TICKS / scale).ceil() as u64;
                        return self.run_with_jit(state, cx, Some(limit));
                    }
                    let from = self.counts.now();
                    let halt = self.fallback.step(state, cx);
                    self.counts.took(Figure::Jit, from);
                    self.counts.jit_steps += 1;
                    if halt != Halt::SliceEnd {
                        return halt;
                    }
                }
                _ => {
                    self.give_up(core, "the runner stopped for no known reason");
                    return self.fallback.run(state, cx);
                }
            }
        }
    }
}

/// The guest's ticks for the time the program ran, less what the stop itself took.
fn ticks_of(stop: &Stop, ns_per_count: f64, ticks_per_count: f64) -> u64 {
    let overhead = if stop.via_stub { STUB_STOP_OVERHEAD_NS } else { STOP_OVERHEAD_NS };
    let counts = stop.guest_counts.saturating_sub((overhead / ns_per_count) as u64);
    (counts as f64 * ticks_per_count) as u64 + 1
}

/// The core's registers for the runner. Only what differs from what it left there itself: each line that is written goes
/// from one processor to the other, and a supervisor call changes no more than a few of the first registers.
fn store_registers(block: &shared::Core, state: &CpuState) {
    let set = |word: &std::sync::atomic::AtomicU32, value: u32| {
        if word.load(Relaxed) != value {
            word.store(value, Relaxed);
        }
    };
    let ctx = &state.ctx;
    block.regs.iter().zip(ctx.r).for_each(|(word, value)| set(word, value));
    set(&block.cpsr, ctx.cpsr);
    set(&block.fpscr, ctx.fpscr);
    set(&block.tpidr_uro, state.tls);
    set(&block.tpidr_urw, state.uprw);
    for (double, pair) in block.vfp.iter().zip(ctx.fpr.as_chunks().0) {
        let [low, high]: [u32; 2] = *pair;
        let value = u64::from(high) << 32 | u64::from(low);
        if double.load(Relaxed) != value {
            double.store(value, Relaxed);
        }
    }
}
fn load_registers(block: &shared::Core, state: &mut CpuState) {
    let ctx = &mut state.ctx;
    ctx.r.iter_mut().zip(&block.regs).for_each(|(value, word)| *value = word.load(Relaxed));
    ctx.cpsr = block.cpsr.load(Relaxed);
    ctx.fpscr = block.fpscr.load(Relaxed);
    state.tls = block.tpidr_uro.load(Relaxed);
    state.uprw = block.tpidr_urw.load(Relaxed);
    for (pair, double) in ctx.fpr.as_chunks_mut().0.iter_mut().zip(&block.vfp) {
        let value = double.load(Relaxed);
        *pair = [value as u32, (value >> 32) as u32];
    }
}

/// The console, with a slice that ends sooner.
struct Limited<'a> {
    env: &'a mut dyn CpuEnv,
    left: u64,
}

impl CpuEnv for Limited<'_> {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.env.svc(state, number)
    }
    fn ticks_left(&self) -> u64 {
        self.env.ticks_left().min(self.left)
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.left = self.left.saturating_sub(ticks);
        self.env.add_ticks(ticks);
    }
    fn breakpoint(&self, pc: VAddr) -> bool {
        self.env.breakpoint(pc)
    }
    fn debugging(&self) -> bool {
        self.env.debugging()
    }
}

impl CpuCore for NceCore {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        // The JIT runs the game where the runner is gone, while a debugger is there, and in a profiling build where a test
        // asks for it while the game runs, to set the two side by side in one session.
        let emulated = !self.native || cx.env.debugging() || Experiment::NoNativeExecution.on();
        if std::mem::replace(&mut self.emulated, emulated) && !emulated {
            // Back from such a time: the counts begin anew.
            self.counts = Counts::starting_at(self.session.host());
        }
        if emulated {
            return self.fallback.run(state, cx);
        }
        let started = self.counts.begin_call();
        let halt = self.run_natively(state, cx);
        if PROFILING && self.counts.end_call(started) {
            self.counts.report(cx.core, self.session.host(), cx.space);
        }
        halt
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        self.fallback.step(state, cx)
    }
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        self.fallback.invalidate_code(addr, len);
        if (addr.0, len) == (0, u32::MAX) {
            self.drop_code();
        } else {
            self.session.invalidate(addr.0, len);
        }
    }
    fn clear_code(&mut self) {
        self.fallback.clear_code();
        self.drop_code();
    }
    fn switch_process(&mut self, process_id: u32, space: &AddressSpace) {
        self.fallback.switch_process(process_id, space);
        self.areas.clear();
        self.prepared_at = None;
    }
    /// An area that is `read_only` may hold constants only, and nobody says which do. Constants that look like an
    /// instruction must not be replaced, so such an area counts as code once the program was seen to run there.
    fn code_loaded(&mut self, space: &AddressSpace, addr: VAddr, len: u32, read_only: bool) {
        self.fallback.code_loaded(space, addr, len, read_only);
        let range = addr.0..addr.0.saturating_add(len);
        if self.areas.iter().all(|area| area.range != range) {
            self.areas.push(Area { range, has_code: !read_only });
            self.prepared_at = None;
        }
    }
    fn set_run_ahead(&mut self, on: bool) -> bool {
        self.fallback.set_run_ahead(on)
    }
    fn exact_breaks(&self) -> bool {
        self.fallback.exact_breaks()
    }
    fn is_native(&self) -> bool {
        self.native && !self.emulated && !self.session.host().is_dead()
    }
    fn dump_block_locations(&self, core: usize, out: &mut dyn io::Write) -> io::Result<()> {
        self.fallback.dump_block_locations(core, out)
    }
    fn dump_translated_code(&self, core: usize, out: &mut dyn io::Write) -> io::Result<()> {
        self.fallback.dump_translated_code(core, out)
    }
}
