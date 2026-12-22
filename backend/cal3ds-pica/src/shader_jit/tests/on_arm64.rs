// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-jit-a64`: compiled shaders against the interpreter.

use super::Random;
use crate::F24;
use crate::shader::*;
use crate::shader_jit::{JitEngine, JitShader};
use std::time::{Duration, Instant};

const NAN: f32 = f32::NAN;
const INF: f32 = f32::INFINITY;
const END: u32 = 0x22 << 26;
const NOP: u32 = 0x21 << 26;
const EMIT: u32 = 0x2A << 26;
const SPECIAL: [f32; 14] = [0.0, -0.0, 1.0, -1.0, 0.5, 2.0, 3.25, -7.0, INF, -INF, NAN, 100.0, -40.0, 200.0];
/// Writes all, and every source as it is.
const PLAIN: u32 = swizzle(0b1111, 0x1B);

/// The selector is for all three sources.
const fn swizzle(mask: u32, selector: u32) -> u32 {
    mask | selector << 5 | selector << 14 | selector << 23
}
/// `dest`, `src1` and `src2` as in the instruction: 0x10 is the first temporary, 0x20 the first uniform.
const fn arithmetic(op: u32, dest: u32, src1: u32, src2: u32) -> u32 {
    op << 26 | dest << 21 | src1 << 12 | src2 << 7
}
const fn flow(op: u32, condition: u32, target: u32, count: u32) -> u32 {
    op << 26 | condition << 22 | target << 10 | count
}
fn setup(program: &[u32], swizzles: &[u32]) -> ShaderSetup {
    let mut setup = ShaderSetup::new();
    setup.write_program(0, program);
    setup.write_swizzles(0, swizzles);
    setup
}
fn unit(inputs: &[[f32; 4]]) -> ShaderUnit {
    let mut unit = ShaderUnit::default();
    for (to, from) in unit.input.iter_mut().zip(inputs) {
        *to = from.map(F24::new);
    }
    unit
}

/// Remembers all that a shader tells it.
#[derive(Debug, Default, PartialEq)]
struct Told(Vec<Vec<u32>>);
impl Emitter for Told {
    fn set(&mut self, vertex: u8, primitive: bool, winding: bool) {
        self.0.push(vec![vertex.into(), primitive.into(), winding.into()]);
    }
    fn emit(&mut self, output: &AttributeBuffer) {
        // Spoils every register that a function may.
        // SAFETY: they are given up.
        unsafe { std::arch::asm!("", clobber_abi("C")) };
        self.0.push(output.as_flattened().iter().map(|&x| bits(x)).collect());
    }
}
/// What is not a number has the same bits here.
fn bits(value: F24) -> u32 {
    if value.get().is_nan() { NAN.to_bits() } else { value.get().to_bits() }
}
/// All of a unit in numbers.
fn state(unit: &ShaderUnit) -> Vec<u32> {
    let values = unit.input.iter().chain(&unit.temporary).chain(unit.output.as_flattened());
    let rest = unit.address.map(|x| x as u32).into_iter().chain(unit.condition.map(u32::from));
    values.flatten().map(|&x| bits(x)).chain(rest).chain([unit.output_bank.into()]).collect()
}

/// Where two units differ, and both values.
fn first_difference(a: &ShaderUnit, b: &ShaderUnit) -> Option<(usize, u32, u32)> {
    let mut pairs = state(a).into_iter().zip(state(b)).enumerate();
    pairs.find_map(|(at, (a, b))| (a != b).then_some((at, a, b)))
}

fn jit(setup: &mut ShaderSetup, entry: u32) -> JitEngine {
    let mut engine = JitEngine::new().unwrap();
    engine.prepare(setup, entry);
    assert!(setup.cached_shader.as_deref().unwrap().is::<JitShader>());
    engine
}
/// Runs both twice, one after the other on the same unit, and compares every register.
#[track_caller]
fn same_on(setup: &mut ShaderSetup, entry: u32, unit: ShaderUnit) -> ShaderUnit {
    let engine = jit(setup, entry);
    let (mut expected, mut got) = ((unit, Told::default()), (unit, Told::default()));
    for _ in 0..2 {
        Interpreter.run(setup, &mut expected.0, Some(&mut expected.1));
        engine.run(setup, &mut got.0, Some(&mut got.1));
        assert_eq!(first_difference(&got.0, &expected.0), None);
        assert_eq!(got.1, expected.1);
    }
    got.0
}
#[track_caller]
fn same(program: &[u32], swizzles: &[u32], inputs: &[[f32; 4]]) -> ShaderUnit {
    same_on(&mut setup(program, swizzles), 0, unit(inputs))
}

