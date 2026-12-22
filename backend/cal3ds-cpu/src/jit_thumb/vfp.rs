// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-thumb-frontend`: the VFP (`translate/impl/vfp.cpp` of dynarmic, 0BSD).

use super::*;
use crate::jit_ir::{FpBinary, FpType, FpUnary};
use crate::ref_decode::DecodedOp;

/// A register: S0 to S31, or D0 to D31. The double has its highest bit apart from the others, the single its lowest.
fn register(word: u32, double: bool, four: u32, one: u32) -> u8 {
    let (four, one) = (bits(word, four, 4), bits(word, one, 1));
    (if double { one << 4 | four } else { four << 1 | one }) as u8
}

impl Translator<'_> {
    pub(super) fn vfp(&mut self, op: Op, d: &DecodedOp) -> Lifted {
        let word = d.raw;
        let double = word & 1 << 8 != 0;
        let [vd, vn, vm] = [(12, 22), (16, 7), (0, 5)].map(|(four, one)| register(word, double, four, one));
        let core = d.rd();
        match op {
            Op::Vmla
            | Op::Vmls
            | Op::Vnmla
            | Op::Vnmls
            | Op::Vmul
            | Op::Vnmul
            | Op::Vadd
            | Op::Vsub
            | Op::Vdiv
            | Op::Vmov
            | Op::Vabs
            | Op::Vneg
            | Op::Vsqrt => return self.vector(op, double, [vd, vn, vm]),

            Op::Vcmp | Op::VcmpZero => {
                let a = self.fp(vd, double);
                let b = if op == Op::Vcmp { self.fp(vm, double) } else { Operand::Imm(0) };
                self.emit(IrOp::FpCompare { double, signal: word & 1 << 7 != 0 }, &[a, b]);
            }
            Op::VcvtFormat => {
                let (from, to) = if double { (FpType::F64, FpType::F32) } else { (FpType::F32, FpType::F64) };
                let value = self.fp(vm, double);
                let value = self.emit(IrOp::FpConvert { from, to, toward_zero: false }, &[value]);
                self.set_fp(register(word, !double, 12, 22), !double, value);
            }
            Op::VcvtFromInt => {
                let from = if word & 1 << 7 != 0 { FpType::I32 } else { FpType::U32 };
                let to = if double { FpType::F64 } else { FpType::F32 };
                let value = self.fp(register(word, false, 0, 5), false);
                let value = self.emit(IrOp::FpConvert { from, to, toward_zero: false }, &[value]);
                self.set_fp(vd, double, value);
            }
            Op::VcvtToS32 | Op::VcvtToU32 => {
                let from = if double { FpType::F64 } else { FpType::F32 };
                let to = if op == Op::VcvtToS32 { FpType::I32 } else { FpType::U32 };
                let value = self.fp(vm, double);
                let value = self.emit(IrOp::FpConvert { from, to, toward_zero: word & 1 << 7 != 0 }, &[value]);
                self.set_fp(register(word, false, 12, 22), false, value);
            }

            Op::VmovSingle => {
                if core == 15 {
                    return unpredictable();
                }
                self.between(d.to_core(), [core], [register(word, false, 16, 7)]);
            }
            Op::VmovWord | Op::VmovTwo => {
                let second = d.rn();
                let two = op == Op::VmovTwo;
                if core == 15 || two && (second == 15 || d.to_core() && core == second || !double && vm == 31) {
                    return unpredictable();
                }
                if double && if two { vm } else { vn } > 15 {
                    self.interpret(None);
                } else if two {
                    let first = if double { vm * 2 } else { vm };
                    self.between(d.to_core(), [core, second], [first, first + 1]);
                } else {
                    self.between(d.to_core(), [core], [vn * 2 + bits(word, 21, 1) as u8]);
                }
            }
            Op::Vmsr => {
                if core == 15 {
                    return unpredictable();
                }
                let value = self.reg(core);
                self.exchange(imm(self.next().pc().0), Terminal::Dynamic);
                self.emit(IrOp::SetFpscr, &[value]);
            }
            Op::Vmrs => {
                let value = self.emit(IrOp::GetFpscr, &[]);
                if core == 15 {
                    self.emit_flags(IrOp::SetNzcv, &[value]);
                } else {
                    self.set(core, value);
                }
            }
            Op::Vldr | Op::Vstr => {
                let t = d.vfp_transfer();
                if double && vd > 15 {
                    self.interpret(None);
                    return Ok(());
                }
                let base = self.base(t.rn);
                let address = if t.add { self.add(base, imm(t.offset)) } else { self.sub(base, imm(t.offset)) };
                self.transfer(address, double, vd, 1, op == Op::Vldr);
            }
            Op::Vldm | Op::Vstm => {
                let t = d.vfp_transfer();
                if t.write_back && (word & 1 << 24 != 0) == t.add {
                    return Err(Exception::Undefined);
                }
                if t.rn == 15 && t.write_back
                    || t.count == 0
                    || double && t.count > 16
                    || usize::from(vd) + t.count > 32
                {
                    return unpredictable();
                }
                if double && usize::from(vd) + t.count > 16 {
                    self.interpret(None);
                    return Ok(());
                }
                let base = self.reg(t.rn);
                let end = if t.add { self.add(base, imm(t.offset)) } else { self.sub(base, imm(t.offset)) };
                if t.write_back {
                    self.set(t.rn, end);
                }
                self.transfer(if t.add { base } else { end }, double, vd, t.count as u8, op == Op::Vldm);
            }
            other => unreachable!("{other:?} is not of the VFP"),
        }
        Ok(())
    }

    fn fp(&mut self, register: u8, double: bool) -> Operand {
        self.emit(IrOp::GetFp { double }, &[Operand::Fp(register)])
    }
    fn set_fp(&mut self, register: u8, double: bool, value: Operand) {
        self.emit(IrOp::SetFp { double }, &[Operand::Fp(register), value]);
    }

    fn between<const N: usize>(&mut self, to_core: bool, core: [usize; N], singles: [u8; N]) {
        for (core, single) in core.into_iter().zip(singles) {
            if to_core {
                let value = self.fp(single, false);
                self.set(core, value);
            } else {
                let value = self.reg(core);
                self.set_fp(single, false, value);
            }
        }
    }

    /// Registers from an address on. A double is two words, and with big-endian data the upper one comes first. The IR has
    /// no name for the words of D16 to D31, which the console does not have: the interpreter knows them.
    fn transfer(&mut self, mut address: Operand, double: bool, first: u8, count: u8, load: bool) {
        let (first, count) = if double { (first * 2, count * 2) } else { (first, count) };
        let big_endian = self.at.big_endian() && !self.cx.config.always_little_endian;
        for index in 0..count {
            if index != 0 {
                address = self.add(address, imm(4));
            }
            let single = first + (index ^ u8::from(double && big_endian));
            if load {
                let value = self.load(address, 2, false);
                self.set_fp(single, false, value);
            } else {
                let value = self.fp(single, false);
                self.store(address, value, 2, false);
            }
        }
    }

    /// One element after another of short vectors, or only one. They go around within their banks, of eight singles or four
    /// doubles; a destination in the first bank makes it one element, and `m` there is the same for all.
    fn vector(&mut self, op: Op, double: bool, [mut d, mut n, mut m]: [u8; 3]) -> Lifted {
        let bank = if double { 4 } else { 8 };
        let (length, stride) = (self.at.fpscr().vector_len() as u8, self.at.fpscr().stride());
        let Some(stride) = stride
            .map(|stride| stride as u8)
            .filter(|&stride| if length == 1 { stride == 1 } else { stride * length <= bank })
        else {
            return unpredictable();
        };
        // D16 to D19 too.
        let is_scalar = |register: u8| register % 16 < bank && (double || register < 16);
        let next = |register: u8| register / bank * bank + (register + stride) % bank;
        for _ in 0..if is_scalar(d) { 1 } else { length } {
            self.element(op, double, [d, n, m]);
            (d, n) = (next(d), next(n));
            m = if is_scalar(m) { m } else { next(m) };
        }
        Ok(())
    }

    fn element(&mut self, op: Op, double: bool, [d, n, m]: [u8; 3]) {
        let binary = |op| IrOp::FpBinary { op, double };
        let unary = |op| IrOp::FpUnary { op, double };
        let m = self.fp(m, double);
        let value = match op {
            Op::Vmov => m,
            Op::Vabs => self.emit(unary(FpUnary::Abs), &[m]),
            Op::Vneg => self.emit(unary(FpUnary::Neg), &[m]),
            Op::Vsqrt => self.emit(unary(FpUnary::Sqrt), &[m]),
            _ => {
                let n = self.fp(n, double);
                let simple = match op {
                    Op::Vadd => FpBinary::Add,
                    Op::Vsub => FpBinary::Sub,
                    Op::Vdiv => FpBinary::Div,
                    Op::Vmls | Op::Vnmul | Op::Vnmla => FpBinary::NegMul,
                    _ => FpBinary::Mul,
                };
                let value = self.emit(binary(simple), &[n, m]);
                if matches!(op, Op::Vmla | Op::Vmls | Op::Vnmla | Op::Vnmls) {
                    let mut old = self.fp(d, double);
                    if matches!(op, Op::Vnmla | Op::Vnmls) {
                        old = self.emit(unary(FpUnary::Neg), &[old]);
                    }
                    self.emit(binary(FpBinary::Add), &[old, value])
                } else {
                    value
                }
            }
        };
        self.set_fp(d, double, value);
    }
}
