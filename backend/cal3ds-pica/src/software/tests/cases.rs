// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-software-renderer`: random cases against the C++.

use super::*;
use crate::texture::{TextureInfo, lookup, tile_size};
use bytemuck::Zeroable;

const COLOR: u32 = 0;
const DEPTH: u32 = 0x4000;
/// The faces of a cube map follow each other.
const TEXTURE0: u32 = 0x8000;
const TEXTURE1: u32 = 0x20000;
const TEXTURE2: u32 = 0x24000;

type Draw = (RegsInternal, Luts, Vec<OutputVertex>);

fn random_draw(random: &mut Random) -> Draw {
    let mut regs = RegsInternal::zeroed();
    // Everything that may have any value.
    regs.texturing.0.fill_with(|| random.next() as u32);
    regs.framebuffer.0.fill_with(|| random.next() as u32);
    regs.lighting.0.fill_with(|| random.next() as u32);

    let (width, height) = (32 << random.below(2), 32 << random.below(2));
    let r = &mut regs.rasterizer;
    r.set_cull_mode(CullMode(random.below(4)));
    r.viewport_corner_mut().set_x(random.below(width - 31) as i32);
    r.set_viewport_size_x(raw24(16.0));
    r.set_viewport_size_y(raw24(height as f32 / 2.0));
    r.set_viewport_depth_range(raw24(-1.0));
    r.set_viewport_depth_near_plane(raw24(if random.chance(2) { 0.0 } else { 0.125 }));
    r.set_depthmap_enable(DepthBuffering(u32::from(!random.chance(4))));
    r.set_clip_enable(random.chance(4));
    for word in r.clip_coef_mut() {
        *word = raw24(random.float(-1.0, 1.0));
    }
    let scissor = r.scissor_test_mut();
    scissor.set_mode([ScissorMode::DISABLED, ScissorMode::EXCLUDE, ScissorMode::INCLUDE][random.below(3) as usize]);
    scissor.set_x1(random.below(32));
    scissor.set_y1(random.below(32));
    scissor.set_x2(32 + random.below(40));
    scissor.set_y2(32 + random.below(40));

    let target = regs.framebuffer.framebuffer_mut();
    target.set_width(width);
    target.set_height_minus_1(height - 1);
    target.set_color_buffer_address((BASE.0 + COLOR) / 8);
    target.set_depth_buffer_address((BASE.0 + DEPTH) / 8);
    target.set_color_format(ColorFormat(random.below(5)));
    target.set_depth_format(DepthFormat([0, 2, 3, 3, 3][random.below(5) as usize]));
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_fragment_operation_mode(FragmentOperationMode(if random.chance(16) { 3 } else { 0 }));
    for set in [OutputMerger::set_red_enable, OutputMerger::set_green_enable, OutputMerger::set_blue_enable] {
        set(merger, !random.chance(8));
    }
    // Half of the tests always pass, or little would be drawn.
    if random.chance(2) {
        merger.set_depth_test_func(CompareFunc::ALWAYS);
    }
    if random.chance(2) {
        merger.stencil_test_mut().set_func(CompareFunc::ALWAYS);
    }
    if random.chance(2) {
        merger.alpha_test_mut().set_enable(false);
    }
    let blending = merger.alpha_blending_mut();
    blending.set_blend_equation_rgb(BlendEquation(random.below(5)));
    blending.set_blend_equation_a(BlendEquation(random.below(5)));
    for set in [
        AlphaBlending::set_factor_source_rgb,
        AlphaBlending::set_factor_dest_rgb,
        AlphaBlending::set_factor_source_a,
        AlphaBlending::set_factor_dest_a,
    ] {
        set(blending, BlendFactor(random.below(15)));
    }

    let t = &mut regs.texturing;
    t.main_config_mut().set_texture3_coordinates(random.below(3));
    t.set_texture0_format(TextureFormat(random.below(14)));
    t.set_texture1_format(TextureFormat(random.below(14)));
    t.set_texture2_format(TextureFormat(random.below(14)));
    if random.chance(2) {
        t.set_fog_mode(FogMode::FOG);
    }
    for (texture, at) in [
        (TexturingRegs::texture0_mut as fn(&mut TexturingRegs) -> &mut TextureConfig, TEXTURE0),
        (TexturingRegs::texture1_mut, TEXTURE1),
        (TexturingRegs::texture2_mut, TEXTURE2),
    ] {
        let config = texture(t);
        config.set_width(8 << random.below(4));
        config.set_height(8 << random.below(4));
        config.set_address((BASE.0 + at) / 8);
        config.set_texture_type(TextureType(random.below(6)));
    }
    if matches!(t.texture0().texture_type(), TextureType::SHADOW_2D | TextureType::SHADOW_CUBE) {
        t.set_texture0_format(TextureFormat::RGBA8);
        t.shadow_mut().set_bias(random.below(0x10000));
    }
    for (face, word) in (1..).zip(t.cube_address_mut()) {
        *word = ((BASE.0 + TEXTURE0 + face * 0x4000) / 8) & 0x3F_FFFF;
    }
    let p = t.proctex_mut();
    p.set_u_clamp(ProcTexClamp(random.below(5)));
    p.set_v_clamp(ProcTexClamp(random.below(5)));
    p.set_color_combiner(ProcTexCombiner(random.below(10)));
    p.set_alpha_combiner(ProcTexCombiner(random.below(10)));
    p.set_u_shift(ProcTexShift(random.below(3)));
    p.set_v_shift(ProcTexShift(random.below(3)));
    // Half floats between 1/2 and 4.
    let mut half = || 0x3800 + random.below(0xC00);
    t.proctex_noise_frequency_mut().set_u(half());
    t.proctex_noise_frequency_mut().set_v(half());
    t.proctex_noise_u_mut().set_phase(half());
    t.proctex_noise_v_mut().set_phase(half());
    t.proctex_lut_mut().set_filter(ProcTexFilter(random.below(6)));
    t.proctex_lut_mut().set_width(1 + random.below(128));
    t.proctex_lut_offset_mut().set_level0(random.below(120));
    for stage in [
        TexturingRegs::tev_stage0_mut as fn(&mut TexturingRegs) -> &mut TevStageConfig,
        TexturingRegs::tev_stage1_mut,
        TexturingRegs::tev_stage2_mut,
        TexturingRegs::tev_stage3_mut,
        TexturingRegs::tev_stage4_mut,
        TexturingRegs::tev_stage5_mut,
    ] {
        let stage = stage(t);
        let mut source = || TevSource([0, 1, 2, 3, 4, 5, 6, 13, 14, 15][random.below(10) as usize]);
        stage.set_color_source1(source());
        stage.set_color_source2(source());
        stage.set_color_source3(source());
        stage.set_alpha_source1(source());
        stage.set_alpha_source2(source());
        stage.set_alpha_source3(source());
        let mut modifier = || ColorModifier([0, 1, 2, 3, 4, 5, 8, 9, 12, 13][random.below(10) as usize]);
        stage.set_color_modifier1(modifier());
        stage.set_color_modifier2(modifier());
        stage.set_color_modifier3(modifier());
        stage.set_color_op(TevOperation(random.below(10)));
        stage.set_alpha_op(TevOperation([0, 1, 2, 3, 4, 5, 8, 9][random.below(8) as usize]));
    }

    let l = &mut regs.lighting;
    let config = l.config0_mut();
    config.set_config(LightingConfig([0, 1, 2, 3, 4, 5, 6, 8][random.below(8) as usize]));
    config.set_bump_mode(LightingBumpMode(random.below(3)));
    // Four bits per table.
    l.lut_input_mut().0 = [(0..8).fold(0, |all, i| all | random.below(6) << (i * 4))];
    for light in l.light_mut() {
        // Between 1/2 and 2, or the negative.
        let mut half = || (0x3800 + random.below(0x800)) | (random.below(2) << 15);
        light.set_x(half());
        light.set_y(half());
        light.set_z(half());
        // float20 between 1/16 and 1.
        light.set_dist_atten_scale(0x3B000 + random.below(0x4000));
        light.set_dist_atten_bias(0x3B000 + random.below(0x4000));
    }

    let mut table = |len: usize| (0..len).map(|_| random.next() as u32).collect::<Vec<_>>();
    let luts = Luts {
        lighting: (0..24).map(|_| table(256).try_into().unwrap()).collect(),
        fog: table(128),
        proctex_noise: table(128),
        proctex_color_map: table(128),
        proctex_alpha_map: table(128),
        proctex_color: table(256),
        proctex_diff: table(256),
        dirty: 0,
        lighting_writes: 0,
    };

    let vertices = (0..3 * (1 + random.below(4)))
        .map(|_| {
            // Some beyond the sides, some before and behind.
            let w = random.float(0.5, 2.0) * if random.chance(12) { -1.0 } else { 1.0 };
            let mut signed = |size: f32| F24::new(random.float(-size, size));
            let mut vertex = OutputVertex::zeroed();
            vertex.position = [signed(1.3 * w), signed(1.3 * w), signed(0.6 * w) - F24::new(0.5 * w), F24::new(w)];
            vertex.quaternion = [(); 4].map(|_| signed(1.0));
            vertex.tc0 = [(); 2].map(|_| signed(2.0));
            vertex.tc1 = [(); 2].map(|_| signed(2.0));
            vertex.tc2 = [(); 2].map(|_| signed(2.0));
            vertex.view = [(); 3].map(|_| signed(3.0));
            vertex.colour = [(); 4].map(|_| F24::new(random.float(0.0, 1.0)));
            vertex.tc0_w = F24::new(random.float(0.25, 1.5));
            vertex
        })
        .collect();
    (regs, luts, vertices)
}

