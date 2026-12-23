// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-exec-arm`: FastInterp core loop, block cache, lazy flags and ARM/VFP handlers.
//!
//! Where it differs from the C++:
//!
//! - NZCV is computed at once. The C++ does so too on arm64; elsewhere it keeps the operands until somebody asks. The
//!   flags are those of the processor either way, and [`flags`] says how.
//! - An instruction that `fast_decode` does not know goes to the reference interpreter. The C++ logs and skips it.
//! - VFP arithmetic has the results and the exception flags of `vfp`. The C++ takes host floats and looks at nothing in
//!   the FPSCR.
//! - `blx lr` jumps to the old `lr`, `uhsub8` keeps its bytes apart, `fldmx` and `fstmx` move the base by their odd word
//!   too, and `msr` changes what user mode may change.
//! - A single step runs one instruction, and Thumb ones as well. The C++ takes every one for an ARM instruction, and goes
//!   on into blocks it has decoded before.

mod alu;
mod cache;
mod flags;
mod memory;
mod misc;
#[cfg(test)]
mod tests;
mod vfp;

pub use flags::{CARRY, NZCV, OVERFLOW, add_with_carry, nz, passes, shift, subtract};

use crate::fast_decode::{ALWAYS, FastOp, FusionStats, HOT_BLOCK_THRESHOLD, Opcode, decode_one, handler};
use crate::ref_decode::{decode_arm, decode_thumb};
use crate::{CpuCore, RunContext, fast_exec_thumb, ref_exec};
use cache::BlockCache;
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_mem::{AddressSpace, PageTable};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Weak};

/// Thumb state.
const CPSR_T: u32 = 1 << 5;
/// Loads and stores of data are big endian.
const CPSR_E: u32 = 1 << 9;
/// Saturation happened. Nothing but `msr` clears it.
const CPSR_Q: u32 = 1 << 27;

/// Blocks that run in a row before the core looks at its ticks again.
const MAX_CHAINS: u32 = 16;

/// What a handler works on. NZCV is kept apart, because most handlers set or test one flag.
pub struct FastFrame<'a, 'b> {
    /// While blocks run, `r15` and NZCV in it are out of date: they are `pc` and `nzcv`. `r15` has what a `PcSetup` put
    /// there for the op behind it. The T bit is up to date.
    pub state: &'a mut CpuState,
    pub cx: &'a mut RunContext<'b>,
    /// The four flags in their places. The other bits are 0.
    pub nzcv: u32,
    pub halt: Option<Halt>,
    /// Address of the op that runs.
    pub pc: u32,
    /// Of the blocks and turns that are done, and not reported yet.
    pub ticks: u64,
    /// Blocks that may still follow this one directly.
    chains_left: u32,
}

/// Runs one op; returns how many ops to move on, 0 after a branch.
///
/// The PC moves on by itself. Who leaves the block does it with one of the methods of [`FastFrame`], which count the
/// ticks: [`FastFrame::branch`], [`FastFrame::branch_exchange`], [`FastFrame::svc`].
pub type Handler = fn(&mut FastFrame<'_, '_>, &FastOp) -> usize;
type Handlers = [Handler; handler::COUNT];

/// The table that decoded handler numbers index: ARM from here, the rest from `fast_exec_thumb`.
pub fn handlers() -> &'static [Handler; handler::COUNT] {
    static TABLE: LazyLock<Handlers> = LazyLock::new(|| {
        let mut table = arm_handlers();
        fast_exec_thumb::install(&mut table);
        table
    });
    &TABLE
}

fn arm_handlers() -> Handlers {
    let mut table: Handlers = [|f, op| f.by_reference(op); handler::COUNT];
    table[Opcode::Nop as usize] = |_, _| 1;
    // It counts for the ops before it.
    table[Opcode::EndBlock as usize] = |f, op| f.leave(op);
    table[Opcode::PcSetup as usize] = |f, op| {
        f.state.ctx.r[15] = op.imm;
        1
    };
    alu::install(&mut table);
    memory::install(&mut table);
    misc::install(&mut table);
    vfp::install(&mut table);
    table
}

/// What the body of a handler returns: nothing, or where to go on.
trait Outcome {
    fn ops(self) -> usize;
}
impl Outcome for () {
    fn ops(self) -> usize {
        1
    }
}
impl Outcome for usize {
    fn ops(self) -> usize {
        self
    }
}

/// Puts handlers into the table, each with the test of its condition in front.
macro_rules! conditional {
    ($table:ident, |$f:ident, $op:ident| $($name:ident => $body:expr,)*) => {
        $($table[crate::fast_decode::Opcode::$name as usize] = |$f, $op| {
            if !$f.holds($op) {
                return 1;
            }
            crate::fast_exec_arm::Outcome::ops($body)
        };)*
    };
}
use conditional;

