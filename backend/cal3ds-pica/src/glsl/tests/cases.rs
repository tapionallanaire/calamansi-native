// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: random draws and programs, and what the C++ writes for them.

use super::super::*;
use crate::regs::*;
use crate::shader_gen::GsConfig;
use bytemuck::{Pod, Zeroable, cast_slice};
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
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u32) as usize]
    }
}

/// A draw, as `oracle.cpp` reads it.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct Draw {
    pub regs: RegsInternal,
    /// Geometry shader, barycentrics, custom border colour, factors for minimum and maximum, logic operations,
    /// interlock.
    pub profile: u32,
    pub custom_normal: u32,
    pub flat_zero: u32,
    pub flat_one: u32,
    /// Depth from the viewport, and nobody reads the colour.
    pub depth: u32,
    /// Bits of the texture config that only the renderer knows.
    pub texture_bits: u32,
}
/// Any registers, but only values for which the C++ writes GLSL.
pub fn random_draw(seed: u64) -> Draw {
    let random = &mut Random(seed);
    let mut draw = Draw::zeroed();
    bytemuck::cast_mut::<_, [u32; 0x300]>(&mut draw.regs).fill_with(|| random.next() as u32);
    let regs = &mut draw.regs;
    let merger = regs.framebuffer.output_merger_mut();
    if !random.chance(12) {
        // Otherwise it often drops every fragment.
        merger.alpha_test_mut().set_func(CompareFunc(1 + random.below(7)));
    }
    if merger.logic_op() == LogicOp::COPY_INVERTED {
        merger.set_logic_op(LogicOp::SET);
    }
    if random.chance(2) {
        let blending = merger.alpha_blending_mut();
        blending.set_blend_equation_rgb(BlendEquation(random.below(5)));
        blending.set_blend_equation_a(BlendEquation(random.below(5)));
    }
    // Three quarters of all are no shadow maps.
    merger.set_fragment_operation_mode(FragmentOperationMode(random.pick(&[0, 0, 0, 3])));
    let texturing = &mut regs.texturing;
    texturing.set_fog_mode(FogMode(random.pick(&[0, 0, 0, 5, 5, 5, 5, 7])));
    texturing.proctex_lut_mut().set_filter(ProcTexFilter(random.below(6)));
    if random.chance(4) {
        texturing.tev_stage2_mut().set_sources_raw(0x000F_000F);
        texturing.tev_stage2_mut().set_modifiers_raw(0);
        texturing.tev_stage2_mut().set_ops_raw(0);
        texturing.tev_stage2_mut().set_scales_raw(0);
    }
    let lighting = &mut regs.lighting;
    lighting.set_disable(random.chance(4));
    lighting.config0_mut().set_config(LightingConfig(random.below(9)));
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

    draw.profile = random.below(64);
    draw.custom_normal = random.chance(4).into();
    if random.chance(2) {
        draw.flat_zero = (random.next() & random.next() & random.next()) as u32;
        draw.flat_one = (random.next() & random.next()) as u32;
    }
    draw.depth = random.below(2) | u32::from(random.chance(16)) << 1;
    draw.texture_bits = random.below(2) << 20;
    if random.chance(2) {
        draw.texture_bits |= random.below(8) << 21;
        if random.chance(2) {
            draw.texture_bits |= random.below(8) << 24;
        }
    }
    draw
}
pub fn source_of_draw(draw: &Draw) -> String {
    let bit = |n: u32| draw.profile >> n & 1 != 0;
    let profile = Profile {
        geometry_shader: bit(0),
        shader_barycentric: bit(1),
        custom_border_color: bit(2),
        blend_minmax_factor: bit(3),
        logic_op: bit(4),
        shader_interlock: bit(5),
        ..Profile::default()
    };
    let mut config = FsConfig::new(&draw.regs);
    config.framebuffer.set_depth_from_viewport(draw.depth & 1 != 0);
    config.texture.raw |= draw.texture_bits;
    config.lighting.fold_flat_tables(draw.flat_zero, draw.flat_one);
    if draw.depth & 2 != 0 {
        config.keep_depth_only();
    }
    fragment(&config, draw.custom_normal != 0, &profile)
}

