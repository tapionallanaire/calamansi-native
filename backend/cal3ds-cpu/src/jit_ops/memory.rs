// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: loads and stores.
//!
//! An access is made through the view of the guest's address space. If the host refuses it, the block goes on in code of
//! its own behind the rest, which asks the runtime for it. An access that is refused often looks into the page table from
//! the start ([`TranslateContext::goes_direct`](crate::jit_runtime::TranslateContext::goes_direct)), and asks the runtime
//! only for what has no pointer there.

use super::state::bits;
use super::{Args, Emitter, STATE, TMP0, TMP1, TMP2};
use crate::jit_asm::assembler::{Access, AddSub, HostExtend, HostShift, Logic, ZR, bit_imm64, is_add_sub_imm};
use crate::jit_asm::host_reg;
use crate::jit_ir::{Operand, Place};
use crate::jit_runtime::state::State;
use crate::jit_runtime::{Callout, FastmemAccess};
use cal3ds_api::regions::{PAGE_BITS, PAGE_MASK};
use std::mem::offset_of;

/// Where an access goes.
#[derive(Clone, Copy)]
enum At {
    /// The guest's address in the lower half of a register.
    Guest(u8),
    /// So many bytes from the host's address in a register.
    Host(u8, i32),
}

/// What is loaded or stored.
#[derive(Clone, Copy)]
struct Data {
    register: u8,
    /// In a V register
    fp: bool,
}

impl<'a> Emitter<'a> {
    pub(super) fn load(&mut self, log2: u8, exclusive: bool, args: &Args) {
        let at = At::Guest(self.x(args[0], false, TMP0));
        if exclusive {
            self.slow_address(at);
            self.call(Callout::ReadExclusive { log2 });
            self.done_x(log2 == 3, TMP0);
            return;
        }
        self.load_from(log2, at);
    }
    pub(super) fn load_at(&mut self, log2: u8, args: &Args) {
        let at = self.host_place(args);
        self.load_from(log2, at);
    }
    fn load_from(&mut self, log2: u8, at: At) {
        let data = match self.result() {
            Some(Place::V(v)) if log2 >= 2 => Data { register: v, fp: true },
            _ => Data { register: self.d(), fp: false },
        };
        self.access(log2, true, at, data);
        if !data.fp {
            self.done_x(log2 == 3, data.register);
        }
    }

    pub(super) fn store(&mut self, log2: u8, exclusive: bool, args: &Args) {
        let at = At::Guest(self.x(args[0], false, TMP0));
        if exclusive {
            let value = self.x(args[1], log2 == 3, TMP1);
            self.slow_value(log2, Data { register: value, fp: false });
            self.slow_address(at);
            self.call(Callout::WriteExclusive { log2 });
            self.done_x(false, TMP0);
            return;
        }
        let data = self.data_to_store(log2, args[1]);
        self.access(log2, false, at, data);
    }
    pub(super) fn store_at(&mut self, log2: u8, args: &Args) {
        let at = self.host_place(args);
        let data = self.data_to_store(log2, args[2]);
        self.access(log2, false, at, data);
    }
    /// A floating point register is stored from where it is.
    fn data_to_store(&mut self, log2: u8, value: Option<Operand>) -> Data {
        let in_v = match value {
            Some(Operand::Value(value)) => matches!(self.places[value.0 as usize], Place::V(_)),
            Some(Operand::Fp(_)) => true,
            _ => false,
        };
        if in_v && log2 >= 2 {
            Data { register: self.v(value, log2 == 3, 0), fp: true }
        } else {
            Data { register: self.x(value, log2 == 3, TMP1), fp: false }
        }
    }

    pub(super) fn host_address(&mut self, args: &Args) {
        let guest = self.x(args[0], false, TMP0);
        let d = self.d();
        self.code.add_sub_ext(AddSub::ADD.x(), d, host_reg::MEMORY, guest, HostExtend::Uxtw, 0);
        self.done_x(true, d);
    }
    fn host_place(&mut self, args: &Args) -> At {
        let Some(Operand::Imm(distance)) = args[1] else { panic!("the distance is known") };
        At::Host(self.x(args[0], true, TMP0), distance as i32)
    }

    /// Whether the next access of the block is made directly, and its number.
    fn next_access(&mut self) -> (bool, u32) {
        let number = self.accesses;
        self.accesses += 1;
        let direct = self.cx.goes_direct(self.program.location, number);
        self.block.storable &= direct;
        (direct, number)
    }

    fn access(&mut self, log2: u8, load: bool, at: At, data: Data) {
        let (direct, number) = self.next_access();
        // Only so far around the view there is nothing that an access could hit
        let beyond_guard = match at {
            At::Guest(_) => false,
            At::Host(_, distance) => distance.unsigned_abs() as u64 + 8 > self.cx.config.guard_size,
        };
        if !direct || beyond_guard {
            self.looked_up_access(log2, load, at, data);
            return;
        }
        let access = Access { load, size: log2, sign: false, fp: data.fp };
        let t = data.register;
        let offset = match at {
            At::Guest(guest) => {
                let offset = self.code.offset();
                self.code.mem_register(access, t, host_reg::MEMORY, guest, HostExtend::Uxtw, false);
                offset
            }
            At::Host(host, distance) if (-256..256).contains(&distance) => {
                let offset = self.code.offset();
                self.code.mem_unscaled(access, t, host, distance);
                offset
            }
            At::Host(host, distance) if distance > 0 && distance % (1 << log2) == 0 && distance >> log2 < 4096 => {
                let offset = self.code.offset();
                self.code.mem_unsigned(access, t, host, distance as u32 >> log2);
                offset
            }
            At::Host(host, distance) => {
                self.code.mov_imm(TMP2, distance as u32);
                let offset = self.code.offset();
                self.code.mem_register(access, t, host, TMP2, HostExtend::Sxtw, false);
                offset
            }
        };
        self.or_slowly(offset, number, move |this| this.slow_access(log2, load, at, data));
    }

