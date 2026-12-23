// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: random draws and fragments, and what the shaders of the C++ make of them.

use super::evaluator::{Outcome, Read};
use super::*;
use crate::fs_config::viewport_depth_range;
use bytemuck::cast_slice;
use cal3ds_common::math::hash64;

/// SplitMix64.
pub struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
    pub fn below(&mut self, limit: u32) -> u32 {
        (self.next() >> 32) as u32 % limit
    }
    pub fn chance(&mut self, one_in: u32) -> bool {
        self.below(one_in) == 0
    }
    pub fn float(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * self.below(1 << 16) as f32 / 65536.0
    }
    pub fn floats<const N: usize>(&mut self, from: f32, to: f32) -> [f32; N] {
        [(); N].map(|()| self.float(from, to))
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u32) as usize]
    }
}

/// A draw, as `oracle.cpp` reads it.
#[derive(Clone, Copy, bytemuck::Pod, Zeroable)]
#[repr(C)]
pub struct Case {
    pub regs: RegsInternal,
    /// Geometry shader, barycentrics, custom border colour, factors for minimum and maximum, logic operations.
    pub profile: u32,
    pub half_combiners: u32,
    pub light_blocks: u32,
    pub flat_zero: u32,
    pub flat_one: u32,
    /// Depth from the viewport, and nobody reads the colour.
    pub depth: u32,
    /// Bits of the texture config that only the renderer knows.
    pub texture_bits: u32,
    /// Times four.
    pub resolution: u32,
}

/// Any registers, but only values for which the C++ writes valid SPIR-V.
pub fn random_case(seed: u64) -> Case {
    let random = &mut Random(seed);
    let mut case = Case::zeroed();
    case.regs.words_mut()[0x40..0x200].fill_with(|| random.next() as u32);
    let regs = &mut case.regs;

    if !random.chance(12) {
        // Otherwise it is often off, or drops every fragment.
        let test = regs.framebuffer.output_merger_mut().alpha_test_mut();
        test.set_func(CompareFunc(1 + random.below(7)));
    }
    if random.chance(2) {
        regs.rasterizer.set_viewport_depth_range(random.pick(&[0, 0x3F0000, 0x3E8000]));
        regs.rasterizer.set_viewport_depth_near_plane(random.pick(&[0x3F0000, 0x3E8000]));
    }

    let texturing = &mut regs.texturing;
    texturing.texture0_mut().set_texture_type(TextureType(random.pick(&[0, 0, 0, 1, 2, 2, 3, 3, 4, 5])));
    texturing.set_fog_mode(FogMode(random.pick(&[0, 0, 0, 5, 5, 5, 5, 7])));
    // Of the other filters the C++ makes no valid shader. `tests.rs` looks at them.
    texturing.proctex_lut_mut().set_filter(ProcTexFilter(random.pick(&[0, 1, 2, 3])));
    for clamp in [ProcTexClamp(random.below(6)), ProcTexClamp(random.below(6))] {
        let proctex = texturing.proctex_mut();
        proctex.set_v_clamp(proctex.u_clamp());
        proctex.set_u_clamp(clamp);
    }
    let modifiers = [0, 1, 2, 3, 4, 5, 8, 9, 12, 13];
    let is_plain = random.chance(3);
    for index in 0..6 {
        let texturing = &mut *texturing;
        let stage = match index {
            0 => texturing.tev_stage0_mut(),
            1 => texturing.tev_stage1_mut(),
            2 => texturing.tev_stage2_mut(),
            3 => texturing.tev_stage3_mut(),
            4 => texturing.tev_stage4_mut(),
            _ => texturing.tev_stage5_mut(),
        };
        if is_plain && random.chance(2) {
            stage.set_sources_raw(0x000F_000F);
            stage.set_modifiers_raw(0);
            stage.set_ops_raw(0);
            stage.set_scales_raw(0);
            continue;
        }
        stage.set_color_modifier1(ColorModifier(random.pick(&modifiers)));
        stage.set_color_modifier2(ColorModifier(random.pick(&modifiers)));
        stage.set_color_modifier3(ColorModifier(random.pick(&modifiers)));
        if !random.chance(4) {
            stage.set_color_op(TevOperation(random.below(10)));
        }
        if !random.chance(4) {
            stage.set_alpha_op(TevOperation(random.pick(&[0, 1, 2, 3, 4, 5, 8, 9])));
        }
        if random.chance(2) {
            // What lighting gives, or does not give.
            stage.set_color_source1(TevSource(1 + random.below(2)));
            stage.set_alpha_source2(TevSource(1 + random.below(2)));
        }
    }

    let lighting = &mut regs.lighting;
    lighting.set_disable(random.chance(4));
    lighting.config0_mut().set_config(LightingConfig(random.pick(&[0, 1, 2, 3, 4, 5, 6, 8, 8])));
    if random.chance(2) {
        lighting.set_max_light_index(random.below(3));
    }
    for light in lighting.light_mut() {
        // Of the four colours, which come first.
        for color in &mut bytemuck::cast_mut::<_, [u32; 16]>(light)[..4] {
            if random.chance(3) {
                *color &= 0xF000_0000;
            }
        }
    }

    case.profile = random.below(32);
    case.half_combiners = random.below(2);
    case.light_blocks = random.below(2);
    if random.chance(2) {
        case.flat_zero = (random.next() & random.next() & random.next()) as u32;
        case.flat_one = (random.next() & random.next()) as u32;
    }
    case.depth = random.below(2) | u32::from(random.chance(16)) << 1;
    if random.chance(2) {
        case.texture_bits = random.below(8) << 21;
        if random.chance(2) {
            case.texture_bits |= random.below(8) << 24;
        }
    }
    case.resolution = random.pick(&[0, 4, 4, 8]);
    case
}

