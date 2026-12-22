// SPDX-License-Identifier: GPL-3.0-or-later
// Translated from Teakra, Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-teakra-cpu`: what the instructions do.
//!
//! `decoder` picks a method of [`Core`] for each opcode. Instructions that only differ in where a value
//! comes from or goes to share one method. The comments with a question mark are Teakra's: they mark
//! behaviour that was not settled on hardware.

use super::decoder::REGISTER;
use super::registers::{Acc, BlockRepeat, Flags, Reg, Registers, sign_extend, sign_extend16};
use crate::teak_bus::TeakBus;
use std::mem::swap;

const MASK40: u64 = 0xFF_FFFF_FFFF;

// Names of the constant operands in the instruction table.
/// Signed or unsigned factor.
pub(super) const SX: bool = true;
pub(super) const UX: bool = false;
pub(super) const SY: bool = true;
pub(super) const UY: bool = false;
/// Add or subtract.
pub(super) const ADD: bool = false;
pub(super) const SUB: bool = true;
/// Product as it is, or aligned: shifted right by 16.
pub(super) const PP: bool = false;
pub(super) const PA: bool = true;
/// Modulo addressing if it is enabled for the register, or never.
pub(super) const EMOD: bool = false;
pub(super) const DMOD: bool = true;

/// Things the C++ ends the program for. Here the core reports the first one of a kind and goes on with
/// what is closest: a broken DSP program costs the sound, not the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    UndefinedOpcode,
    /// Known, but nobody knows what it does.
    UnimplementedOpcode,
    /// An operand that this instruction cannot take.
    BadOperand,
    /// Offset -1 with modulo addressing. For writes the hardware sometimes touches two addresses.
    ModuloOffset,
    /// Jump outside of the 18-bit program space.
    BadJump,
    /// More than four nested block repeats, or the end of one that does not exist.
    BlockRepeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AlmOp {
    Or,
    And,
    Xor,
    Add,
    Tst0,
    Tst1,
    Cmp,
    Sub,
    Msu,
    Addh,
    Addl,
    Subh,
    Subl,
    Sqr,
    Sqra,
    Cmpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AlbOp {
    Set,
    Rst,
    Chng,
    Addv,
    Tst0,
    Tst1,
    Cmpv,
    Subv,
}

/// "Mpysu" is signed *y* by unsigned *x*.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MulOp {
    Mpy,
    Mpysu,
    Mac,
    Macus,
    Maa,
    Macuu,
    Macsu,
    Maasu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModaOp {
    Shr,
    Shr4,
    Shl,
    Shl4,
    Ror,
    Rol,
    Clr,
    Not,
    Neg,
    Rnd,
    Pacr,
    Clrr,
    Inc,
    Dec,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cond {
    True,
    Eq,
    Neq,
    Gt,
    Ge,
    Lt,
    Le,
    Nn,
    C,
    V,
    E,
    L,
    Nr,
    Niu0,
    Iu0,
    Iu1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MinMax {
    Ge,
    Gt,
    Le,
    Lt,
}

/// A data address in the instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mem {
    /// Low 8 bits; the page register has the rest.
    Page(u16),
    Absolute(u16),
    /// Offset from `r7`.
    R7(u16),
}

/// How an address register moves after use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Zero,
    Increase,
    Decrease,
    PlusRegister,
    Increase2Mode1,
    Decrease2Mode1,
    Increase2Mode2,
    Decrease2Mode2,
}

impl Step {
    #[inline(always)]
    pub fn from_bits(bits: u16) -> Self {
        match bits & 7 {
            0 => Self::Zero,
            1 => Self::Increase,
            2 => Self::Decrease,
            3 => Self::PlusRegister,
            4 => Self::Increase2Mode1,
            5 => Self::Decrease2Mode1,
            6 => Self::Increase2Mode2,
            _ => Self::Decrease2Mode2,
        }
    }
}

/// Where the second word of a pair is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Offset {
    Zero,
    PlusOne,
    MinusOne,
    /// Without modulo.
    MinusOneDmod,
}

impl Offset {
    fn from_bits(bits: u16) -> Self {
        match bits & 3 {
            0 => Self::Zero,
            1 => Self::PlusOne,
            2 => Self::MinusOne,
            _ => Self::MinusOneDmod,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SumBase {
    Zero,
    Acc,
    Sv,
    SvRnd,
}

/// `base ± p0 ± p1`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sum {
    base: SumBase,
    sub_p0: bool,
    align_p0: bool,
    sub_p1: bool,
    align_p1: bool,
}

pub(super) const fn sum(base: SumBase, sub_p0: bool, align_p0: bool, sub_p1: bool, align_p1: bool) -> Sum {
    Sum { base, sub_p0, align_p0, sub_p1, align_p1 }
}

/// `acc + p0 + p1`.
const ADD3: Sum = sum(SumBase::Acc, ADD, PP, ADD, PP);
const ADD3A: Sum = sum(SumBase::Acc, ADD, PP, ADD, PA);

/// Which of the two products reads a signed `x0`, `y0`, `x1`, `y1`.
type Signs = [bool; 4];

/// Sign extension of a 16-bit value to an accumulator.
fn extend_low(value: u16) -> u64 {
    value as i16 as u64
}

/// The same for the high word.
fn extend_high(value: u16) -> u64 {
    ((value as u32) << 16) as i32 as u64
}

fn high_word(value: u64) -> u16 {
    (value >> 16) as u16
}

fn fits32(value: u64) -> bool {
    value == sign_extend(value, 32)
}

/// Only for values that do not fit in 32 bits.
fn limit_of(value: u64) -> u64 {
    if value >> 39 != 0 { 0xFFFF_FFFF_8000_0000 } else { 0x7FFF_FFFF }
}

/// A run of the core: its registers and what is around it.
pub(super) struct Core<'a, B> {
    pub r: &'a mut Registers,
    pub bus: &'a mut B,
    /// In a jump to itself. Only an interrupt ends it.
    pub idle: bool,
    /// One bit for each kind of fault that was reported.
    pub faults: &'a mut u32,
}

impl<B: TeakBus> Core<'_, B> {
    #[cold]
    pub(super) fn fault(&mut self, fault: Fault) {
        if *self.faults & (1 << fault as u32) == 0 {
            *self.faults |= 1 << fault as u32;
            log::error!("Teak: {fault:?} before {:05x}. Further ones are not logged", self.r.pc);
        }
    }

    pub(super) fn undefined(&mut self, _op: u16) {
        self.fault(Fault::UndefinedOpcode);
    }
    pub(super) fn unsupported(&mut self) {
        self.fault(Fault::UnimplementedOpcode);
    }

    // Program flow

    /// Also masks the page, so that a bus only sees 22 bits.
    #[inline(always)]
    pub(super) fn fetch(&mut self) -> u16 {
        let address = self.r.pc | ((self.r.prpage as u32) << 18);
        self.r.pc = self.r.pc.wrapping_add(1);
        self.bus.program_read(address & 0x3F_FFFF)
    }

    fn push_word(&mut self, value: u16) {
        self.r.sp = self.r.sp.wrapping_sub(1);
        self.bus.data_write(self.r.sp, value);
    }
    fn pop_word(&mut self) -> u16 {
        let value = self.bus.data_read(self.r.sp);
        self.r.sp = self.r.sp.wrapping_add(1);
        value
    }

    pub(super) fn push_pc(&mut self) {
        let (low, high) = (self.r.pc as u16, (self.r.pc >> 16) as u16);
        if self.r.cpc == 1 {
            self.push_word(high);
            self.push_word(low);
        } else {
            self.push_word(low);
            self.push_word(high);
        }
    }
    fn pop_pc(&mut self) {
        let first = self.pop_word();
        let second = self.pop_word();
        let (low, high) = if self.r.cpc == 1 { (first, second) } else { (second, first) };
        self.jump(low as u32 | ((high as u32) << 16));
    }
    fn jump(&mut self, address: u32) {
        if address >= 0x4_0000 {
            self.fault(Fault::BadJump);
        }
        self.r.pc = address & 0x3_FFFF;
    }

    fn passes(&self, cond: Cond) -> bool {
        let f = &self.r.flags;
        match cond {
            Cond::True => true,
            Cond::Eq => f.zero == 1,
            Cond::Neq => f.zero == 0,
            Cond::Gt => f.zero == 0 && f.minus == 0,
            Cond::Ge => f.minus == 0,
            Cond::Lt => f.minus == 1,
            Cond::Le => f.minus == 1 || f.zero == 1,
            Cond::Nn => f.normalized == 0,
            Cond::C => f.carry0 == 1,
            Cond::V => f.overflow == 1,
            Cond::E => f.extension == 1,
            Cond::L => f.limit == 1 || f.overflow_latch == 1,
            Cond::Nr => f.rn_zero == 0,
            Cond::Niu0 => self.r.iu[0] == 0,
            Cond::Iu0 => self.r.iu[0] == 1,
            Cond::Iu1 => self.r.iu[1] == 1,
        }
    }

    pub(super) fn nop(&mut self) {}

    pub(super) fn br(&mut self, low: u16, high: u16, cond: Cond) {
        if self.passes(cond) {
            self.jump(low as u32 | ((high as u32) << 16));
        }
    }
    pub(super) fn brr(&mut self, offset: u16, cond: Cond) {
        if self.passes(cond) {
            // `pc` is already at the next instruction.
            self.r.pc = self.r.pc.wrapping_add_signed((offset as i16).into());
            if offset == 0xFFFF {
                self.idle = true;
            }
        }
    }
    pub(super) fn call(&mut self, low: u16, high: u16, cond: Cond) {
        if self.passes(cond) {
            self.push_pc();
            self.jump(low as u32 | ((high as u32) << 16));
        }
    }
    /// No saturation, and `pcmhi` is not used?
    pub(super) fn calla(&mut self, a: Acc, mask: u32) {
        self.push_pc();
        self.jump(self.acc(a) as u32 & mask);
    }
    pub(super) fn callr(&mut self, offset: u16, cond: Cond) {
        if self.passes(cond) {
            self.push_pc();
            self.r.pc = self.r.pc.wrapping_add_signed((offset as i16).into());
        }
    }
    pub(super) fn ret(&mut self, cond: Cond) {
        if self.passes(cond) {
            self.pop_pc();
        }
    }
    pub(super) fn reti(&mut self, cond: Cond) {
        if self.passes(cond) {
            self.pop_pc();
            self.r.ie = 1;
        }
    }
    pub(super) fn retic(&mut self, cond: Cond) {
        if self.passes(cond) {
            self.pop_pc();
            self.r.ie = 1;
            self.context_restore();
        }
    }
    pub(super) fn rets(&mut self, words: u16) {
        self.pop_pc();
        self.r.sp = self.r.sp.wrapping_add(words);
    }
    pub(super) fn mov_pc(&mut self, a: Acc) {
        self.jump(self.acc(a) as u32);
    }
    pub(super) fn movpdw(&mut self, a: Acc) {
        let address = self.acc(a) as u32 & 0x3_FFFF; // no saturation
        // The order does not seem to depend on `cpc`.
        let high = self.bus.program_read(address);
        let low = self.bus.program_read(address + 1);
        self.jump(low as u32 | ((high as u32) << 16));
    }
    pub(super) fn dint(&mut self) {
        self.r.ie = 0;
    }
    pub(super) fn eint(&mut self) {
        self.r.ie = 1;
    }

