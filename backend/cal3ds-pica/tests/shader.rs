// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-tests-shader`: PICA shader and float type tests.
//!
//! The cases of `tests/video_core/shader.cpp`, on both engines as in the C++: the interpreter everywhere, the JIT on
//! arm64. Unlike the tests beside the JIT, which compare it with the interpreter, these hold it to the values of the C++.
//!
//! Those of `pica_types.cpp` are in `src/accelerated/float_tests.rs`, together with every other value of each format.

use bytemuck::Zeroable;
use cal3ds_pica::F24;
use cal3ds_pica::fs_config::FsConfig;
use cal3ds_pica::regs::{LightingBumpMode, RegsInternal};
use cal3ds_pica::shader::{AttributeBuffer, Emitter, ShaderEngine, ShaderSetup, ShaderUnit, engine};
use cal3ds_pica::shader_gen::{Profile, VsConfig, VsExtra, attribute, load};
use cal3ds_pica::{fs_spirv, glsl, vs_spirv};

const NAN: f32 = f32::NAN;
const INF: f32 = f32::INFINITY;

/// Registers as an instruction names them. The first output has the number of the first input.
const OUTPUT: u32 = 0;
const INPUT: u32 = 0;
const INPUT2: u32 = 1;
const TEMPORARY: u32 = 0x10;
const UNIFORM: u32 = 0x20;

const ADD: u32 = 0x00;
const DP3: u32 = 0x01;
const DP4: u32 = 0x02;
const DPH: u32 = 0x03;
const EX2: u32 = 0x05;
const LG2: u32 = 0x06;
const MUL: u32 = 0x08;
const SGE: u32 = 0x09;
const SLT: u32 = 0x0A;
const FLR: u32 = 0x0B;
const MAX: u32 = 0x0C;
const MIN: u32 = 0x0D;
const RCP: u32 = 0x0E;
const RSQ: u32 = 0x0F;
const MOVA: u32 = 0x12;
const MOV: u32 = 0x13;
const CALL: u32 = 0x24;
const IFC: u32 = 0x28;
const LOOP: u32 = 0x29;
const NOP: u32 = 0x21 << 26;
const END: u32 = 0x22 << 26;

/// With operand descriptor 0.
const fn arithmetic(op: u32, dest: u32, src1: u32, src2: u32) -> u32 {
    op << 26 | dest << 21 | src1 << 12 | src2 << 7
}
/// Adds a0.x to the number of a uniform.
const RELATIVE: u32 = 1 << 19;
const fn flow(op: u32, condition: u32, target: u32, count: u32) -> u32 {
    op << 26 | condition << 22 | target << 10 | count
}
/// Operand descriptor. Sources that name fewer than four components go on with x.
fn descriptor(mask: &str, source: &str) -> u32 {
    let place = |component| "xyzw".find(component).unwrap() as u32;
    let mask = mask.chars().fold(0, |mask, component| mask | 8 >> place(component));
    let selector = source.chars().enumerate().fold(0, |all, (i, component)| all | place(component) << (6 - 2 * i));
    mask | selector << 5 | selector << 14 | selector << 23
}

