// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the thread that runs the programs of all cores, one at a time as the emulator asks: how it
//! enters a program, why it stops, and how it waits meanwhile.

use super::asm::{FAST_SAVE, RESUME, STUB_CORE, STUB_STACK, nce_restorer, nce_try_copy, nce_try_copy_end};
use super::insn::{condition_holds, is_breakpoint, is_fpscr_write};
use super::space::{PRIVATE, page};
use super::{access, filter, nr, sites, sys};
use crate::shared::*;
use core::cell::Cell;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering::*};

const SIG_ENTER: u32 = nr::SIGUSR1;
const SIG_PREEMPT: u32 = nr::SIGUSR2;

// ---- Signal frames (arm64 kernels' 32-bit frames, which are those of 32-bit kernels) ----

#[repr(C)]
pub struct SigInfo {
    _numbers: [u32; 3],
    /// The address of a fault; for SIGSYS the call's
    address: u32,
    /// For SIGSYS the call's number
    call: u32,
}

#[repr(C)]
pub struct UContext {
    _head: [u32; 5],
    _trap_no: u32,
    _error_code: u32,
    _oldmask: u32,
    r: [u32; 16],
    cpsr: u32,
    _fault_address: u32,
    _sigmask: [u32; 2],
    _unused: [u32; 30],
    vfp: VfpFrame,
}

#[repr(C, align(8))]
struct VfpFrame {
    magic: u32,
    _size: u32,
    registers: [u32; 64],
    fpscr: u32,
}
const VFP_MAGIC: u32 = 0x5646_5001;

const _: () = {
    assert!(offset_of!(UContext, _trap_no) == 20);
    assert!(offset_of!(UContext, _sigmask) == 104);
    assert!(offset_of!(UContext, vfp) == 232);
    assert!(offset_of!(VfpFrame, fpscr) == 264);
    assert!(size_of::<ThreadInfo>() <= INFO_SIZE as usize);
};

const THUMB: u32 = 0x20;
const USER_MODE: u32 = 0x10;
/// Flags, the saturation and greater-or-equal bits
const PROGRAMS_FLAGS: u32 = 0xF80F_0000;

// ---- The thread ----

const ALT_STACK_SIZE: u32 = 0x10000;
const THREAD_STACK_SIZE: u32 = 0x20000;
const THREAD_MAGIC: u32 = 0x5243_4E45;
/// What is kept free of the signal stack for [`ThreadInfo`]
const INFO_SIZE: u32 = 64;

/// At the bottom of the thread's signal stack, which is aligned to its size: what the handler finds by its own stack
/// pointer.
struct ThreadInfo {
    magic: u32,
    /// The top of the thread's own stack, free once it is in the program: where a stub's call runs
    stack_top: u32,
    /// The core whose program the thread runs now
    core: Cell<&'static Core>,
    entered: Cell<bool>,
    tls: Cell<Option<u32>>,
    /// The clock ([`Handover::clock`]) when the program was last returned into
    entered_at: Cell<u64>,
    /// The core's count of answered calls' cycles when the program was last returned into
    cycles_at_entry: Cell<u32>,
    /// The emulator's signal to end the run came while the runner's own code ran for a call it answers itself: the
    /// next such call is handed over instead, which ends the run. (Set by the handler, so an atomic.)
    preempt_pending: AtomicU32,
}

static STUB_THREAD: AtomicPtr<ThreadInfo> = AtomicPtr::new(core::ptr::null_mut());

/// The time, in rounds of the emulator's watch of the runs ([`Handover::clock`]): a read of memory, where a read of
/// the host's timer is done by the kernel at fifty times the cost.
fn time_now() -> u64 {
    // (two words here, written as one by the emulator: read again if the upper one moved)
    let [low, high] = sys::halves(&sys::control().hand.clock);
    loop {
        let before = high.load(Acquire);
        let now = low.load(Acquire);
        if high.load(Relaxed) == before {
            return u64::from(before) << 32 | u64::from(now);
        }
    }
}

