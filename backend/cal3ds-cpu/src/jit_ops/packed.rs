// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: two halfwords or four bytes at once.

use super::{Args, Emitter, STATE, TMP0, TMP1, TMP2};
use crate::jit_asm::assembler::{AddSub, HostExtend, HostShift, Logic, ZR, bit_imm};
use crate::jit_runtime::state::State;
use std::mem::offset_of;

const GE: u32 = offset_of!(State, ge) as u32;

/// Vector instructions on 64 bits with three registers of the same kind.
#[derive(Clone, Copy)]
enum Same {
    HalvingAdd = 0,
    SaturatingAdd = 1,
    HalvingSubtract = 4,
    SaturatingSubtract = 5,
    Greater = 6,
    GreaterOrEqual = 7,
    Difference = 14,
    /// A subtraction if it is said to be unsigned.
    Add = 16,
}

impl<'a> Emitter<'a> {
    fn same(&mut self, op: Same, unsigned: bool, half: bool, d: u8, n: u8, m: u8) {
        let kind = (unsigned as u32) << 29 | (half as u32) << 22 | (op as u32) << 11;
        self.code.word(0x0E20_0400 | kind | (m as u32) << 16 | (n as u32) << 5 | d as u32);
    }

    pub(super) fn packed_add(
        &mut self,
        half: bool,
        signed: bool,
        saturate: bool,
        halving: bool,
        subtract: bool,
        args: &Args,
    ) {
        let (a, b) = (self.v(args[0], false, 0), self.v(args[1], false, 1));
        let d = self.dv();
        if saturate {
            // It notes that it did in FPSR, and the guest does not
            self.status_to_state();
            let op = if subtract { Same::SaturatingSubtract } else { Same::SaturatingAdd };
            self.same(op, !signed, half, d, a, b);
        } else if halving {
            let op = if subtract { Same::HalvingSubtract } else { Same::HalvingAdd };
            self.same(op, !signed, half, d, a, b);
        } else {
            self.same(Same::Add, subtract, half, d, a, b);
        }
        self.done_v(false, d);
    }

    pub(super) fn packed_add_ge(&mut self, half: bool, signed: bool, subtract: bool, args: &Args) {
        let (a, b) = (self.v(args[0], false, 0), self.v(args[1], false, 1));
        let d = self.dv();
        const MASK: u8 = 2;
        if subtract {
            self.same(Same::GreaterOrEqual, !signed, half, MASK, a, b);
            self.same(Same::Add, true, half, d, a, b);
        } else if signed {
            self.same(Same::HalvingAdd, false, half, MASK, a, b);
            // cmge #0
            let half_bit = (half as u32) << 22;
            self.code.word(0x2E20_8800 | half_bit | (MASK as u32) << 5 | MASK as u32);
            self.same(Same::Add, false, half, d, a, b);
        } else {
            // A sum that did not fit is less than what was added to. `a` may be in V0, or where the result goes.
            const SUM: u8 = 2;
            self.same(Same::Add, false, half, SUM, a, b);
            self.same(Same::Greater, true, half, 0, a, SUM);
            self.code.str_s(0, STATE, GE);
            self.done_v(false, SUM);
            return;
        }
        self.code.str_s(MASK, STATE, GE);
        self.done_v(false, d);
    }

    /// One half is the difference and the other the sum of a half of `a` and the other half of `b`.
    pub(super) fn packed_exchange(&mut self, signed: bool, halving: bool, subtract_low: bool, args: &Args) {
        let (a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP2));
        let half = |this: &mut Self, d: u8, from: u8, high: bool| {
            let lsb = if high { 16 } else { 0 };
            if signed { this.code.sbfx(d, from, lsb, 16) } else { this.code.ubfx(d, from, lsb, 16) }
        };
        let extend = if signed { HostExtend::Sxth } else { HostExtend::Uxth };
        // The upper half first: `a` may be in the register that the lower one is made in
        half(self, TMP1, a, true);
        let high = if subtract_low { AddSub::ADD } else { AddSub::SUB };
        self.code.add_sub_ext(high, TMP1, TMP1, b, extend, 0);
        half(self, TMP0, a, false);
        half(self, TMP2, b, true);
        let low = if subtract_low { AddSub::SUB } else { AddSub::ADD };
        self.code.add_sub_reg(low, TMP0, TMP0, TMP2, HostShift::Lsl, 0);
        if halving {
            self.code.shift_imm(TMP0, TMP0, HostShift::Asr, 1);
            self.code.shift_imm(TMP1, TMP1, HostShift::Asr, 1);
        } else {
            // Bits 16 to 31 of each are ones if it is negative and zeros if it is not. A sum without signs is made so:
            // it sets GE if it did not fit into 16 bits.
            if !signed {
                let sum = if subtract_low { TMP1 } else { TMP0 };
                self.code.add_sub_imm(AddSub::SUB, sum, sum, 0x1_0000);
            }
            self.code.logic_imm(Logic::And, TMP2, TMP1, bit_imm(0xFFFF_0000).expect("a run of ones"));
            self.code.bfxil(TMP2, TMP0, 16, 16);
            self.code.logic_reg(Logic::Orr, true, TMP2, ZR, TMP2, HostShift::Lsl, 0);
            self.code.str_w(TMP2, STATE, GE);
        }
        self.code.bfi(false, TMP0, TMP1, 16, 16);
        self.done_x(false, TMP0);
    }

    pub(super) fn select(&mut self, args: &Args) {
        let (mask, a, b) = (self.x(args[0], false, TMP0), self.x(args[1], false, TMP1), self.x(args[2], false, TMP2));
        let d = self.d();
        self.code.logic_reg(Logic::Eor, false, TMP1, a, b, HostShift::Lsl, 0);
        self.code.logic_reg(Logic::And, false, TMP1, TMP1, mask, HostShift::Lsl, 0);
        self.code.logic_reg(Logic::Eor, false, d, TMP1, b, HostShift::Lsl, 0);
        self.done_x(false, d);
    }

    pub(super) fn absolute_differences(&mut self, args: &Args) {
        for (n, arg) in args[..2].iter().enumerate() {
            let from = self.v(*arg, false, n as u8);
            // All eight bytes are added up: the upper four have to be zero
            self.code.fmov(false, n as u8, from);
        }
        self.same(Same::Difference, true, false, 0, 0, 1);
        // uaddlv h0, v0.8b
        self.code.word(0x2E30_3800);
        self.done_v(false, 0);
    }
}
