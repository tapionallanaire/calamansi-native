// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/runner/runner.c. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-runner`: the runner's start, and its main thread, which serves the emulator's changes of the address
//! space.

use super::asm::{nce_fpscr_read, nce_fpscr_write};
use super::space::{self, MapLock};
use super::{access, nr, run, sites, sys};
use crate::shared::*;
use core::sync::atomic::{AtomicU32, Ordering::*};

fn prctl(option: u32, argument: u32) {
    unsafe { sys::call(nr::PRCTL, [option, argument, 0, 0, 0, 0]) };
}

pub unsafe extern "C" fn main() -> ! {
    // Gone with the emulator
    prctl(nr::PR_SET_PDEATHSIG, nr::SIGKILL);
    if sys::getppid() == 1 {
        sys::exit_group(1);
    }
    prctl(nr::PR_SET_NAME, c"azahar-nce".as_ptr() as u32);

    // Before anything is put there: the emulated address space is the runner's lower gigabyte, with the stubs for
    // supervisor calls below where the emulator maps
    let anonymous = nr::MAP_PRIVATE | nr::MAP_ANONYMOUS | nr::MAP_FIXED;
    let whole = GUEST_TOP - STUB_BASE;
    let empty = unsafe { sys::mmap(STUB_BASE, whole, nr::PROT_NONE, anonymous | nr::MAP_NORESERVE, sys::NO_FILE, 0) };
    if empty != Ok(STUB_BASE) {
        sys::exit_group(2);
    }
    let all = nr::PROT_READ | nr::PROT_WRITE | nr::PROT_EXEC;
    let stubs = unsafe { sys::mmap(STUB_BASE, STUB_END - STUB_BASE, all, anonymous, sys::NO_FILE, 0) };
    sites::STUBS_USABLE.store((stubs == Ok(STUB_BASE)).into(), Relaxed);
    let writable = nr::PROT_READ | nr::PROT_WRITE;
    match unsafe { sys::mmap(0, CONTROL_SIZE as u32, writable, nr::MAP_SHARED, FD_CONTROL as u32, 0) } {
        Ok(at) if at >= GUEST_TOP => unsafe { sys::set_control(at as *mut Control) },
        _ => sys::exit_group(3),
    }
    let control = sys::control();
    let version = control.version.load(Relaxed);
    if control.magic.load(Relaxed) != MAGIC || version != VERSION {
        sys::fail("nce: the emulator speaks another version", version);
    }
    let cores = control.num_cores.load(Relaxed);
    if !(1..=MAX_CORES as u32).contains(&cores) {
        sys::fail("nce: cores", cores);
    }
    // All of the runner's threads on the processors the emulator chose for it (where only some of the host's run
    // 32-bit code, those that do): this one, and the one made from it, which takes it over
    sys::set_affinity(control.cpu_mask.load(Relaxed));
    // Descriptors the emulator had open come along with the start: only the two stay
    for fd in (0..1024i32).filter(|&fd| fd != 2 && fd != FD_CONTROL && fd != FD_BACKING) {
        unsafe { sys::call(nr::CLOSE, [fd as u32, 0, 0, 0, 0, 0]) };
    }
    access::set_up();
    control.runner_pid.store(unsafe { sys::call(nr::GETPID, [0; 6]) }, Relaxed);
    measure(control);
    if !keeps_vector_length() {
        control.features.fetch_or(feature::FPSCR_LEN_IGNORED, Relaxed);
    }
    run::install_handlers();
    run::start_thread();
    // (the thread for the programs has installed its own by the time it gives its id below)
    run::install_filter();
    control.features.fetch_or(feature::HAS_SECCOMP, Relaxed);
    // Ready once the thread for the programs is there to be signalled
    while control.hand.thread_id.load(Acquire) == 0 {
        sys::relax();
    }
    control.runner_state.store(runner_state::READY, SeqCst);
    sys::futex_wake(&control.runner_state);
    serve(control)
}

/// Carries out the emulator's changes to the address space, as it sends them.
fn serve(control: &Control) -> ! {
    let mut served = 0;
    loop {
        let request = control.ops_request.load(Acquire);
        if request == served {
            sys::futex_wait(&control.ops_request, served, None);
            if sys::getppid() == 1 {
                sys::exit_group(0);
            }
            continue;
        }
        let count = (control.ops_count.load(Relaxed) as usize).min(MAX_OPS);
        let lock = MapLock::take();
        let failed = control.ops[..count].iter().filter(|op| !space::apply(&lock, op)).count();
        drop(lock);
        sys::count(&control.ops_failed, failed as u32);
        served = request;
        control.ops_done.store(served, SeqCst);
        sys::futex_wake(&control.ops_done);
    }
}

/// What a read of the timer costs here, and how fast a command is watched for.
fn measure(control: &Control) {
    const READS: u32 = 2000;
    const ROUNDS: u32 = 200_000;
    let frequency = sys::counter_frequency();
    control.counter_frequency.store(frequency, Relaxed);
    let counts_per_us = (frequency / 1_000_000).max(1);
    let start = sys::counter();
    let took = (0..READS).fold(0, |_, _| sys::counter() - start) as u32;
    run::COUNTER_READ_COUNTS.store(took / READS, Relaxed);
    let ns = u64::from(took) * 1000 / u64::from(counts_per_us) / u64::from(READS);
    control.hand.counter_read_ns.store(ns as u32, Relaxed);
    // (the loop of the wait for a command, on a word that stays)
    let word = AtomicU32::new(0);
    let start = sys::counter();
    run::watch_word(core::hint::black_box(&word), 0, ROUNDS);
    let took_us = (sys::counter() - start) as u32 / counts_per_us;
    if took_us != 0 {
        run::WATCH_ROUNDS_PER_US.store(ROUNDS / took_us, Relaxed);
    }
}

/// Whether a short vector length written to the floating-point status register stays there
fn keeps_vector_length() -> bool {
    unsafe {
        let old = nce_fpscr_read();
        nce_fpscr_write(old | 0x0001_0000);
        let got = nce_fpscr_read();
        nce_fpscr_write(old);
        got & FPSCR_VECTOR_BITS != 0
    }
}
