// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: registers, status registers, coprocessor, and calls of the kernel.

use super::{Args, Emitter, STATE, TMP0, TMP1, TMP2, UPPER};
use crate::jit_asm::assembler::{Access, AddSub, HostShift, Logic, SP, ZR, bit_imm, cond};
use crate::jit_asm::{ItState, Location, abi, host_reg};
use crate::jit_ir::{Inst, IrOp, Operand, Place};
use crate::jit_runtime::Callout;
use crate::jit_runtime::state::{PC, StackFrame, State};
use cal3ds_api::VAddr;
use std::mem::offset_of;

const FLAGS: u8 = host_reg::NZCV;
const Q: u32 = offset_of!(State, q) as u32;
const GE: u32 = offset_of!(State, ge) as u32;
const FPSR: u32 = offset_of!(State, fpsr) as u32;
const FPSR_NZCV: u32 = offset_of!(State, fpsr_nzcv) as u32;

/// Bits of a register's word that an immediate can stand for.
pub(super) fn bits(mask: u32) -> u32 {
    bit_imm(mask).expect("a run of ones")
}

/// Where the state has a register of `p15, 0, c13, c0`: the thread's own word, or the address of its local storage.
fn cp15(arg: Option<Operand>) -> u32 {
    match arg {
        Some(Operand::Imm(2)) => offset_of!(State, uprw) as u32,
        Some(Operand::Imm(3)) => offset_of!(State, tls) as u32,
        _ => panic!("user mode has no register {arg:?}"),
    }
}

fn register(arg: Option<Operand>) -> u8 {
    match arg {
        Some(Operand::Reg(n) | Operand::Fp(n)) => n,
        _ => panic!("{arg:?} is no register"),
    }
}

fn location(arg: Option<Operand>) -> Location {
    match arg {
        Some(Operand::Imm(location)) => Location(location),
        _ => panic!("{arg:?} is no location"),
    }
}

/// Where a register of 32 bits is that is in none of the host's.
fn fp_offset(s: u8) -> u32 {
    offset_of!(State, fp) as u32 + s as u32 * 4
}

