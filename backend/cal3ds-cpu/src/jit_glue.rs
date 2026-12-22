// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: JIT core glue, translation ahead of time on a worker thread, per-title persistent lists.

use crate::{CpuCore, RunContext};
use cal3ds_api::{CpuState, Halt, VAddr};
use cal3ds_mem::AddressSpace;
use std::path::PathBuf;

/// `ARM_Dynarmic`: the runtime and translators per process, translation ahead of time on workers and the
/// code cache on disk.
pub struct JitCore {
    _private: (),
}

impl JitCore {
    /// `cache` is the folder of the translated code on disk. `None` where the JIT does not run.
    pub fn new(cache: Option<PathBuf>) -> Option<Self> {
        todo!("arm-jit-glue-ahead")
    }
}

impl CpuCore for JitCore {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-jit-glue-ahead")
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-jit-glue-ahead")
    }
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        todo!("arm-jit-glue-ahead")
    }
    fn clear_code(&mut self) {
        todo!("arm-jit-glue-ahead")
    }
    fn switch_process(&mut self, process_id: u32, space: &AddressSpace) {
        todo!("arm-jit-glue-ahead")
    }
    fn code_loaded(&mut self, space: &AddressSpace, addr: VAddr, len: u32) {
        todo!("arm-jit-glue-ahead")
    }
}