pub struct Shader {
    pub config: FsConfig,
    /// The configuration as it is first, as it is in the end, and the depth range.
    pub facts: Vec<u8>,
    pub words: Vec<u32>,
}
pub fn shader_of(case: &Case) -> Shader {
    let bit = |n: u32| case.profile >> n & 1 != 0;
    let profile = Profile {
        geometry_shader: bit(0),
        shader_barycentric: bit(1),
        custom_border_color: bit(2),
        blend_minmax_factor: bit(3),
        logic_op: bit(4),
        ..Profile::default()
    };
    let mut config = FsConfig::new(&case.regs);
    config.texture.set_hardware_lod(case.resolution != 4);
    let mut facts = bytes_of(&config).to_vec();

    config.framebuffer.set_depth_from_viewport(case.depth & 1 != 0);
    config.texture.raw |= case.texture_bits;
    config.lighting.fold_flat_tables(case.flat_zero, case.flat_one);
    if case.depth & 2 != 0 {
        config.keep_depth_only();
    }
    let words = fragment(&config, &profile, case.half_combiners != 0, case.light_blocks != 0);
    config.apply_profile(&profile);
    facts.extend(bytes_of(&config));
    let range = viewport_depth_range(&case.regs).map_or([0.0; 3], |(min, max)| [1.0, min, max]);
    facts.extend(bytes_of(&range));
    Shader { config, facts, words }
}

/// A texel for each place, and no other place has it. Tables have zeros in them.
pub fn texel((access, set, binding, at): &Read) -> [f32; 4] {
    let mut key = vec![*access as u32, *set, *binding];
    key.extend(at);
    let random = &mut Random(hash64(cast_slice(&key)));
    match access {
        Access::Fetch if random.chance(3) => [0.0; 4],
        Access::Fetch => [random.float(0.0, 1.0), random.float(-0.2, 0.2), random.float(0.0, 1.0), 0.5],
        // Depth and intensity.
        Access::Gather => [(); 4].map(|()| f32::from_bits(random.next() as u32)),
        _ => random.floats(0.0, 1.0),
    }
}

/// Runs a shader for a few fragments.
pub fn outcomes(words: &[u32], seed: u64) -> Vec<Outcome> {
    let mut evaluator = Evaluator::new(words);
    let random = &mut Random(seed);
    let mut uniforms = FsUniforms::zeroed();
    bytemuck::cast_mut::<_, [f32; size_of::<FsUniforms>() / 4]>(&mut uniforms).fill_with(|| random.float(-1.0, 1.0));
    for offset in uniforms.lighting_lut_offset.as_flattened_mut() {
        *offset = random.below(10_000) as i32;
    }
    for offset in [
        &mut uniforms.fog_lut_offset,
        &mut uniforms.proctex_noise_lut_offset,
        &mut uniforms.proctex_color_map_offset,
        &mut uniforms.proctex_alpha_map_offset,
        &mut uniforms.proctex_lut_offset,
        &mut uniforms.proctex_diff_lut_offset,
        &mut uniforms.shadow_texture_bias,
    ] {
        *offset = random.below(10_000) as i32;
    }
    uniforms.alphatest_ref = random.below(256) as i32;
    uniforms.scissor = [60, 60, 200, 220];
    for color in uniforms.const_color.iter_mut().chain([&mut uniforms.combiner_buffer_color]) {
        *color = [(); 4].map(|()| random.below(256) as f32 * (1.0 / 255.0));
    }
    for size in &mut uniforms.texture_size {
        *size = [64.0, 32.0, 1.0 / 64.0, 1.0 / 32.0];
    }

    let wide = Value::V([(); 3].map(|()| Value::vector(&random.floats::<4>(-1.0, 1.0))).to_vec());
    (0..4)
        .map(|n| {
            // Most are inside of the scissor.
            let position = if n == 0 { random.floats(0.0, 300.0) } else { random.floats::<4>(64.0, 200.0) };
            let mut inputs: HashMap<u32, Value> = HashMap::new();
            let mut vector = |location, values: &[f32]| inputs.insert(location, Value::vector(values));
            vector(attribute::COLOUR, &random.floats::<4>(-0.1, 1.1));
            vector(attribute::TEXCOORD0, &random.floats::<2>(-0.1, 1.1));
            vector(attribute::TEXCOORD1, &random.floats::<2>(-0.5, 3.5));
            vector(attribute::TEXCOORD2, &random.floats::<2>(0.0, 1.0));
            vector(attribute::VIEW, &random.floats::<3>(-1.0, 1.0));
            vector(attribute::TANGENT, &random.floats::<3>(-1.0, 1.0));
            match evaluator.input_len(attribute::NORMQUAT) {
                12 => _ = inputs.insert(attribute::NORMQUAT, wide.clone()),
                len => vector(attribute::NORMQUAT, &random.floats::<4>(-1.0, 1.0)[..len]).map_or((), |_| ()),
            }
            inputs.insert(attribute::TEXCOORD0_W, Value::F(random.float(0.5, 1.5)));
            inputs.insert(attribute::W_DEPTH, Value::F(random.float(0.0, 1.0)));
            let [x, y, ..] = position;
            evaluator.run(&Fragment {
                inputs,
                position: [x, y, random.float(-1.0, 0.0), 1.0],
                barycentric: random.floats(0.0, 1.0),
                uniforms: bytes_of(&uniforms),
                texel: &texel,
            })
        })
        .collect()
}