/// The same draw into a target of 128x128, so that rows are drawn by several threads. The textures move out of its way.
fn random_large_draw(random: &mut Random) -> Draw {
    let (mut regs, luts, vertices) = random_draw(random);
    let r = &mut regs.rasterizer;
    r.viewport_corner_mut().set_x(0);
    r.set_viewport_size_x(raw24(64.0));
    r.set_viewport_size_y(raw24(64.0));
    let scissor = r.scissor_test_mut();
    scissor.set_x2(64 + random.below(80));
    scissor.set_y2(64 + random.below(80));
    let target = regs.framebuffer.framebuffer_mut();
    target.set_width(128);
    target.set_height_minus_1(127);
    target.set_depth_buffer_address((BASE.0 + 0x10000) / 8);
    let t = &mut regs.texturing;
    for texture in [TexturingRegs::texture0_mut, TexturingRegs::texture1_mut, TexturingRegs::texture2_mut] {
        let config = texture(t);
        config.set_address(config.address() + 0x18000 / 8);
    }
    for word in t.cube_address_mut() {
        *word += 0x18000 / 8;
    }
    (regs, luts, vertices)
}

fn random_transfer(random: &mut Random) -> DisplayTransferConfig {
    let mut config = DisplayTransferConfig::default();
    config.set_flags(random.next() as u32);
    config.set_input_address(BASE.0 / 8);
    config.set_output_address((BASE.0 + 0x28000) / 8);
    config.set_input_format(PixelFormat(random.below(5)));
    config.set_output_format(PixelFormat(random.below(5)));
    config.set_scaling(ScalingMode(if config.input_linear() { 0 } else { random.below(3) }));
    // Sizes that are not whole tiles too.
    let unit = if random.chance(4) { 1 } else { 8 };
    let mut size = || unit * (1 + random.below(128 / unit));
    config.set_input_width(size());
    config.set_input_height(size());
    config.set_output_width(size());
    config.set_output_height(size());
    config
}
fn random_copy(random: &mut Random) -> DisplayTransferConfig {
    let mut config = DisplayTransferConfig::default();
    config.set_input_address(BASE.0 / 8);
    config.set_output_address((BASE.0 + 0x28000) / 8);
    let copy = config.texture_copy_mut();
    copy.set_size(16 + random.below(0x4000));
    copy.set_input_width(1 + random.below(32));
    copy.set_output_width(1 + random.below(32));
    copy.set_input_gap(if random.chance(3) { 0 } else { random.below(8) });
    copy.set_output_gap(if random.chance(3) { 0 } else { random.below(8) });
    config
}
fn random_fill(random: &mut Random) -> MemoryFillConfig {
    let mut config = MemoryFillConfig::default();
    let start = BASE.0 / 8 + random.below(0x1000);
    config.set_address_start(start);
    config.set_address_end(start + random.below(0x1000));
    config.set_value_32bit(random.next() as u32);
    config.set_control(random.below(4) << 8);
    config
}

