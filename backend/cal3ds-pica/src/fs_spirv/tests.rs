// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: tests of the shaders.
//!
//! `cases` compares them with those of the C++. Here is what that cannot see: whether they are valid, and the cases for
//! which the C++ has no valid shader.

use super::*;
use crate::regs::*;
use crate::shader_gen::{FsUniforms, attribute};
use bytemuck::{Zeroable, bytes_of};
use cases::{random_case, shader_of, texel};
use evaluator::{Access, Evaluator, Fragment, Value};
use rspirv::spirv::StorageClass;
use std::collections::HashMap;

mod cases;
mod evaluator;

/// `naga` knows neither texel buffers nor input attachments, so only `spirv-val` looks at these.
#[track_caller]
fn validate(words: &[u32]) {
    assert_eq!(words[..2], [0x0723_0203, 0x0001_0300]);
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("cal3ds-fs-{}-{number}.spv", std::process::id()));
    std::fs::write(&path, bytemuck::cast_slice::<u32, u8>(words)).unwrap();
    let result = std::process::Command::new("spirv-val").args(["--target-env", "vulkan1.1"]).arg(&path).output();
    std::fs::remove_file(&path).unwrap();
    match result {
        Ok(result) => assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr)),
        Err(error) => eprintln!("nothing looked at this module, there is no spirv-val: {error}"),
    }
}

#[test]
fn the_shaders_are_valid() {
    for seed in 10_000..10_100 {
        let mut case = random_case(seed);
        // Also what the cases for the C++ leave out.
        case.regs.texturing.proctex_lut_mut().set_filter(ProcTexFilter(seed as u32 % 8));
        case.regs.texturing.tev_stage2_mut().set_color_modifier2(ColorModifier(seed as u32 % 16));
        validate(&shader_of(&case).words);
    }
}

/// Registers with which the shader gives the colour of the first stage, `source` as it is.
fn regs_showing(source: TevSource) -> RegsInternal {
    let mut regs = RegsInternal::default();
    let texturing = &mut regs.texturing;
    texturing.tev_stage0_mut().set_color_source1(source);
    texturing.tev_stage0_mut().set_alpha_source1(source);
    texturing.tev_stage1_mut().set_sources_raw(0x000F_000F);
    texturing.tev_stage2_mut().set_sources_raw(0x000F_000F);
    texturing.tev_stage3_mut().set_sources_raw(0x000F_000F);
    texturing.tev_stage4_mut().set_sources_raw(0x000F_000F);
    texturing.tev_stage5_mut().set_sources_raw(0x000F_000F);
    regs.lighting.set_disable(true);
    regs
}
const COLOUR: [f32; 4] = [0.2, 0.4, 0.6, 0.8];
const COORD: f32 = 0.3;
/// The colour of a fragment, and where it looked in the tables.
fn run(regs: &RegsInternal, uniforms: &FsUniforms) -> (Vec<f32>, Vec<u32>) {
    let profile = Profile { geometry_shader: true, logic_op: true, ..Profile::default() };
    let words = fragment(&FsConfig::new(regs), &profile, false, false);
    validate(&words);
    let two = || Value::vector(&[COORD, 0.0]);
    let outcome = Evaluator::new(&words).run(&Fragment {
        inputs: HashMap::from([
            (attribute::COLOUR, Value::vector(&COLOUR)),
            (attribute::TEXCOORD0, two()),
            (attribute::TEXCOORD1, two()),
            (attribute::TEXCOORD2, two()),
            (attribute::TEXCOORD0_W, Value::F(1.0)),
            (attribute::NORMQUAT, Value::vector(&[0.0, 0.0, 0.0, 1.0])),
            (attribute::VIEW, Value::vector(&[0.0, 0.0, 1.0])),
            (attribute::W_DEPTH, Value::F(0.5)),
        ]),
        position: [10.0, 10.0, -0.5, 1.0],
        barycentric: [0.0; 3],
        uniforms: bytes_of(uniforms),
        // No sum of two leaves the range of a colour.
        texel: &|read| texel(read).map(|x| x.abs() * 0.5),
    });
    let of_colors = outcome.reads.iter().filter(|read| (read.0, read.2) == (Access::Fetch, 5));
    (outcome.color.unwrap(), of_colors.map(|read| read.3[0]).collect())
}
fn is_close(a: &[f32], b: &[f32]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1.1 / 255.0)
}

