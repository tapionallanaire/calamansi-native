// SPDX-License-Identifier: GPL-3.0-or-later
//! From a shader program to A64 (`shader/shader_jit_a64_compiler.cpp`).
//!
//! Every word of the program memory becomes code, in its order, so that a run can begin anywhere. Scopes are therefore
//! laid out once, by where they are in the program: what a `break` leaves or an `else` skips does not depend on how the
//! code was come to.
//!
//! A few things are not as in the C++ of this host, where it goes wrong and the interpreter does not, which small batches
//! of the same program run on:
//! - `<` and `<=` do not hold for what is not a number;
//! - LG2 of a value below 1 is negative. The C++ takes the exponent as unsigned and gets 4e9. LG2 of -0 is minus infinity;
//! - a loop may call code with a loop of its own. In the C++ that one leaves the outer one with 2^32 rounds;
//! - what is left of an outer loop's rounds is not taken for the end of a call;
//! - BREAK works, not only BREAKC;
//! - a jump out of a loop takes the loop's frame off the stack. The C++ leaves that of an inner loop there, and a call
//!   around it never comes back.
//!
//! The first two are right in its x86-64 compiler as well.

use super::EmitterSlot;
use super::assembler::*;
use crate::shader::bytecode::{ConditionOp, Instruction, Op, Operands, Swizzle};
use crate::shader::{PROGRAM_WORDS, ShaderUnit, Uniforms};
use cal3ds_common::host::a64_abi::{CALLEE_SAVED, CALLER_SAVED, call_far, pop_registers, push_registers};
use std::mem::{offset_of, size_of};

// What registers are for. The first four are the arguments of the code.
const ARG_UNIFORMS: u32 = 0;
const ARG_UNIT: u32 = 1;
const ARG_ENTRY: u32 = 2;
const ARG_EMITTER: u32 = 3;
const SCRATCH: u32 = 4;
const SCRATCH_2: u32 = 5;
/// Rounds that the current loop has left, the one that runs among them. 0 outside of loops.
const LOOP_LEFT: u32 = 6;
/// What the loop counter goes up by.
const LOOP_STEP: u32 = 7;
const UNIFORMS: u32 = 9;
const ADDRESS_X: u32 = 10;
const ADDRESS_Y: u32 = 11;
/// aL.
const LOOP_COUNTER: u32 = 12;
/// Condition codes, 0 or 1.
const CONDITION_X: u32 = 13;
const CONDITION_Y: u32 = 14;
const UNIT: u32 = 15;
const EMITTER: u32 = 19;
const FRAME: u32 = 29;
const LINK: u32 = 30;
// Vector registers. The sources are free to change once they are read.
const VSCRATCH: u32 = 0;
const SRC1: u32 = 1;
const SRC2: u32 = 2;
const SRC3: u32 = 3;
const VSCRATCH_2: u32 = 4;
/// Four times 1.0.
const ONE: u32 = 14;

const LOOP_REGISTERS: u64 = 1 << LOOP_COUNTER | 1 << LOOP_STEP | 1 << LOOP_LEFT;
/// Bytes on the stack that [`Compiler::push_frame`] takes for them.
const LOOP_FRAME: u32 = 64;
/// What a called function may change and the shader needs after it.
const KEPT: u64 = CALLER_SAVED
    & (LOOP_REGISTERS
        | 1 << UNIFORMS
        | 1 << ADDRESS_X
        | 1 << ADDRESS_Y
        | 1 << CONDITION_X
        | 1 << CONDITION_Y
        | 1 << UNIT
        | 1 << LINK
        | 1 << (32 + ONE));

pub struct Code {
    pub words: Vec<u32>,
    /// Byte offset of each instruction of the program.
    pub entries: Box<[u32]>,
}

/// A stretch of the program that something is to be done at the end of.
struct Scope {
    end: u32,
    kind: ScopeKind,
}
#[derive(Clone, Copy)]
enum ScopeKind {
    /// Up to the second branch, which has `count` instructions.
    Then {
        otherwise: Label,
        count: u32,
    },
    Else {
        done: Label,
    },
    /// `saves` if there may be a loop around it, whose registers are then on the stack.
    Loop {
        /// The first instruction in it.
        begin: u32,
        start: Label,
        done: Label,
        saves: bool,
    },
}

