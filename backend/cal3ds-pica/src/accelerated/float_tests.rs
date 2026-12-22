// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of `tests/video_core/pica_types.cpp`, and every value of each format against its definition.

use crate::float::Float;

fn check<const M: u32, const E: u32>(cases: &[(u32, u32)]) {
    for &(raw, bits) in cases {
        assert_eq!(Float::<M, E>::from_raw(raw).get().to_bits(), bits, "{raw:#x}");
    }
}
/// Sign, mantissa and exponent as numbers, without looking at the bits of an `f32`.
fn check_all<const M: u32, const E: u32>() {
    let bias = (1 << (E - 1)) - 1;
    for raw in 0..1u32 << (M + E + 1) {
        let mantissa = f64::from(raw % (1 << M)) / f64::from(1 << M);
        let exponent = (raw >> M) as i32 % (1 << E);
        let size = match exponent {
            0 => mantissa * 2f64.powi(1 - bias),
            _ if exponent != (1 << E) - 1 => (1.0 + mantissa) * 2f64.powi(exponent - bias),
            _ if mantissa == 0.0 => f64::INFINITY,
            _ => f64::NAN,
        };
        let expected = if raw >> (M + E) == 0 { size } else { -size };
        let value = f64::from(Float::<M, E>::from_raw(raw).get());
        assert!(value == expected || value.is_nan() && expected.is_nan(), "{raw:#x}: {value} is not {expected}");
        assert_eq!(value.is_sign_negative(), raw >> (M + E) != 0, "{raw:#x}");
    }
}

#[test]
fn float24() {
    check::<16, 7>(&[
        (0x3F0000, 0x3F80_0000),
        (0xBF0000, 0xBF80_0000),
        (0x3E0000, 0x3F00_0000),
        (0xBE0000, 0xBF00_0000),
        (0x3D0000, 0x3E80_0000),
        (0xBD0000, 0xBE80_0000),
        (0x408000, 0x4040_0000),
        (0x010000, 0x2080_0000),
        (0x7EFFFF, 0x5F7F_FF80),
        (0x800000, 0x8000_0000),
        (0x7F0000, 0x7F80_0000),
        (0xFF0000, 0xFF80_0000),
        (0x000001, 0x1880_0000),
        (0x00FFFF, 0x207F_FF00),
        (0x7F8000, 0x7FC0_0000),
        (0xFF8000, 0xFFC0_0000),
    ]);
    check_all::<16, 7>();
}
#[test]
fn float20() {
    check::<12, 7>(&[
        (0x03F000, 0x3F80_0000),
        (0x0BF000, 0xBF80_0000),
        (0x03E000, 0x3F00_0000),
        (0x0BE000, 0xBF00_0000),
        (0x03D000, 0x3E80_0000),
        (0x0BD000, 0xBE80_0000),
        (0x040800, 0x4040_0000),
        (0x001000, 0x2080_0000),
        (0x07EFFF, 0x5F7F_F800),
        (0x000000, 0x0000_0000),
        (0x080000, 0x8000_0000),
        (0x07F000, 0x7F80_0000),
        (0x0FF000, 0xFF80_0000),
        (0x000001, 0x1A80_0000),
        (0x000FFF, 0x207F_F000),
        (0x07F800, 0x7FC0_0000),
        (0x0FFFFF, 0xFFFF_F800),
    ]);
    check_all::<12, 7>();
}
#[test]
fn float16() {
    check::<10, 5>(&[
        (0x003C00, 0x3F80_0000),
        (0x00BC00, 0xBF80_0000),
        (0x003800, 0x3F00_0000),
        (0x00B800, 0xBF00_0000),
        (0x003400, 0x3E80_0000),
        (0x00B400, 0xBE80_0000),
        (0x004200, 0x4040_0000),
        (0x000400, 0x3880_0000),
        (0x007BFF, 0x477F_E000),
        (0x000000, 0x0000_0000),
        (0x008000, 0x8000_0000),
        (0x007C00, 0x7F80_0000),
        (0x00FC00, 0xFF80_0000),
        (0x000001, 0x3380_0000),
        (0x0003FF, 0x387F_C000),
        (0x007E00, 0x7FC0_0000),
        (0x00FFFF, 0xFFFF_E000),
    ]);
    check_all::<10, 5>();
}
