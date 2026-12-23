// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: the runner of native code execution, a 32-bit ARM program, started by the emulator
//! on a host whose processor can still run 32-bit code, that runs the emulated program's code as it is.
//! It has no library: the register one would keep its thread data in holds the emulated program's while
//! that runs, and the runner has to start where the host has no 32-bit libraries.
//!
//! The emulated address space is laid out at its own addresses below [`shared::GUEST_TOP`], from the
//! emulator's memory (a shared descriptor), as the emulator says. One thread runs the programs of all
//! emulated cores. The program's code runs between two signals: a signal handler loads its registers into
//! the frame the kernel returns through, and every stop (a supervisor call, caught by a seccomp filter on
//! calls made from below `GUEST_TOP`; the end of a slice, a signal from the emulator; a fault; an undefined
//! instruction) is a signal whose handler hands the registers to the emulator and waits for the next run.
//! The kernel saves and restores everything there is, floating point included, which no hand-written switch
//! then has to. What stops often comes through a stub from the second time on (`runner::sites`).
//!
//! `build_runner.py` builds it for `armv7-linux-androideabi` and puts it among the app's libraries as
//! `libnce_runner.so`, so that Android lets it run. On other targets it only says so, which keeps
//! `cargo check --workspace` simple. `src/bin/nce_selftest` tests it.
#![cfg_attr(target_arch = "arm", no_std, no_main)]

#[cfg(any(target_arch = "arm", test))]
mod runner;
#[cfg(any(target_arch = "arm", test))]
#[path = "../../cal3ds-cpu/src/nce_host/shared.rs"]
#[allow(dead_code)]
mod shared;

#[cfg(not(target_arch = "arm"))]
fn main() {
    eprintln!("cal3ds-nce-runner runs on 32-bit ARM only");
    std::process::exit(1);
}