/// A vertex program, as `oracle.cpp` reads it.
#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct VertexCase {
    pub code: [u32; 512],
    pub swizzles: [u32; 128],
    pub entry: u32,
    pub outputs: u32,
    pub output_map: [u32; 16],
    pub bool_mask: u32,
    pub bool_values: u32,
    pub wide: u32,
    pub output_total: u32,
    pub output_attributes: [u32; 7],
    /// Clip planes, geometry shader, accurate products, tangent basis.
    pub extra: u32,
    pub load_flags: [u32; 16],
}
impl VertexCase {
    pub fn gs_config(&self) -> GsConfig {
        GsConfig {
            vs_outputs: self.outputs,
            gs_outputs: self.outputs,
            vs_output_total: self.output_total,
            output_attributes: self.output_attributes,
        }
    }
}
pub fn source_of_program(case: &VertexCase) -> Option<String> {
    let mut setup = ShaderSetup::new();
    setup.write_program(0, &case.code);
    setup.write_swizzles(0, &case.swizzles);
    let config = VsConfig {
        entry: case.entry,
        outputs: case.outputs,
        output_map: case.output_map,
        bool_mask: case.bool_mask as u16,
        bool_values: case.bool_values as u16,
        wide_top_screen: case.wide as u8,
        gs: case.gs_config(),
        ..VsConfig::default()
    };
    let bit = |n: u32| case.extra >> n & 1 != 0;
    let extra = VsExtra {
        clip_planes: bit(0),
        geometry_shader: bit(1),
        accurate_mul: bit(2),
        tangent_basis: bit(3),
        load_flags: case.load_flags.map(|flags| flags as u8),
    };
    vertex(&setup, &config, &extra)
}

// Upper six bits of the instructions that are not plain arithmetic.
const CMP: u32 = 0x2E;
const MADI: u32 = 0x30;
const MAD: u32 = 0x38;
pub const NOP: u32 = 0x21 << 26;
pub const END: u32 = 0x22 << 26;
pub const fn flow(op: u32, condition: u32, target: u32, count: u32) -> u32 {
    op << 26 | condition << 22 | target << 10 | count
}
pub const CALL: u32 = 0x24;
pub const CALLC: u32 = 0x25;
pub const CALLU: u32 = 0x26;
pub const IFU: u32 = 0x27;
pub const IFC: u32 = 0x28;
pub const LOOP: u32 = 0x29;
pub const JMPC: u32 = 0x2C;
pub const JMPU: u32 = 0x2D;

