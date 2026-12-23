// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/nce_host.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: the emulator's side of the runner: starts it, keeps the memory both share, tells it of changes to
//! the guest's address space and runs its cores.
//!
//! It knows nothing of the emulator: what it is told to map is a stretch of the descriptor it was started with.

use super::shared::{Control, Handover, MAX_CORES, MAX_OPS, PAGE, op, op_flag, runner_state};
use super::support::is_executable;
use super::sys::{self, Ended, SharedMemory, timer_now};
use cal3ds_mem::WriteGuardLayout;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64};
use std::time::{Duration, Instant};

/// How a run of a core ended. Times are in rounds of the clock the two sides share ([`Handover::clock`];
/// [`Host::ns_per_count`] says how long one is now).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stop {
    /// See [`stop`](super::shared::stop).
    pub reason: u32,
    pub arg: u32,
    pub arg2: u32,
    /// From the start of the run to its end.
    pub elapsed_counts: u64,
    /// Of that, the program's time: from when the runner read the clock for it, before it returned into the program, to
    /// when the stop was seen here.
    pub guest_counts: u64,
    /// The stop came through a stub, not a signal (much less of the stop is in `guest_counts`).
    pub via_stub: bool,
    /// The floating-point status register at the stop.
    pub fpscr: u32,
    /// Console cycles of the calls the runner answered itself on this core, in all so far.
    pub answered_cycles: u32,
}

/// What the runner answers supervisor calls from by itself in a run ([`Handover`] has the same): nothing, by default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Answers {
    /// The running thread's id, 0 if `GetThreadId` of the calling thread is not to be answered.
    pub current_thread_id: u32,
    /// Whether the thread handles noted ([`Host::note_thread_handle`]) are of the process that runs.
    pub thread_handles_usable: bool,
    /// For `GetSystemTick`: the guest's tick count when the run starts, and its ticks for a round of the clock and for a
    /// console cycle (0 ticks for a round: not answered).
    pub tick_base: u64,
    pub ticks_per_count: f64,
    pub ticks_per_cycle: f64,
    /// What a stop adds to the time measured for the program, in rounds of the clock.
    pub stop_overhead_counts: u32,
}

pub struct Options {
    pub runner: PathBuf,
    /// The guest's memory: maps are stretches of it.
    pub backing_fd: i32,
    pub backing_size: usize,
    pub num_cores: u32,
    /// Host processors the runner's thread for the programs may run on (a bit per processor), 0 for any.
    pub cpu_mask: u32,
    /// How long the emulator rests for the runner to carry out changes of the address space, at the least, before it
    /// sleeps in the kernel.
    pub spin: Duration,
    /// How the runner waits for the next run: watching for it this long, then at rest (its processor idle) for this many
    /// waits for an event, then asleep in the kernel. A wait for an event ends after 100 us at the latest, and sooner
    /// whenever anything else on the processor makes one (an interrupt, a write near the command word): tens of thousands
    /// a second in a game.
    pub watch_us: u32,
    pub rest_rounds: u32,
    /// The priority of the runner's thread for the programs (as `nice` has it): it works for a fraction of the time and is
    /// waited for whenever it does not get its processor.
    pub thread_nice: i32,
    /// Which stores into pages shown readable only have to be handed over, and where main and video memory are.
    pub guard: Option<WriteGuardLayout>,
}

/// A change to the guest's address space, see [`op`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Change {
    kind: u32,
    address: u32,
    length: u32,
    backing_offset: u32,
    flags: u32,
}

/// What the runner's thread and the changes to the address space have cost so far, for reports (the differences between
/// two of them).
#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub faults: u32,
    pub user_ms: u32,
    pub kernel_ms: u32,
    pub switches: u32,
    pub rests: u32,
    pub sleeps: u32,
    /// Accesses beside what the renderer keeps: see [`Watch`](super::shared::Watch).
    pub sites: u32,
    pub sites_dropped: u32,
    pub plain: u32,
    pub stores_beside: u32,
    pub loads_beside: u32,
    pub handed: u32,
    pub maps: u64,
    pub unmaps: u64,
    pub pages: u64,
    pub flushes: u64,
    /// In ticks of the host's generic timer.
    pub flush_time: u64,
}

