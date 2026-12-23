// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-fastinterp-exec-thumb`: FastInterp Thumb and fused handlers.
//!
//! The Thumb handlers work on the Thumb fields, without a detour over ARM instructions. Only `ThumbBCond` has a
//! condition of its own: pairs are only fused if their first half always runs, and test the one of the branch.
//!
//! The C++ has shortcuts for the most common conditions of fused pairs, because it puts off working out the flags. Here
//! they are always worked out, as the C++ does on arm64, and the results are the same.

use crate::fast_decode::{FastOp, IMM_SETS_CARRY, Opcode, Shift, handler};
use crate::fast_exec_arm::{CARRY, FastFrame, Handler, OVERFLOW, add_with_carry, nz, passes, shift, subtract};

/// Turns of a loop that one op runs before the core looks at its chain of blocks again.
const UNROLLED_TURNS: u32 = 16;

impl FastFrame<'_, '_> {
    /// Result and flags of an operation that knows both.
    #[inline(always)]
    fn put_sum(&mut self, op: &FastOp, (value, nzcv): (u32, u32)) {
        self.set_reg(op.rd, value);
        self.nzcv = nzcv;
    }
    /// N and Z of a result. Carry and overflow stay.
    #[inline(always)]
    fn test(&mut self, result: u32) {
        self.nzcv = nz(result) | self.nzcv & (CARRY | OVERFLOW);
    }
    #[inline(always)]
    fn put_logical(&mut self, op: &FastOp, result: u32) {
        self.set_reg(op.rd, result);
        self.test(result);
    }
    #[inline(always)]
    fn put_shifted(&mut self, op: &FastOp, (result, carry): (u32, bool)) {
        self.put_logical(op, result);
        self.set_carry(carry);
    }
    #[inline(always)]
    fn set_carry(&mut self, carry: bool) {
        self.nzcv = self.nzcv & !CARRY | if carry { CARRY } else { 0 };
    }
    /// `rd` shifted by the low byte of `rm`.
    #[inline(always)]
    fn shift_by_register(&mut self, op: &FastOp, kind: Shift) {
        let shifted = shift(self.reg(op.rd), kind, self.reg(op.rm) & 0xFF, self.carry());
        self.put_shifted(op, shifted);
    }
    /// `rm` shifted to the right, where 0 stands for 32.
    #[inline(always)]
    fn shift_right(&mut self, op: &FastOp, kind: Shift) {
        let amount = if op.amount == 0 { 32 } else { op.amount.into() };
        let shifted = shift(self.reg(op.rm), kind, amount, self.carry());
        self.put_shifted(op, shifted);
    }

    /// Base and offset register.
    #[inline(always)]
    fn sum_address(&self, op: &FastOp) -> u32 {
        self.reg(op.rn).wrapping_add(self.reg(op.rm))
    }
    /// Base and offset in the instruction.
    #[inline(always)]
    fn near_address(&self, op: &FastOp) -> u32 {
        self.reg(op.rn).wrapping_add(op.imm)
    }
    #[inline(always)]
    fn stack_address(&self, op: &FastOp) -> u32 {
        self.reg(13).wrapping_add(op.imm)
    }

    /// A high register as the result. A write to the PC does not leave Thumb.
    #[inline(always)]
    fn put_high(&mut self, op: &FastOp, value: u32) -> usize {
        if op.rd == 15 {
            return self.branch(op, value & !1);
        }
        self.set_reg(op.rd, value);
        1
    }

    /// The second half of a fused pair: the branch behind a comparison with these flags.
    #[inline(always)]
    fn branch_if(&mut self, op: &FastOp, nzcv: u32) -> usize {
        self.nzcv = nzcv;
        if passes(op.rs, nzcv) { self.branch(op, op.aux) } else { 1 }
    }
    #[inline(always)]
    fn compare_and_branch(&mut self, op: &FastOp, a: u32, b: u32) -> usize {
        self.branch_if(op, subtract(a, b).1)
    }
    #[inline(always)]
    fn subtract_and_branch(&mut self, op: &FastOp, a: u32, b: u32) -> usize {
        let (result, nzcv) = subtract(a, b);
        self.set_reg(op.rd, result);
        self.branch_if(op, nzcv)
    }
    #[inline(always)]
    fn test_and_branch(&mut self, op: &FastOp, result: u32) -> usize {
        self.test(result);
        self.branch_if(op, self.nzcv)
    }
    /// The same with an immediate, which sets carry if it was rotated.
    #[inline(always)]
    fn test_immediate_and_branch(&mut self, op: &FastOp, result: u32) -> usize {
        if op.rm == IMM_SETS_CARRY {
            self.set_carry(op.imm >> 31 != 0);
        }
        self.test_and_branch(op, result)
    }

