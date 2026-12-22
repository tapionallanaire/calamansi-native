// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `kernel-svc`: SVC table and handlers, with wait trace diagnostics.
//!
//! Supervisor calls. The table is private to this unit; numbers without an entry are logged.

use crate::Machine;
use cal3ds_api::{CpuState, SvcExit};

impl Machine {
    /// Runs SVC `number` for the thread on `core`. Arguments and results are in `state`.
    pub fn svc(&mut self, core: usize, state: &mut CpuState, number: u32) -> SvcExit {
        todo!("kernel-svc")
    }
}

/// Name in logs and the call trace.
pub fn name(number: u32) -> &'static str {
    todo!("kernel-svc")
}

/// `wait_trace`: what each thread waited for in the last frames, for a hang report.
#[derive(Default)]
pub struct WaitTrace {
    _private: (),
}
impl WaitTrace {
    pub fn vblank(&mut self) {
        todo!("kernel-svc")
    }
    pub fn report(&self, m: &Machine) -> String {
        todo!("kernel-svc")
    }
}
