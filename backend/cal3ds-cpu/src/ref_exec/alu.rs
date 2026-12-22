// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-exec`: arithmetic without state (`armsupp.cpp` and the shifter of `arm_dyncom_interpreter.cpp`).

use crate::ref_decode::Shift;

/// The barrel shifter: result and carry. By 0 both stay as they are, except for [`Shift::Rrx`], which ignores the amount.
pub fn shift(kind: Shift, value: u32, amount: u32, carry: bool) -> (u32, bool) {
    // In 64 bits an amount of 32 needs no case of its own, and more than that is all the same.
    let wide = u64::from(value);
    match kind {
        Shift::Rrx => (u32::from(carry) << 31 | value >> 1, value & 1 != 0),
        _ if amount == 0 => (value, carry),
        Shift::Lsl => {
            let shifted = wide << amount.min(33);
            (shifted as u32, shifted >> 32 & 1 != 0)
        }
        Shift::Lsr => {
            let shifted = wide << 32 >> amount.min(33);
            ((shifted >> 32) as u32, shifted >> 31 & 1 != 0)
        }
        Shift::Asr => {
            let shifted = (wide << 32) as i64 >> amount.min(32);
            ((shifted >> 32) as u32, shifted >> 31 & 1 != 0)
        }
        Shift::Ror => {
            let rotated = value.rotate_right(amount);
            (rotated, rotated >> 31 != 0)
        }
    }
}

/// Sum, carry and overflow. A subtraction is the sum with the complement and a carry.
pub fn add_with_carry(a: u32, b: u32, carry: bool) -> (u32, bool, bool) {
    let unsigned = u64::from(a) + u64::from(b) + u64::from(carry);
    let result = unsigned as u32;
    (result, unsigned >> 32 != 0, ((a ^ result) & (b ^ result)) >> 31 != 0)
}

/// The signed high (`true`) or low halfword.
pub fn half(value: u32, high: bool) -> i32 {
    i32::from((if high { value >> 16 } else { value }) as i16)
}

/// Clamps to `-(1 << bits)..1 << bits`, or to `0..1 << bits`. `true` if that changed the value.
pub fn saturate(value: i32, bits: u32, signed: bool) -> (u32, bool) {
    let end = 1i64 << bits;
    let clamped = i64::from(value).clamp(if signed { -end } else { 0 }, end - 1);
    (clamped as u32, clamped != i64::from(value))
}

/// `saturate` for both halfwords.
pub fn saturate_halves(value: u32, bits: u32, signed: bool) -> (u32, bool) {
    let (low, low_saturated) = saturate(half(value, false), bits, signed);
    let (high, high_saturated) = saturate(half(value, true), bits, signed);
    (low & 0xFFFF | high << 16, low_saturated || high_saturated)
}

/// The parallel additions and subtractions: the result, and the GE bits (0 to 3) if the family sets them.
///
/// `family` is what bits 20 to 22 of the instruction say: 1 plain, 2 saturating, 3 halving, and the same unsigned from 5.
/// `operation` is bits 5 to 7: `add16`, `addsubx`, `subaddx`, `sub16`, `add8`, and 7 for `sub8`.
pub fn parallel(n: u32, m: u32, family: u32, operation: u32) -> (u32, Option<u32>) {
    let width = if operation < 4 { 16 } else { 8 };
    let crossed = matches!(operation, 1 | 2);
    let m = if crossed { m.rotate_right(16) } else { m };
    let signed = family < 4;
    let (mask, end) = ((1i32 << width) - 1, 1i32 << width);
    let lane = |value: u32, at: u32| {
        let top = value << (32 - width - at);
        if signed { top as i32 >> (32 - width) } else { (top >> (32 - width)) as i32 }
    };

    let (mut result, mut greater) = (0, 0);
    for at in (0..32).step_by(width as usize) {
        let subtract = match operation {
            1 => at == 0,
            2 => at != 0,
            _ => operation & 3 == 3,
        };
        let (a, b) = (lane(n, at), lane(m, at));
        let full = if subtract { a - b } else { a + b };
        // For an unsigned sum it is the carry.
        if full >= if signed || subtract { 0 } else { end } {
            greater |= ((1 << (width / 8)) - 1) << (at / 8);
        }
        let value = match family {
            2 => full.clamp(-end / 2, end / 2 - 1),
            6 => full.clamp(0, end - 1),
            3 | 7 => full >> 1,
            _ => full,
        };
        result |= ((value & mask) as u32) << at;
    }
    (result, matches!(family, 1 | 5).then_some(greater))
}

/// Sum of the absolute differences of the four bytes.
pub fn absolute_differences(a: u32, b: u32) -> u32 {
    a.to_le_bytes().into_iter().zip(b.to_le_bytes()).map(|(a, b)| u32::from(a.abs_diff(b))).sum()
}