fn run_draw(memory: &GuestMemory, seed: u64, draw: impl Fn(&mut Random) -> Draw) -> u64 {
    let (regs, luts, vertices) = draw(&mut Random(seed));
    fill_memory(memory, seed);
    triangle::draw(memory, &regs, &luts, &vertices);
    hash(&dump(memory, BASE, SIZE))
}
fn run_blit(memory: &Arc<GuestMemory>, seed: u64, blit: impl FnOnce(&Blitter, &mut Recorder)) -> u64 {
    fill_memory(memory, seed);
    let mut calls = Recorder::default();
    blit(&Blitter::new(memory.clone()), &mut calls);
    calls.0.iter().fold(hash(&dump(memory, BASE, SIZE)), |hash, &(what, addr, len)| {
        hash_128_to_64(hash_128_to_64(hash, what as u64), u64::from(addr) << 32 | u64::from(len))
    })
}

/// Each hash is that of the next `per` seeds. The C++ gave them all.
fn check<const N: usize>(per: u64, hashes: [u64; N], mut run: impl FnMut(u64) -> u64) {
    for (group, expected) in (0..).zip(hashes) {
        let first = 1000 + group * per;
        let hash = (first..first + per).fold(0, |hash, seed| hash_128_to_64(hash, run(seed)));
        assert_eq!(hash, expected, "seeds from {first}");
    }
}