#[test]
fn procedural_textures_blend_between_levels() {
    let mut regs = regs_showing(TevSource::TEXTURE3);
    let texturing = &mut regs.texturing;
    texturing.main_config_mut().set_texture3_enable(true);
    texturing.proctex_mut().set_color_combiner(ProcTexCombiner::U);
    let offsets = texturing.proctex_lut_offset_mut();
    offsets.set_level1(0x80);
    offsets.set_level2(0xC0);
    offsets.set_level3(0xE0);
    texturing.proctex_lut_mut().set_width(128);
    let mut uniforms = FsUniforms::zeroed();
    // What the evaluator makes the derivatives of.
    let step = (COORD * 0.375 + 0.01).max((0.02 - COORD * 0.25).abs()) + 0.02;
    for (nearest, linear) in [
        (ProcTexFilter::NEAREST_MIPMAP_NEAREST, ProcTexFilter::NEAREST_MIPMAP_LINEAR),
        (ProcTexFilter::LINEAR_MIPMAP_NEAREST, ProcTexFilter::LINEAR_MIPMAP_LINEAR),
    ] {
        for level in [0.0, 0.25, 1.5, 3.75, 4.5, 6.9, 7.0, 9.0_f32] {
            uniforms.proctex_bias = level.exp2() / (128.0 * step);
            let mut with = |filter, min, max| {
                let lut = regs.texturing.proctex_lut_mut();
                lut.set_filter(filter);
                lut.set_lod_min(min);
                lut.set_lod_max(max);
                run(&regs, &uniforms)
            };
            let level = level.min(7.0);
            let (whole, part) = (level.floor() as u32, level.fract());
            let (first, _) = with(nearest, whole, whole);
            let (second, _) = with(nearest, whole + 1, whole + 1);
            let (blend, reads) = with(linear, 0, 15);
            let expected: Vec<f32> = first.iter().zip(&second).map(|(a, b)| a + (b - a) * part).collect();
            assert!(whole == 7 || first != second);
            assert!(is_close(&blend, &expected), "{level}: {blend:?} {expected:?}");
            assert!(reads.iter().all(|&at| at < 256), "{level}: {reads:?}");
        }
    }
}

#[test]
fn what_no_register_should_say_does_no_harm() {
    let uniforms = FsUniforms::zeroed();
    let mut regs = regs_showing(TevSource::TEXTURE3);
    regs.texturing.main_config_mut().set_texture3_enable(true);
    regs.texturing.proctex_lut_mut().set_filter(ProcTexFilter(6));
    assert_eq!(run(&regs, &uniforms).0, [0.0; 4]);

    let mut regs = regs_showing(TevSource::PRIMARY_COLOR);
    assert!(is_close(&run(&regs, &uniforms).0, &COLOUR));
    regs.texturing.tev_stage0_mut().set_color_modifier1(ColorModifier(6));
    assert!(is_close(&run(&regs, &uniforms).0, &[1.0, 1.0, 1.0, COLOUR[3]]));
    regs.texturing.tev_stage0_mut().set_color_op(TevOperation(12));
    assert!(is_close(&run(&regs, &uniforms).0, &[0.0, 0.0, 0.0, COLOUR[3]]));
    regs.texturing.tev_stage0_mut().set_color_source1(TevSource(9));
    regs.texturing.tev_stage0_mut().set_color_op(TevOperation::REPLACE);
    regs.texturing.tev_stage0_mut().set_color_modifier1(ColorModifier::SOURCE_COLOR);
    assert!(is_close(&run(&regs, &uniforms).0, &[0.0, 0.0, 0.0, COLOUR[3]]));
}

/// "Tangent Basis Shader Generation" of the C++, its part for fragment shaders.
#[test]
fn the_basis_comes_as_the_host_can_give_it() {
    for mode in [LightingBumpMode::NONE, LightingBumpMode::NORMAL_MAP, LightingBumpMode::TANGENT_MAP] {
        let mut regs = RegsInternal::default();
        regs.lighting.config0_mut().set_bump_mode(mode);
        for (geometry_shader, shader_barycentric, len, has_tangent) in
            [(false, false, 3, true), (true, false, 4, false), (false, true, 12, false), (true, true, 12, false)]
        {
            let profile = Profile { geometry_shader, shader_barycentric, ..Profile::default() };
            let words = fragment(&FsConfig::new(&regs), &profile, true, true);
            validate(&words);
            let shader = Evaluator::new(&words);
            assert_eq!(shader.input_len(attribute::NORMQUAT), len);
            assert_eq!(shader.locations(StorageClass::Input).contains(&attribute::TANGENT), has_tangent);
        }
    }
}