#[derive(Default)]
struct Counts {
    maps: AtomicU64,
    unmaps: AtomicU64,
    pages: AtomicU64,
    flushes: AtomicU64,
    flush_time: AtomicU64,
}

/// No core's program runs.
const NO_CORE: u32 = u32::MAX;

pub struct Host {
    memory: SharedMemory,
    /// The runner's process, 0 once it is known to be over and nothing is left of it.
    pid: AtomicI32,
    dead: AtomicBool,
    ended: Mutex<Option<Ended>>,
    pending: Mutex<Vec<Change>>,
    /// Whether `pending` holds anything, to be seen without the lock.
    has_pending: AtomicBool,
    /// The core whose program runs now (one at a time).
    running_core: AtomicU32,
    spin: Duration,
    counts: Counts,
    /// What only the thread that runs the cores uses. Never waited for.
    runs: Mutex<Runs>,
}

struct Runs {
    clock: Clock,
    /// So many of the runs were not timed since the last measure.
    since_calibration: u32,
    /// How many runs there were (one in 64 is timed).
    count: u32,
    /// A nap was asked for and not yet taken back.
    napping: bool,
    handles_owner: u64,
    handles_next: usize,
}

/// The clock both sides time a run by: the rounds this side has watched runs for, so far; and how long one is.
struct Clock {
    rounds: u64,
    counts_per_ns: f64,
    ns_per_count: f64,
    first_calibration: bool,
    /// The host's generic timer: what a tick is, and what a read of it costs, in its ticks.
    timer_ns_per_count: f64,
    timer_read_counts: u64,
}

/// What a round of the clock takes is kept up with the time and rounds of a run that was timed, if it was long enough to
/// say, and otherwise, every so many runs, with a watch of nothing made for it (a few microseconds).
const CALIBRATION_ROUNDS: u64 = 4000;
const CALIBRATE_EVERY: u32 = 1024;

impl Clock {
    fn new(timer_ns_per_count: f64) -> Self {
        Self {
            rounds: 0,
            counts_per_ns: 0.4,
            ns_per_count: 2.5,
            first_calibration: true,
            timer_ns_per_count,
            timer_read_counts: 0,
        }
    }
    fn rounds_in(&self, ns: u64) -> u64 {
        (ns as f64 * self.counts_per_ns) as u64 + 1
    }
    /// `false` if the measure says nothing.
    fn keep_round_time(&mut self, timer_counts: u64, rounds: u64, weight: f64) -> bool {
        // What a read of the timer took itself is not the rounds' time.
        if rounds == 0 || timer_counts <= self.timer_read_counts {
            return false;
        }
        let ns = (timer_counts - self.timer_read_counts) as f64 * self.timer_ns_per_count / rounds as f64;
        if !(0.2..=200.0).contains(&ns) {
            return false;
        }
        // Moved part of the way: the processor's clock changes, and a measure something fell into (an interrupt, a line
        // taken by the other processor) says too much.
        self.ns_per_count = if self.first_calibration { ns } else { self.ns_per_count * (1.0 - weight) + ns * weight };
        self.counts_per_ns = 1.0 / self.ns_per_count;
        self.first_calibration = false;
        true
    }
}

/// The watch of a run: round after round, each looking whether the runner has set the status to `command` and writing the
/// clock on. Returns the rounds made in all (from `spins` on) when it has, or when there are `until` of them.
///
/// One function for every watch, never inlined: the rounds are the clock, and the ones that are timed to learn their
/// length ([`Host::calibrate`]) are to be the very same instructions.
#[inline(never)]
fn watch(hand: &Handover, command: u32, base: u64, mut spins: u64, until: u64) -> u64 {
    while spins < until {
        if hand.status.load(Acquire) == command {
            break;
        }
        spins += 1;
        hand.clock.store(base + spins, Relaxed);
        sys::relax();
    }
    spins
}

