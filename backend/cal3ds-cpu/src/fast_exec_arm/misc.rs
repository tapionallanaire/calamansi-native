// SPDX-License-Identifier: GPL-3.0-or-later
//! Status registers, SVC, saturation, parallel arithmetic, packing, exclusive access and CP15.

use super::flags::NZCV;
use super::{CPSR_E, CPSR_Q, FastFrame, Handlers, conditional};
use crate::fast_decode::{FastOp, NO_REG, Shift};
use crate::interface::{cp15_read, cp15_write};
use cal3ds_api::VAddr;

/// What `msr` changes in user mode: NZCVQ, GE and E.
const USER_BITS: u32 = 0xF80F_0200;

impl FastFrame<'_, '_> {
    fn rn_rm(&self, op: &FastOp) -> (u32, u32) {
        (self.reg(op.rn), self.reg(op.rm))
    }

    fn msr(&mut self, op: &FastOp) -> usize {
        let value = if op.rm == NO_REG { op.imm } else { self.reg(op.rm) };
        // A bit for each byte.
        let mask = (0..4).filter(|byte| op.flags >> byte & 1 != 0).fold(0, |mask, byte| mask | 0xFF << (8 * byte));
        let mask = mask & USER_BITS;
        let old = self.cpsr();
        let new = old & !mask | value & mask;
        self.state.ctx.cpsr = new;
        self.nzcv = new & NZCV;
        if (old ^ new) & CPSR_E == 0 {
            return 1;
        }
        // The rest of the block is for the other order of bytes.
        self.chains_left = 0;
        self.branch(op, self.pc.wrapping_add(op.size.into()))
    }

    /// Puts a value into `rd` that was limited to the range. If that changed it, sets Q.
    fn put_saturated(&mut self, op: &FastOp, value: i64, min: i64, max: i64) {
        let limited = self.saturate(value, min, max);
        self.set_reg(op.rd, limited as u32);
    }
    fn saturate(&mut self, value: i64, min: i64, max: i64) -> i64 {
        let limited = value.clamp(min, max);
        if limited != value {
            self.state.ctx.cpsr |= CPSR_Q;
        }
        limited
    }
    /// `rm` plus or minus `rn`, or twice that.
    fn saturating(&mut self, op: &FastOp, double: bool, f: impl Fn(i64, i64) -> i64) {
        const MIN: i64 = i32::MIN as i64;
        const MAX: i64 = i32::MAX as i64;
        let (n, m) = self.rn_rm(op);
        let (mut n, m) = (i64::from(n as i32), i64::from(m as i32));
        if double {
            n = self.saturate(n * 2, MIN, MAX);
        }
        self.put_saturated(op, f(m, n), MIN, MAX);
    }
    /// The operand of `ssat` and `usat`.
    fn shifted_signed(&self, op: &FastOp) -> i64 {
        let value = self.reg(op.rm);
        i64::from(if op.shift == Shift::Asr { asr(value, op.amount) } else { (value << (op.amount & 31)) as i32 })
    }

    fn put_lanes(&mut self, op: &FastOp, lanes: Lanes, f: impl Fn(i32, i32) -> i32) {
        let (n, m) = self.rn_rm(op);
        self.set_reg(op.rd, lanes.map(n, m, f));
    }
    /// As above, and sets the GE bits of the lanes for whose result `ge` holds.
    fn put_lanes_ge(&mut self, op: &FastOp, lanes: Lanes, f: impl Fn(i32, i32) -> i32, ge: impl Fn(i32) -> bool) {
        let (n, m) = self.rn_rm(op);
        let bits = lanes.map(n, m, |a, b| if ge(f(a, b)) { -1 } else { 0 });
        // One bit of each byte.
        let bits = (0..4).fold(0, |all, byte| all | (bits >> (8 * byte) & 1) << byte);
        self.state.ctx.cpsr = self.state.ctx.cpsr & !(15 << 16) | bits << 16;
        self.set_reg(op.rd, lanes.map(n, m, f));
    }

