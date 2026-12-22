// SPDX-License-Identifier: GPL-3.0-or-later
//! NZCV, conditions and the barrel shifter. The Thumb handlers use these too.

use crate::fast_decode::Shift;

pub const NZCV: u32 = 0xF000_0000;
pub const CARRY: u32 = 1 << 29;
pub const OVERFLOW: u32 = 1 << 28;
const ZERO: u32 = 1 << 30;
const NEGATIVE: u32 = 1 << 31;

/// For each condition a bit for each value of NZCV.
static CONDITIONS: [u16; 16] = {
    let mut table = [0; 16];
    let mut i = 0;
    while i < 256 {
        let (condition, flags) = (i >> 4, i & 15);
        let (n, z, c, v) = (flags & 8 != 0, flags & 4 != 0, flags & 2 != 0, flags & 1 != 0);
        let holds = match condition >> 1 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            6 => !z && n == v,
            _ => true,
        };
        // The odd ones are the opposites, but there is no "never".
        if holds != (condition & 1 != 0) || condition == 15 {
            table[condition] |= 1 << flags;
        }
        i += 1;
    }
    table
};

#[inline(always)]
pub fn passes(condition: u8, nzcv: u32) -> bool {
    CONDITIONS[usize::from(condition & 15)] >> (nzcv >> 28) & 1 != 0
}

/// N and Z of a result.
#[inline(always)]
pub fn nz(result: u32) -> u32 {
    result & NEGATIVE | if result == 0 { ZERO } else { 0 }
}

/// Result and NZCV. `a - b` is `a + !b + 1`, so carry is "no borrow" there.
#[inline(always)]
pub fn add_with_carry(a: u32, b: u32, carry: bool) -> (u32, u32) {
    let sum = u64::from(a) + u64::from(b) + u64::from(carry);
    let result = sum as u32;
    let overflow = ((a ^ result) & (b ^ result)) >> 3 & OVERFLOW;
    (result, nz(result) | (sum >> 3) as u32 & CARRY | overflow)
}

/// `a - b` and NZCV.
#[inline(always)]
pub fn subtract(a: u32, b: u32) -> (u32, u32) {
    add_with_carry(a, !b, true)
}

/// Shifts by the low byte of a register, and gives the last bit that went out. By 0 it keeps the carry.
#[inline(always)]
pub fn shift(value: u32, kind: Shift, amount: u32, carry: bool) -> (u32, bool) {
    if amount == 0 {
        return (value, carry);
    }
    match kind {
        Shift::Lsl => (value.checked_shl(amount).unwrap_or(0), amount <= 32 && value >> (32 - amount) & 1 != 0),
        Shift::Lsr => (value.checked_shr(amount).unwrap_or(0), amount <= 32 && value >> (amount - 1) & 1 != 0),
        Shift::Asr => ((value as i32 >> amount.min(31)) as u32, value >> (amount - 1).min(31) & 1 != 0),
        Shift::Ror => (value.rotate_right(amount & 31), value >> ((amount - 1) & 31) & 1 != 0),
    }
}

/// The same for an amount in the instruction, where 0 stands for 32, or for `rrx`.
#[inline(always)]
pub(super) fn shift_by_immediate(value: u32, kind: Shift, amount: u8, carry: bool) -> (u32, bool) {
    match (kind, amount) {
        (Shift::Lsr | Shift::Asr, 0) => shift(value, kind, 32, carry),
        (Shift::Ror, 0) => (u32::from(carry) << 31 | value >> 1, value & 1 != 0),
        _ => shift(value, kind, amount.into(), carry),
    }
}