impl<'a, 'b> FastFrame<'a, 'b> {
    fn new(state: &'a mut CpuState, cx: &'a mut RunContext<'b>) -> Self {
        let mut frame = Self { state, cx, nzcv: 0, halt: None, pc: 0, ticks: 0, chains_left: 0 };
        frame.load();
        frame
    }
    /// Takes PC and flags from the state, which somebody else has changed.
    fn load(&mut self) {
        self.pc = self.state.ctx.r[15];
        self.nzcv = self.state.ctx.cpsr & NZCV;
    }
    /// Brings the state up to date, for others to see.
    fn store(&mut self) {
        self.state.ctx.r[15] = self.pc;
        self.state.ctx.cpsr = self.cpsr();
    }
    fn report_ticks(&mut self) {
        match std::mem::take(&mut self.ticks) {
            0 => {}
            ticks => self.cx.env.add_ticks(ticks),
        }
    }

    pub fn cpsr(&self) -> u32 {
        self.state.ctx.cpsr & !NZCV | self.nzcv
    }
    pub fn is_thumb(&self) -> bool {
        self.state.ctx.cpsr & CPSR_T != 0
    }
    pub fn set_thumb(&mut self, thumb: bool) {
        self.state.ctx.cpsr = self.state.ctx.cpsr & !CPSR_T | if thumb { CPSR_T } else { 0 };
    }
    pub fn carry(&self) -> bool {
        self.nzcv & CARRY != 0
    }
    /// Whether the condition of the op holds.
    #[inline(always)]
    pub fn holds(&self, op: &FastOp) -> bool {
        op.cond == ALWAYS || passes(op.cond, self.nzcv)
    }

    #[inline(always)]
    pub fn reg(&self, register: u8) -> u32 {
        self.state.ctx.r[usize::from(register & 15)]
    }
    #[inline(always)]
    pub fn set_reg(&mut self, register: u8, value: u32) {
        self.state.ctx.r[usize::from(register & 15)] = value;
    }

    /// Ends the block behind this op, or at it if the PC was changed. The next one may follow directly.
    #[inline(always)]
    fn leave(&mut self, op: &FastOp) -> usize {
        self.ticks += u64::from(op.ticks);
        0
    }
    #[inline(always)]
    pub fn branch(&mut self, op: &FastOp, target: u32) -> usize {
        self.pc = target;
        self.leave(op)
    }
    /// Bit 0 of the target chooses Thumb.
    #[inline(always)]
    pub fn branch_exchange(&mut self, op: &FastOp, target: u32) -> usize {
        self.set_thumb(target & 1 != 0);
        self.branch(op, target & !1)
    }
    /// The kernel sees the time and all registers, and may switch to another thread.
    pub fn svc(&mut self, op: &FastOp) -> usize {
        self.pc = self.pc.wrapping_add(op.size.into());
        self.leave(op);
        self.report_ticks();
        self.store();
        let exit = self.cx.env.svc(self.state, op.imm & 0xFF);
        self.load();
        if exit == SvcExit::Stop {
            self.halt = Some(Halt::Reschedule);
        }
        self.chains_left = 0;
        0
    }

    /// The ARM instruction that runs, for what the op does not say.
    fn instruction(&self) -> u32 {
        let word: u32 = self.cx.space.read(VAddr(self.pc));
        // The decoder also knows the 32-bit Thumb encodings of the VFP: the same bits with the halves exchanged.
        if self.is_thumb() { word.rotate_left(16) & 0x0FFF_FFFF | 0xE000_0000 } else { word }
    }
    /// Lets the reference interpreter do this instruction.
    #[cold]
    fn by_reference(&mut self, op: &FastOp) -> usize {
        self.leave(op);
        self.run_reference();
        0
    }
    fn run_reference(&mut self) {
        let pc = VAddr(self.pc);
        let space = self.cx.space;
        let op = if self.is_thumb() { decode_thumb(space.read(pc)) } else { decode_arm(space.read(pc)) };
        self.ticks += u64::from(op.ticks);
        self.report_ticks();
        self.store();
        self.halt = ref_exec::execute(&op, self.state, self.cx);
        self.load();
        self.chains_left = 0;
    }

    /// If there is no code at the PC, uses up the slice, so that other threads still run.
    fn has_code(&mut self) -> bool {
        // The page of the first byte decides, as in the C++.
        let mapped = self.cx.space.is_mapped(VAddr(self.pc), 1);
        if !mapped {
            static SEEN: AtomicU32 = AtomicU32::new(0);
            if SEEN.fetch_add(1, Relaxed) < 5 {
                let (thumb, lr) = (self.is_thumb(), self.state.ctx.r[14]);
                log::error!("PC {:08X} in unmapped memory (thumb={thumb}, lr={lr:08X})", self.pc);
            }
            self.ticks += self.cx.env.ticks_left();
        }
        mapped
    }

