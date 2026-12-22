// SPDX-License-Identifier: GPL-3.0-or-later
// Translated from Teakra, Copyright (c) 2018 Weiyi Wang, MIT licence.
//! Unit `audio-teakra-cpu`: which instruction an opcode is, and its operands.
//!
//! A line of the table gives a number, the opcode with all operand bits clear, bits that do not matter,
//! `mask = value` pairs that belong to another instruction, and the method of [`Core`] that runs it.
//! Operands are `at(kind, lowest bit)`, `reg(kind, lowest bit)` for an accumulator used as a [`Reg`],
//! `ex(kind)` for the word after the opcode, and `val(constant)`.

use super::interpreter::{ADD, AlbOp, AlmOp, Cond, Core, DMOD, EMOD, Mem, MinMax, ModaOp, MulOp, PA, PP, SUB, SX, SY};
use super::interpreter::{Step, SumBase, UX, UY, sum};
use super::registers::{Acc, Reg, sign_extend16};
use crate::teak_bus::TeakBus;
use std::sync::LazyLock;

/// A kind of operand.
trait Field {
    const BITS: u32;
    type Value;
    fn value(bits: u16) -> Self::Value;
}

macro_rules! fields {
    ($($kind:ident: $bits:literal => $value:ty, |$raw:ident| $body:expr;)+) => {$(
        struct $kind;
        impl Field for $kind {
            const BITS: u32 = $bits;
            type Value = $value;
            #[inline(always)]
            fn value($raw: u16) -> $value {
                $body
            }
        }
    )+};
}

/// In the order of the 5-bit `Register` operand.
pub(super) const REGISTER: [Reg; 32] = [
    Reg::R(0),
    Reg::R(1),
    Reg::R(2),
    Reg::R(3),
    Reg::R(4),
    Reg::R(5),
    Reg::R(7),
    Reg::Y(0),
    Reg::St0,
    Reg::St1,
    Reg::St2,
    Reg::P,
    Reg::Pc,
    Reg::Sp,
    Reg::Cfgi,
    Reg::Cfgj,
    Reg::High(Acc::B0),
    Reg::High(Acc::B1),
    Reg::Low(Acc::B0),
    Reg::Low(Acc::B1),
    Reg::Ext(0),
    Reg::Ext(1),
    Reg::Ext(2),
    Reg::Ext(3),
    Reg::Acc(Acc::A0),
    Reg::Acc(Acc::A1),
    Reg::Low(Acc::A0),
    Reg::Low(Acc::A1),
    Reg::High(Acc::A0),
    Reg::High(Acc::A1),
    Reg::Lc,
    Reg::Sv,
];

const AR_ARP_STT_MOD: [Reg; 16] = [
    Reg::Ar(0),
    Reg::Ar(1),
    Reg::Arp(0),
    Reg::Arp(1),
    Reg::Arp(2),
    Reg::Arp(3),
    Reg::Undefined,
    Reg::Undefined,
    Reg::Stt0,
    Reg::Stt1,
    Reg::Stt2,
    Reg::Undefined,
    Reg::Mod0,
    Reg::Mod1,
    Reg::Mod2,
    Reg::Mod3,
];

const ALM: [AlmOp; 16] = [
    AlmOp::Or,
    AlmOp::And,
    AlmOp::Xor,
    AlmOp::Add,
    AlmOp::Tst0,
    AlmOp::Tst1,
    AlmOp::Cmp,
    AlmOp::Sub,
    AlmOp::Msu,
    AlmOp::Addh,
    AlmOp::Addl,
    AlmOp::Subh,
    AlmOp::Subl,
    AlmOp::Sqr,
    AlmOp::Sqra,
    AlmOp::Cmpu,
];

const ALB: [AlbOp; 8] =
    [AlbOp::Set, AlbOp::Rst, AlbOp::Chng, AlbOp::Addv, AlbOp::Tst0, AlbOp::Tst1, AlbOp::Cmpv, AlbOp::Subv];

const MUL3: [MulOp; 8] =
    [MulOp::Mpy, MulOp::Mpysu, MulOp::Mac, MulOp::Macus, MulOp::Maa, MulOp::Macuu, MulOp::Macsu, MulOp::Maasu];

const MODA4: [ModaOp; 16] = [
    ModaOp::Shr,
    ModaOp::Shr4,
    ModaOp::Shl,
    ModaOp::Shl4,
    ModaOp::Ror,
    ModaOp::Rol,
    ModaOp::Clr,
    ModaOp::Clr, // Excluded by the table.
    ModaOp::Not,
    ModaOp::Neg,
    ModaOp::Rnd,
    ModaOp::Pacr,
    ModaOp::Clrr,
    ModaOp::Inc,
    ModaOp::Dec,
    ModaOp::Copy,
];

const COND: [Cond; 16] = [
    Cond::True,
    Cond::Eq,
    Cond::Neq,
    Cond::Gt,
    Cond::Ge,
    Cond::Lt,
    Cond::Le,
    Cond::Nn,
    Cond::C,
    Cond::V,
    Cond::E,
    Cond::L,
    Cond::Nr,
    Cond::Niu0,
    Cond::Iu0,
    Cond::Iu1,
];

/// The `a` pair comes after the `b` pair in operands that name all four.
fn ab(bits: u16) -> Acc {
    Acc((bits as u8 & 3) ^ 2)
}

fields! {
    Ax: 1 => Acc, |b| Acc(b as u8 & 1);
    Bx: 1 => Acc, |b| Acc(2 | (b as u8 & 1));
    Ab: 2 => Acc, |b| ab(b);
    Axl: 1 => Reg, |b| Reg::Low(Ax::value(b));
    Axh: 1 => Reg, |b| Reg::High(Ax::value(b));
    Abl: 2 => Reg, |b| Reg::Low(ab(b));
    Ablh: 3 => Reg, |b| if b & 1 == 0 { Reg::Low(ab(b >> 1)) } else { Reg::High(ab(b >> 1)) };
    Px: 1 => usize, |b| b as usize;

    Register: 5 => Reg, |b| REGISTER[b as usize & 31];
    RegisterBits: 5 => u16, |b| b;
    RnOld: 3 => Reg, |b| REGISTER[b as usize & 7];
    ArArpSttMod: 4 => Reg, |b| AR_ARP_STT_MOD[b as usize & 15];
    ArArp: 3 => Reg, |b| AR_ARP_STT_MOD[b as usize & 7];
    SttMod: 3 => Reg, |b| AR_ARP_STT_MOD[8 + (b as usize & 7)];

    Rn: 3 => usize, |b| b as usize;
    R45: 1 => usize, |b| b as usize + 4;
    R0123: 2 => usize, |b| b as usize;
    StepZIDS: 2 => Step, |b| Step::from_bits(b);
    Ar: 1 => usize, |b| b as usize;
    Arp: 2 => usize, |b| b as usize;
    ArRn1: 1 => usize, |b| b as usize;
    ArRn2: 2 => usize, |b| b as usize;
    ArStep1: 1 => usize, |b| b as usize;
    ArStep1Alt: 1 => usize, |b| b as usize + 2;
    ArStep2: 2 => usize, |b| b as usize;
    ArpRn1: 1 => usize, |b| b as usize;
    ArpRn2: 2 => usize, |b| b as usize;
    ArpStep1: 1 => usize, |b| b as usize;
    ArpStep2: 2 => usize, |b| b as usize;

    Imm2: 2 => u16, |b| b;
    Imm4: 4 => u16, |b| b;
    Imm5: 5 => u16, |b| b;
    Imm5s: 5 => u16, |b| sign_extend16(b, 5);
    Imm6s: 6 => u16, |b| sign_extend16(b, 6);
    Imm7s: 7 => u16, |b| sign_extend16(b, 7);
    Imm8: 8 => u16, |b| b;
    Imm8s: 8 => u16, |b| sign_extend16(b, 8);
    Imm9: 9 => u16, |b| b;
    Imm16: 16 => u16, |b| b;
    MemImm8: 8 => Mem, |b| Mem::Page(b);
    MemImm16: 16 => Mem, |b| Mem::Absolute(b);
    MemR7Imm7s: 7 => Mem, |b| Mem::R7(sign_extend16(b, 7));
    MemR7Imm16: 16 => Mem, |b| Mem::R7(b);
    RelAddr7: 7 => u16, |b| sign_extend16(b, 7);
    Address16: 16 => u16, |b| b;
    Address18_16: 16 => u16, |b| b;
    Address18_2: 2 => u16, |b| b;

    Alm: 4 => AlmOp, |b| ALM[b as usize & 15];
    Alu: 3 => AlmOp, |b| ALM[b as usize & 7];
    Alb: 3 => AlbOp, |b| ALB[b as usize & 7];
    Mul3: 3 => MulOp, |b| MUL3[b as usize & 7];
    // Mpy, Mac, Maa, Macsu.
    Mul2: 2 => MulOp, |b| MUL3[(b as usize * 2) & 7];
    Moda4: 4 => ModaOp, |b| MODA4[b as usize & 15];
    Moda3: 3 => ModaOp, |b| if b & 7 == 7 { ModaOp::Clrr } else { MODA4[b as usize & 7] };
    Cond4: 4 => Cond, |b| COND[b as usize & 15];
    // Greater instead of greater or equal.
    CbsCond: 1 => bool, |b| b != 0;
    BankFlags: 6 => u16, |b| b;
    SwapType: 4 => u16, |b| b;
}

