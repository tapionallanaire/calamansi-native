// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: `Vec2`, `Vec3` and `Vec4` of `common/vector_math.h`, on arrays.
//!
//! Aliases, casts and swizzles of the C++ are indexing, `map` and array literals. The generic functions also take the
//! 24-bit floats of the GPU. Mind that the C++ compares vectors by their bytes: there a NaN equals itself and -0.0
//! differs from 0.0, so compare `map(f32::to_bits)` where that matters.

use std::ops::{Add, Mul, Sub};

fn zip<T: Copy, const N: usize>(a: [T; N], b: [T; N], f: impl Fn(T, T) -> T) -> [T; N] {
    std::array::from_fn(|i| f(a[i], b[i]))
}
#[inline]
pub fn add<T: Copy + Add<Output = T>, const N: usize>(a: [T; N], b: [T; N]) -> [T; N] {
    zip(a, b, |a, b| a + b)
}
#[inline]
pub fn sub<T: Copy + Sub<Output = T>, const N: usize>(a: [T; N], b: [T; N]) -> [T; N] {
    zip(a, b, |a, b| a - b)
}
/// By component.
#[inline]
pub fn mul<T: Copy + Mul<Output = T>, const N: usize>(a: [T; N], b: [T; N]) -> [T; N] {
    zip(a, b, |a, b| a * b)
}
#[inline]
pub fn scale<T: Copy + Mul<Output = T>, const N: usize>(a: [T; N], factor: T) -> [T; N] {
    a.map(|v| v * factor)
}

/// Adds from the first component to the last. `N` must not be 0.
#[inline]
pub fn dot<T: Copy + Mul<Output = T> + Add<Output = T>, const N: usize>(a: [T; N], b: [T; N]) -> T {
    let products = mul(a, b);
    products[1..].iter().fold(products[0], |sum, &v| sum + v)
}
/// `dot` of four floats, added in pairs like the `vaddvq_f32` that the C++ uses on ARM, for the same rounding.
#[inline]
pub fn dot4(a: [f32; 4], b: [f32; 4]) -> f32 {
    let [x, y, z, w] = mul(a, b);
    (x + y) + (z + w)
}
#[inline]
pub fn cross<T: Copy + Mul<Output = T> + Sub<Output = T>>(a: [T; 3], b: [T; 3]) -> [T; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[inline]
pub fn length2<T: Copy + Mul<Output = T> + Add<Output = T>, const N: usize>(a: [T; N]) -> T {
    dot(a, a)
}
#[inline]
pub fn length<const N: usize>(a: [f32; N]) -> f32 {
    length2(a).sqrt()
}
/// NaN for a vector without length.
#[inline]
pub fn normalized<const N: usize>(a: [f32; N]) -> [f32; N] {
    let length = length(a);
    a.map(|v| v / length)
}

/// From `begin` at 0.0 to `end` at 1.0.
#[inline]
pub fn lerp(begin: f32, end: f32, t: f32) -> f32 {
    begin * (1.0 - t) + end * t
}
/// From `begin` at 0 to `end` at `base`.
#[inline]
pub const fn lerp_int(begin: i32, end: i32, t: i32, base: i32) -> i32 {
    (begin * (base - t) + end * t) / base
}
/// `s` goes from `x00` to `x01` and from `x10` to `x11`, `t` from the first pair to the second.
#[inline]
pub fn bilinear(x00: f32, x01: f32, x10: f32, x11: f32, s: f32, t: f32) -> f32 {
    lerp(lerp(x00, x01, s), lerp(x10, x11, s), t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn products() {
        assert_eq!(dot([1, 2, 3], [4, 5, 6]), 32);
        assert_eq!(cross([1, 0, 0], [0, 1, 0]), [0, 0, 1]);
        assert_eq!(cross([1, 2, 3], [4, 5, 6]), [-3, 6, -3]);
        assert_eq!(dot4([1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]), 70.0);
        // 1 is lost when it meets 1e8, so the order of the sums shows.
        assert_eq!(dot4([1e8, -1e8, 1.0, 1.0], [1.0; 4]), 2.0);
        assert_eq!(dot4([1e8, 1.0, -1e8, 1.0], [1.0; 4]), 0.0);
        assert_eq!(dot([1e8f32, 1.0, -1e8, 1.0], [1.0; 4]), 1.0);
        assert_eq!(sub(add([1, 2], [3, 5]), [3, 5]), [1, 2]);
        assert_eq!(scale(mul([1, 2], [3, 5]), 2), [6, 20]);
    }

    #[test]
    fn lengths_and_steps_between() {
        assert_eq!(length([3.0, 4.0]), 5.0);
        assert_eq!(normalized([0.0, 0.0, 2.0]), [0.0, 0.0, 1.0]);
        assert!(normalized([0.0; 3])[0].is_nan());
        assert_eq!(lerp(2.0, 4.0, 0.25), 2.5);
        assert_eq!(lerp_int(10, 20, 3, 4), 17);
        assert_eq!(bilinear(0.0, 1.0, 10.0, 11.0, 0.5, 0.25), 3.0);
    }
}
