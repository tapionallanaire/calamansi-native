// SPDX-License-Identifier: GPL-3.0-or-later
//! VFP. Arithmetic is that of [`crate::vfp`], which goes by the FPSCR; moves, loads and stores are here.
//!
//! Integers alone are several times slower than the FPU of the host, so the common operations on singles try that first.
//! They keep to what gives the same bits: see [`Rounding::of`] and [`plain`].

use super::flags::NZCV;
use super::{FastFrame, Handlers, conditional};
use crate::fast_decode::FastOp;
use crate::ref_decode::decode_arm;
use crate::vfp::{self, fpscr};

/// In `flags` of the loads and stores of several registers.
const WRITEBACK: u8 = 1;
const DECREMENT: u8 = 2;

impl FastFrame<'_, '_> {
    /// The instruction by its encoding. `fast_decode` reduces what does not fit an op: it takes a move to one half of a
    /// double for a `vmla`, and leaves out whether a comparison signals.
    #[inline(never)]
    fn vfp(&mut self, op: &FastOp) -> usize {
        let word = self.instruction();
        let is_transfer = word & 1 << 4 != 0 || word >> 25 & 1 == 0;
        let known = if is_transfer {
            vfp::execute(&decode_arm(word), self.state, None, self.cx.space)
        } else {
            vfp::data_processing(self.state, word)
        };
        if known { 1 } else { self.by_reference(op) }
    }

    /// Moves are arithmetic too: they take short vectors.
    fn is_vector(&self) -> bool {
        self.state.ctx.fpscr & fpscr::LENGTH != 0
    }

    /// Loads or stores `op.imm` registers of one or two words. Those past the last one are left out.
    #[inline(always)]
    fn vfp_multiple(&mut self, op: &FastOp, double: bool, access: impl Fn(&mut Self, usize, u32)) -> usize {
        // `fldmx` and `fstmx` have a word more than their registers, which only moves the base.
        let bytes = if double { (self.instruction() & 0xFF) * 4 } else { op.imm * 4 };
        // Without writeback this is a move of two singles from or to the core.
        if op.flags == DECREMENT {
            return self.vfp(op);
        }
        let base = self.reg(op.rn);
        let (from, moved) = if op.flags & DECREMENT == 0 {
            (base, base.wrapping_add(bytes))
        } else {
            (base.wrapping_sub(bytes), base.wrapping_sub(bytes))
        };
        let (first, count) = if double { (op.rd * 2, op.imm * 2) } else { (op.rd, op.imm) };
        let last = (usize::from(first) + count as usize).min(self.state.ctx.fpr.len());
        for (at, word) in (usize::from(first)..last).enumerate() {
            access(self, word, from.wrapping_add(at as u32 * 4));
        }
        if op.flags & WRITEBACK != 0 {
            self.set_reg(op.rn, moved);
        }
        1
    }
    fn single(&self, register: u8) -> u32 {
        self.state.ctx.fpr[usize::from(register)]
    }
    /// `compute(rounding, d, n, m)` on the FPU of the host, or the instruction by its encoding if that gives `None`.
    /// `d` is not looked at, because most operations only overwrite it.
    #[inline(always)]
    fn singles(&mut self, op: &FastOp, compute: impl Fn(Rounding, u32, f32, f32) -> Option<f32>) -> usize {
        let fast = Rounding::of(self.state.ctx.fpscr).and_then(|rounding| {
            compute(rounding, self.single(op.rd), plain(self.single(op.rn))?, plain(self.single(op.rm))?)
        });
        let Some(result) = fast else { return self.vfp(op) };
        self.state.ctx.fpr[usize::from(op.rd)] = result.to_bits();
        1
    }
    #[inline(always)]
    fn compare_singles(&mut self, op: &FastOp, other: u32) -> usize {
        let (Some(a), Some(b)) = (plain(self.single(op.rd)), plain(other)) else { return self.vfp(op) };
        let flags = if a == b {
            fpscr::Z | fpscr::C
        } else if a < b {
            fpscr::N
        } else {
            fpscr::C
        };
        self.state.ctx.fpscr = self.state.ctx.fpscr & !NZCV | flags;
        1
    }
    /// Changes the sign bit, in the last word of the register.
    fn sign(&mut self, op: &FastOp, words: usize, change: impl Fn(u32) -> u32) -> usize {
        if self.is_vector() {
            return self.vfp(op);
        }
        self.copy_words(op, words);
        let last = &mut self.state.ctx.fpr[usize::from(op.rd) * words + words - 1];
        *last = change(*last);
        1
    }