    // Repeats

    pub(super) fn rep_imm(&mut self, count: u16) {
        self.r.repc = count;
        self.r.rep = 1;
    }
    pub(super) fn rep_reg(&mut self, count: Reg) {
        let count = self.read(count);
        self.rep_imm(count);
    }

    fn block_repeat(&mut self, lc: u16, end: u32) {
        if self.r.bcn > 3 {
            return self.fault(Fault::BlockRepeat);
        }
        self.r.block_repeat[self.r.bcn as usize] = BlockRepeat { start: self.r.pc, end, lc: lc as u32 };
        self.r.lp = 1;
        self.r.bcn += 1;
    }
    pub(super) fn bkrep_imm(&mut self, lc: u16, end: u16) {
        self.block_repeat(lc, end as u32 | (self.r.pc & 0x3_0000));
    }
    pub(super) fn bkrep_reg(&mut self, lc: Reg, low: u16, high: u16) {
        let lc = self.read(lc);
        self.block_repeat(lc, low as u32 | ((high as u32) << 16));
    }
    /// Unlike one would expect, it does not jump out of the block.
    pub(super) fn break_loop(&mut self) {
        if self.r.lp == 0 {
            return self.fault(Fault::BlockRepeat);
        }
        self.r.bcn -= 1;
        self.r.lp = (self.r.bcn != 0) as u16;
    }

    /// Puts four words from `address` up under the active block repeats. Returns the address after them.
    fn restore_block_repeat(&mut self, address: u16) -> u16 {
        if self.r.lp != 0 {
            if self.r.bcn > 3 {
                self.fault(Fault::BlockRepeat);
                return address;
            }
            self.r.block_repeat.copy_within(0..self.r.bcn as usize, 1);
            self.r.bcn += 1;
        }
        let [flag, end, start, lc] = [0, 1, 2, 3].map(|i| self.bus.data_read(address.wrapping_add(i)) as u32);
        self.r.block_repeat[0] =
            BlockRepeat { start: start | ((flag & 3) << 16), end: end | (((flag >> 8) & 3) << 16), lc };
        let valid = flag >> 15 != 0;
        if self.r.lp == 0 {
            if valid {
                self.r.lp = 1;
                self.r.bcn = 1;
            }
        } else if !valid {
            self.fault(Fault::BlockRepeat);
        }
        address.wrapping_add(4)
    }
    /// The reverse, downwards.
    fn store_block_repeat(&mut self, mut address: u16) -> u16 {
        let BlockRepeat { start, end, lc } = self.r.block_repeat[0];
        let flag = (self.r.lp << 15) | (start >> 16) as u16 | (((end >> 16) << 8) as u16);
        for value in [lc as u16, start as u16, end as u16, flag] {
            address = address.wrapping_sub(1);
            self.bus.data_write(address, value);
        }
        if self.r.lp != 0 {
            self.r.block_repeat.copy_within(1..self.r.bcn as usize, 0);
            self.r.bcn -= 1;
            self.r.lp = (self.r.bcn != 0) as u16;
        }
        address
    }
    pub(super) fn bkreprst(&mut self, arrn: usize) {
        let unit = self.ar_unit(arrn);
        self.r.r[unit] = self.restore_block_repeat(self.r.r[unit]);
    }
    pub(super) fn bkreprst_sp(&mut self) {
        self.r.sp = self.restore_block_repeat(self.r.sp);
    }
    pub(super) fn bkrepsto(&mut self, arrn: usize) {
        let unit = self.ar_unit(arrn);
        self.r.r[unit] = self.store_block_repeat(self.r.r[unit]);
    }
    pub(super) fn bkrepsto_sp(&mut self) {
        self.r.sp = self.store_block_repeat(self.r.sp);
    }

    // Second register sets

    pub(super) fn context_store(&mut self) {
        self.r.flags_shadow = self.r.flags;
        self.r.swap_modes();
        if self.r.crep == 0 {
            self.r.repc_shadow = self.r.repc;
        }
        let (a1, b1) = (self.acc(Acc::A1), self.acc(Acc::B1));
        if self.r.ccnta == 0 {
            self.r.acc_shadow = [a1, b1];
        } else {
            self.set_acc(Acc::B1, a1);
            self.set_acc_flags(Acc::A1, b1); // The flags are those of b1 -> a1.
        }
    }
    pub(super) fn context_restore(&mut self) {
        self.r.flags = self.r.flags_shadow;
        self.r.swap_modes();
        if self.r.crep == 0 {
            self.r.repc = self.r.repc_shadow;
        }
        let [a1, b1] = if self.r.ccnta == 0 { self.r.acc_shadow } else { [self.acc(Acc::B1), self.acc(Acc::A1)] };
        self.set_acc(Acc::A1, a1);
        self.set_acc(Acc::B1, b1);
    }

    pub(super) fn banke(&mut self, flags: u16) {
        let r = &mut *self.r;
        if flags & 1 != 0 {
            swap(&mut r.stepi, &mut r.bank.stepi);
            swap(&mut r.modi, &mut r.bank.modi);
            if r.modes.stp16 != 0 {
                swap(&mut r.stepi0, &mut r.bank.stepi0);
            }
        }
        if flags & 2 != 0 {
            swap(&mut r.r[4], &mut r.bank.r4);
        }
        if flags & 4 != 0 {
            swap(&mut r.r[1], &mut r.bank.r1);
        }
        if flags & 8 != 0 {
            swap(&mut r.r[0], &mut r.bank.r0);
        }
        if flags & 16 != 0 {
            swap(&mut r.r[7], &mut r.bank.r7);
        }
        if flags & 32 != 0 {
            swap(&mut r.stepj, &mut r.bank.stepj);
            swap(&mut r.modj, &mut r.bank.modj);
            if r.modes.stp16 != 0 {
                swap(&mut r.stepj0, &mut r.bank.stepj0);
            }
        }
    }
    pub(super) fn bankr_all(&mut self) {
        self.r.swap_all_ar_arp();
    }
    pub(super) fn bankr_ar(&mut self, ar: usize) {
        self.r.swap_ar(ar);
    }
    pub(super) fn bankr_ar_arp(&mut self, ar: usize, arp: usize) {
        self.r.swap_ar(ar);
        self.r.swap_arp(arp);
    }
    pub(super) fn bankr_arp(&mut self, arp: usize) {
        self.r.swap_arp(arp);
    }

    // Accumulators

    #[inline(always)]
    fn acc(&self, a: Acc) -> u64 {
        self.r.acc[a.0 as usize & 3]
    }
    #[inline(always)]
    fn set_acc(&mut self, a: Acc, value: u64) {
        self.r.acc[a.0 as usize & 3] = value;
    }
    fn set_flags(&mut self, value: u64) {
        let f = &mut self.r.flags;
        let extension = !fits32(value);
        f.zero = (value == 0) as u16;
        f.minus = (value >> 39 != 0) as u16;
        f.extension = extension as u16;
        f.normalized = (value == 0 || (!extension && ((value >> 31) ^ (value >> 30)) & 1 != 0)) as u16;
    }
    fn set_acc_flags(&mut self, a: Acc, value: u64) {
        self.set_flags(value);
        self.set_acc(a, value);
    }
    fn saturate(&mut self, value: u64) -> u64 {
        if fits32(value) {
            // `limit` stays as it was.
            return value;
        }
        self.r.flags.limit = 1;
        limit_of(value)
    }
    /// Sets the flags for the value before saturation.
    fn set_acc_sat(&mut self, a: Acc, value: u64) {
        self.set_flags(value);
        let value = if self.r.modes.sata == 0 { self.saturate(value) } else { value };
        self.set_acc(a, value);
    }
    fn acc_sat(&mut self, a: Acc) -> u64 {
        let value = self.acc(a);
        if self.r.modes.sat == 0 { self.saturate(value) } else { value }
    }
    fn acc_sat_quiet(&self, a: Acc) -> u64 {
        let value = self.acc(a);
        if self.r.modes.sat == 0 && !fits32(value) { limit_of(value) } else { value }
    }

    /// 40-bit addition or subtraction with carry and overflow.
    fn add_sub(&mut self, a: u64, b: u64, sub: bool) -> u64 {
        let (a, mut b) = (a & MASK40, b & MASK40);
        let result = if sub { a.wrapping_sub(b) } else { a + b };
        if sub {
            b = !b;
        }
        let f = &mut self.r.flags;
        f.carry0 = (result >> 40) as u16 & 1;
        f.overflow = ((!(a ^ b) & (a ^ result)) >> 39) as u16 & 1;
        f.overflow_latch |= f.overflow;
        sign_extend(result, 40)
    }

    pub(super) fn norm(&mut self, a: Acc, rn: usize, step: Step) {
        if self.r.flags.normalized != 0 {
            return;
        }
        let value = self.acc(a);
        let f = &mut self.r.flags;
        f.overflow = (value != sign_extend(value, 39)) as u16;
        f.overflow_latch |= f.overflow;
        let value = value << 1;
        f.carry0 = (value >> 40) as u16 & 1;
        self.set_acc_flags(a, sign_extend(value, 40));
        self.modr(rn, step, EMOD);
    }