#[test]
fn draws_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [
        0x1b262aae1ac92585,
        0xe17143d593d4fc43,
        0xf33ee5f2bba669c6,
        0xf861bc1456d2bd00,
        0x6471548a3003cd1e,
        0x8381833050478127,
        0xf43c3021c8409034,
        0xa6b9797638ca84fb,
        0x3184a5efa8e2c8cb,
        0x8014e09a8dc70a6a,
        0xf8ca472fae0c41c8,
        0x8b1d735b70f83e87,
        0xa2bb52b5fbc98796,
        0x2a751bd99b1a628a,
        0x61e5e50d78710b10,
        0x94f47bd2fb5e2293,
        0x7dff5be61aeab862,
        0xa8ef84734bd5a05f,
        0x1377aecc8fa5039c,
        0x32c4d4da35ecf102,
    ];
    check(50, hashes, |seed| run_draw(&memory, seed, random_draw));
}

/// The widest triangles go to several threads.
#[test]
fn large_draws_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [
        0x3fda3039691c23e7,
        0x69267057cbfa5a5e,
        0xff1f2df9a64c0ca0,
        0xd323d929a02b8f42,
        0x8d211b85eec108d1,
        0x469f392abc4a595e,
        0x88d0fa3d06725217,
        0xd025bf0f5940e2ce,
    ];
    check(25, hashes, |seed| run_draw(&memory, seed, random_large_draw));
}

