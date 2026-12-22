// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-vfp-softfloat`: VFPv2 semantics: exact rounding, flush-to-zero, default NaN, exception flags, short vectors.
//!
//! VFPv2 in software: the four rounding modes, flush to zero, default NaN, cumulative flags and the short-vector modes,
//! as the reference interpreter of the C++ has them. `softfloat` says where that differs from the processor. It uses no
//! host floats, so the floating-point settings of the thread do not matter.

mod softfloat;

pub use softfloat::double::{
    add as add64, compare as compare64, div as div64, from_i32 as i32_to_f64, from_u32 as u32_to_f64, mul as mul64,
    multiply_accumulate as mla64, negated_mul as nmul64, sqrt as sqrt64, sub as sub64, to_i32 as f64_to_i32,
    to_u32 as f64_to_u32,
};
pub use softfloat::single::{
    add as add32, compare as compare32, div as div32, from_i32 as i32_to_f32, from_u32 as u32_to_f32, mul as mul32,
    multiply_accumulate as mla32, negated_mul as nmul32, sqrt as sqrt32, sub as sub32, to_i32 as f32_to_i32,
    to_u32 as f32_to_u32,
};
pub use softfloat::{double_to_single, single_to_double};

use crate::ref_decode::state::{FPSID, MVFR0, MVFR1, SystemState, read_data, write_data};
use crate::ref_decode::{DecodedOp, Handler};
use cal3ds_api::{CpuState, VAddr};
use cal3ds_mem::AddressSpace;

/// Bits of the FPSCR.
pub mod fpscr {
    pub const N: u32 = 1 << 31;
    pub const Z: u32 = 1 << 30;
    pub const C: u32 = 1 << 29;
    pub const V: u32 = 1 << 28;
    pub const NZCV: u32 = N | Z | C | V;

    pub const DEFAULT_NAN_MODE: u32 = 1 << 25;
    pub const FLUSH_TO_ZERO: u32 = 1 << 24;
    pub const ROUNDING: u32 = 3 << 22;
    pub const ROUND_NEAREST: u32 = 0 << 22;
    pub const ROUND_PLUS_INFINITY: u32 = 1 << 22;
    pub const ROUND_MINUS_INFINITY: u32 = 2 << 22;
    pub const ROUND_TO_ZERO: u32 = 3 << 22;
    /// Registers from one element of a short vector to the next: 3 means 2, anything else 1.
    pub const STRIDE: u32 = 3 << 20;
    /// Elements of a short vector, less one.
    pub const LENGTH: u32 = 7 << 16;

    /// Cumulative flags: denormal operand flushed, inexact, underflow, overflow, division by zero, invalid operation.
    pub const IDC: u32 = 1 << 7;
    pub const IXC: u32 = 1 << 4;
    pub const UFC: u32 = 1 << 3;
    pub const OFC: u32 = 1 << 2;
    pub const DZC: u32 = 1 << 1;
    pub const IOC: u32 = 1 << 0;
}
use fpscr::*;

/// Result and the FPSCR exception flags it raises.
pub type FpResult<T> = (T, u32);

/// Does the instructions of the VFP: the handlers whose names begin with `V`. The caller has tested
/// the condition. `false` if the instruction is undefined, or not one of the VFP.
///
/// `r15` is the address of the instruction, and the caller moves it on. Without `system` the core is in user mode, as
/// the programs of the console are.
pub fn execute(op: &DecodedOp, state: &mut CpuState, system: Option<&mut SystemState>, space: &AddressSpace) -> bool {
    let i = op.raw;
    let core = (i >> 12 & 15) as usize;
    match op.handler {
        Handler::VfpData => return data_processing(state, i),
        Handler::VmovSingle | Handler::VmovToElement | Handler::VmovFromElement => {
            let word = &mut state.ctx.fpr[op.vfp_word()];
            let register = &mut state.ctx.r[core];
            if op.to_core() { *register = *word } else { *word = *register }
        }
        Handler::VmovTwoSingles | Handler::VmovDouble => {
            let (word, second) = (op.vfp_word(), (i >> 16 & 15) as usize);
            let (r, fpr) = (&mut state.ctx.r, &mut state.ctx.fpr);
            if !op.to_core() {
                (fpr[word], fpr[word + 1]) = (r[core], r[second]);
            } else if op.handler == Handler::VmovDouble {
                // If both are the same register, the low word stays; of two singles, the second one.
                r[second] = fpr[word + 1];
                r[core] = fpr[word];
            } else {
                r[core] = fpr[word];
                r[second] = fpr[word + 1];
            }
        }
        Handler::Vmrs => read_system_register(state, system.as_deref(), i >> 16 & 15, core),
        Handler::Vmsr => write_system_register(state, system, i >> 16 & 15, state.ctx.r[core]),
        Handler::Vldr | Handler::Vstr => {
            let transfer = op.vfp_transfer();
            let base = state.ctx.r[transfer.rn];
            let base = if transfer.rn == 15 { (base & !3).wrapping_add(8) } else { base };
            let address = offset(base, transfer.offset, transfer.add);
            let load = op.handler == Handler::Vldr;
            move_registers(state, space, address, transfer.single, transfer.first, 1, load);
        }
        Handler::Vldm | Handler::Vstm => {
            let transfer = op.vfp_transfer();
            let base = state.ctx.r[transfer.rn];
            let end = offset(base, transfer.offset, transfer.add);
            let address = if transfer.add { base } else { end };
            let address = if transfer.rn == 15 { address.wrapping_add(8) } else { address };
            let load = op.handler == Handler::Vldm;
            move_registers(state, space, address, transfer.single, transfer.first, transfer.count, load);
            if transfer.write_back {
                state.ctx.r[transfer.rn] = end;
            }
        }
        _ => return false,
    }
    true
}

