// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-exec`: Reference interpreter, execution half (DynCom behaviours on top of the existing Rust interpreter).

use crate::ref_decode::{DecodedBlock, DecodedOp};
use crate::{CpuCore, RunContext};
use cal3ds_api::{CpuState, Halt, VAddr};
use std::collections::HashMap;

/// DynCom: slow, simple, and what the others are checked against.
#[derive(Default)]
pub struct RefInterpreter {
    blocks: HashMap<(u32, bool), DecodedBlock>,
}

impl RefInterpreter {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CpuCore for RefInterpreter {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-ref-interp-exec")
    }
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        todo!("arm-ref-interp-exec")
    }
    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        todo!("arm-ref-interp-exec")
    }
    fn clear_code(&mut self) {
        todo!("arm-ref-interp-exec")
    }
}

/// One decoded instruction. The JIT calls it for instructions it does not translate, and the
/// PC advances here.
pub fn execute(op: &DecodedOp, state: &mut CpuState, cx: &mut RunContext<'_>) -> Option<Halt> {
    todo!("arm-ref-interp-exec")
}