/// Half of each row lies past the target, in the tiles of other rows, so that the order of the rows counts.
#[test]
fn draws_wider_than_the_target_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [
        0xbe1402d15a4d79ef,
        0x5d58ae8436d8e471,
        0x9ecd916e42f0cfc8,
        0xffa511b667aac3a6,
        0x4d31809c651f716a,
        0xe1eb214a51c8c6b5,
        0x1c0348d986810700,
        0xd4f0e7366b840a5f,
    ];
    check(25, hashes, |seed| {
        run_draw(&memory, seed, |random| {
            let (mut regs, luts, vertices) = random_large_draw(random);
            regs.framebuffer.framebuffer_mut().set_width(64);
            (regs, luts, vertices)
        })
    });
}

/// The C++ has a race there, so this compares with one thread.
#[test]
fn draws_that_sample_their_target_are_always_the_same() {
    let memory = memory(0);
    let draw = |random: &mut Random| {
        let (mut regs, luts, vertices) = random_large_draw(random);
        regs.texturing.main_config_mut().set_texture0_enable(true);
        regs.texturing.set_texture0_format(TextureFormat::RGBA8);
        let texture = regs.texturing.texture0_mut();
        texture.set_address((BASE.0 + 0x18000) / 8);
        texture.set_texture_type(TextureType::TEXTURE_2D);
        texture.set_width(128);
        texture.set_height(128);
        let merger = regs.framebuffer.output_merger_mut();
        merger.set_depth_test_func(CompareFunc::ALWAYS);
        merger.stencil_test_mut().set_func(CompareFunc::ALWAYS);
        merger.alpha_test_mut().set_enable(false);
        let target = regs.framebuffer.framebuffer_mut();
        target.set_color_buffer_address((BASE.0 + 0x18000) / 8);
        target.set_depth_buffer_address(BASE.0 / 8);
        (regs, luts, vertices)
    };
    let alone = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    for seed in 1000..1200 {
        assert_eq!(run_draw(&memory, seed, draw), alone.install(|| run_draw(&memory, seed, draw)), "seed {seed}");
    }
}

#[test]
fn transfers_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [0x65d087c6d39d21b8, 0xf3cb7329051d8e38, 0x56448ab4ada229b0, 0x132edf170cbf54c9];
    check(50, hashes, |seed| {
        let config = random_transfer(&mut Random(seed));
        run_blit(&memory, seed, |blitter, rasterizer| blitter.display_transfer(&config, rasterizer))
    });
}

#[test]
fn texture_copies_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [0xf429d2daf2a71ed4, 0xc1d5ccc7cc3eb844, 0xd50c985f7ff77d9c, 0xc6b2620e50ad5f08];
    check(50, hashes, |seed| {
        let config = random_copy(&mut Random(seed));
        run_blit(&memory, seed, |blitter, rasterizer| blitter.texture_copy(&config, rasterizer))
    });
}

#[test]
fn fills_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [0x6aa6c1756d1c9fa3, 0xd5cd8c04fa1669cd, 0xd1bfe67874235da0, 0xf61f908680153ebe];
    check(50, hashes, |seed| {
        let config = random_fill(&mut Random(seed));
        run_blit(&memory, seed, |blitter, rasterizer| blitter.fill(&config, rasterizer))
    });
}

/// 32x32 texels of random bytes in each format, with and without alpha.
#[test]
fn texels_are_those_of_the_cpp() {
    let memory = memory(0);
    let hashes = [0xb180872a9583e64f, 0x44e20964382d4ddb];
    check(5, hashes, |seed| {
        fill_memory(&memory, seed);
        let data = dump(&memory, BASE, 0x1000);
        let mut hash = 0;
        for format in 0..14 {
            let info = TextureInfo { format, stride: tile_size(format) as i32 * 4, ..Default::default() };
            for (y, x) in (0..32).flat_map(|y| (0..32).map(move |x| (y, x))) {
                for no_alpha in [false, true] {
                    let texel = lookup(&data, x, y, &info, no_alpha);
                    hash = hash_128_to_64(hash, u32::from_le_bytes(texel).into());
                }
            }
        }
        hash
    });
}