#[test]
fn arithmetic_does_the_same() {
    // Also the immediate forms, DPHI, SGEI and SLTI, whose second source is the wide one.
    for op in [0x00, 0x01, 0x02, 0x03, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x13, 0x18, 0x1A, 0x1B] {
        let word = if op < 0x18 { arithmetic(op, 0, 0, 1) } else { op << 26 | 1 << 7 };
        let mut setup = setup(&[word, END], &[PLAIN]);
        let engine = jit(&mut setup, 0);
        for a in SPECIAL {
            for b in SPECIAL {
                let mut expected = unit(&[[a, a, 1.0, 0.5], [b, 1.0, b, 2.0]]);
                let mut got = expected;
                Interpreter.run(&setup, &mut expected, None);
                engine.run(&setup, &mut got, None);
                // An empty sum of the interpreter is 0 and not -0.
                let sum = matches!(op, 1..=3 | 0x18);
                let clean = |unit: &ShaderUnit| {
                    let fix = |x: u32| if sum && x == 1 << 31 { 0 } else { x };
                    state(unit).into_iter().map(fix).collect::<Vec<_>>()
                };
                assert_eq!(clean(&got)[128..], clean(&expected)[128..], "{op:#x} of {a} and {b}");
            }
        }
    }
}

#[test]
fn mad_does_the_same() {
    // MAD and MADI.
    for word in [0x38 << 26 | 1 << 10 | 2 << 5, 0x30 << 26 | 1 << 12 | 2 << 5] {
        for a in SPECIAL {
            for b in SPECIAL {
                same(&[word, END], &[PLAIN], &[[a; 4], [b; 4], [0.0, 1.0, INF, -INF]]);
            }
        }
    }
}

#[test]
fn comparisons_do_the_same() {
    // 6 and 7 do not exist, and leave the code as it was.
    for op in 0..64u32 {
        let compare = 0x2E << 26 | (op & 7) << 24 | (op >> 3) << 21 | 1 << 7;
        // Bit 26 belongs to the comparison of x.
        let mut setup = setup(&[compare | (op >> 2 & 1) << 26, END], &[PLAIN]);
        for (a, b) in [(1.0, 2.0), (2.0, 1.0), (1.0, 1.0), (0.0, -0.0), (NAN, 1.0), (1.0, NAN), (INF, INF)] {
            for old in 0..2 {
                let mut start = unit(&[[a, b, 0.0, 0.0], [b, a, 0.0, 0.0]]);
                start.condition = [old, 1 - old];
                same_on(&mut setup, 0, start);
            }
        }
    }
}

#[test]
fn every_mask_and_swizzle_does_the_same() {
    let iota = [1.0, 2.0, 3.0, 4.0];
    for dest in [0, 5, 0x10, 0x1F] {
        for mask in 0..16 {
            same(&[arithmetic(0x13, dest, 0, 0), EMIT, END], &[swizzle(mask, 0x1B)], &[iota]);
        }
    }
    for selector in 0..256 {
        let negated = (selector * 7) & 0xF;
        let negate = (negated & 1) << 4 | (negated >> 1 & 1) << 13 | (negated >> 2 & 1) << 22;
        same(&[0x38 << 26 | 1 << 10 | 2 << 5, END], &[swizzle(0xF, selector) | negate], &[iota, [0.5; 4], iota]);
    }
}

#[test]
fn addresses_do_the_same() {
    // MOVA to one or both, and what no byte holds.
    for mask in [0b1000, 0b0100, 0b1100, 0b0011] {
        for base in [0, 40, 95] {
            let read = |to, address: u32| arithmetic(0x13, to, 0x20 + base, 0) | address << 19;
            let program = [arithmetic(0x12, 0, 0, 0) | 1, read(0, 1), read(1, 2), read(2, 3), END];
            let mut setup = setup(&program, &[PLAIN, swizzle(mask, 0x1B)]);
            for (i, uniform) in setup.uniforms.f.iter_mut().enumerate() {
                *uniform = [i as f32, -(i as f32), 0.5, -1.0].map(F24::new);
            }
            for x in [0.0, 1.9, 55.0, 56.0, 87.0, 88.0, 127.0, 128.0, -1.5, -40.0, -128.0, -129.0, 1e20, NAN, INF] {
                let mut start = unit(&[[x, -x, 0.0, 0.0]]);
                start.address = [3, -7, 11];
                same_on(&mut setup, 0, start);
            }
        }
    }
}