/// What the C++ gets from its template parameter.
#[derive(Clone, Copy, PartialEq)]
enum Engine {
    Interpreter,
    #[cfg(target_arch = "aarch64")]
    Jit,
}
macro_rules! on_both_engines {
    ($($test:ident),* $(,)?) => {
        mod interpreter {
            $(#[test] fn $test() { super::$test(super::Engine::Interpreter); })*
        }
        #[cfg(target_arch = "aarch64")]
        mod jit {
            $(#[test] fn $test() { super::$test(super::Engine::Jit); })*
        }
    };
}
on_both_engines! {
    add, call, dp3, dp4, dph, lg2, ex2, mul, sge, slt, flr, max, min, rcp, rsq, setemit, uniform_read,
    address_register_offset, dest_mask, mad, nested_loop, conditional, source_swizzle,
}

struct Shader {
    setup: ShaderSetup,
    engine: Box<dyn ShaderEngine>,
}
impl Shader {
    fn with_descriptor(on: Engine, program: &[u32], descriptor: u32) -> Self {
        let mut setup = ShaderSetup::new();
        setup.write_program(0, program);
        setup.write_swizzles(0, &[descriptor]);
        let mut engine = engine(on != Engine::Interpreter);
        engine.prepare(&mut setup, 0);
        // Without executable memory the engine of the JIT interprets, and would pass for nothing.
        assert_eq!(setup.cached_shader.is_some(), on != Engine::Interpreter);
        Self { setup, engine }
    }
    fn new(on: Engine, program: &[u32]) -> Self {
        Self::with_descriptor(on, program, descriptor("xyzw", "xyzw"))
    }
    /// One instruction with two operands.
    fn of(on: Engine, op: u32) -> Self {
        Self::new(on, &[arithmetic(op, OUTPUT, INPUT, INPUT2), END])
    }
    /// The first output.
    fn run_on(&self, unit: &mut ShaderUnit, inputs: &[[f32; 4]], emitter: Option<&mut dyn Emitter>) -> [f32; 4] {
        for (to, from) in unit.input.iter_mut().zip(inputs) {
            *to = from.map(F24::new);
        }
        unit.temporary = Zeroable::zeroed();
        self.engine.run(&self.setup, unit, emitter);
        unit.output[unit.bank()][0].map(F24::get)
    }
    fn run(&self, inputs: &[[f32; 4]]) -> [f32; 4] {
        self.run_on(&mut ShaderUnit::default(), inputs, None)
    }
    /// x of the result, with inputs that have only an x.
    fn x<const N: usize>(&self, inputs: [f32; N]) -> f32 {
        self.run(&inputs.map(only_x))[0]
    }
}
fn only_x(x: f32) -> [f32; 4] {
    [x, 0.0, 0.0, 0.0]
}
/// `Catch::Approx`, whose margin is 0 unless given.
#[track_caller]
fn near(value: f32, expected: f32, margin: f32) {
    let difference = f64::from(value) - f64::from(expected);
    let relative = f64::from(f32::EPSILON) * 100.0 * f64::from(expected).abs();
    assert!(difference.abs() <= relative.max(margin.into()), "{value} is not {expected}");
}

fn add(on: Engine) {
    let shader = Shader::of(on, ADD);
    assert_eq!(shader.x([1.0, -1.0]), 0.0);
    assert_eq!(shader.x([0.0, -0.0]), 0.0);
    assert!(shader.x([INF, -INF]).is_nan());
    assert!(shader.x([INF, 1.0]).is_infinite());
    assert!(shader.x([INF, -1.0]).is_infinite());
}

fn call(on: Engine) {
    // 0 calls foo at 2, which calls ex2 at 4.
    let ex2 = arithmetic(EX2, OUTPUT, INPUT, 0);
    let shader = Shader::new(on, &[flow(CALL, 0, 2, 1), END, flow(CALL, 0, 4, 1), END, ex2, END]);
    near(shader.x([0.0]), 1.0, 0.0);
}

fn dot_product(on: Engine, op: u32, of_ones: f32, of_zero_and_one: f32) {
    let shader = Shader::of(on, op);
    let dot = |a: f32, b: f32| shader.run(&[[a; 4], [b; 4]])[0];
    assert_eq!(dot(INF, 0.0), 0.0);
    assert!(dot(NAN, 0.0).is_nan());
    assert_eq!(dot(1.0, 1.0), of_ones);
    assert_eq!(dot(0.0, 1.0), of_zero_and_one);
}
fn dp3(on: Engine) {
    dot_product(on, DP3, 3.0, 0.0);
}
fn dp4(on: Engine) {
    dot_product(on, DP4, 4.0, 0.0);
}
fn dph(on: Engine) {
    dot_product(on, DPH, 4.0, 1.0);
}

fn lg2(on: Engine) {
    let shader = Shader::of(on, LG2);
    assert!(shader.x([NAN]).is_nan());
    assert!(shader.x([-1.0]).is_nan());
    assert_eq!(shader.x([0.0]), -INF);
    near(shader.x([4.0]), 2.0, 0.0);
    near(shader.x([64.0]), 6.0, 0.0);
    near(shader.x([1e24]), 79.726_27, 0.0);
}

fn ex2(on: Engine) {
    let shader = Shader::of(on, EX2);
    assert!(shader.x([NAN]).is_nan());
    near(shader.x([-800.0]), 0.0, 0.0);
    near(shader.x([0.0]), 1.0, 0.0);
    near(shader.x([2.0]), 4.0, 0.0);
    near(shader.x([6.0]), 64.0, 0.0);
    near(shader.x([79.726_27]), 1e24, 0.0);
    assert_eq!(shader.x([800.0]), INF);
}

fn mul(on: Engine) {
    let shader = Shader::of(on, MUL);
    assert_eq!(shader.x([1.0, -1.0]), -1.0);
    assert_eq!(shader.x([-1.0, 1.0]), -1.0);
    // Infinity times zero is zero, whichever comes first.
    assert_eq!(shader.x([INF, 0.0]), 0.0);
    assert_eq!(shader.x([0.0, -INF]), 0.0);
    assert!(shader.x([NAN, 0.0]).is_nan());
    assert_eq!(shader.x([INF, INF]), INF);
    assert_eq!(shader.x([INF, -INF]), -INF);
}

/// Each pair, and whether the first is at least the second and whether it is less.
const COMPARED: [([f32; 2], f32, f32); 9] = [
    ([INF, 0.0], 1.0, 0.0),
    ([0.0, INF], 0.0, 1.0),
    ([NAN, 0.0], 0.0, 0.0),
    ([0.0, NAN], 0.0, 0.0),
    ([INF, INF], 1.0, 0.0),
    ([INF, -INF], 1.0, 0.0),
    ([-INF, INF], 0.0, 1.0),
    ([1.0, -1.0], 1.0, 0.0),
    ([-1.0, 1.0], 0.0, 1.0),
];
fn sge(on: Engine) {
    let shader = Shader::of(on, SGE);
    for (inputs, at_least, _) in COMPARED {
        assert_eq!(shader.x(inputs), at_least, "{inputs:?}");
    }
}
fn slt(on: Engine) {
    let shader = Shader::of(on, SLT);
    for (inputs, _, less) in COMPARED {
        assert_eq!(shader.x(inputs), less, "{inputs:?}");
    }
}

fn flr(on: Engine) {
    let shader = Shader::of(on, FLR);
    assert_eq!([0.5, -0.5, 1.5, -1.5].map(|x| shader.x([x])), [0.0, -1.0, 1.0, -2.0]);
    assert!(shader.x([NAN]).is_nan());
    assert!(shader.x([INF]).is_infinite());
}

fn max(on: Engine) {
    let shader = Shader::of(on, MAX);
    assert_eq!(shader.x([1.0, 0.0]), 1.0);
    assert_eq!(shader.x([0.0, 1.0]), 1.0);
    assert_eq!(shader.x([0.0, INF]), INF);
    // 3dbrew says that the maximum of 0 and -INF is -INF. The C++ leaves that case out, as neither engine does it.
    assert!(shader.x([0.0, NAN]).is_nan());
    assert_eq!(shader.x([NAN, 0.0]), 0.0);
    assert_eq!(shader.x([-INF, INF]), INF);
}
fn min(on: Engine) {
    let shader = Shader::of(on, MIN);
    assert_eq!(shader.x([1.0, 0.0]), 0.0);
    assert_eq!(shader.x([0.0, 1.0]), 0.0);
    assert_eq!(shader.x([0.0, INF]), 0.0);
    assert_eq!(shader.x([0.0, -INF]), -INF);
    assert!(shader.x([0.0, NAN]).is_nan());
    assert_eq!(shader.x([NAN, 0.0]), 0.0);
    assert_eq!(shader.x([-INF, INF]), -INF);
}

/// Numbers, and how far off the result may be: the engines may estimate.
const ESTIMATED: [(f32, f32); 9] = [
    (16.0, 0.001),
    (8.0, 0.001),
    (4.0, 0.001),
    (2.0, 0.001),
    (1.0, 0.001),
    (0.5, 0.001),
    (0.25, 0.001),
    (0.125, 0.002),
    (0.0625, 0.004),
];
// The C++ leaves out -0, for which the PICA gives INF against IEEE.
fn rcp(on: Engine) {
    let shader = Shader::of(on, RCP);
    assert_eq!(shader.x([0.0]), INF);
    assert_eq!(shader.x([INF]), 0.0);
    assert!(shader.x([NAN]).is_nan());
    for (x, margin) in ESTIMATED {
        near(shader.x([x]), 1.0 / x, margin);
    }
}
fn rsq(on: Engine) {
    let shader = Shader::of(on, RSQ);
    assert!(shader.x([-2.0]).is_nan());
    assert_eq!(shader.x([INF]), 0.0);
    assert!(shader.x([-INF]).is_nan());
    assert!(shader.x([NAN]).is_nan());
    for (x, margin) in ESTIMATED {
        near(shader.x([x]), 1.0 / x.sqrt(), margin);
    }
}

fn setemit(on: Engine) {
    #[derive(Default)]
    struct Emit(Vec<(u8, bool, bool)>);
    impl Emitter for Emit {
        fn set(&mut self, vertex: u8, primitive: bool, winding: bool) {
            self.0.push((vertex, primitive, winding));
        }
        fn emit(&mut self, _: &AttributeBuffer) {
            unreachable!("nothing emits");
        }
    }
    for winding in [false, true] {
        for primitive in [false, true] {
            for vertex in 0..=3u8 {
                let word = 0x2B << 26 | u32::from(vertex) << 24 | u32::from(primitive) << 23 | u32::from(winding) << 22;
                let mut emit = Emit::default();
                Shader::new(on, &[word, END]).run_on(&mut ShaderUnit::default(), &[only_x(1.0)], Some(&mut emit));
                assert_eq!(emit.0, [(vertex, primitive, winding)]);
            }
        }
    }
}

/// `mova a0.x, v0.x` and `mov o0, c[base + a0.x]`. The address register in MOVA itself is for nothing: its source is
/// an input.
fn uniform_reader(on: Engine, base: u32) -> Shader {
    let mova = arithmetic(MOVA, 0, INPUT, 0) | RELATIVE;
    Shader::new(on, &[mova, arithmetic(MOV, OUTPUT, UNIFORM + base, 0) | RELATIVE, END])
}
fn grey(step: usize) -> [f32; 4] {
    let colour = (step as f32 * 2.0) / 255.0;
    [colour, colour, colour, 1.0]
}

fn uniform_read(on: Engine) {
    let mut shader = uniform_reader(on, 0);
    shader.setup.uniforms.f = std::array::from_fn(|i| grey(i).map(F24::new));
    for i in 0..96 {
        // The fraction tests that the number is cut off, not rounded.
        let fraction = (i % 17) as f32 / 17.0;
        assert_eq!(shader.run(&[only_x(i as f32 + fraction)]), grey(i), "c{i}");
    }
}

fn address_register_offset(on: Engine) {
    let mut shader = uniform_reader(on, 40);
    let uniform = |i: usize| grey(0x60 - i);
    shader.setup.uniforms.f = std::array::from_fn(|i| uniform(i).map(F24::new));
    // Those that lie behind the floats in the register numbers are not read instead.
    shader.setup.uniforms.i = std::array::from_fn(|i| [i as u8 * 0x10, i as u8 * 0x10, i as u8 * 0x10, 255]);
    shader.setup.uniforms.b = std::array::from_fn(|i| u8::from(i >= 8));
    let ones = [1.0; 4];
    for (address, expected) in [
        (0.0, uniform(40)),
        (13.0, uniform(53)),
        (50.0, uniform(90)),
        (60.0, ones),
        (74.0, ones),
        (87.0, ones),
        (88.0, uniform(0)),
        (128.0, uniform(40)),
        (-40.0, uniform(0)),
        (-42.0, ones),
        (-70.0, ones),
        (-73.0, uniform(95)),
        (-127.0, uniform(41)),
        (-129.0, uniform(40)),
    ] {
        assert_eq!(shader.run(&[only_x(address)]), expected, "c[40 + {address}]");
    }
}

const IOTA: [f32; 4] = [1.0, 2.0, 3.0, 4.0];
/// The number in [`IOTA`] of each named component.
fn named(components: &str) -> impl Iterator<Item = f32> {
    components.chars().map(|component| IOTA["xyzw".find(component).unwrap()])
}

fn dest_mask(on: Engine) {
    for mask in ["x", "y", "z", "w", "xy", "xz", "xw", "yz", "yw", "zw", "xyz", "xyw", "xzw", "yzw", "xyzw"] {
        let program = [arithmetic(MOV, OUTPUT, INPUT, 0), END];
        let shader = Shader::with_descriptor(on, &program, descriptor(mask, "xyzw"));
        // What is not named keeps the 0 that it had.
        let mut expected = [0.0; 4];
        named(mask).for_each(|value| expected[value as usize - 1] = value);
        assert_eq!(shader.run(&[IOTA]), expected, "o0.{mask}");
    }
}

fn source_swizzle(on: Engine) {
    for swizzle in [
        "x", "y", "z", "w", "xy", "xz", "xw", "yz", "yw", "zw", "yy", "wx", "xyz", "xyw", "xzw", "yzw", "yyy", "yxw",
        "xyzw", "wzxy", "yyyy",
    ] {
        let program = [arithmetic(MOV, OUTPUT, INPUT, 0), END];
        let shader = Shader::with_descriptor(on, &program, descriptor("xyzw", swizzle));
        let expected: Vec<f32> = named(swizzle).collect();
        assert_eq!(shader.run(&[IOTA])[..expected.len()], expected, "v0.{swizzle}");
    }
}

fn mad(on: Engine) {
    let word = 0x38 << 26 | OUTPUT << 24 | INPUT << 17 | INPUT2 << 10 | 2 << 5;
    let shader = Shader::new(on, &[word, END]);
    let mad = |a: f32, b: f32, c: f32| shader.run(&[[a; 4], [b; 4], [c; 4]]);
    // The vectors of the C++ compare bit by bit, so 0 is not -0 here and a NaN is the one that went in.
    let bits = |vector: [f32; 4]| vector.map(f32::to_bits);
    assert_eq!(bits(mad(0.0, 0.0, 0.0)), bits([0.0; 4]));
    assert_eq!(bits(mad(1.0, 1.0, 1.0)), bits([2.0; 4]));
    assert_eq!(bits(mad(INF, 0.0, 0.0)), bits([0.0; 4]));
    assert_eq!(bits(mad(NAN, 0.0, 0.0)), bits([NAN; 4]));
}

/// The C++ runs this only on the JIT, because its interpreter loses the counter of the outer loop. This one does not.
fn nested_loop(on: Engine) {
    let mut shader = Shader::new(
        on,
        &[
            arithmetic(MOV, TEMPORARY, INPUT, 0),
            flow(LOOP, 0, 4, 0),
            flow(LOOP, 1, 3, 0),
            arithmetic(ADD, TEMPORARY, TEMPORARY, INPUT),
            NOP, // Two loops cannot end at the same instruction.
            arithmetic(MOV, OUTPUT, TEMPORARY, 0),
            END,
        ],
    );
    for (outer, step) in [(4, 1), (4, 2), (9, 1), (9, 2)] {
        for inner in [4, 7] {
            shader.setup.uniforms.i[0] = [outer, 0, step, 0];
            shader.setup.uniforms.i[1] = [inner, 0, 1, 0];
            let mut unit = ShaderUnit::default();
            let sum = shader.run_on(&mut unit, &[only_x(1.0)], None)[0];
            assert_eq!(unit.address[2], (i32::from(outer) + 1) * i32::from(step), "aL after {outer} by {step}");
            near(sum, (f32::from(outer) + 1.0) * (f32::from(inner) + 1.0) + 1.0, 0.0);
        }
    }
}

fn conditional(on: Engine) {
    for bits in 0..16u32 {
        let [reference_x, code_x, reference_y, code_y] = [0, 1, 2, 3].map(|bit| bits >> bit & 1);
        let (x, y) = (code_x == reference_x, code_y == reference_y);
        // The same unit for all four, as in the C++: the output of the one before is still there.
        let mut unit = ShaderUnit::default();
        unit.condition = [code_x as u8, code_y as u8];
        for (op, holds) in [(2, x), (3, y), (0, x || y), (1, x && y)] {
            let condition = reference_x << 3 | reference_y << 2 | op;
            let (yes, no) = (arithmetic(MOV, OUTPUT, INPUT, 0), arithmetic(MOV, OUTPUT, TEMPORARY, 0));
            let shader = Shader::new(on, &[flow(IFC, condition, 3, 2), yes, END, no, END]);
            let result = shader.run_on(&mut unit, &[only_x(1.0)], None)[0];
            assert_eq!(result, f32::from(u8::from(holds)), "operation {op} of {bits:04b}");
        }
    }
}

// "Tangent Basis Shader Generation", in three parts by what they need.

/// Locations of the inputs or outputs of a module.
fn locations(words: &[u32], outputs: bool) -> Vec<u32> {
    const DECORATE: u32 = 71;
    const VARIABLE: u32 = 59;
    const LOCATION: u32 = 30;
    assert_eq!(words[0], 0x0723_0203);
    let mut instructions = Vec::new();
    let mut rest = &words[5..];
    while let Some(&first) = rest.first() {
        let (instruction, behind) = rest.split_at((first >> 16) as usize);
        instructions.push((first & 0xFFFF, &instruction[1..]));
        rest = behind;
    }
    let class = if outputs { 3 } else { 1 };
    let is_wanted =
        |id: u32| instructions.iter().any(|(op, words)| *op == VARIABLE && words[1] == id && words[2] == class);
    let decorations = instructions.iter().filter(|(op, words)| *op == DECORATE && words[1] == LOCATION);
    decorations.filter(|(_, words)| is_wanted(words[0])).map(|(_, words)| words[2]).collect()
}
/// `mov o0, v0`, with one output, without a geometry shader.
fn program_with_basis() -> (RegsInternal, ShaderSetup, VsConfig, VsExtra) {
    let mut setup = ShaderSetup::new();
    setup.write_program(0, &[arithmetic(MOV, OUTPUT, INPUT, 0), END]);
    setup.write_swizzles(0, &[descriptor("xyzw", "xyzw")]);
    let mut regs = RegsInternal::zeroed();
    regs.rasterizer.set_vs_output_total(1);
    let config = VsConfig::from_regs(&regs, &mut setup);
    let extra = VsExtra { clip_planes: true, tangent_basis: true, load_flags: [load::FLOAT; 16], ..VsExtra::default() };
    (regs, setup, config, extra)
}
/// Each bump mode, with lighting.
fn with_bump_modes(mut regs: RegsInternal) -> impl Iterator<Item = (LightingBumpMode, FsConfig)> {
    [LightingBumpMode::NONE, LightingBumpMode::NORMAL_MAP, LightingBumpMode::TANGENT_MAP].into_iter().map(move |mode| {
        regs.lighting.set_disable(false);
        regs.lighting.set_max_light_index(0);
        regs.lighting.config0_mut().set_bump_mode(mode);
        regs.lighting.config0_mut().set_bump_selector(0);
        (mode, FsConfig::new(&regs))
    })
}
fn profile(geometry_shader: bool) -> Profile {
    Profile { geometry_shader, ..Profile::default() }
}

#[test]
fn tangent_basis_of_vertex_shaders() {
    for wide in [false, true] {
        let quaternion = vs_spirv::trivial_vertex(true, wide, false);
        let basis = vs_spirv::trivial_vertex(true, wide, true);
        for (words, tangent) in [(&quaternion, false), (&basis, true)] {
            let outputs = locations(words, true);
            assert!(outputs.contains(&attribute::NORMQUAT));
            assert_eq!(outputs.contains(&attribute::TANGENT), tangent);
        }
    }
    let (_, setup, config, extra) = program_with_basis();
    let outputs = locations(&vs_spirv::vertex(&setup, &config, &extra).expect("a shader"), true);
    assert!(outputs.contains(&attribute::NORMQUAT) && outputs.contains(&attribute::TANGENT));
}

#[test]
#[ignore = "waits for pica-fs-spirv"]
fn tangent_basis_of_fragment_shaders() {
    for (mode, config) in with_bump_modes(program_with_basis().0) {
        for geometry_shader in [false, true] {
            let words = fs_spirv::fragment(&config, &profile(geometry_shader), true, true);
            let inputs = locations(&words, false);
            assert!(inputs.contains(&attribute::NORMQUAT), "{mode:?}");
            assert_eq!(inputs.contains(&attribute::TANGENT), !geometry_shader, "{mode:?}");
        }
    }
}

#[test]
#[ignore = "waits for pica-glsl-gen and pica-fs-spirv"]
fn tangent_basis_of_glsl() {
    let basis = glsl::trivial_vertex(true, false, true);
    for text in ["EmitTangentBasis", "out vec3 basis_normal", "out vec3 basis_tangent"] {
        assert!(basis.contains(text), "{text}");
    }
    let quaternion = glsl::trivial_vertex(true, false, false);
    assert!(quaternion.contains("out vec4 normquat") && !quaternion.contains("basis_tangent"));

    let (regs, setup, config, extra) = program_with_basis();
    let vertex = glsl::vertex(&setup, &config, &extra).expect("a shader");
    assert!(vertex.contains("EmitTangentBasis(GetVertexQuaternion())"));

    for (mode, config) in with_bump_modes(regs) {
        let basis = glsl::fragment(&config, false, &profile(false));
        assert!(basis.contains("in vec3 basis_normal") && basis.contains("in vec3 basis_tangent"), "{mode:?}");
        assert!(mode == LightingBumpMode::NONE || basis.contains("base_bitangent"), "{mode:?}");
        let quaternion = glsl::fragment(&config, false, &profile(true));
        assert!(quaternion.contains("in vec4 normquat") && !quaternion.contains("basis_tangent"), "{mode:?}");
    }
}
