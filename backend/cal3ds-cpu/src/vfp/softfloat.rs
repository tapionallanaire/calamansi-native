// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-vfp-softfloat`: the arithmetic, on integers alone (`vfpsingle.cpp`, `vfpdouble.cpp`, `vfp_helper.h`).
//!
//! The C++ comes from the VFP support code of the Linux kernel (Copyright 2004 ARM Limited, written by Deep Blue Solutions
//! Limited), which derives in part from John R. Hauser's SoftFloat 2.
//!
//! Results and flags are those of the C++, with two exceptions: [`single::multiply_accumulate`], and the square root of a
//! double. The C++ estimates that root, and in the directed modes about one in a million is a unit too high.
//!
//! What else the C++ does differently from the processor is kept, and marked "C++" where it is done:
//!
//! - Comparisons do not flush denormals.
//! - 0.5 becomes the integer 1 when rounding to nearest, not the even 0.
//! - Converting between the formats neither quiets a signalling NaN nor uses the default NaN.
//! - A product is negated before it is rounded (`vnmul`), which matters for the directed modes.
//! - A denormal operand raises IDC in conversions to integers without flush-to-zero too.
//! - A flushed operand does not raise IDC where the square root is exact, or where the quotient is invalid.

use super::FpResult;
use super::fpscr::*;

/// Shifts right; the lowest bit of the result is set if any bit was lost, so that rounding still sees it.
fn shift_right_jamming(value: u64, shift: u32) -> u64 {
    match value.checked_shr(shift) {
        Some(shifted) => shifted | u64::from(shifted << shift != value),
        None => u64::from(value != 0),
    }
}