impl ThreadInfo {
    /// `core` runs next: what is the same whichever way its program is returned into.
    fn resume(&self, core: &'static Core) {
        self.core.set(core);
        let tls = core.tpidr_uro.load(Relaxed);
        if self.tls.get() != Some(tls) {
            self.tls.set(Some(tls));
            sys::set_tls(tls);
        }
        // The next stub's call is to find this core's block
        STUB_CORE.store(core::ptr::from_ref(core).cast_mut(), Relaxed);
        STUB_THREAD.store(core::ptr::from_ref(self).cast_mut(), Relaxed);
        STUB_STACK.store(self.stack_top, Relaxed);
        // When the program ran again, and how long that took from the emulator's command
        let now = time_now();
        self.entered_at.set(now);
        self.cycles_at_entry.set(core.answered_cycles.load(Relaxed));
        self.preempt_pending.store(0, Relaxed);
        let waited = now.saturating_sub(sys::long(&sys::control().hand.command_at));
        sys::set_long(&core.resume_wait_sum, sys::long(&core.resume_wait_sum) + waited);
        sys::count(&core.resumes, 1);
    }

    /// The program stopped for this: says so, and waits for what runs next, which may be another core's program.
    fn stop(&self, reason: u32, argument: u32, argument2: u32, in_stub: bool) -> &'static Core {
        let hand = &sys::control().hand;
        hand.stopped_in_stub.store(in_stub.into(), Relaxed);
        hand.stop_reason.store(reason, Relaxed);
        hand.stop_arg.store(argument, Relaxed);
        hand.stop_arg2.store(argument2, Relaxed);
        sys::set_long(&hand.entered_at, self.entered_at.get());
        // When the stop was is when the emulator sees this (it watches the run without resting): the clock is not
        // read here, which would fetch its line from the emulator's processor a second time.
        let command = hand.command.load(Acquire);
        hand.status.store(command, SeqCst);
        wait_command(command)
    }
}

impl UContext {
    fn vfp(&mut self) -> &mut VfpFrame {
        if self.vfp.magic != VFP_MAGIC {
            sys::fail("nce: no floating-point state in the signal frame", self.vfp.magic);
        }
        &mut self.vfp
    }

    /// The registers the core's block holds become those the kernel returns to.
    fn load(&mut self, core: &'static Core, thread: &ThreadInfo) {
        for (to, from) in self.r.iter_mut().zip(&core.regs) {
            *to = from.load(Relaxed);
        }
        self.cpsr = core.cpsr.load(Relaxed) & (PROGRAMS_FLAGS | THUMB) | USER_MODE;
        let vfp = self.vfp();
        for (to, from) in vfp.registers.iter_mut().zip(core.vfp.iter().flat_map(sys::halves)) {
            *to = from.load(Relaxed);
        }
        vfp.fpscr = core.fpscr.load(Relaxed);
        sys::set_urw(core.tpidr_urw.load(Relaxed));
        thread.resume(core);
    }

    fn save(&mut self, core: &Core) {
        for (from, to) in self.r.iter().zip(&core.regs) {
            to.store(*from, Relaxed);
        }
        core.cpsr.store(self.cpsr & (PROGRAMS_FLAGS | THUMB) | USER_MODE, Relaxed);
        for (from, to) in self.vfp.registers.iter().zip(core.vfp.iter().flat_map(sys::halves)) {
            to.store(*from, Relaxed);
        }
        core.fpscr.store(self.vfp.fpscr, Relaxed);
        sys::control().hand.stop_fpscr.store(self.vfp.fpscr, Relaxed);
        core.tpidr_urw.store(sys::urw(), Relaxed);
    }
}

// ---- Waiting for a command ----

/// What one read of the timer takes this program, in its ticks, and how many rounds of watching for a command the
/// processor makes in a microsecond at the clock it started with (both measured at the start)
pub static COUNTER_READ_COUNTS: AtomicU32 = AtomicU32::new(0);
pub static WATCH_ROUNDS_PER_US: AtomicU32 = AtomicU32::new(500);

/// Watches a word for so many rounds, while it is `seen`.
pub fn watch_word(word: &AtomicU32, seen: u32, rounds: u32) {
    for _ in 0..rounds {
        if word.load(Acquire) != seen {
            break;
        }
        sys::relax();
    }
}

