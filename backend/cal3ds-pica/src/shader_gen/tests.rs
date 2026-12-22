// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: what a shader's key holds, and the uniforms of the game.

use super::*;
use crate::F24;

const END: u32 = 0x22 << 26;
/// `callu` of bool 3.
const CALL_IF_3: u32 = 0x26 << 26 | 3 << 22 | 2 << 10 | 1;

fn regs() -> RegsInternal {
    let mut regs = RegsInternal::zeroed();
    regs.vs.set_output_mask(0b1000_0000_0010_0101);
    regs.vs.set_bool_uniforms(0xFFFF);
    regs.rasterizer.set_vs_output_total(3);
    // The fourth is not in use.
    *regs.rasterizer.vs_output_attributes_mut() =
        [0x0302_0100, 0x1F1F_0D0C, 0x1F10_1B00, 0xFFFF_FFFF, 0, 0, 0].map(|raw| VsOutputAttributes([raw]));
    regs
}

#[test]
fn outputs_are_numbered_in_the_order_of_their_registers() {
    let config = VsConfig::from_regs(&regs(), &mut ShaderSetup::new());
    assert_eq!(config.outputs, 4);
    let mut map = [16; 16];
    [map[0], map[2], map[5], map[15]] = [0, 1, 2, 3];
    assert_eq!(config.output_map, map);
    assert_eq!((config.gs.vs_outputs, config.gs.gs_outputs, config.gs.vs_output_total), (4, 4, 3));
    assert_eq!(config.gs.output_attributes, [0x0302_0100, 0x1F1F_0D0C, 0x1F10_1B00, 0, 0, 0, 0]);
    assert_eq!(config.gs, GsConfig::from_regs(&regs()));
}

#[test]
fn semantics_of_outputs() {
    let map = GsConfig::from_regs(&regs()).semantic_map();
    // Output 2 has x of the position as well, a semantic that does not exist, and w of the first coordinates.
    assert_eq!(map[Semantic::POSITION_X.0 as usize], Some((2, 0)));
    assert_eq!(map[Semantic::POSITION_W.0 as usize], Some((0, 3)));
    assert_eq!(map[Semantic::TEXCOORD0_V.0 as usize], Some((1, 1)));
    assert_eq!(map[Semantic::TEXCOORD0_W.0 as usize], Some((2, 2)));
    assert_eq!(map.iter().flatten().count(), 7);
}

#[test]
fn a_key_is_made_of_what_can_run() {
    let regs = regs();
    let mut setup = ShaderSetup::new();
    setup.write_program(0, &[CALL_IF_3, END, 0]);
    let key = VsConfig::from_regs(&regs, &mut setup);
    assert_eq!((key.bool_mask, key.bool_values), (8, 8));
    // Behind the end, and a bool that is not tested.
    setup.write_program(100, &[1, 2, 3]);
    let mut other = regs;
    other.vs.set_bool_uniforms(8);
    assert_eq!(VsConfig::from_regs(&other, &mut setup), key);
    // The tested bool, the called code, and the entry point.
    other.vs.set_bool_uniforms(0xFFF7);
    let clear = VsConfig::from_regs(&other, &mut setup);
    assert_eq!((clear.bool_mask, clear.bool_values), (8, 0));
    assert_eq!(clear.program_hash, key.program_hash);
    setup.write_program(2, &[1 << 21]);
    assert_ne!(VsConfig::from_regs(&regs, &mut setup).program_hash, key.program_hash);
    other.vs.set_main_offset(1);
    let shorter = VsConfig::from_regs(&other, &mut setup);
    assert_eq!((shorter.entry, shorter.bool_mask), (1, 0));
}

#[test]
fn keys_have_no_bytes_left_open() {
    // `Pod` makes sure that nothing is left to chance. The disk cache relies on these sizes.
    assert_eq!((size_of::<GsConfig>(), size_of::<VsConfig>()), (40, 200));
    let config = VsConfig::from_regs(&regs(), &mut ShaderSetup::new());
    assert_eq!((config.padding, config.used_attributes, config.attributes), (0, 0, [[0; 4]; 16]));
}

#[test]
fn uniforms_of_the_game() {
    let mut setup = ShaderSetup::new();
    setup.write_bools(0x8005);
    setup.write_int(2, [1, 2, 3, 255]);
    setup.uniforms.f[95] = [1.5, -2.0, 0.0, 4.0].map(F24::new);
    let uniforms = VsPicaUniforms::new(&setup);
    assert_eq!(uniforms.bools, 0x8005);
    assert_eq!(uniforms.ints[2], [1, 2, 3, 255]);
    assert_eq!(uniforms.floats[94..], [[0.0; 4], [1.5, -2.0, 0.0, 4.0], [1.0; 4]]);
}
