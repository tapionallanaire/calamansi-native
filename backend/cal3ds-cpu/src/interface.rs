// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-interface-state`: CPU core trait, thread context, save state, exclusive monitor, CP15 coprocessor and ARM11 tick table.

use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_mem::AddressSpace;

/// What a core asks of the emulator while it runs.
pub trait CpuEnv {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit;
    /// Instructions this core may still run in the slice (`GetInstructionTicksLeft`).
    fn ticks_left(&self) -> u64;
    /// Reports instructions that ran. SVCs and register reads see the time, so report before each.
    fn add_ticks(&mut self, ticks: u64);
    /// Whether the debugger wants a stop at this instruction. The cores ask once per block unless
    /// `debugging` is on.
    fn breakpoint(&self, _pc: VAddr) -> bool {
        false
    }
    fn debugging(&self) -> bool {
        false
    }
}

/// What a run needs besides the registers.
pub struct RunContext<'a> {
    pub core: usize,
    pub space: &'a AddressSpace,
    pub monitor: &'a ExclusiveMonitor,
    pub env: &'a mut dyn CpuEnv,
}

/// Executes guest code. It keeps no guest state between calls: registers are in [`CpuState`], so the
/// kernel can switch threads and the user can switch cores at any slice.
pub trait CpuCore: Send {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt;
    /// One instruction.
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt;
    fn invalidate_code(&mut self, addr: VAddr, len: u32);
    fn clear_code(&mut self);
    /// Another process runs from now on. Cores that keep code per process look it up here.
    fn switch_process(&mut self, _process_id: u32, _space: &AddressSpace) {}
    /// Code pages were loaded for the first time: a JIT may translate them ahead on its workers.
    fn code_loaded(&mut self, _space: &AddressSpace, _addr: VAddr, _len: u32) {}
}

/// `ldrex` and `strex` across cores. There is one for all of them, because a store of one core takes the
/// reservation of another; that is why it is not in [`CpuState`]. The backend clears a core's entry when
/// the core switches threads.
///
/// The JIT inlines the fast path, so `reservations` has a fixed layout: address, then value.
pub struct ExclusiveMonitor {
    pub(crate) reservations: Box<[Reservation]>,
}

#[derive(Debug, Default)]
#[repr(C)]
pub(crate) struct Reservation {
    /// `u32::MAX` when there is none.
    pub address: std::sync::atomic::AtomicU32,
    pub value: std::sync::atomic::AtomicU64,
}

impl ExclusiveMonitor {
    pub fn new(cores: usize) -> Self {
        todo!("arm-interface-state")
    }
    /// The value is what `load` returns; it is kept to compare at the store.
    pub fn load<T: bytemuck::Pod>(&self, core: usize, space: &AddressSpace, addr: VAddr) -> T {
        todo!("arm-interface-state")
    }
    /// `true` if stored.
    pub fn store<T: bytemuck::Pod + Eq>(&self, core: usize, space: &AddressSpace, addr: VAddr, value: T) -> bool {
        todo!("arm-interface-state")
    }
    pub fn clear(&self, core: usize) {
        todo!("arm-interface-state")
    }
}

/// Cycles that an instruction takes on the console, for both interpreters and the JIT.
pub fn ticks_of_arm(instruction: u32) -> u32 {
    todo!("arm-interface-state")
}
pub fn ticks_of_thumb(instruction: u32) -> u32 {
    todo!("arm-interface-state")
}

/// CP15 and CP10 accesses that do not end in the kernel: TLS registers, barriers, CNTPCT.
pub fn cp15_read(state: &CpuState, op1: u32, crn: u32, crm: u32, op2: u32) -> Option<u32> {
    todo!("arm-interface-state")
}
/// `false` if the register is not writable from user mode.
pub fn cp15_write(state: &mut CpuState, op1: u32, crn: u32, crm: u32, op2: u32, value: u32) -> bool {
    todo!("arm-interface-state")
}
