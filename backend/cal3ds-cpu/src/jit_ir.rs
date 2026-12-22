// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-ir-regalloc`: Dynarmic IR, register allocator and fork optimisation passes (behaviour carry-over).
//!
//! The IR of blocks the direct translator does not take, its passes and the register allocator. Ported from the fork of
//! dynarmic (0BSD) that azahar-rf uses, for its set of options: the guest's registers and flags stay in the host's.
//!
//! What `opcodes.inc` and `a32_ir_emitter.cpp` have for vectors, coprocessors and other processors nothing makes here, so
//! [`IrOp`] does not have it. Flags are no values: what dynarmic has pseudo-operations for (`GetCarryFromOp`), an operation
//! says of itself.

use crate::jit_asm::Location;
use crate::jit_runtime::{Exception, TranslateContext};
use cal3ds_api::VAddr;

mod alloc;
mod passes;
#[cfg(test)]
mod tests;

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

/// What they mean is said in [`jit_thumb`](crate::jit_thumb), which makes them, and in [`jit_ops`](crate::jit_ops), which
/// has code for each.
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

    // Registers and flags
    /// The whole register, as MSR may write it: value.
    SetCpsr,
    /// N, Z, C, V and Q from bits 31 to 27: value.
    SetNzcvq,
    /// N and Z of a value, C and V stay.
    SetNz,
    /// C: bit.
    SetC,
    GetC,
    /// A byte of ones for each of GE that is set.
    GetGe,
    /// GE from such bytes: value.
    SetGeBytes,
    /// GE from bits 19 to 16: value.
    SetGeFromCpsr,
    /// `a` under a condition of the guest's flags, or else `b`.
    Choose {
        cond: u8,
        wide: bool,
    },
    GetFpscrNzcv,
    /// Value with them in bits 31 to 28.
    SetFpscrNzcv,

    // Where the program goes on
    /// Address, stored as it is.
    SetPc,
    /// To an address whose lowest bit says Thumb: address. `end` is the location behind the block, with the modes that
    /// hold there.
    BxWritePc {
        end: Location,
    },
    /// The modes that hold at the block's end into the state, unless a [`Self::BxWritePc`] does it.
    UpdateUpper {
        end: Location,
    },
    /// What follows up to the next [`Self::CondEnd`] is left out where the condition does not hold.
    CondBegin {
        cond: u8,
    },
    CondEnd,
    /// Address of the instruction. After a hint the program goes on where the PC in the state says: that is to be set
    /// before.
    Raise(Exception),
    /// Bit, for [`Terminal::CheckBit`].
    SetCheckBit,
    DataSynchronizationBarrier,
    DataMemoryBarrier,

    // Whole numbers
    /// Whether `a + b` or `a - b` is out of the range of signed numbers: a bit.
    Overflow {
        subtract: bool,
    },
    /// With signed saturation, and Q if it did: a, b.
    SaturatedAdd {
        subtract: bool,
    },
    /// As `Saturate`, and Q if it was out of range: value, number of bits.
    SaturateNoted {
        signed: bool,
    },
    /// The whole product: a, b.
    MulLong {
        signed: bool,
    },
    Divide {
        signed: bool,
    },
    IsZero {
        wide: bool,
    },
    /// Of a value of up to 64 bits: value, number of the bit.
    Bit,
    /// 64 bits of 32.
    Widen {
        signed: bool,
    },
    /// Low word, high word.
    Pack,
    LowWord,
    HighWord,
    AddLong,
    SubLong,
    /// Of 64 bits: value, amount (its lowest 8 bits). No `Rrx`.
    ShiftLong {
        kind: ShiftKind,
    },
    ByteReverseLong,

    // Packed numbers
    /// As `PackedAdd`, and GE: the result is not negative, or a sum without signs did not fit.
    PackedAddGe {
        half: bool,
        signed: bool,
        subtract: bool,
    },
    /// `asx` (`subtract_low`: the upper half is a sum) and `sax`: a, b. GE unless it halves.
    PackedExchange {
        signed: bool,
        halving: bool,
        subtract_low: bool,
    },
    /// Bytes of `a` where the mask has ones and of `b` elsewhere: mask, a, b.
    Select,
    /// Sum of the four absolute differences of bytes: a, b.
    AbsoluteDifferences,

    // Floating point
    /// `a + n * m` in one step, `subtract`: `a - n * m`. Arguments: a, n, m.
    FpMulAdd {
        double: bool,
        subtract: bool,
    },
    /// Of a number and a NaN the number: a, b.
    FpMinMax {
        double: bool,
        max: bool,
    },
    /// To a whole number.
    FpRound {
        double: bool,
        rounding: Rounding,
    },
    /// Half precision in the lowest 16 bits.
    FpFromHalf {
        double: bool,
    },
    FpToHalf {
        double: bool,
    },
    FpToFixed {
        double: bool,
        fixed: Fixed,
        rounding: Rounding,
    },
    FpFromFixed {
        double: bool,
        fixed: Fixed,
        rounding: Rounding,
    },

    // Memory
    /// Loads that see all that stores before them did, and stores that all those after them see.
    LoadOrdered {
        log2: u8,
    },
    StoreOrdered {
        log2: u8,
    },
    /// Where the host has what is at an address: address. For the next two, which take it and an immediate distance
    /// (signed) in place of an address.
    HostAddress,
    LoadAt {
        log2: u8,
    },
    /// Host address, distance, value.
    StoreAt {
        log2: u8,
    },
}

