// SPDX-License-Identifier: GPL-3.0-or-later
//! The A64 instructions that compiled shaders are made of.
//!
//! Registers are given by their number. Constants of this file are instructions with every register 0.

/// The zero register, or the stack pointer where an instruction takes that.
pub const ZR: u32 = 31;
pub const SP: u32 = 31;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cond {
    Eq = 0,
    Ne = 1,
    Lo = 3,
    Mi = 4,
    Vs = 6,
    Ls = 9,
    Ge = 10,
    Gt = 12,
}

// Three registers: d, n, m. Vectors have four singles.
pub const FADD_V: u32 = 0x4E20_D400;
pub const FMUL_V: u32 = 0x6E20_DC00;
/// As FMUL, but infinity times zero is 2.
pub const FMULX_V: u32 = 0x4E20_DC00;
pub const FADDP_V: u32 = 0x6E20_D400;
pub const CMEQ_V: u32 = 0x6EA0_8C00;
pub const FCMGE_V: u32 = 0x6E20_E400;
pub const FCMGT_V: u32 = 0x6EA0_E400;
pub const AND_V: u32 = 0x4E20_1C00;
pub const ORR_V: u32 = 0x4EA0_1C00;
/// Takes m where the bits of the last one are 0.
pub const BIF_V: u32 = 0x6EE0_1C00;
pub const FADD_S: u32 = 0x1E20_2800;
pub const FSUB_S: u32 = 0x1E20_3800;
pub const FMUL_S: u32 = 0x1E20_0800;
pub const FDIV_S: u32 = 0x1E20_1800;
pub const FMAX_S: u32 = 0x1E20_4800;
pub const FMIN_S: u32 = 0x1E20_5800;
pub const ADD_W: u32 = 0x0B00_0000;
pub const ORR_X: u32 = 0xAA00_0000;
/// `ADD x, x, x, LSL #8`
pub const ADD_X_LSL8: u32 = 0x8B00_2000;
/// `LDR q, [x, x, LSL #4]`
pub const LDR_Q_INDEXED: u32 = 0x3CE0_7800;
/// Compares: n, m only.
pub const TST_X: u32 = 0xEA00_001F;
pub const FCMP_S: u32 = 0x1E20_2000;

// Two registers: d, n.
pub const FNEG_V: u32 = 0x6EA0_F800;
/// Rounds down.
pub const FRINTM_V: u32 = 0x4E21_9800;
/// To integers, without the fraction.
pub const FCVTZS_V: u32 = 0x4EA1_B800;
/// Sum of the lower two singles.
pub const FADDP_S: u32 = 0x7E30_D800;
pub const FSQRT_S: u32 = 0x1E21_C000;
pub const FCMP_S_ZERO: u32 = 0x1E20_2008;
/// Bits of a W register to an S register, and back.
pub const FMOV_S_W: u32 = 0x1E27_0000;
pub const FMOV_W_S: u32 = 0x1E26_0000;
/// To the nearest integer, of two the even one.
pub const FCVTNS_W_S: u32 = 0x1E20_0000;
pub const SCVTF_S_W: u32 = 0x1E22_0000;
/// `ORR x, x, xzr`
pub const MOV_X: u32 = 0xAA1F_0000;
/// `EOR x, x, #1`
pub const EOR_X_1: u32 = 0xD240_0000;
pub const AND_W_7F: u32 = 0x1200_1800;
/// The mantissa, and the bits of 1.0.
pub const AND_W_7FFFFF: u32 = 0x1200_5800;
pub const ORR_W_3F800000: u32 = 0x3209_1800;
pub const LSL_W_23: u32 = 0x5309_2000;

/// `FMOV v.4s, #1.0`
pub const FMOV_V_ONE: u32 = 0x4F03_F600;
/// Of X30, which the instruction names.
pub const RET: u32 = 0xD65F_03C0;
pub const BR: u32 = 0xD61F_0000;

/// d, n and an immediate of 12 bits.
pub const ADD_W_IMM: u32 = 0x1100_0000;
pub const ADD_X_IMM: u32 = 0x9100_0000;
/// Of 12 bits with 12 zeroes behind them.
pub const ADD_X_IMM_LSL12: u32 = 0x9140_0000;
pub const SUB_W_IMM: u32 = 0x5100_0000;
pub const SUBS_W_IMM: u32 = 0x7100_0000;
pub const SUBS_X_IMM: u32 = 0xF100_0000;