    fn rotated(&self, op: &FastOp) -> u32 {
        self.reg(op.rm).rotate_right(op.amount.into())
    }
    /// `sxtab16` and `uxtab16`. 15 as `rn` stands for "add nothing".
    fn extend_halves(&mut self, op: &FastOp, extended: u32) {
        let n = if op.rn == 15 { 0 } else { self.reg(op.rn) };
        self.set_reg(op.rd, UNSIGNED_HALVES.map(n, extended, |a, b| a + b));
    }

    fn load_exclusive<T: bytemuck::Pod>(&self, op: &FastOp) -> T {
        self.cx.monitor.load(self.cx.core, self.cx.space, VAddr(self.reg(op.rn)))
    }
    fn store_exclusive<T: bytemuck::Pod + Eq>(&mut self, op: &FastOp, value: T) {
        let stored = self.cx.monitor.store(self.cx.core, self.cx.space, VAddr(self.reg(op.rn)), value);
        self.set_reg(op.rd, u32::from(!stored));
    }

    fn mrc(&mut self, op: &FastOp) {
        // As in the C++, a register that is not there reads as zero.
        let value = cp15_read(self.state, op.amount.into(), op.rn.into(), op.rm.into(), op.imm).unwrap_or(0);
        if op.rd == 15 { self.nzcv = value & NZCV } else { self.set_reg(op.rd, value) }
    }
}

/// Bytes or halfwords of a register, each by itself.
#[derive(Clone, Copy)]
struct Lanes {
    bits: u32,
    signed: bool,
}
const SIGNED_BYTES: Lanes = Lanes { bits: 8, signed: true };
const UNSIGNED_BYTES: Lanes = Lanes { bits: 8, signed: false };
const SIGNED_HALVES: Lanes = Lanes { bits: 16, signed: true };
const UNSIGNED_HALVES: Lanes = Lanes { bits: 16, signed: false };

impl Lanes {
    /// Results are cut to the lane.
    #[inline(always)]
    fn map(self, n: u32, m: u32, f: impl Fn(i32, i32) -> i32) -> u32 {
        let above = 32 - self.bits;
        (0..32).step_by(self.bits as usize).fold(0, |all, at| {
            let lane = |value: u32| {
                let top = value >> at << above;
                if self.signed { top as i32 >> above } else { (top >> above) as i32 }
            };
            all | (f(lane(n), lane(m)) as u32) << above >> above << at
        })
    }
    fn limit(self, value: i32) -> i32 {
        match (self.signed, self.bits) {
            (true, 8) => value.clamp(-0x80, 0x7F),
            (true, _) => value.clamp(-0x8000, 0x7FFF),
            (false, 8) => value.clamp(0, 0xFF),
            (false, _) => value.clamp(0, 0xFFFF),
        }
    }
}

/// An amount of 0 stands for 32, which leaves the sign alone as 31 does.
fn asr(value: u32, amount: u8) -> i32 {
    value as i32 >> if amount == 0 { 31 } else { amount & 31 }
}

/// Ones in the lowest `width` bits. A width that is out of range is unpredictable, and gives none.
fn ones(width: u8) -> u32 {
    u32::MAX.checked_shr(32u32.wrapping_sub(width.into())).unwrap_or(0)
}

fn sum_of_differences(n: u32, m: u32) -> u32 {
    n.to_le_bytes().into_iter().zip(m.to_le_bytes()).map(|(a, b)| u32::from(a.abs_diff(b))).sum()
}

