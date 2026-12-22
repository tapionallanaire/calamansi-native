// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-thumb-frontend`: Thumb support and remaining ARM front-end semantics for the JIT.
//!
//! Turns the guest's code into the IR of [`jit_ir`](crate::jit_ir): all of Thumb, and of ARM what
//! [`jit_direct`](crate::jit_direct) leaves out, or everything where that is of no use (big-endian data, a single step,
//! no view of memory). Ported from the front end of dynarmic (0BSD) as azahar-rf sets it up: hints do nothing, and a
//! write of the PC by data processing changes between ARM and Thumb.
//!
//! # What the IR means
//!
//! `jit_ops` goes by this, and the evaluator in the tests is an implementation of it.
//!
//! - A [`ValueId`] is the index of the instruction in [`IrBlock::insts`]. A value never changes, whatever becomes of the
//!   register it was read from. Values have 32 bits, those of doubles 64. [`Operand::Reg`] and [`Operand::Fp`] are only
//!   ever the first argument of the four operations that name them, as in `GetReg [Reg]` and `SetReg [Reg, value]`.
//! - `GetReg` is never asked for R15. `SetReg` of R15 is `bx`: bit 0 becomes the Thumb bit, the bits below an
//!   instruction are cleared, there is no IT block any more, and the modes are otherwise those of the block. The block then
//!   ends with [`Terminal::Dynamic`] or [`Terminal::Return`].
//! - `GetCpsr` is all of it, as `mrs` sees it. `SetNzcv` takes bits 31 to 28 of its argument. `SetQ` sets Q if bit 0 is
//!   set, and never clears it. `SetGe` takes bits 3 to 0.
//! - `Add` and `Sub` with `flags` set all of NZCV, with `carry` they compute `a + b + C` and `a - b - !C`.
//! - `Shift [value, amount]` is that of ARM, for amounts up to 255. With `carry_out` it sets C and nothing else, and leaves
//!   it if the amount is 0. `Rrx` goes by one and takes in C.
//! - `Mul` with `long` is the upper word of the product. `HalfReverse` is `rev16`. `ExtendByte` and `ExtendHalf` look at
//!   the low bits only. `Saturate [value, Imm]` clamps a number with a sign to so many bits. Without `signed` that is the
//!   result only, and the bits may be 0.
//! - `Load [address]` extends with zeroes and `Store [address, value]` takes the low bits, both in little endian whatever
//!   the block is. An exclusive store gives 0 if it was made, else 1.
//! - Operations of the VFP go by the modes in the block's [`Location`] and raise the exceptions in FPSCR. `NegMul` negates the
//!   product, also if it is a NaN. `FpCompare` sets NZCV of FPSCR. `SetFpscr` comes behind the `SetReg` of R15.
//! - `CoprocessorRead [Imm]` and `CoprocessorWrite [Imm, value]` are for `p15, 0, c13, c0` and that opcode 2.
//! - `Svc [Imm number, Imm location]` and `Interpret [Imm location]` put the location into the state first. The block has to
//!   go to the dispatcher behind them, also where [`Terminal::Dynamic`] would find a block on its own. With a second
//!   argument, which is an [`Exception`], dynarmic raises that. The interpreter comes to the same for all but unpredictable
//!   instructions, which it makes something of.
//! - `SetNz` sets N and Z as of its argument, and C and V stay.
//! - [`IrBlock::condition`] is for the whole block: where it does not hold, nothing of the block happens. What is between
//!   `CondBegin` and `CondEnd` is left out where their condition does not hold. There is one such pair for each instruction
//!   that is not at the start of the block, none inside another, and no value is used on the other side of either.
//! - Terminals have no other effect on the state than its location, all of which may change: Thumb, big endian and IT. From
//!   a block of a single step ([`Location::single_step`]) nothing may be linked or looked up, and the locations it names are
//!   without that bit.

mod arm;
mod table;
mod vfp;

use crate::interface::{ticks_of_arm, ticks_of_thumb};
use crate::jit_asm::{ItState, Location};
use crate::jit_direct;
use crate::jit_ir::{Condition, Inst, IrBlock, IrOp, Operand, ShiftKind, Terminal, ValueId};
use crate::jit_runtime::{Exception, TranslateContext};
use crate::ref_decode::{ALWAYS, Thumb, translate_thumb};
use cal3ds_api::VAddr;
use table::{Op, decode};