    /// `a -> to_a` and `b -> to_b`. The flags are those of the second.
    fn mov_two(&mut self, a: Acc, to_a: Acc, b: Acc, to_b: Acc) {
        let (u, v) = (self.acc(a), self.acc(b));
        self.set_acc_sat(to_a, u);
        self.set_acc_sat(to_b, v);
    }
    pub(super) fn swap(&mut self, kind: u16) {
        const A0: Acc = Acc::A0;
        const A1: Acc = Acc::A1;
        const B0: Acc = Acc::B0;
        const B1: Acc = Acc::B1;
        match kind {
            0 => self.mov_two(A0, B0, B0, A0),
            1 => self.mov_two(A0, B1, B1, A0),
            2 => self.mov_two(A1, B0, B0, A1),
            3 => self.mov_two(A1, B1, B1, A1),
            4 => {
                self.mov_two(A1, B1, B1, A1);
                self.mov_two(A0, B0, B0, A0);
            }
            5 => {
                self.mov_two(A1, B0, B0, A1);
                self.mov_two(A0, B1, B1, A0);
            }
            6 => self.mov_two(A0, B0, B0, A1),
            7 => self.mov_two(A0, B1, B1, A1),
            8 => self.mov_two(A1, B0, B0, A0),
            9 => self.mov_two(A1, B1, B1, A0),
            10 => self.mov_two(A0, B1, B0, A0),
            11 => self.mov_two(A1, B1, B0, A1),
            12 => self.mov_two(A0, B0, B1, A0),
            13 => self.mov_two(A1, B0, B1, A1),
            _ => self.fault(Fault::BadOperand),
        }
    }

    fn alm(&mut self, op: AlmOp, a: u64, b: Acc) {
        let value = self.acc(b);
        match op {
            AlmOp::Or => self.set_acc_flags(b, sign_extend(value | a, 40)),
            AlmOp::And => self.set_acc_flags(b, sign_extend(value & a, 40)),
            AlmOp::Xor => self.set_acc_flags(b, sign_extend(value ^ a, 40)),
            AlmOp::Tst0 => self.r.flags.zero = (value & 0xFFFF & a == 0) as u16,
            AlmOp::Tst1 => self.r.flags.zero = (value & 0xFFFF & !a == 0) as u16,
            AlmOp::Cmp | AlmOp::Cmpu => {
                let result = self.add_sub(value, a, SUB);
                self.set_flags(result);
            }
            AlmOp::Sub | AlmOp::Subl | AlmOp::Subh => {
                let result = self.add_sub(value, a, SUB);
                self.set_acc_sat(b, result);
            }
            AlmOp::Add | AlmOp::Addl | AlmOp::Addh => {
                let result = self.add_sub(value, a, ADD);
                self.set_acc_sat(b, result);
            }
            AlmOp::Msu => {
                self.add_product(0, b, SUB);
                self.r.x[0] = a as u16;
                self.multiply(0, SX, SY);
            }
            AlmOp::Sqra | AlmOp::Sqr => {
                if op == AlmOp::Sqra {
                    self.add_product(0, b, ADD);
                }
                self.r.x[0] = a as u16;
                self.r.y[0] = a as u16;
                self.multiply(0, SX, SY);
            }
        }
    }
    pub(super) fn alm_imm(&mut self, op: AlmOp, value: u16, b: Acc) {
        let value = match op {
            AlmOp::Cmp | AlmOp::Sub | AlmOp::Add => extend_low(value),
            AlmOp::Addh | AlmOp::Subh => extend_high(value),
            _ => value as u64,
        };
        self.alm(op, value, b);
    }
    pub(super) fn alm_mem(&mut self, op: AlmOp, a: Mem, b: Acc) {
        let value = self.load(a);
        self.alm_imm(op, value, b);
    }
    pub(super) fn alm_rn(&mut self, op: AlmOp, rn: usize, step: Step, b: Acc) {
        let value = self.load_rn(rn, step);
        self.alm_imm(op, value, b);
    }
    pub(super) fn alm_reg(&mut self, op: AlmOp, a: Reg, b: Acc) {
        let value = match a {
            // Need more tests.
            Reg::P => self.product(0),
            Reg::Acc(a) => self.acc(a),
            _ => {
                let value = self.read(a);
                return self.alm_imm(op, value, b);
            }
        };
        match op {
            AlmOp::Or | AlmOp::And | AlmOp::Xor | AlmOp::Add | AlmOp::Cmp | AlmOp::Sub => self.alm(op, value, b),
            _ => self.fault(Fault::BadOperand), // Weird effect, probably undefined.
        }
    }
    pub(super) fn alu_imm8(&mut self, op: AlmOp, value: u16, b: Acc) {
        let before = self.acc(b);
        self.alm_imm(op, value, b);
        if op == AlmOp::And {
            // Bits 8 to 15 of the accumulator do not change, but the flags are set as if they did.
            self.set_acc(b, (before & 0xFF00) | (self.acc(b) & !0xFF00));
        }
    }
    pub(super) fn or(&mut self, a: Acc, b: Acc, to: Acc) {
        self.set_acc_flags(to, self.acc(a) | self.acc(b));
    }
    pub(super) fn and(&mut self, a: Acc, b: Acc, to: Acc) {
        self.set_acc_flags(to, self.acc(a) & self.acc(b));
    }
    pub(super) fn add(&mut self, a: Acc, b: Acc) {
        let result = self.add_sub(self.acc(b), self.acc(a), ADD);
        self.set_acc_sat(b, result);
    }
    pub(super) fn sub(&mut self, a: Acc, b: Acc) {
        let result = self.add_sub(self.acc(b), self.acc(a), SUB);
        self.set_acc_sat(b, result);
    }
    pub(super) fn add_p(&mut self, unit: usize, b: Acc) {
        self.add_product(unit, b, ADD);
    }
    pub(super) fn sub_p(&mut self, unit: usize, b: Acc) {
        self.add_product(unit, b, SUB);
    }
    pub(super) fn cmp(&mut self, a: Acc, b: Acc) {
        let result = self.add_sub(self.acc(b), self.acc(a), SUB);
        self.set_flags(result);
    }
    pub(super) fn cmp_p1(&mut self, b: Acc) {
        let result = self.add_sub(self.acc(b), self.product(1), SUB);
        self.set_flags(result);
    }

    /// `op a, b` on 16 bits. `None` if the instruction only tests.
    fn alb(&mut self, op: AlbOp, a: u16, b: u16) -> Option<u16> {
        let f = &mut self.r.flags;
        let result = match op {
            AlbOp::Set | AlbOp::Rst | AlbOp::Chng => {
                let result = match op {
                    AlbOp::Set => a | b,
                    AlbOp::Rst => !a & b,
                    _ => a ^ b,
                };
                f.minus = result >> 15;
                result
            }
            AlbOp::Addv => {
                let (result, carry) = b.overflowing_add(a);
                f.carry0 = carry as u16;
                // The sign before the result is cut to 16 bits.
                f.minus = ((b as i16 as i32 + a as i16 as i32) < 0) as u16;
                result
            }
            AlbOp::Cmpv | AlbOp::Subv => {
                let (result, borrow) = b.overflowing_sub(a);
                f.carry0 = borrow as u16;
                f.minus = ((b as i16 as i32 - (a as i16 as i32)) < 0) as u16;
                result
            }
            AlbOp::Tst0 => (a & b != 0) as u16,
            AlbOp::Tst1 => (a & !b != 0) as u16,
        };
        f.zero = (result == 0) as u16;
        (!matches!(op, AlbOp::Tst0 | AlbOp::Tst1 | AlbOp::Cmpv)).then_some(result)
    }
    pub(super) fn alb_mem(&mut self, op: AlbOp, a: u16, b: Mem) {
        let value = self.load(b);
        if let Some(result) = self.alb(op, a, value) {
            self.store(b, result);
        }
    }
    pub(super) fn alb_rn(&mut self, op: AlbOp, a: u16, rn: usize, step: Step) {
        let address = self.rn_address(rn, step, EMOD);
        let value = self.bus.data_read(address);
        if let Some(result) = self.alb(op, a, value) {
            self.bus.data_write(address, result);
        }
    }
    pub(super) fn alb_reg(&mut self, op: AlbOp, a: u16, b: Reg) {
        if matches!(b, Reg::Acc(_)) {
            return self.fault(Fault::BadOperand); // Weird effect.
        }
        let value = self.read(b);
        let Some(result) = self.alb(op, a, value) else { return };
        match b {
            // Accumulators do not go through the bus here, so there are no flags and no saturation.
            Reg::Low(b) => self.set_acc(b, (self.acc(b) & !0xFFFF) | result as u64),
            Reg::High(b) => self.set_acc(b, (self.acc(b) & !0xFFFF_0000) | ((result as u64) << 16)),
            _ => self.write(b, result),
        }
    }

    pub(super) fn moda(&mut self, op: ModaOp, a: Acc, cond: Cond) {
        if !self.passes(cond) {
            return;
        }
        let value = self.acc(a);
        match op {
            ModaOp::Shr => self.shift(value, -1i16 as u16, a),
            ModaOp::Shr4 => self.shift(value, -4i16 as u16, a),
            ModaOp::Shl => self.shift(value, 1, a),
            ModaOp::Shl4 => self.shift(value, 4, a),
            ModaOp::Ror => {
                let carry = std::mem::replace(&mut self.r.flags.carry0, value as u16 & 1);
                self.set_acc_flags(a, sign_extend(((value & MASK40) >> 1) | ((carry as u64) << 39), 40));
            }
            ModaOp::Rol => {
                let carry = std::mem::replace(&mut self.r.flags.carry0, (value >> 39) as u16 & 1);
                self.set_acc_flags(a, sign_extend((value << 1) | carry as u64, 40));
            }
            ModaOp::Clr => self.set_acc_sat(a, 0),
            ModaOp::Clrr => self.set_acc_sat(a, 0x8000),
            ModaOp::Not => self.set_acc_flags(a, !value),
            ModaOp::Neg => {
                let f = &mut self.r.flags;
                f.carry0 = (value != 0) as u16; // ?
                f.overflow = (value == 0xFFFF_FF80_0000_0000) as u16; // ?
                f.overflow_latch |= f.overflow;
                self.set_acc_sat(a, sign_extend(value.wrapping_neg(), 40));
            }
            ModaOp::Rnd => self.round(value, a),
            ModaOp::Pacr => self.pacr(0, a),
            ModaOp::Inc => {
                let result = self.add_sub(value, 1, ADD);
                self.set_acc_sat(a, result);
            }
            ModaOp::Dec => {
                let result = self.add_sub(value, 1, SUB);
                self.set_acc_sat(a, result);
            }
            // Only the `a` accumulators have it.
            ModaOp::Copy => self.set_acc_sat(a, self.acc(a.counterpart())),
        }
    }
    /// Rounds to the high word.
    fn round(&mut self, value: u64, to: Acc) {
        let result = self.add_sub(value, 0x8000, ADD);
        self.set_acc_sat(to, result);
    }
    pub(super) fn pacr(&mut self, unit: usize, a: Acc) {
        self.round(self.product(unit), a);
    }
    /// Clears two accumulators. Some pairs that the operands can name are others in fact.
    pub(super) fn clr(&mut self, a: Acc, b: Acc, value: u64) {
        let b = match a {
            Acc::B0 => Acc::B1,
            Acc::B1 => Acc::B0,
            Acc::A0 if b == Acc::A0 => Acc::A1,
            Acc::A0 => b,
            _ if b == Acc::B1 => Acc::B1,
            _ => Acc::B0,
        };
        self.set_acc_sat(a, value);
        self.set_acc_sat(b, value);
    }
    pub(super) fn lim(&mut self, a: Acc, b: Acc) {
        let value = self.saturate(self.acc(a));
        self.set_acc_flags(b, value);
    }
    /// One step of a division.
    pub(super) fn divs(&mut self, a: Mem, b: Acc) {
        let divisor = self.load(a);
        let value = self.acc(b);
        let rest = value.wrapping_sub((divisor as u64) << 15);
        let result = if rest >> 63 != 0 { value << 1 } else { (rest << 1).wrapping_add(1) };
        self.set_acc_flags(b, sign_extend(result, 40));
    }

