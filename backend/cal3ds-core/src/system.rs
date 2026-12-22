// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `core-root-system`: System object: boot, run loop, reset, shutdown and save states.
//!
//! Boot, run loop, reset and shutdown (`core.cpp`). Owns everything; there are no globals.

use cal3ds_api::host::{Host, HostCommand, NativeWindow};
use cal3ds_api::{CpuState, Settings};
use cal3ds_cpu::interface::{CpuCore, ExclusiveMonitor};
use cal3ds_kernel::Machine;
use cal3ds_kernel::perf::{FrameLimiter, PerfResults};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use crate::cheats::Cheats;
use crate::dumping::Dumper;
use crate::gdbstub::GdbStub;
use crate::rpc::RpcServer;
use crate::run_ahead::RunAhead;
use crate::session::{BackendHandle, OpenError, OpenRequest, RunOutcome};

/// One ARM11 core. Beside the machine, not in it, so that a core can run while it borrows the machine.
pub struct CoreSlot {
    pub cpu: Box<dyn CpuCore>,
    pub state: CpuState,
}

pub struct Backend {
    /// 2 on an Old 3DS, 4 on a New 3DS.
    pub(crate) cores: Vec<CoreSlot>,
    pub(crate) machine: Machine,
    /// One for all cores: a store by one breaks the reservation of the others.
    pub(crate) monitor: Arc<ExclusiveMonitor>,
    pub(crate) commands: Receiver<HostCommand>,
    pub(crate) sender: Sender<HostCommand>,
    pub(crate) limiter: FrameLimiter,
    pub(crate) run_ahead: RunAhead,
    pub(crate) gdb: Option<GdbStub>,
    pub(crate) rpc: Option<RpcServer>,
    pub(crate) dumper: Option<Dumper>,
    pub(crate) paused: bool,
}

impl Backend {
    /// Second window: the bottom screen on a device with two.
    pub fn open(
        request: OpenRequest,
        host: Arc<dyn Host>,
        windows: [Option<NativeWindow>; 2],
    ) -> Result<Self, OpenError> {
        todo!("core-root-system")
    }
    pub fn handle(&self) -> BackendHandle {
        BackendHandle::new(self.sender.clone(), self.machine.gpu.clone())
    }
    /// Handles commands, runs to the next VBlank and waits for its time. With Run-Ahead it also runs the frames
    /// ahead and takes them back.
    pub fn run_frame(&mut self) -> RunOutcome {
        todo!("core-root-system")
    }
    /// One slice of every core, for `run_frame`, Run-Ahead replays and the debugger. `false` if a VBlank passed.
    pub(crate) fn run_slice(&mut self, single_step: bool) -> bool {
        todo!("core-root-system")
    }
    /// Starts the title again, or the one of a `Chainload` in the machine, and keeps what outlives a reset.
    pub fn reset(&mut self) -> Result<(), OpenError> {
        todo!("core-root-system")
    }
    pub fn machine(&mut self) -> &mut Machine {
        &mut self.machine
    }
    pub fn cheats(&mut self) -> Option<&mut Cheats> {
        self.machine.ext.get_mut()
    }
    /// Between frames only.
    pub fn apply_settings(&mut self, settings: Arc<Settings>) {
        todo!("core-root-system")
    }
    /// Since the last call.
    pub fn perf(&mut self) -> PerfResults {
        todo!("core-root-system")
    }
    /// Every translated block of every core is out of date: a state was loaded.
    pub(crate) fn clear_code(&mut self) {
        for core in &mut self.cores {
            core.cpu.clear_code();
        }
    }
}

impl Drop for Backend {
    /// Modules go first, while the GPU and the memory they use still exist.
    fn drop(&mut self) {
        todo!("core-root-system")
    }
}
