// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: the code that is always there: the way in and out, the dispatcher, and calls out.

use super::state::{HostRegisters, PC, StackFrame, State};
use super::{Callout, Frame};
use crate::jit_asm::assembler::bit_imm;
use crate::jit_asm::assembler::{Access, AddSub, Assembler, HostExtend, HostShift, Indexing, Label, Logic, PairOf, SP};
use crate::jit_asm::{abi, host_reg};
use crate::jit_direct::{FLAGS_ASIDE, JUMP_TARGET};
use std::mem::offset_of;

/// What a trampoline calls. It may change every register but the link register (which has its own meaning) and the
/// fixed ones. Of the result see [`Emitter::call_out`].
pub type Callee = unsafe extern "C" fn(*mut Frame, *mut HostRegisters) -> u64;

/// Gives the ticks that were used.
pub type Run = unsafe extern "C" fn(
    entry: usize,
    state: *mut State,
    halt: *const u32,
    ticks: i64,
    step: u32,
    dispatch_table: *const super::state::DispatchEntry,
    page_access: *const u8,
    memory: u64,
) -> i64;

pub struct Callees {
    /// The dispatcher has no code for where the state says the program is.
    pub find: Callee,
    /// The host refused an access of translated code.
    pub fault: Callee,
    /// Direct code has not made an access that would fault. The link register says which.
    pub soft_access: Callee,
    /// A jump by the entry table to where there is no entry.
    pub miss: Callee,
    /// By [`Callout::index`]. The first two are none.
    pub callouts: [Callee; Callout::COUNT],
}

/// Where in the code things are: offsets in bytes when they are emitted, addresses once they are placed.
#[derive(Clone, Copy, Default)]
pub struct Prelude {
    pub run: usize,
    pub fault: usize,
    pub soft_access: usize,
    pub miss: usize,
    pub exit: usize,
    pub exit_flags_aside: usize,
    pub exit_to_target: usize,
    pub callouts: [usize; Callout::COUNT],
}

impl Prelude {
    pub fn at(self, start: usize) -> Self {
        let Self { run, fault, soft_access, miss, exit, exit_flags_aside, exit_to_target, callouts } = self;
        Self {
            run: start + run,
            fault: start + fault,
            soft_access: start + soft_access,
            miss: start + miss,
            exit: start + exit,
            exit_flags_aside: start + exit_flags_aside,
            exit_to_target: start + exit_to_target,
            callouts: callouts.map(|offset| start + offset),
        }
    }
    pub fn dispatcher(&self) -> usize {
        self.callouts[Callout::ReturnToDispatcher.index()]
    }
    pub fn leave(&self) -> usize {
        self.callouts[Callout::ReturnFromRun.index()]
    }
}

const T0: u8 = host_reg::SCRATCH[0];
const T1: u8 = host_reg::SCRATCH[1];
const LINK: u8 = 30;
const FRAME: u32 = size_of::<StackFrame>() as u32;
const REGS: u32 = offset_of!(State, regs) as u32;
const UPPER: u32 = offset_of!(State, upper) as u32;
const CYCLES: u32 = offset_of!(StackFrame, cycles_to_run) as u32;
const HOST_FPCR: u32 = offset_of!(StackFrame, host_fpcr) as u32;
const HALT: u32 = offset_of!(StackFrame, halt) as u32;

pub fn emit(callees: &Callees) -> (Vec<u32>, Prelude) {
    let mut code = Assembler::default();
    let (dispatcher, leave) = (code.new_label(), code.new_label());
    let mut emitter = Emitter { code, dispatcher, leave };
    let mut prelude = Prelude { run: emitter.run(), ..Prelude::default() };
    let find = emitter.call_out(callees.find, false);
    prelude.callouts[0] = emitter.dispatcher(find);
    prelude.callouts[1] = emitter.leave();
    for index in 2..Callout::COUNT {
        prelude.callouts[index] = emitter.call_out(callees.callouts[index], true).1;
    }
    prelude.fault = emitter.call_out(callees.fault, false).1;
    prelude.soft_access = emitter.call_out(callees.soft_access, false).1;
    prelude.miss = emitter.call_out(callees.miss, false).1;
    emitter.exits(&mut prelude);
    emitter.code.finish().expect("the prelude is short");
    (emitter.code.code, prelude)
}

struct Emitter {
    code: Assembler,
    dispatcher: Label,
    leave: Label,
}

impl Emitter {
    fn offset(&self) -> usize {
        self.code.offset() as usize
    }

    /// The host's floating point instructions round as the guest's do from here on. Uses the register.
    fn guest_fpcr(&mut self, scratch: u8) {
        let modes = bit_imm(0xFFFF_0000).expect("a run of ones");
        self.code.ldr_w(scratch, host_reg::STATE, UPPER);
        self.code.logic_imm(Logic::And, scratch, scratch, modes);
        self.code.msr_fpcr(scratch);
    }

