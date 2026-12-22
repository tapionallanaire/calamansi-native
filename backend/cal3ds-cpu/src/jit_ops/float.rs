// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: floating point. The host's instructions in the guest's modes, which the host's FPCR has.

use super::{Args, Emitter, STATE, TMP0};
use crate::jit_asm::Location;
use crate::jit_asm::assembler::{AddSub, HostShift};
use crate::jit_ir::{Fixed, FpBinary, FpType, FpUnary, IrOp, Operand, Rounding};
use crate::jit_runtime::state::State;
use std::mem::offset_of;

fn registers(d: u8, n: u8) -> u32 {
    (n as u32) << 5 | d as u32
}
fn of_double(double: bool) -> u32 {
    (double as u32) << 22
}

impl<'a> Emitter<'a> {
    pub(super) fn float_step(&mut self, op: IrOp, args: &Args) {
        let d = self.dv();
        match op {
            IrOp::FpBinary { op, double } => {
                let (a, b) = (self.v(args[0], double, 0), self.v(args[1], double, 1));
                self.status_to_host();
                match op {
                    FpBinary::Add => self.code.fadd(double, d, a, b),
                    FpBinary::Sub => self.code.fsub(double, d, a, b),
                    FpBinary::Mul => self.code.fmul(double, d, a, b),
                    FpBinary::NegMul => self.code.fnmul(double, d, a, b),
                    FpBinary::Div => self.code.fdiv(double, d, a, b),
                }
                self.done_v(double, d);
            }
            IrOp::FpUnary { op, double } => {
                let a = self.v(args[0], double, 0);
                match op {
                    FpUnary::Abs => self.code.fabs(double, d, a),
                    FpUnary::Neg => self.code.fneg(double, d, a),
                    FpUnary::Sqrt => {
                        self.status_to_host();
                        self.code.fsqrt(double, d, a);
                    }
                    FpUnary::Move => {
                        self.done_v(double, a);
                        return;
                    }
                }
                self.done_v(double, d);
            }
            IrOp::FpCompare { double, signal } => {
                let a = self.v(args[0], double, 0);
                let zero = matches!(args[1], None | Some(Operand::Imm(0)));
                let b = if zero { 0 } else { self.v(args[1], double, 1) };
                self.status_to_host();
                self.use_flags();
                if zero {
                    self.code.fcmp_zero(double, signal, a);
                } else {
                    self.code.fcmp(double, signal, a, b);
                }
                self.code.mrs_nzcv(TMP0);
                self.code.str_w(TMP0, STATE, offset_of!(State, fpsr_nzcv) as u32);
            }
            IrOp::FpConvert { from, to, toward_zero } => self.convert(from, to, toward_zero, args),
            _ => unreachable!("{op:?} is not floating point"),
        }
    }

    fn convert(&mut self, from: FpType, to: FpType, toward_zero: bool, args: &Args) {
        use FpType::*;
        let fixed = |kind| Fixed { signed: kind == I32, half: false, fraction: 0 };
        match (from, to) {
            (F32, F64) | (F64, F32) => {
                let a = self.v(args[0], from == F64, 0);
                let d = self.dv();
                self.status_to_host();
                if to == F64 {
                    self.code.fcvt_to_double(d, a)
                } else {
                    self.code.fcvt_to_single(d, a)
                }
                self.done_v(to == F64, d);
            }
            (F32 | F64, I32 | U32) => {
                let rounding = if toward_zero { Rounding::Zero } else { self.rounding() };
                self.convert_to_fixed(from == F64, fixed(to), rounding, args);
            }
            (I32 | U32, F32 | F64) => self.convert_from_fixed(to == F64, fixed(from), self.rounding(), args),
            _ => {
                assert!(from == to, "whole numbers are not floating point");
                let a = self.v(args[0], from == F64, 0);
                self.done_v(from == F64, a);
            }
        }
    }

    /// Of the block's location. FPSCR is not written in the middle of a block.
    fn rounding(&self) -> Rounding {
        match self.program.location.fpscr().value() >> 22 & 3 {
            0 => Rounding::Nearest,
            1 => Rounding::Up,
            2 => Rounding::Down,
            _ => Rounding::Zero,
        }
    }