pub(super) fn install(table: &mut Handlers) {
    conditional! { table, |f, op|
        Swi => f.svc(op),
        Mrs => f.set_reg(op.rd, f.cpsr()),
        Msr => f.msr(op),

        Clz => f.set_reg(op.rd, f.reg(op.rm).leading_zeros()),
        Rev => f.set_reg(op.rd, f.reg(op.rm).swap_bytes()),
        Rev16 => f.set_reg(op.rd, f.reg(op.rm).swap_bytes().rotate_right(16)),
        Revsh => f.set_reg(op.rd, (f.reg(op.rm) as i16).swap_bytes() as u32),
        Rbit => f.set_reg(op.rd, f.reg(op.rm).reverse_bits()),

        Sxtb => f.set_reg(op.rd, f.rotated(op) as i8 as u32),
        Sxth => f.set_reg(op.rd, f.rotated(op) as i16 as u32),
        Uxtb => f.set_reg(op.rd, f.rotated(op) & 0xFF),
        Uxth => f.set_reg(op.rd, f.rotated(op) & 0xFFFF),
        Sxtab => f.set_reg(op.rd, f.reg(op.rn).wrapping_add(f.rotated(op) as i8 as u32)),
        Sxtah => f.set_reg(op.rd, f.reg(op.rn).wrapping_add(f.rotated(op) as i16 as u32)),
        Uxtab => f.set_reg(op.rd, f.reg(op.rn).wrapping_add(f.rotated(op) & 0xFF)),
        Uxtah => f.set_reg(op.rd, f.reg(op.rn).wrapping_add(f.rotated(op) & 0xFFFF)),
        Sxtab16 => f.extend_halves(op, SIGNED_HALVES.map(f.rotated(op), 0, |a, _| a as i8 as i32)),
        Uxtab16 => f.extend_halves(op, f.rotated(op) & 0x00FF_00FF),

        Qadd => f.saturating(op, false, |m, n| m + n),
        Qsub => f.saturating(op, false, |m, n| m - n),
        Qdadd => f.saturating(op, true, |m, n| m + n),
        Qdsub => f.saturating(op, true, |m, n| m - n),
        Ssat => f.put_saturated(op, f.shifted_signed(op), -1 << (op.imm - 1), (1 << (op.imm - 1)) - 1),
        Usat => f.put_saturated(op, f.shifted_signed(op), 0, (1 << op.imm) - 1),

        Sadd16 => f.put_lanes_ge(op, SIGNED_HALVES, |a, b| a + b, |r| r >= 0),
        Ssub16 => f.put_lanes_ge(op, SIGNED_HALVES, |a, b| a - b, |r| r >= 0),
        Sadd8 => f.put_lanes_ge(op, SIGNED_BYTES, |a, b| a + b, |r| r >= 0),
        Ssub8 => f.put_lanes_ge(op, SIGNED_BYTES, |a, b| a - b, |r| r >= 0),
        // The carry, which for a difference is "no borrow".
        Uadd16 => f.put_lanes_ge(op, UNSIGNED_HALVES, |a, b| a + b, |r| r > 0xFFFF),
        Usub16 => f.put_lanes_ge(op, UNSIGNED_HALVES, |a, b| a - b, |r| r >= 0),
        Uadd8 => f.put_lanes_ge(op, UNSIGNED_BYTES, |a, b| a + b, |r| r > 0xFF),
        Usub8 => f.put_lanes_ge(op, UNSIGNED_BYTES, |a, b| a - b, |r| r >= 0),

        Uqadd16 => f.put_lanes(op, UNSIGNED_HALVES, |a, b| UNSIGNED_HALVES.limit(a + b)),
        Uqsub16 => f.put_lanes(op, UNSIGNED_HALVES, |a, b| UNSIGNED_HALVES.limit(a - b)),
        Uqadd8 => f.put_lanes(op, UNSIGNED_BYTES, |a, b| UNSIGNED_BYTES.limit(a + b)),
        Uqsub8 => f.put_lanes(op, UNSIGNED_BYTES, |a, b| UNSIGNED_BYTES.limit(a - b)),
        Qadd16 => f.put_lanes(op, SIGNED_HALVES, |a, b| SIGNED_HALVES.limit(a + b)),
        Qsub16 => f.put_lanes(op, SIGNED_HALVES, |a, b| SIGNED_HALVES.limit(a - b)),
        Qadd8 => f.put_lanes(op, SIGNED_BYTES, |a, b| SIGNED_BYTES.limit(a + b)),
        Qsub8 => f.put_lanes(op, SIGNED_BYTES, |a, b| SIGNED_BYTES.limit(a - b)),
        Shadd16 => f.put_lanes(op, SIGNED_HALVES, |a, b| (a + b) >> 1),
        Shsub16 => f.put_lanes(op, SIGNED_HALVES, |a, b| (a - b) >> 1),
        Shadd8 => f.put_lanes(op, SIGNED_BYTES, |a, b| (a + b) >> 1),
        Shsub8 => f.put_lanes(op, SIGNED_BYTES, |a, b| (a - b) >> 1),
        Uhadd16 => f.put_lanes(op, UNSIGNED_HALVES, |a, b| (a + b) >> 1),
        Uhsub16 => f.put_lanes(op, UNSIGNED_HALVES, |a, b| (a - b) >> 1),
        Uhadd8 => f.put_lanes(op, UNSIGNED_BYTES, |a, b| (a + b) >> 1),
        Uhsub8 => f.put_lanes(op, UNSIGNED_BYTES, |a, b| (a - b) >> 1),

        Bfc => f.set_reg(op.rd, f.reg(op.rd) & !(ones(op.amount) << op.imm)),
        Bfi => {
            let mask = ones(op.amount) << op.imm;
            f.set_reg(op.rd, f.reg(op.rd) & !mask | f.reg(op.rn) << op.imm & mask)
        },
        Sbfx => {
            let above = 32 - u32::from(op.amount);
            f.set_reg(op.rd, ((f.reg(op.rn) >> op.imm << above) as i32 >> above) as u32)
        },
        Ubfx => f.set_reg(op.rd, f.reg(op.rn) >> op.imm & ones(op.amount)),
        Movt => f.set_reg(op.rd, f.reg(op.rd) & 0xFFFF | op.imm << 16),

        Pkhbt => f.set_reg(op.rd, f.reg(op.rn) & 0xFFFF | f.reg(op.rm) << op.amount & 0xFFFF_0000),
        Pkhtb => f.set_reg(op.rd, f.reg(op.rn) & 0xFFFF_0000 | asr(f.reg(op.rm), op.amount) as u32 & 0xFFFF),
        Sel => {
            let ge = f.state.ctx.cpsr >> 16;
            let mask = (0..4).fold(0, |mask, byte| mask | ((ge >> byte & 1) * 0xFF) << (8 * byte));
            f.set_reg(op.rd, f.reg(op.rn) & mask | f.reg(op.rm) & !mask)
        },
        Usad8 => f.set_reg(op.rd, sum_of_differences(f.reg(op.rn), f.reg(op.rm))),
        Usada8 => {
            let sum = sum_of_differences(f.reg(op.rn), f.reg(op.rm));
            f.set_reg(op.rd, f.reg(op.imm as u8).wrapping_add(sum))
        },

        Ldrex => f.set_reg(op.rd, f.load_exclusive(op)),
        Ldrexb => f.set_reg(op.rd, f.load_exclusive::<u8>(op).into()),
        Ldrexh => f.set_reg(op.rd, f.load_exclusive::<u16>(op).into()),
        Ldrexd => {
            let value: u64 = f.load_exclusive(op);
            f.set_reg(op.rd, value as u32);
            f.set_reg(op.rd + 1, (value >> 32) as u32)
        },
        Strex => f.store_exclusive(op, f.reg(op.rm)),
        Strexb => f.store_exclusive(op, f.reg(op.rm) as u8),
        Strexh => f.store_exclusive(op, f.reg(op.rm) as u16),
        Strexd => f.store_exclusive(op, u64::from(f.reg(op.rm + 1)) << 32 | u64::from(f.reg(op.rm))),
        Clrex => f.cx.monitor.clear(f.cx.core),

        Mrc => f.mrc(op),
        // As in the C++, one that user mode cannot write is left alone. The barriers have nothing to wait for.
        Mcr => {
            let value = f.reg(op.rd);
            cp15_write(f.state, op.amount.into(), op.rn.into(), op.rm.into(), op.imm, value);
        },
    }
}