    /// To the address in x16, with everything where code of another piece expects it.
    fn go(&mut self) {
        abi::emit_direct_bases(&mut self.code);
        self.code.br(T0);
    }

    /// See [`Run`].
    fn run(&mut self) -> usize {
        let start = self.offset();
        let c = &mut self.code;
        abi::emit_push(c, abi::CALLEE_SAVED, FRAME);
        c.mov_x(host_reg::STATE, 1);
        c.mov_x(host_reg::HALT, 2);
        c.str_x(2, SP, HALT);
        c.str_x(5, SP, offset_of!(StackFrame, dispatch_table) as u32);
        c.str_x(6, SP, offset_of!(StackFrame, page_access) as u32);
        c.mov_x(host_reg::MEMORY, 7);
        c.ldr_x(host_reg::ENTRY_TABLE, host_reg::STATE, offset_of!(State, entry_table) as u32);
        // Kept one lower than what is left: "none left" is then the sign of the count, which a block tests without a
        // comparison and without touching the flags.
        c.str_x(3, SP, CYCLES);
        c.add_sub_imm(AddSub::SUB.x(), host_reg::TICKS, 3, 1);
        c.mrs_fpcr(T0);
        c.str_w(T0, SP, HOST_FPCR);
        self.guest_fpcr(T0);

        let c = &mut self.code;
        c.ldr_w(T0, host_reg::STATE, offset_of!(State, fpsr) as u32);
        c.msr_fpsr(T0);
        abi::emit_transfer_guest_registers(c, true, REGS);
        // The stack pointer as host address, see jit_direct.
        let sp = abi::GUEST_GPR[13];
        c.add_sub_ext(AddSub::ADD.x(), sp, host_reg::MEMORY, sp, HostExtend::Uxtw, 0);
        let fp = offset_of!(State, fp) as u32;
        abi::emit_transfer_guest_fp_registers(c, true, fp, abi::GUEST_FPR_COUNT_DIRECT);
        c.ldr_w(T0, host_reg::STATE, offset_of!(State, nzcv) as u32);
        c.msr_nzcv(T0);

        let (step, enter) = (c.new_label(), c.new_label());
        c.cbz(false, true, 4, step);
        c.ldar_w(T0, host_reg::HALT);
        c.cbz(false, true, T0, self.leave);
        c.bind(enter);
        c.mov_x(T0, 0);
        self.go();
        // One instruction: the dispatcher finds that it is to stop.
        let c = &mut self.code;
        c.bind(step);
        c.mov_imm(T0, super::halt::STEP);
        c.str_w(T0, host_reg::HALT, 0);
        c.branch(enter);
        start
    }

    fn dispatcher(&mut self, (find, _): (Label, usize)) -> usize {
        let start = self.offset();
        let c = &mut self.code;
        let miss = c.new_label();
        c.bind(self.dispatcher);
        c.ldr_x(T1, SP, HALT);
        c.ldar_w(T0, T1);
        c.cbz(false, true, T0, self.leave);
        c.tbz(true, host_reg::TICKS, 63, self.leave);

        // The block for where the guest is now, if it is the one this was last asked for with these bits of the
        // address: found without leaving generated code, and without touching the flags. DispatchEntry::slot.
        c.mem_unscaled(Access::LOAD_X, 0, host_reg::STATE, PC as i32);
        c.ldr_x(T0, SP, offset_of!(StackFrame, dispatch_table) as u32);
        c.logic_reg(Logic::Eor, false, 1, 0, 0, HostShift::Lsl, 16);
        c.ubfx(1, 1, 2, 16);
        c.add_sub_reg(AddSub::ADD.x(), T0, T0, 1, HostShift::Lsl, 4);
        c.pair(true, PairOf::X, [2, 3], T0, 0, Indexing::Offset);
        c.logic_reg_x(Logic::Eor, false, 2, 2, 0);
        c.cbz(true, true, 2, miss);
        c.mov_x(T0, 3);
        self.go();

        self.code.bind(miss);
        abi::emit_direct_bases(&mut self.code);
        self.code.branch(find);
        start
    }

    fn leave(&mut self) -> usize {
        let start = self.offset();
        let c = &mut self.code;
        c.bind(self.leave);
        abi::emit_transfer_guest_registers(c, false, REGS);
        let fp = offset_of!(State, fp) as u32;
        abi::emit_transfer_guest_fp_registers(c, false, fp, abi::GUEST_FPR_COUNT_DIRECT);
        c.mrs_nzcv(T0);
        c.str_w(T0, host_reg::STATE, offset_of!(State, nzcv) as u32);
        c.mrs_fpsr(T0);
        c.str_w(T0, host_reg::STATE, offset_of!(State, fpsr) as u32);
        c.ldr_w(T0, SP, HOST_FPCR);
        c.msr_fpcr(T0);
        c.ldr_x(0, SP, CYCLES);
        c.add_sub_reg(AddSub::SUB.x(), 0, 0, host_reg::TICKS, HostShift::Lsl, 0);
        c.add_sub_imm(AddSub::SUB.x(), 0, 0, 1);
        abi::emit_pop(c, abi::CALLEE_SAVED, FRAME);
        c.ret(LINK);
        start
    }

