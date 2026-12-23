// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/core.cpp. Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-system`: one slice of the run loop (`System::RunLoop`): which core runs, and for how long.

pub(crate) mod tally;

use cal3ds_api::gpu::GpuWait;
use cal3ds_api::{CpuState, Halt, ObjId, SvcExit, VAddr};
use cal3ds_common::hitch_tracker::note_guest_slice;
use cal3ds_common::logging::{Experiment, PROFILING};
use cal3ds_cpu::interface::exception::{ExceptionType, Raised, RunningThread};
use cal3ds_cpu::interface::{CpuEnv, KernelFacts, RunContext};
use cal3ds_cpu::nce_host::tunable;
use cal3ds_hle::gsp::HiddenFrames;
use cal3ds_kernel::Machine;
use cal3ds_kernel::objects::{Thread, ThreadStatus};
use cal3ds_kernel::process::{CodeSet, Process, VmaState, perm};
use cal3ds_kernel::timing::MAX_SLICE;
use cal3ds_mem::{AccessKind, AddressSpace};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use super::events::{VBLANK, VBlankPassed};
use super::{Backend, GuestFailure};
use crate::gdbstub::GdbStub;

const SVC_BREAK: u32 = 0x3C;
pub(super) const MAX_CORES: usize = 4;
const CPSR_THUMB: u32 = 1 << 5;

const SIGILL: i32 = 4;
const SIGTRAP: i32 = 5;
const SIGSEGV: i32 = 11;

/// How a round of the cores is cut.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rounds {
    /// Cores may be this many ticks apart: the recompiler runs a little over the end of a slice, and to bring the others
    /// up to that costs more than it is worth. Code that runs natively is timed by the host's clock and ends a slice some
    /// microseconds late.
    pub slack: i64,
    /// The least slice of a round, in ticks. Where code runs natively, a slice costs a hand-over between two processors to
    /// begin and end, so one that another core's next event would cut very short can be made longer. The core whose event it
    /// is still stops there, and catches up alone afterwards.
    pub least: i64,
}
impl Rounds {
    const RECOMPILER: Self = Self { slack: 100, least: 0 };

    /// The two are the same, unless a test of a profiling build sets others.
    pub fn new(is_native: bool) -> Self {
        match is_native {
            true => Self { slack: tunable("sync_ticks", 100), least: tunable("round_ticks", 0) },
            false => Self::RECOMPILER,
        }
    }
}

/// What the run loop knows of the processes on the cores.
#[derive(Default)]
pub(crate) struct Watch {
    /// Process whose page table each core got last.
    processes: [Option<ObjId>; MAX_CORES],
    /// The access to an unmapped page that ends this slice: 1 for a read, 2 for a write. The page tables have it.
    bad_access: Arc<AtomicU8>,
}

impl Watch {
    /// Each core is given its page table again, and each page table the handler for bad accesses.
    pub(crate) fn forget_processes(&mut self) {
        self.processes = Default::default();
    }
}

/// In [`Machine::ext`] while the debugger is on: what it has to hear after the slice.
#[derive(Default)]
pub(super) struct DebugNotes {
    processes: Vec<u32>,
    threads: Vec<u32>,
    host_io: Vec<(ObjId, VAddr)>,
}

pub(super) fn hook_debugger(m: &mut Machine) {
    m.hooks.process_exit.push(|m, process| {
        let id = m.kernel.get::<Process>(process).map(|process| process.id);
        if let Some(notes) = m.ext.get_mut::<DebugNotes>() {
            notes.processes.extend(id);
        }
    });
    m.hooks.thread_exit.push(|m, thread| {
        let id = m.kernel.get::<Thread>(thread).map(|thread| thread.id);
        if let Some(notes) = m.ext.get_mut::<DebugNotes>() {
            notes.threads.extend(id);
        }
    });
    m.hooks.debug_io = Some(|m, request| {
        let process = m.kernel.process_on(m.kernel.running_core());
        if let Some(notes) = m.ext.get_mut::<DebugNotes>() {
            notes.host_io.extend(process.map(|process| (process, request)));
            // The program must not go on before it has its answer.
            m.kernel.reschedule = true;
        }
    });
}