/// `$uint` holds a number, and its significand while it is unpacked. `$wide` holds a product of two significands.
macro_rules! format {
    ($name:ident, $uint:ty, $wide:ty, mantissa: $mantissa:literal, exponent: $exponent:literal) => {
        pub mod $name {
            use super::*;

            pub const BITS: u32 = <$uint>::BITS;
            const SIGN: $uint = 1 << (BITS - 1);
            const MANTISSA: $uint = (1 << $mantissa) - 1;
            /// The exponent of infinities and NaNs.
            const SPECIAL: i32 = (1 << $exponent) - 1;
            const BIAS: i32 = SPECIAL / 2;
            /// Bits below the mantissa in an unpacked significand.
            const LOW_BITS: u32 = BITS - $mantissa - 2;
            const QUIET: $uint = 1 << (BITS - 3);
            const DEFAULT_NAN: $uint = ((SPECIAL as $uint) << $mantissa) | QUIET >> LOW_BITS;

            /// The value is `significand` / 2^(BITS - 2) * 2^(`exponent` - BIAS): the leading 1 is the second highest bit.
            #[derive(Clone, Copy)]
            pub(super) struct Unpacked {
                pub sign: bool,
                pub exponent: i32,
                pub significand: $uint,
            }

            impl Unpacked {
                /// Denormals are normalised, or with flush-to-zero replaced by +0: VFPv2 drops the sign.
                pub fn new(value: $uint, fpscr: u32) -> (Self, u32) {
                    let sign = value & SIGN != 0;
                    let exponent = (value >> $mantissa) as i32 & SPECIAL;
                    let significand = (value & MANTISSA) << LOW_BITS;
                    if exponent == 0 && significand != 0 {
                        if fpscr & FLUSH_TO_ZERO != 0 {
                            return (Self { sign: false, exponent: 0, significand: 0 }, IDC);
                        }
                        let shift = significand.leading_zeros() - 1;
                        return (Self { sign, exponent: 1 - shift as i32, significand: significand << shift }, 0);
                    }
                    let leading = if exponent == 0 || exponent == SPECIAL { 0 } else { 1 << (BITS - 2) };
                    (Self { sign, exponent, significand: significand | leading }, 0)
                }
                pub fn is_nan(&self) -> bool {
                    self.exponent == SPECIAL && self.significand != 0
                }
                pub fn is_signalling(&self) -> bool {
                    self.is_nan() && self.significand & QUIET == 0
                }
                pub fn is_infinite(&self) -> bool {
                    self.exponent == SPECIAL && self.significand == 0
                }
                fn is_zero(&self) -> bool {
                    self.significand == 0 && self.exponent != SPECIAL
                }
                fn negated_if(self, negate: bool) -> Self {
                    Self { sign: self.sign ^ negate, ..self }
                }
                pub fn pack(&self) -> $uint {
                    pack(self.sign, self.exponent, self.significand)
                }
            }

            /// The leading 1 adds one to the exponent, so `round` passes one that is lower by 1.
            fn pack(sign: bool, exponent: i32, significand: $uint) -> $uint {
                (if sign { SIGN } else { 0 }) + ((exponent as $uint) << $mantissa) + (significand >> LOW_BITS)
            }

            /// Normalises, rounds and packs a finite number. The highest bit of `significand` may be set, and its lowest one
            /// may stand for bits that were lost.
            pub(super) fn round(
                sign: bool,
                exponent: i32,
                significand: $uint,
                fpscr: u32,
                mut flags: u32,
            ) -> FpResult<$uint> {
                /// From here on there is one more bit below the mantissa.
                const LOST: $uint = (1 << (LOW_BITS + 1)) - 1;
                const HALF: $uint = 1 << LOW_BITS;

                if significand == 0 {
                    return (pack(sign, 0, 0), flags);
                }
                let shift = significand.leading_zeros();
                let (mut exponent, mut significand) = (exponent - shift as i32, significand << shift);

                let mut underflow = exponent < 0;
                if underflow {
                    if fpscr & FLUSH_TO_ZERO != 0 {
                        return (0, flags | UFC);
                    }
                    significand = shift_right_jamming(significand.into(), exponent.unsigned_abs()) as $uint;
                    exponent = 0;
                    underflow = significand & LOST != 0;
                }

                let mut increment = match fpscr & ROUNDING {
                    ROUND_NEAREST if significand & (LOST + 1) == 0 => HALF - 1,
                    ROUND_NEAREST => HALF,
                    ROUND_PLUS_INFINITY if !sign => LOST,
                    ROUND_MINUS_INFINITY if sign => LOST,
                    _ => 0,
                };
                if significand.checked_add(increment).is_none() {
                    exponent += 1;
                    significand = significand >> 1 | significand & 1;
                    increment >>= 1;
                }
                if significand & LOST != 0 {
                    flags |= IXC;
                }
                significand += increment;

                if exponent >= SPECIAL - 1 {
                    let largest = pack(sign, SPECIAL, 0) - 1;
                    return (if increment == 0 { largest } else { pack(sign, SPECIAL, 0) }, flags | OFC | IXC);
                }
                if significand >> (LOW_BITS + 1) == 0 {
                    exponent = 0;
                }
                if underflow && exponent == 0 && significand <= SIGN {
                    flags |= UFC;
                }
                (pack(sign, exponent, significand >> 1), flags)
            }

            /// One of the two is a NaN. The first signalling one is the result, or the first quiet one if none is.
            fn propagate_nan(n: Unpacked, m: Unpacked, fpscr: u32) -> FpResult<$uint> {
                let flags = if n.is_signalling() || m.is_signalling() { IOC } else { 0 };
                if fpscr & DEFAULT_NAN_MODE != 0 {
                    return (DEFAULT_NAN, flags);
                }
                let nan = if n.is_signalling() || (!m.is_signalling() && n.is_nan()) { n } else { m };
                (nan.pack() | QUIET >> LOW_BITS, flags)
            }

            fn add_unpacked(mut n: Unpacked, mut m: Unpacked, fpscr: u32, flags: u32) -> FpResult<$uint> {
                // Equal exponents are not exchanged, or the wrong NaN would win.
                if n.exponent < m.exponent {
                    (n, m) = (m, n);
                }
                if n.exponent == SPECIAL {
                    let (value, raised) = if n.is_nan() || m.is_nan() {
                        propagate_nan(n, m, fpscr)
                    } else if m.is_infinite() && n.sign != m.sign {
                        (DEFAULT_NAN, IOC)
                    } else {
                        (n.pack(), 0)
                    };
                    return (value, flags | raised);
                }
                let aligned = shift_right_jamming(m.significand.into(), n.exponent.abs_diff(m.exponent)) as $uint;
                let (sign, significand) = if n.sign == m.sign {
                    (n.sign, n.significand + aligned)
                } else if n.significand == aligned {
                    (fpscr & ROUNDING == ROUND_MINUS_INFINITY, 0)
                } else {
                    (n.sign ^ (n.significand < aligned), n.significand.abs_diff(aligned))
                };
                round(sign, n.exponent, significand, fpscr, flags)
            }

            /// `±a + ±b`. A sign is changed after the operand was flushed, and also that of a NaN.
            pub fn add_signed(a: $uint, negate_a: bool, b: $uint, negate_b: bool, fpscr: u32) -> FpResult<$uint> {
                let (n, n_flags) = Unpacked::new(a, fpscr);
                let (m, m_flags) = Unpacked::new(b, fpscr);
                add_unpacked(n.negated_if(negate_a), m.negated_if(negate_b), fpscr, n_flags | m_flags)
            }
            pub fn add(a: $uint, b: $uint, fpscr: u32) -> FpResult<$uint> {
                add_signed(a, false, b, false, fpscr)
            }
            pub fn sub(a: $uint, b: $uint, fpscr: u32) -> FpResult<$uint> {
                // C++: the quiet NaN without a payload keeps its sign, but only in single precision.
                add_signed(a, false, b, BITS == 64 || b != DEFAULT_NAN, fpscr)
            }

            pub fn mul(a: $uint, b: $uint, fpscr: u32) -> FpResult<$uint> {
                mul_signed(a, b, false, fpscr)
            }
            /// `-(a * b)`
            pub fn negated_mul(a: $uint, b: $uint, fpscr: u32) -> FpResult<$uint> {
                mul_signed(a, b, true, fpscr)
            }
            fn mul_signed(a: $uint, b: $uint, negate: bool, fpscr: u32) -> FpResult<$uint> {
                let (mut n, n_flags) = Unpacked::new(a, fpscr);
                let (mut m, m_flags) = Unpacked::new(b, fpscr);
                let flags = n_flags | m_flags;
                if n.exponent < m.exponent {
                    (n, m) = (m, n);
                }
                let sign = n.sign ^ m.sign ^ negate;
                if n.exponent == SPECIAL {
                    let (value, raised) = if n.is_nan() || m.is_nan() {
                        propagate_nan(n, m, fpscr)
                    } else if m.is_zero() {
                        (DEFAULT_NAN, IOC)
                    } else {
                        return (pack(sign, SPECIAL, 0), flags);
                    };
                    return (value ^ if negate { SIGN } else { 0 }, flags | raised);
                }
                if m.is_zero() {
                    return (pack(sign, 0, 0), flags);
                }
                let product = <$wide>::from(n.significand) * <$wide>::from(m.significand);
                // C++: negated before rounding.
                let significand = (product >> BITS) as $uint | (product as $uint != 0) as $uint;
                // One place for each operand, because the product of the leading ones is two places lower.
                round(sign, n.exponent + m.exponent - BIAS + 2, significand, fpscr, flags)
            }

            /// `±d + ±(a * b)`, where the product is rounded before it is added, as in the processor and the recompiler.
            ///
            /// This is not what the C++ does. It adds the exact product, and takes one of about 2^(BIAS - 1) to 2^(BIAS + 1),
            /// whose exponent happens to be that of the NaNs, for a NaN.
            pub fn multiply_accumulate(
                d: $uint,
                negate_d: bool,
                a: $uint,
                b: $uint,
                negate_product: bool,
                fpscr: u32,
            ) -> FpResult<$uint> {
                let (product, product_flags) = mul(a, b, fpscr);
                let (value, flags) = add_signed(d, negate_d, product, negate_product, fpscr);
                (value, product_flags | flags)
            }

            pub fn div(a: $uint, b: $uint, fpscr: u32) -> FpResult<$uint> {
                let (n, n_flags) = Unpacked::new(a, fpscr);
                let (m, m_flags) = Unpacked::new(b, fpscr);
                let flags = n_flags | m_flags;
                let sign = n.sign ^ m.sign;
                if n.is_nan() || m.is_nan() {
                    let (value, raised) = propagate_nan(n, m, fpscr);
                    return (value, flags | raised);
                }
                if (n.is_infinite() && m.is_infinite()) || (n.is_zero() && m.is_zero()) {
                    return (DEFAULT_NAN, IOC); // C++: without IDC.
                }
                if n.is_infinite() {
                    return (pack(sign, SPECIAL, 0), flags);
                }
                if m.is_zero() {
                    return (pack(sign, SPECIAL, 0), flags | DZC);
                }
                if m.is_infinite() || n.is_zero() {
                    return (pack(sign, 0, 0), flags);
                }
                // The C++ estimates the quotient. It rounds the same.
                let dividend = <$wide>::from(n.significand) << (BITS - 1);
                let divisor = <$wide>::from(m.significand);
                let quotient = (dividend / divisor) as $uint | (dividend % divisor != 0) as $uint;
                round(sign, n.exponent - m.exponent + BIAS - 1, quotient, fpscr, flags)
            }

            pub fn sqrt(a: $uint, fpscr: u32) -> FpResult<$uint> {
                let (m, _) = Unpacked::new(a, fpscr); // C++: without IDC.
                if m.is_nan() {
                    return propagate_nan(m, m, fpscr);
                }
                if m.is_zero() {
                    return (m.pack(), 0);
                }
                if m.sign {
                    return (DEFAULT_NAN, IOC);
                }
                if m.is_infinite() {
                    return (m.pack(), 0);
                }
                let exponent = m.exponent - BIAS;
                let square = <$wide>::from(m.significand) << (BITS - 2 + (exponent as u32 & 1));
                let root = square.isqrt();
                let significand = root as $uint | (root * root != square) as $uint;
                round(false, (exponent >> 1) + BIAS, significand, fpscr, 0)
            }

            /// Compares `a` with `b`. The value is the new NZCV bits of FPSCR.
            pub fn compare(a: $uint, b: $uint, signal_nan: bool, _fpscr: u32) -> FpResult<u32> {
                // C++: without looking at flush-to-zero.
                let [n, m] = [a, b].map(|value| Unpacked::new(value, 0).0);
                if n.is_nan() || m.is_nan() {
                    let signal = signal_nan || n.is_signalling() || m.is_signalling();
                    return (C | V, if signal { IOC } else { 0 });
                }
                // As integers, magnitudes are in the order of the numbers.
                let key = |value: $uint| {
                    let magnitude = (value & !SIGN) as i64;
                    if value & SIGN != 0 { -magnitude } else { magnitude }
                };
                let nzcv = match key(a).cmp(&key(b)) {
                    std::cmp::Ordering::Less => N,
                    std::cmp::Ordering::Equal => Z | C,
                    std::cmp::Ordering::Greater => C,
                };
                (nzcv, 0)
            }

            pub fn from_u32(value: u32, fpscr: u32) -> FpResult<$uint> {
                round(false, BIAS + BITS as i32 - 2, value.into(), fpscr, 0)
            }
            pub fn from_i32(value: i32, fpscr: u32) -> FpResult<$uint> {
                round(value < 0, BIAS + BITS as i32 - 2, value.unsigned_abs().into(), fpscr, 0)
            }

            /// In the rounding mode of `fpscr`. Values out of range, and negative ones, saturate and raise IOC.
            pub fn to_u32(a: $uint, fpscr: u32) -> FpResult<u32> {
                let (mut m, flags) = unpack_for_integer(a, fpscr);
                m.sign |= m.is_nan(); // A NaN becomes 0.
                let exponent = m.exponent - BIAS;
                if exponent >= 32 {
                    return (if m.sign { 0 } else { u32::MAX }, flags | IOC);
                }
                let (integer, rounded_up, inexact) = m.to_integer(fpscr);
                let (value, overflow) = integer.overflowing_add(rounded_up.into());
                if m.sign && (value != 0 || overflow) {
                    return (0, flags | IOC);
                }
                let raised = if overflow { IOC } else { 0 } | if inexact { IXC } else { 0 };
                (if overflow { u32::MAX } else { value }, flags | raised)
            }
            /// As [`to_u32`]. A NaN becomes 0.
            pub fn to_i32(a: $uint, fpscr: u32) -> FpResult<i32> {
                let (m, flags) = unpack_for_integer(a, fpscr);
                if m.is_nan() {
                    return (0, flags | IOC);
                }
                let limit = if m.sign { i32::MIN } else { i32::MAX };
                // C++: -2^31 raises IOC, although it fits.
                if m.exponent - BIAS >= 31 {
                    return (limit, flags | IOC);
                }
                let (integer, rounded_up, inexact) = m.to_integer(fpscr);
                let magnitude = integer + u32::from(rounded_up);
                if magnitude > limit.unsigned_abs() {
                    return (limit, flags | IOC);
                }
                let value = if m.sign { magnitude.wrapping_neg() } else { magnitude } as i32;
                (value, flags | if inexact { IXC } else { 0 })
            }

            fn unpack_for_integer(a: $uint, fpscr: u32) -> (Unpacked, u32) {
                let denormal = a & !SIGN != 0 && a & !SIGN <= MANTISSA;
                // C++: IDC also if it is not flushed.
                (Unpacked::new(a, fpscr).0, if denormal { IDC } else { 0 })
            }
            impl Unpacked {
                /// The magnitude of a number below 2^32: the integer part, whether 1 has to be added to round it, and whether
                /// there was a fraction.
                fn to_integer(self, fpscr: u32) -> (u32, bool, bool) {
                    let exponent = self.exponent - BIAS;
                    // The leading 1 is the highest bit.
                    let significand = u64::from(self.significand) << (65 - BITS);
                    let (integer, fraction) = if exponent >= 0 {
                        ((significand >> (63 - exponent)) as u32, significand << (exponent + 1))
                    } else {
                        (0, shift_right_jamming(significand, exponent.abs_diff(-1)))
                    };
                    let up = match fpscr & ROUNDING {
                        // C++: a half alone is rounded up.
                        ROUND_NEAREST if integer & 1 == 1 || exponent < 0 => fraction >= 1 << 63,
                        ROUND_NEAREST => fraction > 1 << 63,
                        ROUND_PLUS_INFINITY => fraction != 0 && !self.sign,
                        ROUND_MINUS_INFINITY => fraction != 0 && self.sign,
                        _ => false,
                    };
                    (integer, up, fraction != 0)
                }
            }
        }
    };
}

