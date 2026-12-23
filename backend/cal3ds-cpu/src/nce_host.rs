// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-nce-host`: Native code execution, emulator side (AArch32 child process control).
//!
//! Runs guest code on the CPU itself, in a 32-bit child process (`cal3ds-nce-runner`) that shares the
//! guest memory. Android on arm64 with 32-bit support only; everywhere else `new` returns `None`.

use crate::{CpuCore, RunContext};
use cal3ds_api::{CpuState, Halt, VAddr};
use std::path::Path;

pub mod shared;

/// Runs what the child cannot in `fallback`.
pub struct NceCore {
    fallback: Box<dyn CpuCore>,
}

impl NceCore {
    pub fn new(runner: &Path, fallback: Box<dyn CpuCore>) -> Option<Self> {
        todo!("arm-nce-host")
    }
}

impl CpuCore for NceCore {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-nce-host")
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-nce-host")
    }
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        todo!("arm-nce-host")
    }
    fn is_native(&self) -> bool {
        true
    }
    fn clear_code(&mut self) {
        todo!("arm-nce-host")
    }
}