impl Host {
    /// Starts the runner and waits until it is ready. The reason if it cannot run here.
    pub fn start(options: &Options) -> Result<Self, String> {
        if options.num_cores == 0 || options.num_cores as usize > MAX_CORES {
            return Err("unsupported number of cores".into());
        }
        if !is_executable(&options.runner) {
            let error = std::io::Error::last_os_error();
            return Err(format!("no runner at {} ({error})", options.runner.display()));
        }
        let memory = SharedMemory::new().map_err(|error| format!("no shared memory: {error}"))?;
        fill(memory.control(), options)?;
        let pid = sys::spawn(&options.runner, memory.fd(), options.backing_fd)
            .map_err(|error| format!("the runner did not start: {error}"))?;
        let host = Self {
            memory,
            pid: AtomicI32::new(pid),
            dead: AtomicBool::new(false),
            ended: Mutex::new(None),
            pending: Mutex::default(),
            has_pending: AtomicBool::new(false),
            running_core: AtomicU32::new(NO_CORE),
            spin: options.spin,
            counts: Counts::default(),
            runs: Mutex::new(Runs {
                clock: Clock::new(1.0),
                since_calibration: 0,
                count: 0,
                napping: false,
                handles_owner: 0,
                handles_next: 0,
            }),
        };
        let control = host.control();

        // Until it says it is ready, gives up, or ends.
        let until = Instant::now() + Duration::from_secs(3);
        while control.runner_state.load(SeqCst) == runner_state::STARTING && host.alive() && Instant::now() <= until {
            sys::futex_wait(&control.runner_state, runner_state::STARTING, Duration::from_millis(20));
        }
        if control.runner_state.load(SeqCst) != runner_state::READY {
            return Err(host.why_not_ready());
        }
        let frequency = sys::TIMER_FREQUENCY.unwrap_or(control.counter_frequency.load(Relaxed));
        if frequency == 0 {
            return Err("the host's timer has no frequency".into());
        }
        {
            let mut runs = host.runs.lock();
            runs.clock.timer_ns_per_count = 1e9 / f64::from(frequency);
            // Twice: the first brings the lines and the code in.
            host.calibrate(&mut runs);
            runs.clock.first_calibration = true;
            host.calibrate(&mut runs);
        }
        // The runner reads them at each wait; until now it slept at once.
        control.watch_us.store(options.watch_us, Relaxed);
        control.rest_rounds.store(options.rest_rounds, SeqCst);
        Ok(host)
    }

    fn why_not_ready(&self) -> String {
        let mut why = String::from("the runner did not get ready");
        let message = self.message();
        if !message.is_empty() {
            why = why + ": " + &message;
        } else if self.is_dead() {
            why += &match *self.ended.lock() {
                Some(Ended::Signal(signal)) => format!(" (killed by signal {signal})"),
                Some(Ended::Exit(code)) => format!(" (it ended with {code})"),
                _ => " (it ended)".into(),
            };
        }
        why
    }

    pub fn control(&self) -> &Control {
        self.memory.control()
    }
    pub fn core(&self, index: usize) -> &super::shared::Core {
        &self.control().cores[index]
    }
    /// See [`feature`](super::shared::feature).
    pub fn features(&self) -> u32 {
        self.control().features.load(Relaxed)
    }
    pub fn timer_ns_per_count(&self) -> f64 {
        self.runs.lock().clock.timer_ns_per_count
    }
    /// How long a round of the clock a run is timed by is at present: the processor's clock changes.
    pub fn ns_per_count(&self) -> f64 {
        self.runs.lock().clock.ns_per_count
    }
    /// What the runner said when it gave up, if it did.
    pub fn message(&self) -> String {
        let bytes = self.control().message.iter().map(|byte| byte.load(Relaxed)).take_while(|byte| *byte != 0);
        String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
    }

    // Changes to the guest's address space. Kept until `flush`, unless a core is running: then at once, so that the
    // program sees them as soon as the emulator does. From any thread.