    /// `slow` in place of the instruction at `offset` if the host refuses that.
    fn or_slowly(&mut self, offset: u32, number: u32, slow: impl FnOnce(&mut Self) + 'a) {
        let done = self.code.new_label();
        self.code.bind(done);
        self.cold.push(Box::new(move |this| {
            this.block.fastmem.push(FastmemAccess { offset, slow_path: this.code.offset(), number });
            slow(this);
            this.code.branch(done);
        }));
    }

    /// By the page table. What has no pointer there, or lies in two pages, is for the runtime.
    fn looked_up_access(&mut self, log2: u8, load: bool, at: At, data: Data) {
        let (slow, done) = (self.code.new_label(), self.code.new_label());
        self.slow_address(at);
        if log2 != 0 {
            // The last byte is in another page if this bit is another one
            self.code.add_sub_imm(AddSub::ADD, TMP2, TMP0, (1 << log2) - 1);
            self.code.logic_reg(Logic::Eor, false, TMP2, TMP2, TMP0, HostShift::Lsl, 0);
            self.code.tbz(true, TMP2, PAGE_BITS as u8, slow);
        }
        self.code.ldr_x(TMP2, STATE, offset_of!(State, page_table) as u32);
        self.code.cbz(true, false, TMP2, slow);
        // 8 bytes for each page
        self.code.add_sub_reg(AddSub::ADD.x(), TMP2, TMP2, TMP0, HostShift::Lsr, PAGE_BITS as u8 - 3);
        self.code.logic_imm_x(Logic::And, TMP2, TMP2, bit_imm64(!7).expect("a run of ones"));
        self.code.ldr_x(TMP2, TMP2, 0);
        self.code.cbz(true, false, TMP2, slow);
        self.code.logic_imm(Logic::And, TMP0, TMP0, bits(PAGE_MASK));
        let access = Access { load, size: log2, sign: false, fp: data.fp };
        self.code.mem_register(access, data.register, TMP2, TMP0, HostExtend::Uxtw, false);
        self.code.bind(done);
        self.cold.push(Box::new(move |this| {
            this.code.bind(slow);
            this.slow_access(log2, load, At::Guest(TMP0), data);
            this.code.branch(done);
        }));
    }

    fn slow_access(&mut self, log2: u8, load: bool, at: At, data: Data) {
        if load {
            self.slow_address(at);
            self.call(Callout::Read { log2 });
            if data.fp {
                self.fmov_from_x(log2 == 3, data.register, TMP0);
            } else if data.register != TMP0 {
                self.code.mov_x(data.register, TMP0);
            }
        } else {
            self.slow_value(log2, data);
            self.slow_address(at);
            self.call(Callout::Write { log2 });
        }
    }
    /// Into [`TMP0`]. The view begins at a multiple of 4 GiB: the lower half of a host address is the guest's.
    fn slow_address(&mut self, at: At) {
        let (from, distance) = match at {
            At::Guest(guest) => (guest, 0),
            At::Host(host, distance) => (host, distance),
        };
        let (op, size) =
            if distance < 0 { (AddSub::SUB, distance.unsigned_abs()) } else { (AddSub::ADD, distance as u32) };
        if size == 0 {
            // Also if it is there already: whatever the upper half was, it is zero now
            self.code.mov(TMP0, from);
        } else if is_add_sub_imm(size) && from != ZR {
            self.code.add_sub_imm(op, TMP0, from, size);
        } else {
            self.code.mov_imm(TMP2, size);
            self.code.add_sub_reg(op, TMP0, from, TMP2, HostShift::Lsl, 0);
        }
    }
    /// Into [`TMP1`]. No address is there.
    fn slow_value(&mut self, log2: u8, data: Data) {
        if data.fp {
            self.fmov_to_x(log2 == 3, TMP1, data.register);
        } else if data.register != TMP1 {
            self.code.mov_x(TMP1, data.register);
        }
    }

    // In order with what other cores do

    pub(super) fn load_ordered(&mut self, log2: u8, args: &Args) {
        let guest = self.x(args[0], false, TMP0);
        let d = self.d();
        self.ordered(log2, true, guest, d);
        self.done_x(log2 == 3, d);
    }
    pub(super) fn store_ordered(&mut self, log2: u8, args: &Args) {
        let guest = self.x(args[0], false, TMP0);
        let value = self.x(args[1], log2 == 3, TMP1);
        self.ordered(log2, false, guest, value);
    }
    fn ordered(&mut self, log2: u8, load: bool, guest: u8, register: u8) {
        let (direct, number) = self.next_access();
        // The runtime's accesses are ordinary ones
        let slow = move |this: &mut Self, at: u8| {
            this.code.dmb_ish();
            this.slow_access(log2, load, At::Guest(at), Data { register, fp: false });
            this.code.dmb_ish();
        };
        if !direct {
            slow(self, guest);
            return;
        }
        self.code.add_sub_ext(AddSub::ADD.x(), TMP0, host_reg::MEMORY, guest, HostExtend::Uxtw, 0);
        let offset = self.code.offset();
        // ldar, stlr
        let load_bit = (load as u32) << 22;
        self.code.word(0x089F_FC00 | (log2 as u32) << 30 | load_bit | (TMP0 as u32) << 5 | register as u32);
        self.or_slowly(offset, number, move |this| slow(this, TMP0));
    }
}