fn offset(base: u32, offset: u32, add: bool) -> u32 {
    if add { base.wrapping_add(offset) } else { base.wrapping_sub(offset) }
}

/// Registers past the last one are left out: such an instruction is unpredictable, and the C++ goes on behind its array.
fn move_registers(
    state: &mut CpuState,
    space: &AddressSpace,
    mut address: u32,
    single: bool,
    first: usize,
    count: usize,
    load: bool,
) {
    let words = if single { 1 } else { 2 };
    for register in (first..first + count).take_while(|register| (register + 1) * words <= 64) {
        let at = VAddr(address);
        // A double is one value of 8 bytes: with big-endian data its high word comes first.
        match (single, load) {
            (true, true) => state.ctx.fpr[register] = read_data(state, space, at),
            (true, false) => write_data(state, space, at, state.ctx.fpr[register]),
            (false, true) => put_double(state, register, read_data(state, space, at)),
            (false, false) => write_data(state, space, at, get_double(state, register)),
        }
        address = address.wrapping_add(4 * words as u32);
    }
}

fn read_system_register(state: &mut CpuState, system: Option<&SystemState>, register: u32, target: usize) {
    let system = system.filter(|system| system.is_privileged());
    let value = match (register, system) {
        (1, _) if target == 15 => {
            state.ctx.cpsr = state.ctx.cpsr & !NZCV | state.ctx.fpscr & NZCV;
            return;
        }
        (0, _) => FPSID,
        (1, _) => state.ctx.fpscr,
        (6, _) => MVFR1,
        (7, _) => MVFR0,
        (8, Some(_)) => state.ctx.fpexc,
        (9, Some(system)) => system.fpinst[0],
        (10, Some(system)) => system.fpinst[1],
        _ => return,
    };
    state.ctx.r[target] = value;
}

fn write_system_register(state: &mut CpuState, system: Option<&mut SystemState>, register: u32, value: u32) {
    let system = system.filter(|system| system.is_privileged());
    match (register, system) {
        (1, _) => state.ctx.fpscr = value,
        (8, Some(_)) => state.ctx.fpexc = value,
        (9, Some(system)) => system.fpinst[0] = value,
        (10, Some(system)) => system.fpinst[1] = value,
        _ => {}
    }
}

fn get_double(state: &CpuState, register: usize) -> u64 {
    u64::from(state.ctx.fpr[register * 2 + 1]) << 32 | u64::from(state.ctx.fpr[register * 2])
}
fn put_double(state: &mut CpuState, register: usize, value: u64) {
    state.ctx.fpr[register * 2] = value as u32;
    state.ctx.fpr[register * 2 + 1] = (value >> 32) as u32;
}
fn get_single(state: &CpuState, register: usize) -> u32 {
    state.ctx.fpr[register]
}
fn put_single(state: &mut CpuState, register: usize, value: u32) {
    state.ctx.fpr[register] = value;
}

/// The register in the four bits from `four` up and the bit `one`.
fn single_register(i: u32, four: u32, one: u32) -> usize {
    ((i >> four & 15) << 1 | i >> one & 1) as usize
}
fn double_register(i: u32, four: u32, one: u32) -> usize {
    (i >> four & 15 | (i >> one & 1) << 4) as usize
}

/// A CP10/CP11 data-processing instruction. `false` if it is undefined.
pub fn data_processing(state: &mut CpuState, instruction: u32) -> bool {
    let double = instruction & 1 << 8 != 0;
    let flags = if double { double_data(state, instruction) } else { single_data(state, instruction) };
    let Some(flags) = flags else { return false };
    // Only comparisons set these, and always at least one.
    if flags & NZCV != 0 {
        state.ctx.fpscr &= !NZCV;
    }
    state.ctx.fpscr |= flags;
    true
}

