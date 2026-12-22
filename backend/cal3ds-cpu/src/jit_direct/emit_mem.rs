// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-direct-translator`: the code of loads and stores.

use super::emit::{Emitter, T0, T1, T2, T3, T4, g};
use super::emit_alu::{Operand, Shifts};
use super::program::signed_offset;
use super::tags::{TagInfo, literal_address, loaded_constant};
use crate::jit_asm::assembler::{Access, AddSub, HostExtend, HostShift, Indexing, PairOf, SP, ZR};
use crate::jit_asm::decode::{Inst, Op};
use crate::jit_asm::{abi, host_reg};
use cal3ds_api::VAddr;

/// Whether a pair of words or singles reaches that far.
fn pair_reaches(offset: i32) -> bool {
    offset % 4 == 0 && (-256..=252).contains(&offset)
}
/// The operation that moves an address by `offset`.
fn moving(offset: i32) -> AddSub {
    if offset < 0 { AddSub::SUB } else { AddSub::ADD }
}
/// The one that applies an offset in a register.
fn by_register(inst: &Inst) -> AddSub {
    if inst.add { AddSub::ADD } else { AddSub::SUB }
}
fn pair_of(access: Access) -> PairOf {
    if access.fp { PairOf::S } else { PairOf::W }
}

impl Emitter<'_> {
    // Accesses

    /// At a distance from a register that holds a host address.
    fn access(&mut self, access: Access, rt: u8, rn: u8, offset: i32) {
        let bytes = 1 << access.size;
        if offset >= 0 && offset % bytes == 0 && offset / bytes < 4096 {
            self.check(access, rn, offset);
            self.code.mem_unsigned(access, rt, rn, (offset / bytes) as u32);
        } else if (-256..256).contains(&offset) {
            self.check(access, rn, offset);
            self.code.mem_unscaled(access, rt, rn, offset);
        } else {
            self.code.add_sub_imm(moving(offset).x(), T1, rn, offset.unsigned_abs());
            self.check(access, T1, 0);
            self.code.mem_unsigned(access, rt, T1, 0);
        }
    }

    /// At a guest address, or at a distance from it that is in the base.
    fn access_indexed(&mut self, access: Access, rt: u8, rm: u8, base: u8) {
        let distance = abi::DIRECT_BASES.iter().find(|fixed| fixed.host == base).map_or(0, |fixed| fixed.distance);
        self.check(access, rm, distance as i32);
        self.code.mem_register(access, rt, base, rm, HostExtend::Uxtw, false);
    }

    /// At an index in a register from a host address. Never with a look at the page: base and index together may go
    /// around the end of the guest's address space (see `tags`).
    fn access_element(&mut self, access: Access, rt: u8, base: u8, inst: &Inst) {
        debug_assert!(!self.check_access);
        self.code.mem_register(access, rt, base, g(inst.rm), HostExtend::Sxtw, inst.shift_amount != 0);
    }

    fn pair_access(&mut self, access: Access, rt: [u8; 2], rn: u8, offset: i32) {
        if pair_reaches(offset) {
            self.check(access, rn, offset);
            self.code.pair(access.load, pair_of(access), rt, rn, offset, Indexing::Offset);
        } else {
            self.code.add_sub_imm(moving(offset).x(), T1, rn, offset.unsigned_abs());
            self.check(access, T1, 0);
            self.code.pair(access.load, pair_of(access), rt, T1, 0, Indexing::Offset);
        }
    }

    /// Right before an access at a guest address (the lower half of a register, and a distance): nothing as a
    /// rule. Of an instruction whose accesses have faulted often, whether the page is open to it, and if not a jump to
    /// where it is carried out by the runtime, as if it had faulted.
    fn check(&mut self, access: Access, base: u8, offset: i32) {
        if !std::mem::take(&mut self.check_access) {
            return;
        }
        // (T3 is where the access goes on by if it faults all the same: not before)
        let mut page = T3;
        let table = if base != T0 { T0 } else { T1 };
        if offset != 0 {
            self.code.add_sub_imm(moving(offset), T3, base, offset.unsigned_abs());
        } else {
            page = base;
        }
        self.code.shift_imm(T3, page, HostShift::Lsr, 12);
        self.code.ldr_x(table, SP, self.config.layout.page_access);
        let load_byte = Access { size: 0, ..Access::LOAD_W };
        self.code.mem_register(load_byte, T3, table, T3, HostExtend::Uxtw, false);
        let (closed, open) = self.access_stub();
        // (Bit 0: may be read, bit 1: may be written)
        if access.load {
            self.code.cbz(false, false, T3, closed);
        } else {
            self.code.tbz(false, T3, 1, closed);
        }
        self.code.bind(open);
    }

    // Instructions

    pub fn load_store(&mut self, inst: &Inst, info: &TagInfo) {
        let load = inst.op == Op::Load;
        let access = Access { load, size: inst.size, sign: inst.sign_extend, fp: false };
        let rt = if inst.rd == 15 { super::JUMP_TARGET } else { g(inst.rd) };
        if inst.rn == 15 {
            return self.load_near_pc(inst, info, access, rt);
        }
        let rn = g(inst.rn);
        if !inst.has_imm {
            return self.load_store_by_register(inst, info, access, rt, rn);
        }

        let offset = signed_offset(inst);
        if inst.imm == 0 {
            if self.is_tagged(inst.rn) {
                self.access(access, rt, rn, 0);
            } else {
                self.access_indexed(access, rt, rn, host_reg::MEMORY);
            }
            if inst.writeback && inst.rn == 13 {
                self.sp_written_as_word = load && inst.rd == 13;
            }
            return;
        }
        if let Some(base) = self.config.fixed_base(inst)
            && !self.is_tagged(inst.rn)
        {
            return self.access_indexed(access, rt, rn, base);
        }
        self.ensure_tagged(inst.rn);
        if !inst.writeback {
            return self.access(access, rt, rn, offset);
        }
        self.sp_written_as_word = load && inst.rd == 13;
        if (-256..256).contains(&offset) {
            self.check(access, rn, if inst.pre { offset } else { 0 });
            self.code.mem_indexed(access, rt, rn, offset, inst.pre);
        } else if inst.pre {
            self.code.add_sub_imm(moving(offset).x(), rn, rn, inst.imm);
            self.access(access, rt, rn, 0);
        } else {
            self.access(access, rt, rn, 0);
            self.code.add_sub_imm(moving(offset).x(), rn, rn, inst.imm);
        }
    }

    fn load_near_pc(&mut self, inst: &Inst, info: &TagInfo, access: Access, rt: u8) {
        if inst.has_imm {
            let address = literal_address(inst);
            if let Some(value) = loaded_constant(self.guest, inst) {
                if info.makes_address {
                    self.code.ldr_literal_address(rt, value);
                } else {
                    self.constant(rt, value);
                }
                self.note_read_only_word(address);
                return;
            }
            self.code.mov_imm(T0, address);
        } else {
            let pc = inst.pc.0.wrapping_add(8);
            if self.config.literal_addresses
                && self.config.is_index_of_elements(inst)
                && !self.guest.is_checked(inst.pc)
            {
                self.code.ldr_literal_address(T1, pc);
                return self.access_element(access, rt, T1, inst);
            }
            let operand = self.operand(inst, Shifts::NoRotation, T0);
            self.code.mov_imm(T1, pc);
            self.add(by_register(inst), T0, T1, operand, T0);
        }
        self.access_indexed(access, rt, T0, host_reg::MEMORY);
    }

    fn load_store_by_register(&mut self, inst: &Inst, info: &TagInfo, access: Access, rt: u8, rn: u8) {
        let op = by_register(inst);
        if inst.writeback {
            let operand = self.operand(inst, Shifts::NoRotation, T0);
            let mut address = rn;
            if !inst.pre {
                // (The base first: what is loaded may be the register it is moved by)
                self.code.mov(T2, rn);
                address = T2;
            }
            self.add(op, rn, rn, operand, T0);
            return self.access_indexed(access, rt, address, host_reg::MEMORY);
        }
        if info.tags_base {
            self.ensure_tagged(inst.rn);
            return self.access_element(access, rt, rn, inst);
        }
        let operand = self.operand(inst, Shifts::NoRotation, T0);
        self.add(op, T0, rn, operand, T1);
        self.access_indexed(access, rt, T0, host_reg::MEMORY);
    }

    pub fn dual(&mut self, inst: &Inst) {
        let load = inst.op == Op::LoadDual;
        let access = Access { load, ..Access::STORE_W };
        let rt = [g(inst.rd), g(inst.rd + 1)];
        let offset = signed_offset(inst);

        if inst.has_imm && inst.rn != 15 {
            let rn = g(inst.rn);
            self.ensure_tagged(inst.rn);
            if !inst.writeback {
                return self.pair_access(access, rt, rn, offset);
            }
            self.sp_written_as_word = load && inst.rd == 12;
            if pair_reaches(offset) {
                self.check(access, rn, if inst.pre { offset } else { 0 });
                let indexing = if inst.pre { Indexing::Pre } else { Indexing::Post };
                self.code.pair(load, PairOf::W, rt, rn, offset, indexing);
            } else if inst.pre {
                self.code.add_sub_imm(moving(offset).x(), rn, rn, inst.imm);
                self.pair_access(access, rt, rn, 0);
            } else {
                self.pair_access(access, rt, rn, 0);
                self.code.add_sub_imm(moving(offset).x(), rn, rn, inst.imm);
            }
            return;
        }

        // The guest address into T4
        if inst.rn == 15 {
            self.code.mov_imm(T4, literal_address(inst));
        } else {
            let rn = g(inst.rn);
            let operand = Operand::reg(g(inst.rm));
            if inst.pre {
                self.add(by_register(inst), T4, rn, operand, T1);
                if inst.writeback {
                    self.code.mov(rn, T4);
                }
            } else {
                self.code.mov(T4, rn);
                self.add(by_register(inst), rn, rn, operand, T1);
            }
        }
        self.make_host_address(T4);
        self.pair_access(access, rt, T4, 0);
    }

    pub fn multi_transfer(&mut self, inst: &Inst) {
        let load = inst.op == Op::LoadMulti;
        let access = Access { load, ..Access::STORE_W };
        let rn = g(inst.rn);
        let listed = |register: u8| inst.list >> register & 1 != 0;
        let registers: Vec<u8> =
            (0..16).filter(|r| listed(*r)).map(|r| if r == 15 { super::JUMP_TARGET } else { g(r) }).collect();
        let size = registers.len() as i32 * 4;
        let moved = if inst.add { size } else { -size };
        let start = match (inst.add, inst.pre) {
            (true, false) => 0,
            (true, true) => 4,
            (false, true) => -size,
            (false, false) => 4 - size,
        };

        self.ensure_tagged(inst.rn);
        if inst.writeback {
            self.sp_written_as_word = load && listed(13);
        }
        let mut base = rn;
        if load && listed(inst.rn) && registers.len() > 2 {
            // It is overwritten on the way
            self.code.mov_x(T4, rn);
            base = T4;
        }

        // The base is moved by the first access where that is at the base as it was, or as it will be
        let moves_base = inst.writeback && (start == 0 || start == moved);
        let mut base_is_at = 0;
        for (i, pair) in registers.chunks(2).enumerate() {
            let offset = start + i as i32 * 8 - base_is_at;
            if i == 0 && moves_base {
                let pre = start == moved;
                self.check(access, base, if pre { moved } else { 0 });
                match *pair {
                    [a, b] => {
                        let indexing = if pre { Indexing::Pre } else { Indexing::Post };
                        self.code.pair(load, PairOf::W, [a, b], base, moved, indexing);
                    }
                    _ => self.code.mem_indexed(access, pair[0], base, moved, pre),
                }
                base_is_at = moved;
            } else if let [a, b] = *pair {
                self.pair_access(access, [a, b], base, offset);
            } else {
                self.access(access, pair[0], base, offset);
            }
        }
        if inst.writeback && !moves_base {
            self.code.add_sub_imm(moving(moved).x(), rn, rn, size as u32);
        }
    }

    pub fn fp_transfer(&mut self, inst: &Inst) {
        let load = matches!(inst.op, Op::VLoad | Op::VLoadMulti);
        let multi = matches!(inst.op, Op::VLoadMulti | Op::VStoreMulti);
        let access = Access { load, ..Access::STORE_S };
        if inst.rn == 15 {
            return self.fp_load_near_pc(inst);
        }
        let rn = g(inst.rn);
        if let (1, false, Some(base)) = (inst.count, multi, self.config.fixed_base(inst)) {
            let rt = self.fp_register_for(load, inst.vd, 0);
            if self.is_tagged(inst.rn) {
                self.access(access, rt, rn, inst.imm as i32);
            } else {
                self.access_indexed(access, rt, rn, base);
            }
            if load {
                self.finish_s(inst.vd, rt);
            }
            return;
        }

        let size = inst.count as i32 * 4;
        let start = if multi && inst.add { 0 } else { signed_offset(inst) };
        let moved = if inst.add { size } else { -size };
        self.ensure_tagged(inst.rn);
        if inst.writeback {
            self.sp_written_as_word = false;
        }
        let moves_base = inst.writeback && (start == 0 || start == moved);
        let mut base_is_at = 0;
        for i in (0..inst.count).step_by(2) {
            let s = inst.vd + i;
            let is_pair = i + 1 < inst.count;
            let rt = self.fp_register_for(load, s, 0);
            let rt2 = if is_pair { self.fp_register_for(load, s + 1, 1) } else { 0 };
            let offset = start + i as i32 * 4 - base_is_at;
            if i == 0 && moves_base {
                let pre = start == moved;
                self.check(access, rn, if pre { moved } else { 0 });
                if is_pair {
                    let indexing = if pre { Indexing::Pre } else { Indexing::Post };
                    self.code.pair(load, PairOf::S, [rt, rt2], rn, moved, indexing);
                } else {
                    self.code.mem_indexed(access, rt, rn, moved, pre);
                }
                base_is_at = moved;
            } else if is_pair {
                self.pair_access(access, [rt, rt2], rn, offset);
            } else {
                self.access(access, rt, rn, offset);
            }
            if load {
                self.finish_s(s, rt);
                if is_pair {
                    self.finish_s(s + 1, rt2);
                }
            }
        }
        if inst.writeback && !moves_base {
            self.code.add_sub_imm(moving(moved).x(), rn, rn, size as u32);
        }
    }

    /// The host register to load into, or with what is to be stored.
    fn fp_register_for(&mut self, load: bool, s: u8, temp: u8) -> u8 {
        if load { self.destination_s(s, temp) } else { self.read_s(s, temp) }
    }

    fn fp_load_near_pc(&mut self, inst: &Inst) {
        let address = literal_address(inst);
        let words = (0..inst.count as u32).map(|i| address.wrapping_add(i * 4));
        // (All of it, or none)
        let constants: Option<Vec<u32>> = if address.is_multiple_of(4) {
            words.clone().map(|at| self.guest.read_only_word(VAddr(at))).collect()
        } else {
            None
        };
        for (i, at) in words.enumerate() {
            let s = inst.vd + i as u8;
            let rt = self.destination_s(s, 0);
            match constants.as_ref().map(|constants| constants[i]) {
                Some(value) => {
                    self.note_read_only_word(at);
                    if value == 0 {
                        self.code.fmov_from_w(rt, ZR);
                    } else {
                        self.code.ldr_literal_s(rt, value);
                    }
                }
                None => {
                    self.code.mov_imm(T0, at);
                    self.access_indexed(Access::LOAD_S, rt, T0, host_reg::MEMORY);
                }
            }
            self.finish_s(s, rt);
        }
    }
}