format!(single, u32, u64, mantissa: 23, exponent: 8);
format!(double, u64, u128, mantissa: 52, exponent: 11);

pub fn single_to_double(a: u32, fpscr: u32) -> FpResult<u64> {
    let (m, mut flags) = single::Unpacked::new(a, fpscr);
    let significand = u64::from(m.significand) << 32;
    if m.is_nan() || m.is_infinite() {
        // C++: a signalling NaN stays one.
        flags |= if m.is_signalling() { IOC } else { 0 };
        return (double::Unpacked { sign: m.sign, exponent: 2047, significand }.pack(), flags);
    }
    double::round(m.sign, m.exponent + 1023 - 127, significand, fpscr, flags)
}

pub fn double_to_single(a: u64, fpscr: u32) -> FpResult<u32> {
    let (m, mut flags) = double::Unpacked::new(a, fpscr);
    let significand = (m.significand >> 32) as u32 | u32::from(m.significand as u32 != 0);
    if m.is_nan() || m.is_infinite() {
        // C++: a signalling NaN stays one, or becomes infinity if only the low bits of its payload were set.
        flags |= if m.is_signalling() { IOC } else { 0 };
        return (single::Unpacked { sign: m.sign, exponent: 255, significand }.pack(), flags);
    }
    single::round(m.sign, m.exponent + 127 - 1023, significand, fpscr, flags)
}