    pub(super) fn more_float(&mut self, op: IrOp, args: &Args) {
        let d = self.dv();
        match op {
            IrOp::FpMulAdd { double, subtract } => {
                let (a, n, m) = (self.v(args[0], double, 0), self.v(args[1], double, 1), self.v(args[2], double, 2));
                self.status_to_host();
                let kind = of_double(double) | (subtract as u32) << 15 | (a as u32) << 10 | (m as u32) << 16;
                self.code.word(0x1F00_0000 | kind | registers(d, n));
                self.done_v(double, d);
            }
            IrOp::FpMinMax { double, max } => {
                let (a, b) = (self.v(args[0], double, 0), self.v(args[1], double, 1));
                self.status_to_host();
                let base = if max { 0x1E20_6800 } else { 0x1E20_7800 };
                self.code.word(base | of_double(double) | (b as u32) << 16 | registers(d, a));
                self.done_v(double, d);
            }
            IrOp::FpRound { double, rounding } => {
                let a = self.v(args[0], double, 0);
                self.status_to_host();
                let to = match rounding {
                    Rounding::Current => 6,
                    other => other as u32,
                };
                self.code.word(0x1E24_4000 | of_double(double) | to << 15 | registers(d, a));
                self.done_v(double, d);
            }
            IrOp::FpFromHalf { double } => {
                let a = self.v(args[0], false, 0);
                self.status_to_host();
                self.code.word(0x1EE2_4000 | (double as u32) << 15 | registers(d, a));
                self.done_v(double, d);
            }
            IrOp::FpToHalf { double } => {
                let a = self.v(args[0], double, 0);
                self.status_to_host();
                self.code.word(0x1E23_C000 | of_double(double) | registers(d, a));
                self.done_v(false, d);
            }
            IrOp::FpToFixed { double, fixed, rounding } => self.convert_to_fixed(double, fixed, rounding, args),
            IrOp::FpFromFixed { double, fixed, rounding } => self.convert_from_fixed(double, fixed, rounding, args),
            _ => unreachable!("{op:?} is not floating point"),
        }
    }

    /// What is out of range becomes the furthest number there is, and a NaN 0.
    fn convert_to_fixed(&mut self, double: bool, fixed: Fixed, rounding: Rounding, args: &Args) {
        let a = self.v(args[0], double, 0);
        let d = self.d();
        self.status_to_host();
        // A number of 16 bits is made as the upper half of one of 32: so its limits hold
        let fraction = fixed.fraction as u32 + if fixed.half { 16 } else { 0 };
        let kind = of_double(double) | ((!fixed.signed) as u32) << 16 | registers(d, a);
        if fraction != 0 {
            assert!(fraction <= 32 && rounding == Rounding::Zero, "{fixed:?} is not made by {rounding:?}");
            self.code.word(0x1E18_0000 | (64 - fraction) << 10 | kind);
        } else {
            let mode = match rounding {
                Rounding::AwayFromZero => 4 << 16,
                Rounding::Current => (self.rounding() as u32) << 19,
                other => (other as u32) << 19,
            };
            self.code.word(0x1E20_0000 | mode | kind);
        }
        if fixed.half {
            if fixed.signed {
                // The shift rounds down: a negative number gets just less than one more, so that it is towards zero
                self.code.shift_imm(super::TMP1, d, HostShift::Asr, 31);
                self.code.add_sub_reg(AddSub::ADD, d, d, super::TMP1, HostShift::Lsr, 16);
            }
            self.code.shift_imm(d, d, if fixed.signed { HostShift::Asr } else { HostShift::Lsr }, 16);
        }
        self.done_x(false, d);
    }

    fn convert_from_fixed(&mut self, double: bool, fixed: Fixed, rounding: Rounding, args: &Args) {
        let mut from = self.x(args[0], false, TMP0);
        let d = self.dv();
        self.status_to_host();
        let fraction = fixed.fraction as u32 + if fixed.half { 16 } else { 0 };
        assert!(fraction <= 32, "{fixed:?}");
        if fixed.half {
            self.code.shift_imm(TMP0, from, HostShift::Lsl, 16);
            from = TMP0;
        }
        let modes = self.program.location.fpscr().value() & Location::FPSCR_MODES;
        let own = if rounding == Rounding::Current { self.rounding() } else { rounding };
        let changes = own != self.rounding();
        if changes {
            assert!(own != Rounding::AwayFromZero, "the host's FPCR has no such mode");
            self.code.mov_imm(super::TMP1, modes & !(3 << 22) | (own as u32) << 22);
            self.code.msr_fpcr(super::TMP1);
        }
        let kind = of_double(double) | ((!fixed.signed) as u32) << 16 | registers(d, from);
        if fraction != 0 {
            self.code.word(0x1E02_0000 | (64 - fraction) << 10 | kind);
        } else {
            self.code.word(0x1E22_0000 | kind);
        }
        if changes {
            self.code.mov_imm(super::TMP1, modes);
            self.code.msr_fpcr(super::TMP1);
        }
        self.done_v(double, d);
    }
}