    fn load_word(&mut self, word: usize, addr: u32) {
        self.state.ctx.fpr[word] = self.load_from(addr);
    }
    fn store_word(&mut self, word: usize, addr: u32) {
        self.store_to(addr, self.state.ctx.fpr[word]);
    }
    fn copy_words(&mut self, op: &FastOp, words: usize) -> usize {
        if self.is_vector() {
            return self.vfp(op);
        }
        let (to, from) = (usize::from(op.rd) * words, usize::from(op.rm) * words);
        self.state.ctx.fpr.copy_within(from..from + words, to);
        1
    }
}

/// The rounding modes in which the FPU of the host helps. Threads begin in the second one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rounding {
    Nearest,
    ToZero,
}

impl Rounding {
    /// `None` if there are short vectors, or if somebody could still see that a result was inexact: that flag stays set
    /// once it is, and the threads of most games begin with it. Operands and results that are [`plain`] raise no other.
    #[inline(always)]
    fn of(value: u32) -> Option<Self> {
        const NEAREST: u32 = fpscr::IXC | fpscr::ROUND_NEAREST;
        const TO_ZERO: u32 = fpscr::IXC | fpscr::ROUND_TO_ZERO;
        match value & (fpscr::LENGTH | fpscr::IXC | fpscr::ROUNDING) {
            NEAREST => Some(Self::Nearest),
            TO_ZERO => Some(Self::ToZero),
            _ => None,
        }
    }

    /// Rounds `value + error`, where `error` is less than the last place of `value`. `None` if the result is not plain.
    #[inline(always)]
    fn round(self, value: f64, error: f64) -> Option<f32> {
        let nearest = value as f32;
        let bits = nearest.to_bits();
        if value == 0.0 {
            return Some(nearest);
        }
        // The VFP looks for an underflow before it rounds, so what becomes the smallest normal number may be one too.
        if value.abs() < f64::from(f32::MIN_POSITIVE) {
            return None;
        }
        plain(bits)?;
        let back = f64::from(nearest);
        let is_beyond = back.abs() > value.abs() || back == value && error != 0.0 && (error < 0.0) != (value < 0.0);
        if self == Self::ToZero && is_beyond { plain(bits - 1) } else { Some(nearest) }
    }
    /// The product fits a double.
    #[inline(always)]
    fn mul(self, a: f32, b: f32) -> Option<f32> {
        self.round(f64::from(a) * f64::from(b), 0.0)
    }
    /// A double has more than twice the bits, so rounding twice to nearest is right too.
    #[inline(always)]
    fn add(self, a: f32, b: f32) -> Option<f32> {
        let (a, b) = (f64::from(a), f64::from(b));
        let sum = a + b;
        // What `sum` has lost (Knuth's TwoSum).
        let b_part = sum - a;
        let error = (a - (sum - b_part)) + (b - b_part);
        self.round(sum, error)
    }
}

/// The number, if it is zero or normal.
#[inline(always)]
fn plain(bits: u32) -> Option<f32> {
    let value = f32::from_bits(bits);
    (value.is_normal() || bits << 1 == 0).then_some(value)
}

/// First word of a double.
fn low(register: u8) -> usize {
    usize::from(register) * 2
}