pub fn translate(cx: &TranslateContext<'_>, location: Location) -> IrBlock {
    let mut translator = Translator {
        cx,
        start: location,
        at: location.with_single_step(false),
        size: 0,
        count: 0,
        ticks: 0,
        insts: Vec::new(),
        nz: None,
        passed: None,
        condition: None,
        end: None,
    };
    let terminal = loop {
        if let Some(terminal) = translator.end.take() {
            break terminal;
        }
        translator.instruction();
    };
    translator.store_nz();
    let length = translator.at.pc().0.wrapping_sub(location.pc().0);
    IrBlock {
        location,
        condition: translator.condition,
        insts: translator.insts,
        terminal,
        ticks: translator.ticks,
        guest: vec![(location.pc(), length)],
    }
}

struct Translator<'a> {
    cx: &'a TranslateContext<'a>,
    start: Location,
    /// Of the instruction, without a single step. At the end it is behind the last one that was looked at.
    at: Location,
    /// Of the instruction, in bytes.
    size: u32,
    count: usize,
    ticks: u32,
    insts: Vec<Inst>,
    /// N and Z are those of this value and not in the state yet. Most of Thumb sets them, and few are ever looked at.
    nz: Option<Operand>,
    /// This condition is known to hold.
    passed: Option<u8>,
    /// Of the whole block. It fails to behind the last of the first instructions that have it.
    condition: Option<Condition>,
    end: Option<Terminal>,
}

type Lifted = Result<(), Exception>;

fn imm(value: u32) -> Operand {
    Operand::Imm(value.into())
}

/// Bits `low` and up of a word.
fn bits(word: u32, low: u32, count: u32) -> u32 {
    word >> low & ((1 << count) - 1)
}

fn sign_extend(value: u32, bits: u32) -> i32 {
    (value << (32 - bits)) as i32 >> (32 - bits)
}

/// Whether two halfwords are one of the branches with 32 bits. All else that begins like them is Thumb-2, which the
/// console does not have: there each half is an instruction, and the interpreter knows what it does.
fn is_wide_branch(first: u32, second: u32) -> bool {
    first >> 11 == 0b11110
        && match second & 0xD000 {
            0xD000 | 0xC000 | 0x9000 => true,
            0x8000 => bits(first, 6, 4) < u32::from(ALWAYS),
            _ => false,
        }
}