/// Of all that `facts` and `outcomes` say.
fn hash(facts: &[u8], outcomes: &[Outcome]) -> u64 {
    let mut all = facts.to_vec();
    for outcome in outcomes {
        all.push(outcome.is_killed.into());
        for value in outcome.color.iter().flatten().chain(&outcome.depth) {
            // Which NaN it is, and the sign of a zero, are not the point.
            let value = if value.is_nan() { f32::NAN } else { value + 0.0 };
            all.extend(value.to_bits().to_le_bytes());
        }
        for (access, set, binding, at) in &outcome.reads {
            all.extend(bytes_of(&[*access as u32, *set, *binding]));
            all.extend(cast_slice::<u32, u8>(at));
        }
    }
    hash64(&all)
}

pub const COUNT: u64 = 600;
const GOLDEN: &str = include_str!("golden.txt");

/// The shaders of the C++ and the ones from here, run on the same fragments, give the same bits, look up the same places
/// and are of half precision at the same steps.
#[test]
fn the_shaders_do_what_those_of_the_cpp_do() {
    let golden: Vec<&str> = GOLDEN.lines().collect();
    assert_eq!(golden.len() as u64, COUNT);
    let wrong: Vec<u64> = (0..COUNT)
        .filter(|&seed| {
            let shader = shader_of(&random_case(seed));
            format!("{:016x}", hash(&shader.facts, &outcomes(&shader.words, seed))) != golden[seed as usize]
        })
        .collect();
    assert!(wrong.is_empty(), "{} are not the same: {wrong:?}", wrong.len());
}

/// Makes `golden.txt`. Run it once for the cases, then `oracle.cpp` on them, and then this again.
#[test]
#[ignore = "needs the C++ generator, see oracle.cpp"]
fn golden() {
    let folder = std::env::temp_dir().join("cal3ds-fs-oracle");
    std::fs::create_dir_all(&folder).unwrap();
    let cases: Vec<Case> = (0..COUNT).map(random_case).collect();
    std::fs::write(folder.join("in.bin"), cast_slice::<Case, u8>(&cases)).unwrap();
    let Ok(out) = std::fs::read(folder.join("out.bin")) else { return };
    let mut rest = &out[..];
    let mut take = |len: usize| rest.split_off(..len).unwrap();
    let mut golden = String::new();
    for (seed, case) in cases.iter().enumerate() {
        let facts = take(2 * size_of::<FsConfig>() + 12).to_vec();
        let len = u32::from_le_bytes(take(4).try_into().unwrap()) as usize;
        let words: Vec<u32> = bytemuck::pod_collect_to_vec(take(len * 4));
        let theirs = outcomes(&words, seed as u64);
        golden += &format!("{:016x}\n", hash(&facts, &theirs));

        let ours = shader_of(case);
        if facts != ours.facts {
            println!("{seed}: facts\n{facts:02x?}\n{:02x?}", ours.facts);
        }
        for (n, (a, b)) in theirs.iter().zip(outcomes(&ours.words, seed as u64)).enumerate() {
            if hash(&[], std::slice::from_ref(a)) != hash(&[], std::slice::from_ref(&b)) {
                println!("{seed}.{n}:\n  C++  {a:?}\n  Rust {b:?}\n  {:?}", ours.config);
                break;
            }
        }
        let (theirs, ours) = (Evaluator::new(&words), Evaluator::new(&ours.words));
        for (name, theirs, ours) in [
            ("relaxed", theirs.relaxed_count(), ours.relaxed_count()),
            ("size", theirs.module.all_inst_iter().count(), ours.module.all_inst_iter().count()),
            ("modes", theirs.module.execution_modes.len(), ours.module.execution_modes.len()),
            ("capabilities", theirs.module.capabilities.len(), ours.module.capabilities.len()),
            ("interface", theirs.module.entry_points[0].operands.len(), ours.module.entry_points[0].operands.len()),
        ] {
            if theirs != ours {
                println!("{seed}: {name} {theirs} {ours}");
            }
        }
    }
    std::fs::write(folder.join("golden.txt"), golden).unwrap();
}
