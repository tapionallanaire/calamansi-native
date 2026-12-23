// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-stand-in`: tests.

mod configure;
mod drawn;

use super::*;

#[test]
fn the_packs_are_of_this_shader() {
    let text = include_str!("fragment.glsl").replace('\r', "");
    let fnv1a = |hash: u64, byte: u8| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
    let text = text.bytes().fold(0xCBF2_9CE4_8422_2325, fnv1a);
    let mut all = std::collections::HashSet::new();
    for (barycentric, tangents) in [(true, false), (false, true), (false, false)] {
        for fast in [false, true] {
            let (of, shaders) = Pack { barycentric, tangents, fast }.unpack();
            assert_eq!(of, text, "run stand_in/compile.py");
            assert_eq!(shaders.len(), VARIANTS as usize);
            for shader in shaders {
                assert_eq!(shader[0], 0x0723_0203);
                assert_eq!(last_offset(&shader) as usize, size_of::<StandInUniforms>() - 16);
                all.insert(shader);
            }
        }
    }
    assert_eq!(all.len(), 6 * VARIANTS as usize, "every one is different");
}
#[test]
fn only_some_variants_shade_coarsely() {
    // As `StandInShaderId` of the C++ has it.
    let numbers = [(0, 0), (0, 2), (16, 1), (17, 1), (20, 2), (25, 2)];
    let numbers = numbers.map(|(variant, rate)| shader_number(variant, rate) - 0x5354_414E_4449_4E00);
    assert_eq!(numbers, [0, 64, 48, 17, 20, 25]);
}
/// Of the members of all blocks: where `blend` is, the last field of the uniforms.
fn last_offset(shader: &[u32]) -> u32 {
    const OP_MEMBER_DECORATE: u32 = 72;
    const OFFSET: u32 = 35;
    let (mut at, mut last) = (5, 0);
    while at < shader.len() {
        let (length, op) = (shader[at] as usize >> 16, shader[at] & 0xFFFF);
        if op == OP_MEMBER_DECORATE && shader[at + 3] == OFFSET {
            last = last.max(shader[at + 4]);
        }
        at += length;
    }
    last
}