/// How fast this processor runs now, for the emulator ([`Handover::speed_q8`]): measured every 256th wait for a
/// command (a few times a second to a few hundred), with a loop of 16384 steps that each wait for the one before
/// (about 7 us at full speed, while the emulator is busy with the stop just handed over), timed by the host's timer.
fn measure_speed(hand: &Handover) {
    static WAITS: AtomicU32 = AtomicU32::new(0);
    static LAST: AtomicU32 = AtomicU32::new(0);
    static MEASURES: AtomicU32 = AtomicU32::new(0);
    const STEPS: u32 = 16384;
    sys::count(&WAITS, 1);
    if WAITS.load(Relaxed) & 0xFF != 1 {
        return;
    }
    let start = sys::counter();
    unsafe { core::arch::asm!("2: subs {0}, {0}, #1", "bne 2b", inout(reg) STEPS => _, options(nomem, nostack)) };
    let took = (sys::counter() - start).saturating_sub(COUNTER_READ_COUNTS.load(Relaxed).into());
    if (1..0x10000).contains(&took) {
        // The better of the last two: a measure an interrupt fell into says too little
        let speed = STEPS * 256 / took as u32;
        hand.speed_q8.store(speed.max(LAST.load(Relaxed)), Relaxed);
        LAST.store(speed, Relaxed);
    }
    // And every fiftieth time, what the kernel counts for this thread
    sys::count(&MEASURES, 1);
    if MEASURES.load(Relaxed).is_multiple_of(50) {
        let mut usage = [0u32; 18];
        if unsafe { sys::call(nr::GETRUSAGE, [nr::RUSAGE_THREAD, usage.as_mut_ptr() as u32, 0, 0, 0, 0]) } == 0 {
            let [user_s, user_us, kernel_s, kernel_us, _, _, _, _, minor, major, ..] = usage;
            let ms = |s: u32, us: u32| s.wrapping_mul(1000).wrapping_add(us / 1000);
            hand.usage_faults.store(minor.wrapping_add(major), Relaxed);
            hand.usage_user_ms.store(ms(user_s, user_us), Relaxed);
            hand.usage_kernel_ms.store(ms(kernel_s, kernel_us), Relaxed);
            hand.usage_switches.store(usage[17], Relaxed);
        }
    }
}

/// Asleep in the kernel until there is another command than `served`, `us` microseconds at the most if given
fn sleep(hand: &Handover, served: u32, us: Option<u32>) {
    hand.runner_waiting.store(1, SeqCst);
    if hand.command.load(SeqCst) == served {
        sys::count(&hand.sleeps_done, 1);
        sys::futex_wait(&hand.command, served, us);
    }
    hand.runner_waiting.store(0, SeqCst);
}

/// Waits until the emulator gives something new to run, after the command `served`, and returns the core it is of.
/// In three steps, each for as long as the emulator says: watching the command word (most commands come within
/// microseconds, the emulator having only a supervisor call to answer); then at rest, each wait for an event ending
/// when the word is written or at the kernel's next event, 100 us later at the most (the processor idles meanwhile,
/// and the thread is there within a microsecond); then asleep in the kernel, from which it takes tens of
/// microseconds to run again. Nothing here reads the timer: the kernel does that read for a 32-bit program, and a
/// wait for an event after a return from the kernel does not wait.
fn wait_command(served: u32) -> &'static Core {
    static NAP_SEEN: AtomicU32 = AtomicU32::new(0);
    let control = sys::control();
    let hand = &control.hand;
    measure_speed(hand);
    let rounds = control.watch_us.load(Relaxed).wrapping_mul(WATCH_ROUNDS_PER_US.load(Relaxed));
    watch_word(&hand.command, served, rounds);
    // (Nothing but reads and the wait in a round: clearing the monitor the read set, or a store, is an event to this
    // processor itself, and the next wait would not wait.)
    let mut rested = 0;
    for _ in 0..control.rest_rounds.load(Relaxed) {
        // The emulator may say it is about to wait for long itself: asleep meanwhile, for a little less than that
        let nap = control.nap_seq.load(Acquire);
        if nap != NAP_SEEN.load(Relaxed) {
            NAP_SEEN.store(nap, Relaxed);
            let us = control.nap_us.load(Relaxed);
            if us != 0 {
                sleep(hand, served, Some(us));
            }
        }
        if sys::load_watched(&hand.command) != served {
            break;
        }
        sys::wait_for_event();
        rested += 1;
    }
    sys::clear_watch();
    if rested != 0 {
        // (not written otherwise: the emulator has this line's neighbour to read just now)
        sys::count(&hand.rests_done, rested);
    }
    while hand.command.load(Acquire) == served {
        sleep(hand, served, None);
    }
    if control.runner_state.load(Acquire) != runner_state::READY {
        sys::exit_group(0);
    }
    let index = hand.core.load(Relaxed);
    let cores = &control.cores[..(control.num_cores.load(Relaxed) as usize).min(MAX_CORES)];
    match cores.get(index as usize) {
        Some(core) => core,
        None => sys::fail("nce: a run of a core that is not there", index),
    }
}

