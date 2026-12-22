// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-runner`: Native code execution, 32-bit runner program and its self-test.
//!
//! Built for `armv7-linux-androideabi` and packed into the APK as a library file, so that Android lets
//! it run. On other targets it only says so, which keeps `cargo check --workspace` simple.
//!
//! The layout it shares with the host is `cal3ds_cpu::nce_host::shared`, included as source so that
//! this binary does not pull in the CPU crate.

#[cfg(target_arch = "arm")]
fn main() {
    todo!("arm-nce-runner")
}

#[cfg(not(target_arch = "arm"))]
fn main() {
    eprintln!("cal3ds-nce-runner runs on 32-bit ARM only");
    std::process::exit(1);
}
