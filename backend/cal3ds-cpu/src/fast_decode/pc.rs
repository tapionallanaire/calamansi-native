// SPDX-License-Identifier: GPL-3.0-or-later
//! Removes reads of the PC.
//!
//! The core does not keep `r15` current, so no handler may read it as a source. [`reads_pc`] is the authority on which
//! ops would: it knows the fields that each handler uses as a register number. [`fold`] turns the common forms into
//! constants. What is left gets a `PcSetup` in front.

use super::{CARRY_IS_BIT_31, FastOp, Mode, NO_REG, Opcode, Shift};
use Opcode::*;

/// Whether the op reads `r15`. Writing it, or reading back what it wrote, does not count. Ops that are missing here read
/// no register that can be the PC: Thumb has three bits for most, and fused ones are made of ops that passed this.
pub(super) fn reads_pc(op: &FastOp) -> bool {
    let (rd, rn, rm, rs) = (op.rd == 15, op.rn == 15, op.rm == 15, op.rs == 15);
    match op.handler {
        handler if handler.is_alu() => rn || rm || rs,

        Msr | Clz | Sxtb | Sxth | Uxtb | Uxth | Rev | Rev16 | Revsh | Rbit | Ssat | Usat => rm,
        // Here 15 as `rn` stands for "add nothing".
        Sxtab | Sxtah | Uxtab | Uxtah | Sxtab16 | Uxtab16 => rm,
        Bx | Blx | ThumbMovHi | ThumbBx | ThumbBlxReg => rm,
        ThumbAddHi | ThumbCmpHi => rd || rm,
        // These change a part of `rd`.
        Mcr | Bfc | Movt => rd,
        Bfi => rd || rn,
        Sbfx | Ubfx => rn,
        Qadd | Qsub | Qdadd | Qdsub | Sel | Pkhbt | Pkhtb | Usad8 | Usada8 => rn || rm,
        handler if (Sadd16..=Uhsub8).contains(&handler) => rn || rm,

        Mul | MulS | Umull | UmullS | Smull | SmullS | Smulxy | Smulwy => rm || rs,
        Mla | MlaS | Smlaxy | Smlawy => rm || rs || rn,
        // They add to both halves of the result.
        Umlal | UmlalS | Smlal | SmlalS | Smlalxy => rm || rs || rd || rn,

        Ldr | LdrB | LdrH | LdrSB | LdrSH | Ldrd => rn || rm,
        Str | StrB | StrH => rn || rm || rd,
        Strd => rn || rm || op.rd >= 14,
        Ldm => rn,
        Stm => rn || op.imm & 1 << 15 != 0,
        Ldrex | Ldrexb | Ldrexh | Ldrexd => rn,
        Strex | Strexb | Strexh => rn || rm,
        Strexd => rn || op.rm >= 14,

        VldrS | VstrS | VldrD | VstrD | VldmS | VstmS | VldmD | VstmD => rn,
        VmovArmToS | Vmsr => rs,
        VmovArmToD => rs || rn,
        _ => false,
    }
}

/// Uses `pc`, the PC as the instruction reads it, as a constant where that is possible.
pub(super) fn fold(op: &mut FastOp, pc: u32) {
    if op.handler == Ldr && op.rn == 15 && op.rm == NO_REG && op.mode == Mode::Offset {
        *op = FastOp { handler: LdrLit, rn: 0, rm: 0, imm: pc.wrapping_add(op.imm), ..*op };
        return;
    }
    if !op.handler.is_alu() {
        return;
    }

    // `rrx` needs the carry of the moment.
    if op.rm == 15
        && op.rs == NO_REG
        && let Some((value, carry)) = shift(pc, op.shift, op.amount)
    {
        // An immediate can leave carry alone or set it to its bit 31.
        let flags = match carry {
            Some(carry) if sets_shifter_carry(op.handler) => (carry == (value >> 31 != 0)).then_some(CARRY_IS_BIT_31),
            _ => Some(0),
        };
        if let Some(flags) = flags {
            *op = FastOp { flags, ..op.with_immediate(value) };
        }
    }

    // With both operands known, so is the result.
    if op.rn == 15 && op.rm == NO_REG {
        let value = match op.handler {
            And => pc & op.imm,
            Eor => pc ^ op.imm,
            Sub => pc.wrapping_sub(op.imm),
            Rsb => op.imm.wrapping_sub(pc),
            Add => pc.wrapping_add(op.imm),
            Orr => pc | op.imm,
            Bic => pc & !op.imm,
            // These set flags or read carry.
            _ => return,
        };
        *op = FastOp { handler: Mov, rn: 0, flags: 0, imm: value, ..*op };
    }
}

/// Whether the carry flag comes from the shifter. For the others the shifter's carry does not matter.
fn sets_shifter_carry(handler: Opcode) -> bool {
    matches!(handler, AndS | EorS | OrrS | BicS | MovS | MvnS | Tst | Teq)
}

/// Shift by an immediate, with the carry if there is a new one. `None` for `rrx`.
fn shift(value: u32, shift: Shift, amount: u8) -> Option<(u32, Option<bool>)> {
    let amount = u32::from(amount);
    // 0 stands for 32.
    let right = if amount == 0 { 32 } else { amount };
    let last_out = |amount: u32| Some(value >> (amount - 1) & 1 != 0);
    Some(match shift {
        Shift::Lsl if amount == 0 => (value, None),
        Shift::Lsl => (value << amount, last_out(33 - amount)),
        Shift::Lsr => (value.checked_shr(right).unwrap_or(0), last_out(right)),
        Shift::Asr => ((value as i32 >> right.min(31)) as u32, last_out(right)),
        Shift::Ror if amount == 0 => return None,
        Shift::Ror => (value.rotate_right(amount), last_out(amount)),
    })
}