// ---- Calls the runner answers itself ----

const SVC_GET_THREAD_ID: u32 = 0x37;
const SVC_GET_SYSTEM_TICK: u32 = 0x28;
const HANDLE_CURRENT_THREAD: u32 = 0xFFFF_8000;
/// What the emulator's kernel counts for them, and for the call's way in and out, whose few instructions take no
/// time here
const CYCLES_OF_A_CALL: u32 = 150;
const CYCLES_GET_THREAD_ID: u32 = 677 + CYCLES_OF_A_CALL;
const CYCLES_GET_SYSTEM_TICK: u32 = 340 + CYCLES_OF_A_CALL;

/// Answers the supervisor call `number` without a stop where the answer is known here: the id of a thread, and the
/// emulated tick count (each as the emulator's kernel would, its cost in console cycles counted). Returns what the
/// program's r0 and r1 become; it then goes on past the call.
fn answer(core: &Core, thread: &ThreadInfo, number: u32, r1: u32) -> Option<(u32, u32)> {
    // (The emulator asked for the run to end while such a call was answered: this one ends it)
    if thread.preempt_pending.load(Relaxed) != 0 {
        return None;
    }
    let control = sys::control();
    let hand = &control.hand;
    let answer = match number {
        SVC_GET_THREAD_ID => {
            let id = if r1 == HANDLE_CURRENT_THREAD {
                hand.current_thread_id.load(Relaxed)
            } else if hand.thread_handles_usable.load(Relaxed) != 0 && r1 != 0 {
                // Of another handle, where the emulator's kernel answered for it before
                control.thread_handles.iter().find(|[handle, _]| handle.load(Relaxed) == r1)?[1].load(Relaxed)
            } else {
                0
            };
            if id == 0 {
                return None;
            }
            sys::count(&core.answered_cycles, CYCLES_GET_THREAD_ID);
            (0, id) // success
        }
        SVC_GET_SYSTEM_TICK => {
            let per_count = hand.ticks_per_count_q16.load(Relaxed);
            if per_count == 0 {
                return None;
            }
            sys::count(&core.answered_cycles, CYCLES_GET_SYSTEM_TICK);
            // What the emulator will count for this run so far, at the most: its measure less what a stop adds to
            // it, and the cycles of the calls answered in it (this one with them)
            let counts = time_now()
                .saturating_sub(thread.entered_at.get())
                .saturating_sub(hand.stop_overhead_counts.load(Relaxed).into());
            let cycles = core.answered_cycles.load(Relaxed).wrapping_sub(thread.cycles_at_entry.get());
            let per_cycle = hand.ticks_per_cycle_q16.load(Relaxed);
            let ticks = sys::long(&hand.tick_base)
                .wrapping_add(counts.wrapping_mul(per_count.into()) >> 16)
                .wrapping_add((u64::from(cycles) * u64::from(per_cycle)) >> 16);
            (ticks as u32, (ticks >> 32) as u32)
        }
        _ => return None,
    };
    sys::count(&core.answered_calls, 1);
    Some(answer)
}