    pub fn map(&self, address: u32, backing_offset: u32, length: u32, writable: bool) {
        self.counts.maps.fetch_add(1, Relaxed);
        self.counts.pages.fetch_add((length / PAGE).into(), Relaxed);
        let flags = if writable { op_flag::WRITABLE } else { 0 };
        self.queue(Change { kind: op::MAP, address, length, backing_offset, flags });
    }
    pub fn unmap(&self, address: u32, length: u32) {
        self.counts.unmaps.fetch_add(1, Relaxed);
        self.counts.pages.fetch_add((length / PAGE).into(), Relaxed);
        self.queue(Change { kind: op::UNMAP, address, length, ..Change::default() });
    }
    pub fn invalidate(&self, address: u32, length: u32) {
        self.queue(Change { kind: op::INVALIDATE, address, length, ..Change::default() });
    }
    /// The instruction word `was` at `address` is `word` in the runner's copy of the code from now on (where `was` is
    /// still there).
    pub fn replace(&self, address: u32, was: u32, word: u32) {
        self.queue(Change { kind: op::REPLACE, address, length: was, backing_offset: word, flags: 0 });
    }
    /// The instruction word `was` at `address` is a write of the floating-point status and control register: from now on
    /// it stops the program in front of it where it asks for short vectors ([`VECTOR_MODE`](super::shared::stop::VECTOR_MODE)), which the host would
    /// leave out without a word.
    pub fn catch_fpscr_write(&self, address: u32, was: u32) {
        let flags = op_flag::FPSCR_WRITE;
        self.queue(Change { kind: op::REPLACE, address, length: was, backing_offset: 0, flags });
    }
    /// Nothing is mapped any more. What was kept so far is dropped.
    pub fn reset(&self) {
        let mut pending = self.pending.lock();
        pending.clear();
        self.queue_locked(&mut pending, Change { kind: op::RESET, ..Change::default() });
    }
    fn queue(&self, change: Change) {
        let mut pending = self.pending.lock();
        // Each core of the console passes on the same change of the code.
        if change.kind != op::INVALIDATE || pending.last() != Some(&change) {
            self.queue_locked(&mut pending, change);
        }
    }
    fn queue_locked(&self, pending: &mut Vec<Change>, change: Change) {
        pending.push(change);
        // Sequentially consistent, with `run`: either it sees this, or this sees that a core runs.
        self.has_pending.store(true, SeqCst);
        // The program may be running: it sees the change now, as the emulator's own code would.
        if self.running_core.load(SeqCst) != NO_CORE || pending.len() >= MAX_OPS {
            self.flush_locked(pending);
        }
    }

    /// Hands the runner the changes kept so far and waits until they are in place. `false` if the runner is gone or
    /// refused one.
    pub fn flush(&self) -> bool {
        // Before every run: nothing kept is the usual case, and needs no lock to see.
        if !self.has_pending.load(SeqCst) {
            return !self.is_dead();
        }
        self.flush_locked(&mut self.pending.lock())
    }
    fn flush_locked(&self, pending: &mut Vec<Change>) -> bool {
        if pending.is_empty() {
            return !self.is_dead();
        }
        let done = self.alive() && self.hand_over(pending);
        pending.clear();
        // Only now: who looks at it without the lock must not start a run while another thread still hands them over.
        self.has_pending.store(false, SeqCst);
        done
    }
    fn hand_over(&self, changes: &[Change]) -> bool {
        let control = self.control();
        let failed_before = control.ops_failed.load(Relaxed);
        let flush_start = timer_now();
        self.counts.flushes.fetch_add(1, Relaxed);
        for part in changes.chunks(MAX_OPS) {
            for (op, change) in control.ops.iter().zip(part) {
                op.kind.store(change.kind, Relaxed);
                op.address.store(change.address, Relaxed);
                op.length.store(change.length, Relaxed);
                op.backing_offset.store(change.backing_offset, Relaxed);
                op.flags.store(change.flags, Relaxed);
            }
            control.ops_count.store(part.len() as u32, Relaxed);
            let request = control.ops_request.load(Relaxed).wrapping_add(1);
            control.ops_request.store(request, SeqCst);
            sys::futex_wake(&control.ops_request);
            // By the system's clock: a flush is rare and takes far longer than a read of it.
            let rest_until = Instant::now() + self.spin;
            loop {
                let done = control.ops_done.load(SeqCst);
                if done == request {
                    break;
                }
                if Instant::now() < rest_until {
                    sys::rest_while(&control.ops_done, done);
                    continue;
                }
                sys::futex_wait(&control.ops_done, done, Duration::from_millis(20));
                if control.ops_done.load(SeqCst) != request && !self.alive() {
                    return false;
                }
            }
        }
        self.counts.flush_time.fetch_add(timer_now() - flush_start, Relaxed);
        control.ops_failed.load(Relaxed) == failed_before
    }

