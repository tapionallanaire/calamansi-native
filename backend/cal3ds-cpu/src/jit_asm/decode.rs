// SPDX-License-Identifier: GPL-3.0-or-later
//! What an ARM instruction is to the direct translator.
//!
//! Whether there is code for the instruction in the floating point mode it is run in is for the translator to say.

use cal3ds_api::VAddr;

/// Condition flags as a set, as in the upper half of NZCV.
pub mod flag {
    pub const N: u8 = 8;
    pub const Z: u8 = 4;
    pub const C: u8 = 2;
    pub const V: u8 = 1;
    pub const ALL: u8 = 15;
}

/// The data processing operations, in the order of their opcodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Alu {
    And,
    Eor,
    Sub,
    Rsb,
    Add,
    Adc,
    Sbc,
    Rsc,
    Tst,
    Teq,
    Cmp,
    Cmn,
    Orr,
    Mov,
    Bic,
    Mvn,
}

impl Alu {
    const ALL: [Self; 16] = [
        Self::And,
        Self::Eor,
        Self::Sub,
        Self::Rsb,
        Self::Add,
        Self::Adc,
        Self::Sbc,
        Self::Rsc,
        Self::Tst,
        Self::Teq,
        Self::Cmp,
        Self::Cmn,
        Self::Orr,
        Self::Mov,
        Self::Bic,
        Self::Mvn,
    ];