    #[inline(always)]
    fn run_ops(&mut self, handlers: &Handlers, ops: &[FastOp]) {
        let mut at = 0;
        loop {
            let op = &ops[at];
            let moved = handlers[op.handler as usize % handler::COUNT](self, op);
            if moved == 0 {
                return;
            }
            self.pc = self.pc.wrapping_add(op.size.into());
            at += moved;
        }
    }
}

/// The interpreter for hosts without the JIT.
pub struct FastInterpreter {
    handlers: &'static Handlers,
    cache: BlockCache,
    /// The blocks are of this address space.
    table: Weak<PageTable>,
    /// For single steps.
    step: Vec<FastOp>,
    pub stats: FusionStats,
    /// Whether loops that run often get faster handlers. Off only to measure what that brings.
    pub reoptimize: bool,
}

impl Default for FastInterpreter {
    fn default() -> Self {
        Self::new()
    }
}

impl FastInterpreter {
    pub fn new() -> Self {
        Self::with_handlers(handlers())
    }
    fn with_handlers(handlers: &'static Handlers) -> Self {
        Self {
            handlers,
            cache: BlockCache::new(),
            table: Weak::new(),
            step: Vec::new(),
            stats: FusionStats::default(),
            reoptimize: true,
        }
    }

    /// Most switches of threads stay in the process, so only another page table drops the blocks.
    fn use_table_of(&mut self, space: &AddressSpace) {
        // The `Weak` keeps the address from being used again.
        if self.table.as_ptr() != Arc::as_ptr(&space.table) {
            self.table = Arc::downgrade(&space.table);
            self.cache.clear();
        }
    }

    /// Runs the block at the PC and those that follow directly.
    fn run_blocks(&mut self, f: &mut FastFrame<'_, '_>) {
        let thumb = f.is_thumb();
        let (mut slot, found) = self.cache.find_or_allocate(f.pc);
        let block = &mut self.cache.blocks[slot];
        if !found || block.thumb != thumb {
            block.decode(f.cx.space, thumb, &mut self.stats);
        }

        f.chains_left = MAX_CHAINS;
        loop {
            f.run_ops(self.handlers, &self.cache.blocks[slot].ops);
            let next = if f.chains_left > 0 { self.cache.next(slot, f.pc, f.is_thumb()) } else { None };
            let block = &mut self.cache.blocks[slot];
            block.exec_count = block.exec_count.saturating_add(1);
            if let Some(next) = next {
                f.chains_left -= 1;
                slot = next;
                continue;
            }
            // A block that follows itself passes the threshold in between.
            if block.exec_count >= HOT_BLOCK_THRESHOLD && !block.hot {
                block.hot = true;
                self.stats.hot_blocks_detected += 1;
                if self.reoptimize {
                    block.reoptimize(&mut self.stats);
                }
            }
            return;
        }
    }

    fn run_one(&mut self, f: &mut FastFrame<'_, '_>) {
        // The handlers know little-endian data only. Games do not use the other.
        if f.state.ctx.cpsr & CPSR_E != 0 {
            return f.run_reference();
        }
        self.step.clear();
        decode_one(f.cx.space, f.pc, f.is_thumb(), &mut self.step);
        f.run_ops(self.handlers, &self.step);
    }
}

impl CpuCore for FastInterpreter {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        self.use_table_of(cx.space);
        let mut f = FastFrame::new(state, cx);
        // Ticks are reported after each run of blocks. An event that was put into the middle of the slice then ends it
        // soon, as with the JIT, and is not run over.
        let halt = loop {
            if let Some(halt) = f.halt {
                break halt;
            }
            if f.cx.env.ticks_left() == 0 {
                break Halt::SliceEnd;
            }
            if f.cx.env.breakpoint(VAddr(f.pc)) {
                break Halt::Breakpoint;
            }
            if f.has_code() {
                if f.cx.env.debugging() || f.state.ctx.cpsr & CPSR_E != 0 {
                    self.run_one(&mut f);
                } else {
                    self.run_blocks(&mut f);
                }
            }
            f.report_ticks();
        };
        f.store();
        halt
    }

    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        let mut f = FastFrame::new(state, cx);
        if f.has_code() {
            self.run_one(&mut f);
        }
        f.report_ticks();
        f.store();
        f.halt.unwrap_or(Halt::SliceEnd)
    }

    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        self.cache.invalidate(addr.0, len);
    }
    fn clear_code(&mut self) {
        self.cache.clear();
    }
}