    /// Runs the core from the registers in its block until it stops, or for about `budget_ns` of host time, after which it
    /// is told to stop. `None` if the runner is gone: nothing in the core's block is to be trusted then.
    ///
    /// The calling thread watches the run without resting: the stop is seen at once, its rounds are the clock the run is
    /// timed by, and the system sees the thread at work for as long as the program runs.
    pub fn run(&self, index: usize, budget_ns: u64, answers: &Answers) -> Option<Stop> {
        if self.is_dead() {
            return None;
        }
        let runs = &mut *self.runs.lock();
        let control = self.control();
        let hand = &control.hand;
        let command = hand.command.load(Relaxed).wrapping_add(1);
        if std::mem::take(&mut runs.napping) {
            // A nap not begun by now is not to begin: this thread is back.
            control.nap_us.store(0, Relaxed);
        }
        runs.since_calibration += 1;
        if runs.since_calibration >= CALIBRATE_EVERY {
            self.calibrate(runs);
        }
        // All of this is on the line the command is on: one line goes to the runner for a run.
        hand.current_thread_id.store(answers.current_thread_id, Relaxed);
        hand.thread_handles_usable.store(answers.thread_handles_usable.into(), Relaxed);
        hand.tick_base.store(answers.tick_base, Relaxed);
        hand.ticks_per_count_q16.store((answers.ticks_per_count * 65536.0) as u32, Relaxed);
        hand.ticks_per_cycle_q16.store((answers.ticks_per_cycle * 65536.0) as u32, Relaxed);
        hand.stop_overhead_counts.store(answers.stop_overhead_counts, Relaxed);
        self.running_core.store(index as u32, SeqCst);
        // A change another thread queued just before it could see the run.
        if self.has_pending.load(SeqCst) {
            self.flush();
        }

        // How long a round is, is known from timing one run in 64 (where that is long enough to say), and a watch of
        // nothing otherwise.
        let base = runs.clock.rounds;
        hand.command_at.store(base, Relaxed);
        hand.clock.store(base, Relaxed);
        hand.core.store(index as u32, Relaxed);
        runs.count = runs.count.wrapping_add(1);
        let timed_from = (runs.count & 63 == 0).then(timer_now);
        hand.command.store(command, SeqCst);
        // The runner may be at rest, waiting for an event: one is sent.
        sys::send_event();
        if hand.runner_waiting.load(SeqCst) != 0 {
            sys::futex_wake(&hand.command);
        }
        // When the run is told to end; and again every 30 us from then on while the stop does not come, since the signal is
        // lost where it meets the runner answering a call itself. Whether the runner is still there is looked at every
        // 20 ms of that.
        let mut next_signal = runs.clock.rounds_in(budget_ns);
        let again = runs.clock.rounds_in(30_000);
        let look_every = runs.clock.rounds_in(20_000_000);
        let mut next_look = next_signal + look_every;
        let mut spins = 0;
        let ended = loop {
            spins = watch(hand, command, base, spins, next_signal);
            if hand.status.load(Acquire) == command {
                break false;
            }
            self.send_preempt(command);
            next_signal = spins + again;
            if spins >= next_look {
                next_look = spins + look_every;
                if !self.alive() {
                    break true;
                }
            }
        };
        if let Some(from) = timed_from
            && spins >= CALIBRATION_ROUNDS
            && runs.clock.keep_round_time(timer_now() - from, spins, 0.25)
        {
            runs.since_calibration = 0;
        }
        let now = base + spins;
        runs.clock.rounds = now;
        self.running_core.store(NO_CORE, Release);
        if ended {
            return None;
        }
        let entered = hand.entered_at.load(Relaxed);
        Some(Stop {
            reason: hand.stop_reason.load(Relaxed),
            arg: hand.stop_arg.load(Relaxed),
            arg2: hand.stop_arg2.load(Relaxed),
            elapsed_counts: spins,
            guest_counts: if (base..now).contains(&entered) { now - entered } else { 0 },
            via_stub: hand.stopped_in_stub.load(Relaxed) != 0,
            fpscr: hand.stop_fpscr.load(Relaxed),
            // On a line the runner only writes when it answers a call itself.
            answered_cycles: control.cores[index].answered_cycles.load(Relaxed),
        })
    }