/// From `nce_svc_entry`, with next to nothing of the program saved (no floating-point register is changed here):
/// answers the call if the runner can, or makes the access. `r0` is where the program's r0 is, `middle` where its
/// r4-r11 are, its r1 is in `FAST_SAVE`. Returns whether it did.
pub unsafe extern "C" fn svc_fast(number: u32, r0: &AtomicU32, middle: &[AtomicU32; 8]) -> u32 {
    // (set before any program ran)
    let (core, thread) = unsafe { (&*STUB_CORE.load(Relaxed), &*STUB_THREAD.load(Relaxed)) };
    if number & sites::ACCESS_SITE != 0 {
        return u32::from(access::make(number, r0, middle, thread.preempt_pending.load(Relaxed) != 0));
    }
    let r1 = &FAST_SAVE[0];
    let Some((first, second)) = answer(core, thread, number, r1.load(Relaxed)) else {
        return 0;
    };
    r0.store(first, Relaxed);
    r1.store(second, Relaxed);
    1
}

/// From `nce_svc_entry`, with the program's registers in the core's block: hands the call over, and returns the
/// block of what runs next, whose first registers are in `RESUME`.
pub unsafe extern "C" fn svc_from_stub(number: u32) -> &'static Core {
    let (core, thread) = unsafe { (&*STUB_CORE.load(Relaxed), &*STUB_THREAD.load(Relaxed)) };
    let control = sys::control();
    // The flags as read, in ARM state (only ARM sites have stubs), user mode
    core.cpsr.store(core.cpsr.load(Relaxed) & PROGRAMS_FLAGS | USER_MODE, Relaxed);
    control.hand.stop_fpscr.store(core.fpscr.load(Relaxed), Relaxed);
    let core = if number & sites::ACCESS_SITE != 0 {
        // An access the runner could not make: the fault it would have been, nothing of it run
        let slot = &sites::SITES[(number & !sites::ACCESS_SITE) as usize % sites::SITE_SLOTS];
        core.regs[15].store(slot.site.load(Relaxed), Relaxed);
        sys::count(&control.watch.handed, 1);
        thread.stop(stop::FAULT, access::LAST_ADDRESS.load(Relaxed), nr::SIGSEGV, true)
    } else {
        sys::count(&core.stub_calls, 1);
        thread.stop(stop::SVC, number, 0, true)
    };
    let regs = |n: usize| core.regs[n].load(Relaxed);
    for (n, to) in RESUME[..13].iter().enumerate() {
        to.store(regs(n), Relaxed);
    }
    RESUME[13].store(regs(15) | u32::from(core.cpsr.load(Relaxed) & THUMB != 0), Relaxed);
    RESUME[14].store(regs(14), Relaxed);
    RESUME[15].store(regs(13), Relaxed);
    thread.resume(core);
    core
}

// ---- Signals ----

/// The signal that ends a slice is for the run that is on: one for an earlier run, still pending when that ended
/// another way, is not.
fn preempt_is_current() -> bool {
    let hand = &sys::control().hand;
    hand.preempt_command.load(Acquire) == hand.command.load(Acquire)
}

