// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-thumb-frontend`: the integer instructions of ARM (`translate/impl` of dynarmic, 0BSD).
//!
//! An `Err` is what dynarmic raises an exception for. The checks come before anything is written.

use super::*;
use crate::ref_decode::{DecodedOp, Handler, Index, Offset, Operand2, Shift};

/// What `b` and `bl` add to the address of the instruction.
pub(super) fn branch_offset(word: u32) -> i32 {
    (sign_extend(word, 24) << 2) + 8
}

/// The fields of a word. The handler is only for the interpreter.
fn fields(word: u32) -> DecodedOp {
    DecodedOp { handler: Handler::Nop, condition: ALWAYS, size: 4, ticks: 0, raw: word }
}

fn kind(shift: Shift) -> ShiftKind {
    match shift {
        Shift::Lsl => ShiftKind::Lsl,
        Shift::Lsr => ShiftKind::Lsr,
        Shift::Asr => ShiftKind::Asr,
        Shift::Ror => ShiftKind::Ror,
        Shift::Rrx => ShiftKind::Rrx,
    }
}

fn unless_pc(registers: &[usize]) -> Lifted {
    if registers.contains(&15) { unpredictable() } else { Ok(()) }
}

impl Translator<'_> {
    pub(super) fn arm(&mut self, op: Op, word: u32) -> Lifted {
        let d = fields(word);
        let (rn, rd, rm) = (d.rn(), d.rd(), d.rm());
        if word >> 28 == 15 {
            // The condition "never" is no longer one. What has it is an instruction of its own.
            let is_own = match op {
                Op::BlxImm | Op::Nop | Op::Clrex | Op::Setend | Op::Isb | Op::Udf | Op::Missing => true,
                Op::Mcr | Op::Mrc | Op::Coprocessor => true,
                Op::Interpret => word >> 20 == 0xF10 || word >> 25 == 0b111_1100,
                _ => false,
            };
            if !is_own {
                return unpredictable();
            }
        }
        match op {
            Op::Udf | Op::Missing => return Err(Exception::Undefined),
            // With a condition it is unpredictable. azahar-rf has dynarmic look at the condition.
            Op::Bkpt => return Err(Exception::Breakpoint),
            Op::Interpret => self.interpret(None),
            Op::Coprocessor if bits(word, 9, 3) == 0b101 => return Err(Exception::Undefined),
            // `ldc2` and its like: no coprocessor has them, and the interpreter does not tell them apart.
            Op::Coprocessor if word >> 28 == 15 => return Err(Exception::Undefined),
            Op::Coprocessor => self.interpret(None),
            Op::Nop => {}
            Op::Isb => self.exchange(imm(self.next().pc().0), Terminal::Dynamic),

            Op::Adc
            | Op::Add
            | Op::And
            | Op::Bic
            | Op::Cmn
            | Op::Cmp
            | Op::Eor
            | Op::Mov
            | Op::Mvn
            | Op::Orr
            | Op::Rsb
            | Op::Rsc
            | Op::Sbc
            | Op::Sub
            | Op::Teq
            | Op::Tst => return self.data_processing(op, &d),

            Op::B | Op::Bl => {
                if op == Op::Bl {
                    self.set(14, imm(self.next().pc().0));
                }
                self.go(self.at.advance_pc(branch_offset(word)));
            }
            Op::BlxImm => {
                self.set(14, imm(self.next().pc().0));
                self.go(self.at.advance_pc(branch_offset(word) + (bits(word, 24, 1) << 1) as i32).with_thumb(true));
            }
            Op::BlxReg => {
                unless_pc(&[rm])?;
                let target = self.reg(rm);
                self.set(14, imm(self.next().pc().0 | u32::from(self.at.thumb())));
                self.exchange(target, Terminal::Dynamic);
            }
            // There is no Jazelle, and then `bxj` is `bx`.
            Op::Bx => {
                let target = self.reg(rm);
                self.exchange(target, if rm == 14 { Terminal::Return } else { Terminal::Dynamic });
            }
            Op::Svc => {
                self.store_nz();
                self.emit(IrOp::Svc, &[imm(word & 0xFF_FFFF), Operand::Imm(self.next().0)]);
                self.end = Some(Terminal::Dynamic);
            }
            Op::Setend => {
                if d.big_endian() != self.at.big_endian() {
                    self.go(self.next().with_big_endian(d.big_endian()));
                }
            }
            Op::Mrs => {
                unless_pc(&[rd])?;
                let cpsr = self.cpsr();
                self.set(rd, cpsr);
            }
            Op::Mrc | Op::Mcr => return self.coprocessor_register(op, &d),

            Op::Ldr
            | Op::Ldrb
            | Op::Ldrd
            | Op::Ldrh
            | Op::Ldrsb
            | Op::Ldrsh
            | Op::Str
            | Op::Strb
            | Op::Strd
            | Op::Strh => {
                return self.load_store(op, &d);
            }
            Op::Ldm | Op::Stm => return self.block_transfer(op, &d),
            Op::Ldrex | Op::Ldrexb | Op::Ldrexh | Op::Lda | Op::Ldab | Op::Ldah => {
                unless_pc(&[rd, rn])?;
                let log2 = match op {
                    Op::Ldrexb | Op::Ldab => 0,
                    Op::Ldrexh | Op::Ldah => 1,
                    _ => 2,
                };
                let address = self.reg(rn);
                let value = self.load(address, log2, matches!(op, Op::Ldrex | Op::Ldrexb | Op::Ldrexh));
                self.set(rd, value);
            }
            Op::Strex | Op::Strexb | Op::Strexh => {
                unless_pc(&[rd, rn, rm])?;
                if rd == rn || rd == rm {
                    return unpredictable();
                }
                let log2 = [2, 0, 1][usize::from(op == Op::Strexb) + 2 * usize::from(op == Op::Strexh)];
                let (address, value) = (self.reg(rn), self.reg(rm));
                let failed = self.store(address, value, log2, true);
                self.set(rd, failed);
            }
            Op::Stl | Op::Stlb | Op::Stlh => {
                unless_pc(&[rn, rm])?;
                let log2 = [2, 0, 1][usize::from(op == Op::Stlb) + 2 * usize::from(op == Op::Stlh)];
                let (address, value) = (self.reg(rn), self.reg(rm));
                self.store(address, value, log2, false);
            }
            Op::Clrex => {
                self.emit(IrOp::ClearExclusive, &[]);
            }
            Op::Swp | Op::Swpb => {
                unless_pc(&[rd, rm, rn])?;
                if rn == rd || rn == rm {
                    return unpredictable();
                }
                let log2 = if op == Op::Swp { 2 } else { 0 };
                let (address, value) = (self.reg(rn), self.reg(rm));
                let old = self.load(address, log2, false);
                self.store(address, value, log2, false);
                self.set(rd, old);
            }

            Op::Mul
            | Op::Mla
            | Op::Mls
            | Op::MulLong
            | Op::Umaal
            | Op::MulDual
            | Op::MulDualLong
            | Op::MulHigh
            | Op::Smlaxy
            | Op::Smulxy
            | Op::Smlawy
            | Op::Smulwy
            | Op::Smlalxy
            | Op::Usad => return self.multiply(op, &d),

            Op::Parallel => return self.parallel(&d),
            Op::Extend => return self.extend(&d),
            Op::SaturatingAdd => {
                unless_pc(&[rd, rn, rm])?;
                let (a, mut b) = (self.reg(rm), self.reg(rn));
                if word & 1 << 22 != 0 {
                    b = self.saturating_add(b, b, false);
                }
                let value = self.saturating_add(a, b, word & 1 << 21 != 0);
                self.set(rd, value);
            }
            Op::Ssat | Op::Usat => {
                unless_pc(&[rd, rm])?;
                let (shift, amount) = d.saturation_shift();
                let value = self.reg(rm);
                let value = self.shift(kind(shift), value, amount);
                let value = self.saturate(value, d.saturation(), op == Op::Ssat);
                self.set(rd, value);
            }
            Op::Ssat16 | Op::Usat16 => {
                unless_pc(&[rd, rm])?;
                let value = self.reg(rm);
                let [low, high] = [false, true].map(|high| {
                    let half = self.half(value, high);
                    self.saturate(half, d.saturation(), op == Op::Ssat16)
                });
                let value = self.pack(low, high);
                self.set(rd, value);
            }

            Op::Clz | Op::Rev | Op::Rev16 | Op::Revsh | Op::Rbit => {
                unless_pc(&[rd, rm])?;
                let value = self.reg(rm);
                let value = match op {
                    Op::Clz => self.emit(IrOp::CountLeadingZeros, &[value]),
                    Op::Rev => self.emit(IrOp::ByteReverse, &[value]),
                    Op::Rev16 => self.emit(IrOp::HalfReverse, &[value]),
                    Op::Revsh => {
                        let value = self.emit(IrOp::HalfReverse, &[value]);
                        self.half(value, false)
                    }
                    _ => {
                        let mut value = self.emit(IrOp::ByteReverse, &[value]);
                        for (amount, mask) in [(4, 0x0F0F_0F0F), (2, 0x3333_3333), (1, 0x5555_5555)] {
                            let low = self.and(value, imm(mask));
                            let low = self.lsl(low, amount);
                            let high = self.lsr(value, amount);
                            let high = self.and(high, imm(mask));
                            value = self.or(low, high);
                        }
                        value
                    }
                };
                self.set(rd, value);
            }
            Op::Pkhbt | Op::Pkhtb => {
                unless_pc(&[rd, rn, rm])?;
                let (n, m) = (self.reg(rn), self.reg(rm));
                let (low, high) = if op == Op::Pkhbt {
                    (n, self.lsl(m, d.pack_shift()))
                } else {
                    // An amount of 0 means 32.
                    (self.asr(m, if d.pack_shift() == 0 { 32 } else { d.pack_shift() }), n)
                };
                let value = self.merge(low, high, 0xFFFF);
                self.set(rd, value);
            }
            Op::Sel => {
                unless_pc(&[rd, rn, rm])?;
                // GE bit n to all of byte n.
                let cpsr = self.cpsr();
                let ge = self.lsr(cpsr, 16);
                let ge = self.and(ge, imm(15));
                let spread = self.mul(ge, imm(0x0020_4081));
                let ones = self.and(spread, imm(0x0101_0101));
                let mask = self.mul(ones, imm(0xFF));
                let (n, m) = (self.reg(rn), self.reg(rm));
                let n = self.and(n, mask);
                let m = self.emit(IrOp::AndNot, &[m, mask]);
                let value = self.or(n, m);
                self.set(rd, value);
            }

            Op::Movw | Op::Movt => {
                unless_pc(&[rd])?;
                let value = bits(word, 16, 4) << 12 | bits(word, 0, 12);
                let value = if op == Op::Movw {
                    imm(value)
                } else {
                    let old = self.reg(rd);
                    let low = self.and(old, imm(0xFFFF));
                    self.or(low, imm(value << 16))
                };
                self.set(rd, value);
            }
            Op::Bfc | Op::Bfi => {
                let (msb, lsb) = (bits(word, 16, 5), bits(word, 7, 5));
                if rd == 15 || msb < lsb {
                    return unpredictable();
                }
                let mask = u32::MAX >> (31 - (msb - lsb)) << lsb;
                let old = self.reg(rd);
                let mut value = self.and(old, imm(!mask));
                if op == Op::Bfi {
                    let new = self.reg(rm);
                    let new = self.lsl(new, lsb);
                    let new = self.and(new, imm(mask));
                    value = self.or(value, new);
                }
                self.set(rd, value);
            }
            Op::Ubfx | Op::Sbfx => {
                let (more, lsb) = (bits(word, 16, 5), bits(word, 7, 5));
                if rd == 15 || rm == 15 || lsb + more > 31 {
                    return unpredictable();
                }
                let value = self.reg(rm);
                let top = self.lsl(value, 31 - lsb - more);
                let value = if op == Op::Ubfx { self.lsr(top, 31 - more) } else { self.asr(top, 31 - more) };
                self.set(rd, value);
            }
            _ => return self.vfp(op, &d),
        }
        Ok(())
    }

    fn data_processing(&mut self, op: Op, d: &DecodedOp) -> Lifted {
        let p = d.data_processing();
        let compares = matches!(op, Op::Tst | Op::Teq | Op::Cmp | Op::Cmn);
        let logical = matches!(op, Op::And | Op::Bic | Op::Eor | Op::Mov | Op::Mvn | Op::Orr | Op::Teq | Op::Tst);
        if let Operand2::ShiftByRegister { rm, rs, .. } = p.operand {
            unless_pc(&[p.rd, p.rn, rm, rs])?;
        }
        let to_pc = !compares && p.rd == 15;
        if to_pc && p.set_flags {
            return unpredictable(); // in user mode
        }
        let carry_out = p.set_flags && logical;
        let shifted = |this: &mut Self, shift: Shift, value, amount| {
            let op = IrOp::Shift { kind: kind(shift), carry_out };
            if carry_out { this.emit_flags(op, &[value, amount]) } else { this.emit(op, &[value, amount]) }
        };
        let a = match (op, p.operand) {
            (Op::Mov | Op::Mvn, _) => imm(0),
            (_, Operand2::Immediate { .. }) => self.base(p.rn),
            _ => self.reg(p.rn),
        };
        let b = match p.operand {
            Operand2::Immediate { value, rotated } => {
                if rotated && carry_out {
                    // C becomes the bit that is shifted out.
                    shifted(self, Shift::Lsr, imm(value >> 31), imm(1));
                }
                imm(value)
            }
            Operand2::ShiftByImmediate { rm, amount: 0, .. } => self.reg(rm),
            Operand2::ShiftByImmediate { rm, shift, amount } => {
                let value = self.reg(rm);
                shifted(self, shift, value, imm(amount))
            }
            Operand2::ShiftByRegister { rm, shift, rs } => {
                let (value, amount) = (self.reg(rm), self.reg(rs));
                let amount = self.emit(IrOp::ExtendByte { signed: false }, &[amount]);
                shifted(self, shift, value, amount)
            }
        };

        let value = match op {
            Op::And | Op::Tst => self.and(a, b),
            Op::Eor | Op::Teq => self.xor(a, b),
            Op::Orr => self.or(a, b),
            Op::Bic => self.emit(IrOp::AndNot, &[a, b]),
            Op::Mov => b,
            Op::Mvn => self.xor(b, imm(!0)),
            _ => {
                let (a, b) = if matches!(op, Op::Rsb | Op::Rsc) { (b, a) } else { (a, b) };
                let carry = matches!(op, Op::Adc | Op::Sbc | Op::Rsc);
                let adds = matches!(op, Op::Add | Op::Adc | Op::Cmn);
                let flags = p.set_flags;
                match (flags || carry, adds) {
                    (false, true) => self.add(a, b),
                    (false, false) => self.sub(a, b),
                    (_, adds) => {
                        let op = if adds { IrOp::Add { carry, flags } } else { IrOp::Sub { carry, flags } };
                        if flags { self.emit_flags(op, &[a, b]) } else { self.emit(op, &[a, b]) }
                    }
                }
            }
        };
        if logical && p.set_flags {
            self.set_nz(value);
        }
        if to_pc {
            // Thumb stays Thumb.
            let target = match self.at.thumb() {
                true => self.or(value, imm(1)),
                false if self.cx.config.alu_interworks => value,
                false => self.and(value, imm(!3)),
            };
            self.exchange(target, Terminal::Dynamic);
        } else if !compares {
            self.set(p.rd, value);
        }
        Ok(())
    }

    fn coprocessor_register(&mut self, op: Op, d: &DecodedOp) -> Lifted {
        let c = d.coprocessor();
        if c.number & 14 == 10 {
            return Err(Exception::Undefined);
        }
        if op == Op::Mcr && c.rd == 15 {
            return unpredictable();
        }
        if d.raw >> 28 == 15 {
            return Err(Exception::Undefined);
        }
        let own = c.number == 15 && c.op1 == 0;
        match (op, c.crn, c.crm, c.op2) {
            (Op::Mrc, 13, 0, 2 | 3) if own => {
                let value = self.emit(IrOp::CoprocessorRead, &[imm(c.op2)]);
                if c.rd == 15 {
                    self.emit_flags(IrOp::SetNzcv, &[value]);
                } else {
                    self.set(c.rd, value);
                }
            }
            (Op::Mcr, 13, 0, 2) if own => {
                let value = self.reg(c.rd);
                self.emit(IrOp::CoprocessorWrite, &[imm(c.op2), value]);
            }
            // Flush of the prefetch buffer and the two data barriers: the cores run in turns, so there is nothing to order.
            (Op::Mcr, 7, 5, 4) | (Op::Mcr, 7, 10, 4 | 5) if own => {}
            _ => self.interpret(None),
        }
        Ok(())
    }

    fn load_store(&mut self, op: Op, d: &DecodedOp) -> Lifted {
        let a = d.load_store();
        let (t, n, writes_back) = (a.rt, a.rn, a.index != Index::Offset);
        let pair = matches!(op, Op::Ldrd | Op::Strd);
        let m = if let Offset::Register { rm, .. } = a.offset { rm } else { 16 };
        if writes_back && (n == 15 || n == t || pair && n == t + 1)
            || m == 15
            || t == 15 && !matches!(op, Op::Ldr | Op::Str)
            || pair && (t % 2 == 1 || t == 14 || d.raw & (1 << 24 | 1 << 21) == 1 << 21)
            || op == Op::Ldrd && (m == t || m == t + 1)
        {
            return unpredictable();
        }

        let offset = match a.offset {
            Offset::Immediate(value) => imm(value),
            Offset::Register { rm, shift, amount } => {
                let value = self.reg(rm);
                self.shift(kind(shift), value, amount)
            }
        };
        let base = self.base(n);
        let moved = if a.add { self.add(base, offset) } else { self.sub(base, offset) };
        let address = if a.index == Index::Post { base } else { moved };
        // What is stored is never the register that changes here.
        if writes_back {
            self.set(n, moved);
        }

        let log2 = match op {
            Op::Ldrb | Op::Ldrsb | Op::Strb => 0,
            Op::Ldrh | Op::Ldrsh | Op::Strh => 1,
            _ => 2,
        };
        match op {
            Op::Str | Op::Strb | Op::Strh => {
                let value = self.reg(t);
                self.store(address, value, log2, false);
            }
            // Two words, in the order of the registers whatever that of their bytes is.
            Op::Strd => {
                let (low, high) = (self.reg(t), self.reg(t + 1));
                self.store(address, low, 2, false);
                let second = self.add(address, imm(4));
                self.store(second, high, 2, false);
            }
            Op::Ldrd => {
                let low = self.load(address, 2, false);
                let second = self.add(address, imm(4));
                let high = self.load(second, 2, false);
                self.set(t, low);
                self.set(t + 1, high);
            }
            _ => {
                let mut value = self.load(address, log2, false);
                match op {
                    Op::Ldrsb => value = self.emit(IrOp::ExtendByte { signed: true }, &[value]),
                    Op::Ldrsh => value = self.half(value, false),
                    _ => {}
                }
                if t == 15 {
                    let is_pop = n == 13 && a.index == Index::Post;
                    self.exchange(value, if is_pop { Terminal::Return } else { Terminal::Dynamic });
                } else {
                    self.set(t, value);
                }
            }
        }
        Ok(())
    }

    fn block_transfer(&mut self, op: Op, d: &DecodedOp) -> Lifted {
        let b = d.block_transfer();
        let loads = op == Op::Ldm;
        let listed = |index: usize| b.registers & 1 << index != 0;
        if b.rn == 15 || b.registers == 0 || loads && b.write_back && listed(b.rn) {
            return unpredictable();
        }
        let size = b.registers.count_ones() * 4;
        let base = self.reg(b.rn);
        let end = if b.add { self.add(base, imm(size)) } else { self.sub(base, imm(size)) };
        let mut address = if b.add { base } else { end };
        if b.before == b.add {
            address = self.add(address, imm(4));
        }
        let mut first = true;
        for index in (0..16).filter(|&index| listed(index)) {
            if !std::mem::take(&mut first) {
                address = self.add(address, imm(4));
            }
            if !loads {
                let value = self.reg(index);
                self.store(address, value, 2, false);
                continue;
            }
            let value = self.load(address, 2, false);
            if index < 15 {
                self.set(index, value);
                continue;
            }
            if b.write_back {
                self.set(b.rn, end);
            }
            self.exchange(value, if b.rn == 13 { Terminal::Return } else { Terminal::Dynamic });
            return Ok(());
        }
        if b.write_back {
            self.set(b.rn, end);
        }
        Ok(())
    }

    fn multiply(&mut self, op: Op, d: &DecodedOp) -> Lifted {
        let m = d.multiply();
        let long = matches!(op, Op::MulLong | Op::Umaal | Op::MulDualLong | Op::Smlalxy);
        unless_pc(&[m.rd, m.rs, m.rm])?;
        // Without an addend: `smuad`, `smusd`, `smmul` and `usad8`.
        let adds = m.ra != 15;
        if !adds && !(matches!(op, Op::MulDual | Op::Usad) || op == Op::MulHigh && !m.y) || long && m.rd == m.ra {
            return unpredictable();
        }

        let (rm, rs) = (self.reg(m.rm), self.reg(m.rs));
        // Multiplications without one have zeroes there.
        let is_product = matches!(op, Op::Mul | Op::Smulxy | Op::Smulwy);
        let addend = if adds && !is_product { self.reg(m.ra) } else { imm(0) };
        if long {
            let high = self.reg(m.rd);
            let value = self.multiply_long(op, d, [rm, rs], [addend, high]);
            self.set(m.ra, value[0]);
            self.set(m.rd, value[1]);
            return Ok(());
        }
        let value = match op {
            Op::Mul | Op::Mla | Op::Mls => {
                let product = self.mul(rm, rs);
                let value = match op {
                    Op::Mul => product,
                    Op::Mla => self.add(addend, product),
                    _ => self.sub(addend, product),
                };
                if op != Op::Mls && m.set_flags {
                    self.set_nz(value);
                }
                value
            }
            Op::Smlaxy | Op::Smulxy => {
                let (a, b) = (self.half(rm, m.x), self.half(rs, m.y));
                let product = self.mul(a, b);
                if op == Op::Smlaxy { self.add_noting_overflow(product, addend) } else { product }
            }
            Op::Smlawy | Op::Smulwy => {
                let half = self.half(rs, m.y);
                let [low, high] = self.product(rm, half, true);
                let (low, high) = (self.lsr(low, 16), self.lsl(high, 16));
                let product = self.or(low, high);
                if op == Op::Smlawy { self.add_noting_overflow(product, addend) } else { product }
            }
            Op::MulDual => {
                let [low, high] = self.half_products(rm, rs, m.x);
                // The difference of two products has room.
                let value = if m.y { self.sub(low, high) } else { self.add_noting_overflow(low, high) };
                if adds { self.add_noting_overflow(value, addend) } else { value }
            }
            Op::MulHigh => {
                let [mut low, mut high] = self.product(rm, rs, true);
                if m.y {
                    // The addend is the upper word of what the product is taken from.
                    let borrows_not = self.is_zero(low);
                    let borrows = self.xor(borrows_not, imm(1));
                    low = self.sub(imm(0), low);
                    high = self.sub(addend, high);
                    high = self.sub(high, borrows);
                } else if adds {
                    high = self.add(high, addend);
                }
                if m.x {
                    let half = self.lsr(low, 31);
                    high = self.add(high, half);
                }
                high
            }
            _ => {
                // One of the two differences of each byte is 0 if it cannot go below that.
                let subtract =
                    IrOp::PackedAdd { half: false, signed: false, saturate: true, halving: false, subtract: true };
                let (a, b) = (self.emit(subtract, &[rm, rs]), self.emit(subtract, &[rs, rm]));
                let bytes = self.or(a, b);
                let even = self.and(bytes, imm(0x00FF_00FF));
                let odd = self.lsr(bytes, 8);
                let odd = self.and(odd, imm(0x00FF_00FF));
                let sums = self.add(even, odd);
                let high = self.lsr(sums, 16);
                let sum = self.add(sums, high);
                let sum = self.and(sum, imm(0xFFFF));
                self.add(sum, addend)
            }
        };
        self.set(m.rd, value);
        Ok(())
    }

    /// The instructions with a result of two words, low and high. `addend` is what the registers of the result hold.
    fn multiply_long(&mut self, op: Op, d: &DecodedOp, [rm, rs]: [Operand; 2], addend: [Operand; 2]) -> [Operand; 2] {
        let m = d.multiply();
        match op {
            Op::MulLong => {
                let (signed, accumulates) = (d.raw & 1 << 22 != 0, d.raw & 1 << 21 != 0);
                let mut value = self.product(rm, rs, signed);
                if accumulates {
                    value = self.add_long(value, addend);
                }
                if m.set_flags {
                    // A word that has N and Z of both.
                    let [low, high] = value;
                    let (half, bit) = (self.lsr(low, 1), self.and(low, imm(1)));
                    let low = self.or(half, bit);
                    let both = self.or(high, low);
                    self.set_nz(both);
                }
                value
            }
            // This one cannot overflow.
            Op::Umaal => {
                let product = self.product(rm, rs, false);
                let value = self.add_long(product, [addend[0], imm(0)]);
                self.add_long(value, [addend[1], imm(0)])
            }
            Op::Smlalxy => {
                let (a, b) = (self.half(rm, m.x), self.half(rs, m.y));
                let product = self.mul(a, b);
                let sign = self.asr(product, 31);
                self.add_long([product, sign], addend)
            }
            _ => {
                let [low, mut high] = self.half_products(rm, rs, m.x);
                if m.y {
                    // A product of halfwords is never the lowest number.
                    high = self.sub(imm(0), high);
                }
                let signs = [self.asr(low, 31), self.asr(high, 31)];
                let value = self.add_long([low, signs[0]], addend);
                self.add_long(value, [high, signs[1]])
            }
        }
    }

    fn product(&mut self, a: Operand, b: Operand, signed: bool) -> [Operand; 2] {
        [self.mul(a, b), self.emit(IrOp::Mul { long: true, signed }, &[a, b])]
    }
    /// Of the low and of the high halfwords, those of `b` exchanged first if it says so.
    fn half_products(&mut self, a: Operand, b: Operand, exchange: bool) -> [Operand; 2] {
        [false, true].map(|high| {
            let (a, b) = (self.half(a, high), self.half(b, high != exchange));
            self.mul(a, b)
        })
    }
    /// A halfword with its sign.
    fn half(&mut self, value: Operand, high: bool) -> Operand {
        if high { self.asr(value, 16) } else { self.emit(IrOp::ExtendHalf { signed: true }, &[value]) }
    }
    /// The bits of `low` where the mask has ones, else those of `high`.
    fn merge(&mut self, low: Operand, high: Operand, mask: u32) -> Operand {
        let (low, high) = (self.and(low, imm(mask)), self.and(high, imm(!mask)));
        self.or(low, high)
    }
    fn pack(&mut self, low: Operand, high: Operand) -> Operand {
        let high = self.lsl(high, 16);
        self.merge(low, high, 0xFFFF)
    }

    /// Where a sum carries out of a bit. For a difference `b` is the complement.
    fn carries(&mut self, a: Operand, b: Operand, sum: Operand) -> Operand {
        let (both, any) = (self.and(a, b), self.or(a, b));
        let lost = self.emit(IrOp::AndNot, &[any, sum]);
        self.or(both, lost)
    }
    fn add_long(&mut self, a: [Operand; 2], b: [Operand; 2]) -> [Operand; 2] {
        let low = self.add(a[0], b[0]);
        let carries = self.carries(a[0], b[0], low);
        let carry = self.lsr(carries, 31);
        let high = self.add(a[1], b[1]);
        [low, self.add(high, carry)]
    }

    /// 1 if a sum or difference went over, and then Q is set.
    fn overflow(&mut self, a: Operand, b: Operand, result: Operand, subtract: bool) -> Operand {
        let changed = self.xor(a, result);
        let other = if subtract { self.xor(a, b) } else { self.xor(b, result) };
        let sign = self.and(changed, other);
        let overflow = self.lsr(sign, 31);
        self.emit(IrOp::SetQ, &[overflow]);
        overflow
    }
    fn add_noting_overflow(&mut self, a: Operand, b: Operand) -> Operand {
        let sum = self.add(a, b);
        self.overflow(a, b, sum, false);
        sum
    }
    fn saturating_add(&mut self, a: Operand, b: Operand, subtract: bool) -> Operand {
        let result = if subtract { self.sub(a, b) } else { self.add(a, b) };
        let overflow = self.overflow(a, b, result, subtract);
        // It went over on the side that `a` is on.
        let sign = self.asr(a, 31);
        let end = self.xor(sign, imm(0x7FFF_FFFF));
        let mask = self.sub(imm(0), overflow);
        let change = self.xor(result, end);
        let change = self.and(change, mask);
        self.xor(result, change)
    }
    /// `field` is that of the instruction: for the signed ones the width is one more.
    fn saturate(&mut self, value: Operand, field: u32, signed: bool) -> Operand {
        let result = self.emit(IrOp::Saturate { signed }, &[value, imm(field + u32::from(signed))]);
        let change = self.xor(value, result);
        let same = self.is_zero(change);
        let saturated = self.xor(same, imm(1));
        self.emit(IrOp::SetQ, &[saturated]);
        result
    }

    fn extend(&mut self, d: &DecodedOp) -> Lifted {
        let (n, rd) = (d.rn(), d.rd());
        unless_pc(&[rd, d.rm()])?;
        let signed = d.raw & 1 << 22 == 0;
        let value = self.reg(d.rm());
        let value = self.shift(ShiftKind::Ror, value, d.rotation());
        let halves =
            |subtract| IrOp::PackedAdd { half: true, signed: false, saturate: false, halving: false, subtract };
        let two = bits(d.raw, 20, 2) == 0;
        let mut value = match bits(d.raw, 20, 2) {
            0 => {
                let value = self.and(value, imm(0x00FF_00FF));
                if signed {
                    let value = self.xor(value, imm(0x0080_0080));
                    self.emit(halves(true), &[value, imm(0x0080_0080)])
                } else {
                    value
                }
            }
            2 => self.emit(IrOp::ExtendByte { signed }, &[value]),
            _ => self.emit(IrOp::ExtendHalf { signed }, &[value]),
        };
        if n != 15 {
            let base = self.reg(n);
            value = if two { self.emit(halves(false), &[base, value]) } else { self.add(base, value) };
        }
        self.set(rd, value);
        Ok(())
    }

    fn parallel(&mut self, d: &DecodedOp) -> Lifted {
        unless_pc(&[d.rd(), d.rn(), d.rm()])?;
        let (family, operation) = (bits(d.raw, 20, 3), bits(d.raw, 5, 3));
        let (half, signed) = (operation < 4, family < 4);
        let (n, mut m) = (self.reg(d.rn()), self.reg(d.rm()));
        let one = |this: &mut Self, subtract: bool, m: Operand| {
            let op = IrOp::PackedAdd { half, signed, saturate: family & 3 == 2, halving: family & 3 == 3, subtract };
            let value = this.emit(op, &[n, m]);
            // In the highest bit of each lane whether it carries or, with a sign, is not negative with one bit more.
            let greater = (family & 3 == 1).then(|| {
                let m = if subtract { this.xor(m, imm(!0)) } else { m };
                let carries = this.carries(n, m, value);
                if !signed {
                    return carries;
                }
                let signs = this.xor(n, m);
                let negative = this.xor(signs, carries);
                this.xor(negative, imm(!0))
            });
            (value, greater)
        };
        let (value, greater) = match operation {
            1 | 2 => {
                m = self.shift(ShiftKind::Ror, m, 16);
                let (sum, difference) = (one(self, false, m), one(self, true, m));
                let (low, high) = if operation == 1 { (difference, sum) } else { (sum, difference) };
                let greater = low.1.zip(high.1).map(|(low, high)| self.merge(low, high, 0xFFFF));
                (self.merge(low.0, high.0, 0xFFFF), greater)
            }
            _ => one(self, operation & 3 == 3, m),
        };
        self.set(d.rd(), value);
        if let Some(greater) = greater {
            // One bit of each lane next to each other, and for halfwords each twice.
            let ge = if half {
                let bits = self.lsr(greater, 15);
                let bits = self.and(bits, imm(0x0001_0001));
                let more = self.lsr(bits, 14);
                let bits = self.or(bits, more);
                let bits = self.and(bits, imm(0b0101));
                self.mul(bits, imm(3))
            } else {
                let bits = self.lsr(greater, 7);
                let bits = self.and(bits, imm(0x0101_0101));
                let bits = self.mul(bits, imm(0x0102_0408));
                self.lsr(bits, 24)
            };
            self.emit(IrOp::SetGe, &[ge]);
        }
        Ok(())
    }
}
