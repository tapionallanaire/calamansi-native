// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: `nce_selftest RUNNER [PATIENCE]` starts the runner the way the emulator does and runs a few
//! instructions of an emulated program through it, checking every stop. Not part of the app.
//!
//! It is a program for 64-bit ARM (`cargo build -p cal3ds-nce-runner --bin nce_selftest --target
//! aarch64-linux-android`), and runs from a shell of a device whose processor has 32-bit code too, or of an emulated
//! machine (QEMU's *system* emulation: the one of single programs has no seccomp filter). There, PATIENCE of 20 or
//! more: it multiplies the time each run gets.

#[cfg(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux")))]
mod host;
#[cfg(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux")))]
#[path = "../../runner/insn.rs"]
#[allow(dead_code)]
mod insn;
#[cfg(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux")))]
#[path = "../../../../cal3ds-cpu/src/nce_host/shared.rs"]
#[allow(dead_code)]
mod shared;
#[cfg(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux")))]
mod test;

#[cfg(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux")))]
fn main() -> std::process::ExitCode {
    test::main()
}

#[cfg(not(all(target_arch = "aarch64", any(target_os = "android", target_os = "linux"))))]
fn main() {
    eprintln!("nce_selftest runs on 64-bit ARM only");
    std::process::exit(1);
}
