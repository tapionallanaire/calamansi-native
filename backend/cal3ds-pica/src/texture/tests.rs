// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: tests. Random texels of all formats against the C++ are in `software/tests/cases.rs`.

use super::*;

#[test]
fn etc1_known_texels() {
    // Both halves of a block in individual mode with no modifier but the smallest: 4 bits doubled, plus 2.
    let block = 0xF0_0000_0000_0000_u64;
    assert_eq!(etc1(block, 0, 0), [2, 255, 2]);
    assert_eq!(etc1(block, 3, 0), [2, 2, 2]);
    // The sign of the first texel.
    assert_eq!(etc1(block | 1 << 16, 0, 0), [0, 253, 0]);
}

#[test]
fn rows_start_at_the_top_and_tiles_go_along() {
    // 16x8 texels of one byte: the second tile follows the first one.
    let data: Vec<u8> = (0..128).collect();
    let info = TextureInfo { format: TextureFormat::I8.0, stride: 64, ..Default::default() };
    assert_eq!(lookup(&data, 0, 0, &info, false), [0, 0, 0, 255]);
    assert_eq!(lookup(&data, 1, 0, &info, false), [1, 1, 1, 255]);
    assert_eq!(lookup(&data, 0, 1, &info, false), [2, 2, 2, 255]);
    assert_eq!(lookup(&data, 8, 0, &info, false), [64, 64, 64, 255]);
    assert_eq!(lookup(&data, 15, 7, &info, false), [127, 127, 127, 255]);
}
