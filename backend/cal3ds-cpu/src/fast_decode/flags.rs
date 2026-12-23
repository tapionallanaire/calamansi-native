// SPDX-License-Identifier: GPL-3.0-or-later
//! Drops flags that are overwritten before anybody reads them. Thumb sets flags with nearly every calculation, so it
//! gains the most; its ops become the ARM ones that do the same.
//!
//! When in doubt the flags are needed: at the end of the block, at ops that are not known here, and when the op that
//! would overwrite them is conditional.

use super::{ALWAYS, CARRY_IS_BIT_31, FastOp, NO_REG, Opcode, Shift};
use Opcode::*;

const N: u8 = 1;
const Z: u8 = 2;
const C: u8 = 4;
const V: u8 = 8;
const NZ: u8 = N | Z;
const NZC: u8 = NZ | C;
const NZCV: u8 = NZC | V;

struct Effects {
    writes: u8,
    /// Besides those of the condition.
    reads: u8,
}

/// Returns how many ops no longer set flags.
pub(super) fn drop_dead(ops: &mut [FastOp]) -> u64 {
    let mut dropped = 0;
    let mut live = NZCV;
    for op in ops.iter_mut().rev() {
        live = match effects(op) {
            None => NZCV,
            Some(Effects { writes, .. }) if writes != 0 && live & writes == 0 && drop_flags(op) => {
                dropped += 1;
                live | effects(op).map_or(NZCV, |without| without.reads)
            }
            // A conditional op may not run.
            Some(Effects { writes, reads }) => live & !if op.cond == ALWAYS { writes } else { 0 } | reads,
        };
        live |= read_by_condition(op.cond);
    }
    dropped
}

fn read_by_condition(condition: u8) -> u8 {
    match condition {
        0x0 | 0x1 => Z,
        0x2 | 0x3 => C,
        0x4 | 0x5 => N,
        0x6 | 0x7 => V,
        0x8 | 0x9 => C | Z,
        0xA | 0xB => N | V,
        0xC | 0xD => NZ | V,
        _ => 0,
    }
}

/// `None` if all flags have to be right at this op.
fn effects(op: &FastOp) -> Option<Effects> {
    let if_c = |reads| if reads { C } else { 0 };
    let has_rrx = op.rm != NO_REG && op.shift == Shift::Ror && op.amount == 0;
    // Not an amount in a register.
    let is_rrx = has_rrx && op.rs == NO_REG;
    let (writes, reads) = match op.handler {
        And | Eor | Sub | Rsb | Add | Orr | Mov | Bic | Mvn => (0, if_c(is_rrx)),
        Adc | Sbc | Rsc => (0, C),
        AddS | SubS | RsbS | Cmp | Cmn => (NZCV, if_c(is_rrx)),
        AdcS | SbcS | RscS => (NZCV, C),
        // Without a rotation carry stays, and an amount in a register may be 0.
        AndS | EorS | OrrS | BicS | MovS | MvnS | Tst | Teq => {
            (NZC, if_c(op.rm != NO_REG || op.flags & CARRY_IS_BIT_31 == 0))
        }

        Mul | Mla | Umull | Umlal | Smull | Smlal => (0, 0),
        MulS | MlaS | UmullS | UmlalS | SmullS | SmlalS => (NZ, 0),

        // They leave the block if they load the PC, and with the S bit they load the CPSR.
        Ldm | ThumbPop if op.imm & 1 << 15 != 0 => return None,
        Ldm | Stm if op.flags & 2 != 0 => return None,
        Ldm | Stm => (0, 0),
        EndBlock | Nop | PcSetup => (0, 0),
        // An offset may take carry as well. The C++ forgets that, and gives the access the carry of before.
        Ldr | LdrB | LdrH | LdrSB | LdrSH | Str | StrB | StrH | Ldrd | Strd => (0, if_c(has_rrx)),
        LdrImm | StrImm | LdrBImm | StrBImm | LdrHImm | StrHImm | LdrLit => (0, 0),
        Ldrex | Strex | Ldrexb | Strexb | Ldrexh | Strexh | Ldrexd | Strexd | Clrex => (0, 0),
        B | Bl | Bx | Blx | BlxImm => (0, 0),
        Clz | Sxtb | Sxth | Uxtb | Uxth | Rev | Rev16 | Revsh => (0, 0),

        ThumbAddReg3 | ThumbSubReg3 | ThumbAddImm3 | ThumbSubImm3 | ThumbAddImm8 | ThumbSubImm8 => (NZCV, 0),
        ThumbNeg | ThumbCmpImm8 | ThumbCmpReg | ThumbCmn | ThumbCmpHi => (NZCV, 0),
        ThumbAdc | ThumbSbc => (NZCV, C),
        ThumbLslImm => (NZC, if_c(op.amount == 0)),
        ThumbLsrImm | ThumbAsrImm => (NZC, 0),
        ThumbLslReg | ThumbLsrReg | ThumbAsrReg | ThumbRor => (NZC, C),
        ThumbMovImm8 | ThumbAnd | ThumbEor | ThumbTst | ThumbOrr | ThumbBic | ThumbMvn | ThumbMul => (NZ, 0),

        ThumbAddHi | ThumbMovHi | ThumbAddPcImm | ThumbAddSpImm | ThumbAddSpImm7 | ThumbSubSpImm7 => (0, 0),
        ThumbSxth | ThumbSxtb | ThumbUxth | ThumbUxtb | ThumbRev | ThumbRev16 | ThumbRevsh => (0, 0),
        // Loads and stores.
        handler if (ThumbLdrReg..=ThumbLdrPc).contains(&handler) => (0, 0),
        ThumbPush | ThumbPop | ThumbLdmia | ThumbStmia => (0, 0),
        ThumbBCond | ThumbB | ThumbBx | ThumbBlxReg | ThumbBl | ThumbBlxImm => (0, 0),

        // Supervisor calls, the CPSR, coprocessors, VFP, fused ops and the rest.
        _ => return None,
    };
    Some(Effects { writes, reads })
}

/// Makes `op` the one that does the same without setting flags. `false` for comparisons, which do nothing else.
fn drop_flags(op: &mut FastOp) -> bool {
    op.handler = match op.handler {
        AndS | ThumbAnd => And,
        EorS | ThumbEor => Eor,
        SubS | ThumbSubReg3 | ThumbSubImm3 | ThumbSubImm8 => Sub,
        RsbS => Rsb,
        AddS | ThumbAddReg3 | ThumbAddImm3 | ThumbAddImm8 => Add,
        AdcS | ThumbAdc => Adc,
        SbcS | ThumbSbc => Sbc,
        RscS => Rsc,
        OrrS | ThumbOrr => Orr,
        MovS | ThumbMovImm8 | ThumbLslImm | ThumbLsrImm | ThumbAsrImm => Mov,
        BicS | ThumbBic => Bic,
        MvnS | ThumbMvn => Mvn,
        MulS | ThumbMul => Mul,
        MlaS => Mla,
        UmullS => Umull,
        UmlalS => Umlal,
        SmullS => Smull,
        SmlalS => Smlal,
        ThumbLslReg | ThumbLsrReg | ThumbAsrReg | ThumbRor => {
            (op.rs, op.rm) = (op.rm, op.rd);
            Mov
        }
        ThumbNeg => {
            *op = FastOp { rn: op.rm, ..op.with_immediate(0) };
            Rsb
        }
        _ => return false,
    };
    true
}