    // Shifts

    /// Shifts left by `sv`, or right if it is negative.
    fn shift(&mut self, value: u64, sv: u16, to: Acc) {
        let arithmetic = self.r.modes.s == 0;
        let f = &mut self.r.flags;
        let mut value = value & MASK40;
        let negative = value >> 39 != 0;
        if (sv as i16) >= 0 {
            let sv = sv as u32;
            let lost = if sv >= 40 { value != 0 } else { sign_extend(value, 40) != sign_extend(value, 40 - sv) };
            if arithmetic {
                f.overflow = lost as u16;
                f.overflow_latch |= f.overflow;
            }
            value = if sv >= 40 { 0 } else { value << sv };
            f.carry0 = (value >> 40) as u16 & 1;
        } else {
            let sv = sv.wrapping_neg() as u32;
            if sv >= 40 {
                let fill = arithmetic && negative;
                f.carry0 = fill as u16;
                value = if fill { MASK40 } else { 0 };
            } else {
                f.carry0 = (value >> (sv - 1)) as u16 & 1;
                value >>= sv;
                if arithmetic {
                    value = sign_extend(value, 40 - sv);
                }
            }
            if arithmetic {
                f.overflow = 0;
            }
        }
        let mut value = sign_extend(value, 40);
        self.set_flags(value);
        if arithmetic && self.r.modes.sata == 0 && (self.r.flags.overflow != 0 || !fits32(value)) {
            self.r.flags.limit = 1;
            value = if negative { 0xFFFF_FFFF_8000_0000 } else { 0x7FFF_FFFF };
        }
        self.set_acc(to, value);
    }
    pub(super) fn shfc(&mut self, a: Acc, b: Acc, cond: Cond) {
        if self.passes(cond) {
            self.shift(self.acc(a), self.r.sv, b);
        }
    }
    pub(super) fn shfi(&mut self, a: Acc, b: Acc, sv: u16) {
        self.shift(self.acc(a), sv, b);
    }
    pub(super) fn movs_mem(&mut self, a: Mem, b: Acc) {
        let value = self.load(a);
        self.shift(extend_low(value), self.r.sv, b);
    }
    pub(super) fn movs_rn(&mut self, rn: usize, step: Step, b: Acc) {
        let value = self.load_rn(rn, step);
        self.shift(extend_low(value), self.r.sv, b);
    }
    pub(super) fn movs_reg(&mut self, a: Reg, b: Acc) {
        let value = self.read(a);
        self.shift(extend_low(value), self.r.sv, b);
    }
    pub(super) fn movsi(&mut self, a: Reg, b: Acc, sv: u16) {
        let value = self.read(a);
        self.shift(extend_low(value), sv, b);
    }

    /// Left shift that would normalize `value`, less 8.
    fn set_exp(&mut self, value: u64) {
        // Copies of the sign bit below it, in 39 bits.
        let bits = if value >> 39 & 1 != 0 { !value } else { value };
        let copies = (bits << 25).leading_zeros().min(39);
        self.r.sv = (copies as u16).wrapping_sub(8);
    }
    fn store_exp(&mut self, b: Acc) {
        self.set_acc(b, extend_low(self.r.sv));
    }
    pub(super) fn exp_reg(&mut self, a: Reg) {
        let value = match a {
            Reg::Acc(a) => self.acc(a),
            // `p` too.
            _ => extend_high(self.read(a)),
        };
        self.set_exp(value);
    }
    pub(super) fn exp_reg_to(&mut self, a: Reg, b: Acc) {
        self.exp_reg(a);
        self.store_exp(b);
    }
    pub(super) fn exp_rn(&mut self, rn: usize, step: Step) {
        let value = self.load_rn(rn, step);
        self.set_exp(extend_high(value));
    }
    pub(super) fn exp_rn_to(&mut self, rn: usize, step: Step, b: Acc) {
        self.exp_rn(rn, step);
        self.store_exp(b);
    }

    // Bit tests

    fn test_bit(&mut self, value: u16, bit: u16) {
        // The bit number can be a 16-bit immediate. As with the shifts of the host CPUs, 5 bits count.
        self.r.flags.zero = (value as u32).wrapping_shr(bit as u32) as u16 & 1;
    }
    pub(super) fn tstb_mem(&mut self, a: Mem, bit: u16) {
        let value = self.load(a);
        self.test_bit(value, bit);
    }
    pub(super) fn tstb_rn(&mut self, rn: usize, step: Step, bit: u16) {
        let value = self.load_rn(rn, step);
        self.test_bit(value, bit);
    }
    pub(super) fn tstb_reg(&mut self, a: Reg, bit: u16) {
        let value = self.read(a);
        self.test_bit(value, bit);
    }
    /// The bit number is in a0. Zero and carry both get the bit. Is this correct, and why?
    pub(super) fn tst4b(&mut self, arrn: usize, arstep: usize) {
        let bit = self.acc(Acc::A0) as u16 & 0xF;
        let value = self.load_ar(arrn, arstep);
        self.test_bit(value, bit);
        self.r.flags.carry0 = self.r.flags.zero;
    }
    /// Also shifts a0 into `to`, of which `carry1` and `limit` are left.
    pub(super) fn tst4b_shift(&mut self, arrn: usize, arstep: usize, to: Acc) {
        let a0 = self.acc(Acc::A0);
        let before = self.r.flags;
        self.shift(a0, self.r.sv, to);
        self.r.flags = Flags { carry1: self.r.flags.carry0, limit: self.r.flags.limit, ..before };
        let value = self.load_ar(arrn, arstep);
        self.test_bit(value, a0 as u16 & 0xF);
        self.r.flags.carry0 = self.r.flags.zero;
    }

    // Multiplication

    fn multiply(&mut self, unit: usize, x_signed: bool, y_signed: bool) {
        let extend = |value: u16, signed| if signed { value as i16 as u32 } else { value as u32 };
        let y = self.r.y[unit];
        let y = match self.r.modes.hwm {
            0 => y,
            1 => y >> 8,
            2 => y & 0xFF,
            _ if unit == 0 => y >> 8,
            _ => y & 0xFF,
        };
        let product = extend(self.r.x[unit], x_signed).wrapping_mul(extend(y, y_signed));
        self.r.p[unit] = product;
        self.r.pe[unit] = if x_signed || y_signed { (product >> 31) as u16 } else { 0 };
    }
    fn multiply_both(&mut self, signs: Signs) {
        self.multiply(0, signs[0], signs[1]);
        self.multiply(1, signs[2], signs[3]);
    }

    /// A product after its shifter.
    #[inline(always)]
    fn product(&self, unit: usize) -> u64 {
        let value = self.r.p[unit] as u64 | ((self.r.pe[unit] as u64) << 32);
        match self.r.modes.ps[unit] {
            0 => sign_extend(value, 33),
            1 => sign_extend(value >> 1, 32),
            2 => sign_extend(value << 1, 34),
            _ => sign_extend(value << 2, 35),
        }
    }
    fn set_product(&mut self, unit: usize, value: u32) {
        self.r.p[unit] = value;
        self.r.pe[unit] = (value >> 31) as u16;
    }
    fn add_product(&mut self, unit: usize, to: Acc, sub: bool) {
        let result = self.add_sub(self.acc(to), self.product(unit), sub);
        self.set_acc_sat(to, result);
    }
    fn product_sum(&mut self, to: Acc, sum: Sum) {
        let align = |value, align| if align { sign_extend(value >> 16, 24) } else { value };
        let p0 = align(self.product(0), sum.align_p0);
        let p1 = align(self.product(1), sum.align_p1);
        let base = match sum.base {
            SumBase::Zero => 0,
            SumBase::Acc => self.acc(to),
            SumBase::Sv => extend_high(self.r.sv),
            SumBase::SvRnd => extend_high(self.r.sv) | 0x8000,
        };
        let result = self.add_sub(base, p0, sum.sub_p0);
        let (carry, overflow) = (self.r.flags.carry0, self.r.flags.overflow);
        let result = self.add_sub(result, p1, sum.sub_p1);
        // Is this correct?
        let f = &mut self.r.flags;
        if sum.sub_p0 == sum.sub_p1 {
            f.carry0 |= carry;
            f.overflow |= overflow;
        } else {
            f.carry0 ^= carry;
            f.overflow ^= overflow;
        }
        self.set_acc_sat(to, result);
    }

    pub(super) fn app(&mut self, to: Acc, sum: Sum) {
        self.product_sum(to, sum);
    }

