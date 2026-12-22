// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: Colour conversions between console formats and RGBA8 (`common/color.h`).
//!
//! Arrays of bytes are in the order of memory, so a console's RGBA8 pixel starts with its alpha.

pub const fn expand_1(value: u8) -> u8 {
    value * 255
}
pub const fn expand_4(value: u8) -> u8 {
    value << 4 | value
}
pub const fn expand_5(value: u8) -> u8 {
    value << 3 | value >> 2
}
pub const fn expand_6(value: u8) -> u8 {
    value << 2 | value >> 4
}

/// Bits from `shift` on, as wide as a component.
const fn bits(pixel: u16, shift: u32, width: u32) -> u8 {
    (pixel >> shift) as u8 & ((1 << width) - 1)
}
/// The upper bits of a component, moved to their place in a pixel.
const fn place(value: u8, shift: u32, width: u32) -> u16 {
    ((value >> (8 - width)) as u16) << shift
}
const fn average([r, g, b, _]: [u8; 4]) -> u8 {
    ((r as u32 + g as u32 + b as u32) / 3) as u8
}

pub const fn decode_rgba8([a, b, g, r]: [u8; 4]) -> [u8; 4] {
    [r, g, b, a]
}
pub const fn decode_rgb8([b, g, r]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}
pub const fn decode_rg8([g, r]: [u8; 2]) -> [u8; 4] {
    [r, g, 0, 255]
}
pub const fn decode_rgb5a1(pixel: u16) -> [u8; 4] {
    [
        expand_5(bits(pixel, 11, 5)),
        expand_5(bits(pixel, 6, 5)),
        expand_5(bits(pixel, 1, 5)),
        expand_1(bits(pixel, 0, 1)),
    ]
}
pub const fn decode_rgb565(pixel: u16) -> [u8; 4] {
    [expand_5(bits(pixel, 11, 5)), expand_6(bits(pixel, 5, 6)), expand_5(bits(pixel, 0, 5)), 255]
}
pub const fn decode_rgba4(pixel: u16) -> [u8; 4] {
    [
        expand_4(bits(pixel, 12, 4)),
        expand_4(bits(pixel, 8, 4)),
        expand_4(bits(pixel, 4, 4)),
        expand_4(bits(pixel, 0, 4)),
    ]
}
pub const fn decode_ia8([a, i]: [u8; 2]) -> [u8; 4] {
    [i, i, i, a]
}
pub const fn decode_i8(i: u8) -> [u8; 4] {
    [i, i, i, 255]
}
pub const fn decode_a8(a: u8) -> [u8; 4] {
    [0, 0, 0, a]
}
pub const fn decode_ia4(pixel: u8) -> [u8; 4] {
    let i = expand_4(pixel >> 4);
    [i, i, i, expand_4(pixel & 0xF)]
}
pub const fn decode_d16(bytes: [u8; 2]) -> u32 {
    u16::from_le_bytes(bytes) as u32
}
pub const fn decode_d24([low, mid, high]: [u8; 3]) -> u32 {
    u32::from_le_bytes([low, mid, high, 0])
}
/// Depth and stencil.
pub const fn decode_d24s8([low, mid, high, stencil]: [u8; 4]) -> (u32, u8) {
    (decode_d24([low, mid, high]), stencil)
}