impl Translator<'_> {
    fn fetch(&self) -> Option<(u32, u32)> {
        let pc = self.at.pc();
        if !self.at.thumb() {
            return Some((self.cx.guest.read_code(pc)?, 4));
        }
        let half = |at: VAddr| Some(self.cx.guest.read_code(VAddr(at.0 & !3))? >> (at.0 & 2) * 8 & 0xFFFF);
        let first = half(pc)?;
        match (first >> 11 == 0b11110).then(|| half(pc.offset(2))).flatten() {
            Some(second) if is_wide_branch(first, second) => Some((first << 16 | second, 4)),
            _ => Some((first, 2)),
        }
    }

    fn instruction(&mut self) {
        let (config, thumb, step) = (self.cx.config, self.at.thumb(), self.start.single_step());
        let Some((word, size)) = self.fetch() else {
            // The block before it is good whatever comes to be there.
            if self.count != 0 {
                return self.go(self.at);
            }
            self.interpret(Some(Exception::NoExecute));
            // It belongs to the block, which has to go when something is mapped there.
            self.size = if thumb { 2 } else { 4 };
            self.ticks += 1;
            self.at = self.next();
            return;
        };
        let direct = self.cx.fastmem && !thumb && !step && (!self.at.big_endian() || config.always_little_endian);
        if self.count == config.most_instructions
            || self.count != 0 && direct && jit_direct::supports(config, self.at, word)
        {
            return self.go(self.at);
        }

        self.size = size;
        let op = if thumb { Op::Udf } else { decode(word) };
        let condition = match thumb {
            false => (word >> 28) as u8,
            // `bkpt` breaks in any case, and `hlt` is undefined in any.
            true if self.at.it().in_block() && word >> 8 != 0xBE && word >> 6 != 0x2EA => self.at.it().condition(),
            true => ALWAYS,
        };
        // The interpreter looks at it itself, and to do nothing or to raise an exception it does not matter.
        let is_tested = condition < ALWAYS
            && (thumb || !matches!(op, Op::Udf | Op::Missing | Op::Interpret | Op::Coprocessor | Op::Nop));
        let next = self.next();

        if is_tested && op == Op::B && self.passed != Some(condition) {
            let taken = self.at.advance_pc(arm::branch_offset(word));
            self.end = Some(Terminal::branch(condition, taken, next));
        } else if is_tested && step && !thumb {
            self.interpret(None);
        } else if is_tested && self.count != 0 && self.passed != Some(condition) {
            // Tried first: it has to go on behind itself, and may do nothing that the code is left for.
            if thumb || !self.skipped_in_place(op, word, condition) {
                return self.go(self.at);
            }
        } else {
            if is_tested && self.count == 0 {
                self.passed = Some(condition);
                self.condition = Some(Condition { cond: condition, failed: self.at, ticks: 0 });
            }
            match &mut self.condition {
                Some(all) if is_tested && all.failed == self.at => {
                    all.failed = next;
                    // As in the C++, whatever the instruction is.
                    all.ticks += 1;
                }
                _ => {}
            }
            let before = (self.insts.len(), self.nz);
            let lifted = if thumb { self.thumb(word) } else { self.arm(op, word) };
            if let Err(exception) = lifted {
                self.insts.truncate(before.0);
                self.nz = before.1;
                self.interpret(Some(exception));
            }
        }

        self.ticks += if thumb { ticks_of_thumb(word) } else { ticks_of_arm(word) };
        self.count += 1;
        self.at = self.next();
        if step && self.end.is_none() {
            self.go(self.at);
        }
    }

    /// Makes an instruction that is jumped over where its condition does not hold. `false`, and nothing is made, for one
    /// that needs a block of its own.
    fn skipped_in_place(&mut self, op: Op, word: u32, condition: u8) -> bool {
        use IrOp::*;
        let before = (self.insts.len(), self.nz, self.passed);
        self.store_nz();
        self.emit(CondBegin { cond: condition }, &[]);
        let made = self.arm(op, word);
        self.store_nz();
        let stays = |inst: &Inst| match inst.op {
            SetReg => inst.args[0] != Some(Operand::Reg(15)),
            Load { exclusive, .. } | Store { exclusive, .. } => !exclusive,
            Svc | Interpret | SetFpscr | CoprocessorRead | CoprocessorWrite | ClearExclusive => false,
            _ => true,
        };
        if made.is_err() || self.end.is_some() || !self.insts[before.0..].iter().all(stays) {
            self.insts.truncate(before.0);
            (self.nz, self.passed, self.end) = (before.1, before.2, None);
            return false;
        }
        self.emit(CondEnd, &[]);
        true
    }

    fn next(&self) -> Location {
        self.at.advance_pc(self.size as i32).advance_it()
    }
    fn go(&mut self, to: Location) {
        self.end = Some(Terminal::Next(to));
    }
    fn interpret(&mut self, exception: Option<Exception>) {
        self.store_nz();
        let location = Operand::Imm(self.at.0);
        match exception {
            Some(exception) => self.emit(IrOp::Interpret, &[location, imm(exception as u32)]),
            None => self.emit(IrOp::Interpret, &[location]),
        };
        self.end = Some(Terminal::Dynamic);
    }

    fn thumb(&mut self, word: u32) -> Lifted {
        let it = self.at.it();
        let inside = it.in_block();
        // Nothing but the last of an IT block may branch.
        let stays = |branches: bool| if branches && inside && !it.last_in_block() { unpredictable() } else { Ok(()) };
        let next = self.next();
        if self.size == 4 {
            return self.wide_branch(word, inside, stays(true));
        }
        let low = word & 7;
        let (rdn, rm) = (word >> 4 & 8 | low, bits(word, 3, 4));
        match word >> 8 {
            // lsls rd, rm, #0
            0x00 if word < 0x40 && inside => return unpredictable(),
            0x44 | 0x46 => {
                stays(rdn == 15)?;
                if word >> 8 == 0x44 && rdn == 15 && rm == 15 {
                    return unpredictable();
                }
            }
            0x45 if rdn < 8 && rm < 8 || rdn == 15 || rm == 15 => return unpredictable(),
            0x47 if low != 0 => return Err(Exception::Undefined),
            0x47 => stays(true)?,
            // cbz, cbnz
            0xB1 | 0xB3 | 0xB9 | 0xBB => {
                if inside {
                    return unpredictable();
                }
                // There is no branch on a value, so the target is computed.
                let distance = bits(word, 9, 1) << 6 | bits(word, 3, 5) << 1;
                let value = self.reg(low as usize);
                let is_zero = self.is_zero(value);
                let mask = if word & 1 << 11 == 0 { self.sub(imm(0), is_zero) } else { self.sub(is_zero, imm(1)) };
                let more = self.and(mask, imm(distance + 2));
                let target = self.add(more, imm(next.pc().0 | 1));
                self.exchange(target, Terminal::Dynamic);
                return Ok(());
            }
            0xB6 => match word & 0xFF {
                0x50 | 0x58 if inside => return unpredictable(),
                0x50 | 0x58 => {}
                // cps, which is not for user mode
                0x60..=0x67 | 0x70..=0x77 => return Ok(()),
                _ => return Err(Exception::Undefined),
            },
            0xB7 | 0xB8 | 0xDE => return Err(Exception::Undefined),
            0xBF if word & 15 == 0 => return Ok(()), // hints
            0xBF => {
                let condition = bits(word, 4, 4);
                if inside || condition == 15 || condition == 14 && (word & 15).count_ones() != 1 {
                    return unpredictable();
                }
                self.go(self.at.advance_pc(2).with_it(ItState(word as u8)));
                return Ok(());
            }
            // The base may be stored if it is the first.
            0xC0..=0xC7 => {
                let base = 1 << bits(word, 8, 3);
                if word & base != 0 && word & (base - 1) != 0 {
                    return unpredictable();
                }
            }
            0xD0..=0xDD => {
                if inside {
                    return unpredictable();
                }
                let taken = self.at.advance_pc((sign_extend(word, 8) << 1) + 4);
                self.end = Some(Terminal::branch(bits(word, 8, 4) as u8, taken, next));
                return Ok(());
            }
            0xE0..=0xE7 => {
                stays(true)?;
                self.go(next.with_pc(self.at.advance_pc((sign_extend(word, 11) << 1) + 4).pc()));
                return Ok(());
            }
            // Half of something with 32 bits.
            0xE8.. => {
                self.interpret(None);
                return Ok(());
            }
            _ => {}
        }

        let Thumb::Arm(mut arm) = translate_thumb(word as u16) else { return Err(Exception::Undefined) };
        // The registers that `movs`, `mvns`, `cmp`, `cmn` and `tst` do not have are not zero there, as dynarmic wants them,
        // nor are those of `blx` ones.
        let compares = matches!(word >> 6, 0xA0..=0xBF | 0x108 | 0x10A | 0x10B);
        if compares {
            arm &= !(15 << 12);
        } else if word >> 11 == 4 || word >> 6 == 0x10F {
            arm &= !(15 << 16);
        } else if word >> 7 == 0x8F {
            arm |= 0xFFF << 8;
        }
        // In an IT block only comparisons set flags.
        if inside && word < 0x4400 && !compares {
            arm &= !(1 << 20);
        }
        self.arm(decode(arm), arm)
    }

    /// `bl`, `blx`, and `b` with and without a condition.
    fn wide_branch(&mut self, word: u32, inside: bool, stays: Lifted) -> Lifted {
        let (sign, high, low) = (bits(word, 26, 1), bits(word, 16, 10), bits(word, 0, 11));
        let [j1, j2] = [13, 11].map(|bit| bits(word, bit, 1));
        let next = self.next();
        if word & 0xD000 == 0x8000 {
            if inside {
                return unpredictable();
            }
            let offset = sign_extend(sign << 19 | j2 << 18 | j1 << 17 | (high & 63) << 11 | low, 20) << 1;
            let taken = self.at.advance_pc(offset + 4);
            self.end = Some(Terminal::branch(bits(word, 22, 4) as u8, taken, next));
            return Ok(());
        }
        stays?;
        let [i1, i2] = [j1, j2].map(|j| j ^ sign ^ 1);
        let offset = sign_extend(sign << 23 | i1 << 22 | i2 << 21 | high << 11 | low, 24) << 1;
        let mut target = next.with_pc(self.at.advance_pc(offset + 4).pc());
        if word & 0xD000 == 0xC000 {
            if word & 1 != 0 {
                return unpredictable();
            }
            target = target.with_pc(VAddr(target.pc().0 & !3)).with_thumb(false);
        }
        if word & 0x4000 != 0 {
            self.set(14, imm(next.pc().0 | 1));
        }
        self.go(target);
        Ok(())
    }
}

