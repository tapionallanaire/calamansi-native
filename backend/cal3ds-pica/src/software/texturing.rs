// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: texture coordinates and the operations of a combiner stage (`sw_texturing.cpp`).

use super::error_once;
use crate::regs::{AlphaModifier, ColorModifier, TevOperation, WrapMode};

/// A coordinate outside of the texture brought into it. [`WrapMode::CLAMP_TO_BORDER`] and coordinates past the end with
/// [`WrapMode::CLAMP_TO_BORDER2`] are the caller's: they give the border colour.
pub(super) fn wrap(mode: WrapMode, value: i32, size: u32) -> i32 {
    // A size of 0 leaves the value, as division by 0 does on ARM.
    let repeat = |size: u32| (value as u32).checked_rem(size).unwrap_or(value as u32);
    match mode {
        // Negative coordinates repeat.
        WrapMode::CLAMP_TO_EDGE2 if value < 0 => repeat(size) as i32,
        WrapMode::CLAMP_TO_EDGE | WrapMode::CLAMP_TO_EDGE2 => value.max(0).min(size as i32 - 1),
        WrapMode::CLAMP_TO_BORDER => value,
        WrapMode::MIRRORED_REPEAT => {
            let value = repeat(2 * size);
            (if value >= size { (2 * size).wrapping_sub(1).wrapping_sub(value) } else { value }) as i32
        }
        // `REPEAT`, its two doubles, and `CLAMP_TO_BORDER2` for negative coordinates.
        _ => repeat(size) as i32,
    }
}

pub(super) fn color_modifier(modifier: ColorModifier, [r, g, b, a]: [u8; 4]) -> [u8; 3] {
    let not = |color: [u8; 3]| color.map(|c| 255 - c);
    match modifier {
        ColorModifier::SOURCE_COLOR => [r, g, b],
        ColorModifier::ONE_MINUS_SOURCE_COLOR => not([r, g, b]),
        ColorModifier::SOURCE_ALPHA => [a; 3],
        ColorModifier::ONE_MINUS_SOURCE_ALPHA => not([a; 3]),
        ColorModifier::SOURCE_RED => [r; 3],
        ColorModifier::ONE_MINUS_SOURCE_RED => not([r; 3]),
        ColorModifier::SOURCE_GREEN => [g; 3],
        ColorModifier::ONE_MINUS_SOURCE_GREEN => not([g; 3]),
        ColorModifier::SOURCE_BLUE => [b; 3],
        ColorModifier::ONE_MINUS_SOURCE_BLUE => not([b; 3]),
        // The C++ ends the program.
        _ => {
            error_once!("Unknown color combiner modifier {}", modifier.0);
            [0; 3]
        }
    }
}
pub(super) fn alpha_modifier(modifier: AlphaModifier, [r, g, b, a]: [u8; 4]) -> u8 {
    match modifier {
        AlphaModifier::SOURCE_ALPHA => a,
        AlphaModifier::ONE_MINUS_SOURCE_ALPHA => 255 - a,
        AlphaModifier::SOURCE_RED => r,
        AlphaModifier::ONE_MINUS_SOURCE_RED => 255 - r,
        AlphaModifier::SOURCE_GREEN => g,
        AlphaModifier::ONE_MINUS_SOURCE_GREEN => 255 - g,
        AlphaModifier::SOURCE_BLUE => b,
        // `ONE_MINUS_SOURCE_BLUE`. The field has no other values.
        _ => 255 - b,
    }
}

pub(super) fn combine_color(op: TevOperation, input: [[u8; 3]; 3]) -> [u8; 3] {
    if matches!(op, TevOperation::DOT3_RGB | TevOperation::DOT3_RGBA) {
        // Not fully accurate. Worst case scenario seems to yield a +/-3 error. Some HW results indicate that the
        // per-component computation can't have a higher precision than 1/256, while dot3_rgb((0x80,g0,b0), (0x7F,g1,b1))
        // and dot3_rgb((0x80,g0,b0), (0x80,g1,b1)) give different results.
        let signed = |c: u8| i32::from(c) * 2 - 255;
        let sum: i32 = (0..3).map(|i| (signed(input[0][i]) * signed(input[1][i]) + 128) / 256).sum();
        return [sum.clamp(0, 255) as u8; 3];
    }
    std::array::from_fn(|i| combine(op, input.map(|color| color[i])))
}
/// The products over the colour channels exist for colours only.
pub(super) fn combine(op: TevOperation, input: [u8; 3]) -> u8 {
    let [a, b, c] = input.map(i32::from);
    let result = match op {
        TevOperation::REPLACE => a,
        TevOperation::MODULATE => a * b / 255,
        TevOperation::ADD => a + b,
        // TODO(bunnei): Verify that the color conversion from (float) 0.5f to (byte) 128 is correct
        TevOperation::ADD_SIGNED => a + b - 128,
        TevOperation::LERP => (a * c + b * (255 - c)) / 255,
        TevOperation::SUBTRACT => a - b,
        TevOperation::MULTIPLY_THEN_ADD => (a * b + 255 * c) / 255,
        TevOperation::ADD_THEN_MULTIPLY => (a + b).min(255) * c / 255,
        _ => {
            error_once!("Unknown combiner operation {}", op.0);
            0
        }
    };
    result.clamp(0, 255) as u8
}