/// The console as a core sees it.
struct Env<'a> {
    m: &'a mut Machine,
    gdb: Option<&'a GdbStub>,
    core: usize,
    bad_access: &'a AtomicU8,
    /// `svcBreak` was called.
    broke: bool,
}

impl CpuEnv for Env<'_> {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        let number = number & 0xFF;
        let exit = self.m.svc(self.core, state, number);
        self.broke |= number == SVC_BREAK;
        // The report shows the registers as they are now.
        if self.broke { SvcExit::Stop } else { exit }
    }
    fn ticks_left(&self) -> u64 {
        if self.bad_access.load(Relaxed) != 0 {
            0
        } else if Experiment::LegacySliceTicks.on() {
            // Not in the ticks that a core counts, where its clock is not the console's own.
            self.m.timing.downcount().max(0) as u64
        } else {
            self.m.timing.instructions_left()
        }
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.m.timing.add_instructions(ticks);
    }
    fn breakpoint(&self, pc: VAddr) -> bool {
        self.gdb.is_some_and(|gdb| gdb.has_breakpoint(pc))
    }
    fn debugging(&self) -> bool {
        self.gdb.is_some()
    }
    fn kernel_facts(&self) -> Option<KernelFacts> {
        let kernel = &self.m.kernel;
        let thread = kernel.thread_on(self.core).and_then(|thread| kernel.get::<Thread>(thread));
        let process = kernel.process_on(self.core).and_then(|process| kernel.get::<Process>(process));
        Some(KernelFacts {
            ticks: self.m.timing.ticks_of(self.core) as u64,
            clock_scale: self.m.timing.clock_scale(self.core),
            thread_id: thread.map_or(0, |thread| thread.id),
            handle_epoch: process.map(|process| process.handles.epoch()),
        })
    }
}

impl Backend {
    /// One slice of the run loop. `false` if a VBlank passed. `single_step`: one instruction for each core.
    pub(crate) fn run_slice(&mut self, single_step: bool) -> bool {
        self.exceptions.begin_run();
        self.machine.pump_ports();
        self.tally.report();
        // A test may have the recompiler run such a session for a while.
        let rounds = if Experiment::NoNativeExecution.on() { Rounds::RECOMPILER } else { self.rounds };
        let behind = self.lag() > rounds.slack;
        let vblank = if behind { self.catch_up(single_step) } else { self.run_round(single_step, rounds.least) };
        if let Some(failure) = self.machine.ext.take::<GuestFailure>() {
            self.failed = Some(*failure);
        }
        self.tell_debugger();
        !vblank
    }

    /// How far the last core is behind the first.
    fn lag(&self) -> i64 {
        (0..self.cores.len()).map(|core| self.machine.timing.behind(core)).max().unwrap_or(0)
    }

    /// An event was scheduled for sooner than the end of a slice that ran, so some cores are behind. They catch up: first
    /// a core with something to run, before one without, so that an idle core is never ahead of one that may wake it.
    /// Returns whether a VBlank passed.
    fn catch_up(&mut self, single_step: bool) -> bool {
        let global = self.machine.timing.global_ticks();
        let furthest = self.lag();
        let mut vblank = false;
        let mut busiest: Option<(usize, i64)> = None;
        for core in 0..self.cores.len() {
            if self.machine.timing.ticks_of(core) >= global {
                continue;
            }
            vblank |= self.begin_turn(core);
            if vblank && self.uses_run_ahead() {
                return true;
            }
            let delay = global - self.machine.timing.ticks_of(core);
            if self.machine.kernel.thread_on(core).is_some() && busiest.is_none_or(|(_, most)| delay > most) {
                busiest = Some((core, delay));
            }
        }
        if let Some((core, delay)) = busiest
            && delay == furthest
        {
            self.tally.note_catch_up(core, delay);
            self.run_core(core, delay, single_step);
            return vblank;
        }
        // The idle ones go together to the next event among them, but not past a busy one that is behind.
        let timing = &self.machine.timing;
        let mut target = busiest.map_or(global, |(core, _)| timing.ticks_of(core));
        for core in 0..self.cores.len() {
            let ticks = timing.ticks_of(core);
            if ticks < target {
                target = target.min(ticks + timing.max_slice(core));
            }
        }
        for core in 0..self.cores.len() {
            let ticks = self.machine.timing.ticks_of(core);
            if ticks < target && self.machine.kernel.thread_on(core).is_none() {
                self.tally.note_catch_up(core, target - ticks);
                self.idle_core(core, target - ticks);
            }
        }
        vblank
    }