/// The registers `[d, n, m]` of each element of a short vector. They wrap around within their bank.
///
/// A destination in the first bank makes it a scalar operation; `m` in the first bank is the same for all elements.
fn elements(mut registers: [usize; 3], fpscr: u32, per_bank: usize) -> impl Iterator<Item = [usize; 3]> {
    let bank = move |register: usize| register & (3 * per_bank);
    let stride = if fpscr & STRIDE == STRIDE { 2 } else { 1 };
    let next = move |register: usize| bank(register) + (register + stride) % per_bank;
    let count = if bank(registers[0]) == 0 { 1 } else { ((fpscr & LENGTH) >> 16) + 1 };
    (0..count).map(move |_| {
        let [d, n, m] = registers;
        registers = [next(d), next(n), if bank(m) == 0 { m } else { next(m) }];
        [d, n, m]
    })
}

macro_rules! data {
    ($name:ident, $format:ident, $register:ident, $get:ident, $put:ident, per_bank: $per_bank:literal, convert: $convert:expr) => {
        /// The flags for the FPSCR, or `None` if the instruction is undefined.
        fn $name(state: &mut CpuState, i: u32) -> Option<u32> {
            use softfloat::$format as float;
            const SIGN: u32 = float::BITS - 1;
            let fpscr = state.ctx.fpscr;
            let registers = [$register(i, 12, 22), $register(i, 16, 7), $register(i, 0, 5)];
            let [d, _, m] = registers;

            // Bits 23, 21 and 20, then bit 6.
            let operation = (i >> 20 & 0b1011, i >> 6 & 1);
            // Bits 16 to 19, then bit 7.
            let extension = (i >> 16 & 15, i >> 7 & 1);

            let is_scalar = operation == (0b1011, 1) && extension.0 >= 4;
            if is_scalar {
                let to_zero = fpscr | ROUND_TO_ZERO;
                let integer = state.ctx.fpr[single_register(i, 0, 5)];
                let (a, b) = ($get(state, d), $get(state, m));
                let (value, flags) = match extension {
                    (4, signal) => {
                        let (nzcv, flags) = float::compare(a, b, signal == 1, fpscr);
                        return Some(nzcv | flags);
                    }
                    (5, signal) => {
                        let (nzcv, flags) = float::compare(a, 0, signal == 1, fpscr);
                        return Some(nzcv | flags);
                    }
                    (7, 1) => return Some($convert(state, i, b)),
                    (8, signed) => {
                        let (value, flags) = if signed == 1 {
                            float::from_i32(integer as i32, fpscr)
                        } else {
                            float::from_u32(integer, fpscr)
                        };
                        $put(state, d, value);
                        return Some(flags);
                    }
                    (12, 0) => float::to_u32(b, fpscr),
                    (12, 1) => float::to_u32(b, to_zero),
                    (13, truncate) => {
                        let (value, flags) = float::to_i32(b, if truncate == 1 { to_zero } else { fpscr });
                        (value as u32, flags)
                    }
                    _ => return None,
                };
                state.ctx.fpr[single_register(i, 12, 22)] = value;
                return Some(flags);
            }

            let mut raised = 0;
            for [d, n, m] in elements(registers, fpscr, $per_bank) {
                let [old, a, b] = [d, n, m].map(|register| $get(state, register));
                let (value, flags) = match operation {
                    (0b0000, 0) => float::multiply_accumulate(old, false, a, b, false, fpscr), // vmla
                    (0b0000, _) => float::multiply_accumulate(old, false, a, b, true, fpscr),  // vmls
                    (0b0001, 0) => float::multiply_accumulate(old, true, a, b, false, fpscr),  // vnmls
                    (0b0001, _) => float::multiply_accumulate(old, true, a, b, true, fpscr),   // vnmla
                    (0b0010, 0) => float::mul(a, b, fpscr),
                    (0b0010, _) => float::negated_mul(a, b, fpscr),
                    (0b0011, 0) => float::add(a, b, fpscr),
                    (0b0011, _) => float::sub(a, b, fpscr),
                    (0b1000, 0) => float::div(a, b, fpscr),
                    (0b1011, 1) => match extension {
                        (0, 0) => (b, 0),
                        (0, _) => (b & !(1 << SIGN), 0),
                        (1, 0) => (b ^ 1 << SIGN, 0),
                        (1, _) => float::sqrt(b, fpscr),
                        _ => return None,
                    },
                    _ => return None,
                };
                $put(state, d, value);
                raised |= flags;
            }
            Some(raised)
        }
    };
}

data!(single_data, single, single_register, get_single, put_single, per_bank: 8, convert: |state: &mut CpuState, i, value| {
    let (value, flags) = single_to_double(value, state.ctx.fpscr);
    put_double(state, double_register(i, 12, 22), value);
    flags
});
data!(double_data, double, double_register, get_double, put_double, per_bank: 4, convert: |state: &mut CpuState, i, value| {
    let (value, flags) = double_to_single(value, state.ctx.fpscr);
    put_single(state, single_register(i, 12, 22), value);
    flags
});

#[cfg(test)]
mod tests;
