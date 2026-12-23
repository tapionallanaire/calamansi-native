// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: the code of floating point operations.

use super::emit::{Emitter, T0, T1, T2, g};
use crate::jit_asm::assembler::{Access, HostShift, Logic};
use crate::jit_asm::decode::{Inst, Op, VArith, VUnary};
use crate::jit_asm::host_reg;

impl Emitter<'_> {
    // The guest's registers. Those that stay in the state go through `temp`.

    fn state_offset(&self, s: u8) -> u32 {
        self.config.layout.fp_registers + s as u32 * 4
    }
    pub fn read_s(&mut self, s: u8, temp: u8) -> u8 {
        self.config.fp_register(s).unwrap_or_else(|| {
            let offset = self.state_offset(s);
            self.code.ldr_s(temp, host_reg::STATE, offset);
            temp
        })
    }
    pub fn destination_s(&self, s: u8, temp: u8) -> u8 {
        self.config.fp_register(s).unwrap_or(temp)
    }
    pub fn finish_s(&mut self, s: u8, host: u8) {
        if self.config.fp_register(s).is_none() {
            self.code.str_s(host, host_reg::STATE, self.state_offset(s));
        }
    }
    fn read_d(&mut self, s: u8, temp: u8) -> u8 {
        if let (Some(low), Some(high)) = (self.config.fp_register(s), self.config.fp_register(s + 1)) {
            self.code.fmov(false, temp, low);
            self.code.ins_lane1(temp, high);
        } else {
            self.state_double(Access::LOAD_D, s, temp);
        }
        temp
    }
    fn write_d(&mut self, s: u8, host: u8) {
        if let (Some(low), Some(high)) = (self.config.fp_register(s), self.config.fp_register(s + 1)) {
            self.code.fmov(false, low, host);
            self.code.dup_lane1(high, host);
        } else {
            self.state_double(Access::STORE_D, s, host);
        }
    }
    /// The registers may be at an odd word of the state: `CpuState` has them there.
    fn state_double(&mut self, access: Access, s: u8, host: u8) {
        let offset = self.state_offset(s);
        if offset.is_multiple_of(8) {
            self.code.mem_unsigned(access, host, host_reg::STATE, offset / 8);
        } else {
            self.code.mem_unscaled(access, host, host_reg::STATE, offset as i32);
        }
    }

    fn read(&mut self, double: bool, s: u8, temp: u8) -> u8 {
        if double { self.read_d(s, temp) } else { self.read_s(s, temp) }
    }
    fn destination(&self, double: bool, s: u8, temp: u8) -> u8 {
        if double { temp } else { self.destination_s(s, temp) }
    }
    fn finish_fp(&mut self, double: bool, s: u8, host: u8) {
        if double {
            self.write_d(s, host);
        } else {
            self.finish_s(s, host);
        }
    }

    // Instructions

    /// Of the vectors of the old kind: one element after the other, as the processor does them, in a circle within the
    /// bank of registers the first one is in. A destination in the first bank makes it one element, and an operand
    /// there is the same for all of them.
    fn arithmetic_elements(&mut self, inst: &Inst) {
        let mode = self.program.vector_mode;
        let (unit, bank) = if inst.is_double { (2, 4) } else { (1, 8) };
        let next = |s: u8| {
            let number = s / unit;
            (number - number % bank + (number % bank + mode.stride as u8) % bank) * unit
        };
        let is_scalar = |s: u8| s / unit < bank;

        let mut element = *inst;
        for _ in 0..if is_scalar(inst.vd) { 1 } else { mode.length } {
            self.element(&element);
            element.vd = next(element.vd);
            element.vn = next(element.vn);
            if !is_scalar(inst.vm) {
                element.vm = next(element.vm);
            }
        }
    }

    fn element(&mut self, inst: &Inst) {
        let d = inst.is_double;
        match inst.op {
            Op::VArith(op) => {
                let n = self.read(d, inst.vn, 0);
                let m = self.read(d, inst.vm, 1);
                let rd = self.destination(d, inst.vd, 2);
                match op {
                    VArith::Add => self.code.fadd(d, rd, n, m),
                    VArith::Sub => self.code.fsub(d, rd, n, m),
                    VArith::Mul => self.code.fmul(d, rd, n, m),
                    VArith::Nmul => self.code.fnmul(d, rd, n, m),
                    VArith::Div => self.code.fdiv(d, rd, n, m),
                    VArith::Mla | VArith::Mls | VArith::Nmla | VArith::Nmls => {
                        self.with_product(op, d, rd, n, m, inst.vd);
                    }
                }
                self.finish_fp(d, inst.vd, rd);
            }
            Op::VUnary(op) => {
                let m = self.read(d, inst.vm, 0);
                let rd = self.destination(d, inst.vd, 1);
                match op {
                    VUnary::Mov if rd == m => {}
                    VUnary::Mov => self.code.fmov(d, rd, m),
                    VUnary::Abs => self.code.fabs(d, rd, m),
                    VUnary::Neg => self.code.fneg(d, rd, m),
                    VUnary::Sqrt => self.code.fsqrt(d, rd, m),
                }
                self.finish_fp(d, inst.vd, rd);
            }
            _ => unreachable!("no arithmetic: {:?}", inst.op),
        }
    }

    /// With a product: rounded before it is added. (Where a NaN comes out as the default one it makes no difference
    /// whether the product is negated or subtracted.)
    fn with_product(&mut self, op: VArith, d: bool, rd: u8, n: u8, m: u8, vd: u8) {
        const PRODUCT: u8 = 3;
        const NEGATED: u8 = 4;
        let default_nan = self.program.location.fpscr().default_nan();
        self.code.fmul(d, PRODUCT, n, m);
        let before = self.read(d, vd, 2);
        // What is added to: the destination, or its negative
        let sum = if op == VArith::Nmla || op == VArith::Nmls && !default_nan {
            self.code.fneg(d, NEGATED, before);
            NEGATED
        } else {
            before
        };
        match op {
            VArith::Mla => self.code.fadd(d, rd, sum, PRODUCT),
            VArith::Nmls if default_nan => self.code.fsub(d, rd, PRODUCT, sum),
            VArith::Nmls => self.code.fadd(d, rd, sum, PRODUCT),
            _ if default_nan => self.code.fsub(d, rd, sum, PRODUCT),
            _ => {
                self.code.fneg(d, PRODUCT, PRODUCT);
                self.code.fadd(d, rd, sum, PRODUCT);
            }
        }
    }

    pub fn fp_operation(&mut self, inst: &Inst, live_after: u8) {
        let d = inst.is_double;
        let nzcv = self.config.layout.fpscr_nzcv;
        match inst.op {
            Op::VArith(_) | Op::VUnary(_) => self.arithmetic_elements(inst),
            Op::VCmp { signals, zero } => {
                let n = self.read(d, inst.vd, 0);
                if live_after != 0 {
                    self.code.mrs_nzcv(T2);
                }
                if zero {
                    self.code.fcmp_zero(d, signals, n);
                } else {
                    let m = self.read(d, inst.vm, 1);
                    self.code.fcmp(d, signals, n, m);
                }
                self.code.mrs_nzcv(T0);
                self.code.str_w(T0, host_reg::STATE, nzcv);
                if live_after != 0 {
                    self.code.msr_nzcv(T2);
                }
                self.fp_flags_in_host = live_after == 0;
            }
            Op::VmrsFpscr => {
                // The cumulative flags are in the host's register, and the mode is the one of this code
                self.code.mrs_fpsr(T0);
                self.code.ldr_w(T1, host_reg::STATE, nzcv);
                self.code.logic_reg(Logic::Orr, false, T0, T0, T1, HostShift::Lsl, 0);
                self.code.mov_imm(T1, self.location_upper() & 0xFFFF_0000);
                self.code.logic_reg(Logic::Orr, false, g(inst.rd), T0, T1, HostShift::Lsl, 0);
            }
            Op::Vmrs => {
                if live_after & inst.flags_set == 0 {
                    return;
                }
                if !self.fp_flags_in_host {
                    self.code.ldr_w(T0, host_reg::STATE, nzcv);
                    self.code.msr_nzcv(T0);
                }
                self.flags_redefined();
            }
            Op::VCvtToInt { unsigned } => {
                let rd = self.destination_s(inst.vd, 1);
                let m = self.read(d, inst.vm, 0);
                if d {
                    self.code.fcvtz_d_to_w(unsigned, T0, m);
                    self.code.fmov_from_w(rd, T0);
                } else {
                    self.code.fcvtz_s(unsigned, rd, m);
                }
                self.finish_s(inst.vd, rd);
            }
            Op::VCvtFromInt { unsigned } => {
                let m = self.read_s(inst.vm, 0);
                let rd = self.destination(d, inst.vd, 1);
                if d {
                    self.code.fmov_to_w(T0, m);
                    self.code.cvtf_w_to_d(unsigned, rd, T0);
                } else {
                    self.code.cvtf_s(unsigned, rd, m);
                }
                self.finish_fp(d, inst.vd, rd);
            }
            Op::VCvtPrecision { to_single } => {
                let m = self.read(to_single, inst.vm, 0);
                let rd = self.destination(!to_single, inst.vd, 1);
                if to_single {
                    self.code.fcvt_to_single(rd, m);
                } else {
                    self.code.fcvt_to_double(rd, m);
                }
                self.finish_fp(!to_single, inst.vd, rd);
            }
            Op::VMovToCore => self.move_to_core(inst.rd, inst.vn),
            Op::VMovFromCore => self.move_from_core(inst.vn, inst.rd),
            Op::VMovTwoToCore => {
                self.move_to_core(inst.rd, inst.vm);
                self.move_to_core(inst.rn, inst.vm + 1);
            }
            Op::VMovTwoFromCore => {
                self.move_from_core(inst.vm, inst.rd);
                self.move_from_core(inst.vm + 1, inst.rn);
            }
            _ => unreachable!("no floating point operation: {:?}", inst.op),
        }
    }

    fn move_to_core(&mut self, core: u8, s: u8) {
        match self.config.fp_register(s) {
            Some(host) => self.code.fmov_to_w(g(core), host),
            None => self.code.ldr_w(g(core), host_reg::STATE, self.state_offset(s)),
        }
    }
    fn move_from_core(&mut self, s: u8, core: u8) {
        match self.config.fp_register(s) {
            Some(host) => self.code.fmov_from_w(host, g(core)),
            None => self.code.str_w(g(core), host_reg::STATE, self.state_offset(s)),
        }
    }
}