    /// All cores are at the same time. Each runs up to the next event of any of them. Returns whether a VBlank passed.
    fn run_round(&mut self, single_step: bool, least: i64) -> bool {
        let mut vblank = false;
        let mut busy = [false; MAX_CORES];
        let mut slice = MAX_SLICE;
        let mut shortest = None;
        for core in 0..self.cores.len() {
            vblank |= self.begin_turn(core);
            if vblank && self.uses_run_ahead() {
                return true;
            }
            busy[core] = self.machine.kernel.thread_on(core).is_some();
            let most = self.machine.timing.max_slice(core);
            if most < slice {
                (slice, shortest) = (most, Some(core));
            }
        }
        if PROFILING {
            let next = shortest.and_then(|core| self.machine.timing.next_event(core));
            shortest = shortest.filter(|_| self.tally.note_round(slice, shortest, next));
        }
        let mut slice = slice.max(least);
        // With commands still on their way through the thread that decodes them and no core with anything to run, the
        // next thing to happen is the interrupt that says they are done. Emulated time is not to run on to whatever
        // comes after it.
        let gpu = &self.machine.gpu;
        if !busy.contains(&true) && gpu.has_pending() && !gpu.completes_early() {
            gpu.wait_idle(GpuWait::NothingToRun);
            return vblank;
        }
        // Busy cores first: what one gives up early the next ones do not run either, and an idle core is not ahead of a
        // busy one, which would have to catch up.
        for core in 0..self.cores.len() {
            if !busy[core] {
                continue;
            }
            if !self.may_still_run(core) {
                busy[core] = false;
                continue;
            }
            match self.run_core(core, slice, single_step) {
                Some(ran) => {
                    if PROFILING && shortest == Some(core) {
                        self.tally.note_short_run(slice, Some(ran));
                    }
                    slice = ran;
                }
                None => return vblank,
            }
        }
        for core in (0..self.cores.len()).filter(|core| !busy[*core]) {
            self.idle_core(core, slice);
            if PROFILING && shortest == Some(core) {
                self.tally.note_short_run(slice, None);
            }
        }
        vblank
    }

    /// Runs the events of a core that are due, then picks its thread. Returns whether a VBlank passed.
    fn begin_turn(&mut self, core: usize) -> bool {
        let mut vblank = false;
        self.machine.kernel.set_running_core(&mut self.machine.timing, core);
        loop {
            if self.uses_run_ahead() && self.is_due(core, Some(VBLANK)) {
                // Right before the picture is queued.
                self.limiter.align_run_ahead_handover();
            }
            self.machine.run_events(core);
            if self.machine.ext.take::<VBlankPassed>().is_some() {
                vblank = true;
                self.end_frame();
            }
            self.machine.deliver_wakes();
            // A reply may be due at once.
            if !self.is_due(core, None) {
                break;
            }
        }
        if self.machine.kernel.thread_on(core).is_some() || self.machine.kernel.have_ready_threads(core) {
            self.reschedule(core);
        }
        vblank
    }
    /// Whether the next event of the core is due, and is the one of that name if there is one.
    fn is_due(&self, core: usize, name: Option<&str>) -> bool {
        let timing = &self.machine.timing;
        let next = timing.next_event(core);
        next.is_some_and(|(next, time)| time <= timing.ticks_of(core) && name.is_none_or(|name| name == next))
    }

    fn end_frame(&mut self) {
        if self.machine.ext.get::<HiddenFrames>().is_some() {
            return;
        }
        if self.home_vblanks > 0 {
            self.home_vblanks -= 1;
            if self.home_vblanks == 0 {
                self.hold_home(false);
            }
        }
        self.machine.end_frame(&mut self.limiter);
        self.pass_on_recorded();
    }

    fn reschedule(&mut self, core: usize) {
        let m = &mut self.machine;
        m.kernel.reschedule = false;
        m.kernel.reschedule(&mut m.timing, core, &mut self.cores[core].state);
        // On the console, taking and leaving an exception does that. A `strex` after the switch must not succeed.
        self.monitor.clear(core);
    }