struct Compiler<'a> {
    asm: Assembler,
    swizzles: &'a [u32; PROGRAM_WORDS],
    instructions: Vec<Label>,
    scopes: Vec<Scope>,
    /// Which instructions are in code that something calls.
    called: Vec<bool>,
    log2: Option<Label>,
    exp2: Option<Label>,
}

pub fn compile(program: &[u32; PROGRAM_WORDS], swizzles: &[u32; PROGRAM_WORDS]) -> Code {
    let mut asm = Assembler::default();
    let instructions = (0..PROGRAM_WORDS).map(|_| asm.new_label()).collect();
    let called = vec![false; PROGRAM_WORDS];
    let mut compiler = Compiler { asm, swizzles, instructions, scopes: Vec::new(), called, log2: None, exp2: None };
    compiler.begin();

    // Where a called stretch of code can end.
    let mut returns = [false; PROGRAM_WORDS];
    for instruction in program.map(Instruction) {
        if matches!(instruction.op(), Op::Call | Op::CallC | Op::CallU) {
            let (begin, end) = (instruction.target() as usize, (instruction.target() + instruction.count()) as usize);
            compiler.called[begin..end.min(PROGRAM_WORDS)].fill(true);
            // One that would end behind the memory comes to the last word before, which ends the program.
            if let Some(ends) = returns.get_mut(end) {
                *ends = true;
            }
        }
    }
    for at in 0..PROGRAM_WORDS {
        compiler.close_scopes(at as u32);
        if returns[at] {
            compiler.return_if_called(at as u32);
        }
        compiler.asm.bind(compiler.instructions[at]);
        // The last word always counts as an `end`. Some games, such as Thunder Blade and After Burner II, have malformed
        // geometry shaders without one, and would run on into whatever comes after.
        // TODO: how the console reacts to this. Most likely the counter wraps around.
        compiler.instruction(at, if at == PROGRAM_WORDS - 1 { Instruction::END } else { Instruction(program[at]) });
    }
    // Nothing runs from here on, but labels behind the memory are used.
    compiler.close_scopes(u32::MAX);
    if let Some(label) = compiler.log2 {
        compiler.log2_function(label);
    }
    if let Some(label) = compiler.exp2 {
        compiler.exp2_function(label);
    }

    let Compiler { mut asm, instructions, .. } = compiler;
    asm.fill_in_branches();
    let entries = instructions.iter().map(|&label| asm.place(label) as u32 * 4).collect();
    Code { words: asm.words, entries }
}

extern "C" fn emit(emitter: &mut EmitterSlot<'_>, unit: &mut ShaderUnit) {
    match emitter {
        Some(emitter) => {
            emitter.emit(&unit.output[unit.bank()]);
            unit.output_bank ^= 1;
        }
        None => log::error!("EMIT in a vertex shader"),
    }
}
/// Where the operands of SETEMIT are in the instruction.
const SETEMIT_SHIFT: u32 = 22;
extern "C" fn set_emit(emitter: &mut EmitterSlot<'_>, operands: u32) {
    let instruction = Instruction(operands << SETEMIT_SHIFT);
    match emitter {
        Some(emitter) => {
            emitter.set(instruction.emit_vertex(), instruction.emit_primitive(), instruction.emit_winding())
        }
        None => log::error!("SETEMIT in a vertex shader"),
    }
}

