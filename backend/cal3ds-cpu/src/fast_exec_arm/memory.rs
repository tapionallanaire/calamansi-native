// SPDX-License-Identifier: GPL-3.0-or-later
//! Loads and stores of the core registers.
//!
//! `AddressSpace` has the way through the page table that the C++ has here. What it finds no pointer for goes on to the
//! rasterizer, the GPU registers or the log.

use super::flags::shift_by_immediate;
use super::{FastFrame, Handlers, conditional};
use crate::fast_decode::{ADD_OFFSET, FastOp, Mode, NO_REG};
use bytemuck::Pod;
use cal3ds_api::VAddr;

/// In `flags` of `Ldm` and `Stm`.
const WRITEBACK: u8 = 1;

impl FastFrame<'_, '_> {
    #[inline(always)]
    pub fn load_from<T: Pod>(&self, addr: u32) -> T {
        self.cx.space.read(VAddr(addr))
    }
    #[inline(always)]
    pub fn store_to<T: Pod>(&self, addr: u32, value: T) {
        self.cx.space.write(VAddr(addr), value);
    }

    /// The address of the access. The base is written back at once, so a loaded `rd` wins over it, and a store of the
    /// base stores the new one.
    #[inline(always)]
    fn address(&mut self, op: &FastOp) -> u32 {
        let offset = if op.rm == NO_REG {
            op.imm
        } else {
            let (offset, _) = shift_by_immediate(self.reg(op.rm), op.shift, op.amount, self.carry());
            if op.flags & ADD_OFFSET != 0 { offset } else { offset.wrapping_neg() }
        };
        let base = self.reg(op.rn);
        let moved = base.wrapping_add(offset);
        match op.mode {
            Mode::Offset => moved,
            Mode::PreIndex => {
                self.set_reg(op.rn, moved);
                moved
            }
            Mode::PostIndex => {
                self.set_reg(op.rn, moved);
                base
            }
        }
    }
    /// Base and offset, for the ops that have nothing else.
    #[inline(always)]
    fn plain_address(&self, op: &FastOp) -> u32 {
        self.reg(op.rn).wrapping_add(op.imm)
    }

    /// Loads the PC too, which makes it a branch.
    #[inline(always)]
    fn put_loaded(&mut self, op: &FastOp, register: u8, value: u32) -> usize {
        self.set_reg(register, value);
        if register == 15 { self.branch_exchange(op, value) } else { 1 }
    }

    /// `load(frame, address, register)` for each register of the list, the lowest one at the lowest address.
    #[inline(always)]
    pub fn for_each_register(&mut self, op: &FastOp, base: u32, access: impl Fn(&mut Self, u32, u8)) {
        let mut addr = base.wrapping_add_signed(op.first_offset());
        let mut list = op.imm & 0xFFFF;
        while list != 0 {
            access(self, addr, list.trailing_zeros() as u8);
            addr = addr.wrapping_add(4);
            list &= list - 1;
        }
    }
    /// The base that is written back wins over one that was loaded.
    fn write_back(&mut self, op: &FastOp, base: u32) {
        if op.flags & WRITEBACK != 0 {
            self.set_reg(op.rn, base.wrapping_add_signed(op.writeback()));
        }
    }
}

pub(super) fn install(table: &mut Handlers) {
    conditional! { table, |f, op|
        Ldr => {
            let addr = f.address(op);
            f.put_loaded(op, op.rd, f.load_from(addr))
        },
        LdrB => {
            let addr = f.address(op);
            f.set_reg(op.rd, f.load_from::<u8>(addr).into())
        },
        LdrH => {
            let addr = f.address(op);
            f.set_reg(op.rd, f.load_from::<u16>(addr).into())
        },
        LdrSB => {
            let addr = f.address(op);
            f.set_reg(op.rd, f.load_from::<i8>(addr) as u32)
        },
        LdrSH => {
            let addr = f.address(op);
            f.set_reg(op.rd, f.load_from::<i16>(addr) as u32)
        },
        Str => {
            let addr = f.address(op);
            f.store_to(addr, f.reg(op.rd))
        },
        StrB => {
            let addr = f.address(op);
            f.store_to(addr, f.reg(op.rd) as u8)
        },
        StrH => {
            let addr = f.address(op);
            f.store_to(addr, f.reg(op.rd) as u16)
        },

        LdrImm => f.set_reg(op.rd, f.load_from(f.plain_address(op))),
        StrImm => f.store_to(f.plain_address(op), f.reg(op.rd)),
        LdrBImm => f.set_reg(op.rd, f.load_from::<u8>(f.plain_address(op)).into()),
        StrBImm => f.store_to(f.plain_address(op), f.reg(op.rd) as u8),
        LdrHImm => f.set_reg(op.rd, f.load_from::<u16>(f.plain_address(op)).into()),
        StrHImm => f.store_to(f.plain_address(op), f.reg(op.rd) as u16),
        // Jump tables of ARM code load the PC this way.
        LdrLit => f.put_loaded(op, op.rd, f.load_from(op.imm)),

        // Two accesses, as each half may be in another page.
        Ldrd => {
            let addr = f.address(op);
            f.set_reg(op.rd, f.load_from(addr));
            f.set_reg(op.rs, f.load_from(addr.wrapping_add(4)));
        },
        Strd => {
            let addr = f.address(op);
            f.store_to(addr, f.reg(op.rd));
            f.store_to(addr.wrapping_add(4), f.reg(op.rs));
        },

        Ldm => {
            let base = f.reg(op.rn);
            f.for_each_register(op, base, |f, addr, register| f.set_reg(register, f.load_from(addr)));
            f.write_back(op, base);
            if op.imm & 1 << 15 != 0 { f.branch_exchange(op, f.reg(15)) } else { 1 }
        },
        Stm => {
            let base = f.reg(op.rn);
            f.for_each_register(op, base, |f, addr, register| f.store_to(addr, f.reg(register)));
            f.write_back(op, base);
        },
    }
}
