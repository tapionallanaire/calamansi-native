// SPDX-License-Identifier: GPL-3.0-or-later
//! Data processing, multiplies and branches.

use super::flags::{CARRY, OVERFLOW, add_with_carry, nz, shift, shift_by_immediate, subtract};
use super::{CPSR_Q, FastFrame, Handlers, conditional};
use crate::fast_decode::{CARRY_IS_BIT_31, FastOp, IMM_INVERTED, NO_REG};

impl FastFrame<'_, '_> {
    /// The second operand with the shifter's carry.
    #[inline(always)]
    fn operand_carry(&self, op: &FastOp) -> (u32, bool) {
        let carry = self.carry();
        if op.rm == NO_REG {
            let carry = if op.flags & CARRY_IS_BIT_31 == 0 {
                carry
            } else {
                (op.imm >> 31 != 0) != (op.flags & IMM_INVERTED != 0)
            };
            return (op.imm, carry);
        }
        let value = self.reg(op.rm);
        if op.rs == NO_REG {
            shift_by_immediate(value, op.shift, op.amount, carry)
        } else {
            shift(value, op.shift, self.reg(op.rs) & 0xFF, carry)
        }
    }
    #[inline(always)]
    fn operand(&self, op: &FastOp) -> u32 {
        self.operand_carry(op).0
    }

    /// Writes the result. The PC as `rd` makes it a branch.
    #[inline(always)]
    fn put(&mut self, op: &FastOp, value: u32) -> usize {
        self.set_reg(op.rd, value);
        if op.rd == 15 { self.branch_exchange(op, value) } else { 1 }
    }
    #[inline(always)]
    fn put_flags(&mut self, op: &FastOp, (value, nzcv): (u32, u32)) -> usize {
        self.nzcv = nzcv;
        self.put(op, value)
    }

    /// A bitwise operation: carry comes from the shifter and overflow stays.
    #[inline(always)]
    fn logical(&self, op: &FastOp, f: impl Fn(u32, u32) -> u32) -> (u32, u32) {
        let (operand, carry) = self.operand_carry(op);
        let result = f(self.reg(op.rn), operand);
        (result, nz(result) | if carry { CARRY } else { 0 } | self.nzcv & OVERFLOW)
    }

    /// N and Z of a product; the others stay.
    #[inline(always)]
    fn put_product(&mut self, op: &FastOp, result: u32, sets_flags: bool) {
        self.set_reg(op.rd, result);
        if sets_flags {
            self.nzcv = nz(result) | self.nzcv & (CARRY | OVERFLOW);
        }
    }
    #[inline(always)]
    fn put_long(&mut self, op: &FastOp, result: u64, sets_flags: bool) {
        self.set_reg(op.rd, result as u32);
        self.set_reg(op.rn, (result >> 32) as u32);
        if sets_flags {
            // One word with the sign, and 0 only if all of it is.
            let word = (result >> 32) as u32 | u32::from(result as u32 != 0);
            self.nzcv = nz(word) | self.nzcv & (CARRY | OVERFLOW);
        }
    }
    #[inline(always)]
    fn long(&self, op: &FastOp) -> u64 {
        u64::from(self.reg(op.rn)) << 32 | u64::from(self.reg(op.rd))
    }
    #[inline(always)]
    fn product(&self, op: &FastOp) -> u32 {
        self.reg(op.rm).wrapping_mul(self.reg(op.rs))
    }
    #[inline(always)]
    fn unsigned_product(&self, op: &FastOp) -> u64 {
        u64::from(self.reg(op.rm)) * u64::from(self.reg(op.rs))
    }
    #[inline(always)]
    fn signed_product(&self, op: &FastOp) -> u64 {
        (i64::from(self.reg(op.rm) as i32) * i64::from(self.reg(op.rs) as i32)) as u64
    }

    /// The half of `rs` that the op chooses.
    fn half_rs(&self, op: &FastOp) -> i32 {
        half(self.reg(op.rs), op.flags & 2 != 0)
    }
    fn product_of_halves(&self, op: &FastOp) -> i32 {
        half(self.reg(op.rm), op.flags & 1 != 0) * self.half_rs(op)
    }
    /// `rm` times a half of `rs`, without the lowest 16 bits.
    fn product_with_half(&self, op: &FastOp) -> i32 {
        ((i64::from(self.reg(op.rm) as i32) * i64::from(self.half_rs(op))) >> 16) as i32
    }
    /// Adds `rn`. If that overflows, the result wraps and Q is set.
    fn accumulate(&mut self, op: &FastOp, product: i32) {
        let (result, overflow) = product.overflowing_add(self.reg(op.rn) as i32);
        if overflow {
            self.state.ctx.cpsr |= CPSR_Q;
        }
        self.set_reg(op.rd, result as u32);
    }
}