#[track_caller]
fn close(got: f32, expected: f32) {
    let near = (got - expected).abs() <= expected.abs().max(1.0) * 1e-5;
    assert!(got == expected || near || got.is_nan() && expected.is_nan(), "{got} is not {expected}");
}
#[test]
fn powers_and_logarithms_are_close() {
    let of = |op, x: f32| {
        let mut setup = setup(&[arithmetic(op, 0, 0, 0), END], &[PLAIN]);
        let mut unit = unit(&[[x, 7.0, 7.0, 7.0]]);
        jit(&mut setup, 0).run(&setup, &mut unit, None);
        let result = unit.output[0][0].map(F24::get);
        assert!(result.iter().all(|x| x.to_bits() == result[0].to_bits()));
        result[0]
    };
    for (x, expected) in [(NAN, NAN), (-1.0, NAN), (-INF, NAN), (0.0, -INF), (-0.0, -INF), (4.0, 2.0), (64.0, 6.0)] {
        close(of(6, x), expected);
    }
    close(of(6, 1e24), 79.726_27);
    for (x, expected) in [(NAN, NAN), (-800.0, 0.0), (-INF, 0.0), (0.0, 1.0), (2.0, 4.0), (6.0, 64.0)] {
        close(of(5, x), expected);
    }
    assert_eq!((of(5, 800.0), of(5, INF)), (INF, INF));
    close(of(5, 79.726_27) / 1e24, 1.0);
    for i in -300..300 {
        let x = i as f32 * 0.0621;
        close(of(5, x) / x.exp2(), 1.0);
        // The polynomial is off by up to 5.8e-5.
        assert!((of(6, x.exp2()) - x).abs() < 7e-5, "{x}");
    }
}

/// Every address that the condition codes and the flow of a program can take.
#[test]
fn conditions_do_the_same() {
    for bits in 0..64u32 {
        let (yes, no) = (arithmetic(0x13, 0, 0, 0), arithmetic(0x13, 0, 1, 0));
        let mut start = unit(&[[1.0; 4], [2.0; 4]]);
        start.condition = [bits as u8 & 1, bits as u8 >> 1 & 1];
        for program in [
            [flow(0x28, bits >> 2, 3, 2), yes, END, no, END, END],
            [flow(0x2C, bits >> 2, 3, 0), yes, END, no, END, END],
            [flow(0x25, bits >> 2, 3, 1), yes, END, no, END, END],
        ] {
            same_on(&mut setup(&program, &[PLAIN]), 0, start);
        }
        // By a bool. JMPU can be turned round.
        for program in [
            [flow(0x27, 5, 3, 2), yes, END, no, END, END],
            [flow(0x26, 5, 3, 1), yes, END, no, END, END],
            [flow(0x2D, 5, 3, bits >> 1 & 1), yes, END, no, END, END],
        ] {
            let mut setup = setup(&program, &[PLAIN]);
            setup.write_bools((bits & 1) << 5);
            same_on(&mut setup, 0, start);
        }
    }
}