    /// The watch with nothing to see (no command is out), between two reads of the timer: the clock moves on by its rounds,
    /// which no run minds. The read before them says what a read costs now.
    fn calibrate(&self, runs: &mut Runs) {
        let hand = &self.control().hand;
        let never = hand.status.load(Relaxed).wrapping_add(1);
        let before = timer_now();
        let start = timer_now();
        let spins = watch(hand, never, runs.clock.rounds, 0, CALIBRATION_ROUNDS);
        let end = timer_now();
        runs.clock.rounds += spins;
        runs.clock.timer_read_counts = start - before;
        runs.since_calibration = 0;
        runs.clock.keep_round_time(end - start, spins, 0.5);
    }

    fn send_preempt(&self, command: u32) {
        let hand = &self.control().hand;
        hand.preempt_command.store(command, SeqCst);
        let pid = self.pid.load(Relaxed);
        if pid > 0 {
            sys::send_preempt(pid, hand.thread_id.load(Relaxed));
        }
    }
    /// Ends the core's current run soon, if it is running. From any thread.
    pub fn preempt(&self, index: usize) {
        if self.is_running(index) && !self.is_dead() {
            // Should that core's run have just ended and another's begun, that one ends early: no harm.
            self.send_preempt(self.control().hand.command.load(SeqCst));
        }
    }
    pub fn is_running(&self, index: usize) -> bool {
        self.running_core.load(Acquire) == index as u32
    }

    /// The thread that runs the cores is about to wait: the runner's thread, if it is at rest, sleeps in the kernel for a
    /// little less, and is at rest again when this one is back. From that thread, between runs.
    pub fn nap(&self, wait: Duration) {
        // Awake again this long before this thread is, to be at rest when the next command comes; and not worth it for
        // less than that again.
        const AHEAD_US: u32 = 400;
        let us = u32::try_from(wait.as_micros()).unwrap_or(u32::MAX);
        if self.is_dead() || us < 3 * AHEAD_US {
            return;
        }
        let control = self.control();
        control.nap_us.store(us - AHEAD_US, Relaxed);
        control.nap_seq.fetch_add(1, SeqCst);
        self.runs.lock().napping = true;
        sys::send_event();
    }

    /// Whether the runner was found gone. [`Self::alive`] looks.
    pub fn is_dead(&self) -> bool {
        self.dead.load(Acquire)
    }
    /// Whether the runner is still there.
    pub fn alive(&self) -> bool {
        let mut ended = self.ended.lock();
        if self.is_dead() {
            return false;
        }
        if self.control().runner_state.load(SeqCst) == runner_state::FAILED {
            self.dead.store(true, Release);
            return false;
        }
        *ended = sys::wait_for(self.pid.load(Relaxed), false);
        if ended.is_some() {
            // The number may be somebody else's from now on.
            self.pid.store(0, Relaxed);
            self.dead.store(true, Release);
        }
        ended.is_none()
    }