    /// Adds the last product and starts the next one.
    fn mul(&mut self, op: MulOp, a: Acc) {
        match op {
            MulOp::Mpy | MulOp::Mpysu => {}
            MulOp::Maa | MulOp::Maasu => {
                let product = sign_extend(self.product(0) >> 16, 24);
                let result = self.add_sub(self.acc(a), product, ADD);
                self.set_acc_sat(a, result);
            }
            _ => self.add_product(0, a, ADD),
        }
        match op {
            MulOp::Mpy | MulOp::Mac | MulOp::Maa => self.multiply(0, SX, SY),
            MulOp::Mpysu | MulOp::Macsu | MulOp::Maasu => self.multiply(0, UX, SY),
            MulOp::Macus => self.multiply(0, SX, UY),
            MulOp::Macuu => self.multiply(0, UX, UY),
        }
    }
    pub(super) fn mul_imm(&mut self, op: MulOp, rn: usize, step: Step, x: u16, a: Acc) {
        self.r.y[0] = self.load_rn(rn, step);
        self.r.x[0] = x;
        self.mul(op, a);
    }
    pub(super) fn mul_y0_rn(&mut self, op: MulOp, rn: usize, step: Step, a: Acc) {
        self.r.x[0] = self.load_rn(rn, step);
        self.mul(op, a);
    }
    pub(super) fn mul_y0_reg(&mut self, op: MulOp, x: Reg, a: Acc) {
        self.r.x[0] = self.read(x);
        self.mul(op, a);
    }
    pub(super) fn mul_y0_mem(&mut self, op: MulOp, x: Mem, a: Acc) {
        self.r.x[0] = self.load(x);
        self.mul(op, a);
    }
    pub(super) fn mul_mem_mem(&mut self, op: MulOp, y: usize, y_step: Step, x: usize, x_step: Step, a: Acc) {
        self.r.y[0] = self.load_rn(y, y_step);
        self.r.x[0] = self.load_rn(x, x_step);
        self.mul(op, a);
    }
    pub(super) fn mpyi(&mut self, x: u16) {
        self.r.x[0] = x;
        self.multiply(0, SX, SY);
    }
    pub(super) fn msu(&mut self, y: usize, y_step: Step, x: usize, x_step: Step, a: Acc) {
        self.add_product(0, a, SUB);
        self.r.y[0] = self.load_rn(y, y_step);
        self.r.x[0] = self.load_rn(x, x_step);
        self.multiply(0, SX, SY);
    }
    pub(super) fn msu_imm(&mut self, y: usize, step: Step, x: u16, a: Acc) {
        self.add_product(0, a, SUB);
        self.r.y[0] = self.load_rn(y, step);
        self.r.x[0] = x;
        self.multiply(0, SX, SY);
    }
    pub(super) fn msusu(&mut self, arrn: usize, arstep: usize, a: Acc) {
        self.add_product(0, a, SUB);
        self.r.x[0] = self.load_ar(arrn, arstep);
        self.multiply(0, UX, SY);
    }
    pub(super) fn mac_x1to0(&mut self, a: Acc) {
        self.add_product(0, a, ADD);
        self.r.x[0] = self.r.x[1];
        self.multiply(0, SX, SY);
    }
    pub(super) fn mac1(&mut self, arp: usize, stepi: usize, stepj: usize, a: Acc) {
        self.add_product(1, a, ADD);
        let pair = self.pair(arp, stepi, stepj, EMOD, EMOD);
        self.r.x[1] = self.bus.data_read(pair.i);
        self.r.y[1] = self.bus.data_read(pair.j);
        self.multiply(1, SX, SY);
    }

    fn square_both(&mut self, x0: u16, x1: u16) {
        self.r.x = [x0, x1];
        self.r.y = [x0, x1];
        self.multiply_both([SX, SY, SX, SY]);
    }
    pub(super) fn sqr_sqr_add3(&mut self, a: Acc, b: Acc) {
        let value = self.acc(a);
        self.product_sum(b, ADD3);
        self.square_both(high_word(value), value as u16);
    }
    pub(super) fn sqr_sqr_add3_mem(&mut self, arrn: usize, arstep: usize, b: Acc) {
        self.product_sum(b, ADD3);
        let [first, second] = self.ar_pair(arrn, arstep);
        let x0 = self.bus.data_read(first);
        let x1 = self.bus.data_read(second);
        self.square_both(x0, x1);
    }
    pub(super) fn sqr_mpysu_add3a(&mut self, a: Acc, b: Acc) {
        let value = self.acc(a);
        self.product_sum(b, ADD3A);
        self.r.x = [high_word(value), value as u16];
        self.r.y = [high_word(value); 2];
        self.multiply_both([SX, SY, UX, SY]);
    }

    pub(super) fn mma(&mut self, a: Acc, signs: Signs, sum: Sum) {
        self.product_sum(a, sum);
        self.r.x.swap(0, 1);
        self.multiply_both(signs);
    }
    #[expect(clippy::too_many_arguments, reason = "operands of the instruction")]
    pub(super) fn mma_arp(
        &mut self,
        arp: usize,
        stepi: usize,
        stepj: usize,
        dmodi: bool,
        dmodj: bool,
        a: Acc,
        signs: Signs,
        sum: Sum,
    ) {
        self.product_sum(a, sum);
        let pair = self.pair(arp, stepi, stepj, dmodi, dmodj);
        self.r.x[0] = self.bus.data_read(pair.i);
        self.r.y[0] = self.bus.data_read(pair.j);
        let (i, j) = (self.second_i(&pair, stepi, dmodi), self.second_j(&pair, stepj, dmodj));
        self.r.x[1] = self.bus.data_read(i);
        self.r.y[1] = self.bus.data_read(j);
        self.multiply_both(signs);
    }
    pub(super) fn mma_mx_xy(&mut self, arrn: usize, arstep: usize, a: Acc, signs: Signs, sum: Sum) {
        self.product_sum(a, sum);
        self.r.x.swap(0, 1);
        self.r.y[0] = self.load_ar(arrn, arstep);
        self.multiply_both(signs);
    }
    pub(super) fn mma_xy_mx(&mut self, arrn: usize, arstep: usize, a: Acc, signs: Signs, sum: Sum) {
        self.product_sum(a, sum);
        self.r.x.swap(0, 1);
        self.r.y[1] = self.load_ar(arrn, arstep);
        self.multiply_both(signs);
    }
    pub(super) fn mma_my_my(&mut self, arrn: usize, arstep: usize, a: Acc, signs: Signs, sum: Sum) {
        self.product_sum(a, sum);
        let [first, second] = self.ar_pair(arrn, arstep);
        self.r.x[0] = self.bus.data_read(first);
        self.r.x[1] = self.bus.data_read(second);
        self.multiply_both(signs);
    }
    #[expect(clippy::too_many_arguments, reason = "operands of the instruction")]
    pub(super) fn mma_mov(&mut self, u: Acc, v: Acc, arrn: usize, arstep: usize, a: Acc, signs: Signs, sum: Sum) {
        let (u, v) = (self.acc_sat_quiet(u), self.acc_sat_quiet(v));
        self.store_ar_pair(arrn, arstep, high_word(u), high_word(v));
        self.mma(a, signs, sum);
    }
    pub(super) fn mma_mov_pair(&mut self, arrn: usize, arstep: usize, a: Acc, signs: Signs, sum: Sum) {
        self.mma_mov(a, a.counterpart(), arrn, arstep, a, signs, sum);
    }
    pub(super) fn mov_sv_app(&mut self, arrn: usize, arstep: usize, b: Acc, sum: Sum) {
        self.r.sv = self.load_ar(arrn, arstep);
        self.product_sum(b, sum);
    }
    pub(super) fn addhp(&mut self, arrn: usize, arstep: usize, unit: usize, to: Acc) {
        let value = extend_high(self.load_ar(arrn, arstep)) | 0x8000;
        let result = self.add_sub(value, self.product(unit), ADD);
        self.set_acc_sat(to, result);
    }

    // Two additions at once, on the high and the low word

    /// Words at `first` and `second`, plus or minus `a` in the high word and `b` in the low one.
    fn split(&mut self, first: (u16, u16), second: (u16, u16), sub_high: bool, sub_low: bool) -> u64 {
        let op = |a: u64, b: u64, sub| if sub { a.wrapping_sub(b) } else { a.wrapping_add(b) };
        let high = op(extend_low(first.0), extend_low(second.0), sub_high);
        let low = op(first.1 as u64, second.1 as u64, sub_low) as u16;
        (high << 16) | low as u64
    }
    pub(super) fn add_sub_arp(&mut self, arp: usize, si: usize, sj: usize, b: Acc, sub_high: bool, sub_low: bool) {
        let pair = self.pair(arp, si, sj, EMOD, EMOD);
        let j_high = self.bus.data_read(pair.j);
        let i_high = self.bus.data_read(pair.i);
        let second = self.second_j(&pair, sj, EMOD);
        let j_low = self.bus.data_read(second);
        let second = self.second_i(&pair, si, EMOD);
        let i_low = self.bus.data_read(second);
        let value = self.split((j_high, j_low), (i_high, i_low), sub_high, sub_low);
        self.set_acc(b, value);
    }
    /// The low word gets the opposite operation.
    pub(super) fn add_sub_sv(&mut self, arrn: usize, arstep: usize, b: Acc, sub_high: bool) {
        let [first, second] = self.ar_pair(arrn, arstep);
        let words = (self.bus.data_read(first), self.bus.data_read(second));
        let value = self.split(words, (self.r.sv, self.r.sv), sub_high, !sub_high);
        self.set_acc(b, value);
    }
    /// Takes the operand from `i` or `j`, and returns the address of the other one.
    fn add_sub_sv_arp(&mut self, arp: usize, si: usize, sj: usize, from_j: bool, sub_high: bool) -> (u64, u16) {
        let pair = self.pair(arp, si, sj, EMOD, EMOD);
        let (address, other) = if from_j { (pair.j, pair.i) } else { (pair.i, pair.j) };
        let high = self.bus.data_read(address);
        let second = if from_j { self.second_j(&pair, sj, EMOD) } else { self.second_i(&pair, si, EMOD) };
        let low = self.bus.data_read(second);
        (self.split((high, low), (self.r.sv, self.r.sv), sub_high, !sub_high), other)
    }
    pub(super) fn sub_add_sv_load(&mut self, arp: usize, si: usize, sj: usize, b: Acc, from_j: bool) {
        let (value, other) = self.add_sub_sv_arp(arp, si, sj, from_j, SUB);
        self.set_acc(b, value);
        self.r.sv = self.bus.data_read(other);
    }
    pub(super) fn add_sub_sv_store(&mut self, arp: usize, si: usize, sj: usize, b: Acc, from_j: bool) {
        let (value, other) = self.add_sub_sv_arp(arp, si, sj, from_j, ADD);
        let before = self.acc_sat_quiet(b) as u16;
        self.set_acc(b, value);
        self.bus.data_write(other, before);
    }