pub(super) fn install(table: &mut Handlers) {
    conditional! { table, |f, op|
        VmovArmToS => f.state.ctx.fpr[usize::from(op.rd)] = f.reg(op.rs),
        VmovSToArm => f.set_reg(op.rs, f.state.ctx.fpr[usize::from(op.rd)]),
        VmovArmToD => {
            f.state.ctx.fpr[low(op.rd)] = f.reg(op.rs);
            f.state.ctx.fpr[low(op.rd) + 1] = f.reg(op.rn);
        },
        VmovDToArm => {
            // If both are the same register, the low word stays, as in the other cores. The C++ leaves the high one.
            f.set_reg(op.rn, f.state.ctx.fpr[low(op.rd) + 1]);
            f.set_reg(op.rs, f.state.ctx.fpr[low(op.rd)]);
        },
        Vmrs => if op.rs == 15 {
            f.nzcv = f.state.ctx.fpscr & NZCV;
            1
        } else {
            f.vfp(op)
        },
        Vmsr => f.vfp(op),

        VaddS => f.singles(op, |r, _, a, b| r.add(a, b)),
        VsubS => f.singles(op, |r, _, a, b| r.add(a, -b)),
        VmulS => f.singles(op, |r, _, a, b| r.mul(a, b)),
        VdivS => f.vfp(op),
        VmlaS => f.singles(op, |r, d, a, b| r.add(plain(d)?, r.mul(a, b)?)),
        VmlsS => f.singles(op, |r, d, a, b| r.add(plain(d)?, r.mul(-a, b)?)),
        VnmlaS => f.singles(op, |r, d, a, b| r.add(-plain(d)?, r.mul(-a, b)?)),
        VnmlsS => f.singles(op, |r, d, a, b| r.add(-plain(d)?, r.mul(a, b)?)),
        VnmulS => f.singles(op, |r, _, a, b| r.mul(-a, b)),
        VabsS => f.sign(op, 1, |word| word & !(1 << 31)),
        VnegS => f.sign(op, 1, |word| word ^ 1 << 31),
        VsqrtS => f.vfp(op),
        VmovS => f.copy_words(op, 1),
        VaddD => f.vfp(op),
        VsubD => f.vfp(op),
        VmulD => f.vfp(op),
        VdivD => f.vfp(op),
        VmlaD => f.vfp(op),
        VmlsD => f.vfp(op),
        VnmlaD => f.vfp(op),
        VnmlsD => f.vfp(op),
        VnmulD => f.vfp(op),
        VabsD => f.sign(op, 2, |word| word & !(1 << 31)),
        VnegD => f.sign(op, 2, |word| word ^ 1 << 31),
        VsqrtD => f.vfp(op),
        VmovD => f.copy_words(op, 2),
        VcmpS => f.compare_singles(op, f.single(op.rm)),
        VcmpD => f.vfp(op),
        VcmpzS => f.compare_singles(op, 0),
        VcmpzD => f.vfp(op),
        VcvtSToInt => f.vfp(op),
        VcvtIntToS => f.vfp(op),
        VcvtDToS => f.vfp(op),
        VcvtSToD => f.vfp(op),
        VcvtDToInt => f.vfp(op),
        VcvtIntToD => f.vfp(op),

        // The ARM11 does not have these. The decoder has expanded the value.
        VmovImmS => f.state.ctx.fpr[usize::from(op.rd)] = op.imm,
        VmovImmD => {
            f.state.ctx.fpr[low(op.rd)] = op.imm;
            f.state.ctx.fpr[low(op.rd) + 1] = op.aux;
        },

        VldrS => f.load_word(op.rd.into(), f.reg(op.rn).wrapping_add(op.imm)),
        VstrS => f.store_word(op.rd.into(), f.reg(op.rn).wrapping_add(op.imm)),
        VldrD => {
            let addr = f.reg(op.rn).wrapping_add(op.imm);
            f.load_word(low(op.rd), addr);
            f.load_word(low(op.rd) + 1, addr.wrapping_add(4));
        },
        VstrD => {
            let addr = f.reg(op.rn).wrapping_add(op.imm);
            f.store_word(low(op.rd), addr);
            f.store_word(low(op.rd) + 1, addr.wrapping_add(4));
        },
        VldmS => f.vfp_multiple(op, false, |f, word, addr| f.load_word(word, addr)),
        VstmS => f.vfp_multiple(op, false, |f, word, addr| f.store_word(word, addr)),
        VldmD => f.vfp_multiple(op, true, |f, word, addr| f.load_word(word, addr)),
        VstmD => f.vfp_multiple(op, true, |f, word, addr| f.store_word(word, addr)),
    }
}