/// Writes a program of blocks inside of each other.
struct Assembler<'a> {
    random: &'a mut Random,
    code: Vec<u32>,
    /// Calls to functions that are written behind the main part.
    calls: Vec<usize>,
}
impl Assembler<'_> {
    fn arithmetic(&mut self) {
        // A third of the registers are inputs, as for `mov` with one of those in its second place, which it does not
        // have.
        let mut register = || self.random.pick(&[0, 0x10, 0x10]) + self.random.below(8);
        let (a, b, c, temporary) = (register(), register(), register(), 0x10 + self.random.below(16));
        let wide = if self.random.chance(2) { 0x20 + self.random.below(96) } else { a };
        let op = self.random.pick(&[
            0x00, 0x01, 0x02, 0x03, 0x05, 0x06, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x12, 0x13, 0x18, 0x1A,
            0x1B, CMP, MAD, MADI,
        ]);
        // The C++ leaves the guard of rcp and rsq behind if they write nothing.
        let dest = if self.random.chance(3) && !matches!(op, 0x0E | 0x0F) { self.random.below(16) } else { temporary };
        let mut descriptor = self.random.below(if op >= MADI { 32 } else { 128 });
        if matches!(op, 0x0E | 0x0F) && descriptor == 0 {
            descriptor = 1;
        }
        let address = self.random.below(4);
        self.code.push(match op {
            CMP => {
                CMP << 26 | self.random.below(8) << 24 | self.random.below(8) << 21 | wide << 12 | b << 7 | descriptor
            }
            MAD => op << 26 | dest << 24 | address << 22 | a << 17 | wide << 10 | c << 5 | descriptor,
            MADI => op << 26 | dest << 24 | address << 22 | a << 17 | b << 12 | wide << 5 | descriptor,
            0x18.. => op << 26 | dest << 21 | address << 19 | b << 14 | wide << 7 | descriptor,
            _ => op << 26 | dest << 21 | address << 19 | wide << 12 | b << 7 | descriptor,
        });
    }
    fn block(&mut self, depth: u32, len: u32) {
        let begin = self.code.len();
        let mut jumps: Vec<usize> = vec![];
        for _ in 0..1 + self.random.below(len) {
            // Jumps go to a later place of the same block, and now and then back.
            jumps.retain(|&at| {
                let lands = self.random.chance(3) && self.code.len() > at + 1;
                if lands {
                    self.code[at] |= (self.code.len() as u32) << 10;
                }
                !lands
            });
            let (condition, uniform) = (self.random.below(16), self.random.below(16));
            let at = self.code.len();
            match self.random.below(if depth < 4 { 16 } else { 11 }) {
                0..8 => self.arithmetic(),
                8 => {
                    jumps.push(at);
                    let count = self.random.below(2);
                    self.code.push(if count == 0 { flow(JMPC, condition, 0, 0) } else { flow(JMPU, uniform, 0, 1) });
                }
                // Only in the main part: the C++ then takes the pieces around the jump for ones that jump back, too.
                9 if depth == 0 && self.random.chance(3) => {
                    let target = begin as u32 + self.random.below((at - begin) as u32 + 1);
                    self.code.push(flow(JMPU, uniform, target, 0));
                }
                9..11 => {
                    self.calls.push(at);
                    let call = [flow(CALL, 0, 0, 0), flow(CALLC, condition, 0, 0), flow(CALLU, uniform, 0, 0)];
                    self.code.push(self.random.pick(&call));
                }
                11..14 => {
                    self.code.push(flow(self.random.pick(&[IFU, IFC]), condition, 0, 0));
                    self.block(depth + 1, 4);
                    let first_end = self.code.len();
                    if self.random.chance(2) {
                        self.block(depth + 1, 4);
                    }
                    self.code[at] |= (first_end as u32) << 10 | (self.code.len() - first_end) as u32;
                }
                14 => {
                    self.code.push(flow(LOOP, uniform & 3, 0, 0));
                    self.block(depth + 1, 5);
                    self.code[at] |= (self.code.len() as u32 - 1) << 10;
                }
                _ => self.code.push(if self.random.chance(3) && depth > 0 { END } else { NOP }),
            }
        }
        for at in jumps {
            self.code[at] |= (self.code.len() as u32) << 10;
        }
        self.code.push(NOP);
    }
}
pub fn random_vertex_case(seed: u64) -> VertexCase {
    let random = &mut Random(!seed);
    let mut assembler = Assembler { random: &mut *random, code: vec![NOP; 3], calls: vec![] };
    assembler.block(0, 14);
    assembler.code.push(END);
    // Functions call functions behind them only.
    for depth in 1..4 {
        let calls = std::mem::take(&mut assembler.calls);
        let functions = [(); 2].map(|()| {
            let begin = assembler.code.len();
            assembler.block(depth, 5);
            (begin, assembler.code.len() - begin)
        });
        for call in calls {
            let (begin, len) = assembler.random.pick(&functions);
            assembler.code[call] |= (begin as u32) << 10 | len as u32;
        }
    }
    for call in assembler.calls {
        assembler.code[call] = NOP;
    }
    let code = assembler.code;

    let mut case = VertexCase::zeroed();
    // Programs that do not fit are cut off, and not translated.
    let len = code.len().min(case.code.len());
    case.code[..len].copy_from_slice(&code[..len]);
    case.swizzles.fill_with(|| random.next() as u32);
    for swizzle in &mut case.swizzles[1..] {
        if *swizzle & 0xF == 0 {
            *swizzle |= 0xF;
        }
    }
    case.entry = random.below(4);
    case.output_map = [16; 16];
    for to in &mut case.output_map {
        if !random.chance(4) {
            *to = case.outputs;
            case.outputs += 1;
        }
    }
    case.bool_mask = if random.chance(2) { random.below(1 << 16) } else { 0 };
    case.bool_values = random.below(1 << 16);
    case.wide = random.below(2);
    case.output_total = random.below(8);
    for attributes in &mut case.output_attributes {
        *attributes = [(); 4].map(|()| random.below(24)).into_iter().fold(0, |all, semantic| all << 8 | semantic);
    }
    case.extra = random.below(16);
    case.load_flags = [(); 16].map(|()| random.pick(&[0, 1, 2, 4, 9, 10, 12]));
    case
}