/// The bits of an operand in the opcode.
const fn mask(bits: u32, position: u32) -> u16 {
    (((1u32 << bits) - 1) << position) as u16
}

struct Pattern {
    expected: u16,
    /// Bits of operands, and bits that do not matter.
    variable: u16,
    has_expansion: bool,
    exceptions: &'static [(u16, u16)],
}

impl Pattern {
    /// Fails to compile if operands overlap.
    const fn new(expected: u16, fields: &[u16], has_expansion: bool, exceptions: &'static [(u16, u16)]) -> Self {
        let mut variable = 0;
        let mut i = 0;
        while i < fields.len() {
            assert!(fields[i] & (variable | expected) == 0);
            variable |= fields[i];
            i += 1;
        }
        Self { expected, variable, has_expansion, exceptions }
    }
}

macro_rules! operand {
    (@mask at($kind:ident, $pos:literal)) => { mask(<$kind as Field>::BITS, $pos) };
    (@mask reg($kind:ident, $pos:literal)) => { mask(<$kind as Field>::BITS, $pos) };
    (@mask $form:ident($($arg:tt)*)) => { 0 };
    (@expands ex($kind:ident)) => { true };
    (@expands $form:ident($($arg:tt)*)) => { false };
    (@value $op:ident $exp:ident at($kind:ident, $pos:literal)) => {
        $kind::value(($op & mask($kind::BITS, $pos)) >> $pos)
    };
    (@value $op:ident $exp:ident reg($kind:ident, $pos:literal)) => {
        Reg::Acc(operand!(@value $op $exp at($kind, $pos)))
    };
    (@value $op:ident $exp:ident ex($kind:ident)) => { $kind::value($exp) };
    (@value $op:ident $exp:ident val($value:expr)) => { $value };
}

macro_rules! instructions {
    ($($id:literal: $expected:literal $(unused $unused:literal)? $(except $($m:literal = $v:literal),+)?
        => $method:ident($($form:ident $arg:tt),*);)+) => {
        static PATTERNS: &[Pattern] = &[$(const { Pattern::new(
            $expected,
            &[$($unused,)? $(operand!(@mask $form $arg)),*],
            false $(|| operand!(@expands $form $arg))*,
            &[$($(($m, $v)),+)?],
        ) }),+];

        impl<B: TeakBus> Core<'_, B> {
            /// Runs the instruction that [`decode_table`] gave for `op`.
            #[inline]
            pub(super) fn execute(&mut self, entry: Entry, op: u16, exp: u16) {
                match entry.0 & Entry::ID {
                    $($id => self.$method($(operand!(@value op exp $form $arg)),*),)+
                    _ => self.undefined(op),
                }
            }
        }
    };
}

/// Number of the instruction, and whether a second word follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry(u16);

impl Entry {
    const ID: u16 = 0x7FFF;
    const EXPANDS: u16 = 0x8000;
    const UNDEFINED: Self = Self(Self::ID);

    #[inline(always)]
    pub fn has_expansion(self) -> bool {
        self.0 & Self::EXPANDS != 0
    }
    #[cfg(test)]
    pub fn id(self) -> Option<usize> {
        (self != Self::UNDEFINED).then_some((self.0 & Self::ID) as usize)
    }
}

pub(super) type DecodeTable = [Entry; 0x10000];

/// An entry for each opcode.
pub(super) fn decode_table() -> &'static DecodeTable {
    static TABLE: LazyLock<Box<DecodeTable>> = LazyLock::new(|| {
        let mut table: Box<DecodeTable> = vec![Entry::UNDEFINED; 0x10000].into_boxed_slice().try_into().unwrap();
        for (id, pattern) in PATTERNS.iter().enumerate() {
            let entry = Entry(id as u16 | if pattern.has_expansion { Entry::EXPANDS } else { 0 });
            // All subsets of the variable bits.
            let mut bits = pattern.variable;
            loop {
                let op = pattern.expected | bits;
                if !pattern.exceptions.iter().any(|(mask, value)| op & mask == *value) {
                    assert_eq!(table[op as usize], Entry::UNDEFINED, "two instructions for {op:04x}");
                    table[op as usize] = entry;
                }
                if bits == 0 {
                    break;
                }
                bits = (bits - 1) & pattern.variable;
            }
        }
        table
    });
    &TABLE
}