impl Compiler<'_> {
    fn begin(&mut self) {
        self.push_frame(CALLEE_SAVED);
        self.asm.rri(ADD_X_IMM, FRAME, SP, 0);
        self.asm.rr(MOV_X, UNIFORMS, ARG_UNIFORMS);
        self.asm.rr(MOV_X, UNIT, ARG_UNIT);
        self.asm.rr(MOV_X, EMITTER, ARG_EMITTER);
        for (register, offset) in address_registers() {
            self.asm.mem(LDR_W, register, UNIT, offset);
        }
        for (register, offset) in condition_codes() {
            self.asm.mem(LDRB, register, UNIT, offset);
        }
        self.asm.movz(LOOP_LEFT, 0);
        self.asm.word(FMOV_V_ONE | ONE);
        self.asm.rr(BR, 0, ARG_ENTRY);
    }
    fn end(&mut self) {
        for (register, offset) in condition_codes() {
            self.asm.mem(STRB, register, UNIT, offset);
        }
        for (register, offset) in address_registers() {
            self.asm.mem(STR_W, register, UNIT, offset);
        }
        // Leaves the frames of calls and inner loops that are still open.
        self.asm.rri(ADD_X_IMM, SP, FRAME, 0);
        self.pop_frame(CALLEE_SAVED);
        self.asm.word(RET);
    }

    /// Saves registers, and puts something below them that is not the end of a call, for [`Self::return_if_called`].
    fn push_frame(&mut self, registers: u64) {
        push_registers(&mut self.asm.words, registers, 16);
        self.asm.mov_minus_one(SCRATCH);
        self.asm.mem(STR_X, SCRATCH, SP, 0);
    }
    fn pop_frame(&mut self, registers: u64) {
        pop_registers(&mut self.asm.words, registers, 16);
    }

    fn close_scopes(&mut self, at: u32) {
        while let Some(&Scope { end, kind }) = self.scopes.last()
            && end <= at
        {
            self.scopes.pop();
            match kind {
                ScopeKind::Then { otherwise, count: 0 } => self.asm.bind(otherwise),
                ScopeKind::Then { otherwise, count } => {
                    let done = self.asm.new_label();
                    self.asm.b(done);
                    self.asm.bind(otherwise);
                    self.scopes.push(Scope { end: end + count, kind: ScopeKind::Else { done } });
                }
                ScopeKind::Else { done } => self.asm.bind(done),
                ScopeKind::Loop { start, done, saves, .. } => {
                    self.asm.rrr(ADD_W, LOOP_COUNTER, LOOP_COUNTER, LOOP_STEP);
                    self.asm.rri(SUBS_W_IMM, LOOP_LEFT, LOOP_LEFT, 1);
                    self.asm.b_if(Cond::Ne, start);
                    // As in the C++, a `break` leaves the counter as it is. The interpreter counts the round.
                    self.asm.bind(done);
                    if saves {
                        // Only a surrounding loop gets its counter back, and that has at least one round left.
                        self.asm.rr(MOV_X, SCRATCH, LOOP_COUNTER);
                        self.pop_frame(LOOP_REGISTERS);
                        self.asm.cmp(SUBS_W_IMM, LOOP_LEFT, 0);
                        self.asm.csel_w(LOOP_COUNTER, SCRATCH, LOOP_COUNTER, Cond::Eq);
                    } else {
                        self.asm.movz(LOOP_LEFT, 0); // It is not after a `break`.
                    }
                }
            }
        }
    }

    /// Goes back to behind the call if this is where the called code ends: that is below its return address.
    fn return_if_called(&mut self, at: u32) {
        let not_here = self.asm.new_label();
        self.asm.mem(LDR_X, SCRATCH, SP, 0);
        self.asm.cmp(SUBS_W_IMM, SCRATCH, at);
        self.asm.b_if(Cond::Ne, not_here);
        self.asm.word(RET);
        self.asm.bind(not_here);
    }
    fn call(&mut self, instruction: Instruction) {
        self.asm.movz(SCRATCH, instruction.target() + instruction.count());
        self.asm.push(SCRATCH, LINK);
        self.asm.bl(self.instructions[instruction.target() as usize]);
        self.asm.pop(ZR, LINK);
    }

    fn instruction(&mut self, at: usize, instruction: Instruction) {
        if let Some(operands) = instruction.operands() {
            return self.arithmetic(instruction, operands);
        }
        let op = instruction.op();
        // The flags say NE if the condition holds.
        match op {
            Op::JmpC | Op::CallC | Op::IfC | Op::BreakC => self.condition(instruction),
            Op::JmpU | Op::CallU | Op::IfU => {
                self.asm.mem(LDRB, SCRATCH, UNIFORMS, offset_of!(Uniforms, b) + instruction.bool_uniform());
                self.asm.cmp(SUBS_W_IMM, SCRATCH, 0);
            }
            _ => {}
        }
        let target = instruction.target();
        match op {
            Op::Nop => {}
            Op::End => self.end(),
            Op::JmpC | Op::JmpU => {
                let inverted = op == Op::JmpU && instruction.jumps_if_clear();
                let conditions = if inverted { [Cond::Eq, Cond::Ne] } else { [Cond::Ne, Cond::Eq] };
                self.jump(conditions, target);
            }
            Op::Call => self.call(instruction),
            Op::CallC | Op::CallU => {
                let skip = self.asm.new_label();
                self.asm.b_if(Cond::Eq, skip);
                self.call(instruction);
                self.asm.bind(skip);
            }
            Op::IfC | Op::IfU => {
                let otherwise = self.asm.new_label();
                self.asm.b_if(Cond::Eq, otherwise);
                let kind = ScopeKind::Then { otherwise, count: instruction.count() };
                self.scopes.push(Scope { end: target, kind });
            }
            Op::Loop => self.begin_loop(at, instruction),
            Op::Break | Op::BreakC => {
                let innermost = self.scopes.iter().rev().find_map(|scope| match scope.kind {
                    ScopeKind::Loop { done, .. } => Some(done),
                    _ => None,
                });
                match innermost {
                    Some(done) if op == Op::Break => self.asm.b(done),
                    Some(done) => self.asm.b_if(Cond::Ne, done),
                    None => {} // Outside of a loop there is nothing to leave.
                }
            }
            Op::Emit => self.call_host(emit as *const () as u64, |asm| asm.rr(MOV_X, 1, UNIT)),
            Op::SetEmit => {
                self.call_host(set_emit as *const () as u64, |asm| asm.movz(1, instruction.0 >> SETEMIT_SHIFT & 0xF));
            }
            _ => log::error!("Unhandled shader instruction {:#010x}", instruction.0),
        }
    }

    /// Jumps on the first condition, which the second is the opposite of.
    fn jump(&mut self, [condition, opposite]: [Cond; 2], target: u32) {
        // Which loops it leaves. A scope is only closed after those in it, so it may go on for longer than it says.
        let (mut end, mut frames, mut leaves_outermost) = (0, 0, false);
        for scope in self.scopes.iter().rev() {
            let otherwise = if let ScopeKind::Then { count, .. } = scope.kind { count } else { 0 };
            end = end.max(scope.end + otherwise);
            if let ScopeKind::Loop { begin, saves, .. } = scope.kind
                && !(begin..end).contains(&target)
            {
                frames += u32::from(saves);
                leaves_outermost |= !saves;
            }
        }
        let to = self.instructions[target as usize];
        if frames == 0 && !leaves_outermost {
            return self.asm.b_if(condition, to);
        }
        let stay = self.asm.new_label();
        self.asm.b_if(opposite, stay);
        if frames != 0 {
            // The last frame has the registers of the loop that it comes to. The counter stays as it is.
            let skipped = (frames - 1) * LOOP_FRAME;
            self.asm.rri(ADD_X_IMM_LSL12, SP, SP, skipped >> 12);
            self.asm.rri(ADD_X_IMM, SP, SP, skipped & 0xFFF);
            self.asm.rr(MOV_X, SCRATCH, LOOP_COUNTER);
            self.pop_frame(LOOP_REGISTERS);
            self.asm.rr(MOV_X, LOOP_COUNTER, SCRATCH);
        }
        if leaves_outermost {
            self.asm.movz(LOOP_LEFT, 0);
        }
        self.asm.b(to);
        self.asm.bind(stay);
    }

    fn condition(&mut self, instruction: Instruction) {
        let [x, y] = instruction.condition_reference();
        // Each code turned round if it is compared with 0, so that 1 means equal.
        let equal = |asm: &mut Assembler, code, reference: bool, scratch| {
            if reference {
                return code;
            }
            asm.rr(EOR_X_1, scratch, code);
            scratch
        };
        match instruction.condition_op() {
            op @ (ConditionOp::Or | ConditionOp::And) => {
                let x = equal(&mut self.asm, CONDITION_X, x, SCRATCH);
                let y = equal(&mut self.asm, CONDITION_Y, y, SCRATCH_2);
                if op == ConditionOp::And {
                    self.asm.rrr(TST_X, 0, x, y);
                } else {
                    self.asm.rrr(ORR_X, SCRATCH, x, y);
                    self.asm.cmp(SUBS_X_IMM, SCRATCH, 0);
                }
            }
            ConditionOp::JustX => self.asm.cmp(SUBS_X_IMM, CONDITION_X, !x as u32),
            ConditionOp::JustY => self.asm.cmp(SUBS_X_IMM, CONDITION_Y, !y as u32),
        }
    }

    fn begin_loop(&mut self, at: usize, instruction: Instruction) {
        let nested = self.scopes.iter().any(|scope| matches!(scope.kind, ScopeKind::Loop { .. }));
        let saves = nested || self.called[at];
        if saves {
            self.push_frame(LOOP_REGISTERS);
        }
        // Rounds after the first, start and step, a byte each.
        self.asm.mem(LDR_W, LOOP_LEFT, UNIFORMS, offset_of!(Uniforms, i) + 4 * instruction.int_uniform());
        self.asm.ubfx_w(LOOP_COUNTER, LOOP_LEFT, 8, 8);
        self.asm.ubfx_w(LOOP_STEP, LOOP_LEFT, 16, 8);
        self.asm.ubfx_w(LOOP_LEFT, LOOP_LEFT, 0, 8);
        self.asm.rri(ADD_W_IMM, LOOP_LEFT, LOOP_LEFT, 1);
        let (start, done) = (self.asm.new_label(), self.asm.new_label());
        self.asm.bind(start);
        let kind = ScopeKind::Loop { begin: at as u32 + 1, start, done, saves };
        self.scopes.push(Scope { end: instruction.target() + 1, kind });
    }

    /// Calls a function that takes the emitter and what `argument` puts into X1.
    fn call_host(&mut self, function: u64, argument: impl FnOnce(&mut Assembler)) {
        push_registers(&mut self.asm.words, KEPT, 0);
        self.asm.rr(MOV_X, 0, EMITTER);
        argument(&mut self.asm);
        // The code has no place yet, so it cannot be near: as if it were far from anything.
        call_far(&mut self.asm.words, function ^ 1 << 62, function);
        pop_registers(&mut self.asm.words, KEPT, 0);
    }

    /// Loads source 0, 1 or 2, with its components in order and its sign.
    fn source(&mut self, operands: &Operands, n: usize, to: u32) {
        let asm = &mut self.asm;
        let register = usize::from(operands.sources[n]);
        match register {
            0..0x10 => asm.mem(LDR_Q, to, UNIT, offset_of!(ShaderUnit, input) + 16 * register),
            0x10..0x20 => asm.mem(LDR_Q, to, UNIT, offset_of!(ShaderUnit, temporary) + 16 * (register - 0x10)),
            _ if n != operands.wide || operands.address == 0 => {
                asm.mem(LDR_Q, to, UNIFORMS, offset_of!(Uniforms, f) + 16 * (register - 0x20));
            }
            _ => {
                let address = [ADDRESS_X, ADDRESS_Y, LOOP_COUNTER][operands.address - 1];
                // An offset that does not fit a signed byte does nothing.
                asm.rri(ADD_W_IMM, SCRATCH_2, address, 128);
                asm.cmp(SUBS_W_IMM, SCRATCH_2, 256);
                asm.csel_w(SCRATCH, address, ZR, Cond::Lo);
                asm.rri(ADD_W_IMM, SCRATCH, SCRATCH, register as u32 - 0x20);
                asm.rr(AND_W_7F, SCRATCH, SCRATCH);
                // There is nothing behind the last uniform, which reads as ones.
                asm.rrr(ORR_V, to, ONE, ONE);
                asm.cmp(SUBS_W_IMM, SCRATCH, 95);
                let loaded = asm.new_label();
                asm.b_if(Cond::Gt, loaded);
                asm.rrr(LDR_Q_INDEXED, to, UNIFORMS, SCRATCH);
                asm.bind(loaded);
            }
        }

        let swizzle = Swizzle(self.swizzles[operands.descriptor]);
        let selector = [0, 1, 2, 3].map(|i| swizzle.selector(n, i) as u32);
        if selector == [selector[0]; 4] {
            asm.dup_v(to, to, selector[0]);
        } else if selector != [0, 1, 2, 3] {
            asm.rrr(ORR_V, VSCRATCH, to, to);
            for (i, from) in (0..).zip(selector).filter(|(i, from)| i != from) {
                asm.ins(to, i, VSCRATCH, from);
            }
        }
        if swizzle.negates(n) {
            asm.rr(FNEG_V, to, to);
        }
    }

    fn store(&mut self, operands: &Operands, from: u32) {
        let asm = &mut self.asm;
        let (base, offset) = match operands.dest {
            index @ 0..0x10 => {
                const { assert!(size_of::<crate::AttributeBuffer>() == 1 << 8) };
                asm.mem(LDRB, SCRATCH, UNIT, offset_of!(ShaderUnit, output_bank));
                asm.rrr(ADD_X_LSL8, SCRATCH, UNIT, SCRATCH);
                (SCRATCH, offset_of!(ShaderUnit, output) + 16 * index)
            }
            index => (UNIT, offset_of!(ShaderUnit, temporary) + 16 * (index & 0xF)),
        };
        let swizzle = Swizzle(self.swizzles[operands.descriptor]);
        match [0, 1, 2, 3].map(|i| swizzle.writes(i)) {
            [true, true, true, true] => asm.mem(STR_Q, from, base, offset),
            [true, false, false, false] => asm.mem(STR_S, from, base, offset),
            [true, true, false, false] => asm.mem(STR_D, from, base, offset),
            [true, true, true, false] => {
                asm.dup_s(VSCRATCH, from, 2);
                asm.mem(STR_D, from, base, offset);
                asm.mem(STR_S, VSCRATCH, base, offset + 8);
            }
            [false, false, false, false] => {}
            written => {
                asm.mem(LDR_Q, VSCRATCH, base, offset);
                for (i, _) in (0..).zip(written).filter(|(_, written)| *written) {
                    asm.ins(VSCRATCH, i, from, i);
                }
                asm.mem(STR_Q, VSCRATCH, base, offset);
            }
        }
    }

    /// SRC1 times SRC2. 0 times infinity is 0 on the PICA, not NaN. FMULX differs from FMUL only there, so where the
    /// two are not the same bits the result becomes 0. A source that is not a number gives the same with both.
    fn multiply(&mut self) {
        self.asm.rrr(FMULX_V, VSCRATCH, SRC1, SRC2);
        self.asm.rrr(FMUL_V, SRC1, SRC1, SRC2);
        self.asm.rrr(CMEQ_V, VSCRATCH, VSCRATCH, SRC1);
        self.asm.rrr(AND_V, SRC1, SRC1, VSCRATCH);
    }

    fn arithmetic(&mut self, instruction: Instruction, operands: Operands) {
        let op = instruction.op();
        let swizzle = Swizzle(self.swizzles[operands.descriptor]);
        let sources = match op {
            Op::Dst | Op::DstI | Op::Lit => {
                return log::error!("Unhandled arithmetic shader instruction {:#010x}", instruction.0);
            }
            Op::Mova if !swizzle.writes(0) && !swizzle.writes(1) => return,
            Op::Mov | Op::Mova | Op::Flr | Op::Rcp | Op::Rsq | Op::Ex2 | Op::Lg2 => 1,
            Op::Mad | Op::MadI => 3,
            _ => 2,
        };
        for (n, to) in [SRC1, SRC2, SRC3].into_iter().enumerate().take(sources) {
            self.source(&operands, n, to);
        }

        let asm = &mut self.asm;
        match op {
            Op::Add => asm.rrr(FADD_V, SRC1, SRC1, SRC2),
            Op::Mul => self.multiply(),
            Op::Mad | Op::MadI => {
                self.multiply();
                self.asm.rrr(FADD_V, SRC1, SRC1, SRC3);
            }
            Op::Dp3 | Op::Dp4 | Op::Dph | Op::DphI => {
                if matches!(op, Op::Dph | Op::DphI) {
                    asm.ins(SRC1, 3, ONE, 0);
                }
                self.multiply();
                if op == Op::Dp3 {
                    self.asm.ins_w(SRC1, 3, ZR);
                }
                self.asm.rrr(FADDP_V, SRC1, SRC1, SRC1);
                self.asm.rr(FADDP_S, SRC1, SRC1);
                self.asm.dup_v(SRC1, SRC1, 0);
            }
            Op::Sge | Op::SgeI => {
                asm.rrr(FCMGE_V, SRC1, SRC1, SRC2);
                asm.rrr(AND_V, SRC1, SRC1, ONE);
            }
            Op::Slt | Op::SltI => {
                asm.rrr(FCMGT_V, SRC1, SRC2, SRC1);
                asm.rrr(AND_V, SRC1, SRC1, ONE);
            }
            Op::Flr => asm.rr(FRINTM_V, SRC1, SRC1),
            // `a > b ? a : b` and `a < b ? a : b`, in this form for what is not a number.
            Op::Max | Op::Min => {
                let (n, m) = if op == Op::Max { (SRC1, SRC2) } else { (SRC2, SRC1) };
                asm.rrr(FCMGT_V, VSCRATCH, n, m);
                asm.rrr(BIF_V, SRC1, SRC2, VSCRATCH);
            }
            // The estimates of the processor (FRECPE, FRSQRTE) are too far off: 1 / 1 would be 0.998.
            Op::Rcp | Op::Rsq => {
                if op == Op::Rsq {
                    asm.rr(FSQRT_S, SRC1, SRC1);
                }
                asm.rrr(FDIV_S, SRC1, ONE, SRC1);
                asm.dup_v(SRC1, SRC1, 0);
            }
            Op::Ex2 | Op::Lg2 => {
                let function = if op == Op::Ex2 { &mut self.exp2 } else { &mut self.log2 };
                let function = *function.get_or_insert_with(|| asm.new_label());
                asm.push(LINK, ZR);
                asm.bl(function);
                asm.pop(LINK, ZR);
            }
            Op::Mova => {
                asm.rr(FCVTZS_V, SRC1, SRC1);
                for (i, register) in [ADDRESS_X, ADDRESS_Y].into_iter().enumerate().filter(|&(i, _)| swizzle.writes(i))
                {
                    asm.umov_w(register, SRC1, i as u32);
                }
                return;
            }
            Op::Cmp => return self.compare(instruction),
            _ => {} // MOV
        }
        self.store(&operands, SRC1);
    }

    fn compare(&mut self, instruction: Instruction) {
        const CONDITIONS: [Cond; 6] = [Cond::Eq, Cond::Ne, Cond::Mi, Cond::Ls, Cond::Gt, Cond::Ge];
        for (lane, (comparison, code)) in
            (0..).zip(instruction.comparisons().into_iter().zip([CONDITION_X, CONDITION_Y]))
        {
            let Some(&condition) = CONDITIONS.get(comparison) else {
                log::error!("Unknown shader comparison {comparison}");
                continue;
            };
            let (mut a, mut b) = (SRC1, SRC2);
            if lane != 0 {
                (a, b) = (VSCRATCH, VSCRATCH_2);
                self.asm.dup_s(a, SRC1, lane);
                self.asm.dup_s(b, SRC2, lane);
            }
            self.asm.rrr(FCMP_S, 0, a, b);
            self.asm.cset_x(code, condition);
        }
    }

    /// `((c0 * x + c1) * x + c2) ...` of SRC1, into VSCRATCH_2. Changes SRC3.
    fn polynomial(&mut self, coefficients: std::ops::Range<usize>) {
        for (i, place) in coefficients.enumerate() {
            if i == 0 {
                self.asm.load_literal(VSCRATCH_2, place);
                continue;
            }
            self.asm.rrr(FMUL_S, VSCRATCH_2, VSCRATCH_2, SRC1);
            self.asm.load_literal(SRC3, place);
            self.asm.rrr(FADD_S, VSCRATCH_2, VSCRATCH_2, SRC3);
        }
    }
    /// Constants, and where they are.
    fn literals<const N: usize>(&mut self, values: [u32; N]) -> usize {
        self.asm.words.extend(values);
        self.asm.words.len() - N
    }

    /// Log2 of the first component of SRC1, to all four.
    ///
    /// The mantissa, from 1 to below 2, goes through a minimax polynomial that was fit for log2(x) / (x - 1), and that
    /// times x - 1 is added to the exponent.
    fn log2_function(&mut self, function: Label) {
        let coefficients = self.literals([0x3D74_552F, 0xBEEE_7397, 0x3FBD_96DD, 0xC021_53F6, 0x4038_D96C]);
        let minus_infinity = self.literals([0xFF80_0000]);
        let nan = self.literals([0x7FC0_0000]);
        let [zero, negative, done] = [(); 3].map(|_| self.asm.new_label());

        self.asm.bind(function);
        self.asm.rr(FCMP_S_ZERO, 0, SRC1);
        self.asm.b_if(Cond::Vs, done); // Not a number, and stays that.
        self.asm.b_if(Cond::Eq, zero);
        self.asm.b_if(Cond::Mi, negative);

        self.asm.rr(FMOV_W_S, SCRATCH, SRC1);
        self.asm.ubfx_w(SCRATCH_2, SCRATCH, 23, 8);
        self.asm.rri(SUB_W_IMM, SCRATCH_2, SCRATCH_2, 127);
        self.asm.rr(SCVTF_S_W, SRC2, SCRATCH_2);
        self.asm.rr(AND_W_7FFFFF, SCRATCH, SCRATCH);
        self.asm.rr(ORR_W_3F800000, SCRATCH, SCRATCH);
        self.asm.rr(FMOV_S_W, SRC1, SCRATCH);

        self.polynomial(coefficients..coefficients + 5);
        self.asm.rrr(FSUB_S, SRC1, SRC1, ONE);
        self.asm.rrr(FMUL_S, SRC1, VSCRATCH_2, SRC1);
        self.asm.rrr(FADD_S, SRC1, SRC1, SRC2);
        self.asm.bind(done);
        self.asm.dup_v(SRC1, SRC1, 0);
        self.asm.word(RET);

        for (label, value) in [(zero, minus_infinity), (negative, nan)] {
            self.asm.bind(label);
            self.asm.load_literal(SRC1, value);
            self.asm.b(done);
        }
    }

    /// 2 to the power of the first component of SRC1, to all four.
    ///
    /// The fraction, from 0 to 1, goes through a minimax polynomial that was fit for exp2(x), and the rest is the
    /// exponent.
    fn exp2_function(&mut self, function: Label) {
        let coefficients = self.literals([0x3C5D_BE69, 0x3D55_09F9, 0x3E77_3CC5, 0x3F31_68B3, 0x3F80_0016]);
        let [max, min, half] = [0x4301_0000, 0xC2FD_FFFF, 0x3F00_0000].map(|value| self.literals([value]));
        let done = self.asm.new_label();

        self.asm.bind(function);
        self.asm.rrr(FCMP_S, 0, SRC1, SRC1);
        self.asm.b_if(Cond::Vs, done);
        // To the exponents there are, 129 for infinity and -127 for 0, because it is shifted into place.
        self.asm.load_literal(VSCRATCH, max);
        self.asm.rrr(FMIN_S, SRC1, SRC1, VSCRATCH);
        self.asm.load_literal(VSCRATCH, min);
        self.asm.rrr(FMAX_S, SRC1, SRC1, VSCRATCH);

        self.asm.load_literal(VSCRATCH, half);
        self.asm.rrr(FSUB_S, VSCRATCH, SRC1, VSCRATCH);
        self.asm.rr(FCVTNS_W_S, SCRATCH, VSCRATCH);
        self.asm.rr(SCVTF_S_W, VSCRATCH, SCRATCH);
        self.asm.rrr(FSUB_S, SRC1, SRC1, VSCRATCH);
        self.asm.rri(ADD_W_IMM, SCRATCH, SCRATCH, 127);
        self.asm.rr(LSL_W_23, SCRATCH, SCRATCH);
        self.asm.rr(FMOV_S_W, SRC2, SCRATCH);

        self.polynomial(coefficients..coefficients + 5);
        self.asm.rrr(FMUL_S, SRC1, VSCRATCH_2, SRC2);
        self.asm.bind(done);
        self.asm.dup_v(SRC1, SRC1, 0);
        self.asm.word(RET);
    }
}

fn address_registers() -> [(u32, usize); 3] {
    const AT: usize = offset_of!(ShaderUnit, address);
    [(ADDRESS_X, AT), (ADDRESS_Y, AT + 4), (LOOP_COUNTER, AT + 8)]
}
fn condition_codes() -> [(u32, usize); 2] {
    const AT: usize = offset_of!(ShaderUnit, condition);
    [(CONDITION_X, AT), (CONDITION_Y, AT + 1)]
}