unsafe extern "C" fn on_signal(signal: u32, info: &SigInfo, frame: &mut UContext) {
    // A call the filter turned away that was not made from the emulated address space (`filter`): none of the
    // runner's own, so the program has got into the runner's code or brought its own up here. Nothing was called,
    // and there is nothing to go on with.
    if signal == nr::SIGSYS && frame.r[15] > GUEST_TOP {
        sys::fail("nce: a system call the runner does not make,", info.call);
    }
    let thread = unsafe { &*((sys::stack_pointer() & !(ALT_STACK_SIZE - 1)) as *const ThreadInfo) };
    if thread.magic != THREAD_MAGIC {
        sys::fail("nce: signal off a core's stack", signal);
    }
    let entered = thread.entered.get();
    let faulted = matches!(signal, nr::SIGSEGV | nr::SIGBUS);
    let pc = frame.r[15];

    // An access the runner was making for the program (`access`) found the page gone: the copy ends saying so, and
    // the access is handed over
    let copy = nce_try_copy as *const () as u32..nce_try_copy_end as *const () as u32;
    if faulted && copy.contains(&pc) {
        frame.r[15] = copy.end;
        return;
    }

    // A write into a page the runner made its own copy of (to replace words in): the page goes back to the
    // emulator's memory, writable as the emulator has it, and the write is made again
    if signal == nr::SIGSEGV
        && entered
        && (GUEST_BOTTOM..GUEST_TOP).contains(&info.address)
        && page(info.address / PAGE).load(Relaxed) & PRIVATE != 0
    {
        sites::give_back(info.address / PAGE);
        return;
    }

    if faulted
        && entered
        && let Some((site, short)) = sites::fault_in_stub(pc)
    {
        frame.r[13] = frame.r[13].wrapping_add(short);
        frame.r[15] = site;
    }
    // The breakpoint of a trap stub is the program's, at the instruction the stub stands for
    let mut from_trap_stub = false;
    if matches!(signal, nr::SIGTRAP | nr::SIGILL)
        && entered
        && let Some(site) = sites::trap_site(pc)
    {
        frame.r[15] = site;
        from_trap_stub = true;
    }

    if !entered {
        match signal {
            SIG_ENTER => {
                thread.entered.set(true);
                frame.load(thread.core.get(), thread);
            }
            SIG_PREEMPT => {}
            _ => sys::fail("nce: fault before the program ran, signal", signal),
        }
        return;
    }
    // (a turned-away call's address is behind its instruction: the last one of the emulated address space has
    // GUEST_TOP itself, as the filter has it)
    let pc = frame.r[15];
    let at = if signal == nr::SIGSYS { pc.wrapping_sub(1) } else { pc };
    if !(GUEST_BOTTOM..GUEST_TOP).contains(&at) {
        // Only the runner's own code runs up there and in the stubs, and nothing of it should fault. A stub's call
        // stops the run anyway, unless the runner answers it itself: the next such call is handed over then
        // (`answer`), and the emulator asks again should none come.
        match signal {
            SIG_ENTER => {}
            SIG_PREEMPT => {
                if preempt_is_current() {
                    thread.preempt_pending.store(1, Relaxed);
                }
            }
            _ => sys::fail("nce: the runner faulted at", pc ^ (signal << 24)),
        }
        return;
    }

    let core = thread.core.get();
    if let Some((reason, argument, argument2)) = why_stopped(signal, info, frame, core, thread, from_trap_stub) {
        frame.save(core);
        let next = thread.stop(reason, argument, argument2, false);
        frame.load(next, thread);
    }
}

