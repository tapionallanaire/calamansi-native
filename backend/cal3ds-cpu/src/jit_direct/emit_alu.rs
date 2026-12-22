// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: the code of data processing, multiplications and packing.

use super::FLAGS_ASIDE;
use super::emit::{Emitter, T0, T1, T2, T3, T4, bits, g};
use super::program::{carry_comes_out, is_move_shifted_left};
use super::tags::TagInfo;
use crate::jit_asm::assembler::{AddSub, HostExtend, HostShift, Logic, ZR, bit_imm, cond, is_add_sub_imm};
use crate::jit_asm::decode::{Alu, Inst, Op, Shift, flag};
use crate::jit_asm::host_reg;

/// C as it is in NZCV.
const CARRY_BIT: u8 = 29;
const CARRY: u32 = 1 << CARRY_BIT;

/// The second operand of an instruction.
#[derive(Clone, Copy)]
pub enum Operand {
    Imm(u32),
    Reg { host: u8, shift: HostShift, amount: u8 },
}
impl Operand {
    pub fn reg(host: u8) -> Self {
        Self::Reg { host, shift: HostShift::Lsl, amount: 0 }
    }
}

/// How an operand may come out besides as a register or a number.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shifts {
    No,
    /// Not by a rotation, which additions do not take.
    NoRotation,
    Any,
}

/// The carry out of the shifter, or which bit of `rm` it is.
enum ShifterCarry {
    Known(bool),
    Bit(u32),
}
impl ShifterCarry {
    /// Of an instruction whose shifter gives one.
    fn of(inst: &Inst) -> Self {
        if inst.has_imm {
            return Self::Known(inst.imm_carry.expect("the shifter leaves the carry"));
        }
        let amount = inst.shift_amount as u32;
        let bit = match inst.shift {
            Shift::Lsl => 32 - amount,
            Shift::Lsr | Shift::Asr | Shift::Ror => amount - 1,
            Shift::Rrx => 0,
        };
        if inst.rm == 15 { Self::Known(inst.pc.0.wrapping_add(8) >> bit & 1 != 0) } else { Self::Bit(bit) }
    }
}