    /// Whether the runner's thread for the programs is asleep in the kernel (it rested its time out without a run).
    pub fn is_runner_asleep(&self) -> bool {
        self.control().hand.runner_waiting.load(SeqCst) != 0
    }
    /// How fast the processor of the runner's thread for the programs ran when it last measured it, in cycles a nanosecond
    /// (its clock in GHz). `None` before the first measure.
    pub fn runner_speed(&self) -> Option<f64> {
        // Steps a tick of the generic timer, times 256, of a loop of one cycle a step.
        let control = self.control();
        let steps = f64::from(control.hand.speed_q8.load(Relaxed)) / 256.0;
        let speed = steps * f64::from(control.counter_frequency.load(Relaxed)) / 1e9;
        (speed > 0.0).then_some(speed)
    }
    /// What one read of the host's timer costs the runner, in nanoseconds: a few where the processor does it, hundreds
    /// where the kernel does it for a 32-bit program.
    pub fn runner_timer_read_ns(&self) -> u32 {
        self.control().hand.counter_read_ns.load(Relaxed)
    }
    pub fn words_replaced(&self) -> u32 {
        self.control().words_replaced.load(Relaxed)
    }
    pub fn fpscr_writes_caught(&self) -> u32 {
        self.control().fpscr_sites.load(Relaxed)
    }
    /// How many changes of the address space the runner refused.
    pub fn failed_changes(&self) -> u32 {
        self.control().ops_failed.load(Relaxed)
    }
    /// Checking aid: ends the runner as a crash would. It is found gone at the next run.
    pub fn end_runner_for_test(&self) {
        let pid = self.pid.load(Relaxed);
        if pid > 0 && !self.is_dead() {
            sys::kill(pid);
        }
    }

    pub fn usage(&self) -> Usage {
        let Control { hand, watch, .. } = self.control();
        let get = |word: &AtomicU32| word.load(Relaxed);
        Usage {
            faults: get(&hand.usage_faults),
            user_ms: get(&hand.usage_user_ms),
            kernel_ms: get(&hand.usage_kernel_ms),
            switches: get(&hand.usage_switches),
            rests: get(&hand.rests_done),
            sleeps: get(&hand.sleeps_done),
            sites: get(&watch.sites),
            sites_dropped: get(&watch.sites_dropped),
            plain: get(&watch.plain),
            stores_beside: get(&watch.stores_beside),
            loads_beside: get(&watch.loads_beside),
            handed: get(&watch.handed),
            maps: self.counts.maps.load(Relaxed),
            unmaps: self.counts.unmaps.load(Relaxed),
            pages: self.counts.pages.load(Relaxed),
            flushes: self.counts.flushes.load(Relaxed),
            flush_time: self.counts.flush_time.load(Relaxed),
        }
    }

    /// The id the emulator's kernel gave for a thread handle, for the runner to answer with from now on. `owner` says whose
    /// handles they are and until when (a number that changes when a handle of that process closes): a handle of another
    /// owner drops those kept. Only between runs: the runner reads them while a program runs.
    pub fn note_thread_handle(&self, owner: u64, handle: u32, id: u32) {
        let runs = &mut *self.runs.lock();
        let entries = &self.control().thread_handles;
        if owner != runs.handles_owner {
            entries.as_flattened().iter().for_each(|word| word.store(0, Relaxed));
            (runs.handles_owner, runs.handles_next) = (owner, 0);
        }
        if handle == 0 || id == 0 {
            return;
        }
        let entry = entries.iter().find(|entry| entry[0].load(Relaxed) == handle).unwrap_or_else(|| {
            let next = runs.handles_next;
            runs.handles_next = (next + 1) % entries.len();
            &entries[next]
        });
        entry[0].store(handle, Relaxed);
        entry[1].store(id, Relaxed);
    }
    /// Whether the handles kept are of `owner`.
    pub fn has_thread_handles_of(&self, owner: u64) -> bool {
        self.runs.lock().handles_owner == owner
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let pid = self.pid.load(Relaxed);
        if pid <= 0 {
            return;
        }
        let control = self.control();
        control.runner_state.store(runner_state::FAILED, SeqCst);
        sys::futex_wake(&control.hand.command);
        sys::kill(pid);
        sys::wait_for(pid, true);
    }
}