    /// Every register is put where the function finds it and taken from there again. `returns`: goes on behind where it
    /// was called. Otherwise the function says where, and the link register is lost: code of the direct translator keeps
    /// nothing in it, nor do slow paths.
    ///
    /// The function runs in the host's own floating point mode. (In the C++ it runs in the guest's, also a service that
    /// computes sound; Rust does not allow that.)
    fn call_out(&mut self, callee: Callee, returns: bool) -> (Label, usize) {
        const SIZE: u32 = size_of::<HostRegisters>() as u32;
        const FLAGS: i32 = offset_of!(HostRegisters, nzcv) as i32;
        const Q: i32 = offset_of!(HostRegisters, q) as i32;
        const LINK_AT: u32 = LINK as u32 * 8;
        let start = self.offset();
        let c = &mut self.code;
        let label = c.new_label();
        c.bind(label);
        let transfer = |c: &mut Assembler, load: bool, of: PairOf, count: u8, at: i32, size: i32| {
            for r in (0..count).step_by(2) {
                c.pair(load, of, [r, r + 1], SP, at + r as i32 * size, Indexing::Offset);
            }
        };
        c.add_sub_imm(AddSub::SUB.x(), SP, SP, SIZE);
        transfer(c, false, PairOf::X, 30, 0, 8);
        c.str_x(LINK, SP, LINK_AT);
        c.mrs_nzcv(0);
        c.mrs_fpsr(1);
        c.pair(false, PairOf::X, [0, 1], SP, FLAGS, Indexing::Offset);
        transfer(c, false, PairOf::Q, 32, Q, 16);
        c.ldr_w(0, SP, SIZE + HOST_FPCR);
        c.msr_fpcr(0);

        c.ldr_x(0, host_reg::STATE, offset_of!(State, frame) as u32);
        c.add_sub_imm(AddSub::ADD.x(), 1, SP, 0);
        c.load_constant(T0, callee as usize as u64);
        c.blr(T0);

        self.guest_fpcr(1);
        let c = &mut self.code;
        if returns {
            c.ldr_x(LINK, SP, LINK_AT);
        } else {
            c.mov_x(LINK, 0);
        }
        transfer(c, true, PairOf::Q, 32, Q, 16);
        c.pair(true, PairOf::X, [0, 1], SP, FLAGS, Indexing::Offset);
        c.msr_nzcv(0);
        c.msr_fpsr(1);
        transfer(c, true, PairOf::X, 30, 0, 8);
        c.add_sub_imm(AddSub::ADD.x(), SP, SP, SIZE);
        if returns {
            c.ret(LINK);
        } else {
            c.br(LINK);
        }
        (label, start)
    }

    /// What the ways out of direct code have in common.
    fn exits(&mut self, prelude: &mut Prelude) {
        prelude.exit_flags_aside = self.offset();
        let c = &mut self.code;
        c.mrs_nzcv(T1);
        c.bfxil(T1, FLAGS_ASIDE, 0, 30);
        c.msr_nzcv(T1);
        prelude.exit = self.offset();
        let c = &mut self.code;
        c.str_w(T0, host_reg::STATE, PC);
        c.branch(self.dispatcher);

        prelude.exit_to_target = self.offset();
        let c = &mut self.code;
        let thumb = c.new_label();
        let without = |bits: u32| bit_imm(!bits).expect("a run of ones");
        c.tbz(true, JUMP_TARGET, 0, thumb);
        c.logic_imm(Logic::And, T0, JUMP_TARGET, without(3));
        c.str_w(T0, host_reg::STATE, PC);
        c.branch(self.dispatcher);
        c.bind(thumb);
        c.logic_imm(Logic::And, T0, JUMP_TARGET, without(1));
        c.ldr_w(T1, host_reg::STATE, UPPER);
        c.logic_imm(Logic::Orr, T1, T1, bit_imm(1).expect("a one"));
        c.pair(false, PairOf::W, [T0, T1], host_reg::STATE, PC as i32, Indexing::Offset);
        c.branch(self.dispatcher);
    }
}

/// What a jump by the entry table to Thumb code goes to: the state says where that is, and this writes it there.
pub fn jump_to_thumb(pc: u32, upper: u32) -> Vec<u32> {
    let mut code = Assembler::default();
    code.mov_imm(T0, pc);
    code.mov_imm(T1, upper);
    code.pair(false, PairOf::W, [T0, T1], host_reg::STATE, PC as i32, Indexing::Offset);
    code.code
}