impl Emitter<'_> {
    // Operands

    fn register_of(&mut self, inst: &Inst, guest: u8, temp: u8) -> u8 {
        if guest == 15 {
            self.code.mov_imm(temp, inst.pc.0.wrapping_add(8));
            temp
        } else {
            g(guest)
        }
    }

    pub fn operand(&mut self, inst: &Inst, shifts: Shifts, temp: u8) -> Operand {
        if inst.has_imm {
            return Operand::Imm(inst.imm);
        }
        if inst.shift_by_register {
            self.shifted_by_register(inst, temp);
            return Operand::reg(temp);
        }
        let amount = inst.shift_amount;
        if inst.rm == 15 {
            let pc = inst.pc.0.wrapping_add(8);
            return Operand::Imm(match inst.shift {
                Shift::Lsl => pc << amount,
                Shift::Lsr => pc.checked_shr(amount as u32).unwrap_or(0),
                Shift::Asr => (pc as i32 >> amount.min(31)) as u32,
                Shift::Ror => pc.rotate_right(amount as u32),
                Shift::Rrx => unreachable!("the decoder refuses it"),
            });
        }
        let host = g(inst.rm);
        let (shift, amount) = match inst.shift {
            Shift::Lsl => (HostShift::Lsl, amount),
            Shift::Lsr if amount == 32 => return Operand::Imm(0),
            Shift::Lsr => (HostShift::Lsr, amount),
            Shift::Asr => (HostShift::Asr, amount.min(31)),
            Shift::Ror => (HostShift::Ror, amount),
            Shift::Rrx => {
                self.code.csinc(temp, ZR, ZR, cond::CC);
                self.code.extr(temp, temp, host, 1);
                return Operand::reg(temp);
            }
        };
        if amount != 0 && (shifts == Shifts::No || shifts == Shifts::NoRotation && shift == HostShift::Ror) {
            self.code.shift_imm(temp, host, shift, amount as u32);
            return Operand::reg(temp);
        }
        Operand::Reg { host, shift, amount }
    }

    fn shifted_by_register(&mut self, inst: &Inst, temp: u8) {
        let (rm, rs) = (g(inst.rm), g(inst.rs));
        let shift = match inst.shift {
            Shift::Lsl => HostShift::Lsl,
            Shift::Lsr => HostShift::Lsr,
            Shift::Asr => HostShift::Asr,
            _ => return self.code.shift_reg(false, temp, rm, rs, HostShift::Ror),
        };
        let arithmetic = shift == HostShift::Asr;
        // On 64 bits, where an amount up to 63 gives what the guest's does; the byte of the amount can be more than
        // that
        let done = self.code.new_label();
        let amount = T1;
        debug_assert!(temp != amount);
        if arithmetic {
            self.code.sbfm(true, temp, rm, 0, 31);
        } else {
            self.code.mov(temp, rm);
        }
        self.code.ubfx(amount, rs, 0, 8);
        self.code.shift_reg(true, temp, temp, amount, shift);
        self.code.shift_imm(amount, amount, HostShift::Lsr, 6);
        self.code.cbz(false, false, amount, done);
        if arithmetic {
            self.code.shift_imm(temp, rm, HostShift::Asr, 31);
        } else {
            self.code.mov_imm(temp, 0);
        }
        self.code.bind(done);
    }

    fn operand_to_register(&mut self, rd: u8, operand: Operand) {
        match operand {
            Operand::Imm(imm) => self.code.mov_imm(rd, imm),
            Operand::Reg { host, amount: 0, .. } => self.mov_if_other(rd, host),
            Operand::Reg { host, shift, amount } => self.code.shift_imm(rd, host, shift, amount as u32),
        }
    }
    fn mov_if_other(&mut self, rd: u8, from: u8) {
        if rd != from {
            self.code.mov(rd, from);
        }
    }
    /// The operand of an instruction that takes no numbers.
    fn operand_as_register(&mut self, inst: &Inst) -> u8 {
        match self.operand(inst, Shifts::No, T0) {
            Operand::Imm(0) => ZR,
            Operand::Imm(imm) => {
                self.code.mov_imm(T0, imm);
                T0
            }
            Operand::Reg { host, .. } => host,
        }
    }

    pub fn add(&mut self, op: AddSub, rd: u8, rn: u8, operand: Operand, temp: u8) {
        let imm = match operand {
            Operand::Imm(imm) => imm,
            Operand::Reg { host, shift, amount } => return self.code.add_sub_reg(op, rd, rn, host, shift, amount),
        };
        let negated = imm.wrapping_neg();
        if imm == 0 && !op.flags {
            self.mov_if_other(rd, rn);
        } else if is_add_sub_imm(imm) {
            self.code.add_sub_imm(op, rd, rn, imm);
        } else if is_add_sub_imm(negated) {
            self.code.add_sub_imm(AddSub { sub: !op.sub, ..op }, rd, rn, negated);
        } else if !op.flags && imm < 1 << 24 {
            self.code.add_sub_imm(op, rd, rn, imm & 0xFF_F000);
            self.code.add_sub_imm(op, rd, rd, imm & 0xFFF);
        } else {
            self.code.mov_imm(temp, imm);
            self.code.add_sub_reg(op, rd, rn, temp, HostShift::Lsl, 0);
        }
    }

    fn logic_plain(&mut self, op: Logic, rd: u8, rn: u8, rm: u8) {
        self.code.logic_reg(op, false, rd, rn, rm, HostShift::Lsl, 0);
    }
    fn logic(&mut self, op: Logic, invert: bool, rd: u8, rn: u8, operand: Operand, temp: u8) {
        let moves = op == Logic::Orr && rn == ZR;
        let imm = match operand {
            Operand::Reg { .. } if moves && !invert => return self.operand_to_register(rd, operand),
            Operand::Reg { host, shift, amount } => {
                return self.code.logic_reg(op, invert, rd, rn, host, shift, amount);
            }
            Operand::Imm(imm) => {
                if invert {
                    !imm
                } else {
                    imm
                }
            }
        };
        if moves {
            self.code.mov_imm(rd, imm);
        } else if let Some(encoded) = bit_imm(imm) {
            self.code.logic_imm(op, rd, rn, encoded);
        } else {
            match (op, imm) {
                (Logic::And, 0) => self.code.mov_imm(rd, 0),
                (Logic::Ands, 0) => self.logic_plain(Logic::Ands, rd, ZR, ZR),
                (Logic::Orr | Logic::Eor, 0) | (Logic::And, 0xFFFF_FFFF) => self.mov_if_other(rd, rn),
                (Logic::Ands, 0xFFFF_FFFF) => self.logic_plain(Logic::Ands, rd, rn, rn),
                (Logic::Orr, 0xFFFF_FFFF) => self.code.mov_imm(rd, imm),
                (Logic::Eor, 0xFFFF_FFFF) => {
                    self.code.logic_reg(Logic::Orr, true, rd, ZR, rn, HostShift::Lsl, 0);
                }
                _ => {
                    self.code.mov_imm(temp, imm);
                    self.logic_plain(op, rd, rn, temp);
                }
            }
        }
    }

    // Flags

    /// N and Z from a value, and the other two of the host's anything but the program's.
    fn test(&mut self, value: u8) {
        self.logic_plain(Logic::Ands, ZR, value, value);
    }

    /// The carry of a logic operation goes where the program's C and V are kept while the host's are something else,
    /// and V with it if that is to be preserved.
    fn put_carry_aside(&mut self, inst: &Inst, preserved: u8) {
        let carry = ShifterCarry::of(inst);
        if preserved & flag::V != 0 {
            self.put_flags_aside();
            match carry {
                ShifterCarry::Known(false) => {
                    self.code.logic_imm(Logic::And, FLAGS_ASIDE, FLAGS_ASIDE, bits(!CARRY));
                }
                ShifterCarry::Known(true) => self.code.logic_imm(Logic::Orr, FLAGS_ASIDE, FLAGS_ASIDE, bits(CARRY)),
                ShifterCarry::Bit(bit) => {
                    self.code.ubfx(T3, g(inst.rm), bit, 1);
                    self.code.bfi(false, FLAGS_ASIDE, T3, CARRY_BIT as u32, 1);
                }
            }
            return;
        }
        match carry {
            ShifterCarry::Known(carry) => self.code.mov_imm(FLAGS_ASIDE, if carry { CARRY } else { 0 }),
            ShifterCarry::Bit(29) => self.code.mov(FLAGS_ASIDE, g(inst.rm)),
            ShifterCarry::Bit(bit) => {
                self.code.shift_imm(FLAGS_ASIDE, g(inst.rm), HostShift::Ror, (bit + 3) % 32);
            }
        }
        self.flags_aside = true;
        self.carry_valid = true;
    }

    /// N and Z from a value, the carry from the shifter, what else is needed as it was.
    fn logic_flags(&mut self, inst: &Inst, live_after: u8, result: impl FnOnce(&mut Self) -> u8) {
        let preserved = live_after & !inst.flags_set;
        self.fp_flags_in_host = false;
        if preserved != 0 {
            if self.flags_aside {
                self.code.mov(T2, FLAGS_ASIDE);
            } else {
                self.code.mrs_nzcv(T2);
            }
        }
        self.flags_redefined();
        let carry = (inst.flags_set & live_after & flag::C != 0).then(|| ShifterCarry::of(inst));
        if let Some(ShifterCarry::Bit(bit)) = carry {
            self.code.ubfx(T3, g(inst.rm), bit, 1);
        }
        let result = result(self);
        self.test(result);
        self.code.mrs_nzcv(T4);
        if preserved != 0 {
            // (C, V or both: what comes here sets the other two)
            self.code.logic_imm(Logic::And, T2, T2, bits((preserved as u32) << 28));
            self.logic_plain(Logic::Orr, T4, T4, T2);
        }
        match carry {
            Some(ShifterCarry::Known(true)) => self.code.logic_imm(Logic::Orr, T4, T4, bits(CARRY)),
            Some(ShifterCarry::Bit(_)) => self.code.bfi(false, T4, T3, CARRY_BIT as u32, 1),
            _ => {}
        }
        self.code.msr_nzcv(T4);
    }

    /// Whether an instruction that sets N and Z and leaves what else is needed as it is can be made with one of the
    /// host that overwrites C and V.
    fn leaves_flags_aside(&self, inst: &Inst, live_after: u8) -> bool {
        self.config.entry_table
            && inst.flags_set & live_after & flag::C == 0
            // (On the way round a conditional run they stay where they are)
            && (!self.in_conditional_run || self.flags_aside)
    }

    // Instructions

    pub fn data_processing(&mut self, inst: &Inst, alu: Alu, info: &TagInfo, live_after: u8) {
        let needed = if inst.sets_flags { inst.flags_set & live_after } else { 0 };
        if alu.compares() && needed == 0 {
            return;
        }
        let rd = match inst.rd {
            _ if alu.compares() => ZR,
            15 => super::JUMP_TARGET,
            rd => g(rd),
        };

        if let Some((source, distance)) = info.source
            && self.tags.moved(source, distance).is_some()
        {
            // An address stays one
            let rs = g(source);
            if distance != 0 {
                let op = if alu == Alu::Sub { AddSub::SUB } else { AddSub::ADD };
                self.code.add_sub_imm(op.x(), rd, rs, distance);
            } else if rd != rs {
                self.code.mov_x(rd, rs);
            }
            self.sp_written_as_word = false;
            return;
        }

        if alu.is_arithmetic() {
            self.arithmetic(inst, alu, rd, needed != 0);
        } else {
            self.bitwise(inst, alu, rd, needed, live_after);
        }
    }

    fn arithmetic(&mut self, inst: &Inst, alu: Alu, rd: u8, flags: bool) {
        if flags {
            self.flags_redefined();
            self.fp_flags_in_host = false;
        }
        let op = AddSub { wide: false, sub: !matches!(alu, Alu::Add | Alu::Cmn | Alu::Adc), flags };
        if matches!(alu, Alu::Add | Alu::Sub | Alu::Cmp | Alu::Cmn) {
            if inst.rn == 15 && inst.has_imm && !flags {
                let pc = inst.pc.0.wrapping_add(8);
                let value = if op.sub { pc.wrapping_sub(inst.imm) } else { pc.wrapping_add(inst.imm) };
                self.code.mov_imm(rd, value);
                return;
            }
            let rn = self.register_of(inst, inst.rn, T1);
            let operand = self.operand(inst, Shifts::NoRotation, T0);
            self.add(op, rd, rn, operand, T0);
            return;
        }
        let rn = self.register_of(inst, inst.rn, T1);
        let rm = self.operand_as_register(inst);
        match alu {
            Alu::Rsb => self.code.add_sub_reg(op, rd, rm, rn, HostShift::Lsl, 0),
            Alu::Rsc => self.code.adc_sbc(op, rd, rm, rn),
            _ => self.code.adc_sbc(op, rd, rn, rm),
        }
    }

    fn bitwise(&mut self, inst: &Inst, alu: Alu, rd: u8, needed: u8, live_after: u8) {
        let (op, invert) = match alu {
            Alu::And | Alu::Tst => (Logic::And, false),
            Alu::Bic => (Logic::And, true),
            Alu::Eor | Alu::Teq => (Logic::Eor, false),
            Alu::Mvn => (Logic::Orr, true),
            _ => (Logic::Orr, false),
        };
        let result_to = if alu.compares() { T0 } else { rd };
        let write_result = |e: &mut Self, op: Logic, to: u8| {
            let rn = if alu.moves() { ZR } else { e.register_of(inst, inst.rn, T1) };
            let operand = e.operand(inst, Shifts::Any, T0);
            e.logic(op, invert, to, rn, operand, T0);
            to
        };
        if needed == 0 {
            write_result(self, op, result_to);
            return;
        }

        let preserved = live_after & !inst.flags_set;
        let carry_needed = needed & flag::C != 0;
        let carry_aside = carry_needed && !carry_comes_out(inst, live_after);
        let one_by_one = if carry_aside {
            !self.config.entry_table || self.in_conditional_run
        } else {
            preserved != 0 && !self.leaves_flags_aside(inst, live_after)
        };
        if one_by_one {
            self.logic_flags(inst, live_after, |e| write_result(e, op, result_to));
            return;
        }
        if carry_aside {
            self.put_carry_aside(inst, preserved);
        } else if preserved != 0 {
            self.put_flags_aside();
        } else {
            self.flags_redefined();
        }
        self.fp_flags_in_host = false;

        if carry_needed && !carry_aside && is_move_shifted_left(inst) {
            // The last bit shifted out is the carry of the addition
            let mut rm = g(inst.rm);
            if inst.shift_amount > 1 {
                self.code.shift_imm(T0, rm, HostShift::Lsl, inst.shift_amount as u32 - 1);
                rm = T0;
            }
            self.code.add_sub_reg(AddSub::ADDS, rd, rm, rm, HostShift::Lsl, 0);
            return;
        }

        // N and Z, and nobody looks at the other two
        if op == Logic::And {
            write_result(self, Logic::Ands, rd);
            return;
        }
        if alu == Alu::Mov && !inst.has_imm && inst.rm != 15 {
            // One instruction for the move and the flags. (A shift by a register does not set flags here)
            let shift = match inst.shift {
                Shift::Lsl => Some(HostShift::Lsl),
                Shift::Lsr if inst.shift_amount < 32 => Some(HostShift::Lsr),
                Shift::Asr if inst.shift_amount < 32 => Some(HostShift::Asr),
                _ => None,
            };
            if let Some(shift) = shift {
                let rm = g(inst.rm);
                if inst.shift_amount == 0 {
                    self.logic_plain(Logic::Ands, rd, rm, rm);
                } else {
                    self.code.add_sub_reg(AddSub::ADDS, rd, ZR, rm, shift, inst.shift_amount);
                }
                return;
            }
        }
        let result = write_result(self, op, result_to);
        self.test(result);
    }

    pub fn multiply(&mut self, inst: &Inst, live_after: u8) {
        let (rd, rn, rm) = (g(inst.rd), g(inst.rn), g(inst.rm));
        match inst.op {
            Op::Mul | Op::Mla => {
                let accumulator = if inst.op == Op::Mla { rn } else { ZR };
                let write_result = |e: &mut Self| {
                    e.code.madd(rd, rm, g(inst.rs), accumulator);
                    rd
                };
                let needed = if inst.sets_flags { inst.flags_set & live_after } else { 0 };
                let preserved = live_after & !inst.flags_set;
                if needed == 0 {
                    write_result(self);
                } else if preserved != 0 && !self.leaves_flags_aside(inst, live_after) {
                    self.logic_flags(inst, live_after, write_result);
                } else {
                    if preserved != 0 {
                        self.put_flags_aside();
                    } else {
                        self.flags_redefined();
                    }
                    write_result(self);
                    self.test(rd);
                    self.fp_flags_in_host = false;
                }
            }
            Op::Umull | Op::Smull | Op::Umlal | Op::Smlal => {
                // rd: the upper word, rn: the lower. All 64 bits go where the lower word is: what is above a word in a
                // register is of no meaning.
                let mut accumulator = ZR;
                if matches!(inst.op, Op::Umlal | Op::Smlal) {
                    self.code.mov(T0, rn);
                    self.code.bfi(true, T0, rd, 32, 32);
                    accumulator = T0;
                }
                if matches!(inst.op, Op::Umull | Op::Umlal) {
                    self.code.umaddl(rn, rm, g(inst.rs), accumulator);
                } else {
                    self.code.smaddl(rn, rm, g(inst.rs), accumulator);
                }
                self.code.lsr_x(rd, rn, 32);
            }
            Op::Smulxy { n_top, m_top } => {
                self.code.sbfx(T0, rn, half_at(n_top), 16);
                self.code.sbfx(T1, rm, half_at(m_top), 16);
                self.code.madd(rd, T0, T1, ZR);
            }
            Op::Smulwy { m_top } => {
                self.code.sbfx(T1, rm, half_at(m_top), 16);
                self.code.smaddl(T0, rn, T1, ZR);
                self.code.asr_x(rd, T0, 16);
            }
            Op::Smmul { round } => {
                self.code.smaddl(T0, rn, rm, ZR);
                if round {
                    self.code.mov_imm(T1, 0x8000_0000);
                    self.code.add_sub_reg(AddSub::ADD.x(), T0, T0, T1, HostShift::Lsl, 0);
                }
                self.code.lsr_x(rd, T0, 32);
            }
            _ => unreachable!("no multiplication: {:?}", inst.op),
        }
    }

    pub fn media(&mut self, inst: &Inst) {
        let rm = g(inst.rm);
        let rd = g(inst.rd);
        let amount = inst.shift_amount as u32;
        match inst.op {
            Op::Extend { half, unsigned } => self.extend(inst, half, unsigned),
            Op::Clz => self.code.clz(rd, rm),
            Op::Rev => self.code.rev(rd, rm),
            Op::Rev16 => self.code.rev16(rd, rm),
            Op::Revsh => {
                self.code.rev16(rd, rm);
                self.code.sbfx(rd, rd, 0, 16);
            }
            Op::Pkhbt => {
                // The lower half of rn, the upper half of rm shifted
                if amount != 0 {
                    self.code.shift_imm(T0, rm, HostShift::Lsl, amount);
                } else {
                    self.code.mov(T0, rm);
                }
                self.code.bfxil(T0, g(inst.rn), 0, 16);
                self.code.mov(rd, T0);
            }
            Op::Pkhtb => {
                // The upper half of rn, the lower half of rm shifted
                self.code.shift_imm(T0, rm, HostShift::Asr, amount.min(31));
                self.code.mov(T1, g(inst.rn));
                self.code.bfxil(T1, T0, 0, 16);
                self.code.mov(rd, T1);
            }
            Op::MrcWord(word) => {
                self.code.ldr_x(T0, host_reg::STATE, self.config.layout.thread_words + word as u32 * 8);
                self.code.ldr_w(rd, T0, 0);
            }
            _ => unreachable!("not of these: {:?}", inst.op),
        }
    }

    fn extend(&mut self, inst: &Inst, half: bool, unsigned: bool) {
        let (rd, rm) = (g(inst.rd), g(inst.rm));
        let adds = inst.rn != 15;
        let rotation = inst.shift_amount as u32;
        if adds && rotation == 0 {
            let extend = match (unsigned, half) {
                (true, false) => HostExtend::Uxtb,
                (true, true) => HostExtend::Uxth,
                (false, false) => HostExtend::Sxtb,
                (false, true) => HostExtend::Sxth,
            };
            self.code.add_sub_ext(AddSub::ADD, rd, g(inst.rn), rm, extend, 0);
            return;
        }
        let width = if half { 16 } else { 8 };
        let to = if adds { T0 } else { rd };
        let (mut from, mut lsb) = (rm, rotation);
        if lsb + width > 32 {
            self.code.shift_imm(T0, rm, HostShift::Ror, rotation);
            (from, lsb) = (T0, 0);
        }
        if unsigned {
            self.code.ubfx(to, from, lsb, width);
        } else {
            self.code.sbfx(to, from, lsb, width);
        }
        if adds {
            self.code.add_sub_reg(AddSub::ADD, rd, g(inst.rn), T0, HostShift::Lsl, 0);
        }
    }
}

fn half_at(top: bool) -> u32 {
    if top { 16 } else { 0 }
}