instructions! {
    // Misc
    0: 0x0000 => nop();
    1: 0x94C0 => norm(at(Ax, 8), at(Rn, 0), at(StepZIDS, 3));
    2: 0x4980 => swap(at(SwapType, 0));
    3: 0x0020 => unsupported();

    // ALM normal
    4: 0xA000 => alm_mem(at(Alm, 9), at(MemImm8, 0), at(Ax, 8));
    5: 0x8080 => alm_rn(at(Alm, 9), at(Rn, 0), at(StepZIDS, 3), at(Ax, 8));
    6: 0x80A0 => alm_reg(at(Alm, 9), at(Register, 0), at(Ax, 8));

    // ALM r6
    7: 0xD388 => alm_reg(val(AlmOp::Or), val(Reg::R(6)), at(Ax, 4));
    8: 0xD389 => alm_reg(val(AlmOp::And), val(Reg::R(6)), at(Ax, 4));
    9: 0xD38A => alm_reg(val(AlmOp::Xor), val(Reg::R(6)), at(Ax, 4));
    10: 0xD38B => alm_reg(val(AlmOp::Add), val(Reg::R(6)), at(Ax, 4));
    11: 0xD38C => alm_reg(val(AlmOp::Tst0), val(Reg::R(6)), at(Ax, 4));
    12: 0xD38D => alm_reg(val(AlmOp::Tst1), val(Reg::R(6)), at(Ax, 4));
    13: 0xD38E => alm_reg(val(AlmOp::Cmp), val(Reg::R(6)), at(Ax, 4));
    14: 0xD38F => alm_reg(val(AlmOp::Sub), val(Reg::R(6)), at(Ax, 4));
    15: 0x9462 => alm_reg(val(AlmOp::Msu), val(Reg::R(6)), at(Ax, 0));
    16: 0x9464 => alm_reg(val(AlmOp::Addh), val(Reg::R(6)), at(Ax, 0));
    17: 0x9466 => alm_reg(val(AlmOp::Addl), val(Reg::R(6)), at(Ax, 0));
    18: 0x5E23 => alm_reg(val(AlmOp::Subh), val(Reg::R(6)), at(Ax, 8));
    19: 0x5E22 => alm_reg(val(AlmOp::Subl), val(Reg::R(6)), at(Ax, 8));
    20: 0x5F41 => alm_reg(val(AlmOp::Sqr), val(Reg::R(6)), val(Acc::A0));
    21: 0x9062 unused 0x0001 => alm_reg(val(AlmOp::Sqra), val(Reg::R(6)), at(Ax, 8));
    22: 0x8A63 => alm_reg(val(AlmOp::Cmpu), val(Reg::R(6)), at(Ax, 3));

    // ALU normal
    23: 0xD4F8 except 0x0007 = 0x0004, 0x0007 = 0x0005 => alm_mem(at(Alu, 0), ex(MemImm16), at(Ax, 8));
    24: 0xD4D8 except 0x0007 = 0x0004, 0x0007 = 0x0005 => alm_mem(at(Alu, 0), ex(MemR7Imm16), at(Ax, 8));
    25: 0x80C0 except 0x0E00 = 0x0800, 0x0E00 = 0x0A00 => alm_imm(at(Alu, 9), ex(Imm16), at(Ax, 8));
    26: 0xC000 except 0x0E00 = 0x0800, 0x0E00 = 0x0A00 => alu_imm8(at(Alu, 9), at(Imm8, 0), at(Ax, 8));
    27: 0x4000 except 0x0E00 = 0x0800, 0x0E00 = 0x0A00 => alm_mem(at(Alu, 9), at(MemR7Imm7s, 0), at(Ax, 8));

    // OR Extra
    28: 0xD291 => or(at(Ab, 10), at(Ax, 6), at(Ax, 5));
    29: 0xD4A4 => or(at(Ax, 8), at(Bx, 1), at(Ax, 0));
    30: 0xD3C4 => or(at(Bx, 10), at(Bx, 1), at(Ax, 0));

    // ALB normal
    31: 0xE100 => alb_mem(at(Alb, 9), ex(Imm16), at(MemImm8, 0));
    32: 0x80E0 => alb_rn(at(Alb, 9), ex(Imm16), at(Rn, 0), at(StepZIDS, 3));
    33: 0x81E0 => alb_reg(at(Alb, 9), ex(Imm16), at(Register, 0));
    34: 0x47B8 => alb_reg(at(Alb, 0), ex(Imm16), val(Reg::R(6)));

    // ALB SttMod
    35: 0x43C8 => alb_reg(val(AlbOp::Set), ex(Imm16), at(SttMod, 0));
    36: 0x4388 => alb_reg(val(AlbOp::Rst), ex(Imm16), at(SttMod, 0));
    37: 0x0038 => alb_reg(val(AlbOp::Chng), ex(Imm16), at(SttMod, 0));
    38: 0x9470 => alb_reg(val(AlbOp::Tst0), ex(Imm16), at(SttMod, 0));
    39: 0x9478 => alb_reg(val(AlbOp::Tst1), ex(Imm16), at(SttMod, 0));

    // Add extra
    40: 0xD2DA => add(at(Ab, 10), at(Bx, 0));
    41: 0x5DF0 => add(at(Bx, 1), at(Ax, 0));
    42: 0xD782 => add_p(val(1), at(Ax, 0));
    43: 0x5DF8 => add_p(at(Px, 1), at(Bx, 0));

    // Sub extra
    44: 0x8A61 => sub(at(Ab, 3), at(Bx, 8));
    45: 0x8861 => sub(at(Bx, 4), at(Ax, 3));
    46: 0xD4B9 => sub_p(val(1), at(Ax, 8));
    47: 0x8FD0 => sub_p(at(Px, 1), at(Bx, 0));

    // addsub p0 p1
    48: 0x5DC0 => app(at(Ab, 2), val(sum(SumBase::Zero, ADD, PP, ADD, PP)));
    49: 0x5DC1 => app(at(Ab, 2), val(sum(SumBase::Zero, ADD, PP, ADD, PA)));
    50: 0x4590 => app(at(Ab, 2), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    51: 0x4592 => app(at(Ab, 2), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    52: 0x4593 => app(at(Ab, 2), val(sum(SumBase::Acc, ADD, PA, ADD, PA)));
    53: 0x5DC2 => app(at(Ab, 2), val(sum(SumBase::Zero, ADD, PP, SUB, PP)));
    54: 0x5DC3 => app(at(Ab, 2), val(sum(SumBase::Zero, ADD, PP, SUB, PA)));
    55: 0x80C6 => app(at(Ab, 10), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    56: 0x82C6 => app(at(Ab, 10), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    57: 0x83C6 => app(at(Ab, 10), val(sum(SumBase::Acc, SUB, PA, SUB, PA)));
    58: 0x906C => app(at(Ab, 0), val(sum(SumBase::Acc, ADD, PP, SUB, PP)));
    59: 0x49C2 => app(at(Ab, 4), val(sum(SumBase::Acc, SUB, PP, ADD, PP)));
    60: 0x916C => app(at(Ab, 0), val(sum(SumBase::Acc, ADD, PP, SUB, PA)));
    61: 0x49C3 => app(at(Ab, 4), val(sum(SumBase::Acc, SUB, PP, ADD, PA)));

    // add||sub
    62: 0x6F80 => add_sub_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 3), val(ADD), val(ADD));
    63: 0x6FA0 => add_sub_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 3), val(ADD), val(SUB));
    64: 0x6FC0 => add_sub_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 3), val(SUB), val(ADD));
    65: 0x6FE0 => add_sub_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 3), val(SUB), val(SUB));

    // add||sub sv
    66: 0x5DB0 => add_sub_sv(at(ArRn1, 1), at(ArStep1, 0), at(Ab, 2), val(ADD));
    67: 0x5DE0 => add_sub_sv(at(ArRn1, 1), at(ArStep1, 0), at(Ab, 2), val(SUB));

    // add||sub||mov sv
    68: 0x8064 => sub_add_sv_load(at(ArpRn1, 8), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 3), val(false));
    69: 0x5D80 => sub_add_sv_load(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 3), val(true));
    70: 0x9070 => add_sub_sv_store(at(ArpRn1, 8), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 2), val(false));
    71: 0x5E30 => add_sub_sv_store(at(ArpRn1, 8), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 2), val(true));

    // Mul
    72: 0x8000 => mul_imm(at(Mul3, 8), at(Rn, 0), at(StepZIDS, 3), ex(Imm16), at(Ax, 11));
    73: 0x8020 => mul_y0_rn(at(Mul3, 8), at(Rn, 0), at(StepZIDS, 3), at(Ax, 11));
    74: 0x8040 => mul_y0_reg(at(Mul3, 8), at(Register, 0), at(Ax, 11));
    75: 0xD000 => mul_mem_mem(at(Mul3, 8), at(R45, 2), at(StepZIDS, 5), at(R0123, 0), at(StepZIDS, 3), at(Ax, 11));
    76: 0x5EA0 => mul_y0_reg(at(Mul3, 1), val(Reg::R(6)), at(Ax, 0));
    77: 0xE000 => mul_y0_mem(at(Mul2, 9), at(MemImm8, 0), at(Ax, 11));

    // Mul Extra
    78: 0x0800 => mpyi(at(Imm8s, 0));
    79: 0xD080 => msu(at(R45, 2), at(StepZIDS, 5), at(R0123, 0), at(StepZIDS, 3), at(Ax, 8));
    80: 0x90C0 => msu_imm(at(Rn, 0), at(StepZIDS, 3), ex(Imm16), at(Ax, 8));
    81: 0x8264 => msusu(at(ArRn2, 3), at(ArStep2, 0), at(Ax, 8));
    82: 0x4D84 unused 0x0001 => mac_x1to0(at(Ax, 1));
    83: 0x5E28 => mac1(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(Ax, 8));

    // MODA
    84: 0x6700 except 0x00F0 = 0x0070 => moda(at(Moda4, 4), at(Ax, 12), at(Cond4, 0));
    85: 0x6F00 => moda(at(Moda3, 4), at(Bx, 12), at(Cond4, 0));
    86: 0xD7C2 => pacr(val(1), at(Ax, 0));
    87: 0x8ED0 => clr(at(Ab, 2), at(Ab, 0), val(0));
    88: 0x8DD0 => clr(at(Ab, 2), at(Ab, 0), val(0x8000));

    // Block repeat
    89: 0x5C00 => bkrep_imm(at(Imm8, 0), ex(Address16));
    90: 0x5D00 => bkrep_reg(at(Register, 0), ex(Address18_16), at(Address18_2, 5));
    91: 0x8FDC => bkrep_reg(val(Reg::R(6)), ex(Address18_16), at(Address18_2, 0));
    92: 0xDA9C => bkreprst(at(ArRn2, 0));
    93: 0x5F48 unused 0x0003 => bkreprst_sp();
    94: 0xDADC unused 0x0400 => bkrepsto(at(ArRn2, 0));
    95: 0x9468 unused 0x0007 => bkrepsto_sp();

    // Bank
    96: 0x4B80 => banke(at(BankFlags, 0));
    97: 0x8CDF => bankr_all();
    98: 0x8CDC => bankr_ar(at(Ar, 0));
    99: 0x8CD0 => bankr_ar_arp(at(Ar, 2), at(Arp, 0));
    100: 0x8CD8 => bankr_arp(at(Arp, 0));

    // Bitrev
    101: 0x5EB8 => bitrev(at(Rn, 0));
    102: 0xD7E8 => bitrev_br(at(Rn, 0), val(0));
    103: 0xD7E0 => bitrev_br(at(Rn, 0), val(1));

    // Branching
    104: 0x4180 => br(ex(Address18_16), at(Address18_2, 4), at(Cond4, 0));
    105: 0x5000 => brr(at(RelAddr7, 4), at(Cond4, 0));

    // Break
    106: 0xD3C0 => break_loop();

    // Call
    107: 0x41C0 => call(ex(Address18_16), at(Address18_2, 4), at(Cond4, 0));
    108: 0xD480 => calla(at(Ax, 8), val(0xFFFF));
    109: 0xD381 => calla(at(Ax, 4), val(0x3FFFF));
    110: 0x1000 => callr(at(RelAddr7, 4), at(Cond4, 0));

    // Context
    111: 0xD380 => context_store();
    112: 0xD390 => context_restore();

    // Return
    113: 0x4580 => ret(at(Cond4, 0));
    114: 0xD780 => unsupported();
    115: 0x45C0 => reti(at(Cond4, 0));
    116: 0x45D0 => retic(at(Cond4, 0));
    117: 0xD7C0 => unsupported();
    118: 0xD3C3 => unsupported();
    119: 0x0900 => rets(at(Imm8, 0));

    // Load
    120: 0x4D80 => load_ps(at(Imm2, 0));
    121: 0xDB80 => load_stepi(at(Imm7s, 0));
    122: 0xDF80 => load_stepj(at(Imm7s, 0));
    123: 0x0400 => load_page(at(Imm8, 0));
    124: 0x0200 => load_modi(at(Imm9, 0));
    125: 0x0A00 => load_modj(at(Imm9, 0));
    126: 0xD7D8 unused 0x0001 => load_movpd(at(Imm2, 1));
    127: 0x0010 => load_ps01(at(Imm4, 0));

    // Push
    128: 0x5F40 => push_imm(ex(Imm16));
    129: 0x5E40 => push(at(Register, 0));
    130: 0xD7C8 unused 0x0001 => push_ext(at(Ab, 1));
    131: 0xD3D0 => push(at(ArArpSttMod, 0));
    132: 0xD7FC unused 0x0003 => push(val(Reg::Prpage));
    133: 0xD78C unused 0x0001 => push_p(at(Px, 1));
    134: 0xD4D7 unused 0x0020 => push(val(Reg::R(6)));
    135: 0xD7F8 unused 0x0003 => push(val(Reg::Repc));
    136: 0xD4D4 unused 0x0020 => push(val(Reg::X(0)));
    137: 0xD4D5 unused 0x0020 => push(val(Reg::X(1)));
    138: 0xD4D6 unused 0x0020 => push(val(Reg::Y(1)));
    139: 0x4384 unused 0x0003 => pusha(at(Ax, 6));
    140: 0xD788 unused 0x0001 => pusha(at(Bx, 1));

    // Pop
    141: 0x5E60 => pop(at(Register, 0));
    142: 0x47B4 => pop_ext(at(Ab, 0));
    143: 0x80C7 => pop(at(ArArpSttMod, 8));
    144: 0x0006 unused 0x0001 => pop(reg(Bx, 5));
    145: 0xD7F4 unused 0x0003 => pop(val(Reg::Prpage));
    146: 0xD496 => pop_p(at(Px, 0));
    147: 0x0024 unused 0x0001 => pop(val(Reg::R(6)));
    148: 0xD7F0 unused 0x0003 => pop(val(Reg::Repc));
    149: 0xD494 => pop(val(Reg::X(0)));
    150: 0xD495 => pop(val(Reg::X(1)));
    151: 0x0004 unused 0x0001 => pop(val(Reg::Y(1)));
    152: 0x47B0 => popa(at(Ab, 0));

    // Repeat
    153: 0x0C00 => rep_imm(at(Imm8, 0));
    154: 0x0D00 => rep_reg(at(Register, 0));
    155: 0x0002 unused 0x0001 => rep_reg(val(Reg::R(6)));

    // Shift
    156: 0xD280 => shfc(at(Ab, 10), at(Ab, 5), at(Cond4, 0));
    157: 0x9240 => shfi(at(Ab, 10), at(Ab, 7), at(Imm6s, 0));

    // TSTB
    158: 0x80C1 => tst4b(at(ArRn2, 10), at(ArStep2, 8));
    159: 0x4780 => tst4b_shift(at(ArRn2, 2), at(ArStep2, 0), at(Ax, 4));
    160: 0xF000 => tstb_mem(at(MemImm8, 0), at(Imm4, 8));
    161: 0x9020 => tstb_rn(at(Rn, 0), at(StepZIDS, 3), at(Imm4, 8));
    162: 0x9000 except 0x001F = 0x0018 => tstb_reg(at(Register, 0), at(Imm4, 8));
    163: 0x9018 => tstb_reg(val(Reg::R(6)), at(Imm4, 8));
    164: 0x0028 => tstb_reg(at(SttMod, 0), ex(Imm16));

    // AND Extra
    165: 0x6770 => and(at(Ab, 2), at(Ab, 0), at(Ax, 12));

    // Interrupt
    166: 0x43C0 => dint();
    167: 0x4380 => eint();

    // EXP
    168: 0x9460 => exp_reg(reg(Bx, 0));
    169: 0x9060 => exp_reg_to(reg(Bx, 0), at(Ax, 8));
    170: 0x9C40 => exp_rn(at(Rn, 0), at(StepZIDS, 3));
    171: 0x9840 => exp_rn_to(at(Rn, 0), at(StepZIDS, 3), at(Ax, 8));
    172: 0x9440 => exp_reg(at(Register, 0));
    173: 0x9040 => exp_reg_to(at(Register, 0), at(Ax, 8));
    174: 0xD7C1 => exp_reg(val(Reg::R(6)));
    175: 0xD382 => exp_reg_to(val(Reg::R(6)), at(Ax, 4));

    // MODR
    176: 0x0080 => modr(at(Rn, 0), at(StepZIDS, 3), val(EMOD));
    177: 0x00A0 => modr(at(Rn, 0), at(StepZIDS, 3), val(DMOD));
    178: 0x4990 => modr(at(Rn, 0), val(Step::Increase2Mode1), val(EMOD));
    179: 0x4998 => modr(at(Rn, 0), val(Step::Increase2Mode1), val(DMOD));
    180: 0x5DA0 => modr(at(Rn, 0), val(Step::Decrease2Mode1), val(EMOD));
    181: 0x5DA8 => modr(at(Rn, 0), val(Step::Decrease2Mode1), val(DMOD));
    182: 0xD294 => modr_arp(at(ArpRn2, 10), at(ArpStep2, 0), at(ArpStep2, 5), val(EMOD), val(EMOD));
    183: 0x0D80 => modr_arp(at(ArpRn2, 5), at(ArpStep2, 1), at(ArpStep2, 3), val(EMOD), val(DMOD));
    184: 0x8464 => modr_arp(at(ArpRn2, 8), at(ArpStep2, 0), at(ArpStep2, 3), val(DMOD), val(EMOD));
    185: 0x0D81 => modr_arp(at(ArpRn2, 5), at(ArpStep2, 1), at(ArpStep2, 3), val(DMOD), val(DMOD));

    // MOV
    186: 0xD290 => mov_acc(at(Ab, 10), at(Ab, 5));
    187: 0xD298 unused 0x0C00 => unsupported();
    188: 0xD2D8 => mov(at(Abl, 10), val(Reg::X(0)));
    189: 0xD394 => mov(at(Abl, 0), val(Reg::X(1)));
    190: 0xD384 => mov(at(Abl, 0), val(Reg::Y(1)));
    191: 0x3000 => mov_store(at(Ablh, 9), at(MemImm8, 0));
    192: 0xD4BC => mov_store(at(Axl, 8), ex(MemImm16));
    193: 0xD49C => mov_store(at(Axl, 8), ex(MemR7Imm16));
    194: 0xDC80 => mov_store(at(Axl, 8), at(MemR7Imm7s, 0));
    195: 0xD4B8 => mov_load(ex(MemImm16), reg(Ax, 8));
    196: 0x6100 => mov_load(at(MemImm8, 0), reg(Ab, 11));
    197: 0x6200 => mov_load(at(MemImm8, 0), at(Ablh, 10));
    198: 0x6500 => mov_eu(at(MemImm8, 0), at(Ax, 12));
    199: 0x6000 => mov_load(at(MemImm8, 0), at(RnOld, 10));
    200: 0x6D00 => mov_load(at(MemImm8, 0), val(Reg::Sv));
    201: 0xD491 unused 0x0060 => unsupported();
    202: 0xD492 => mov(val(Reg::Icr), reg(Ab, 5));
    203: 0x5E20 => mov_imm(ex(Imm16), reg(Bx, 8));
    204: 0x5E00 => mov_imm(ex(Imm16), at(Register, 0));
    205: 0x4F80 => mov_icr_imm5(at(Imm5, 0));
    206: 0x2500 => mov_imm(at(Imm8s, 0), at(Axh, 12));
    207: 0x2900 => mov_imm(at(Imm8s, 0), val(Reg::Ext(0)));
    208: 0x2D00 => mov_imm(at(Imm8s, 0), val(Reg::Ext(1)));
    209: 0x3900 => mov_imm(at(Imm8s, 0), val(Reg::Ext(2)));
    210: 0x3D00 => mov_imm(at(Imm8s, 0), val(Reg::Ext(3)));
    211: 0x2300 => mov_imm(at(Imm8s, 0), at(RnOld, 10));
    212: 0x0500 => mov_imm(at(Imm8s, 0), val(Reg::Sv));
    213: 0x2100 => mov_imm(at(Imm8, 0), at(Axl, 12));
    214: 0xD498 => mov_load(ex(MemR7Imm16), reg(Ax, 8));
    215: 0xD880 => mov_load(at(MemR7Imm7s, 0), reg(Ax, 8));
    216: 0x98C0 => mov_load_rn(at(Rn, 0), at(StepZIDS, 3), reg(Bx, 8));
    217: 0x1C00 => mov_load_rn(at(Rn, 0), at(StepZIDS, 3), at(Register, 5));
    218: 0x47E0 => mov_memsp(at(Register, 0));
    219: 0x47C0 => mov(val(Reg::Mixp), at(Register, 0));
    220: 0x2000 => mov_store(at(RnOld, 9), at(MemImm8, 0));
    221: 0x4FC0 => mov(at(Register, 0), val(Reg::Icr));
    222: 0x5E80 => mov(at(Register, 0), val(Reg::Mixp));
    223: 0x1800 except 0x03E0 = 0x0300, 0x03E0 = 0x0320 => mov_store_rn(at(Register, 5), at(Rn, 0), at(StepZIDS, 3));
    224: 0x5EC0 => mov_reg_to_b(at(Register, 0), at(Bx, 5));
    225: 0x5800 except 0x001F = 0x0018, 0x001F = 0x0019 => mov_reg_reg(at(Register, 0), at(RegisterBits, 5));
    226: 0xD490 => mov(val(Reg::Repc), reg(Ab, 5));
    227: 0x7D00 => mov_store(val(Reg::Sv), at(MemImm8, 0));
    228: 0xD493 => mov(val(Reg::X(0)), reg(Ab, 5));
    229: 0x49C1 => mov(val(Reg::X(1)), reg(Ab, 4));
    230: 0xD299 => mov(val(Reg::Y(1)), reg(Ab, 10));

    // MOV load
    231: 0x0008 => mov_imm(ex(Imm16), at(ArArp, 0));
    232: 0x0023 => mov_imm(ex(Imm16), val(Reg::R(6)));
    233: 0x0001 => mov_imm(ex(Imm16), val(Reg::Repc));
    234: 0x8971 => mov_imm(ex(Imm16), val(Reg::Stepi0));
    235: 0x8979 => mov_imm(ex(Imm16), val(Reg::Stepj0));
    236: 0x0030 => mov_imm(ex(Imm16), at(SttMod, 0));
    237: 0x5DD0 => mov_imm(at(Imm4, 0), val(Reg::Prpage));

    // MOV p/d
    238: 0x5F80 => movd(at(R0123, 0), at(StepZIDS, 3), at(R45, 2), at(StepZIDS, 5));
    239: 0x0040 => movp_low(at(Ax, 5), at(Register, 0));
    240: 0x0D40 => movp(at(Ax, 5), at(Register, 0));
    241: 0x0600 => movp_rn(at(Rn, 0), at(StepZIDS, 3), at(R0123, 5), at(StepZIDS, 7));
    242: 0xD499 => movpdw(at(Ax, 8));

    // MOV 2
    243: 0xD49B => mov(val(Reg::High(Acc::A0)), val(Reg::Stepi0));
    244: 0xD59B => mov(val(Reg::High(Acc::A0)), val(Reg::Stepj0));
    245: 0xD482 => mov(val(Reg::Stepi0), val(Reg::High(Acc::A0)));
    246: 0xD582 => mov(val(Reg::Stepj0), val(Reg::High(Acc::A0)));
    247: 0x9164 => mov_acc_prpage(at(Ab, 0));
    248: 0x9064 => mov(at(Abl, 0), val(Reg::Repc));
    249: 0x9540 => mov(at(Abl, 3), at(ArArp, 0));
    250: 0x9C60 => mov(at(Abl, 3), at(SttMod, 0));
    251: 0x5EB0 => mov(val(Reg::Prpage), at(Abl, 0));
    252: 0xD2D9 => mov(val(Reg::Repc), at(Abl, 10));
    253: 0x9560 => mov(at(ArArp, 0), at(Abl, 3));
    254: 0xD2F8 => mov(at(SttMod, 0), at(Abl, 10));
    255: 0xD7D0 => mov_store_ar(val(Reg::Repc), at(ArRn1, 1), at(ArStep1, 0));
    256: 0xD488 => mov_store_ar(at(ArArp, 0), at(ArRn1, 8), at(ArStep1, 5));
    257: 0x49A0 => mov_store_ar(at(SttMod, 0), at(ArRn1, 4), at(ArStep1, 3));
    258: 0xD7D4 => mov_load_ar(at(ArRn1, 1), at(ArStep1, 0), val(Reg::Repc));
    259: 0x8062 => mov_load_ar(at(ArRn1, 4), at(ArStep1, 3), at(ArArp, 8));
    260: 0x8063 => mov_load_ar(at(ArRn1, 4), at(ArStep1, 3), at(SttMod, 8));
    261: 0xD3C8 unused 0x0007 => mov_store(val(Reg::Repc), ex(MemR7Imm16));
    262: 0x5F50 => mov_store(at(ArArpSttMod, 0), ex(MemR7Imm16));
    263: 0xD2DC unused 0x0403 => mov_load(ex(MemR7Imm16), val(Reg::Repc));
    264: 0x4D90 => mov_load(ex(MemR7Imm16), at(ArArpSttMod, 0));
    265: 0x886B => mov_pc(at(Ax, 8));
    266: 0x8863 => mov_pc(at(Bx, 8));
    267: 0x8A73 => mov(val(Reg::Mixp), reg(Bx, 3));
    268: 0x4381 => mov(val(Reg::Mixp), val(Reg::R(6)));
    269: 0x4382 => mov(val(Reg::P), reg(Bx, 0));
    270: 0xD3C2 => mov(val(Reg::P), val(Reg::R(6)));
    271: 0x4B60 => mov(val(Reg::P), at(Register, 0));
    272: 0x8FD4 => mov_p0(at(Ab, 0));
    273: 0x8FD8 => mov_p1_to(at(Ab, 0));
    274: 0x88D0 => mov2_store(at(Px, 1), at(ArRn2, 8), at(ArStep2, 2));
    275: 0x88D1 => mov2s_store(at(Px, 1), at(ArRn2, 8), at(ArStep2, 2));
    276: 0xD292 => mov2_load(at(ArRn2, 10), at(ArStep2, 5), at(Px, 0));
    277: 0x4DC0 => mova_store(at(Ab, 4), at(ArRn2, 2), at(ArStep2, 0));
    278: 0x4BC0 => mova_load(at(ArRn2, 2), at(ArStep2, 0), at(Ab, 4));
    279: 0xD481 => mov(val(Reg::R(6)), reg(Bx, 8));
    280: 0x43C1 => mov(val(Reg::R(6)), val(Reg::Mixp));
    281: 0x5F00 => mov(val(Reg::R(6)), at(Register, 0));
    282: 0x5F60 => mov(at(Register, 0), val(Reg::R(6)));
    283: 0xD29C unused 0x0403 => mov_memsp(val(Reg::R(6)));
    284: 0x1B00 => mov_store_rn(val(Reg::R(6)), at(Rn, 0), at(StepZIDS, 3));
    285: 0x1B20 => mov_load_rn(at(Rn, 0), at(StepZIDS, 3), val(Reg::R(6)));
    286: 0x6300 => movs_mem(at(MemImm8, 0), at(Ab, 11));
    287: 0x0180 => movs_rn(at(Rn, 0), at(StepZIDS, 3), at(Ab, 5));
    288: 0x0100 => movs_reg(at(Register, 0), at(Ab, 5));
    289: 0x5F42 => movs_reg(val(Reg::R(6)), at(Ax, 0));
    290: 0x4080 => movsi(at(RnOld, 9), at(Ab, 5), at(Imm5s, 0));

    // MOV MOV
    291: 0x4390 => mov2_axh_y0(at(Ax, 6), at(ArRn2, 2), at(ArStep2, 0));
    292: 0x43A0 => mov2_store_arp(at(Ab, 3), at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(false));
    293: 0x43E0 => mov2_store_arp(at(Ab, 3), at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(true));
    294: 0x80C4 => mov2_load_arp(at(ArpRn1, 9), at(ArpStep1, 0), at(ArpStep1, 8), at(Ab, 10), val(false));
    295: 0xD4C0 => mov2_load_arp(at(ArpRn1, 5), at(ArpStep1, 0), at(ArpStep1, 1), at(Ab, 2), val(true));
    296: 0x9D40 => mov2_abh(at(Ab, 4), at(Ab, 2), at(ArRn1, 1), at(ArStep1, 0));
    297: 0x8C60 => exchange(at(Ax, 4), at(ArpRn2, 8), at(ArpStep2, 0), at(ArpStep2, 2), val(false), val(0));
    298: 0x7F80 => exchange(at(Ax, 6), at(ArpRn2, 4), at(ArpStep2, 0), at(ArpStep2, 2), val(false), val(0x8000));
    299: 0x4900 => exchange(at(Ax, 6), at(ArpRn2, 4), at(ArpStep2, 0), at(ArpStep2, 2), val(true), val(0));
    300: 0x4800 => exchange(at(Ax, 6), at(ArpRn2, 4), at(ArpStep2, 0), at(ArpStep2, 2), val(true), val(0x8000));

    // MOVR
    301: 0x8864 => movr_ar(at(ArRn2, 3), at(ArStep2, 0), at(Ab, 8));
    302: 0x9CE0 => movr_rn(at(Rn, 0), at(StepZIDS, 3), at(Ax, 8));
    303: 0x9CC0 => movr_reg(at(Register, 0), at(Ax, 8));
    304: 0x5DF4 => movr_reg(reg(Bx, 1), at(Ax, 0));
    305: 0x8961 => movr_reg(val(Reg::R(6)), at(Ax, 3));

    // LIM
    306: 0x49C0 => lim(at(Ax, 5), at(Ax, 4));

    // Viterbi
    307: 0x5F45 => vtrclr(val(true), val(false));
    308: 0x5F46 => vtrclr(val(false), val(true));
    309: 0x5F47 => vtrclr(val(true), val(true));
    310: 0xD29A => vtrmov0(at(Ax, 0));
    311: 0xD69A => vtrmov1(at(Ax, 0));
    312: 0xD383 => vtrmov(at(Ax, 4));
    313: 0xD781 => vtrshr();

    // CLRP
    314: 0x5DFE => clrp(val(true), val(false));
    315: 0x5DFD => clrp(val(false), val(true));
    316: 0x5DFF => clrp(val(true), val(true));

    // min/max
    317: 0x8460 => min_max(at(Ax, 8), at(StepZIDS, 3), val(MinMax::Ge));
    318: 0x8660 => min_max(at(Ax, 8), at(StepZIDS, 3), val(MinMax::Gt));
    319: 0x8860 => min_max(at(Ax, 8), at(StepZIDS, 3), val(MinMax::Le));
    320: 0x8A60 => min_max(at(Ax, 8), at(StepZIDS, 3), val(MinMax::Lt));
    321: 0x8060 => min_max_r0(at(Ax, 8), at(StepZIDS, 3), val(MinMax::Ge));
    322: 0x8260 => min_max_r0(at(Ax, 8), at(StepZIDS, 3), val(MinMax::Gt));
    323: 0x47A0 => min_max_r0(at(Ax, 3), at(StepZIDS, 0), val(MinMax::Le));
    324: 0x47A4 => min_max_r0(at(Ax, 3), at(StepZIDS, 0), val(MinMax::Lt));

    // Division Step
    325: 0x0E00 => divs(at(MemImm8, 0), at(Ax, 8));

    // Sqr
    326: 0xD790 => sqr_sqr_add3(at(Ab, 2), at(Ab, 0));
    327: 0x4B00 => sqr_sqr_add3_mem(at(ArRn2, 4), at(ArStep2, 2), at(Ab, 0));
    328: 0x49C4 => sqr_mpysu_add3a(at(Ab, 4), at(Ab, 0));

    // CMP Extra
    329: 0x4D8C => cmp(at(Ax, 1), at(Bx, 0));
    330: 0xD483 => cmp(val(Acc::B0), val(Acc::B1));
    331: 0xD583 => cmp(val(Acc::B1), val(Acc::B0));
    332: 0xDA9A => cmp(at(Bx, 10), at(Ax, 0));
    333: 0x8B63 => cmp_p1(at(Ax, 4));

    // min||max||vtrshr
    334: 0x5E21 => min_max_vtr_pair(at(Ax, 8), val(false));
    335: 0x43C2 => min_max_vtr_pair(at(Ax, 0), val(true));
    336: 0xD784 => min_max_vtr(at(Ax, 1), at(Bx, 0), val(false));
    337: 0xD4BA => min_max_vtr(at(Ax, 8), at(Bx, 0), val(true));
    338: 0x4A40 => min_max_vtr_store(at(Ax, 3), at(Bx, 4), at(ArRn1, 1), at(ArStep1, 0), val(false), val(false));
    339: 0x4A44 => min_max_vtr_store(at(Ax, 3), at(Bx, 4), at(ArRn1, 1), at(ArStep1, 0), val(false), val(true));
    340: 0x4A60 => min_max_vtr_store(at(Bx, 4), at(Ax, 3), at(ArRn1, 1), at(ArStep1, 0), val(false), val(false));
    341: 0x4A64 => min_max_vtr_store(at(Bx, 4), at(Ax, 3), at(ArRn1, 1), at(ArStep1, 0), val(false), val(true));
    342: 0x4A00 => min_max_vtr_store(at(Ax, 3), at(Bx, 4), at(ArRn1, 1), at(ArStep1, 0), val(true), val(false));
    343: 0x4A04 => min_max_vtr_store(at(Ax, 3), at(Bx, 4), at(ArRn1, 1), at(ArStep1, 0), val(true), val(true));
    344: 0x4A20 => min_max_vtr_store(at(Bx, 4), at(Ax, 3), at(ArRn1, 1), at(ArStep1, 0), val(true), val(false));
    345: 0x4A24 => min_max_vtr_store(at(Bx, 4), at(Ax, 3), at(ArRn1, 1), at(ArStep1, 0), val(true), val(true));
    346: 0xD590 => min_max_vtr_store_arp(at(Ax, 6), at(Bx, 5), at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(false), val(false));
    347: 0x45A0 => min_max_vtr_store_arp(at(Ax, 4), at(Bx, 3), at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(false), val(true));
    348: 0xD2B8 => min_max_vtr_store_arp(at(Ax, 11), at(Bx, 10), at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(true), val(false));
    349: 0x45E0 => min_max_vtr_store_arp(at(Ax, 4), at(Bx, 3), at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(true), val(true));

    // MOV ADDSUB
    350: 0x4B40 => mov_sv_app(at(ArRn1, 3), at(ArStep1, 2), at(Bx, 0), val(sum(SumBase::Sv, SUB, PP, ADD, PP)));
    351: 0x9960 => mov_sv_app(at(ArRn1, 4), at(ArStep1Alt, 3), at(Bx, 2), val(sum(SumBase::Sv, SUB, PP, ADD, PP)));
    352: 0x4B42 => mov_sv_app(at(ArRn1, 3), at(ArStep1, 2), at(Bx, 0), val(sum(SumBase::SvRnd, SUB, PP, ADD, PP)));
    353: 0x99E0 => mov_sv_app(at(ArRn1, 4), at(ArStep1Alt, 3), at(Bx, 2), val(sum(SumBase::SvRnd, SUB, PP, ADD, PP)));
    354: 0x5F4C => mov_sv_app(at(ArRn1, 1), at(ArStep1, 0), val(Acc::B0), val(sum(SumBase::Sv, SUB, PP, SUB, PP)));
    355: 0x8873 => mov_sv_app(at(ArRn1, 8), at(ArStep1, 3), val(Acc::B1), val(sum(SumBase::Sv, SUB, PP, SUB, PP)));
    356: 0x9860 => mov_sv_app(at(ArRn1, 4), at(ArStep1Alt, 3), at(Bx, 2), val(sum(SumBase::Sv, SUB, PP, SUB, PP)));
    357: 0xDE9C => mov_sv_app(at(ArRn1, 1), at(ArStep1, 0), val(Acc::B0), val(sum(SumBase::SvRnd, SUB, PP, SUB, PP)));
    358: 0xD4B4 => mov_sv_app(at(ArRn1, 1), at(ArStep1, 0), val(Acc::B1), val(sum(SumBase::SvRnd, SUB, PP, SUB, PP)));
    359: 0x98E0 => mov_sv_app(at(ArRn1, 4), at(ArStep1Alt, 3), at(Bx, 2), val(sum(SumBase::SvRnd, SUB, PP, SUB, PP)));

    // CBS
    360: 0x9068 => cbs_pair(at(Ax, 0), at(CbsCond, 8));
    361: 0xD49E => cbs_acc(at(Ax, 8), at(Bx, 5), at(CbsCond, 0));
    362: 0xD5C0 => cbs_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), at(CbsCond, 3));

    // XXX_xy_XXX_xy_XXX
    363: 0x4D88 => mma(at(Ax, 1), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, SUB, PP)));
    364: 0xD49D => mma(at(Bx, 5), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, SUB, PP)));
    365: 0x5E24 => mma(at(Ab, 0), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, ADD, PP)));
    366: 0x8061 => mma(at(Ab, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    367: 0x8071 => mma(at(Ab, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    368: 0x8461 => mma(at(Ab, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    369: 0x8471 => mma(at(Ab, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    370: 0xD484 => mma(at(Ab, 0), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PA, ADD, PA)));
    371: 0xD4A0 => mma(at(Ab, 0), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, SUB, PP)));
    372: 0x4D89 => mma(at(Ax, 1), val([SX, SY, SX, UY]), val(sum(SumBase::Zero, ADD, PP, SUB, PP)));
    373: 0xD59D => mma(at(Bx, 5), val([SX, SY, SX, UY]), val(sum(SumBase::Zero, ADD, PP, SUB, PP)));
    374: 0x5F24 => mma(at(Ab, 0), val([SX, SY, SX, UY]), val(sum(SumBase::Zero, ADD, PP, ADD, PP)));
    375: 0x8069 => mma(at(Ab, 8), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    376: 0x8079 => mma(at(Ab, 8), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    377: 0x8469 => mma(at(Ab, 8), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    378: 0x8479 => mma(at(Ab, 8), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    379: 0xD584 => mma(at(Ab, 0), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PA, ADD, PA)));
    380: 0xD5A0 => mma(at(Ab, 0), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, SUB, PP)));

    // XXX_mm_XXX_mm_XXX
    381: 0xCA00 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, UX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    382: 0xCA01 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    383: 0xCA02 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, UX, SY]), val(sum(SumBase::Acc, SUB, PA, SUB, PA)));
    384: 0xCA03 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PA, SUB, PA)));
    385: 0xCA04 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, UX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    386: 0xCA05 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    387: 0xCA06 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, UX, SY]), val(sum(SumBase::Acc, ADD, PA, ADD, PA)));
    388: 0xCA07 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([UX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PA, ADD, PA)));
    389: 0xCB00 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    390: 0xCB01 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    391: 0xCB02 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    392: 0xCB03 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    393: 0xCB04 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    394: 0xCB05 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    395: 0xCB06 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    396: 0xCB07 => mma_arp(at(ArpRn1, 5), at(ArpStep1, 3), at(ArpStep1, 4), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    397: 0x0D30 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(EMOD), val(DMOD), at(Ax, 0), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    398: 0x0D20 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(DMOD), val(EMOD), at(Ax, 0), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    399: 0x4B50 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(DMOD), val(DMOD), at(Ax, 0), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    400: 0x9861 => mma_arp(at(ArpRn1, 4), at(ArpStep1, 2), at(ArpStep1, 3), val(EMOD), val(DMOD), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    401: 0x9862 => mma_arp(at(ArpRn1, 4), at(ArpStep1, 2), at(ArpStep1, 3), val(DMOD), val(EMOD), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    402: 0x9863 => mma_arp(at(ArpRn1, 4), at(ArpStep1, 2), at(ArpStep1, 3), val(DMOD), val(DMOD), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    403: 0x98E1 => mma_arp(at(ArpRn1, 4), at(ArpStep1, 2), at(ArpStep1, 3), val(EMOD), val(DMOD), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    404: 0x98E2 => mma_arp(at(ArpRn1, 4), at(ArpStep1, 2), at(ArpStep1, 3), val(DMOD), val(EMOD), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    405: 0x98E3 => mma_arp(at(ArpRn1, 4), at(ArpStep1, 2), at(ArpStep1, 3), val(DMOD), val(DMOD), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    406: 0x80C8 => mma_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(EMOD), val(EMOD), at(Ab, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, SUB, PP)));
    407: 0x81C8 => mma_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(EMOD), val(EMOD), at(Ab, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, SUB, PA)));
    408: 0x82C8 => mma_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(EMOD), val(EMOD), at(Ab, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, ADD, PP)));
    409: 0x83C8 => mma_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(EMOD), val(EMOD), at(Ab, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, ADD, PA)));
    410: 0x80C2 => mma_arp(at(ArpRn1, 0), at(ArpStep1, 8), at(ArpStep1, 9), val(EMOD), val(EMOD), at(Ab, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    411: 0x49C8 => mma_arp(at(ArpRn1, 2), at(ArpStep1, 0), at(ArpStep1, 1), val(EMOD), val(EMOD), at(Ab, 4), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    412: 0x00C0 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(EMOD), val(EMOD), at(Ab, 4), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, SUB, PP)));
    413: 0x00C1 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(EMOD), val(EMOD), at(Ab, 4), val([SX, SY, SX, SY]), val(sum(SumBase::Zero, ADD, PP, SUB, PA)));
    414: 0xD7A0 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(EMOD), val(EMOD), at(Ax, 4), val([SX, SY, SX, SY]), val(sum(SumBase::Sv, ADD, PP, ADD, PP)));
    415: 0xD7A1 => mma_arp(at(ArpRn1, 3), at(ArpStep1, 1), at(ArpStep1, 2), val(EMOD), val(EMOD), at(Ax, 4), val([SX, SY, SX, SY]), val(sum(SumBase::SvRnd, ADD, PP, ADD, PP)));
    416: 0xC800 => mma_arp(at(ArpRn2, 4), at(ArpStep2, 0), at(ArpStep2, 2), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    417: 0xC900 => mma_arp(at(ArpRn2, 4), at(ArpStep2, 0), at(ArpStep2, 2), val(EMOD), val(EMOD), at(Ab, 6), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));

    // XXX_mx_XXX_xy_XXX
    418: 0xD5E0 => mma_mx_xy(at(ArRn1, 1), at(ArStep1, 0), at(Ax, 3), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    419: 0xD5E4 => mma_mx_xy(at(ArRn1, 1), at(ArStep1, 0), at(Ax, 3), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));

    // XXX_xy_XXX_mx_XXX
    420: 0x8862 => mma_xy_mx(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    421: 0x8A62 => mma_xy_mx(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));

    // XXX_my_XXX_my_XXX
    422: 0x4DA0 => mma_my_my(at(ArRn1, 3), at(ArStep1, 2), at(Ax, 4), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    423: 0x4DA1 => mma_my_my(at(ArRn1, 3), at(ArStep1, 2), at(Ax, 4), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    424: 0x4DA2 => mma_my_my(at(ArRn1, 3), at(ArStep1, 2), at(Ax, 4), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    425: 0x4DA3 => mma_my_my(at(ArRn1, 3), at(ArStep1, 2), at(Ax, 4), val([SX, SY, SX, UY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    426: 0x94E0 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    427: 0x94E1 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PP)));
    428: 0x94E2 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    429: 0x94E3 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, SUB, PP, SUB, PA)));
    430: 0x94E4 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    431: 0x94E5 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    432: 0x94E6 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));
    433: 0x94E7 => mma_my_my(at(ArRn1, 4), at(ArStep1, 3), at(Ax, 8), val([SX, SY, UX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PA)));

    // XXX_xy_XXX_xy_XXX_mov
    434: 0x4FA0 => mma_mov(at(Ax, 6), at(Bx, 2), at(ArRn1, 1), at(ArStep1, 0), at(Ab, 3), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, ADD, PP)));
    435: 0xD3A0 => mma_mov(at(Ax, 6), at(Bx, 2), at(ArRn1, 1), at(ArStep1, 0), at(Ab, 3), val([SX, SY, SX, SY]), val(sum(SumBase::Acc, ADD, PP, SUB, PP)));
    436: 0x80D0 => mma_mov(at(Ax, 9), at(Bx, 8), at(ArRn1, 3), at(ArStep1, 2), at(Ax, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Sv, ADD, PP, SUB, PP)));
    437: 0x80D1 => mma_mov(at(Ax, 9), at(Bx, 8), at(ArRn1, 3), at(ArStep1, 2), at(Ax, 10), val([SX, SY, SX, SY]), val(sum(SumBase::SvRnd, ADD, PP, SUB, PP)));
    438: 0x80D2 => mma_mov(at(Ax, 9), at(Bx, 8), at(ArRn1, 3), at(ArStep1, 2), at(Ax, 10), val([SX, SY, SX, SY]), val(sum(SumBase::Sv, ADD, PP, ADD, PP)));
    439: 0x80D3 => mma_mov(at(Ax, 9), at(Bx, 8), at(ArRn1, 3), at(ArStep1, 2), at(Ax, 10), val([SX, SY, SX, SY]), val(sum(SumBase::SvRnd, ADD, PP, ADD, PP)));
    440: 0x5818 => mma_mov_pair(at(ArRn2, 7), at(ArStep1, 6), at(Ax, 0), val([SX, SY, SX, SY]), val(sum(SumBase::Sv, ADD, PP, SUB, PP)));
    441: 0x5838 => mma_mov_pair(at(ArRn2, 7), at(ArStep1, 6), at(Ax, 0), val([SX, SY, SX, SY]), val(sum(SumBase::SvRnd, ADD, PP, SUB, PP)));
    442: 0x90E0 => addhp(at(ArRn2, 2), at(ArStep2, 0), at(Px, 4), at(Ax, 8));
}