/// Why the program stops at the signal, and what with; `None` if it goes on as `frame` has it.
fn why_stopped(
    signal: u32,
    info: &SigInfo,
    frame: &mut UContext,
    core: &Core,
    thread: &ThreadInfo,
    from_trap_stub: bool,
) -> Option<(u32, u32, u32)> {
    let pc = frame.r[15];
    let thumb = frame.cpsr & THUMB != 0;
    // (the program was just there, so its code can be read)
    let half = |at: u32| u32::from(unsafe { (at as *const u16).read_volatile() });
    let word = |at: u32| unsafe { (at as *const u32).read_volatile() };
    match signal {
        SIG_ENTER => None,
        SIG_PREEMPT => preempt_is_current().then_some((stop::PREEMPT, 0, 0)),
        nr::SIGSYS => {
            // The filter turned the call away before the kernel looked at it: the program counter is behind the
            // instruction
            let (insn, number) = if thumb {
                let insn = half(pc - 2);
                (insn, (insn & 0xFF00 == 0xDF00).then_some(insn & 0xFF))
            } else {
                let insn = word(pc - 4);
                (insn, (insn & 0x0F00_0000 == 0x0F00_0000).then_some(insn & 0x00FF_FFFF))
            };
            let Some(number) = number else {
                return Some((stop::UNDEFINED, insn, info.call));
            };
            if !thumb {
                // From the next time on through a stub, without a signal
                sites::patch_call(core, pc - 4, insn);
            }
            if let Some((r0, r1)) = answer(core, thread, number, frame.r[1]) {
                (frame.r[0], frame.r[1]) = (r0, r1);
                return None;
            }
            Some((stop::SVC, number, info.call))
        }
        nr::SIGSEGV | nr::SIGBUS => {
            if signal == nr::SIGSEGV && !thumb {
                // From the next time on without a fault, where it is an access the runner makes
                sites::patch_access(pc, info.address);
            }
            Some((stop::FAULT, info.address, signal))
        }
        _ if thumb => Some((stop::UNDEFINED, half(pc), signal)),
        _ => {
            let insn = word(pc);
            if from_trap_stub {
                // (the word that was there, not the branch that is)
                let insn = sites::known(pc).map_or(insn, |slot| slot.orig.load(Relaxed));
                // Its stub found short vectors asked for (`sites::patch_fpscr_write`)
                let reason = if is_fpscr_write(insn) { stop::VECTOR_MODE } else { stop::UNDEFINED };
                return Some((reason, insn, signal));
            }
            if signal == nr::SIGILL && insn == sites::FPSCR_WRITE_TRAP {
                return fpscr_write_trapped(frame).map(|(reason, insn)| (reason, insn, signal));
            }
            if signal == nr::SIGTRAP && is_breakpoint(insn) && insn >> 28 < 0xE {
                // A breakpoint with a condition: a branch with it from now on, and nothing at all where the
                // condition does not hold
                sites::patch_conditional_trap(pc, insn);
                if !condition_holds(insn >> 28, frame.cpsr) {
                    frame.r[15] = pc + 4;
                    return None;
                }
            }
            Some((stop::UNDEFINED, insn, signal))
        }
    }
}

/// A write of the status register that no stub was in reach of: made here where it asks for no short vectors
/// (through the frame the kernel returns from), or nothing at all where its condition does not hold.
fn fpscr_write_trapped(frame: &mut UContext) -> Option<(u32, u32)> {
    let pc = frame.r[15];
    let ours = |slot: &&sites::Site| {
        slot.word.load(Relaxed) == sites::FPSCR_WRITE_TRAP && is_fpscr_write(slot.orig.load(Relaxed))
    };
    let Some(slot) = sites::known(pc).filter(ours) else {
        return Some((stop::UNDEFINED, sites::FPSCR_WRITE_TRAP));
    };
    let insn = slot.orig.load(Relaxed);
    if condition_holds(insn >> 28, frame.cpsr) {
        let value = frame.r[(insn >> 12) as usize & 0xF];
        if value & FPSCR_VECTOR_BITS != 0 || frame.vfp.magic != VFP_MAGIC {
            return Some((stop::VECTOR_MODE, insn));
        }
        frame.vfp.fpscr = value;
    }
    frame.r[15] = pc + 4;
    None
}

pub fn install_handlers() {
    #[repr(C)]
    struct Action {
        handler: unsafe extern "C" fn(u32, &SigInfo, &mut UContext),
        flags: u32,
        restorer: unsafe extern "C" fn(),
        mask: [u32; 2],
    }
    let action = Action {
        handler: on_signal,
        flags: nr::SA_SIGINFO | nr::SA_ONSTACK | nr::SA_RESTORER,
        restorer: nce_restorer,
        // Nothing interrupts a stop: everything is blocked while the handler runs
        mask: [u32::MAX; 2],
    };
    let action = &raw const action as u32;
    for signal in [nr::SIGILL, nr::SIGTRAP, nr::SIGBUS, nr::SIGFPE, nr::SIGSEGV, nr::SIGSYS, SIG_ENTER, SIG_PREEMPT] {
        if unsafe { sys::call(nr::RT_SIGACTION, [signal, action, 0, 8, 0, 0]) } != 0 {
            sys::fail("nce: sigaction refused for", signal);
        }
    }
}