    // Minimum, maximum, Viterbi

    fn select(&mut self, a: Acc, v: u64, r0: u16, kind: MinMax) {
        let difference = v.wrapping_sub(self.acc(a)) as i64;
        let take = match kind {
            MinMax::Ge => difference >= 0,
            MinMax::Gt => difference > 0,
            MinMax::Le => difference <= 0,
            MinMax::Lt => difference < 0,
        };
        self.r.flags.minus = take as u16;
        if take {
            self.r.mixp = r0;
            self.set_acc(a, v);
        }
    }
    pub(super) fn min_max(&mut self, a: Acc, step: Step, kind: MinMax) {
        let r0 = self.step_rn(0, step, EMOD);
        self.select(a, self.acc(a.counterpart()), r0, kind);
    }
    pub(super) fn min_max_r0(&mut self, a: Acc, step: Step, kind: MinMax) {
        let r0 = self.step_rn(0, step, EMOD);
        let value = self.bus.data_read(self.address_of(0, r0));
        self.select(a, extend_low(value), r0, kind);
    }

    /// Minimum or maximum of both words by themselves, with the choices kept as path bits.
    pub(super) fn min_max_vtr(&mut self, a: Acc, b: Acc, min: bool) {
        let (u, v) = (self.acc(a), self.acc(b));
        let (u_high, v_high) = (sign_extend(u >> 16, 24), sign_extend(v >> 16, 24));
        let takes_v = |u: u64, v: u64| {
            let difference = if min { u.wrapping_sub(v) } else { v.wrapping_sub(u) };
            difference as i64 >= 0
        };
        let high = takes_v(u_high, v_high);
        let low = takes_v(extend_low(u as u16), extend_low(v as u16));
        self.r.flags.carry0 = high as u16;
        self.r.flags.carry1 = low as u16;
        self.set_acc(a, ((if high { v_high } else { u_high }) << 16) | (if low { v } else { u } & 0xFFFF));
        self.vtrshr();
    }
    pub(super) fn min_max_vtr_pair(&mut self, a: Acc, min: bool) {
        self.min_max_vtr(a, a.counterpart(), min);
    }
    pub(super) fn min_max_vtr_store(&mut self, a: Acc, b: Acc, arrn: usize, arstep: usize, min: bool, high: bool) {
        self.min_max_vtr(a, b, min);
        let value = self.acc_sat_quiet(a.counterpart());
        self.store_ar(arrn, arstep, if high { high_word(value) } else { value as u16 });
    }
    #[expect(clippy::too_many_arguments, reason = "operands of the instruction")]
    pub(super) fn min_max_vtr_store_arp(
        &mut self,
        a: Acc,
        b: Acc,
        arp: usize,
        stepi: usize,
        stepj: usize,
        min: bool,
        low_first: bool,
    ) {
        self.min_max_vtr(a, b, min);
        self.store_arp(a.counterpart(), arp, stepi, stepj, low_first);
    }
    pub(super) fn vtrclr(&mut self, clear0: bool, clear1: bool) {
        if clear0 {
            self.r.vtr[0] = 0;
        }
        if clear1 {
            self.r.vtr[1] = 0;
        }
    }
    pub(super) fn vtrmov0(&mut self, a: Acc) {
        self.set_acc_sat(a, self.r.vtr[0] as u64);
    }
    pub(super) fn vtrmov1(&mut self, a: Acc) {
        self.set_acc_sat(a, self.r.vtr[1] as u64);
    }
    pub(super) fn vtrmov(&mut self, a: Acc) {
        self.set_acc_sat(a, ((self.r.vtr[1] & 0xFF00) | (self.r.vtr[0] >> 8)) as u64);
    }
    /// On hardware `vtr0` changes one cycle later, `vtr1` does not. Teakra has not modelled it.
    pub(super) fn vtrshr(&mut self) {
        self.r.vtr[0] = (self.r.vtr[0] >> 1) | (self.r.flags.carry0 << 15);
        self.r.vtr[1] = (self.r.vtr[1] >> 1) | (self.r.flags.carry1 << 15);
    }

    fn codebook_search(&mut self, u: u16, v: u16, r: u16, greater: bool) {
        let difference = self.product(0).wrapping_sub(self.product(1)) as i64;
        if difference > 0 || (difference == 0 && !greater) {
            self.r.x[1] = self.r.p0h_cbs;
            self.r.x[0] = self.r.y[1];
            self.r.mixp = r;
        }
        let x0 = std::mem::replace(&mut self.r.x[0], u);
        self.r.y[0] = u;
        self.multiply(0, SX, SY);
        self.r.p0h_cbs = high_word(self.product(0));
        self.r.y[0] = self.r.p0h_cbs;
        self.r.x[0] = x0;
        self.r.y[1] = v;
        self.multiply_both([SX, SY, SX, SY]);
    }
    pub(super) fn cbs_acc(&mut self, a: Acc, b: Acc, greater: bool) {
        self.codebook_search(high_word(self.acc(a)), high_word(self.acc(b)), self.r.r[0], greater);
    }
    pub(super) fn cbs_pair(&mut self, a: Acc, greater: bool) {
        self.cbs_acc(a, a.counterpart(), greater);
    }
    pub(super) fn cbs_arp(&mut self, arp: usize, stepi: usize, stepj: usize, greater: bool) {
        let ri = self.r.r[self.arp_units(arp).0];
        let pair = self.pair(arp, stepi, stepj, EMOD, EMOD);
        let u = self.bus.data_read(pair.i);
        let v = self.bus.data_read(pair.j);
        self.codebook_search(u, v, ri, greater);
    }

    // Addresses

    /// `value` of `r[unit]` as an address.
    fn address_of(&self, unit: usize, value: u16) -> u16 {
        if self.r.modes.br[unit] != 0 && self.r.modes.m[unit] == 0 { value.reverse_bits() } else { value }
    }
    /// The address in `r[unit]`, which moves on.
    fn rn_address(&mut self, unit: usize, step: Step, dmod: bool) -> u16 {
        let value = self.step_rn(unit, step, dmod);
        self.address_of(unit, value)
    }
    /// Moves `r[unit]` on and returns its value from before.
    fn step_rn(&mut self, unit: usize, step: Step, dmod: bool) -> u16 {
        let value = self.r.r[unit];
        let clears = (unit == 3 && self.r.modes.epi != 0) || (unit == 7 && self.r.modes.epj != 0);
        let one_or_step = matches!(step, Step::Zero | Step::Increase | Step::Decrease | Step::PlusRegister);
        self.r.r[unit] = if clears && one_or_step { 0 } else { self.stepped(unit, value, step, dmod) };
        value
    }

    // Steps of two sometimes give a wrong result together with an offset of 1 or -1, says Teakra. It never
    // happens with `modr`.
    fn stepped(&self, unit: usize, mut address: u16, step: Step, dmod: bool) -> u16 {
        let modes = &self.r.modes;
        let (modulo, reversed) = (modes.m[unit] != 0, modes.br[unit] != 0);
        let legacy = modes.cmd != 0;
        let (step7, step16, modulus) = if unit < 4 {
            (self.r.stepi, self.r.stepi0, self.r.modi)
        } else {
            (self.r.stepj, self.r.stepj0, self.r.modj)
        };
        let mode1 = !legacy && matches!(step, Step::Increase2Mode1 | Step::Decrease2Mode1);
        let mode2 = !legacy && matches!(step, Step::Increase2Mode2 | Step::Decrease2Mode2);
        let mut s = match step {
            Step::Zero => 0,
            Step::Increase => 1,
            Step::Decrease => 0xFFFF,
            Step::Increase2Mode1 | Step::Increase2Mode2 => 2,
            Step::Decrease2Mode1 | Step::Decrease2Mode2 => 0xFFFE,
            Step::PlusRegister if modes.stp16 == 1 && !legacy => {
                if modulo {
                    sign_extend16(step16, 9)
                } else {
                    step16
                }
            }
            Step::PlusRegister if reversed && !modulo => step16,
            Step::PlusRegister => sign_extend16(step7, 7),
        };
        if s == 0 {
            return address;
        }
        if dmod || reversed || !modulo {
            return address.wrapping_add(s);
        }
        if modulus == 0 || (modulus == 1 && mode2) {
            return address;
        }

        // The ring starts at a multiple of the power of two above the modulus (and the step).
        let ring = |value: u16| u16::MAX.checked_shr(value.leading_zeros()).unwrap_or(0);
        let mut rounds = 1;
        if mode1 {
            rounds = 2;
            s = sign_extend16(s >> 1, 15);
        }
        for _ in 0..rounds {
            let forward = s < 0x8000;
            let (mask, next);
            if legacy || mode2 {
                mask = ring(modulus | if forward { s } else { !s });
                let wraps = !mode2 || modulus != mask;
                next = if forward && address & mask == modulus && wraps {
                    0
                } else if !forward && address & mask == 0 && wraps {
                    modulus
                } else {
                    address.wrapping_add(s) & mask
                };
            } else {
                mask = ring(modulus);
                next = if forward {
                    let next = address.wrapping_add(s) & mask;
                    if next == modulus.wrapping_add(1) & mask { 0 } else { next }
                } else {
                    let from = if address & mask == 0 { modulus.wrapping_add(1) } else { address & mask };
                    from.wrapping_add(s) & mask
                };
            }
            address = (address & !mask) | next;
        }
        address
    }

    /// Address of the second word of a pair.
    fn offset(&mut self, unit: usize, address: u16, offset: Offset, dmod: bool) -> u16 {
        let modes = &self.r.modes;
        let modulo = modes.m[unit] != 0 && modes.br[unit] == 0 && !dmod;
        let modulus = if unit < 4 { self.r.modi } else { self.r.modj };
        // A modulus of 0 still has one bit.
        let mask = (0..9).fold(1, |mask, i| mask | (modulus >> i));
        match offset {
            Offset::Zero => address,
            Offset::PlusOne if modulo && address & mask == modulus => address & !mask,
            Offset::PlusOne => address.wrapping_add(1),
            Offset::MinusOne if modulo => {
                self.fault(Fault::ModuloOffset);
                if address & mask == 0 { address | modulus } else { address.wrapping_sub(1) }
            }
            Offset::MinusOne | Offset::MinusOneDmod => address.wrapping_sub(1),
        }
    }