    /// Writes flags only.
    pub const fn compares(self) -> bool {
        matches!(self, Self::Tst | Self::Teq | Self::Cmp | Self::Cmn)
    }
    pub const fn uses_carry(self) -> bool {
        matches!(self, Self::Adc | Self::Sbc | Self::Rsc)
    }
    /// Has no first operand.
    pub const fn moves(self) -> bool {
        matches!(self, Self::Mov | Self::Mvn)
    }
    /// The others are bitwise: their carry is the shifter's, and they leave V.
    pub const fn is_arithmetic(self) -> bool {
        use Alu::*;
        matches!(self, Sub | Rsb | Add | Adc | Sbc | Rsc | Cmp | Cmn)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VArith {
    Add,
    Sub,
    Mul,
    Nmul,
    Div,
    Mla,
    Mls,
    Nmla,
    Nmls,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VUnary {
    Mov,
    Abs,
    Neg,
    Sqrt,
}

/// What an instruction does. The registers and the rest are in [`Inst`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// For the IR path. What comes after the instruction is code all the same.
    Unsupported,
    /// As above, and nothing can be said about what comes after it.
    Stop,
    Nop,

    DataProc(Alu),
    Mul,
    Mla,
    /// The long multiplies. `rd`: the upper word of the result, `rn`: the lower.
    Umull,
    Umlal,
    Smull,
    Smlal,
    /// SMULBB and the like: the top halves of `rn` and `rm`, or the bottom ones.
    Smulxy {
        n_top: bool,
        m_top: bool,
    },
    /// SMULWB, SMULWT.
    Smulwy {
        m_top: bool,
    },
    Smmul {
        round: bool,
    },
    /// SXTB, UXTB, SXTH, UXTH, and with a register added (`rn` != 15). `shift_amount`: rotation.
    Extend {
        half: bool,
        unsigned: bool,
    },
    Clz,
    Rev,
    Rev16,
    Revsh,
    Pkhbt,
    Pkhtb,

    /// One word, halfword or byte: `size` (log2), `sign_extend`.
    Load,
    Store,
    /// Two words, `rd` and `rd + 1`.
    LoadDual,
    StoreDual,
    LoadMulti,
    StoreMulti,

    B,
    Bl,
    Bx,
    BlxReg,

    /// `vd`: the first S register, `count` of them (two for each double register).
    VLoad,
    VStore,
    VLoadMulti,
    VStoreMulti,
    /// `vd`, `vn`, `vm` are S registers (the first of the two with `is_double`).
    VArith(VArith),
    VUnary(VUnary),
    VCmp {
        /// On quiet NaNs too.
        signals: bool,
        /// Against zero and not `vm`.
        zero: bool,
    },
    /// Float to integer, towards zero.
    VCvtToInt {
        unsigned: bool,
    },
    VCvtFromInt {
        unsigned: bool,
    },
    /// Between single and double.
    VCvtPrecision {
        to_single: bool,
    },
    /// `vn` to `rd` and back.
    VMovToCore,
    VMovFromCore,
    /// Two core registers (`rd`, `rn`) and two S registers from `vm` on.
    VMovTwoToCore,
    VMovTwoFromCore,
    /// The floating point comparison's flags into the program's.
    Vmrs,
    /// All of FPSCR, to `rd` and from `rm`. The latter is a branch, as the program goes on in the mode it sets, for
    /// which there is other code.
    VmrsFpscr,
    VmsrFpscr,
    /// A word of the coprocessor's state that is read where it is: opcode 2 of CP15 c13, 2 (user read and write) or
    /// 3 (user read only, the TLS address).
    MrcWord(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Shift {
    #[default]
    Lsl,
    Lsr,
    Asr,
    Ror,
    /// By one, through the carry.
    Rrx,
}

const SHIFTS: [Shift; 4] = [Shift::Lsl, Shift::Lsr, Shift::Asr, Shift::Ror];

/// Of an [`Op::Unsupported`] or [`Op::Stop`], only `pc`, `word`, `cond` and the flags mean anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inst {
    pub pc: VAddr,
    pub word: u32,
    pub op: Op,
    pub cond: u8,
    pub sets_flags: bool,

    pub rd: u8,
    pub rn: u8,
    pub rm: u8,
    pub rs: u8,

    // The second operand of a data processing instruction, the offset of a load or store
    pub has_imm: bool,
    pub imm: u32,
    /// The carry the shifter gives for an immediate. `None`: as it was.
    pub imm_carry: Option<bool>,
    pub shift: Shift,
    /// 1 to 32 for LSR and ASR.
    pub shift_amount: u8,
    /// Shifted by `rs`.
    pub shift_by_register: bool,

    // Loads and stores
    /// Log2 of the bytes.
    pub size: u8,
    pub sign_extend: bool,
    /// The offset is added before the access.
    pub pre: bool,
    pub add: bool,
    pub writeback: bool,
    /// The registers of a multiple transfer.
    pub list: u16,

    // Floating point
    pub vd: u8,
    pub vn: u8,
    pub vm: u8,
    pub count: u8,
    pub is_double: bool,

    /// Where a direct branch goes.
    pub target: VAddr,

    /// The flags it looks at, its condition's among them.
    pub flags_used: u8,
    /// Those it may set.
    pub flags_set: u8,
    /// Those it sets whatever happens.
    pub flags_set_always: u8,
}

impl Inst {
    pub const fn is_conditional(&self) -> bool {
        self.cond != 14
    }
    /// Whether it can go somewhere else than on to the next instruction.
    pub const fn is_branch(&self) -> bool {
        match self.op {
            Op::B | Op::Bl | Op::Bx | Op::BlxReg | Op::VmsrFpscr => true,
            Op::DataProc(alu) => self.rd == 15 && !alu.compares(),
            Op::Load => self.rd == 15,
            Op::LoadMulti => self.list & 0x8000 != 0,
            _ => false,
        }
    }
    /// Whether it never goes on to the next instruction. (A call comes back, as a rule, but not by going on.)
    pub const fn never_goes_on(&self) -> bool {
        self.is_branch() && !self.is_conditional()
    }
    /// The core registers it may write, the program counter not counted.
    pub const fn written_registers(&self) -> u16 {
        let rd = 1 << self.rd;
        let rn = 1 << self.rn;
        let base = if self.writeback { rn } else { 0 };
        let written = match self.op {
            Op::DataProc(alu) if alu.compares() => 0,
            Op::DataProc(_)
            | Op::Mul
            | Op::Mla
            | Op::Smulxy { .. }
            | Op::Smulwy { .. }
            | Op::Smmul { .. }
            | Op::Extend { .. }
            | Op::Clz
            | Op::Rev
            | Op::Rev16
            | Op::Revsh
            | Op::Pkhbt
            | Op::Pkhtb
            | Op::VMovToCore
            | Op::VmrsFpscr
            | Op::MrcWord(_) => rd,
            Op::Umull | Op::Umlal | Op::Smull | Op::Smlal | Op::VMovTwoToCore => rd | rn,
            Op::Load => rd | base,
            Op::LoadDual => rd | rd << 1 | base,
            Op::LoadMulti => self.list | base,
            Op::Store | Op::StoreDual | Op::StoreMulti | Op::VLoadMulti | Op::VStoreMulti => base,
            Op::Bl | Op::BlxReg => 1 << 14,
            _ => 0,
        };
        written & 0x7FFF
    }

    /// The shift by a constant of the operand in `rm`.
    fn immediate_shift(&mut self) {
        let amount = field(self.word, 7, 5) as u8;
        self.shift = SHIFTS[field(self.word, 5, 2) as usize];
        self.shift_amount = match (self.shift, amount) {
            (Shift::Lsr | Shift::Asr, 0) => 32,
            (Shift::Ror, 0) => {
                self.shift = Shift::Rrx;
                self.flags_used |= flag::C;
                1
            }
            _ => amount,
        };
    }
}

/// The flags a condition looks at.
pub const fn flags_of_condition(cond: u8) -> u8 {
    match cond >> 1 {
        0 => flag::Z,
        1 => flag::C,
        2 => flag::N,
        3 => flag::V,
        4 => flag::C | flag::Z,
        5 => flag::N | flag::V,
        6 => flag::N | flag::V | flag::Z,
        _ => 0,
    }
}

const fn field(word: u32, low: u32, bits: u32) -> u32 {
    word >> low & ((1 << bits) - 1)
}
const fn bit(word: u32, bit: u32) -> bool {
    word >> bit & 1 != 0
}
const fn reg(word: u32, low: u32) -> u8 {
    field(word, low, 4) as u8
}

pub fn decode(pc: VAddr, word: u32) -> Inst {
    let mut inst = Inst {
        pc,
        word,
        op: Op::Stop,
        cond: (word >> 28) as u8,
        sets_flags: false,
        rd: 0,
        rn: 0,
        rm: 0,
        rs: 0,
        has_imm: false,
        imm: 0,
        imm_carry: None,
        shift: Shift::Lsl,
        shift_amount: 0,
        shift_by_register: false,
        size: 2,
        sign_extend: false,
        pre: true,
        add: true,
        writeback: false,
        list: 0,
        vd: 0,
        vn: 0,
        vm: 0,
        count: 0,
        is_double: false,
        target: VAddr(0),
        flags_used: 0,
        flags_set: 0,
        flags_set_always: 0,
    };
    if inst.cond == 15 {
        inst.op = unconditional(&mut inst);
        return inst;
    }
    inst.flags_used = flags_of_condition(inst.cond);

    // Bits 24 and 20 of the miscellaneous instructions: comparisons that do not set flags
    let miscellaneous = word & 0x0190_0000 == 0x0100_0000;
    inst.op = match field(word, 25, 3) {
        0b000 if word & 0x90 == 0x90 => {
            if field(word, 5, 2) != 0 {
                extra_load_store(&mut inst)
            } else if field(word, 24, 4) == 0 {
                multiply(&mut inst)
            } else {
                Op::Unsupported
            }
        }
        0b000 if miscellaneous => miscellaneous_op(&mut inst),
        0b001 if miscellaneous => {
            let hint = word & 0x0FFF_FF00 == 0x0320_F000 && word & 0xFF <= 4;
            if hint { Op::Nop } else { Op::Unsupported }
        }
        0b000 | 0b001 => data_processing(&mut inst),
        0b011 if bit(word, 4) => media(&mut inst),
        0b010 | 0b011 => load_store(&mut inst),
        0b100 => multi_transfer(&mut inst),
        0b101 => {
            inst.target = VAddr(pc.0.wrapping_add(8).wrapping_add_signed((word << 8) as i32 >> 6));
            if bit(word, 24) { Op::Bl } else { Op::B }
        }
        _ => coprocessor(&mut inst),
    };
    inst.flags_set_always = if inst.is_conditional() { 0 } else { inst.flags_set };
    inst
}

fn data_processing(inst: &mut Inst) -> Op {
    let word = inst.word;
    let alu = Alu::ALL[field(word, 21, 4) as usize];
    inst.sets_flags = bit(word, 20);
    inst.rn = reg(word, 16);
    inst.rd = reg(word, 12);
    // (Should be zero. An `rd` of 15 in a comparison is something of old that nothing uses.)
    if alu.compares() && inst.rd != 0 || alu.moves() && inst.rn != 0 {
        return Op::Unsupported;
    }

    let mut shifter_sets_carry = false;
    if bit(word, 25) {
        inst.has_imm = true;
        let rotation = field(word, 8, 4) * 2;
        inst.imm = (word & 0xFF).rotate_right(rotation);
        if rotation != 0 {
            inst.imm_carry = Some(bit(inst.imm, 31));
            shifter_sets_carry = true;
        }
    } else {
        inst.rm = reg(word, 0);
        if bit(word, 4) {
            inst.shift_by_register = true;
            inst.rs = reg(word, 8);
            inst.shift = SHIFTS[field(word, 5, 2) as usize];
            if inst.rs == 15 || inst.rm == 15 || !alu.moves() && inst.rn == 15 || !alu.compares() && inst.rd == 15 {
                return Op::Unsupported;
            }
        } else {
            inst.immediate_shift();
            if inst.shift == Shift::Rrx && inst.rm == 15 {
                return Op::Unsupported;
            }
            shifter_sets_carry = inst.shift != Shift::Lsl || inst.shift_amount != 0;
        }
    }

    if alu.uses_carry() {
        inst.flags_used |= flag::C;
    }
    if !alu.compares() && inst.rd == 15 {
        // A return from an exception with the flag set, a branch without
        return if inst.sets_flags { Op::Unsupported } else { Op::DataProc(alu) };
    }
    if inst.sets_flags {
        inst.flags_set = if alu.is_arithmetic() {
            flag::ALL
        } else if inst.shift_by_register {
            // Whether the carry changes is known when it runs
            return Op::Unsupported;
        } else {
            flag::N | flag::Z | if shifter_sets_carry { flag::C } else { 0 }
        };
    }
    Op::DataProc(alu)
}

fn multiply(inst: &mut Inst) -> Op {
    let word = inst.word;
    inst.sets_flags = bit(word, 20);
    inst.rd = reg(word, 16);
    inst.rn = reg(word, 12);
    inst.rs = reg(word, 8);
    inst.rm = reg(word, 0);
    if inst.rd == 15 || inst.rs == 15 || inst.rm == 15 {
        return Op::Unsupported;
    }
    let op = match field(word, 21, 3) {
        0 if inst.rn == 0 => Op::Mul,
        1 if inst.rn != 15 => Op::Mla,
        long @ 4..=7 if inst.rn != 15 && inst.rd != inst.rn && !inst.sets_flags => {
            return [Op::Umull, Op::Umlal, Op::Smull, Op::Smlal][long as usize - 4];
        }
        _ => return Op::Unsupported,
    };
    if inst.sets_flags {
        inst.flags_set = flag::N | flag::Z;
    }
    op
}

/// Halfwords, signed bytes and halfwords, double words.
fn extra_load_store(inst: &mut Inst) -> Op {
    let word = inst.word;
    let load = bit(word, 20);
    let kind = field(word, 5, 2);
    inst.pre = bit(word, 24);
    inst.add = bit(word, 23);
    inst.writeback = !inst.pre || bit(word, 21);
    inst.rn = reg(word, 16);
    inst.rd = reg(word, 12);
    if !inst.pre && bit(word, 21) {
        return Op::Unsupported;
    }
    if bit(word, 22) {
        inst.has_imm = true;
        inst.imm = field(word, 8, 4) << 4 | field(word, 0, 4);
    } else {
        if field(word, 8, 4) != 0 {
            return Op::Unsupported;
        }
        inst.rm = reg(word, 0);
        if inst.rm == 15 {
            return Op::Unsupported;
        }
    }

    let op = match (kind, load) {
        (1, _) => {
            inst.size = 1;
            if load { Op::Load } else { Op::Store }
        }
        (_, true) => {
            inst.size = if kind == 2 { 0 } else { 1 };
            inst.sign_extend = true;
            Op::Load
        }
        (2, false) => Op::LoadDual,
        (_, false) => Op::StoreDual,
    };
    let loads = matches!(op, Op::Load | Op::LoadDual);
    let in_pair = |r: u8| r == inst.rd || r == inst.rd + 1;
    if inst.rd == 15 {
        return Op::Unsupported;
    }
    if matches!(op, Op::LoadDual | Op::StoreDual)
        && (inst.rd & 1 != 0
            || inst.rd == 14
            || inst.writeback && in_pair(inst.rn)
            || !inst.has_imm && loads && in_pair(inst.rm))
    {
        return Op::Unsupported;
    }
    if bad_writeback(inst) || inst.rn == 15 && (!inst.has_imm || !loads) {
        return Op::Unsupported;
    }
    op
}

/// A base that is written back and is also something else.
fn bad_writeback(inst: &Inst) -> bool {
    inst.writeback && (inst.rn == 15 || inst.rn == inst.rd || !inst.has_imm && inst.rn == inst.rm)
}

fn miscellaneous_op(inst: &mut Inst) -> Op {
    let word = inst.word;
    let op = field(word, 21, 2);
    match field(word, 4, 4) {
        kind @ (0b0001 | 0b0011) if op == 1 && word & 0x000F_FF00 == 0x000F_FF00 => {
            inst.rm = reg(word, 0);
            match kind {
                _ if inst.rm == 15 => Op::Unsupported,
                0b0001 => Op::Bx,
                _ => Op::BlxReg,
            }
        }
        0b0001 if op == 3 && word & 0x000F_0F00 == 0x000F_0F00 => {
            inst.rd = reg(word, 12);
            inst.rm = reg(word, 0);
            if inst.rd == 15 || inst.rm == 15 { Op::Unsupported } else { Op::Clz }
        }
        0b1000 | 0b1010 | 0b1100 | 0b1110 => {
            inst.rd = reg(word, 16);
            inst.rm = reg(word, 8);
            inst.rn = reg(word, 0);
            if inst.rd == 15 || inst.rm == 15 || inst.rn == 15 || field(word, 12, 4) != 0 {
                return Op::Unsupported;
            }
            let m_top = bit(word, 6);
            match op {
                3 => Op::Smulxy { n_top: bit(word, 5), m_top },
                1 if bit(word, 5) => Op::Smulwy { m_top },
                _ => Op::Unsupported,
            }
        }
        _ => Op::Unsupported,
    }
}

fn load_store(inst: &mut Inst) -> Op {
    let word = inst.word;
    let load = bit(word, 20);
    inst.pre = bit(word, 24);
    inst.add = bit(word, 23);
    inst.writeback = !inst.pre || bit(word, 21);
    inst.size = if bit(word, 22) { 0 } else { 2 };
    inst.rn = reg(word, 16);
    inst.rd = reg(word, 12);
    if !inst.pre && bit(word, 21) {
        return Op::Unsupported;
    }
    if !bit(word, 25) {
        inst.has_imm = true;
        inst.imm = field(word, 0, 12);
    } else {
        inst.rm = reg(word, 0);
        if inst.rm == 15 {
            return Op::Unsupported;
        }
        inst.immediate_shift();
    }
    if inst.rd == 15 && (!load || inst.size != 2) || bad_writeback(inst) || inst.rn == 15 && !load {
        return Op::Unsupported;
    }
    if load { Op::Load } else { Op::Store }
}

fn media(inst: &mut Inst) -> Op {
    let word = inst.word;
    let op1 = field(word, 20, 5);
    let op2 = field(word, 5, 3);
    inst.rd = reg(word, 12);
    inst.rn = reg(word, 16);
    inst.rm = reg(word, 0);

    let op = match op1 {
        0b01000..=0b01111 if op2 == 0b011 => {
            // (The forms that extend two bytes at once, SXTB16 and the like, are not of these)
            if !bit(op1, 1) || field(word, 8, 2) != 0 {
                return Op::Unsupported;
            }
            inst.shift_amount = field(word, 10, 2) as u8 * 8;
            Op::Extend { half: bit(op1, 0), unsigned: bit(op1, 2) }
        }
        0b01000 if word & 0x30 == 0x10 => {
            if inst.rn == 15 {
                return Op::Unsupported;
            }
            inst.shift_amount = field(word, 7, 5) as u8;
            if bit(word, 6) {
                inst.shift = Shift::Asr;
                if inst.shift_amount == 0 {
                    inst.shift_amount = 32;
                }
                Op::Pkhtb
            } else {
                Op::Pkhbt
            }
        }
        0b01011 if word & 0x000F_0FF0 == 0x000F_0F30 => Op::Rev,
        0b01011 if word & 0x000F_0FF0 == 0x000F_0FB0 => Op::Rev16,
        0b01111 if word & 0x000F_0FF0 == 0x000F_0FB0 => Op::Revsh,
        // SMMUL: `rd` is in the place of `rn`, and there is nothing to add
        0b10101 if op2 <= 1 && inst.rd == 15 => {
            inst.rd = reg(word, 16);
            inst.rn = reg(word, 0);
            inst.rm = reg(word, 8);
            if inst.rn == 15 {
                return Op::Unsupported;
            }
            Op::Smmul { round: op2 == 1 }
        }
        // Permanently undefined
        0b11111 if op2 == 0b111 => return Op::Stop,
        _ => return Op::Unsupported,
    };
    if inst.rd == 15 || inst.rm == 15 { Op::Unsupported } else { op }
}

fn multi_transfer(inst: &mut Inst) -> Op {
    let word = inst.word;
    let load = bit(word, 20);
    inst.pre = bit(word, 24);
    inst.add = bit(word, 23);
    inst.writeback = bit(word, 21);
    inst.rn = reg(word, 16);
    inst.list = word as u16;
    // Bit 22: the registers of the user mode, or a return from an exception
    if bit(word, 22)
        || inst.rn == 15
        || inst.list == 0
        || !load && bit(word, 15)
        || inst.writeback && bit(word, inst.rn as u32)
    {
        return Op::Unsupported;
    }
    if load { Op::LoadMulti } else { Op::StoreMulti }
}

/// The S register that four bits and one name, or the first of the double register. There are 16 doubles only: `None`
/// beyond what the processor has.
fn v_reg(four: u32, one: bool, double: bool) -> Option<u8> {
    match (double, one) {
        (false, _) => Some(four as u8 * 2 + one as u8),
        (true, false) => Some(four as u8 * 2),
        (true, true) => None,
    }
}

fn vfp_load_store(inst: &mut Inst) -> Op {
    let word = inst.word;
    let load = bit(word, 20);
    let (p, u, d, w) = (bit(word, 24), bit(word, 23), bit(word, 22), bit(word, 21));
    inst.is_double = bit(word, 8);
    inst.rn = reg(word, 16);

    if !p && !u && !w {
        // Two core registers at once
        if !d || word & 0x00D0 != 0x0010 {
            return Op::Stop;
        }
        inst.rd = reg(word, 12);
        let Some(vm) = v_reg(field(word, 0, 4), bit(word, 5), inst.is_double) else {
            return Op::Unsupported;
        };
        inst.vm = vm;
        if inst.rd == 15 || inst.rn == 15 || vm == 31 || load && inst.rd == inst.rn {
            return Op::Unsupported;
        }
        return if load { Op::VMovTwoToCore } else { Op::VMovTwoFromCore };
    }

    let Some(vd) = v_reg(field(word, 12, 4), d, inst.is_double) else {
        return Op::Unsupported;
    };
    inst.vd = vd;
    let words = word as u8;
    inst.imm = words as u32 * 4;
    inst.add = u;
    inst.has_imm = true;
    if p && !w {
        inst.count = if inst.is_double { 2 } else { 1 };
        return match load {
            true => Op::VLoad,
            false if inst.rn == 15 => Op::Unsupported,
            false => Op::VStore,
        };
    }
    if p == u {
        return Op::Stop;
    }
    inst.writeback = w;
    inst.pre = p;
    // An odd number of words with doubles: FLDMX and FSTMX
    if inst.is_double && words & 1 != 0 || words == 0 || vd as u32 + words as u32 > 32 || inst.rn == 15 {
        return Op::Unsupported;
    }
    inst.count = words;
    if load { Op::VLoadMulti } else { Op::VStoreMulti }
}

fn vfp_data_processing(inst: &mut Inst) -> Op {
    let word = inst.word;
    let double = bit(word, 8);
    inst.is_double = double;
    let seven = bit(word, 7);
    let vn4 = field(word, 16, 4);
    let vd = |double| v_reg(field(word, 12, 4), bit(word, 22), double);
    let vn = |double| v_reg(vn4, seven, double);
    let vm = |double| v_reg(field(word, 0, 4), bit(word, 5), double);

    let opcode = (bit(word, 23) as u32) << 3 | field(word, 20, 2) << 1 | bit(word, 6) as u32;
    let three = match opcode {
        0b0000 => Some(VArith::Mla),
        0b0001 => Some(VArith::Mls),
        0b0010 => Some(VArith::Nmls),
        0b0011 => Some(VArith::Nmla),
        0b0100 => Some(VArith::Mul),
        0b0101 => Some(VArith::Nmul),
        0b0110 => Some(VArith::Add),
        0b0111 => Some(VArith::Sub),
        0b1000 => Some(VArith::Div),
        0b1111 => None,
        _ => return Op::Unsupported,
    };
    let (op, registers) = if let Some(three) = three {
        (Op::VArith(three), (vd(double), vn(double), vm(double)))
    } else {
        let same = (vd(double), Some(0), vm(double));
        match vn4 {
            0b0000 => (Op::VUnary(if seven { VUnary::Abs } else { VUnary::Mov }), same),
            0b0001 => (Op::VUnary(if seven { VUnary::Sqrt } else { VUnary::Neg }), same),
            0b0100 => (Op::VCmp { signals: seven, zero: false }, same),
            0b0101 if word & 0x2F == 0 => (Op::VCmp { signals: seven, zero: true }, same),
            0b0111 if seven => (Op::VCvtPrecision { to_single: double }, (vd(!double), Some(0), vm(double))),
            0b1000 => (Op::VCvtFromInt { unsigned: !seven }, (vd(double), Some(0), vm(false))),
            // (Without bit 7 it rounds as FPSCR says)
            0b1100 | 0b1101 if seven => (Op::VCvtToInt { unsigned: vn4 == 0b1100 }, (vd(false), Some(0), vm(double))),
            _ => return Op::Unsupported,
        }
    };
    let (Some(vd), Some(vn), Some(vm)) = registers else {
        return Op::Unsupported;
    };
    (inst.vd, inst.vn, inst.vm) = (vd, vn, vm);
    op
}

fn coprocessor(inst: &mut Inst) -> Op {
    let word = inst.word;
    if field(word, 24, 2) == 3 {
        // SVC
        return Op::Unsupported;
    }
    match field(word, 8, 4) {
        10 | 11 if !bit(word, 25) => vfp_load_store(inst),
        10 | 11 if !bit(word, 4) => vfp_data_processing(inst),
        10 | 11 if word & 0x0FE0_0F7F == 0x0E00_0A10 => {
            inst.rd = reg(word, 12);
            inst.vn = field(word, 16, 4) as u8 * 2 + bit(word, 7) as u8;
            match bit(word, 20) {
                _ if inst.rd == 15 => Op::Unsupported,
                true => Op::VMovToCore,
                false => Op::VMovFromCore,
            }
        }
        10 | 11 if word & 0x0FFF_FFFF == 0x0EF1_FA10 => {
            inst.flags_set = flag::ALL;
            Op::Vmrs
        }
        10 | 11 if word & 0x0FFF_0FFF == 0x0EF1_0A10 => {
            // (15 is the one above)
            inst.rd = reg(word, 12);
            Op::VmrsFpscr
        }
        10 | 11 if word & 0x0FFF_0FFF == 0x0EE1_0A10 => {
            inst.rm = reg(word, 12);
            if inst.rm == 15 || inst.is_conditional() { Op::Unsupported } else { Op::VmsrFpscr }
        }
        // MRC p15, 0, rd, c13, c0, 2 or 3: the thread's pointers
        15 if word & 0x0FFF_0F1F == 0x0E1D_0F10 => {
            inst.rd = reg(word, 12);
            match field(word, 5, 3) as u8 {
                which @ (2 | 3) if inst.rd != 15 => Op::MrcWord(which),
                _ => Op::Unsupported,
            }
        }
        _ => Op::Unsupported,
    }
}

fn unconditional(inst: &mut Inst) -> Op {
    // Preloads, which nothing is done for. (Bit 25, an offset in a register, is let through. The C++ has a second
    // comparison for that form, which can never be true.)
    if inst.word & 0xFD70_F000 == 0xF550_F000 {
        inst.cond = 14;
        return Op::Nop;
    }
    // BLX to Thumb code comes back as a rule; so does what else there is here
    Op::Unsupported
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words, as clang makes them of the text.
    #[rustfmt::skip]
    const SEEDS: &[(u32, &str, Op)] = &[
        (0xE292_14FF, "adds r1, r2, #0xFF000000", Op::DataProc(Alu::Add)),
        (0xE054_3025, "subs r3, r4, r5, lsr #32", Op::DataProc(Alu::Sub)),
        (0xE261_0000, "rsb r0, r1, #0", Op::DataProc(Alu::Rsb)),
        (0xE0B1_0312, "adcs r0, r1, r2, lsl r3", Op::DataProc(Alu::Adc)),
        (0xE0CA_91CB, "sbc r9, r10, r11, asr #3", Op::DataProc(Alu::Sbc)),
        (0xE2E1_0001, "rsc r0, r1, #1", Op::DataProc(Alu::Rsc)),
        (0xE1B0_0061, "movs r0, r1, rrx", Op::DataProc(Alu::Mov)),
        (0xE011_0002, "ands r0, r1, r2", Op::DataProc(Alu::And)),
        (0xE231_010F, "eors r0, r1, #0xC0000003", Op::DataProc(Alu::Eor)),
        (0xE191_03E2, "orrs r0, r1, r2, ror #7", Op::DataProc(Alu::Orr)),
        (0xE1C1_0372, "bic r0, r1, r2, ror r3", Op::DataProc(Alu::Bic)),
        (0x13E0_0000, "mvnne r0, #0", Op::DataProc(Alu::Mvn)),
        (0xE311_0102, "tst r1, #0x80000000", Op::DataProc(Alu::Tst)),
        (0xE131_0002, "teq r1, r2", Op::DataProc(Alu::Teq)),
        (0xE15E_000D, "cmp r14, r13", Op::DataProc(Alu::Cmp)),
        (0x8171_0312, "cmnhi r1, r2, lsl r3", Op::DataProc(Alu::Cmn)),
        (0xE1A0_F00E, "mov pc, lr", Op::DataProc(Alu::Mov)),
        (0xE28F_0008, "add r0, pc, #8", Op::DataProc(Alu::Add)),
        (0xE011_0392, "muls r1, r2, r3", Op::Mul),
        (0x0021_4392, "mlaeq r1, r2, r3, r4", Op::Mla),
        (0xE082_1493, "umull r1, r2, r3, r4", Op::Umull),
        (0xE0A2_1493, "umlal r1, r2, r3, r4", Op::Umlal),
        (0xE0C2_1493, "smull r1, r2, r3, r4", Op::Smull),
        (0xE0E2_1493, "smlal r1, r2, r3, r4", Op::Smlal),
        (0xE161_03A2, "smultb r1, r2, r3", Op::Smulxy { n_top: true, m_top: false }),
        (0xE161_03C2, "smulbt r1, r2, r3", Op::Smulxy { n_top: false, m_top: true }),
        (0xE121_03E2, "smulwt r1, r2, r3", Op::Smulwy { m_top: true }),
        (0xE751_F332, "smmulr r1, r2, r3", Op::Smmul { round: true }),
        (0xE751_F312, "smmul r1, r2, r3", Op::Smmul { round: false }),
        (0xE6AF_1472, "sxtb r1, r2, ror #8", Op::Extend { half: false, unsigned: false }),
        (0xE6F2_1C73, "uxtah r1, r2, r3, ror #24", Op::Extend { half: true, unsigned: true }),
        (0xE16F_1F12, "clz r1, r2", Op::Clz),
        (0xE6BF_1F32, "rev r1, r2", Op::Rev),
        (0xE6BF_1FB2, "rev16 r1, r2", Op::Rev16),
        (0xE6FF_1FB2, "revsh r1, r2", Op::Revsh),
        (0xE682_1213, "pkhbt r1, r2, r3, lsl #4", Op::Pkhbt),
        (0xE682_1053, "pkhtb r1, r2, r3, asr #32", Op::Pkhtb),
        (0xE791_0002, "ldr r0, [r1, r2, ror #0]", Op::Load),
        (0xE571_0004, "ldrb r0, [r1, #-4]!", Op::Load),
        (0xE791_0022, "ldr r0, [r1, r2, lsr #32]", Op::Load),
        (0xE49D_F004, "ldr pc, [sp], #4", Op::Load),
        (0xE791_0062, "ldr r0, [r1, r2, rrx]", Op::Load),
        (0xE0D1_00F2, "ldrsh r0, [r1], #2", Op::Load),
        (0xE111_00D2, "ldrsb r0, [r1, -r2]", Op::Load),
        (0xE1DF_02B4, "ldrh r0, [pc, #0x24]", Op::Load),
        (0xE1A1_00B2, "strh r0, [r1, r2]!", Op::Store),
        (0xE641_0142, "strb r0, [r1], -r2, asr #2", Op::Store),
        (0xE52D_E004, "str lr, [sp, #-4]!", Op::Store),
        (0xE1C4_20D8, "ldrd r2, r3, [r4, #8]", Op::LoadDual),
        (0xE084_20F5, "strd r2, r3, [r4], r5", Op::StoreDual),
        (0xE8BD_80F0, "ldmia sp!, {r4-r7, pc}", Op::LoadMulti),
        (0xE910_0006, "ldmdb r0, {r1, r2}", Op::LoadMulti),
        (0xE92D_40F0, "stmdb sp!, {r4-r7, lr}", Op::StoreMulti),
        (0xEAFF_FFBE, "b .-0x100", Op::B),
        (0x1B00_003E, "blne .+0x100", Op::Bl),
        (0xE12F_FF1E, "bx lr", Op::Bx),
        (0xE12F_FF33, "blx r3", Op::BlxReg),
        (0xED51_1A02, "vldr s3, [r1, #-8]", Op::VLoad),
        (0xED9F_3B02, "vldr d3, [pc, #8]", Op::VLoad),
        (0xED81_3BFF, "vstr d3, [r1, #1020]", Op::VStore),
        (0xECF0_0A03, "vldmia r0!, {s1-s3}", Op::VLoadMulti),
        (0xED30_2B08, "vldmdb r0!, {d2-d5}", Op::VLoadMulti),
        (0xED2D_8B10, "vpush {d8-d15}", Op::VStoreMulti),
        (0xEE71_0A21, "vadd.f32 s1, s2, s3", Op::VArith(VArith::Add)),
        (0xEE32_1B43, "vsub.f64 d1, d2, d3", Op::VArith(VArith::Sub)),
        (0xEE61_0A21, "vmul.f32 s1, s2, s3", Op::VArith(VArith::Mul)),
        (0xEE61_0A61, "vnmul.f32 s1, s2, s3", Op::VArith(VArith::Nmul)),
        (0xEE82_1B03, "vdiv.f64 d1, d2, d3", Op::VArith(VArith::Div)),
        (0xEE41_0A21, "vmla.f32 s1, s2, s3", Op::VArith(VArith::Mla)),
        (0xEE41_0A61, "vmls.f32 s1, s2, s3", Op::VArith(VArith::Mls)),
        (0xEE51_0A61, "vnmla.f32 s1, s2, s3", Op::VArith(VArith::Nmla)),
        (0xEE51_0A21, "vnmls.f32 s1, s2, s3", Op::VArith(VArith::Nmls)),
        (0xEEF0_0A41, "vmov.f32 s1, s2", Op::VUnary(VUnary::Mov)),
        (0xEEB0_1BC2, "vabs.f64 d1, d2", Op::VUnary(VUnary::Abs)),
        (0xEEF1_0A41, "vneg.f32 s1, s2", Op::VUnary(VUnary::Neg)),
        (0xEEF1_0AC1, "vsqrt.f32 s1, s2", Op::VUnary(VUnary::Sqrt)),
        (0xEEF4_0A41, "vcmp.f32 s1, s2", Op::VCmp { signals: false, zero: false }),
        (0xEEB4_1BC2, "vcmpe.f64 d1, d2", Op::VCmp { signals: true, zero: false }),
        (0xEEF5_0AC0, "vcmpe.f32 s1, #0", Op::VCmp { signals: true, zero: true }),
        (0xEEFD_0AC1, "vcvt.s32.f32 s1, s2", Op::VCvtToInt { unsigned: false }),
        (0xEEFC_0BC2, "vcvt.u32.f64 s1, d2", Op::VCvtToInt { unsigned: true }),
        (0xEEF8_0AC1, "vcvt.f32.s32 s1, s2", Op::VCvtFromInt { unsigned: false }),
        (0xEEB8_1B61, "vcvt.f64.u32 d1, s3", Op::VCvtFromInt { unsigned: true }),
        (0xEEB7_1AE1, "vcvt.f64.f32 d1, s3", Op::VCvtPrecision { to_single: false }),
        (0xEEF7_1BC1, "vcvt.f32.f64 s3, d1", Op::VCvtPrecision { to_single: true }),
        (0xEE11_1A90, "vmov r1, s3", Op::VMovToCore),
        (0xEE01_1A90, "vmov s3, r1", Op::VMovFromCore),
        (0xEC52_1A31, "vmov r1, r2, s3, s4", Op::VMovTwoToCore),
        (0xEC42_1B13, "vmov d3, r1, r2", Op::VMovTwoFromCore),
        (0xEEF1_FA10, "vmrs APSR_nzcv, fpscr", Op::Vmrs),
        (0xEEF1_1A10, "vmrs r1, fpscr", Op::VmrsFpscr),
        (0xEEE1_1A10, "vmsr fpscr, r1", Op::VmsrFpscr),
        (0xEE1D_1F70, "mrc p15, 0, r1, c13, c0, 3", Op::MrcWord(3)),
        (0xEE1D_1F50, "mrc p15, 0, r1, c13, c0, 2", Op::MrcWord(2)),
        (0xF5D1_F004, "pld [r1, #4]", Op::Nop),
        (0xF7D1_F002, "pld [r1, r2]", Op::Nop),
        (0xE320_F000, "nop", Op::Nop),
        (0xE7F0_00F0, "udf #0", Op::Stop),
        (0xEF00_0032, "svc #0x32", Op::Unsupported),
        (0xE192_1F9F, "ldrex r1, [r2]", Op::Unsupported),
        (0xE10F_1000, "mrs r1, cpsr", Op::Unsupported),
        (0xE652_1F93, "uadd8 r1, r2, r3", Op::Unsupported),
        (0xE68F_1072, "sxtb16 r1, r2", Op::Unsupported),
        (0xE042_1493, "umaal r1, r2, r3, r4", Op::Unsupported),
        (0xE103_1052, "qadd r1, r2, r3", Op::Unsupported),
        (0xE8DD_0006, "ldmia sp, {r1, r2}^", Op::Unsupported),
        (0xE25E_F004, "subs pc, lr, #4", Op::Unsupported),
        (0xE1B0_0211, "movs r0, r1, lsl r2", Op::Unsupported),
        (0xEEFD_0A41, "vcvtr.s32.f32 s1, s2", Op::Unsupported),
        (0xEDD1_0B00, "vldr d16, [r1]", Op::Unsupported),
        (0xFA00_0000, "blx .+8", Op::Unsupported),
    ];

    #[test]
    fn knows_each_kind() {
        for (word, text, op) in SEEDS {
            assert_eq!(decode(VAddr(0x0010_0000), *word).op, *op, "{text}");
        }
    }

    fn of(text: &str) -> Inst {
        let (word, ..) = SEEDS.iter().find(|(_, t, _)| *t == text).expect(text);
        decode(VAddr(0x0010_0000), *word)
    }

    #[test]
    fn takes_operands_apart() {
        let i = of("adds r1, r2, #0xFF000000");
        assert_eq!((i.rd, i.rn, i.imm, i.imm_carry), (1, 2, 0xFF00_0000, Some(true)));
        assert_eq!((i.flags_used, i.flags_set, i.flags_set_always), (0, flag::ALL, flag::ALL));
        let i = of("mvnne r0, #0");
        assert_eq!((i.imm_carry, i.flags_used, i.is_conditional()), (None, flag::Z, true));
        let i = of("subs r3, r4, r5, lsr #32");
        assert_eq!((i.shift, i.shift_amount), (Shift::Lsr, 32));
        let i = of("movs r0, r1, rrx");
        assert_eq!((i.shift, i.shift_amount, i.flags_used), (Shift::Rrx, 1, flag::C));
        assert_eq!(i.flags_set, flag::N | flag::Z | flag::C);
        assert_eq!(of("ands r0, r1, r2").flags_set, flag::N | flag::Z);
        let i = of("cmnhi r1, r2, lsl r3");
        assert_eq!((i.flags_used, i.flags_set, i.flags_set_always), (flag::C | flag::Z, flag::ALL, 0));
        assert_eq!(i.written_registers(), 0);
        assert!(of("mov pc, lr").never_goes_on());

        let i = of("umull r1, r2, r3, r4");
        assert_eq!((i.rd, i.rn, i.rm, i.rs, i.written_registers()), (2, 1, 3, 4, 0b110));
        let i = of("ldrb r0, [r1, #-4]!");
        assert_eq!((i.size, i.pre, i.add, i.writeback, i.imm, i.written_registers()), (0, true, false, true, 4, 0b11));
        let i = of("ldmia sp!, {r4-r7, pc}");
        assert_eq!((i.list, i.is_branch(), i.written_registers()), (0x80F0, true, 0x20F0));
        assert_eq!(of("strd r2, r3, [r4], r5").written_registers(), 1 << 4);
        assert_eq!(of("ldrd r2, r3, [r4, #8]").written_registers(), 0b1100);

        assert_eq!(of("b .-0x100").target, VAddr(0x000F_FF00));
        let i = of("blne .+0x100");
        assert_eq!(
            (i.target, i.is_branch(), i.never_goes_on(), i.written_registers()),
            (VAddr(0x0010_0100), true, false, 1 << 14)
        );

        let i = of("vldmdb r0!, {d2-d5}");
        assert_eq!((i.vd, i.count, i.is_double, i.pre, i.add, i.imm), (4, 8, true, true, false, 32));
        let i = of("vcvt.f64.f32 d1, s3");
        assert_eq!((i.vd, i.vm), (2, 3));
        let i = of("vcvt.f32.f64 s3, d1");
        assert_eq!((i.vd, i.vm), (3, 2));
        let i = of("vmov r1, r2, s3, s4");
        assert_eq!((i.rd, i.rn, i.vm), (1, 2, 3));
        assert_eq!(of("vmrs APSR_nzcv, fpscr").flags_set_always, flag::ALL);
        assert!(of("vmsr fpscr, r1").never_goes_on());
        // Unconditional by its encoding, and always taken.
        assert_eq!(of("pld [r1, #4]").cond, 14);
    }

    /// The number of an operation in the C++, and its `sub`.
    fn cpp_op(op: Op) -> (u64, u64) {
        let two = |low: bool, high: bool| low as u64 | (high as u64) << 1;
        match op {
            Op::Unsupported => (0, 0),
            Op::Stop => (1, 0),
            Op::Nop => (2, 0),
            Op::DataProc(alu) => (3, alu as u64),
            Op::Mul => (4, 0),
            Op::Mla => (5, 0),
            Op::Umull => (6, 0),
            Op::Umlal => (7, 0),
            Op::Smull => (8, 0),
            Op::Smlal => (9, 0),
            Op::Smulxy { n_top, m_top } => (10, two(n_top, m_top)),
            Op::Smulwy { m_top } => (11, two(false, m_top)),
            Op::Smmul { round } => (12, round as u64),
            Op::Extend { half, unsigned } => (13, two(half, unsigned)),
            Op::Clz => (14, 0),
            Op::Rev => (15, 0),
            Op::Rev16 => (16, 0),
            Op::Revsh => (17, 0),
            Op::Pkhbt => (18, 0),
            Op::Pkhtb => (19, 0),
            Op::Load => (20, 0),
            Op::Store => (21, 0),
            Op::LoadDual => (22, 0),
            Op::StoreDual => (23, 0),
            Op::LoadMulti => (24, 0),
            Op::StoreMulti => (25, 0),
            Op::B => (26, 0),
            Op::Bl => (27, 0),
            Op::Bx => (28, 0),
            Op::BlxReg => (29, 0),
            Op::VLoad => (30, 0),
            Op::VStore => (31, 0),
            Op::VLoadMulti => (32, 0),
            Op::VStoreMulti => (33, 0),
            Op::VArith(op) => (34, op as u64),
            Op::VUnary(op) => (35, op as u64),
            Op::VCmp { signals, zero } => (36, two(signals, zero)),
            Op::VCvtToInt { unsigned } => (37, unsigned as u64),
            Op::VCvtFromInt { unsigned } => (38, unsigned as u64),
            Op::VCvtPrecision { to_single } => (39, to_single as u64),
            Op::VMovToCore => (40, 0),
            Op::VMovFromCore => (41, 0),
            Op::VMovTwoToCore => (42, 0),
            Op::VMovTwoFromCore => (43, 0),
            Op::Vmrs => (44, 0),
            Op::VmrsFpscr => (45, 0),
            Op::VmsrFpscr => (46, 0),
            Op::MrcWord(which) => (47, which as u64),
        }
    }

    fn mix(hash: u64, value: u64) -> u64 {
        (hash.rotate_left(5) ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }

    /// Adds all that is known of an instruction to a hash. Of one that is not supported the C++ leaves behind what it
    /// had found until then, which nothing looks at.
    fn digest(hash: u64, word: u32) -> u64 {
        let pc = VAddr(word.wrapping_mul(0x9E37_79B1) & !3);
        let i = decode(pc, word);
        assert_eq!((i.pc, i.word), (pc, word));
        let (op, sub) = cpp_op(i.op);
        let bytes = |b: [u8; 8]| u64::from_le_bytes(b);
        let hash = mix(hash, bytes([op as u8, i.cond, i.flags_used, i.flags_set, i.flags_set_always, 0, 0, 0]));
        if op < 2 {
            return hash;
        }
        let carry = i.imm_carry.map_or(2, u8::from);
        let list = i.list.to_le_bytes();
        let ends = [i.is_branch() as u64, i.never_goes_on() as u64];
        [
            bytes([sub as u8, i.sets_flags as u8, i.rd, i.rn, i.rm, i.rs, carry, i.shift as u8]),
            i.imm as u64 | bytes([0, 0, 0, 0, i.has_imm as u8, i.shift_amount, i.shift_by_register as u8, i.size]),
            bytes([
                i.sign_extend as u8,
                i.pre as u8,
                i.add as u8,
                i.writeback as u8,
                list[0],
                list[1],
                i.is_double as u8,
                i.count,
            ]),
            i.target.0 as u64 | bytes([0, 0, 0, 0, i.vd, i.vn, i.vm, 0]),
            i.written_registers() as u64 | ends[0] << 16 | ends[1] << 17,
        ]
        .into_iter()
        .fold(hash, mix)
    }

    /// The same words through the C++ (dynarmic 957e9563b7e1) gave these hashes.
    #[test]
    fn agrees_with_the_cpp() {
        let mut near = 0;
        for (seed, ..) in SEEDS {
            // Up to three bits changed
            for a in 0..32 {
                for b in a..32 {
                    for c in b..32 {
                        near = digest(near, seed ^ (1 << a | 1 << b | 1 << c));
                    }
                }
            }
        }
        near = SEEDS.iter().fold(near, |hash, (seed, ..)| digest(hash, *seed));
        assert_eq!(near, 0xA0F8_2542_7C53_F71B);
        let spread = (0..1u32 << 20).fold(0, |hash, n| digest(hash, n.wrapping_mul(0x9E37_79B1)));
        assert_eq!(spread, 0x3C9E_ACEF_4610_CB38);
    }

    #[test]
    #[ignore = "all 2^32 words take 20 seconds"]
    fn agrees_with_the_cpp_on_everything() {
        let parts: Vec<_> = (0..16u32)
            .map(|top| std::thread::spawn(move || (0..1 << 28).fold(0, |hash, low| digest(hash, top << 28 | low))))
            .collect();
        let hash = parts.into_iter().fold(0, |hash, part| mix(hash, part.join().unwrap()));
        assert_eq!(hash, 0x38F0_C9E7_EB1F_AC9A);
    }
}