fn half(value: u32, high: bool) -> i32 {
    i32::from(if high { value >> 16 } else { value } as i16)
}

pub(super) fn install(table: &mut Handlers) {
    conditional! { table, |f, op|
        And => f.put(op, f.reg(op.rn) & f.operand(op)),
        Eor => f.put(op, f.reg(op.rn) ^ f.operand(op)),
        Sub => f.put(op, f.reg(op.rn).wrapping_sub(f.operand(op))),
        Rsb => f.put(op, f.operand(op).wrapping_sub(f.reg(op.rn))),
        Add => f.put(op, f.reg(op.rn).wrapping_add(f.operand(op))),
        Adc => f.put(op, add_with_carry(f.reg(op.rn), f.operand(op), f.carry()).0),
        Sbc => f.put(op, add_with_carry(f.reg(op.rn), !f.operand(op), f.carry()).0),
        Rsc => f.put(op, add_with_carry(f.operand(op), !f.reg(op.rn), f.carry()).0),
        Orr => f.put(op, f.reg(op.rn) | f.operand(op)),
        Mov => f.put(op, f.operand(op)),
        Bic => f.put(op, f.reg(op.rn) & !f.operand(op)),
        Mvn => f.put(op, !f.operand(op)),

        Tst => f.nzcv = f.logical(op, |a, b| a & b).1,
        Teq => f.nzcv = f.logical(op, |a, b| a ^ b).1,
        Cmp => f.nzcv = subtract(f.reg(op.rn), f.operand(op)).1,
        Cmn => f.nzcv = add_with_carry(f.reg(op.rn), f.operand(op), false).1,

        AndS => f.put_flags(op, f.logical(op, |a, b| a & b)),
        EorS => f.put_flags(op, f.logical(op, |a, b| a ^ b)),
        SubS => f.put_flags(op, subtract(f.reg(op.rn), f.operand(op))),
        RsbS => f.put_flags(op, subtract(f.operand(op), f.reg(op.rn))),
        AddS => f.put_flags(op, add_with_carry(f.reg(op.rn), f.operand(op), false)),
        AdcS => f.put_flags(op, add_with_carry(f.reg(op.rn), f.operand(op), f.carry())),
        SbcS => f.put_flags(op, add_with_carry(f.reg(op.rn), !f.operand(op), f.carry())),
        RscS => f.put_flags(op, add_with_carry(f.operand(op), !f.reg(op.rn), f.carry())),
        OrrS => f.put_flags(op, f.logical(op, |a, b| a | b)),
        MovS => f.put_flags(op, f.logical(op, |_, b| b)),
        BicS => f.put_flags(op, f.logical(op, |a, b| a & !b)),
        MvnS => f.put_flags(op, f.logical(op, |_, b| !b)),

        Mul => f.put_product(op, f.product(op), false),
        MulS => f.put_product(op, f.product(op), true),
        Mla => f.put_product(op, f.product(op).wrapping_add(f.reg(op.rn)), false),
        MlaS => f.put_product(op, f.product(op).wrapping_add(f.reg(op.rn)), true),
        Umull => f.put_long(op, f.unsigned_product(op), false),
        UmullS => f.put_long(op, f.unsigned_product(op), true),
        Umlal => f.put_long(op, f.unsigned_product(op).wrapping_add(f.long(op)), false),
        UmlalS => f.put_long(op, f.unsigned_product(op).wrapping_add(f.long(op)), true),
        Smull => f.put_long(op, f.signed_product(op), false),
        SmullS => f.put_long(op, f.signed_product(op), true),
        Smlal => f.put_long(op, f.signed_product(op).wrapping_add(f.long(op)), false),
        SmlalS => f.put_long(op, f.signed_product(op).wrapping_add(f.long(op)), true),

        Smulxy => f.set_reg(op.rd, f.product_of_halves(op) as u32),
        Smlaxy => f.accumulate(op, f.product_of_halves(op)),
        Smulwy => f.set_reg(op.rd, f.product_with_half(op) as u32),
        Smlawy => f.accumulate(op, f.product_with_half(op)),
        Smlalxy => f.put_long(op, f.long(op).wrapping_add_signed(f.product_of_halves(op).into()), false),

        B => f.branch(op, op.imm),
        Bl => {
            f.set_reg(14, op.aux);
            f.branch(op, op.imm)
        },
        Bx => f.branch_exchange(op, f.reg(op.rm)),
        Blx => {
            let target = f.reg(op.rm);
            f.set_reg(14, f.pc.wrapping_add(4));
            f.branch_exchange(op, target)
        },
        BlxImm => {
            f.set_reg(14, op.aux);
            f.set_thumb(true);
            f.branch(op, op.imm)
        },
    }
}