    fn ar_unit(&self, arrn: usize) -> usize {
        self.r.ar[arrn].rn as usize & 7
    }
    fn arp_units(&self, arp: usize) -> (usize, usize) {
        let unit = &self.r.arp[arp];
        (unit.rni as usize & 3, (unit.rnj as usize & 3) + 4)
    }
    fn ar_address(&mut self, arrn: usize, arstep: usize) -> u16 {
        self.rn_address(self.ar_unit(arrn), Step::from_bits(self.r.ar[arstep].step), EMOD)
    }
    /// Addresses of two words.
    fn ar_pair(&mut self, arrn: usize, arstep: usize) -> [u16; 2] {
        let first = self.ar_address(arrn, arstep);
        let offset = Offset::from_bits(self.r.ar[arstep].offset);
        [first, self.offset(self.ar_unit(arrn), first, offset, EMOD)]
    }
    fn pair(&mut self, arp: usize, stepi: usize, stepj: usize, dmodi: bool, dmodj: bool) -> Pair {
        let (unit_i, unit_j) = self.arp_units(arp);
        Pair {
            unit_i,
            unit_j,
            i: self.rn_address(unit_i, Step::from_bits(self.r.arp[stepi].stepi), dmodi),
            j: self.rn_address(unit_j, Step::from_bits(self.r.arp[stepj].stepj), dmodj),
        }
    }
    fn second_i(&mut self, pair: &Pair, stepi: usize, dmod: bool) -> u16 {
        self.offset(pair.unit_i, pair.i, Offset::from_bits(self.r.arp[stepi].offseti), dmod)
    }
    fn second_j(&mut self, pair: &Pair, stepj: usize, dmod: bool) -> u16 {
        self.offset(pair.unit_j, pair.j, Offset::from_bits(self.r.arp[stepj].offsetj), dmod)
    }

    pub(super) fn modr(&mut self, rn: usize, step: Step, dmod: bool) {
        self.step_rn(rn, step, dmod);
        self.r.flags.rn_zero = (self.r.r[rn] == 0) as u16;
    }
    pub(super) fn modr_arp(&mut self, arp: usize, stepi: usize, stepj: usize, dmodi: bool, dmodj: bool) {
        self.pair(arp, stepi, stepj, dmodi, dmodj);
    }
    pub(super) fn bitrev(&mut self, rn: usize) {
        self.r.r[rn] = self.r.r[rn].reverse_bits();
    }
    pub(super) fn bitrev_br(&mut self, rn: usize, enable: u16) {
        self.bitrev(rn);
        self.r.modes.br[rn] = enable;
    }

    // Data memory

    fn mem_address(&self, a: Mem) -> u16 {
        match a {
            Mem::Page(low) => (self.r.modes.page << 8).wrapping_add(low),
            Mem::Absolute(address) => address,
            Mem::R7(offset) => self.r.r[7].wrapping_add(offset),
        }
    }
    fn load(&mut self, a: Mem) -> u16 {
        self.bus.data_read(self.mem_address(a))
    }
    fn store(&mut self, a: Mem, value: u16) {
        self.bus.data_write(self.mem_address(a), value);
    }
    fn load_rn(&mut self, rn: usize, step: Step) -> u16 {
        let address = self.rn_address(rn, step, EMOD);
        self.bus.data_read(address)
    }
    fn load_ar(&mut self, arrn: usize, arstep: usize) -> u16 {
        let address = self.ar_address(arrn, arstep);
        self.bus.data_read(address)
    }
    fn store_ar(&mut self, arrn: usize, arstep: usize, value: u16) {
        let address = self.ar_address(arrn, arstep);
        self.bus.data_write(address, value);
    }
    /// The order is important: with an offset of 0 the first word stays.
    fn store_ar_pair(&mut self, arrn: usize, arstep: usize, first: u16, second: u16) {
        let [first_address, second_address] = self.ar_pair(arrn, arstep);
        self.bus.data_write(second_address, second);
        self.bus.data_write(first_address, first);
    }

    // Moves

    /// Without saturation.
    fn read(&mut self, reg: Reg) -> u16 {
        match reg {
            Reg::Acc(a) | Reg::Low(a) => self.acc(a) as u16,
            Reg::High(a) => high_word(self.acc(a)),
            Reg::R(n) => self.r.r[n as usize & 7],
            Reg::X(n) => self.r.x[n as usize & 1],
            Reg::Y(n) => self.r.y[n as usize & 1],
            Reg::P => high_word(self.product(0)),
            Reg::Sp => self.r.sp,
            Reg::Sv => self.r.sv,
            Reg::Lc => self.r.innermost().lc as u16,
            Reg::Ar(n) => self.r.ar(n as usize & 1),
            Reg::Arp(n) => self.r.arp(n as usize & 3),
            Reg::Ext(n) => self.r.ext[n as usize & 3],
            Reg::Stt0 => self.r.stt0(),
            Reg::Stt1 => self.r.stt1(),
            Reg::Stt2 => self.r.stt2(),
            Reg::St0 => self.r.st0(),
            Reg::St1 => self.r.st1(),
            Reg::St2 => self.r.st2(),
            Reg::Cfgi => self.r.cfgi(),
            Reg::Cfgj => self.r.cfgj(),
            Reg::Mod0 => self.r.mod0(),
            Reg::Mod1 => self.r.mod1(),
            Reg::Mod2 => self.r.mod2(),
            Reg::Mod3 => self.r.mod3(),
            Reg::Icr => self.r.icr(),
            Reg::Repc => self.r.repc,
            Reg::Mixp => self.r.mixp,
            Reg::Stepi0 => self.r.stepi0,
            Reg::Stepj0 => self.r.stepj0,
            Reg::Prpage => self.r.prpage,
            Reg::Pc | Reg::Undefined => {
                self.fault(Fault::BadOperand);
                0
            }
        }
    }
    /// Saturates the words of accumulators, but not whole ones.
    fn read_sat(&mut self, reg: Reg) -> u16 {
        match reg {
            Reg::Low(a) => self.acc_sat(a) as u16,
            Reg::High(a) => high_word(self.acc_sat(a)),
            _ => self.read(reg),
        }
    }
    fn write(&mut self, reg: Reg, value: u16) {
        match reg {
            Reg::Acc(a) => self.set_acc_sat(a, extend_low(value)),
            Reg::Low(a) => self.set_acc_sat(a, value as u64),
            Reg::High(a) => self.set_acc_sat(a, extend_high(value)),
            Reg::R(n) => self.r.r[n as usize & 7] = value,
            Reg::X(n) => self.r.x[n as usize & 1] = value,
            Reg::Y(n) => self.r.y[n as usize & 1] = value,
            Reg::P => self.set_product(0, (self.r.p[0] & 0xFFFF) | ((value as u32) << 16)),
            Reg::Sp => self.r.sp = value,
            Reg::Sv => self.r.sv = value,
            Reg::Lc => self.r.innermost().lc = value as u32,
            Reg::Ar(n) => self.r.set_ar(n as usize & 1, value),
            Reg::Arp(n) => self.r.set_arp(n as usize & 3, value),
            Reg::Ext(n) => self.r.ext[n as usize & 3] = value,
            Reg::Stt0 => self.r.set_stt0(value),
            Reg::Stt1 => self.r.set_stt1(value),
            Reg::Stt2 => self.r.set_stt2(value),
            Reg::St0 => self.r.set_st0(value),
            Reg::St1 => self.r.set_st1(value),
            Reg::St2 => self.r.set_st2(value),
            Reg::Cfgi => self.r.set_cfgi(value),
            Reg::Cfgj => self.r.set_cfgj(value),
            Reg::Mod0 => self.r.set_mod0(value),
            Reg::Mod1 => self.r.set_mod1(value),
            Reg::Mod2 => self.r.set_mod2(value),
            Reg::Mod3 => self.r.set_mod3(value),
            Reg::Icr => self.r.set_icr(value),
            Reg::Repc => self.r.repc = value,
            Reg::Mixp => self.r.mixp = value,
            Reg::Stepi0 => self.r.stepi0 = value,
            Reg::Stepj0 => self.r.stepj0 = value,
            Reg::Prpage => self.r.prpage = value,
            Reg::Pc | Reg::Undefined => self.fault(Fault::BadOperand),
        }
    }

    pub(super) fn mov(&mut self, from: Reg, to: Reg) {
        let value = self.read_sat(from);
        self.write(to, value);
    }
    pub(super) fn mov_acc(&mut self, from: Acc, to: Acc) {
        self.set_acc_sat(to, self.acc(from));
    }
    pub(super) fn mov_imm(&mut self, value: u16, to: Reg) {
        self.write(to, value);
    }
    pub(super) fn mov_icr_imm5(&mut self, value: u16) {
        self.r.set_icr((self.r.icr() & !0x1F) | value);
    }
    pub(super) fn mov_load(&mut self, from: Mem, to: Reg) {
        let value = self.load(from);
        self.write(to, value);
    }
    pub(super) fn mov_store(&mut self, from: Reg, to: Mem) {
        let value = self.read_sat(from);
        self.store(to, value);
    }
    pub(super) fn mov_load_rn(&mut self, rn: usize, step: Step, to: Reg) {
        let value = self.load_rn(rn, step);
        self.write(to, value);
    }
    /// Reads the register before the address moves on: they can be the same.
    pub(super) fn mov_store_rn(&mut self, from: Reg, rn: usize, step: Step) {
        let value = self.read_sat(from);
        let address = self.rn_address(rn, step, EMOD);
        self.bus.data_write(address, value);
    }
    pub(super) fn mov_load_ar(&mut self, arrn: usize, arstep: usize, to: Reg) {
        let value = self.load_ar(arrn, arstep);
        self.write(to, value);
    }
    pub(super) fn mov_store_ar(&mut self, from: Reg, arrn: usize, arstep: usize) {
        let value = self.read(from);
        self.store_ar(arrn, arstep, value);
    }
    pub(super) fn mov_memsp(&mut self, to: Reg) {
        let value = self.bus.data_read(self.r.sp);
        self.write(to, value);
    }
    /// Changes the high word only.
    pub(super) fn mov_eu(&mut self, from: Mem, to: Acc) {
        let value = self.load(from);
        self.set_acc_flags(to, (self.acc(to) & !0xFFFF_FFFF) | ((value as u64) << 16)); // ?
    }
    pub(super) fn mov_reg_to_b(&mut self, from: Reg, to: Acc) {
        match from {
            Reg::P => self.set_acc_sat(to, self.product(0)),
            // Is there any difference from `mov_acc`?
            Reg::Acc(from) => self.mov_acc(from, to),
            _ => self.mov(from, Reg::Acc(to)),
        }
    }
    /// `to` is the number of a `Register` operand.
    pub(super) fn mov_reg_reg(&mut self, from: Reg, to_bits: u16) {
        let to = REGISTER[to_bits as usize & 31];
        match from {
            // The operand loses its usual meaning.
            Reg::P => self.set_acc_sat(Acc(to_bits as u8 & 1), self.product(0)),
            Reg::Pc => match to {
                Reg::Acc(to) => self.set_acc_sat(to, self.r.pc as u64),
                _ => self.write(to, self.r.pc as u16),
            },
            _ => self.mov(from, to),
        }
    }
    pub(super) fn mov_acc_prpage(&mut self, from: Acc) {
        self.r.prpage = self.acc(from) as u16 & 0xF; // ?
    }
    pub(super) fn mov_p0(&mut self, from: Acc) {
        let value = self.acc_sat(from);
        self.set_product(0, value as u32);
    }
    pub(super) fn mov_p1_to(&mut self, to: Acc) {
        self.set_acc_sat(to, self.product(1));
    }
    pub(super) fn clrp(&mut self, clear0: bool, clear1: bool) {
        if clear0 {
            self.set_product(0, 0);
        }
        if clear1 {
            self.set_product(1, 0);
        }
    }

