// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `vulkan-stand-in`: the numbers for a configuration, against those of the C++.

use super::super::*;
use crate::disk_cache::FragmentOptions;
use bytemuck::cast_slice;
use cal3ds_pica::fs_config::FsConfig;
use cal3ds_pica::regs::*;
use cal3ds_pica::shader_gen::Profile;

/// SplitMix64.
pub struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ z >> 31) >> 32) as u32
    }
    pub fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }
    pub fn chance(&mut self, one_in: u32) -> bool {
        self.below(one_in) == 0
    }
    pub fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u32) as usize]
    }
}

/// As `oracle.cpp` reads it.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Case {
    config: FsConfig,
    custom_normal: u32,
    unit0_type: u32,
    rate_log2: u32,
    padding: u32,
}
/// Any registers, with those that would leave little to compare held back.
fn random_case(seed: u64) -> Case {
    let random = &mut Random(seed);
    let mut regs = RegsInternal::default();
    regs.words_mut().fill_with(|| random.next());
    let merger = regs.framebuffer.output_merger_mut();
    merger.set_fragment_operation_mode(FragmentOperationMode(random.pick(&[0, 0, 0, 3])));
    merger.set_logic_op(LogicOp(random.pick(&[0, 3, 4, 5, 12, 6, 15, 1, 3, 3])));
    merger.alpha_blending_mut().set_blend_equation_rgb(BlendEquation(random.pick(&[0, 1, 2, 3, 4, 7])));
    merger.alpha_blending_mut().set_blend_equation_a(BlendEquation(random.pick(&[0, 0, 0, 2, 3, 4])));
    let texturing = &mut regs.texturing;
    texturing.set_fog_mode(FogMode(random.pick(&[0, 0, 5, 5, 7, 3])));
    for stage in 0..6 {
        // Of those that pass on what they get, some that only just do not.
        if random.chance(2) {
            let at = 0xC0 + [0, 8, 0x10, 0x18, 0x30, 0x38][stage];
            let near = [0x000F_000F, 0, 0, regs.words()[at + 3], random.pick(&[0, 0, 0, 3, 0x3_0000, 1])];
            regs.words_mut()[at..at + 5].copy_from_slice(&near);
        }
    }
    let lighting = &mut regs.lighting;
    lighting.set_disable(random.chance(3));
    lighting.config0_mut().set_config(LightingConfig(random.pick(&[0, 1, 2, 3, 4, 5, 6, 8])));
    if random.chance(2) {
        lighting.set_max_light_index(random.below(3));
    }
    for light in lighting.light_mut() {
        // Of the four colours, which come first.
        for color in &mut bytemuck::cast_mut::<_, [u32; 16]>(light)[..4] {
            if random.chance(2) {
                *color &= 0xF000_0000;
            }
        }
    }

    let mut config = FsConfig::new(&regs);
    if random.chance(2) {
        config.lighting.fold_flat_tables(random.next() & random.next() & random.next(), random.next() & random.next());
    }
    config.framebuffer.set_depth_from_viewport(random.chance(2));
    config.texture.set_hardware_lod(random.chance(2));
    config.texture.set_rows_from_top(random.below(8));
    config.texture.set_own_pixel(random.pick(&[0, 0, 0, 1, 2, 7]));
    if random.chance(8) {
        config.keep_depth_only();
    }
    let [custom_border_color, blend_minmax_factor, logic_op] = [2, 2, 2].map(|one_in| random.chance(one_in));
    config.apply_profile(&Profile { custom_border_color, blend_minmax_factor, logic_op, ..Default::default() });
    Case {
        config,
        custom_normal: random.chance(4).into(),
        unit0_type: random.below(20).saturating_sub(14),
        rate_log2: random.below(3),
        padding: 0,
    }
}
const CASES: u64 = 4000;
/// As `oracle.cpp` writes it.
fn answer(case: &Case) -> Vec<u8> {
    let options = FragmentOptions { custom_normal: case.custom_normal != 0, ..no_options() };
    let (variant, config) = match configure(&case.config, &options, case.unit0_type, case.rate_log2) {
        Ok((config, variant)) => (variant, config),
        Err(why) => {
            let mut config = StandInConfig::zeroed();
            bytemuck::bytes_of_mut(&mut config)[..why.len()].copy_from_slice(why.as_bytes());
            (u32::MAX, config)
        }
    };
    [bytes_of(&variant), bytes_of(&config)].concat()
}
pub fn no_options() -> FragmentOptions {
    FragmentOptions {
        custom_normal: false,
        depth_from_viewport: false,
        host_scissor: false,
        color_unused: false,
        rows_from_top: 0,
        flat_zero: 0,
        flat_one: 0,
        own_pixel: 0,
        hardware_lod: false,
    }
}

#[test]
fn configurations_are_those_of_the_cpp() {
    let golden = include_str!("golden.txt");
    let mut count = [0; VARIANTS as usize + 1];
    for (seed, golden) in golden.lines().enumerate() {
        let case = random_case(seed as u64);
        let answer = answer(&case);
        assert_eq!(format!("{:016x}", hash64(&answer)), golden, "case {seed}");
        let variant = u32::from_le_bytes(answer[..4].try_into().unwrap());
        count[variant.min(VARIANTS) as usize] += 1;
    }
    assert_eq!(count.iter().sum::<u64>(), CASES);
    assert!(count.iter().all(|count| *count > 0), "a variant is not among the cases: {count:?}");
}

