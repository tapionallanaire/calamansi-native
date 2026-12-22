// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: tests of the fragment config. The cases in `fs_spirv/tests` also compare its bytes with the C++.

use super::*;

fn raw24(value: f32) -> u32 {
    let bits = value.to_bits();
    if value == 0.0 { 0 } else { bits >> 31 << 23 | ((bits >> 23 & 0xFF) - 64) << 16 | bits >> 7 & 0xFFFF }
}

#[test]
fn the_viewport_takes_depth_ranges_within_zero_and_one() {
    let range = |buffering, scale, offset| {
        let mut regs = RegsInternal::default();
        regs.rasterizer.set_depthmap_enable(buffering);
        regs.rasterizer.set_viewport_depth_range(raw24(scale));
        regs.rasterizer.set_viewport_depth_near_plane(raw24(offset));
        viewport_depth_range(&regs)
    };
    let z = DepthBuffering::Z_BUFFERING;
    assert_eq!(range(z, -1.0, 0.0), Some((0.0, 1.0)));
    assert_eq!(range(z, 0.5, 0.75), Some((0.75, 0.25)));
    assert_eq!(range(z, 0.0, 1.0), Some((1.0, 1.0)));
    assert_eq!(range(z, -1.0, 0.25), None);
    assert_eq!(range(z, 0.5, 0.25), None);
    assert_eq!(range(z, -0.5, -0.25), None);
    assert_eq!(range(DepthBuffering::W_BUFFERING, -1.0, 0.0), None);
}

#[test]
fn bits_stay_in_their_field() {
    let mut texture = TextureFsConfig { raw: u32::MAX, ..Default::default() };
    texture.set_single_level(0);
    assert_eq!(texture.raw, !(7 << 17));
    texture.set_single_level(0xFF);
    assert_eq!(texture.raw, u32::MAX);
    texture.set_combiner_buffer_input(0b0010_0001);
    assert_eq!([0, 1, 4].map(|stage| texture.stage_updates_color(stage)), [true, false, false]);
    assert_eq!([0, 1, 5].map(|stage| texture.stage_updates_alpha(stage)), [false, true, false]);
}

#[test]
fn only_what_spirv_has_not_needs_glsl() {
    let mut regs = RegsInternal::default();
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_alphablend_enable(true);
    merger.alpha_blending_mut().set_blend_equation_a(BlendEquation::MAX);
    let needs = |regs: &RegsInternal, profile: Profile| {
        let mut config = FsConfig::new(regs);
        config.apply_profile(&profile);
        config.needs_glsl()
    };
    let able = Profile { blend_minmax_factor: true, ..Default::default() };
    assert!(needs(&regs, Profile::default()));
    assert!(!needs(&regs, able));
    // With factors of one there is nothing to emulate.
    let blending = regs.framebuffer.output_merger_mut().alpha_blending_mut();
    blending.set_factor_source_a(BlendFactor::ONE);
    blending.set_factor_dest_a(BlendFactor::ONE);
    assert!(!needs(&regs, Profile::default()));
    regs.texturing.texture0_mut().set_texture_type(TextureType::SHADOW_CUBE);
    assert!(needs(&regs, able));
}

#[test]
fn a_draw_without_colour_keeps_only_where_and_how_deep() {
    let mut regs = RegsInternal::default();
    regs.words_mut()[0x40..0x200].fill(0x0123_4567);
    let mut config = FsConfig::new(&regs);
    config.framebuffer.set_depth_from_viewport(true);
    let (scissor, depth) = (config.framebuffer.scissor_test_mode(), config.framebuffer.depthmap_enable());
    config.keep_depth_only();
    let mut other = FsConfig::new(&RegsInternal::default());
    other.framebuffer.set_scissor_test_mode(scissor);
    other.framebuffer.set_depthmap_enable(depth);
    other.framebuffer.set_depth_from_viewport(true);
    other.keep_depth_only();
    assert_eq!(config, other);
    assert_eq!(config.hash64(), other.hash64());
    assert!(config.framebuffer.color_unused() && !config.lighting.enable());
}

#[test]
fn flat_tables_take_their_lookups_out() {
    let mut regs = RegsInternal::default();
    regs.lighting.config0_mut().set_config(LightingConfig::CONFIG7);
    let mut light = *regs.lighting.light()[0].specular_0();
    light.set_r(1);
    for at in regs.lighting.light_mut() {
        *at.specular_0_mut() = light;
        *at.specular_1_mut() = light;
        *at.diffuse_mut() = light;
    }
    let folded = |zero: &[LightingSampler], one: &[LightingSampler]| {
        let mask = |tables: &[LightingSampler]| tables.iter().fold(0, |mask, table| mask | 1 << table.0);
        let mut config = FsConfig::new(&regs).lighting;
        config.fold_flat_tables(mask(zero), mask(one));
        config
    };
    assert!(folded(&[], &[]).light(0).dist_atten_enable());
    // One in every entry: the factor is the scale.
    let config = folded(&[], &[LightingSampler::DISTRIBUTION0, LightingSampler::distance_attenuation(0)]);
    assert_eq!(config.lut(Lut::D0).flat(), Some(Flat::One));
    assert!(!config.light(0).dist_atten_enable() && !config.light(0).specular_0_zero());
    // Zero in the reflection takes the second highlight, but only with all three colours.
    let colors = [LightingSampler::REFLECT_RED, LightingSampler::REFLECT_GREEN, LightingSampler::REFLECT_BLUE];
    assert!(!folded(&colors[..2], &[]).light(0).specular_1_zero());
    assert!(folded(&colors, &[]).light(0).specular_1_zero());
    // Zero in an attenuation takes the light.
    let light = folded(&[LightingSampler::spotlight_attenuation(0)], &[]).light(0);
    assert!(light.diffuse_zero() && light.specular_0_zero() && light.specular_1_zero() && !light.dist_atten_enable());
}