    /// `subs rd, rd, #imm` and `bne` back to it, many turns at once. The op has the ticks of one turn.
    fn count_down(&mut self, op: &FastOp) -> usize {
        let start = self.reg(op.rd);
        let turns = if op.imm == 1 {
            // Most loops. From 0 it goes round the whole range.
            if (1..=UNROLLED_TURNS).contains(&start) { start } else { UNROLLED_TURNS }
        } else {
            (1..UNROLLED_TURNS).find(|turn| start == op.imm.wrapping_mul(*turn)).unwrap_or(UNROLLED_TURNS)
        };
        // Whoever leaves the block adds those of the last turn.
        self.ticks += u64::from(turns - 1) * u64::from(op.ticks);
        // The flags are those of the last subtraction.
        self.subtract_and_branch(op, start.wrapping_sub(op.imm.wrapping_mul(turns - 1)), op.imm)
    }
}

/// Handlers that go on to the next op.
macro_rules! plain {
    ($table:ident, |$f:ident, $op:ident| $($name:ident => $body:expr,)*) => {
        $($table[Opcode::$name as usize] = |$f, $op| {
            let () = $body;
            1
        };)*
    };
}
/// Handlers that may leave the block, and say so.
macro_rules! leaving {
    ($table:ident, |$f:ident, $op:ident| $($name:ident => $body:expr,)*) => {
        $($table[Opcode::$name as usize] = |$f, $op| $body;)*
    };
}