    /// Another core may have ended or stopped the thread in this round. (The C++ runs it all the same.)
    fn may_still_run(&mut self, core: usize) -> bool {
        let runs = |m: &Machine| {
            let thread = m.kernel.thread_on(core).and_then(|thread| m.kernel.get::<Thread>(thread));
            thread.is_some_and(|thread| thread.status == ThreadStatus::Running && thread.unscheduled == 0)
        };
        if !runs(&self.machine) {
            self.machine.kernel.set_running_core(&mut self.machine.timing, core);
            self.reschedule(core);
        }
        runs(&self.machine)
    }

    fn idle_core(&mut self, core: usize, ticks: i64) {
        let idled = self.machine.timing.idle_slice(core, ticks);
        note_guest_slice(core, true, 0, 0, idled as u64);
    }

    /// Runs the thread of a core for up to `max` ticks and picks the next one if that is needed. Returns the ticks that
    /// passed, or nothing if emulation has to stop.
    fn run_core(&mut self, core: usize, max: i64, single_step: bool) -> Option<i64> {
        self.machine.kernel.set_running_core(&mut self.machine.timing, core);
        self.machine.pass_on_memory_changes();
        let changes = std::mem::take(&mut self.machine.kernel.code_changes);
        for &(addr, len) in &changes {
            self.cores.iter_mut().for_each(|core| core.cpu.invalidate_code(addr, len));
        }
        if !changes.is_empty() {
            // What was announced may be gone, for each process.
            self.watch.forget_processes();
        }
        let kernel = &mut self.machine.kernel;
        let (thread, process) = (kernel.thread_on(core)?, kernel.process_on(core)?);
        let (process_id, space) =
            kernel.get::<Process>(process).map(|process| (process.id, process.vm.space.clone()))?;
        // It may be gone once it has run.
        let running = kernel.get_mut::<Thread>(thread)?;
        let (thread_id, priority) = (running.id, running.priority);
        let debugger_steps = std::mem::take(&mut running.single_step);

        if self.watch.processes[core] != Some(process) {
            self.watch.processes[core] = Some(process);
            self.cores[core].cpu.switch_process(process_id, &space);
            self.watch_accesses(&space);
            self.announce_code(core, process);
        }
        self.watch.bad_access.store(0, Relaxed);
        self.machine.timing.begin_slice(core, max);
        let start = self.machine.timing.ticks_of(core);
        let slot = &mut self.cores[core];
        let mut env = Env {
            m: &mut self.machine,
            gdb: self.gdb.as_ref().filter(|gdb| gdb.is_connected()),
            core,
            bad_access: &self.watch.bad_access,
            broke: false,
        };
        let mut cx = RunContext { core, space: &space, monitor: &self.monitor, env: &mut env };
        let halt = if single_step || debugger_steps {
            slot.cpu.step(&mut slot.state, &mut cx)
        } else {
            slot.cpu.run(&mut slot.state, &mut cx)
        };
        let broke = env.broke;
        let ran = self.machine.timing.ticks_of(core) - start;
        note_guest_slice(core, false, thread_id, priority, ran as u64);

        if debugger_steps && let Some(gdb) = &mut self.gdb {
            gdb.step_done(thread);
        }
        let goes_on = self.handle_halt(core, halt, broke, &space);
        if !goes_on || self.machine.ext.get::<GuestFailure>().is_some() {
            return None;
        }
        self.machine.deliver_wakes();
        if self.machine.kernel.reschedule {
            self.reschedule(core);
        }
        Some(ran)
    }

    /// Tells the core which memory of the process has code or constants: the title's own, and that of the modules it has
    /// loaded. Homebrew may write to its code.
    fn announce_code(&mut self, core: usize, process: ObjId) {
        let Some(process) = self.machine.kernel.get::<Process>(process) else { return };
        for area in process.vm.areas() {
            let read_only = area.state == VmaState::Code && area.permissions & perm::WRITE == 0;
            let executable = area.permissions & perm::EXECUTE != 0;
            if area.backing.is_some() && (read_only || executable) {
                self.cores[core].cpu.code_loaded(&process.vm.space, area.base, area.size, read_only, executable);
            }
        }
    }

