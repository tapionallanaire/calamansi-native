// SPDX-License-Identifier: GPL-3.0-or-later
//! What a guest CPU core and the kernel exchange. The core trait is `cal3ds_cpu::CpuCore`.

use crate::VAddr;
use bytemuck::{Pod, Zeroable};

/// Registers of a guest thread, as `svcGetThreadContext` and the save state see them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct ThreadContext {
    pub r: [u32; 16],
    pub cpsr: u32,
    /// D0 to D31 as pairs of words; S0 to S31 are the first 32.
    pub fpr: [u32; 64],
    pub fpscr: u32,
    pub fpexc: u32,
}

impl Default for ThreadContext {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// Live state of one core. The JITs index it by offset, so it is `repr(C)`: append only.
///
/// Exclusive reservations are not here. The C++ shares one monitor between all cores, so that a store
/// on one core clears the reservation of another; see `cal3ds_cpu::ExclusiveMonitor`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct CpuState {
    pub ctx: ThreadContext,
    /// CP15 thread registers: the TLS address (user read only) and the user read/write one.
    pub tls: u32,
    pub uprw: u32,
}

/// Why `CpuCore::run` returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    /// The slice's ticks are used up.
    SliceEnd,
    /// An SVC asked for the scheduler.
    Reschedule,
    Breakpoint,
    /// The guest made an access or ran an instruction that a process cannot survive.
    Fault {
        pc: VAddr,
    },
}

/// What the core does after an SVC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SvcExit {
    /// Carry on with the same thread.
    Continue,
    /// Leave `run` with [`Halt::Reschedule`]. Needed for another thread, and also when the call changed code
    /// (`Kernel::code_changes`) or the page table: a core looks at neither before it is run again.
    Stop,
}
