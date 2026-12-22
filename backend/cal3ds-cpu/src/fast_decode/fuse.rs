// SPDX-License-Identifier: GPL-3.0-or-later
//! Joins a comparison and the conditional branch behind it into one op, which saves a dispatch at the end of most loops.

use super::*;
use Opcode::*;

/// The op that does what `op`, the instruction at `pc`, and the one or two behind it do. It ends the block. `op` must
/// not read the PC.
pub(super) fn fuse(space: &AddressSpace, op: &FastOp, pc: u32, thumb: bool, stats: &mut FusionStats) -> Option<FastOp> {
    let fused = if thumb { fuse_thumb(space, op, pc, stats) } else { fuse_arm(space, op, pc, stats) }?;
    stats.fusions_applied += 1;
    Some(fused)
}

fn fused(handler: Opcode, op: &FastOp, branch: (u8, u32), size: u8, ticks: u16) -> FastOp {
    let (rs, aux) = branch;
    FastOp { handler, rs, aux, size, ticks, shift: Shift::Lsl, amount: 0, flags: 0, ..*op }
}

/// Condition and target, if there is a conditional ARM branch at `pc`.
fn arm_branch(space: &AddressSpace, pc: u32) -> Option<(u8, u32)> {
    let instruction = can_look_ahead(space, pc, 4).then(|| word(space, pc))?;
    let condition = (instruction >> 28) as u8;
    let is_branch = instruction & 0x0F00_0000 == 0x0A00_0000 && condition < ALWAYS;
    is_branch.then(|| (condition, arm::branch_target(instruction, pc)))
}

fn fuse_arm(space: &AddressSpace, op: &FastOp, pc: u32, stats: &mut FusionStats) -> Option<FastOp> {
    if op.cond != ALWAYS {
        return None;
    }
    let (with_imm, with_register) = match op.handler {
        SubS if op.rd != 15 => (FusedSubsBcc, FusedSubsRegBcc),
        Cmp => (FusedCmpBcc, FusedCmpRegBcc),
        Tst => (FusedTstBcc, FusedTstRegBcc),
        Teq => (FusedTeqBcc, FusedTeqRegBcc),
        Add if op.rd != 15 && op.rm == NO_REG => return fuse_add_compare(space, op, pc, stats),
        _ => return None,
    };
    stats.fusions_attempted += 1;
    let next = pc.wrapping_add(4);
    let branch = arm_branch(space, next)?;
    let (handler, rm) = if op.rm == NO_REG {
        let sets_carry = matches!(op.handler, Tst | Teq) && op.flags & CARRY_IS_BIT_31 != 0;
        (with_imm, if sets_carry { IMM_SETS_CARRY } else { NO_REG })
    } else if op.rs == NO_REG && op.shift == Shift::Lsl && op.amount == 0 {
        (with_register, op.rm)
    } else {
        return None;
    };
    *match op.handler {
        SubS => &mut stats.subs_bcc_fusions,
        Cmp => &mut stats.cmp_bcc_fusions,
        Tst => &mut stats.tst_bcc_fusions,
        _ => &mut stats.teq_bcc_fusions,
    } += 1;
    // 1 for the comparison and 4 for the branch.
    Some(FastOp { rm, ..fused(handler, op, branch, 8, 5) })
}

/// `add rd, rn, #x`, `cmp rd, rm`, `b<cond>`: how loops over an iterator end.
fn fuse_add_compare(space: &AddressSpace, op: &FastOp, pc: u32, stats: &mut FusionStats) -> Option<FastOp> {
    stats.fusions_attempted += 1;
    let next = pc.wrapping_add(4);
    let compare = can_look_ahead(space, next, 4).then(|| word(space, next))?;
    let rm = (compare & 15) as u8;
    // `cmp` of the sum with a register that is neither shifted nor the PC.
    if compare & 0xFFFF_FFF0 != 0xE150_0000 | u32::from(op.rd) << 16 || rm == 15 {
        return None;
    }
    let last = pc.wrapping_add(8);
    let branch = arm_branch(space, last)?;
    stats.add_cmp_bcc_fusions += 1;
    Some(FastOp { rm, ..fused(FusedAddCmpBcc, op, branch, 12, 6) })
}

fn fuse_thumb(space: &AddressSpace, op: &FastOp, pc: u32, stats: &mut FusionStats) -> Option<FastOp> {
    let handler = match op.handler {
        ThumbSubImm8 => ThumbFusedSubsBcc,
        ThumbCmpImm8 => ThumbFusedCmpBcc,
        ThumbCmpReg => ThumbFusedCmpRegBcc,
        ThumbTst => ThumbFusedTstBcc,
        _ => return None,
    };
    stats.fusions_attempted += 1;
    let next = pc.wrapping_add(2);
    let branch = can_look_ahead(space, next, 2).then(|| half(space, next))?;
    let condition = (branch >> 8 & 15) as u8;
    if branch >> 12 != 0xD || condition >= ALWAYS {
        return None;
    }
    stats.thumb_fusions += 1;
    stats.tst_bcc_fusions += u64::from(op.handler == ThumbTst);
    Some(fused(handler, op, (condition, thumb::short_branch_target(branch, next)), 4, 2))
}