#[test]
fn nested_loops_do_the_same() {
    let sum = arithmetic(0x00, 0x10, 0x10, 0);
    let program = [
        flow(0x29, 0, 6, 0),
        flow(0x29, 1, 4, 0),
        flow(0x29, 2, 3, 0),
        sum,
        NOP,
        arithmetic(0x00, 0x11, 0x20, 0x11) | 3 << 19,
        NOP,
        arithmetic(0x13, 0, 0x10, 0),
        END,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    for (i, uniform) in setup.uniforms.f.iter_mut().enumerate() {
        *uniform = [F24::new(i as f32); 4];
    }
    for (outer, inner, start, step) in [(4u8, 4u8, 0u8, 1u8), (4, 7, 0, 2), (9, 4, 3, 2), (9, 7, 200, 50)] {
        setup.uniforms.i = [[outer, start, step, 0], [inner, 7, 1, 0], [2, 9, 9, 0], [0; 4]];
        let unit = same_on(&mut setup, 0, unit(&[[1.0; 4]]));
        assert_eq!(unit.address[2], i32::from(start) + i32::from(outer + 1) * i32::from(step));
    }
}

/// Its loop is not inside of another as the program lies in memory.
#[test]
fn a_loop_may_call_a_loop() {
    let add = |register: u32| arithmetic(0x00, 0x10 + register, 0x20, 0x10 + register) | 3 << 19;
    let program =
        [flow(0x29, 0, 3, 0), flow(0x24, 0, 7, 4), add(0), NOP, flow(0x24, 0, 7, 4), add(1), END, flow(0x29, 1, 9, 0)];
    let mut setup = setup(&program, &[PLAIN]);
    setup.write_program(8, &[add(2), NOP, NOP, END]);
    setup.uniforms.i = [[4, 3, 2, 0], [2, 50, 10, 0], [0; 4], [0; 4]];
    for (i, uniform) in setup.uniforms.f.iter_mut().enumerate() {
        *uniform = [F24::new(i as f32); 4];
    }
    let unit = same_on(&mut setup, 0, ShaderUnit::default());
    assert_eq!(unit.address[2], 80, "of the loop that was called last, outside of any other");
}

/// Of a called loop, whose frame must not be what the end of the call finds.
#[test]
fn a_jump_leaves_a_called_loop() {
    let add = |register: u32| arithmetic(0x00, 0x10 + register, 0x20 + 1, 0x10 + register);
    let program = [
        flow(0x24, 0, 3, 6), // Calls 3 to 8.
        add(0),
        END,
        flow(0x29, 0, 6, 0),
        add(1),
        flow(0x2D, 5, 8, 0), // To 8.
        NOP,
        add(2),
        add(3),
        END,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    setup.uniforms.f[1] = [F24::ONE; 4];
    setup.uniforms.i[0] = [3, 7, 2, 0];
    for (jumps, expected) in [(0, [1.0, 4.0, 1.0, 1.0]), (1, [1.0, 1.0, 0.0, 1.0])] {
        setup.write_bools(jumps << 5);
        let engine = jit(&mut setup, 0);
        let (mut got, mut interpreted) = (ShaderUnit::default(), ShaderUnit::default());
        engine.run(&setup, &mut got, None);
        Interpreter.run(&setup, &mut interpreted, None);
        assert_eq!(first_difference(&got, &interpreted), None);
        assert_eq!([0, 1, 2, 3].map(|i| got.temporary[i][0].get()), expected);
    }
}

/// Out of two loops and out of three, into the one around them, which has all of its rounds. The interpreter still
/// counts the loops that were left, so there is nothing to compare with.
#[test]
fn a_jump_leaves_inner_loops() {
    let add = |register: u32| arithmetic(0x00, 0x10 + register, 0x20 + 1, 0x10 + register);
    let program = |target| {
        [
            flow(0x24, 0, 3, 11), // Calls 3 to 13.
            add(0),
            END,
            flow(0x29, 0, 12, 0),
            flow(0x29, 1, 10, 0),
            flow(0x29, 1, 8, 0),
            add(1),
            flow(0x2D, 5, target, 0),
            NOP,
            add(2),
            NOP,
            add(3),
            NOP,
            add(4),
            END,
        ]
    };
    // To behind the inner two, and to behind all.
    for (target, expected) in [(11, [1.0, 5.0, 0.0, 5.0, 1.0]), (13, [1.0, 1.0, 0.0, 0.0, 1.0])] {
        let mut setup = setup(&program(target), &[PLAIN]);
        setup.uniforms.f[1] = [F24::ONE; 4];
        setup.uniforms.i = [[4, 0, 0, 0], [2, 9, 1, 0], [0; 4], [0; 4]];
        setup.write_bools(1 << 5);
        let mut unit = ShaderUnit::default();
        jit(&mut setup, 0).run(&setup, &mut unit, None);
        assert_eq!([0, 1, 2, 3, 4].map(|i| unit.temporary[i][0].get()), expected);
        assert_eq!(unit.address[2], 9, "as it was at the jump");
    }
}

/// The rounds that the outer loop has left are what is on top of the stack, and no call.
#[test]
fn a_loop_count_is_not_a_return() {
    let program = [flow(0x29, 0, 5, 0), flow(0x29, 1, 4, 0), NOP, NOP, NOP, NOP, END, flow(0x24, 0, 0, 3)];
    let mut setup = setup(&program, &[]);
    setup.uniforms.i[0] = [6, 0, 1, 0];
    same_on(&mut setup, 0, ShaderUnit::default());
}

/// The frames of the call and the inner loop are still there when the program ends.
#[test]
fn an_end_inside_of_calls_and_loops_comes_back() {
    let write = |to, from| arithmetic(0x13, to, from, 0);
    let program = [
        flow(0x24, 0, 3, 9), // Calls 3 to 11.
        write(0, 1),
        END,
        flow(0x29, 0, 9, 0),
        flow(0x29, 1, 8, 0),
        flow(0x24, 0, 13, 3),
        NOP,
        NOP,
        NOP,
        NOP,
        NOP,
        NOP,
        NOP,
        write(1, 0),
        flow(0x28, 2, 15, 0), // Never true, or always.
        END,
        NOP,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    setup.uniforms.i[0] = [2, 5, 1, 0];
    let engine = jit(&mut setup, 0);
    // The host's own registers have to come through it as well.
    let mut kept: [u64; 8] = std::array::from_fn(|i| std::hint::black_box(i as u64 * 3));
    let mut unit = unit(&[[1.0; 4], [2.0; 4]]);
    for _ in 0..100 {
        engine.run(&setup, &mut unit, None);
        kept.iter_mut().for_each(|x| *x = x.rotate_left(1));
    }
    assert_eq!(kept, std::array::from_fn(|i| (i as u64 * 3).rotate_left(100)));
    assert_eq!((unit.output[0][0], unit.output[0][1]), ([F24::ZERO; 4], [F24::ONE; 4]));
    assert_eq!(unit.address[2], 0, "of the inner loop");
}

#[test]
fn calls_that_end_together_come_back() {
    let program = [flow(0x24, 0, 2, 1), END, flow(0x24, 0, 4, 1), END, arithmetic(0x05, 0, 0, 0), END];
    let mut setup = setup(&program, &[PLAIN]);
    let mut unit = unit(&[[0.0; 4]]);
    jit(&mut setup, 0).run(&setup, &mut unit, None);
    close(unit.output[0][0][0].get(), 1.0);
}

#[test]
fn vertices_and_their_places_are_told() {
    for bits in 0..16 {
        same(&[0x2B << 26 | bits << 22, EMIT, END], &[], &[]);
    }
    // All registers of the shader outlive the call, with the output going from bank to bank.
    let write = |input| arithmetic(0x13, 0, input, 0);
    let program = [
        arithmetic(0x12, 0, 0, 0),
        0x2E << 26 | 1 << 7,
        flow(0x29, 0, 9, 0),
        write(0),
        EMIT,
        write(0x20) | 1 << 19,
        EMIT,
        EMIT,
        arithmetic(0x00, 0x10, 0x20, 0x10) | 3 << 19,
        NOP,
        END,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    setup.uniforms.i[0] = [3, 2, 5, 0];
    for (i, uniform) in setup.uniforms.f.iter_mut().enumerate() {
        *uniform = [F24::new(i as f32); 4];
    }
    same_on(&mut setup, 0, unit(&[[5.0; 4], [6.0; 4]]));
    // Nobody listens in a vertex shader, and the program goes on.
    let mut setup = self::setup(&[EMIT, 0x2B << 26, write(0), END], &[PLAIN]);
    let mut unit = unit(&[[2.0; 4]]);
    jit(&mut setup, 0).run(&setup, &mut unit, None);
    assert_eq!((unit.output[0][0], unit.output_bank), ([F24::new(2.0); 4], 0));
}

#[test]
fn a_program_without_an_end_stops_at_the_last_word() {
    let mut setup = ShaderSetup::new();
    setup.write_program(0, &[NOP; PROGRAM_WORDS]);
    setup.write_program(PROGRAM_WORDS - 1, &[arithmetic(0x13, 0, 0, 0)]);
    setup.write_swizzles(0, &[PLAIN]);
    for entry in [0, 7, PROGRAM_WORDS as u32 - 1] {
        same_on(&mut setup, entry, unit(&[[1.0; 4]]));
    }
}

/// Programs in which every scope is inside of another or beside it. In others the hardware, the interpreter and
/// compiled code part ways.
struct Writer<'a> {
    r: &'a mut Random,
    code: Vec<u32>,
    /// Places of the calls, for functions that come later.
    calls: Vec<usize>,
    ends: bool,
    /// Loops around the code that are only assumed.
    outside: u32,
}
impl Writer<'_> {
    fn arithmetic(&mut self) {
        const OPS: [u32; 15] = [0, 8, 9, 0xA, 0xB, 0xC, 0xD, 0xE, 0xF, 0x12, 0x13, 0x1A, 0x1B, 0x2E, 0x2F];
        let operands = self.r.next() & 0x3FF_FFFF;
        match self.r.below(8) {
            0..3 => self.code.push((0x30 + self.r.below(16)) << 26 | operands),
            3 => {
                // Of what comes in, whose sums are exact in any order. A sum of -0 may be 0, so 0 is added to it.
                let op = [1, 2, 3][self.r.below(3) as usize];
                let (to, from, uniform) = (0x10 + self.r.below(16), self.r.below(16), 0x20 + self.r.below(80));
                self.code.push(arithmetic(op, to, uniform, from) | self.r.below(128));
                self.code.push(arithmetic(0, to, 0x20 + 95, to) | 127);
            }
            _ => {
                let op = OPS[self.r.below(15) as usize];
                let operands = if op >= 0x2E { operands & !(3 << 21 | 6 << 24) } else { operands };
                self.code.push(op << 26 | operands);
            }
        }
    }
    fn block(&mut self, depth: u32, loops: u32) {
        let mut jumps: Vec<(usize, u32)> = Vec::new();
        let count = 1 + self.r.below(5);
        for statement in 0..count {
            for (at, _) in jumps.extract_if(.., |(_, to)| *to == statement) {
                self.code[at] |= (self.code.len() as u32) << 10;
            }
            let (at, condition) = (self.code.len(), self.r.below(16));
            match self.r.below(if depth == 0 { 7 } else { 14 }) {
                0..5 => self.arithmetic(),
                5 => self.code.push(if self.r.below(2) == 0 { EMIT } else { 0x2B << 26 | condition << 22 }),
                6 => {
                    jumps.push((at, statement + 1 + self.r.below(count - statement)));
                    self.code.push(flow(0x2C + self.r.below(2), condition, 0, self.r.below(2)));
                }
                7..10 => {
                    self.code.push(0);
                    self.block(depth - 1, loops);
                    let (target, second) = (self.code.len(), self.r.below(2) != 0);
                    if second {
                        self.block(depth - 1, loops);
                    }
                    if self.code.len() - target > 0xFF {
                        // More than an instruction can say.
                        self.code.truncate(target);
                        self.calls.retain(|call| *call < target);
                    }
                    let count = (self.code.len() - target) as u32;
                    self.code[at] = flow(0x27 + self.r.below(2), condition, target as u32, count);
                }
                10..12 if loops < 2 => {
                    self.code.push(0);
                    self.block(depth - 1, loops + 1);
                    if loops > self.outside && self.r.below(3) == 0 {
                        // Only out of an inner loop, whose counter is then that of the outer one again.
                        self.code.push(flow(0x23, self.r.below(16), 0, 0));
                    }
                    self.code.push(NOP);
                    self.code[at] = flow(0x29, self.r.below(4), self.code.len() as u32 - 1, 0);
                }
                _ => {
                    self.calls.push(at);
                    self.code.push(flow(0x24 + self.r.below(3), condition, 0, 0));
                }
            }
            if self.ends && self.r.below(40) == 0 {
                self.code.extend([flow(0x28, self.r.below(16), self.code.len() as u32 + 2, 0), END]);
            }
            // So that no two scopes end at one instruction.
            self.code.push(NOP);
        }
        for (at, _) in jumps {
            self.code[at] |= (self.code.len() as u32) << 10;
        }
        self.code.push(NOP);
    }
}

#[test]
fn random_programs_do_the_same() {
    let mut r = Random(1);
    let (mut looped, mut told) = (0, 0);
    for number in 0..1500 {
        let mut writer = Writer { r: &mut r, code: Vec::new(), calls: Vec::new(), ends: number % 2 == 0, outside: 0 };
        writer.block(4, 0);
        writer.code.push(END);
        // Calls go two deep. Those of the last functions become nothing.
        writer.outside = 1;
        for level in 0..3 {
            for at in std::mem::take(&mut writer.calls) {
                let begin = writer.code.len() as u32;
                if level == 2 || begin > 1500 {
                    writer.code[at] = NOP;
                    continue;
                }
                // Loops go up to four deep over all calls, which is what the interpreter and the hardware keep.
                writer.block(1, 1);
                let count = writer.code.len() as u32 - begin;
                writer.code[at] = if count < 256 { writer.code[at] | begin << 10 | count } else { NOP };
                writer.code.push(END);
            }
        }
        let code = writer.code;
        if code.len() >= PROGRAM_WORDS {
            continue;
        }
        let mut value = || [(); 4].map(|_| F24::new(SPECIAL[r.below(14) as usize]));
        let mut unit = ShaderUnit::default();
        unit.input.fill_with(&mut value);
        let mut setup = setup(&code, &[]);
        setup.uniforms.f.fill_with(value);
        setup.uniforms.f[95] = [F24::ZERO; 4];
        let swizzles: [u32; 128] = std::array::from_fn(|i| if i == 127 { PLAIN } else { r.next() });
        setup.write_swizzles(0, &swizzles);
        setup.write_bools(r.next());
        for i in 0..4 {
            setup.write_int(i, [r.below(3) as u8, r.next() as u8, r.next() as u8, 0]);
        }

        let engine = jit(&mut setup, 0);
        let (mut expected, mut got) = ((unit, Told::default()), (unit, Told::default()));
        for _ in 0..2 {
            Interpreter.run(&setup, &mut expected.0, Some(&mut expected.1));
            engine.run(&setup, &mut got.0, Some(&mut got.1));
            let difference = first_difference(&got.0, &expected.0);
            assert_eq!(difference, None, "program {number}: {code:08X?}");
            assert!(got.1 == expected.1, "program {number} tells something else: {code:08X?}");
        }
        looped += (got.0.address[2] != 0) as u32;
        told += got.1.0.len();
    }
    assert!(looped > 100 && told > 1000, "{looped} {told}: the programs do too little");
}

#[test]
fn small_batches_are_compiled_in_the_background() {
    let mut engine = JitEngine::new().unwrap();
    let code = [arithmetic(0x13, 0, 0, 0), END, arithmetic(0x13, 0, 1, 0), END];
    let mut first = setup(&code, &[PLAIN]);
    let mut second = setup(&code, &[PLAIN]);
    assert!(!engine.prepare_if_ready(&mut first, 2));
    assert_eq!(first.entry, 2);
    // What the game loads next does not get into it.
    let begun = Instant::now();
    while !engine.prepare_if_ready(&mut second, 0) {
        assert!(begun.elapsed() < Duration::from_secs(60));
        std::thread::yield_now();
    }
    // One program, two setups with an entry point each.
    engine.prepare(&mut first, 2);
    let mut unit = unit(&[[1.0; 4], [2.0; 4]]);
    engine.run(&first, &mut unit, None);
    assert_eq!(unit.output[0][0], [F24::new(2.0); 4]);
    engine.run(&second, &mut unit, None);
    assert_eq!(unit.output[0][0], [F24::ONE; 4]);
    assert_eq!(engine.cache.lock().len(), 1);

    // A large batch waits for what a small one began.
    for i in 0..20 {
        let mut setup = setup(&[arithmetic(0x13, 0, 0, 0), END, i], &[PLAIN]);
        assert!(!engine.prepare_if_ready(&mut setup, 0));
        setup.cached_shader = None;
        engine.prepare(&mut setup, 0);
        assert!(setup.cached_shader.is_some());
    }
    assert!(!engine.prepare_if_ready(&mut setup(&[END; 50], &[]), 0));
    drop(engine); // With one on its way.
}

#[test]
fn without_a_compiled_program_the_interpreter_runs() {
    let engine = JitEngine::new().unwrap();
    let setup = setup(&[arithmetic(0x13, 0, 0, 0), END], &[PLAIN]);
    let mut unit = unit(&[[1.0; 4]]);
    engine.run(&setup, &mut unit, None);
    assert_eq!(unit.output[0][0], [F24::ONE; 4]);
}