fn fill(control: &Control, options: &Options) -> Result<(), String> {
    // Everything else starts at zero.
    let set = |word: &AtomicU32, value: u32| word.store(value, Relaxed);
    let size = |bytes: usize| u32::try_from(bytes).map_err(|_| "too much memory for a 32-bit process".to_string());
    set(&control.magic, super::shared::MAGIC);
    set(&control.version, super::shared::VERSION);
    set(&control.runner_state, runner_state::STARTING);
    set(&control.num_cores, options.num_cores);
    set(&control.backing_size, size(options.backing_size)?);
    set(&control.cpu_mask, options.cpu_mask);
    control.thread_nice.store(options.thread_nice, Relaxed);
    if let Some(guard) = &options.guard {
        let watch = &control.watch;
        let pages = |bytes: usize| size(bytes).map(|bytes| bytes / PAGE);
        set(&watch.guard_offset, size(guard.offset)?);
        set(&watch.guard_pages, size(guard.pages)?);
        if (guard.edge_slots, guard.edge_probes) == (super::shared::EDGE_SLOTS, super::shared::EDGE_PROBES) {
            set(&watch.edge_offset, size(guard.edge_offset)?);
        }
        set(&watch.fcram_page, pages(guard.fcram_offset)?);
        set(&watch.fcram_pages, pages(guard.fcram_size)?);
        set(&watch.vram_page, pages(guard.vram_offset)?);
        set(&watch.vram_pages, pages(guard.vram_size)?);
        set(&watch.linear_address, guard.linear_address);
        set(&watch.linear_pages, guard.linear_size / PAGE);
        set(&watch.new_linear_address, guard.new_linear_address);
        set(&watch.new_linear_pages, guard.new_linear_size / PAGE);
        set(&watch.vram_address, guard.vram_address);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_length_of_a_round() {
        let mut clock = Clock::new(52.0);
        clock.timer_read_counts = 2;
        // 4000 rounds in 192 ticks of 52 ns.
        assert!(clock.keep_round_time(194, 4000, 0.5));
        assert_eq!(clock.ns_per_count, 192.0 * 52.0 / 4000.0);
        assert_eq!(clock.rounds_in(1000), (1000.0 / clock.ns_per_count) as u64 + 1);
        let before = clock.ns_per_count;
        // Half of the way, then a quarter.
        assert!(clock.keep_round_time(386, 4000, 0.5));
        assert!((clock.ns_per_count - before * 1.5).abs() < 1e-9);
        assert!(clock.keep_round_time(194, 4000, 0.25));
        assert!((clock.ns_per_count - before * 1.375).abs() < 1e-9);
        assert!((clock.counts_per_ns * clock.ns_per_count - 1.0).abs() < 1e-12);
        // What cannot be is left out: no longer than the read itself, no rounds, far too short and far too long.
        let kept = clock.ns_per_count;
        for (ticks, rounds) in [(2, 4000), (100, 0), (3, 4000), (100_000, 4)] {
            assert!(!clock.keep_round_time(ticks, rounds, 0.5));
        }
        assert_eq!(clock.ns_per_count, kept);
    }

    #[test]
    fn a_runner_that_is_not_there() {
        let options = Options {
            runner: "/no/such/runner".into(),
            backing_fd: -1,
            backing_size: 4096,
            num_cores: 2,
            cpu_mask: 0,
            spin: Duration::from_micros(50),
            watch_us: 10,
            rest_rounds: 20_000,
            thread_nice: -10,
            guard: None,
        };
        assert!(Host::start(&options).err().unwrap().starts_with("no runner at /no/such/runner"));
        for num_cores in [0, 5] {
            let options = Options { num_cores, runner: options.runner.clone(), ..options };
            assert_eq!(Host::start(&options).err().unwrap(), "unsupported number of cores");
        }
    }
}