impl<'a> Emitter<'a> {
    pub(super) fn state_step(&mut self, op: IrOp, args: &Args) {
        match op {
            IrOp::GetReg => {
                let from = self.x(args[0], false, TMP0);
                self.done_x(false, from);
            }
            IrOp::SetReg => match register(args[0]) {
                15 => {
                    // Without an IT block, and what else a location may have besides the modes
                    let modes = self.program.location;
                    let cpsr = modes.with_it(ItState::default()).cpsr().value();
                    self.bx_write_pc(Location::new(VAddr(0), cpsr, modes.fpscr().value()), args[1]);
                }
                r => {
                    let to = abi::GUEST_GPR[r as usize];
                    match args[1] {
                        Some(Operand::Imm(value)) => self.code.mov_imm(to, value as u32),
                        _ => {
                            // The value may be there already, made in place
                            let from = self.x(args[1], false, to);
                            if from != to {
                                self.code.mov(to, from);
                            }
                        }
                    }
                    self.sp_written |= r == 13;
                }
            },
            IrOp::GetFp { double } => {
                let n = register(args[0]);
                match self.result() {
                    // Straight there
                    Some(Place::V(v)) => {
                        let from = self.read_fp_to_v(n, double, v);
                        self.done_v(double, from);
                    }
                    Some(_) => {
                        let d = self.d();
                        self.read_fp_to_x(n, double, d);
                        self.done_x(double, d);
                    }
                    None => {}
                }
            }
            IrOp::SetFp { double } => self.write_fp(register(args[0]), double, args[1]),
            IrOp::GetCpsr => self.get_cpsr(),
            IrOp::SetNzcv => {
                let value = self.x(args[0], false, TMP0);
                self.code.msr_nzcv(value);
                self.host_flags_are_guest_flags();
            }
            IrOp::SetQ => match args[0] {
                Some(Operand::Imm(bit)) if bit & 1 == 0 => {}
                _ => {
                    let bit = self.x(args[0], false, TMP1);
                    self.or_q(bit);
                }
            },
            IrOp::SetGe => {
                let bits = self.x(args[0], false, TMP0);
                self.expand_ge(bits, 0);
                self.code.str_w(TMP0, STATE, GE);
            }
            IrOp::GetFpscr => {
                if self.status_in_host {
                    self.code.mrs_fpsr(TMP1);
                } else {
                    self.code.ldr_w(TMP1, STATE, FPSR);
                }
                self.code.ldr_w(TMP0, STATE, FPSR_NZCV);
                self.code.logic_reg(Logic::Orr, false, TMP1, TMP1, TMP0, HostShift::Lsl, 0);
                self.code.ldr_w(TMP0, STATE, UPPER);
                self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0xFFFF_0000));
                self.code.logic_reg(Logic::Orr, false, TMP0, TMP0, TMP1, HostShift::Lsl, 0);
                self.done_x(false, TMP0);
            }
            IrOp::SetFpscr => {
                let value = self.x(args[0], false, TMP2);
                self.code.mov_imm(TMP1, Location::FPSCR_MODES);
                self.code.logic_reg(Logic::And, false, TMP1, value, TMP1, HostShift::Lsl, 0);
                self.code.ldr_w(TMP0, STATE, UPPER);
                self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0xFFFF));
                self.code.logic_reg(Logic::Orr, false, TMP0, TMP0, TMP1, HostShift::Lsl, 0);
                self.code.str_w(TMP0, STATE, UPPER);
                // The host's instructions round as the guest's do from here on, and not from the next time the guest
                // is run.
                self.code.msr_fpcr(TMP1);
                self.code.mov_imm(TMP0, 0x0800_009F);
                self.code.logic_reg(Logic::And, false, TMP0, value, TMP0, HostShift::Lsl, 0);
                self.code.str_w(TMP0, STATE, FPSR);
                self.status_in_host = false;
                self.code.logic_imm(Logic::And, TMP0, value, bits(0xF000_0000));
                self.code.str_w(TMP0, STATE, FPSR_NZCV);
                self.call(Callout::RefreshEntryTable);
            }
            IrOp::CoprocessorRead => {
                let d = self.d();
                self.code.ldr_w(d, STATE, cp15(args[0]));
                self.done_x(false, d);
            }
            IrOp::CoprocessorWrite => {
                assert_eq!(args[0], Some(Operand::Imm(2)), "user mode does not write the others");
                let value = self.x(args[1], false, TMP0);
                self.code.str_w(value, STATE, cp15(args[0]));
            }
            IrOp::Svc => {
                self.before_kernel();
                self.set_location(location(args[1]));
                self.number_to(TMP0, args[0]);
                self.call(Callout::Svc);
                self.after_kernel();
            }
            IrOp::Interpret => {
                self.before_kernel();
                let at = location(args[0]);
                if args[1].is_some() {
                    // Behind the instruction, for those that nothing comes of. The others put the PC back.
                    self.set_location(at.advance_pc(if at.thumb() { 2 } else { 4 }));
                    self.number_to(TMP0, args[1]);
                    self.code.mov_imm(TMP1, at.pc().0);
                    self.call(Callout::Exception);
                } else {
                    self.set_location(at);
                    super::note_interpreted(self.cx, at);
                    self.call(Callout::Interpret);
                }
                self.after_kernel();
            }
            _ => unreachable!("{op:?} is not about the state"),
        }
    }

    pub(super) fn more_state(&mut self, op: IrOp, args: &Args) {
        match op {
            IrOp::SetCpsr => self.set_cpsr(args),
            IrOp::SetNzcvq => {
                let value = self.x(args[0], false, TMP0);
                self.code.msr_nzcv(value);
                self.host_flags_are_guest_flags();
                self.code.logic_imm(Logic::And, TMP1, value, bits(1 << 27));
                self.code.str_w(TMP1, STATE, Q);
            }
            IrOp::SetNz => {
                let value = self.x(args[0], false, TMP0);
                let keeps = self.keep[self.at] != 0;
                self.use_flags();
                self.code.logic_reg(Logic::Ands, false, ZR, value, value, HostShift::Lsl, 0);
                if keeps {
                    self.code.mrs_nzcv(TMP1);
                    self.code.ubfx(TMP1, TMP1, 30, 2);
                    self.code.bfi(false, FLAGS, TMP1, 30, 2);
                    self.register_holds_guest_flags();
                } else {
                    self.host_flags_are_guest_flags();
                }
            }
            IrOp::SetC => {
                let bit = self.x(args[0], false, TMP0);
                self.set_carry(bit);
            }
            IrOp::GetC => {
                let d = self.d();
                self.carry_to(d);
                self.done_x(false, d);
            }
            IrOp::GetGe => {
                let d = self.d();
                self.code.ldr_w(d, STATE, GE);
                self.done_x(false, d);
            }
            IrOp::SetGeBytes => {
                let bytes = self.x(args[0], false, TMP0);
                self.code.str_w(bytes, STATE, GE);
            }
            IrOp::SetPc => {
                let address = self.x(args[0], false, TMP0);
                self.code.str_w(address, STATE, PC);
            }
            IrOp::SetGeFromCpsr => {
                let value = self.x(args[0], false, TMP0);
                self.expand_ge(value, 16);
                self.code.str_w(TMP0, STATE, GE);
            }
            IrOp::Choose { cond, wide } => {
                let a = self.x(args[0], wide, TMP0);
                let b = self.x(args[1], wide, TMP1);
                self.flags_to_host();
                let d = self.d();
                if wide {
                    self.code.csel_x(d, a, b, cond)
                } else {
                    self.code.csel(d, a, b, cond)
                }
                self.done_x(wide, d);
            }
            IrOp::GetFpscrNzcv => {
                let d = self.d();
                self.code.ldr_w(d, STATE, FPSR_NZCV);
                self.done_x(false, d);
            }
            IrOp::SetFpscrNzcv => {
                let value = self.x(args[0], false, TMP0);
                self.code.logic_imm(Logic::And, TMP0, value, bits(0xF000_0000));
                self.code.str_w(TMP0, STATE, FPSR_NZCV);
            }
            IrOp::BxWritePc { end } => self.bx_write_pc(end, args[0]),
            IrOp::UpdateUpper { end } => {
                if !self.program.insts.iter().any(|inst| matches!(inst.op, IrOp::BxWritePc { .. })) {
                    self.set_upper(end);
                }
            }
            IrOp::CondBegin { cond } => {
                self.status_to_host();
                self.flags_to_host();
                let end = self.code.new_label();
                debug_assert!(self.skipped.is_none(), "conditions are not nested");
                self.skipped = Some(end);
                // The lowest bit turns a condition around
                self.code.branch_if(cond ^ 1, end);
            }
            IrOp::CondEnd => {
                // Both ways here leave everything in the same place
                self.status_to_host();
                self.flags_to_host();
                self.flags.aside = false;
                let end = self.skipped.take().expect("a condition began");
                self.code.bind(end);
            }
            IrOp::Raise(exception) => {
                self.before_kernel();
                self.code.mov_imm(TMP0, exception as u32);
                self.number_to(TMP1, args[0]);
                self.call(Callout::Exception);
                self.after_kernel();
            }
            IrOp::SetCheckBit => {
                let bit = self.x(args[0], false, TMP0);
                self.code.str_w(bit, SP, offset_of!(StackFrame, check_bit) as u32);
            }
            // Of the whole system, as the guest's are: the other side may be another process or a device
            IrOp::DataSynchronizationBarrier => self.code.word(0xD503_3F9F),
            IrOp::DataMemoryBarrier => self.code.word(0xD503_3FBF),
            _ => unreachable!("{op:?} is not about the state"),
        }
    }

    fn number_to(&mut self, to: u8, arg: Option<Operand>) {
        let Some(Operand::Imm(value)) = arg else { panic!("{arg:?} is not known when the block is made") };
        self.code.mov_imm(to, value as u32);
    }

    /// The kernel sees what the guest's registers hold, and where the program is by the PC in the state.
    fn before_kernel(&mut self) {
        self.status_to_host();
        self.flags_to_host();
    }
    /// It may have changed them, and they are in the host's again.
    fn after_kernel(&mut self) {
        self.host_flags_are_guest_flags();
        self.status_in_host = true;
    }

    // Floating point registers: S0 to S23 are in the host's, D0 to D11 in two of them each.

    pub(super) fn read_fp_to_v(&mut self, n: u8, double: bool, scratch: u8) -> u8 {
        if double {
            if 2 * n < abi::GUEST_FPR_COUNT_DIRECT {
                self.code.fmov(false, scratch, abi::guest_fpr(2 * n));
                self.code.ins_lane1(scratch, abi::guest_fpr(2 * n + 1));
            } else {
                self.code.ldr_d(scratch, STATE, fp_offset(2 * n));
            }
        } else if n < abi::GUEST_FPR_COUNT_DIRECT {
            return abi::guest_fpr(n);
        } else {
            self.code.ldr_s(scratch, STATE, fp_offset(n));
        }
        scratch
    }
    /// Uses [`TMP2`], unless that is `d`.
    pub(super) fn read_fp_to_x(&mut self, n: u8, double: bool, d: u8) {
        match (double, if double { 2 * n } else { n }) {
            (false, s) if s < abi::GUEST_FPR_COUNT_DIRECT => self.code.fmov_to_w(d, abi::guest_fpr(s)),
            (false, s) => self.code.ldr_w(d, STATE, fp_offset(s)),
            (true, s) if s < abi::GUEST_FPR_COUNT_DIRECT => {
                let high = if d == TMP2 { TMP1 } else { TMP2 };
                self.code.fmov_to_w(d, abi::guest_fpr(s));
                self.code.fmov_to_w(high, abi::guest_fpr(s + 1));
                self.code.bfi(true, d, high, 32, 32);
            }
            (true, s) => self.code.ldr_x(d, STATE, fp_offset(s)),
        }
    }
    fn write_fp(&mut self, n: u8, double: bool, value: Option<Operand>) {
        let s = if double { 2 * n } else { n };
        let in_v = match value {
            Some(Operand::Fp(_)) => true,
            Some(Operand::Value(value)) => matches!(self.places[value.0 as usize], Place::V(_)),
            _ => false,
        };
        let pinned = s < abi::GUEST_FPR_COUNT_DIRECT;
        match (in_v, pinned) {
            (true, true) => {
                let from = self.v(value, double, 0);
                if from != abi::guest_fpr(s) {
                    self.code.fmov(false, abi::guest_fpr(s), from);
                }
                if double {
                    self.code.dup_lane1(abi::guest_fpr(s + 1), from);
                }
            }
            (true, false) => {
                let from = self.v(value, double, 0);
                if double {
                    self.code.str_d(from, STATE, fp_offset(s));
                } else {
                    self.code.str_s(from, STATE, fp_offset(s));
                }
            }
            (false, true) => {
                let from = self.x(value, double, TMP0);
                self.code.fmov_from_w(abi::guest_fpr(s), from);
                if double {
                    self.code.lsr_x(TMP0, from, 32);
                    self.code.fmov_from_w(abi::guest_fpr(s + 1), TMP0);
                }
            }
            (false, false) => {
                let from = self.x(value, double, TMP0);
                if double {
                    self.code.str_x(from, STATE, fp_offset(s));
                } else {
                    self.code.str_w(from, STATE, fp_offset(s));
                }
            }
        }
    }

    // Flags

    /// Q, if `bit` is 1. Uses [`TMP0`].
    pub(super) fn or_q(&mut self, bit: u8) {
        self.code.ldr_w(TMP0, STATE, Q);
        self.code.logic_reg(Logic::Orr, false, TMP0, TMP0, bit, HostShift::Lsl, 27);
        self.code.str_w(TMP0, STATE, Q);
    }
    /// Q, under a condition of the host's flags as they are. Uses [`TMP0`] and [`TMP1`].
    pub(super) fn or_q_if(&mut self, condition: u8) {
        self.set_if(TMP1, condition);
        self.or_q(TMP1);
    }
    /// 1 under a condition, or else 0.
    pub(super) fn set_if(&mut self, d: u8, condition: u8) {
        self.code.csinc(d, ZR, ZR, condition ^ 1);
    }

    /// The guest's C as 0 or 1.
    pub(super) fn carry_to(&mut self, d: u8) {
        if self.flags.host {
            self.set_if(d, cond::CS);
        } else {
            self.code.ubfx(d, FLAGS, 29, 1);
        }
    }
    /// The guest's C from the lowest bit. N, Z and V stay.
    pub(super) fn set_carry(&mut self, bit: u8) {
        if self.keep[self.at] != 0 {
            self.flags_to_register();
        }
        self.code.bfi(false, FLAGS, bit, 29, 1);
        self.register_holds_guest_flags();
    }

    // Status registers

    fn get_cpsr(&mut self) {
        self.flags_to_register();
        self.code.logic_imm(Logic::And, TMP2, FLAGS, bits(0xF000_0000));
        let or = |this: &mut Self, from: u8, shift: HostShift, amount: u8| {
            this.code.logic_reg(Logic::Orr, false, TMP2, TMP2, from, shift, amount);
        };
        self.code.ldr_w(TMP0, STATE, Q);
        or(self, TMP0, HostShift::Lsl, 0);
        self.code.ldr_w(TMP0, STATE, offset_of!(State, other_cpsr_bits) as u32);
        or(self, TMP0, HostShift::Lsl, 0);

        // The top bit of each byte, brought together in the topmost bits
        self.code.ldr_w(TMP0, STATE, GE);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0x8080_8080));
        self.code.mov_imm(TMP1, 0x0020_4081);
        self.code.madd(TMP0, TMP0, TMP1, ZR);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0xF000_0000));
        or(self, TMP0, HostShift::Lsr, 12);

        // T is bit 0 and goes to 5, E is bit 1 and goes to 9. The IT state is not looked at, as in the C++.
        self.code.ldr_w(TMP0, STATE, UPPER);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(3));
        self.code.logic_reg(Logic::Orr, false, TMP0, TMP0, TMP0, HostShift::Lsl, 3);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0x1111_1111));
        or(self, TMP0, HostShift::Lsl, 5);
        self.done_x(false, TMP2);
    }

    /// A byte of ones in [`TMP0`] for each of the four bits of `value` from `first` on. Uses [`TMP1`].
    fn expand_ge(&mut self, value: u8, first: u8) {
        self.code.ubfx(TMP0, value, first.into(), 4);
        self.code.mov_imm(TMP1, 0x0020_4081);
        self.code.madd(TMP0, TMP0, TMP1, ZR);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0x0101_0101));
        self.code.shift_imm(TMP1, TMP0, HostShift::Lsl, 8);
        self.code.add_sub_reg(AddSub::SUB, TMP0, TMP1, TMP0, HostShift::Lsl, 0);
    }

    fn set_cpsr(&mut self, args: &Args) {
        let cpsr = self.x(args[0], false, TMP2);
        self.code.msr_nzcv(cpsr);
        self.host_flags_are_guest_flags();
        self.code.logic_imm(Logic::And, TMP0, cpsr, bits(1 << 27));
        self.code.str_w(TMP0, STATE, Q);
        self.expand_ge(cpsr, 16);
        self.code.str_w(TMP0, STATE, GE);
        self.code.mov_imm(TMP1, 0x0100_01DF);
        self.code.logic_reg(Logic::And, false, TMP1, cpsr, TMP1, HostShift::Lsl, 0);
        self.code.str_w(TMP1, STATE, offset_of!(State, other_cpsr_bits) as u32);

        // The IT state from bits 15 to 10 and 26 to 25, E from 9, T from 5; the modes of FPSCR stay
        self.code.ldr_w(TMP0, STATE, UPPER);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(0xFFFF_0000));
        self.code.logic_imm(Logic::And, TMP1, cpsr, bits(0xFC00));
        self.code.logic_reg(Logic::Orr, false, TMP0, TMP0, TMP1, HostShift::Lsl, 0);
        for (from, to, width) in [(25, 8, 2), (9, 1, 1), (5, 0, 1)] {
            self.code.ubfx(TMP1, cpsr, from, width);
            self.code.bfi(false, TMP0, TMP1, to, width);
        }
        self.code.str_w(TMP0, STATE, UPPER);
    }

    // Jumps

    fn bx_write_pc(&mut self, end: Location, to: Option<Operand>) {
        let upper = Self::upper_of(end);
        let without_t = upper & !1;
        if let Some(Operand::Imm(to)) = to {
            let to = to as u32;
            let (pc, t) = if to & 1 != 0 { (to & !1, 1) } else { (to & !3, 0) };
            self.code.load_constant(TMP0, ((without_t | t) as u64) << 32 | pc as u64);
            self.code.mem_unscaled(Access::STORE_X, TMP0, STATE, PC as i32);
            return;
        }
        let to = self.x(to, false, TMP0);
        // From ARM code to ARM code, which nearly every return is, the upper half of the location stays what the state
        // holds since the block was entered, and the address alone is stored. A target in Thumb takes the long way.
        let writes_upper = |inst: &Inst| matches!(inst.op, IrOp::SetFpscr | IrOp::SetCpsr);
        let upper_stays = !self.program.location.thumb()
            && Self::upper_of(self.program.location) == upper
            && !self.program.insts.iter().any(writes_upper);
        if !upper_stays {
            self.bx_anywhere(to, without_t);
            return;
        }
        let (to_thumb, done) = (self.code.new_label(), self.code.new_label());
        self.code.tbz(true, to, 0, to_thumb);
        self.code.logic_imm(Logic::And, TMP0, to, bits(0xFFFF_FFFC));
        self.code.str_w(TMP0, STATE, PC);
        self.code.bind(done);
        self.cold.push(Box::new(move |this| {
            this.code.bind(to_thumb);
            this.bx_anywhere(to, without_t);
            this.code.branch(done);
        }));
    }
    /// Without the host's flags: bit 0 says Thumb. It clears one low bit of the address in place of two, and goes into
    /// the location.
    fn bx_anywhere(&mut self, to: u8, without_t: u32) {
        self.code.mov_imm(TMP1, without_t);
        self.code.bfi(false, TMP1, to, 0, 1);
        self.code.str_w(TMP1, STATE, UPPER);
        // 3 for ARM, 1 for Thumb
        self.code.logic_reg(Logic::Orr, true, TMP1, ZR, to, HostShift::Lsl, 1);
        self.code.logic_imm(Logic::And, TMP1, TMP1, bits(2));
        self.code.logic_imm(Logic::Orr, TMP1, TMP1, bits(1));
        self.code.logic_reg(Logic::And, true, TMP0, to, TMP1, HostShift::Lsl, 0);
        self.code.str_w(TMP0, STATE, PC);
    }
}