/// To where a floating point number is rounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    /// The first four as FPSCR has them.
    Nearest = 0,
    Up = 1,
    Down = 2,
    Zero = 3,
    AwayFromZero = 4,
    /// As the block's location says, and that it was not exact is noted ([`Op::FpRound`] only).
    Current = 5,
}

/// A number with `fraction` bits behind the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fixed {
    pub signed: bool,
    /// Of 16 bits, or else 32.
    pub half: bool,
    pub fraction: u8,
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

pub type Args = [Option<Operand>; 4];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inst {
    pub op: IrOp,
    pub args: Args,
}

/// How control leaves the block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Terminal {
    /// Looks at the time where it goes backwards.
    Next(Location),
    /// Does not look at the time. For the next piece of the same code.
    NextFast(Location),
    /// To where the state says.
    Dynamic,
    /// The same, and it is the end of a function.
    Return,
    Halt,
    /// By a condition of the guest's flags.
    If {
        cond: u8,
        then: Box<Terminal>,
        other: Box<Terminal>,
    },
    /// By [`IrOp::SetCheckBit`].
    CheckBit {
        then: Box<Terminal>,
        other: Box<Terminal>,
    },
    /// To the dispatcher if a halt was asked for.
    CheckHalt(Box<Terminal>),
}

impl Terminal {
    pub fn branch(cond: u8, taken: Location, other: Location) -> Self {
        Self::If { cond, then: Box::new(Self::Next(taken)), other: Box::new(Self::Next(other)) }
    }
}

/// The block runs under a condition. If it does not hold it costs `ticks` and goes on at `failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Condition {
    pub cond: u8,
    pub failed: Location,
    pub ticks: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrBlock {
    pub location: Location,
    pub condition: Option<Condition>,
    pub insts: Vec<Inst>,
    pub terminal: Terminal,
    pub ticks: u32,
    pub guest: Vec<(VAddr, u32)>,
}

/// Takes out what a block does twice or for nothing, without a look at the guest's memory. See [`optimize_for`].
///
/// No value may come to live across a [`IrOp::CondBegin`] or [`IrOp::CondEnd`], and what is known of registers and flags in
/// between is not known behind the end.
pub fn optimize(block: &mut IrBlock) {
    passes::run(block, None);
}

/// The same, and loads from memory that nothing writes become what is there
/// ([`Guest::read_only_word`](crate::jit_direct::Guest::read_only_word)), and accesses around one address share a host
/// address. `cx` has to be the one that code is made with then.
///
/// The words that went into the block belong into [`Block::constants`](crate::jit_runtime::Block::constants): the code is
/// only right as long as they are what they were.
#[must_use = "the block has to go when one of these words changes"]
pub fn optimize_for(cx: &TranslateContext<'_>, block: &mut IrBlock) -> Vec<VAddr> {
    passes::run(block, Some(cx))
}

/// Where a value lives, from the instruction that makes it to the one that uses it last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    X(u8),
    V(u8),
    Spill(u16),
}
/// Place of each value, by `ValueId`. That of a value nobody uses means nothing.
///
/// Panics if more values live at once than there are places for. [`optimize`] leaves a block as it was rather than let
/// that happen, and the front end uses values only within one instruction of the guest's.
pub fn allocate(block: &IrBlock) -> Vec<Place> {
    alloc::places(&block.insts).expect("all spill locations are full")
}