    pub(super) fn movr_ar(&mut self, arrn: usize, arstep: usize, to: Acc) {
        let value = self.load_ar(arrn, arstep);
        self.round(extend_high(value), to);
    }
    /// 16-bit arithmetic: the carry comes from bit 16, but there is never an overflow. "Looks like a
    /// hardware bug to me", says Teakra.
    fn round16(&mut self, value: u16, to: Acc) {
        let (result, carry) = value.overflowing_add(0x8000);
        self.r.flags.carry0 = carry as u16;
        self.r.flags.overflow = 0;
        self.set_acc_sat(to, result as u64);
    }
    pub(super) fn movr_rn(&mut self, rn: usize, step: Step, to: Acc) {
        let value = self.load_rn(rn, step);
        self.round16(value, to);
    }
    pub(super) fn movr_reg(&mut self, from: Reg, to: Acc) {
        match from {
            Reg::Acc(from) => self.round(self.acc(from), to),
            Reg::P => self.pacr(0, to),
            _ => {
                let value = self.read(from);
                self.round16(value, to);
            }
        }
    }

    pub(super) fn load_ps(&mut self, value: u16) {
        self.r.modes.ps[0] = value;
    }
    pub(super) fn load_ps01(&mut self, value: u16) {
        self.r.modes.ps = [value & 3, value >> 2];
    }
    /// The operand is signed, but only 7 bits are kept.
    pub(super) fn load_stepi(&mut self, value: u16) {
        self.r.stepi = value & 0x7F;
    }
    pub(super) fn load_stepj(&mut self, value: u16) {
        self.r.stepj = value & 0x7F;
    }
    pub(super) fn load_page(&mut self, value: u16) {
        self.r.modes.page = value;
    }
    pub(super) fn load_modi(&mut self, value: u16) {
        self.r.modi = value;
    }
    pub(super) fn load_modj(&mut self, value: u16) {
        self.r.modj = value;
    }
    pub(super) fn load_movpd(&mut self, value: u16) {
        self.r.modes.pcmhi = value;
    }

    // Stack

    pub(super) fn push_imm(&mut self, value: u16) {
        self.push_word(value);
    }
    pub(super) fn push(&mut self, from: Reg) {
        let value = self.read_sat(from);
        self.push_word(value);
    }
    pub(super) fn push_ext(&mut self, from: Acc) {
        let value = self.acc_sat(from);
        self.push_word((value >> 32) as u16);
    }
    fn push_long(&mut self, value: u64) {
        self.push_word(value as u16);
        self.push_word(high_word(value));
    }
    pub(super) fn push_p(&mut self, unit: usize) {
        self.push_long(self.product(unit));
    }
    pub(super) fn pusha(&mut self, from: Acc) {
        let value = self.acc_sat(from);
        self.push_long(value);
    }
    pub(super) fn pop(&mut self, to: Reg) {
        // `sp` moves first, so that `pop sp` keeps the word from the stack.
        let value = self.pop_word();
        self.write(to, value);
    }
    pub(super) fn pop_ext(&mut self, to: Acc) {
        let ext = sign_extend(self.pop_word() as u64, 8);
        self.set_acc_flags(to, (self.acc(to) & 0xFFFF_FFFF) | (ext << 32));
    }
    fn pop_long(&mut self) -> u32 {
        let high = self.pop_word() as u32;
        (high << 16) | self.pop_word() as u32
    }
    pub(super) fn pop_p(&mut self, unit: usize) {
        let value = self.pop_long();
        self.set_product(unit, value);
    }
    pub(super) fn popa(&mut self, to: Acc) {
        let value = self.pop_long();
        self.set_acc_flags(to, value as i32 as u64);
    }

    // Program memory

    pub(super) fn movd(&mut self, from: usize, from_step: Step, to: usize, to_step: Step) {
        let from = self.rn_address(from, from_step, EMOD);
        let to = self.rn_address(to, to_step, EMOD) as u32 | ((self.r.modes.pcmhi as u32) << 16);
        let value = self.bus.data_read(from);
        self.bus.program_write(to, value);
    }
    pub(super) fn movp_low(&mut self, address: Acc, to: Reg) {
        let address = self.acc(address) as u16 as u32 | ((self.r.modes.pcmhi as u32) << 16);
        let value = self.bus.program_read(address);
        self.write(to, value);
    }
    pub(super) fn movp(&mut self, address: Acc, to: Reg) {
        let value = self.bus.program_read(self.acc(address) as u32 & 0x3_FFFF); // no saturation
        self.write(to, value);
    }
    pub(super) fn movp_rn(&mut self, from: usize, from_step: Step, to: usize, to_step: Step) {
        let from = self.rn_address(from, from_step, EMOD) as u32 | ((self.r.modes.pcmhi as u32) << 16);
        let to = self.rn_address(to, to_step, EMOD);
        let value = self.bus.program_read(from);
        self.bus.data_write(to, value);
    }

    // Moves of two words

    fn store_ar_long(&mut self, arrn: usize, arstep: usize, value: u64) {
        self.store_ar_pair(arrn, arstep, high_word(value), value as u16);
    }
    fn load_ar_long(&mut self, arrn: usize, arstep: usize) -> u32 {
        let [first, second] = self.ar_pair(arrn, arstep);
        let low = self.bus.data_read(second) as u32;
        ((self.bus.data_read(first) as u32) << 16) | low
    }
    /// The product without its shifter.
    pub(super) fn mov2_store(&mut self, unit: usize, arrn: usize, arstep: usize) {
        self.store_ar_long(arrn, arstep, self.r.p[unit] as u64);
    }
    pub(super) fn mov2s_store(&mut self, unit: usize, arrn: usize, arstep: usize) {
        self.store_ar_long(arrn, arstep, self.product(unit));
    }
    pub(super) fn mov2_load(&mut self, arrn: usize, arstep: usize, unit: usize) {
        let value = self.load_ar_long(arrn, arstep);
        self.set_product(unit, value);
    }
    pub(super) fn mova_store(&mut self, from: Acc, arrn: usize, arstep: usize) {
        let value = self.acc_sat(from);
        self.store_ar_long(arrn, arstep, value);
    }
    pub(super) fn mova_load(&mut self, arrn: usize, arstep: usize, to: Acc) {
        let value = self.load_ar_long(arrn, arstep);
        self.set_acc_sat(to, value as i32 as u64);
    }
    pub(super) fn mov2_axh_y0(&mut self, a: Acc, arrn: usize, arstep: usize) {
        self.store_ar_pair(arrn, arstep, high_word(self.acc_sat_quiet(a)), self.r.y[0]);
    }
    pub(super) fn mov2_abh(&mut self, a: Acc, b: Acc, arrn: usize, arstep: usize) {
        let (a, b) = (self.acc_sat_quiet(a), self.acc_sat_quiet(b));
        self.store_ar_pair(arrn, arstep, high_word(a), high_word(b));
    }
    /// High word to `i` and low word to `j`, or the other way round. The high word is written first.
    pub(super) fn mov2_store_arp(&mut self, a: Acc, arp: usize, stepi: usize, stepj: usize, low_to_i: bool) {
        let pair = self.pair(arp, stepi, stepj, EMOD, EMOD);
        let value = self.acc_sat_quiet(a);
        let (high, low) = if low_to_i { (pair.j, pair.i) } else { (pair.i, pair.j) };
        self.bus.data_write(high, high_word(value));
        self.bus.data_write(low, value as u16);
    }
    /// The same, but `i` is written first.
    fn store_arp(&mut self, a: Acc, arp: usize, stepi: usize, stepj: usize, low_to_i: bool) {
        let pair = self.pair(arp, stepi, stepj, EMOD, EMOD);
        let value = self.acc_sat_quiet(a);
        let (high, low) = (high_word(value), value as u16);
        let (to_i, to_j) = if low_to_i { (low, high) } else { (high, low) };
        self.bus.data_write(pair.i, to_i);
        self.bus.data_write(pair.j, to_j);
    }
    pub(super) fn mov2_load_arp(&mut self, arp: usize, stepi: usize, stepj: usize, to: Acc, low_from_i: bool) {
        let pair = self.pair(arp, stepi, stepj, EMOD, EMOD);
        let i = self.bus.data_read(pair.i);
        let j = self.bus.data_read(pair.j);
        let (high, low) = if low_from_i { (j, i) } else { (i, j) };
        self.set_acc(to, extend_high(high) | low as u64);
    }
    /// Stores the high word of `a` and loads another one. `round` goes to its low word.
    pub(super) fn exchange(&mut self, a: Acc, arp: usize, stepi: usize, stepj: usize, to_i: bool, round: u64) {
        let pair = self.pair(arp, stepi, stepj, EMOD, EMOD);
        let (to, from) = if to_i { (pair.i, pair.j) } else { (pair.j, pair.i) };
        self.bus.data_write(to, high_word(self.acc_sat_quiet(a)));
        let value = self.bus.data_read(from);
        self.set_acc(a, extend_high(value) | round);
    }
}

/// Registers and addresses of an `i`, `j` pair.
struct Pair {
    unit_i: usize,
    unit_j: usize,
    i: u16,
    j: u16,
}