pub const fn encode_rgba8([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    [a, b, g, r]
}
pub const fn encode_rgb8([r, g, b, _]: [u8; 4]) -> [u8; 3] {
    [b, g, r]
}
pub const fn encode_rg8([r, g, ..]: [u8; 4]) -> [u8; 2] {
    [g, r]
}
pub const fn encode_rgb5a1([r, g, b, a]: [u8; 4]) -> u16 {
    place(r, 11, 5) | place(g, 6, 5) | place(b, 1, 5) | place(a, 0, 1)
}
pub const fn encode_rgb565([r, g, b, _]: [u8; 4]) -> u16 {
    place(r, 11, 5) | place(g, 5, 6) | place(b, 0, 5)
}
pub const fn encode_rgba4([r, g, b, a]: [u8; 4]) -> u16 {
    place(r, 12, 4) | place(g, 8, 4) | place(b, 4, 4) | place(a, 0, 4)
}
pub const fn encode_ia8(rgba: [u8; 4]) -> [u8; 2] {
    [rgba[3], average(rgba)]
}
pub const fn encode_i8(rgba: [u8; 4]) -> u8 {
    average(rgba)
}
pub const fn encode_a8([.., a]: [u8; 4]) -> u8 {
    a
}
pub const fn encode_ia4(rgba: [u8; 4]) -> u8 {
    average(rgba) & 0xF0 | rgba[3] >> 4
}
pub const fn encode_d16(depth: u32) -> [u8; 2] {
    (depth as u16).to_le_bytes()
}
pub const fn encode_d24(depth: u32) -> [u8; 3] {
    let [low, mid, high, _] = depth.to_le_bytes();
    [low, mid, high]
}
pub const fn encode_d24s8(depth: u32, stencil: u8) -> [u8; 4] {
    let [low, mid, high] = encode_d24(depth);
    [low, mid, high, stencil]
}
/// Leaves the stencil as it is.
pub fn encode_d24x8(depth: u32, pixel: &mut [u8; 4]) {
    pixel[..3].copy_from_slice(&encode_d24(depth));
}
/// Leaves the depth as it is.
pub fn encode_x24s8(stencil: u8, pixel: &mut [u8; 4]) {
    pixel[3] = stencil;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_of_16_bits_survive_a_round_trip() {
        for pixel in 0..=u16::MAX {
            assert_eq!(encode_rgb5a1(decode_rgb5a1(pixel)), pixel);
            assert_eq!(encode_rgb565(decode_rgb565(pixel)), pixel);
            assert_eq!(encode_rgba4(decode_rgba4(pixel)), pixel);
            let bytes = pixel.to_le_bytes();
            assert_eq!(encode_ia8(decode_ia8(bytes)), bytes);
            assert_eq!(encode_rg8(decode_rg8(bytes)), bytes);
            assert_eq!(encode_d16(decode_d16(bytes)), bytes);
        }
        for pixel in 0..=u8::MAX {
            assert_eq!(encode_ia4(decode_ia4(pixel)), pixel);
            assert_eq!(encode_i8(decode_i8(pixel)), pixel);
            assert_eq!(encode_a8(decode_a8(pixel)), pixel);
        }
    }

    #[test]
    #[allow(clippy::unusual_byte_groupings)] // One group per component.
    fn components_are_where_the_console_has_them() {
        assert_eq!(decode_rgb5a1(0b10000_00001_11111_1), [0x84, 0x08, 0xFF, 0xFF]);
        assert_eq!(decode_rgb565(0b10000_000001_11111), [0x84, 0x04, 0xFF, 0xFF]);
        assert_eq!(decode_rgb565(0b00000_100000_00000), [0, 0x82, 0, 0xFF]);
        assert_eq!(decode_rgba4(0x12AF), [0x11, 0x22, 0xAA, 0xFF]);
        assert_eq!(decode_rgba8([4, 3, 2, 1]), [1, 2, 3, 4]);
        assert_eq!(encode_rgba8([1, 2, 3, 4]), [4, 3, 2, 1]);
        assert_eq!(decode_rgb8([3, 2, 1]), [1, 2, 3, 255]);
        assert_eq!(encode_rgb8([1, 2, 3, 4]), [3, 2, 1]);
        assert_eq!(decode_rg8([2, 1]), [1, 2, 0, 255]);
        assert_eq!(decode_ia8([7, 9]), [9, 9, 9, 7]);
        assert_eq!(decode_ia4(0x2C), [0x22, 0x22, 0x22, 0xCC]);
        assert_eq!(decode_a8(5), [0, 0, 0, 5]);
        // Encoding cuts, it does not round.
        assert_eq!(encode_rgb565([0xFF, 0x03, 0x07, 0]), 0xF800);
        assert_eq!(encode_rgb5a1([0, 0, 0, 0x7F]), 0);
    }

    #[test]
    fn intensity_is_the_average_rounded_down() {
        assert_eq!(encode_i8([255, 255, 253, 0]), 254);
        assert_eq!(encode_ia8([1, 1, 0, 9]), [9, 0]);
        assert_eq!(encode_ia4([0x40, 0x3F, 0x3F, 0xBF]), 0x3B);
    }

    #[test]
    fn depth_and_stencil_leave_each_other_alone() {
        assert_eq!(decode_d24([0x56, 0x34, 0x12]), 0x123456);
        assert_eq!(decode_d24s8([0x56, 0x34, 0x12, 0xAB]), (0x123456, 0xAB));
        assert_eq!(encode_d24s8(0xFF12_3456, 0xAB), [0x56, 0x34, 0x12, 0xAB]);
        let mut pixel = [1, 2, 3, 4];
        encode_d24x8(0x123456, &mut pixel);
        assert_eq!(pixel, [0x56, 0x34, 0x12, 4]);
        encode_x24s8(9, &mut pixel);
        assert_eq!(pixel, [0x56, 0x34, 0x12, 9]);
    }
}
