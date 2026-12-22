// SPDX-License-Identifier: GPL-3.0-or-later
//! The three float formats of the PICA200, kept as `f32` like in the C++ (`pica_types.h`).

use bytemuck::{Pod, Zeroable};

/// `M` mantissa and `E` exponent bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct Float<const M: u32, const E: u32>(f32);

// Safety: a transparent wrapper of f32; the derive does not take const parameters.
unsafe impl<const M: u32, const E: u32> Zeroable for Float<M, E> {}
unsafe impl<const M: u32, const E: u32> Pod for Float<M, E> {}

pub type F24 = Float<16, 7>;
pub type F20 = Float<12, 7>;
pub type F16 = Float<10, 5>;

impl<const M: u32, const E: u32> Float<M, E> {
    pub const ZERO: Self = Self(0.0);
    pub const ONE: Self = Self(1.0);

    pub const fn new(value: f32) -> Self {
        Self(value)
    }
    pub const fn get(self) -> f32 {
        self.0
    }
    /// The conversion keeps denormals. That the console flushes them is not modelled, as in the C++.
    pub fn from_raw(raw: u32) -> Self {
        let sign = ((raw >> (E + M)) & 1) << 31;
        let exponent = (raw >> M) & ((1 << E) - 1);
        let mantissa = raw & ((1 << M) - 1);
        let bias = 127 - ((1 << (E - 1)) - 1);
        let bits = match (exponent, mantissa) {
            (0, 0) => 0,
            (0, _) => {
                let shift = mantissa.leading_zeros() - (31 - M);
                ((bias + 1 - shift) << 23) | (((mantissa << shift) & ((1 << M) - 1)) << (23 - M))
            }
            (e, _) if e == (1 << E) - 1 => (0xFF << 23) | (mantissa << (23 - M)),
            _ => ((bias + exponent) << 23) | (mantissa << (23 - M)),
        };
        Self(f32::from_bits(sign | bits))
    }
}

impl<const M: u32, const E: u32> std::ops::Mul for Float<M, E> {
    type Output = Self;
    /// Infinity times zero is 0 on the PICA.
    fn mul(self, other: Self) -> Self {
        let result = self.0 * other.0;
        Self(if result.is_nan() && !self.0.is_nan() && !other.0.is_nan() { 0.0 } else { result })
    }
}
macro_rules! operator {
    ($($name:ident $fn:ident $op:tt),*) => {$(
        impl<const M: u32, const E: u32> std::ops::$name for Float<M, E> {
            type Output = Self;
            fn $fn(self, other: Self) -> Self {
                Self(self.0 $op other.0)
            }
        }
    )*};
}
operator!(Add add +, Sub sub -, Div div /);
impl<const M: u32, const E: u32> std::ops::Neg for Float<M, E> {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_like_the_console() {
        assert_eq!(F24::from_raw(0x3F_0000).get(), 1.0);
        assert_eq!(F24::from_raw(0xBF_8000).get(), -1.5);
        assert_eq!(F24::from_raw(0x80_0000).get().to_bits(), 0x8000_0000);
        assert_eq!(F24::from_raw(0x7F_0000).get(), f32::INFINITY);
        // Denormals: every raw half float has an exact value in f32.
        assert_eq!(F16::from_raw(0x0001).get(), 2f32.powi(-24));
        assert_eq!(F16::from_raw(0x03FF).get(), 1023.0 * 2f32.powi(-24));
        assert_eq!(F24::from_raw(0x00_8000).get(), 2f32.powi(-63));
    }
    #[test]
    fn infinity_times_zero_is_zero() {
        assert_eq!((F24::new(f32::INFINITY) * F24::ZERO).get(), 0.0);
        assert!((F24::new(f32::NAN) * F24::ZERO).get().is_nan());
    }
}