fn unpredictable() -> Lifted {
    Err(Exception::Unpredictable)
}

/// Writing the IR.
impl Translator<'_> {
    fn emit(&mut self, op: IrOp, args: &[Operand]) -> Operand {
        let mut all = [None; 4];
        for (arg, given) in all.iter_mut().zip(args) {
            *arg = Some(*given);
        }
        self.insts.push(Inst { op, args: all });
        Operand::Value(ValueId(self.insts.len() as u32 - 1))
    }

    fn add(&mut self, a: Operand, b: Operand) -> Operand {
        match (a, b) {
            (a, Operand::Imm(0)) => a,
            (Operand::Imm(a), Operand::Imm(b)) => imm((a as u32).wrapping_add(b as u32)),
            _ => self.emit(IrOp::Add { carry: false, flags: false }, &[a, b]),
        }
    }
    fn sub(&mut self, a: Operand, b: Operand) -> Operand {
        match (a, b) {
            (a, Operand::Imm(0)) => a,
            (Operand::Imm(a), Operand::Imm(b)) => imm((a as u32).wrapping_sub(b as u32)),
            _ => self.emit(IrOp::Sub { carry: false, flags: false }, &[a, b]),
        }
    }
    fn and(&mut self, a: Operand, b: Operand) -> Operand {
        self.emit(IrOp::And, &[a, b])
    }
    fn or(&mut self, a: Operand, b: Operand) -> Operand {
        self.emit(IrOp::Or, &[a, b])
    }
    fn xor(&mut self, a: Operand, b: Operand) -> Operand {
        self.emit(IrOp::Xor, &[a, b])
    }
    fn mul(&mut self, a: Operand, b: Operand) -> Operand {
        self.emit(IrOp::Mul { long: false, signed: false }, &[a, b])
    }
    fn shift(&mut self, kind: ShiftKind, value: Operand, amount: u32) -> Operand {
        if amount == 0 { value } else { self.emit(IrOp::Shift { kind, carry_out: false }, &[value, imm(amount)]) }
    }
    fn lsl(&mut self, value: Operand, amount: u32) -> Operand {
        self.shift(ShiftKind::Lsl, value, amount)
    }
    fn lsr(&mut self, value: Operand, amount: u32) -> Operand {
        self.shift(ShiftKind::Lsr, value, amount)
    }
    fn asr(&mut self, value: Operand, amount: u32) -> Operand {
        self.shift(ShiftKind::Asr, value, amount)
    }
    /// 1 or 0.
    fn is_zero(&mut self, value: Operand) -> Operand {
        let zeros = self.emit(IrOp::CountLeadingZeros, &[value]);
        self.lsr(zeros, 5)
    }

    /// R15 is two instructions ahead.
    fn reg(&mut self, index: usize) -> Operand {
        if index == 15 {
            return imm(self.at.pc().0.wrapping_add(if self.at.thumb() { 4 } else { 8 }));
        }
        self.emit(IrOp::GetReg, &[Operand::Reg(index as u8)])
    }
    /// The same, but R15 is aligned to words, which matters in Thumb.
    fn base(&mut self, index: usize) -> Operand {
        match self.reg(index) {
            Operand::Imm(pc) => Operand::Imm(pc & !3),
            value => value,
        }
    }
    fn set(&mut self, index: usize, value: Operand) {
        debug_assert!(index < 15, "see exchange");
        self.emit(IrOp::SetReg, &[Operand::Reg(index as u8), value]);
    }
    /// To an address, in Thumb if bit 0 is set.
    fn exchange(&mut self, target: Operand, terminal: Terminal) {
        self.emit(IrOp::SetReg, &[Operand::Reg(15), target]);
        self.end = Some(terminal);
    }

    fn cpsr(&mut self) -> Operand {
        self.store_nz();
        self.emit(IrOp::GetCpsr, &[])
    }
    /// N and Z as of `value`. C and V stay.
    fn set_nz(&mut self, value: Operand) {
        self.nz = Some(value);
        self.passed = None;
    }
    /// An operation that sets C, or all four flags.
    fn emit_flags(&mut self, op: IrOp, args: &[Operand]) -> Operand {
        if !matches!(op, IrOp::Shift { .. }) {
            self.nz = None;
        }
        self.passed = None;
        self.emit(op, args)
    }
    fn store_nz(&mut self) {
        if let Some(value) = self.nz.take() {
            self.emit(IrOp::SetNz, &[value]);
        }
    }

    fn load(&mut self, address: Operand, log2: u8, exclusive: bool) -> Operand {
        let value = self.emit(IrOp::Load { log2, exclusive }, &[address]);
        self.in_order(value, log2)
    }
    /// 0 if an exclusive store was made, else 1.
    fn store(&mut self, address: Operand, value: Operand, log2: u8, exclusive: bool) -> Operand {
        let value = self.in_order(value, log2);
        self.emit(IrOp::Store { log2, exclusive }, &[address, value])
    }
    /// From the order of the program's data to that of the host, or back.
    fn in_order(&mut self, value: Operand, log2: u8) -> Operand {
        if !self.at.big_endian() || self.cx.config.always_little_endian {
            return value;
        }
        match log2 {
            0 => value,
            1 => self.emit(IrOp::HalfReverse, &[value]),
            _ => self.emit(IrOp::ByteReverse, &[value]),
        }
    }
}

#[cfg(test)]
mod tests;
