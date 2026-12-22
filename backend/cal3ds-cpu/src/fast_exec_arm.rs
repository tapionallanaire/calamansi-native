// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-exec-arm`: FastInterp core loop, block cache, lazy flags and ARM/VFP handlers.

use crate::fast_decode::{FastOp, handler};
use crate::{CpuCore, RunContext};
use cal3ds_api::{CpuState, Halt, VAddr};

/// What a handler works on. NZCV is kept apart, because most handlers set or test one flag.
pub struct FastFrame<'a, 'b> {
    pub state: &'a mut CpuState,
    pub cx: &'a mut RunContext<'b>,
    pub nzcv: u32,
    pub halt: Option<Halt>,
}

/// Runs one op; returns how many ops to move on, 0 after a branch.
pub type Handler = fn(&mut FastFrame<'_, '_>, &FastOp) -> usize;

/// The table that decoded handler numbers index: ARM from here, the rest from `fast_exec_thumb`.
pub fn handlers() -> &'static [Handler; handler::COUNT] {
    todo!("arm-fastinterp-exec-arm")
}

/// The interpreter for hosts without the JIT.
pub struct FastInterpreter {
    _private: (),
}

impl FastInterpreter {
    pub fn new() -> Self {
        todo!("arm-fastinterp-exec-arm")
    }
}

impl CpuCore for FastInterpreter {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-fastinterp-exec-arm")
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-fastinterp-exec-arm")
    }
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        todo!("arm-fastinterp-exec-arm")
    }
    fn clear_code(&mut self) {
        todo!("arm-fastinterp-exec-arm")
    }
}
