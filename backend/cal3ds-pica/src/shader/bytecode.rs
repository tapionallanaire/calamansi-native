// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: the words of a shader program, for everything that reads one.

/// Operation of an instruction. Bits that belong to operands are not part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    Dp3,
    Dp4,
    /// Dot product with a first operand whose w is 1.
    Dph,
    /// Not known to be used, and not carried out.
    Dst,
    Ex2,
    Lg2,
    /// Not known to be used, and not carried out.
    Lit,
    Mul,
    Sge,
    Slt,
    Flr,
    Max,
    Min,
    Rcp,
    Rsq,
    Mova,
    Mov,
    // In the forms with an I the wide operand, which can be a uniform, is the last one.
    DphI,
    DstI,
    SgeI,
    SltI,
    Break,
    Nop,
    End,
    BreakC,
    Call,
    CallC,
    CallU,
    IfU,
    IfC,
    Loop,
    Emit,
    SetEmit,
    JmpC,
    JmpU,
    Cmp,
    MadI,
    Mad,
    Unknown,
}

/// By the upper six bits.
#[rustfmt::skip]
const OPS: [Op; 64] = {
    use Op::*;
    [
        Add, Dp3, Dp4, Dph, Dst, Ex2, Lg2, Lit, Mul, Sge, Slt, Flr, Max, Min, Rcp, Rsq,
        Unknown, Unknown, Mova, Mov, Unknown, Unknown, Unknown, Unknown,
        DphI, DstI, SgeI, SltI, Unknown, Unknown, Unknown, Unknown,
        Break, Nop, End, BreakC, Call, CallC, CallU, IfU, IfC, Loop, Emit, SetEmit, JmpC, JmpU, Cmp, Cmp,
        MadI, MadI, MadI, MadI, MadI, MadI, MadI, MadI, Mad, Mad, Mad, Mad, Mad, Mad, Mad, Mad,
    ]
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction(pub u32);

/// What an arithmetic instruction works on. Registers below 0x10 are inputs (outputs for `dest`), below 0x20
/// temporaries, and from there on float uniforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operands {
    /// Only [`Op::Mad`] and [`Op::MadI`] have a third.
    pub sources: [u8; 3],
    /// Which of the sources `address` is for: the wide one.
    pub wide: usize,
    /// 0 for none, 1 and 2 for the address registers, 3 for the loop counter. Only uniforms take it.
    pub address: usize,
    /// [`Op::Cmp`] and [`Op::Mova`] have none.
    pub dest: usize,
    /// Number of the [`Swizzle`].
    pub descriptor: usize,
}

/// How a condition puts the comparisons of the two condition codes together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConditionOp {
    Or,
    And,
    JustX,
    JustY,
}

impl Instruction {
    pub const END: Self = Self(0x22 << 26);

    #[inline]
    const fn bits(self, pos: u32, len: u32) -> usize {
        (self.0 >> pos & ((1 << len) - 1)) as usize
    }
    #[inline]
    pub fn op(self) -> Op {
        OPS[self.bits(26, 6)]
    }
    /// `None` if this is not arithmetic. [`Op::Dst`] and [`Op::Lit`] have operands as well.
    #[inline]
    pub fn operands(self) -> Option<Operands> {
        let reg = |pos, len| self.bits(pos, len) as u8;
        let op = self.op();
        Some(match op {
            Op::Mad | Op::MadI => Operands {
                sources: match op {
                    Op::Mad => [reg(17, 5), reg(10, 7), reg(5, 5)],
                    _ => [reg(17, 5), reg(12, 5), reg(5, 7)],
                },
                wide: if op == Op::Mad { 1 } else { 2 },
                address: self.bits(22, 2),
                dest: self.bits(24, 5),
                descriptor: self.bits(0, 5),
            },
            Op::Break
            | Op::Nop
            | Op::End
            | Op::BreakC
            | Op::Call
            | Op::CallC
            | Op::CallU
            | Op::IfU
            | Op::IfC
            | Op::Loop
            | Op::Emit
            | Op::SetEmit
            | Op::JmpC
            | Op::JmpU
            | Op::Unknown => return None,
            _ => {
                let inverted = matches!(op, Op::DphI | Op::DstI | Op::SgeI | Op::SltI);
                Operands {
                    sources: if inverted { [reg(14, 5), reg(7, 7), 0] } else { [reg(12, 7), reg(7, 5), 0] },
                    wide: inverted as usize,
                    address: self.bits(19, 2),
                    dest: self.bits(21, 5),
                    descriptor: self.bits(0, 7),
                }
            }
        })
    }
    /// Comparisons of [`Op::Cmp`] for x and y: ==, !=, <, <=, >, >=. 6 and 7 are not known.
    pub fn comparisons(self) -> [usize; 2] {
        [self.bits(24, 3), self.bits(21, 3)]
    }

    /// Where a jump or call goes, where the second branch of an `if` is, or the last instruction of a loop.
    pub fn target(self) -> u32 {
        self.bits(10, 12) as u32
    }
    /// Length of the called code or of the second branch.
    pub fn count(self) -> u32 {
        self.bits(0, 8) as u32
    }
    /// [`Op::JmpU`] jumps if the uniform is not set.
    pub fn jumps_if_clear(self) -> bool {
        self.bits(0, 1) != 0
    }
    /// Bool uniform of [`Op::CallU`], [`Op::IfU`] and [`Op::JmpU`].
    pub fn bool_uniform(self) -> usize {
        self.bits(22, 4)
    }
    /// Int uniform of [`Op::Loop`].
    pub fn int_uniform(self) -> usize {
        self.bits(22, 2)
    }
    pub fn condition_op(self) -> ConditionOp {
        [ConditionOp::Or, ConditionOp::And, ConditionOp::JustX, ConditionOp::JustY][self.bits(22, 2)]
    }
    /// What the condition codes x and y are compared with.
    pub fn condition_reference(self) -> [bool; 2] {
        [self.bits(25, 1) != 0, self.bits(24, 1) != 0]
    }
    /// Whether the condition holds.
    #[inline]
    pub fn condition(self, codes: [bool; 2]) -> bool {
        let reference = self.condition_reference();
        let (x, y) = (codes[0] == reference[0], codes[1] == reference[1]);
        match self.condition_op() {
            ConditionOp::Or => x || y,
            ConditionOp::And => x && y,
            ConditionOp::JustX => x,
            ConditionOp::JustY => y,
        }
    }

    /// [`Op::SetEmit`]: place of the next vertex, 0 to 3. A triangle has no 3.
    pub fn emit_vertex(self) -> u8 {
        self.bits(24, 2) as u8
    }
    /// [`Op::SetEmit`]: the next vertex completes a triangle.
    pub fn emit_primitive(self) -> bool {
        self.bits(23, 1) != 0
    }
    /// [`Op::SetEmit`]: the triangle is turned round.
    pub fn emit_winding(self) -> bool {
        self.bits(22, 1) != 0
    }
}

/// Operand descriptor: which components an instruction reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swizzle(pub u32);
impl Swizzle {
    /// Whether component 0 to 3 of the result is written.
    #[inline]
    pub fn writes(self, component: usize) -> bool {
        self.0 & 8 >> component != 0
    }
    /// Component of the register that `component` of source 0, 1 or 2 comes from.
    #[inline]
    pub fn selector(self, source: usize, component: usize) -> usize {
        (self.0 >> (11 + 9 * source - 2 * component) & 3) as usize
    }
    #[inline]
    pub fn negates(self, source: usize) -> bool {
        self.0 >> (4 + 9 * source) & 1 != 0
    }
}