    /// Without the exception handler an access to an unmapped page is only logged, and reads zero.
    fn watch_accesses(&self, space: &AddressSpace) {
        if self.gdb.as_ref().is_some_and(|gdb| gdb.is_connected()) {
            // The debugger has a handler of its own there.
            return;
        }
        let bad_access = self.watch.bad_access.clone();
        space.set_watch_handler(self.machine.settings.enable_exception_handler.then(|| {
            Arc::new(move |_, _, kind| {
                let kind = if kind == AccessKind::Read { 1 } else { 2 };
                // The first one counts.
                _ = bad_access.compare_exchange(0, kind, Relaxed, Relaxed);
            }) as _
        }));
    }

    /// `false` if emulation has to stop.
    fn handle_halt(&mut self, core: usize, halt: Halt, broke: bool, space: &AddressSpace) -> bool {
        let bad_access = self.watch.bad_access.swap(0, Relaxed);
        let state = &self.cores[core].state;
        let thumb = state.ctx.cpsr & CPSR_THUMB != 0;
        let (kind, signal) = match halt {
            _ if broke => (ExceptionType::Break, None),
            _ if bad_access == 1 => (ExceptionType::UnmappedRead, Some(SIGSEGV)),
            _ if bad_access != 0 => (ExceptionType::UnmappedWrite, Some(SIGSEGV)),
            Halt::SliceEnd | Halt::Reschedule => return true,
            Halt::Breakpoint => {
                if let Some(gdb) = &mut self.gdb {
                    gdb.stop(SIGTRAP);
                }
                return false;
            }
            Halt::Fault { pc } => {
                let instruction = if thumb { read_thumb(space, pc) } else { space.try_read(pc).unwrap_or(0) };
                let kind = ExceptionType::of_fault(thumb, instruction);
                (kind, Some(if kind == ExceptionType::Break { SIGTRAP } else { SIGILL }))
            }
        };
        if let (Some(signal), Some(gdb)) = (signal, self.gdb.as_mut().filter(|gdb| gdb.is_connected())) {
            gdb.stop(signal);
            return false;
        }
        // What `svcBreak` said comes first in its report.
        let said = if broke { self.machine.ext.take::<GuestFailure>() } else { None };
        let kernel = &self.machine.kernel;
        let thread = kernel.thread_on(core).and_then(|thread| kernel.get::<Thread>(thread));
        let thread = thread.map(|thread| {
            let process = kernel.get::<Process>(thread.owner);
            let code = process.and_then(|process| kernel.get::<CodeSet>(process.code_set.id()));
            RunningThread { name: &thread.name, id: thread.id, process: code.map(|code| code.name.as_str()) }
        });
        match self.exceptions.raise(kind, thread, state, space) {
            Raised::Ignored => {
                if let Halt::Fault { pc } = halt {
                    // Or it would fail for ever, in no time.
                    let size = if thumb && !is_long_thumb(space, pc) { 2 } else { 4 };
                    self.cores[core].state.ctx.r[15] = pc.0.wrapping_add(size);
                }
                true
            }
            Raised::AlreadyStopped => false,
            Raised::Stop(report) => {
                let said = said.map(|said| said.1 + "\n\n").unwrap_or_default();
                self.failed = Some(GuestFailure(None, said + &report));
                false
            }
        }
    }

    fn tell_debugger(&mut self) {
        let (Some(gdb), Some(notes)) = (&mut self.gdb, self.machine.ext.get_mut::<DebugNotes>()) else { return };
        let DebugNotes { processes, threads, host_io } = std::mem::take(notes);
        threads.into_iter().for_each(|thread| gdb.thread_exited(thread));
        processes.into_iter().for_each(|process| gdb.process_exited(process));
        host_io.into_iter().for_each(|(process, request)| gdb.set_host_io(process, request));
    }
}

/// The first halfword of an instruction of four bytes says so.
fn is_long_thumb(space: &AddressSpace, pc: VAddr) -> bool {
    space.try_read::<u16>(pc).is_some_and(|first| first >> 11 >= 0b11101)
}
/// With the first halfword of a long one on top.
fn read_thumb(space: &AddressSpace, pc: VAddr) -> u32 {
    let first = u32::from(space.try_read::<u16>(pc).unwrap_or(0));
    if is_long_thumb(space, pc) {
        first << 16 | u32::from(space.try_read::<u16>(pc.offset(2)).unwrap_or(0))
    } else {
        first
    }
}