/// Makes `golden.txt`. Run it once for the cases, then `oracle.cpp` on them, and then this again.
#[test]
#[ignore = "needs the C++, see oracle.cpp"]
fn golden() {
    let folder = std::env::temp_dir().join("cal3ds-stand-in-oracle");
    std::fs::create_dir_all(&folder).unwrap();
    let cases: Vec<Case> = (0..CASES).map(random_case).collect();
    std::fs::write(folder.join("in.bin"), cast_slice::<_, u8>(&cases)).unwrap();
    let Ok(theirs) = std::fs::read(folder.join("out.bin")) else { return };
    let mut golden = String::new();
    for (seed, (theirs, case)) in theirs.chunks(4 + size_of::<StandInConfig>()).zip(&cases).enumerate() {
        golden += &format!("{:016x}\n", hash64(theirs));
        let ours = answer(case);
        if *theirs != ours {
            let words = |bytes: &[u8]| -> Vec<u32> { pod_collect_to_vec(bytes) };
            let (theirs, ours) = (words(theirs), words(&ours));
            let at = (0..ours.len()).find(|at| theirs[*at] != ours[*at]);
            println!("{seed}: word {at:?}, {:X?} and {:X?}", at.map(|at| theirs[at]), at.map(|at| ours[at]));
        }
    }
    std::fs::write(folder.join("golden.txt"), golden).unwrap();
}

/// The case of `renderer_policies.cpp`.
#[test]
fn which_variant_draws_what() {
    let mut regs = RegsInternal::default();
    regs.lighting.set_disable(true);
    regs.framebuffer.output_merger_mut().set_alphablend_enable(true);
    let made = |regs: &RegsInternal| {
        let mut config = FsConfig::new(regs);
        config.framebuffer.set_depth_from_viewport(true);
        config
    };
    let texture_2d = TextureType::TEXTURE_2D;
    let get = |config: &FsConfig, custom_normal, unit0: TextureType| {
        configure(config, &FragmentOptions { custom_normal, ..no_options() }, unit0.0, 2)
    };
    let known = |config: &FsConfig, unit0| get(config, false, unit0).unwrap();

    // Gas and logic operations stay in the hot plain variants.
    let mut config = made(&regs);
    config.texture.set_fog_mode(FogMode::GAS);
    config.framebuffer.set_logic_op(LogicOp::COPY_INVERTED);
    let (out, variant) = known(&config, texture_2d);
    assert_eq!((variant, out.frame[3], out.stage_count[1], out.stage_count[2]), (variant::LIT, 3, 2, 3));

    // Procedural textures have their own, which shade coarsely too.
    let mut with_proctex = regs;
    with_proctex.texturing.tev_stage0_mut().set_color_source1(TevSource::TEXTURE3);
    let mut config = made(&with_proctex);
    config.proctex.set_enable(true);
    config.proctex.set_noise_enable(true);
    config.proctex.set_separate_alpha(true);
    config.proctex.lut_width = 128;
    let (out, variant) = known(&config, texture_2d);
    assert_eq!((variant, out.proctex0[0], out.proctex0[3]), (variant::PROCTEX_UNLIT, 1 | 8 | 16, 128));
    assert_eq!(out.stage_count[1], 2);
    config.lighting.set_enable(true);
    assert_eq!(known(&config, TextureType::SHADOW_2D).1, variant::PROCTEX_LIT + 1);
    // Into a shadow map with one, for each pixel.
    config.framebuffer.set_shadow_rendering(true);
    let (out, variant) = known(&config, texture_2d);
    assert_eq!((variant, out.stage_count[1]), (variant::SHADOW, 0));

    // Reads of the own pixel, and blending in the shader: for each pixel.
    let mut config = made(&regs);
    config.texture.set_own_pixel(1);
    let (out, variant) = known(&config, texture_2d);
    assert_eq!((variant, out.stage_count[1], out.stage_count[3]), (variant::OWN_PIXEL_FAST, 0, 1));
    config.lighting.set_enable(true);
    let (out, variant) = known(&config, texture_2d);
    assert_eq!((variant, out.stage_count[1]), (variant::OWN_PIXEL_FULL, 0));
    let mut config = made(&regs);
    config.framebuffer.rgb_blend = [BlendEquation::MIN.0, BlendFactor::SOURCE_ALPHA.0, BlendFactor::ONE.0];
    let (out, variant) = known(&config, texture_2d);
    assert_eq!((variant, out.stage_count[1]), (variant::BLEND_FAST, 0));
    let factors = BlendFactor::SOURCE_ALPHA.0 | BlendFactor::ONE.0 << 8;
    assert_eq!(out.blend, [1, factors as i32, 0, 0]);

    // Normals of a texture pack, and what is refused.
    let mut config = made(&regs);
    config.lighting.set_enable(true);
    let (out, variant) = get(&config, true, texture_2d).unwrap();
    assert_eq!((variant, out.lighting[1], out.stage_count[1]), (variant::CUSTOM_NORMAL, 3, 2));
    assert!(get(&config, false, TextureType::SHADOW_CUBE).is_err());
}