/// The calls the thread may make from now on (`filter`). Each of the runner's two threads installs it when it is set
/// up, before a program can run.
pub fn install_filter() {
    let filter = filter::program(sys::control().runner_pid.load(Relaxed));
    #[repr(C)]
    struct Program {
        length: u16,
        filter: *const filter::Insn,
    }
    let program = Program { length: filter.len() as u16, filter: filter.as_ptr() };
    let refused = unsafe {
        sys::call(nr::PRCTL, [nr::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0, 0]);
        let program = &raw const program as u32;
        sys::call(nr::PRCTL, [nr::PR_SET_SECCOMP, nr::SECCOMP_MODE_FILTER, program, 0, 0, 0])
    };
    if refused != 0 {
        sys::fail("nce: no seccomp filter", refused.wrapping_neg());
    }
}

/// `size` bytes at a multiple of `alignment`
fn map_stack(size: u32, alignment: u32) -> u32 {
    let anonymous = nr::MAP_PRIVATE | nr::MAP_ANONYMOUS;
    let made = unsafe { sys::mmap(0, size + alignment, nr::PROT_READ | nr::PROT_WRITE, anonymous, sys::NO_FILE, 0) };
    match made {
        Ok(at) => at.next_multiple_of(alignment),
        Err(error) => sys::fail("nce: no memory for a stack", error),
    }
}

pub fn start_thread() {
    let top = (map_stack(THREAD_STACK_SIZE, 16) + THREAD_STACK_SIZE - 8) as *mut u32;
    let flags =
        nr::CLONE_VM | nr::CLONE_FS | nr::CLONE_FILES | nr::CLONE_SIGHAND | nr::CLONE_THREAD | nr::CLONE_SYSVSEM;
    // (the stack is all zero, as `thread_start` is called with its top word)
    let id = unsafe { super::asm::nce_clone(flags, top) };
    if id <= 0 {
        sys::fail("nce: no thread for a core", id.wrapping_neg() as u32);
    }
}

/// The thread that runs the programs of all cores
pub unsafe extern "C" fn thread_start(_: u32) -> ! {
    let control = sys::control();
    // Its signal stack, with what the handler needs at its bottom
    let alt = map_stack(ALT_STACK_SIZE, ALT_STACK_SIZE);
    // Once in the program the thread never comes back here: its stack is free for the stubs' calls from a little
    // below this frame on
    let stack_top = (sys::stack_pointer() - 256) & !15;
    let info = ThreadInfo {
        magic: THREAD_MAGIC,
        stack_top,
        core: Cell::new(&control.cores[0]),
        entered: Cell::new(false),
        tls: Cell::new(None),
        entered_at: Cell::new(0),
        cycles_at_entry: Cell::new(0),
        preempt_pending: AtomicU32::new(0),
    };
    let thread = unsafe {
        (alt as *mut ThreadInfo).write(info);
        &*(alt as *const ThreadInfo)
    };
    let stack = [alt + INFO_SIZE, 0, ALT_STACK_SIZE - INFO_SIZE];
    if unsafe { sys::call(nr::SIGALTSTACK, [stack.as_ptr() as u32, 0, 0, 0, 0, 0]) } != 0 {
        sys::fail("nce: no signal stack", 0);
    }
    sys::set_affinity(control.cpu_mask.load(Relaxed));
    let nice = control.thread_nice.load(Relaxed);
    if nice != 0 {
        // (this thread only; refused where the system does not allow it, and then as it was)
        unsafe { sys::call(nr::SETPRIORITY, [nr::PRIO_PROCESS, 0, nice as u32, 0, 0, 0]) };
    }
    let id = unsafe { sys::call(nr::GETTID, [0; 6]) };
    // Set up: from here on only the calls a thread that runs programs makes
    install_filter();
    control.hand.thread_id.store(id, SeqCst);

    thread.core.set(wait_command(control.hand.status.load(Acquire)));
    // Into the program: the handler of this signal returns into it
    let none = [0u32; 2];
    unsafe {
        sys::call(nr::RT_SIGPROCMASK, [nr::SIG_SETMASK, none.as_ptr() as u32, 0, 8, 0, 0]);
        sys::call(nr::TGKILL, [control.runner_pid.load(Relaxed), id, SIG_ENTER, 0, 0, 0]);
    }
    sys::fail("nce: a core came back from the program", 0)
}