/// A load or store with an offset, and log2 of the bytes, which the offset is a multiple of.
#[derive(Clone, Copy)]
pub struct Access(u32, u32);
pub const LDRB: Access = Access(0x3940_0000, 0);
pub const STRB: Access = Access(0x3900_0000, 0);
pub const LDR_W: Access = Access(0xB940_0000, 2);
pub const STR_W: Access = Access(0xB900_0000, 2);
pub const LDR_X: Access = Access(0xF940_0000, 3);
pub const STR_X: Access = Access(0xF900_0000, 3);
pub const STR_S: Access = Access(0xBD00_0000, 2);
pub const STR_D: Access = Access(0xFD00_0000, 3);
pub const LDR_Q: Access = Access(0x3DC0_0000, 4);
pub const STR_Q: Access = Access(0x3D80_0000, 4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

#[derive(Default)]
pub struct Assembler {
    pub words: Vec<u32>,
    /// Where each label is, in words.
    labels: Vec<Option<usize>>,
    /// Branches to fill in.
    branches: Vec<(usize, Label)>,
}

impl Assembler {
    pub fn word(&mut self, word: u32) {
        self.words.push(word);
    }
    pub fn rrr(&mut self, op: u32, d: u32, n: u32, m: u32) {
        self.word(op | m << 16 | n << 5 | d);
    }
    pub fn rr(&mut self, op: u32, d: u32, n: u32) {
        self.word(op | n << 5 | d);
    }
    pub fn rri(&mut self, op: u32, d: u32, n: u32, imm: u32) {
        assert!(imm < 1 << 12);
        self.word(op | imm << 10 | n << 5 | d);
    }
    /// `CMP`, on 32 or 64 bits by `op`: [`SUBS_W_IMM`] or [`SUBS_X_IMM`].
    pub fn cmp(&mut self, op: u32, n: u32, imm: u32) {
        self.rri(op, ZR, n, imm);
    }
    pub fn mem(&mut self, Access(op, size): Access, t: u32, base: u32, offset: usize) {
        assert!(offset.is_multiple_of(1 << size));
        self.rri(op, t, base, offset as u32 >> size);
    }
    /// `STP a, b, [SP, #-16]!`
    pub fn push(&mut self, a: u32, b: u32) {
        self.word(0xA9BF_0000 | b << 10 | SP << 5 | a);
    }
    /// `LDP a, b, [SP], #16`
    pub fn pop(&mut self, a: u32, b: u32) {
        self.word(0xA8C1_0000 | b << 10 | SP << 5 | a);
    }
    pub fn movz(&mut self, x: u32, imm: u32) {
        assert!(imm < 1 << 16);
        self.word(0xD280_0000 | imm << 5 | x);
    }
    /// All bits set.
    pub fn mov_minus_one(&mut self, x: u32) {
        self.word(0x9280_0000 | x);
    }
    pub fn csel_w(&mut self, d: u32, n: u32, m: u32, cond: Cond) {
        self.rrr(0x1A80_0000 | (cond as u32) << 12, d, n, m);
    }
    /// 1 or 0.
    pub fn cset_x(&mut self, d: u32, cond: Cond) {
        self.rrr(0x9A80_0400 | (cond as u32 ^ 1) << 12, d, ZR, ZR);
    }
    /// `len` bits from bit `low` on.
    pub fn ubfx_w(&mut self, d: u32, n: u32, low: u32, len: u32) {
        self.rr(0x5300_0000 | low << 16 | (low + len - 1) << 10, d, n);
    }
    /// One lane to all four.
    pub fn dup_v(&mut self, d: u32, n: u32, lane: u32) {
        self.rr(0x4E04_0400 | lane << 19, d, n);
    }
    /// One lane to an S register.
    pub fn dup_s(&mut self, d: u32, n: u32, lane: u32) {
        self.rr(0x5E04_0400 | lane << 19, d, n);
    }
    /// One lane to one other.
    pub fn ins(&mut self, d: u32, to: u32, n: u32, from: u32) {
        self.rr(0x6E04_0400 | to << 19 | from << 13, d, n);
    }
    /// A W register to a lane, and back.
    pub fn ins_w(&mut self, d: u32, to: u32, w: u32) {
        self.rr(0x4E04_1C00 | to << 19, d, w);
    }
    pub fn umov_w(&mut self, w: u32, n: u32, from: u32) {
        self.rr(0x0E04_3C00 | from << 19, w, n);
    }
    /// `LDR s, label`, of a word written before.
    pub fn load_literal(&mut self, s: u32, place: usize) {
        let back = self.words.len() - place;
        assert!(back <= 1 << 18);
        self.word(0x1C00_0000 | (back as u32).wrapping_neg() << 13 >> 8 | s);
    }

    pub fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }
    pub fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.words.len());
    }
    pub fn b(&mut self, to: Label) {
        self.branch(0x1400_0000, to);
    }
    pub fn bl(&mut self, to: Label) {
        self.branch(0x9400_0000, to);
    }
    pub fn b_if(&mut self, cond: Cond, to: Label) {
        self.branch(0x5400_0000 | cond as u32, to);
    }
    fn branch(&mut self, op: u32, to: Label) {
        self.branches.push((self.words.len(), to));
        self.word(op);
    }
    /// In words. The label has to be bound.
    pub fn place(&self, label: Label) -> usize {
        self.labels[label.0].expect("a label that is used is bound")
    }
    pub fn fill_in_branches(&mut self) {
        for (at, label) in std::mem::take(&mut self.branches) {
            let distance = self.place(label) as i64 - at as i64;
            let conditional = self.words[at] >> 24 == 0x54;
            // The longest program stays below the 1 MiB that a condition reaches: 4096 instructions of about 50 words.
            let (reach, shift) = if conditional { (1i64 << 18, 5) } else { (1 << 25, 0) };
            assert!((-reach..reach).contains(&distance), "a branch in a shader is too long");
            self.words[at] |= (distance & (2 * reach - 1)) as u32 * (1 << shift);
        }
    }
}
