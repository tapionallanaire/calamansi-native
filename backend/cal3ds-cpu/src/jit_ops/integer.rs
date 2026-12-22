// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: arithmetic, logic and shifts.

use super::{Args, Emitter, TMP0, TMP1, TMP2};
use crate::jit_asm::assembler::{AddSub, HostShift, Logic, ZR, bit_imm, cond, is_add_sub_imm};
use crate::jit_asm::host_reg;
use crate::jit_ir::{IrOp, Operand, ShiftKind};

/// Where the carry of a shift by a known amount comes from.
enum Carry {
    Stays,
    Bit(u32),
    Clear,
}

fn host_shift(kind: ShiftKind) -> HostShift {
    match kind {
        ShiftKind::Lsl => HostShift::Lsl,
        ShiftKind::Lsr => HostShift::Lsr,
        ShiftKind::Asr => HostShift::Asr,
        ShiftKind::Ror => HostShift::Ror,
        ShiftKind::Rrx => unreachable!("a shift of its own"),
    }
}

/// The number, if the argument is one.
fn number(arg: Option<Operand>) -> Option<u32> {
    match arg {
        Some(Operand::Imm(value)) => Some(value as u32),
        _ => None,
    }
}

impl<'a> Emitter<'a> {
    pub(super) fn integer_step(&mut self, op: IrOp, args: &Args) {
        let d = self.d();
        match op {
            IrOp::Add { carry: false, flags } => self.add_sub(false, flags, args),
            IrOp::Sub { carry: false, flags } => self.add_sub(true, flags, args),
            IrOp::Add { carry: true, flags } => self.add_sub_carry(false, flags, args),
            IrOp::Sub { carry: true, flags } => self.add_sub_carry(true, flags, args),
            IrOp::Mul { long, signed } => {
                let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1));
                if long {
                    self.mul_long(signed, d, a, b);
                    self.code.lsr_x(d, d, 32);
                } else {
                    self.code.madd(d, a, b, ZR);
                }
                self.done_x(false, d);
            }
            IrOp::And => self.logic(Logic::And, false, args),
            IrOp::Or => self.logic(Logic::Orr, false, args),
            IrOp::Xor => self.logic(Logic::Eor, false, args),
            IrOp::AndNot => self.logic(Logic::And, true, args),
            IrOp::Shift { kind: ShiftKind::Rrx, carry_out } => {
                let value = self.x(args[0], false, TMP0);
                self.carry_to(TMP2);
                if carry_out {
                    // Before the result, which may go where the value is
                    self.set_carry(value);
                }
                self.code.extr(d, TMP2, value, 1);
                self.done_x(false, d);
            }
            IrOp::Shift { kind, carry_out } => match number(args[1]) {
                Some(amount) => self.shift_by_number(kind, amount & 0xFF, carry_out, args),
                None => self.shift_by_register(kind, carry_out, args),
            },
            IrOp::ExtendByte { signed } => self.extend(8, signed, args),
            IrOp::ExtendHalf { signed } => self.extend(16, signed, args),
            IrOp::ByteReverse | IrOp::HalfReverse | IrOp::CountLeadingZeros => {
                let value = self.x(args[0], false, TMP0);
                match op {
                    IrOp::ByteReverse => self.code.rev(d, value),
                    IrOp::HalfReverse => self.code.rev16(d, value),
                    _ => self.code.clz(d, value),
                }
                self.done_x(false, d);
            }
            IrOp::Saturate { signed } => {
                let bits = number(args[1]).expect("the number of bits is known");
                self.saturate(signed, bits, false, args[0]);
            }
            _ => unreachable!("{op:?} is not arithmetic"),
        }
    }

    pub(super) fn more_integer(&mut self, op: IrOp, args: &Args) {
        let d = self.d();
        match op {
            IrOp::Overflow { subtract } => {
                let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1));
                self.use_flags();
                self.code.add_sub_reg(AddSub { sub: subtract, ..AddSub::ADDS }, ZR, a, b, HostShift::Lsl, 0);
                self.set_if(d, cond::VS);
                self.done_x(false, d);
            }
            IrOp::SaturatedAdd { subtract } => {
                let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1));
                self.use_flags();
                self.code.add_sub_reg(AddSub { sub: subtract, ..AddSub::ADDS }, TMP2, a, b, HostShift::Lsl, 0);
                // The sign is the wrong one if it was too much: the furthest number on the other side
                self.code.shift_imm(TMP1, TMP2, HostShift::Asr, 31);
                self.code.logic_imm(Logic::Eor, TMP1, TMP1, bit_imm(1 << 31).expect("one bit"));
                self.code.csel(TMP2, TMP1, TMP2, cond::VS);
                self.or_q_if(cond::VS);
                self.done_x(false, TMP2);
            }
            IrOp::MulLong { signed } => {
                let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1));
                self.mul_long(signed, d, a, b);
                self.done_x(true, d);
            }
            IrOp::SaturateNoted { signed } => {
                let bits = number(args[1]).expect("the number of bits is known");
                self.saturate(signed, bits, true, args[0]);
            }
            IrOp::Divide { signed } => {
                // By zero both processors make a zero of it
                let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1));
                self.code.word(0x1AC0_0800 | (signed as u32) << 10 | (b as u32) << 16 | (a as u32) << 5 | d as u32);
                self.done_x(false, d);
            }
            IrOp::IsZero { wide } => {
                let value = self.x(args[0], wide, TMP0);
                self.use_flags();
                let value = self.not_sp(value);
                self.code.add_sub_imm(AddSub { wide, ..AddSub::SUBS }, ZR, value, 0);
                self.set_if(d, cond::EQ);
                self.done_x(false, d);
            }
            IrOp::Bit => {
                let bit = number(args[1]).expect("which bit is known");
                let value = self.x(args[0], bit > 31, TMP0);
                self.code.ubfm(true, d, value, bit, bit);
                self.done_x(false, d);
            }
            IrOp::Widen { signed } => {
                let value = self.x(args[0], false, TMP0);
                if signed {
                    self.code.sbfm(true, d, value, 0, 31)
                } else {
                    self.code.mov(d, value)
                }
                self.done_x(true, d);
            }
            IrOp::Pack => {
                let low = self.x(args[0], false, TMP0);
                let high = self.x(args[1], false, TMP1);
                if low != TMP0 {
                    self.code.mov(TMP0, low);
                }
                self.code.bfi(true, TMP0, high, 32, 32);
                self.done_x(true, TMP0);
            }
            IrOp::LowWord => {
                let value = self.x(args[0], false, TMP0);
                self.done_x(false, value);
            }
            IrOp::HighWord => {
                let value = self.x(args[0], true, TMP0);
                self.code.lsr_x(d, value, 32);
                self.done_x(false, d);
            }
            IrOp::AddLong | IrOp::SubLong => {
                let op = if op == IrOp::AddLong { AddSub::ADD } else { AddSub::SUB };
                let (a, b) = (self.x(args[0], true, TMP0), self.x(args[1], true, TMP1));
                self.code.add_sub_reg(op.x(), d, a, b, HostShift::Lsl, 0);
                self.done_x(true, d);
            }
            IrOp::ShiftLong { kind } => self.shift_long(kind, args),
            IrOp::ByteReverseLong => {
                let value = self.x(args[0], true, TMP0);
                self.code.word(0xDAC0_0C00 | (value as u32) << 5 | d as u32);
                self.done_x(true, d);
            }
            _ => unreachable!("{op:?} is not arithmetic"),
        }
    }

    /// An addition of an immediate takes [`ZR`] for the stack pointer.
    fn not_sp(&mut self, register: u8) -> u8 {
        if register != ZR {
            return register;
        }
        self.code.mov_imm(TMP0, 0);
        TMP0
    }

    /// Where an addition that sets flags puts its result.
    fn d_or_nowhere(&self, flags: bool) -> u8 {
        if flags && self.result().is_none() { ZR } else { self.d() }
    }

    fn add_sub(&mut self, subtract: bool, flags: bool, args: &Args) {
        let a = self.x(args[0], false, TMP0);
        let op = |sub| AddSub { wide: false, sub, flags };
        let d = self.d_or_nowhere(flags);
        match number(args[1]) {
            Some(b) if is_add_sub_imm(b) => {
                let a = self.not_sp(a);
                self.code.add_sub_imm(op(subtract), d, a, b);
            }
            // The other operation with the other number sets the same flags, but for 0 and the most negative number:
            // the first is taken above, the second does not fit
            Some(b) if is_add_sub_imm(b.wrapping_neg()) => {
                let a = self.not_sp(a);
                self.code.add_sub_imm(op(!subtract), d, a, b.wrapping_neg());
            }
            _ => {
                let b = self.x(args[1], false, TMP1);
                self.code.add_sub_reg(op(subtract), d, a, b, HostShift::Lsl, 0);
            }
        }
        if flags {
            self.host_flags_are_guest_flags();
        }
        self.done_x(false, d);
    }

    fn add_sub_carry(&mut self, subtract: bool, flags: bool, args: &Args) {
        let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1));
        match args[2] {
            None => self.flags_to_host(),
            Some(Operand::Imm(carry)) => {
                self.use_flags();
                // 0 - 0 does not borrow, 0 + 0 does not carry
                let op = AddSub { sub: carry & 1 != 0, ..AddSub::ADDS };
                self.code.add_sub_reg(op, ZR, ZR, ZR, HostShift::Lsl, 0);
            }
            carry => {
                let carry = self.x(carry, false, TMP2);
                self.use_flags();
                self.code.add_sub_imm(AddSub::SUBS, ZR, carry, 1);
            }
        }
        let d = self.d_or_nowhere(flags);
        self.code.adc_sbc(AddSub { wide: false, sub: subtract, flags }, d, a, b);
        if flags {
            self.host_flags_are_guest_flags();
        }
        self.done_x(false, d);
    }

    fn logic(&mut self, op: Logic, invert: bool, args: &Args) {
        let d = self.d();
        let a = self.x(args[0], false, TMP0);
        let encoded = number(args[1]).and_then(|b| bit_imm(if invert { !b } else { b }));
        if let Some(encoded) = encoded {
            self.code.logic_imm(op, d, a, encoded);
        } else if op == Logic::Eor && number(args[1]) == Some(!0) {
            self.code.logic_reg(Logic::Orr, true, d, ZR, a, HostShift::Lsl, 0);
        } else {
            let b = self.x(args[1], false, TMP1);
            self.code.logic_reg(op, invert, d, a, b, HostShift::Lsl, 0);
        }
        self.done_x(false, d);
    }

    fn extend(&mut self, bits: u32, signed: bool, args: &Args) {
        let d = self.d();
        let value = self.x(args[0], false, TMP0);
        if signed {
            self.code.sbfx(d, value, 0, bits)
        } else {
            self.code.ubfx(d, value, 0, bits)
        }
        self.done_x(false, d);
    }

    fn shift_by_number(&mut self, kind: ShiftKind, amount: u32, carry_out: bool, args: &Args) {
        let value = self.x(args[0], false, TMP0);
        let d = self.d();
        if carry_out {
            let carry = match (kind, amount) {
                (_, 0) => Carry::Stays,
                (ShiftKind::Lsl, 1..=32) => Carry::Bit(32 - amount),
                (ShiftKind::Lsr, 1..=32) => Carry::Bit(amount - 1),
                (ShiftKind::Asr, _) => Carry::Bit(amount.min(32) - 1),
                (ShiftKind::Ror, _) => Carry::Bit((amount - 1) & 31),
                _ => Carry::Clear,
            };
            // Before the result, which may go where the value is
            match carry {
                Carry::Stays => {}
                Carry::Bit(bit) => {
                    self.code.ubfx(TMP1, value, bit, 1);
                    self.set_carry(TMP1);
                }
                Carry::Clear => self.set_carry(ZR),
            }
        }
        match kind {
            ShiftKind::Lsl | ShiftKind::Lsr if amount > 31 => self.code.mov(d, ZR),
            ShiftKind::Asr => self.code.shift_imm(d, value, HostShift::Asr, amount.min(31)),
            _ => self.code.shift_imm(d, value, host_shift(kind), amount & 31),
        }
        self.done_x(false, d);
    }

    /// The guest looks at 8 bits of the amount and the host at 5 or 6.
    fn shift_by_register(&mut self, kind: ShiftKind, carry_out: bool, args: &Args) {
        let value = self.x(args[0], false, TMP0);
        let amount = self.x(args[1], false, TMP1);
        if kind == ShiftKind::Ror {
            self.rotate_by_register(carry_out, value, amount);
            return;
        }
        if carry_out {
            self.flags_to_register();
        }
        self.use_flags();
        // On 64 bits, with the carry there was just behind the value: the last bit that leaves the value takes its
        // place, and an amount of 0 leaves it there. More than 63 is as good as 63.
        let carry_at = if kind == ShiftKind::Lsl {
            self.code.mov(TMP2, value);
            32
        } else {
            self.code.ubfm(true, TMP2, value, 32, 31);
            31
        };
        self.code.ubfx(TMP1, amount, 0, 8);
        if carry_out {
            self.code.ubfx(TMP0, host_reg::NZCV, 29, 1);
            self.code.bfi(true, TMP2, TMP0, carry_at, 1);
        }
        self.code.mov_imm(TMP0, 63);
        self.code.add_sub_imm(AddSub::SUBS, ZR, TMP1, 63);
        self.code.csel(TMP1, TMP1, TMP0, cond::LS);
        self.code.shift_reg(true, TMP2, TMP2, TMP1, host_shift(kind));
        if carry_out {
            self.code.lsr_x(TMP1, TMP2, carry_at);
            self.set_carry(TMP1);
        }
        if kind != ShiftKind::Lsl {
            self.code.lsr_x(TMP2, TMP2, 32);
        }
        self.done_x(false, TMP2);
    }

    /// Only an amount of 0 leaves the carry; for other multiples of 32 it is the top bit, as for all the rest.
    fn rotate_by_register(&mut self, carry_out: bool, value: u8, amount: u8) {
        self.code.shift_reg(false, TMP2, value, amount, HostShift::Ror);
        if carry_out {
            self.flags_to_register();
            self.use_flags();
            self.code.logic_imm(Logic::Ands, ZR, amount, bit_imm(0xFF).expect("a run of ones"));
            self.code.ubfx(TMP0, host_reg::NZCV, 29, 1);
            self.code.shift_imm(TMP1, TMP2, HostShift::Lsr, 31);
            self.code.csel(TMP1, TMP0, TMP1, cond::EQ);
            self.set_carry(TMP1);
        }
        self.done_x(false, TMP2);
    }

    fn shift_long(&mut self, kind: ShiftKind, args: &Args) {
        let value = self.x(args[0], true, TMP0);
        let d = self.d();
        if let Some(amount) = number(args[1]) {
            match (kind, amount & 0xFF) {
                (ShiftKind::Lsl | ShiftKind::Lsr, 64..) => self.code.mov(d, ZR),
                (ShiftKind::Lsl, amount) => self.code.ubfm(true, d, value, (64 - amount) & 63, 63 - amount),
                (ShiftKind::Lsr, amount) => self.code.lsr_x(d, value, amount),
                (ShiftKind::Asr, amount) => self.code.asr_x(d, value, amount.min(63)),
                (_, amount) => {
                    self.code.mov_imm(TMP1, amount & 63);
                    self.code.shift_reg(true, d, value, TMP1, HostShift::Ror);
                }
            }
            self.done_x(true, d);
            return;
        }
        let amount = self.x(args[1], false, TMP1);
        if kind == ShiftKind::Ror {
            self.code.shift_reg(true, TMP2, value, amount, HostShift::Ror);
        } else {
            self.code.ubfx(TMP1, amount, 0, 8);
            self.use_flags();
            self.code.add_sub_imm(AddSub::SUBS, ZR, TMP1, 63);
            if kind == ShiftKind::Asr {
                self.code.mov_imm(TMP2, 63);
                self.code.csel(TMP1, TMP1, TMP2, cond::LS);
                self.code.shift_reg(true, TMP2, value, TMP1, HostShift::Asr);
            } else {
                self.code.shift_reg(true, TMP2, value, TMP1, host_shift(kind));
                self.code.csel_x(TMP2, TMP2, ZR, cond::LS);
            }
        }
        self.done_x(true, TMP2);
    }

    /// To 1 to 32 bits with a sign or 0 to 31 without.
    fn mul_long(&mut self, signed: bool, d: u8, a: u8, b: u8) {
        if signed {
            self.code.smaddl(d, a, b, ZR);
        } else {
            self.code.umaddl(d, a, b, ZR);
        }
    }

    fn saturate(&mut self, signed: bool, bits: u32, notes: bool, value: Option<Operand>) {
        let value = self.x(value, false, TMP0);
        if signed && bits == 32 {
            self.done_x(false, value);
            return;
        }
        self.use_flags();
        if signed {
            assert!((1..32).contains(&bits), "a signed number of {bits} bits");
            self.code.sbfx(TMP2, value, 0, bits);
            self.code.mov_imm(TMP1, (1 << (bits - 1)) - 1);
            self.code.logic_reg(Logic::Eor, false, TMP1, TMP1, value, HostShift::Asr, 31);
            self.code.add_sub_reg(AddSub::SUBS, ZR, TMP2, value, HostShift::Lsl, 0);
            self.code.csel(TMP2, TMP2, TMP1, cond::EQ);
            if notes {
                self.or_q_if(cond::NE);
            }
        } else {
            assert!(bits < 32, "an unsigned number of {bits} bits");
            self.code.mov_imm(TMP1, (1 << bits) - 1);
            self.code.add_sub_reg(AddSub::SUBS, ZR, value, TMP1, HostShift::Lsl, 0);
            // Negative numbers are above it as well, and become 0
            self.code.logic_reg(Logic::And, true, TMP1, TMP1, value, HostShift::Asr, 31);
            self.code.csel(TMP2, value, TMP1, cond::LS);
            if notes {
                self.or_q_if(cond::HI);
            }
        }
        self.done_x(false, TMP2);
    }
}
