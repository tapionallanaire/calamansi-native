// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-ir-regalloc`: Dynarmic IR, register allocator and fork optimisation passes (behaviour carry-over).
//!
//! The IR of blocks the direct translator does not take, its passes and the register allocator.

use crate::jit_asm::Location;
use cal3ds_api::VAddr;

/// Result of an instruction in the same block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Value(ValueId),
    Imm(u64),
    /// Guest R0 to R15.
    Reg(u8),
    /// Guest S0 to S31, or D0 to D31 for 64-bit operations.
    Fp(u8),
}

/// Operations are grouped by what `jit_ops` needs to know. The unit adds the ones it finds missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrOp {
    GetReg,
    SetReg,
    GetFp {
        double: bool,
    },
    SetFp {
        double: bool,
    },
    GetCpsr,
    SetNzcv,
    SetQ,
    SetGe,
    Add {
        carry: bool,
        flags: bool,
    },
    Sub {
        carry: bool,
        flags: bool,
    },
    Mul {
        long: bool,
        signed: bool,
    },
    And,
    Or,
    Xor,
    AndNot,
    Shift {
        kind: ShiftKind,
        carry_out: bool,
    },
    ExtendByte {
        signed: bool,
    },
    ExtendHalf {
        signed: bool,
    },
    ByteReverse,
    HalfReverse,
    CountLeadingZeros,
    Saturate {
        signed: bool,
    },
    PackedAdd {
        half: bool,
        signed: bool,
        saturate: bool,
        halving: bool,
        subtract: bool,
    },
    Load {
        log2: u8,
        exclusive: bool,
    },
    Store {
        log2: u8,
        exclusive: bool,
    },
    ClearExclusive,
    FpBinary {
        op: FpBinary,
        double: bool,
    },
    FpUnary {
        op: FpUnary,
        double: bool,
    },
    FpCompare {
        double: bool,
        signal: bool,
    },
    FpConvert {
        from: FpType,
        to: FpType,
        toward_zero: bool,
    },
    GetFpscr,
    SetFpscr,
    CoprocessorRead,
    CoprocessorWrite,
    Svc,
    /// Runs the instruction in the reference interpreter.
    Interpret,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftKind {
    Lsl,
    Lsr,
    Asr,
    Ror,
    Rrx,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpBinary {
    Add,
    Sub,
    Mul,
    NegMul,
    Div,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpUnary {
    Abs,
    Neg,
    Sqrt,
    Move,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpType {
    F32,
    F64,
    I32,
    U32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inst {
    pub op: IrOp,
    pub args: [Option<Operand>; 4],
}

/// How control leaves the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    Next(Location),
    /// Guest condition code, then taken and not taken.
    Branch {
        condition: u8,
        taken: Location,
        other: Location,
    },
    /// To the PC register, by lookup.
    Dynamic,
    /// The same with a return-address prediction.
    Return,
    Halt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrBlock {
    pub location: Location,
    pub insts: Vec<Inst>,
    pub terminal: Terminal,
    pub ticks: u32,
    pub guest: Vec<(VAddr, u32)>,
}

/// Constant folding, dead code, folding of read-only memory, shared host addresses.
pub fn optimize(block: &mut IrBlock) {
    todo!("arm-jit-ir-regalloc")
}

/// Where a value lives at an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    X(u8),
    V(u8),
    Spill(u16),
}
/// Place of each value, by `ValueId`.
pub fn allocate(block: &IrBlock) -> Vec<Place> {
    todo!("arm-jit-ir-regalloc")
}