/// Fills the numbers from `handler::THUMB_BASE` on: Thumb-1, `BL` pairs and fused pairs.
pub fn install(table: &mut [Handler; handler::COUNT]) {
    plain! { table, |f, op|
        ThumbLslImm => f.put_shifted(op, shift(f.reg(op.rm), Shift::Lsl, op.amount.into(), f.carry())),
        ThumbLsrImm => f.shift_right(op, Shift::Lsr),
        ThumbAsrImm => f.shift_right(op, Shift::Asr),
        ThumbAddReg3 => f.put_sum(op, add_with_carry(f.reg(op.rn), f.reg(op.rm), false)),
        ThumbSubReg3 => f.put_sum(op, subtract(f.reg(op.rn), f.reg(op.rm))),
        ThumbAddImm3 => f.put_sum(op, add_with_carry(f.reg(op.rn), op.imm, false)),
        ThumbSubImm3 => f.put_sum(op, subtract(f.reg(op.rn), op.imm)),
        ThumbMovImm8 => f.put_logical(op, op.imm),
        ThumbCmpImm8 => f.nzcv = subtract(f.reg(op.rd), op.imm).1,
        ThumbAddImm8 => f.put_sum(op, add_with_carry(f.reg(op.rd), op.imm, false)),
        ThumbSubImm8 => f.put_sum(op, subtract(f.reg(op.rd), op.imm)),

        ThumbAnd => f.put_logical(op, f.reg(op.rd) & f.reg(op.rm)),
        ThumbEor => f.put_logical(op, f.reg(op.rd) ^ f.reg(op.rm)),
        ThumbLslReg => f.shift_by_register(op, Shift::Lsl),
        ThumbLsrReg => f.shift_by_register(op, Shift::Lsr),
        ThumbAsrReg => f.shift_by_register(op, Shift::Asr),
        ThumbAdc => f.put_sum(op, add_with_carry(f.reg(op.rd), f.reg(op.rm), f.carry())),
        ThumbSbc => f.put_sum(op, add_with_carry(f.reg(op.rd), !f.reg(op.rm), f.carry())),
        ThumbRor => f.shift_by_register(op, Shift::Ror),
        ThumbTst => f.test(f.reg(op.rd) & f.reg(op.rm)),
        ThumbNeg => f.put_sum(op, subtract(0, f.reg(op.rm))),
        ThumbCmpReg => f.nzcv = subtract(f.reg(op.rd), f.reg(op.rm)).1,
        ThumbCmn => f.nzcv = add_with_carry(f.reg(op.rd), f.reg(op.rm), false).1,
        ThumbOrr => f.put_logical(op, f.reg(op.rd) | f.reg(op.rm)),
        ThumbMul => f.put_logical(op, f.reg(op.rd).wrapping_mul(f.reg(op.rm))),
        ThumbBic => f.put_logical(op, f.reg(op.rd) & !f.reg(op.rm)),
        ThumbMvn => f.put_logical(op, !f.reg(op.rm)),
        ThumbCmpHi => f.nzcv = subtract(f.reg(op.rd), f.reg(op.rm)).1,

        ThumbLdrReg => f.set_reg(op.rd, f.load_from(f.sum_address(op))),
        ThumbStrReg => f.store_to(f.sum_address(op), f.reg(op.rd)),
        ThumbLdrImm5 => f.set_reg(op.rd, f.load_from(f.near_address(op))),
        ThumbStrImm5 => f.store_to(f.near_address(op), f.reg(op.rd)),
        ThumbLdrbReg => f.set_reg(op.rd, f.load_from::<u8>(f.sum_address(op)).into()),
        ThumbStrbReg => f.store_to(f.sum_address(op), f.reg(op.rd) as u8),
        ThumbLdrbImm5 => f.set_reg(op.rd, f.load_from::<u8>(f.near_address(op)).into()),
        ThumbStrbImm5 => f.store_to(f.near_address(op), f.reg(op.rd) as u8),
        ThumbLdrhReg => f.set_reg(op.rd, f.load_from::<u16>(f.sum_address(op)).into()),
        ThumbStrhReg => f.store_to(f.sum_address(op), f.reg(op.rd) as u16),
        ThumbLdrhImm5 => f.set_reg(op.rd, f.load_from::<u16>(f.near_address(op)).into()),
        ThumbStrhImm5 => f.store_to(f.near_address(op), f.reg(op.rd) as u16),
        ThumbLdrsb => f.set_reg(op.rd, f.load_from::<i8>(f.sum_address(op)) as u32),
        ThumbLdrsh => f.set_reg(op.rd, f.load_from::<i16>(f.sum_address(op)) as u32),
        ThumbLdrSp => f.set_reg(op.rd, f.load_from(f.stack_address(op))),
        ThumbStrSp => f.store_to(f.stack_address(op), f.reg(op.rd)),
        ThumbLdrPc => f.set_reg(op.rd, f.load_from(op.imm)),
        // The decoder has added the PC already.
        ThumbAddPcImm => f.set_reg(op.rd, op.imm),
        ThumbAddSpImm => f.set_reg(op.rd, f.stack_address(op)),
        ThumbAddSpImm7 => f.set_reg(13, f.stack_address(op)),
        ThumbSubSpImm7 => f.set_reg(13, f.reg(13).wrapping_sub(op.imm)),

        ThumbPush => {
            let base = f.reg(13);
            f.for_each_register(op, base, |f, addr, register| f.store_to(addr, f.reg(register)));
            f.set_reg(13, base.wrapping_add_signed(op.writeback()));
        },
        ThumbLdmia => {
            let base = f.reg(op.rn);
            f.for_each_register(op, base, |f, addr, register| f.set_reg(register, f.load_from(addr)));
            // A base that was loaded stays.
            if op.imm >> op.rn & 1 == 0 {
                f.set_reg(op.rn, base.wrapping_add_signed(op.writeback()));
            }
        },
        ThumbStmia => {
            let base = f.reg(op.rn);
            f.for_each_register(op, base, |f, addr, register| f.store_to(addr, f.reg(register)));
            f.set_reg(op.rn, base.wrapping_add_signed(op.writeback()));
        },

        ThumbSxth => f.set_reg(op.rd, f.reg(op.rm) as i16 as u32),
        ThumbSxtb => f.set_reg(op.rd, f.reg(op.rm) as i8 as u32),
        ThumbUxth => f.set_reg(op.rd, f.reg(op.rm) & 0xFFFF),
        ThumbUxtb => f.set_reg(op.rd, f.reg(op.rm) & 0xFF),
        ThumbRev => f.set_reg(op.rd, f.reg(op.rm).swap_bytes()),
        ThumbRev16 => f.set_reg(op.rd, f.reg(op.rm).swap_bytes().rotate_left(16)),
        ThumbRevsh => f.set_reg(op.rd, (f.reg(op.rm) as i16).swap_bytes() as u32),
    }

    leaving! { table, |f, op|
        // As an operand of these, the PC is in `r15`: a `PcSetup` ran before.
        ThumbAddHi => f.put_high(op, f.reg(op.rd).wrapping_add(f.reg(op.rm))),
        ThumbMovHi => f.put_high(op, f.reg(op.rm)),
        ThumbBx => f.branch_exchange(op, f.reg(op.rm)),
        ThumbBlxReg => {
            let target = f.reg(op.rm);
            f.set_reg(14, f.pc.wrapping_add(2) | 1);
            f.branch_exchange(op, target)
        },
        ThumbPop => {
            let base = f.reg(13);
            f.for_each_register(op, base, |f, addr, register| f.set_reg(register, f.load_from(addr)));
            f.set_reg(13, base.wrapping_add_signed(op.writeback()));
            if op.imm & 1 << 15 != 0 { f.branch_exchange(op, f.reg(15)) } else { 1 }
        },
        ThumbBCond => if f.holds(op) { f.branch(op, op.imm) } else { 1 },
        ThumbB => f.branch(op, op.imm),
        ThumbBl => {
            f.set_reg(14, op.aux);
            f.branch(op, op.imm)
        },
        ThumbBlxImm => {
            f.set_reg(14, op.aux);
            f.set_thumb(false);
            f.branch(op, op.imm)
        },
        ThumbSwi => f.svc(op),

        FusedSubsBcc => f.subtract_and_branch(op, f.reg(op.rn), op.imm),
        FusedSubsRegBcc => f.subtract_and_branch(op, f.reg(op.rn), f.reg(op.rm)),
        FusedCmpBcc => f.compare_and_branch(op, f.reg(op.rn), op.imm),
        FusedCmpRegBcc => f.compare_and_branch(op, f.reg(op.rn), f.reg(op.rm)),
        FusedTstBcc => f.test_immediate_and_branch(op, f.reg(op.rn) & op.imm),
        FusedTstRegBcc => f.test_and_branch(op, f.reg(op.rn) & f.reg(op.rm)),
        FusedTeqBcc => f.test_immediate_and_branch(op, f.reg(op.rn) ^ op.imm),
        FusedTeqRegBcc => f.test_and_branch(op, f.reg(op.rn) ^ f.reg(op.rm)),
        FusedAddCmpBcc => {
            let sum = f.reg(op.rn).wrapping_add(op.imm);
            f.set_reg(op.rd, sum);
            f.compare_and_branch(op, sum, f.reg(op.rm))
        },
        ThumbFusedSubsBcc => f.subtract_and_branch(op, f.reg(op.rd), op.imm),
        ThumbFusedCmpBcc => f.compare_and_branch(op, f.reg(op.rn), op.imm),
        ThumbFusedCmpRegBcc => f.compare_and_branch(op, f.reg(op.rn), f.reg(op.rm)),
        ThumbFusedTstBcc => f.test_and_branch(op, f.reg(op.rn) & f.reg(op.rm)),

        ThumbUnrolledSubsLoop => f.count_down(op),
        // If the difference goes elsewhere, each turn is the same, and there is nothing to run ahead.
        ArmUnrolledSubsLoop => if op.rd == op.rn {
            f.count_down(op)
        } else {
            f.subtract_and_branch(op, f.reg(op.rn), op.imm)
        },
        // Waits for a register that only somebody else can change: one turn.
        ThumbUnrolledCmpLoop => f.compare_and_branch(op, f.reg(op.rn), f.reg(op.rm)),
    }
}