/// Without comments, indentation and empty lines, and without what gives an outer loop its counter back.
fn normalized(source: &str) -> String {
    let lines = source.lines().map(|line| line.split("//").next().unwrap().trim());
    let lines = lines.filter(|line| !line.is_empty() && !line.contains("loop_depth") && !line.starts_with("int outer"));
    lines.collect::<Vec<_>>().join("\n")
}

pub const DRAWS: u64 = 600;
pub const PROGRAMS: u64 = 600;
/// One source after the other, in the order of the C++.
fn all_sources() -> Vec<String> {
    let draws = (0..DRAWS).map(|seed| source_of_draw(&random_draw(seed)));
    let programs = (0..PROGRAMS).map(|seed| source_of_program(&random_vertex_case(seed)).unwrap_or_default());
    let geometry = (0..32).map(|seed| fixed_geometry(&random_vertex_case(seed).gs_config(), seed % 2 != 0));
    let trivial = (0..8).map(|n: u32| trivial_vertex(n & 1 != 0, n & 2 != 0, n & 4 != 0));
    draws.chain(programs).chain(geometry).chain(trivial).map(|source| normalized(&source)).collect()
}

#[test]
fn the_sources_are_those_of_the_cpp() {
    let golden: Vec<&str> = include_str!("golden.txt").lines().collect();
    let sources = all_sources();
    assert_eq!(golden.len(), sources.len());
    let is_same = |n: &usize| format!("{:016x}", hash64(sources[*n].as_bytes())) == golden[*n];
    let wrong: Vec<usize> = (0..golden.len()).filter(|n| !is_same(n)).collect();
    assert!(wrong.is_empty(), "{} are not the same: {wrong:?}", wrong.len());
}

/// Makes `golden.txt`. Run it once for the cases, then `oracle.cpp` on them, and then this again.
#[test]
#[ignore = "needs the C++ generators, see oracle.cpp"]
fn golden() {
    let folder = std::env::temp_dir().join("cal3ds-glsl-oracle");
    std::fs::create_dir_all(&folder).unwrap();
    let draws: Vec<Draw> = (0..DRAWS).map(random_draw).collect();
    let programs: Vec<VertexCase> = (0..PROGRAMS).map(random_vertex_case).collect();
    std::fs::write(folder.join("draws.bin"), cast_slice::<_, u8>(&draws)).unwrap();
    std::fs::write(folder.join("programs.bin"), cast_slice::<_, u8>(&programs)).unwrap();
    let Ok(theirs) = std::fs::read_to_string(folder.join("out.txt")) else { return };
    let theirs: Vec<String> = theirs.split_terminator('\0').map(normalized).collect();
    let mut golden = String::new();
    for (n, (theirs, ours)) in theirs.iter().zip(all_sources()).enumerate() {
        put!(golden, "{:016x}\n", hash64(theirs.as_bytes()));
        if *theirs != ours {
            println!("{n}: {} and {} lines", theirs.lines().count(), ours.lines().count());
            let pair = theirs.lines().zip(ours.lines()).find(|(a, b)| a != b);
            println!("  C++  {:?}\n  Rust {:?}", pair.map(|pair| pair.0), pair.map(|pair| pair.1));
            std::fs::write(folder.join(format!("{n}.cpp.txt")), theirs).unwrap();
            std::fs::write(folder.join(format!("{n}.rust.txt")), ours).unwrap();
        }
    }
    std::fs::write(folder.join("golden.txt"), golden).unwrap();
}
