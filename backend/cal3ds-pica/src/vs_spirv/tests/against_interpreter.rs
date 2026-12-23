// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: programs on both sides.

use super::*;

const INF: f32 = f32::INFINITY;
const NAN: f32 = f32::NAN;

#[test]
fn every_operation() {
    let swizzles = [
        PLAIN,
        swizzle(0b1000, [3, 2, 1, 0], true),
        swizzle(0b1110, [1, 1, 1, 1], false),
        swizzle(0b0011, [0, 1, 2, 3], true),
        swizzle(0b0000, [0, 1, 2, 3], false),
    ];
    let values = [
        [1.5, -2.25, 3.0, 4.0],
        [0.0, INF, -INF, NAN],
        [-0.0, 0.5, 8.0, -1.0],
        [2.0, 2.0, 0.25, NAN],
        [NAN, 1.0, 0.0, INF],
    ];
    for op in [ADD, DP3, DP4, DPH, EX2, LG2, MUL, SGE, SLT, FLR, MAX, MIN, RCP, RSQ, MOV, 0x18, 0x1A, 0x1B] {
        for descriptor in 0..swizzles.len() as u32 {
            // The forms with an I have the wide operand last.
            let word = |a: u32, b: u32| match op {
                0x18.. => op << 26 | 1 << 21 | a << 14 | (b + 0x20) << 7 | descriptor,
                _ => arithmetic(op, 1, a + 0x20, b, descriptor, 0),
            };
            for (a, b) in (0..25).map(|n| (n / 5, n % 5)) {
                let mut setup = setup(&[word(a, b), END], &swizzles);
                for (to, from) in setup.uniforms.f.iter_mut().zip(values) {
                    *to = from.map(F24::new);
                }
                check(&mut setup, &all_outputs(), &raw(true), &values);
            }
        }
    }
    for (x, y) in (0..36).map(|n| (n / 6, n % 6)) {
        // sge(0, cond) cannot be written, so the codes go through branches.
        let program = [
            compare(x, y, 0, 1),
            flow(IFC, IF_X, 3, 0),
            arithmetic(MOV, 0, 2, 0, 0, 0),
            flow(IFC, IF_Y, 5, 0),
            arithmetic(MOV, 1, 2, 0, 0, 0),
            END,
        ];
        for (a, b) in (0..25).map(|n| (n / 5, n % 5)) {
            check(&mut setup(&program, &swizzles), &all_outputs(), &raw(true), &[values[a], values[b], [7.0; 4]]);
        }
    }
    // An unknown comparison changes nothing.
    let program = [compare(2, 6, 0, 1), flow(IFC, IF_X, 3, 0), arithmetic(MOV, 0, 0, 0, 0, 0), END];
    let config = all_outputs();
    let words = vertex(&setup(&program, &swizzles), &config, &raw(true)).unwrap();
    let inputs = HashMap::from([(0, Value::vector(&[1.0; 4])), (1, Value::vector(&[2.0; 4]))]);
    let result = Evaluator::new(&words).run(&inputs, [&[0; 1632], &[]]);
    assert_eq!(result[0].outputs[&0], [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn without_accurate_products() {
    let run = |program: &[u32], input: [f32; 4]| {
        let words = vertex(&setup(program, &[PLAIN]), &all_outputs(), &raw(false)).unwrap();
        validate(&words);
        let result = Evaluator::new(&words).run(&HashMap::from([(0, Value::vector(&input))]), [&[0; 1632], &[]]);
        result[0].outputs[&0].clone()
    };
    // No reciprocal is written where there is none.
    for (op, x, result) in [(RCP, 0.0, 0.0), (RCP, -4.0, -0.25), (RSQ, 4.0, 0.5), (RSQ, 0.0, 0.0), (RSQ, -1.0, 0.0)] {
        assert_eq!(run(&[arithmetic(op, 0, 0, 0, 0, 0), END], [x, 0.0, 0.0, 0.0])[0], result, "{op:#x} of {x}");
    }
    assert!(run(&[arithmetic(MUL, 0, 0x20, 0, 0, 0), END], [INF; 4])[0].is_nan());
    assert_eq!(run(&[arithmetic(DPH, 0, 0, 0, 0, 0), END], [1.0, 2.0, 3.0, 4.0]), [18.0; 4]);
    assert_eq!(run(&[arithmetic(DP3, 0, 0, 0, 0, 0), END], [1.0, 2.0, 3.0, 4.0]), [14.0; 4]);
}

#[test]
fn relative_uniforms() {
    let swizzles = [PLAIN, swizzle(0b1100, [0, 1, 2, 3], false)];
    let program = [
        arithmetic(MOVA, 0, 0, 0, 1, 0),
        arithmetic(MOV, 0, 0x20, 0, 0, 1),
        arithmetic(MOV, 1, 0x20 + 95, 0, 0, 2),
        // Only a uniform takes it.
        arithmetic(MOV, 2, 0, 0, 0, 1),
        mad(3, 1, 0x25, 1, 0) | 2 << 22,
        madi(4, 1, 1, 0x26, 0) | 1 << 22,
        arithmetic(MOV, 5, 0x2A, 0, 0, 3),
        END,
    ];
    let mut setup = setup(&program, &swizzles);
    for (n, uniform) in setup.uniforms.f.iter_mut().enumerate() {
        *uniform = [n as f32, 0.5, 0.0, -1.0].map(F24::new);
    }
    let words = vertex(&setup, &all_outputs(), &raw(true)).unwrap();
    validate(&words);
    for (x, y) in [(0.0, 1.0), (95.9, -95.0), (96.0, 32.0), (127.0, 128.0), (-128.0, -129.0), (-1.0, 33.0)] {
        check(&mut setup, &all_outputs(), &raw(true), &[[x, y, 0.0, 0.0], [2.0; 4]]);
    }
}

#[test]
fn loops() {
    // Counts rounds in x, and reads a uniform by the loop counter.
    let body = [arithmetic(ADD, 0x10, 0x20, 0x10, 0, 0), arithmetic(ADD, 0, 0x21, 0x10, 0, 3)];
    let mut single = setup(&[flow(LOOP, 1, 2, 0), body[0], body[1], arithmetic(MOV, 1, 0x20, 0, 0, 3), END], &[PLAIN]);
    let nested = [
        flow(LOOP, 0, 6, 0),
        body[0],
        flow(LOOP, 1, 4, 0),
        body[0],
        body[1],
        // The outer counter is back. The C++ generator gives the inner one here.
        arithmetic(ADD, 0x11, 0x22, 0x11, 0, 3),
        arithmetic(MOV, 1, 0x11, 0, 0, 0),
        // Behind the outermost loop the counter stays.
        arithmetic(MOV, 2, 0x20, 0, 0, 3),
        END,
    ];
    let mut nested = setup(&nested, &[PLAIN]);
    for setup in [&mut single, &mut nested] {
        for (n, uniform) in setup.uniforms.f.iter_mut().enumerate() {
            *uniform = [1.0, n as f32, (n * n) as f32, 0.0].map(F24::new);
        }
        validate(&vertex(setup, &all_outputs(), &raw(true)).unwrap());
        for ints in [[[0, 0, 0, 0], [0, 5, 1, 0]], [[3, 2, 4, 0], [2, 7, 1, 0]], [[1, 200, 100, 0], [4, 255, 255, 0]]] {
            for (n, int) in ints.into_iter().enumerate() {
                setup.write_int(n as u32, int);
            }
            check(setup, &all_outputs(), &raw(true), &[]);
        }
    }
    let rounds = |setup: &mut ShaderSetup| check(setup, &all_outputs(), &raw(true), &[])[0][0];
    nested.write_int(0, [1, 0, 0, 0]);
    nested.write_int(1, [2, 0, 0, 0]);
    // 2 * (1 + 3) added up, and one more from the last uniform read.
    assert_eq!(rounds(&mut nested), 9.0);
}

#[test]
fn backward_jumps() {
    // Adds up v0 until x is no longer below v1.
    let program = [
        arithmetic(ADD, 0x10, 0, 0x10, 0, 0),
        compare(2, 0, 0x10, 1),
        flow(JMPC, IF_X, 0, 0),
        arithmetic(MOV, 0, 0x10, 0, 0, 0),
        END,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    validate(&vertex(&setup, &all_outputs(), &raw(true)).unwrap());
    let result = check(&mut setup, &all_outputs(), &raw(true), &[[1.5, 1.0, 0.0, 0.0], [10.0; 4]]);
    assert_eq!(result[0][0], 10.5);
}

#[test]
fn jumps_in_and_out_of_branches() {
    let add = |n: u32| arithmetic(ADD, 0x10, 0x20 + n, 0x10, 0, 0);
    let (out, end) = (arithmetic(MOV, 0, 0x10, 0, 0, 0), END);
    let programs: [&[u32]; 5] = [
        // Into the first branch of an `if`, whose second one then does not run.
        &[flow(JMPU, 0, 3, 0), add(0), flow(IFU, 1, 5, 1), add(1), add(2), add(3), out, end],
        // Out of a branch, past code behind it.
        &[flow(IFU, 0, 4, 1), add(0), flow(JMPU, 1, 6, 0), add(1), add(2), add(3), add(4), out, end],
        // The same, with the label behind the end of the program's main part.
        &[flow(IFU, 0, 3, 0), flow(JMPU, 1, 5, 0), add(1), out, end, add(2), out, end],
        // Two jumps to one label, one of them if the uniform is clear.
        &[flow(JMPU, 0, 4, 0), add(0), flow(JMPU, 1, 4, 1), add(1), add(2), out, end],
        // Only one jump, to the first word.
        &[flow(CALLU, 0, 4, 2), out, end, NOP, flow(JMPU, 1, 5, 0), add(0), NOP],
    ];
    for program in programs {
        for bools in 0..4 {
            let mut setup = setup(program, &[PLAIN]);
            for (n, uniform) in setup.uniforms.f.iter_mut().enumerate() {
                *uniform = [F24::new((1 << n.min(20)) as f32); 4];
            }
            setup.write_bools(bools);
            validate(&vertex(&setup, &all_outputs(), &raw(true)).unwrap());
            check(&mut setup, &all_outputs(), &raw(true), &[]);
            for mask in 1..4 {
                let known = VsConfig { bool_mask: mask, bool_values: bools as u16 & mask, ..all_outputs() };
                check(&mut setup, &known, &raw(true), &[]);
            }
        }
    }
}

#[test]
fn a_piece_that_was_part_of_another_keeps_its_jumps() {
    // The called code 4..8 is also where the one from 3 runs on. The C++ finds no labels for it.
    let add = |n: u32| arithmetic(ADD, 0x10, 0x20 + n, 0x10, 0, 0);
    let program = [
        flow(CALL, 0, 5, 5),
        flow(CALL, 0, 6, 4),
        arithmetic(MOV, 0, 0x10, 0, 0, 0),
        END,
        NOP,
        flow(JMPU, 1, 6, 0),
        flow(JMPU, 0, 8, 0),
        add(0),
        add(1),
        NOP,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    setup.uniforms.f[0] = [F24::ONE; 4];
    setup.uniforms.f[1] = [F24::new(16.0); 4];
    for (bools, result) in [(0, 34.0), (1, 32.0), (2, 34.0), (3, 32.0)] {
        setup.write_bools(bools);
        validate(&vertex(&setup, &all_outputs(), &raw(true)).unwrap());
        assert_eq!(check(&mut setup, &all_outputs(), &raw(true), &[])[0][0], result);
    }
}

#[test]
fn a_piece_that_begins_inside_of_a_loop_of_jumps_can_end_the_program() {
    // 10 and 12 jump to each other, and each is called with the same end. How 12 is left is not known yet where the
    // piece from 10 comes to it, so that must not be kept for the call of 12.
    let program = [
        flow(CALL, 0, 10, 4),
        arithmetic(MOV, 0, 0, 0, 0, 0),
        compare(0, 0, 0, 0),
        flow(CALL, 0, 12, 2),
        arithmetic(MOV, 1, 0, 0, 0, 0),
        END,
        NOP,
        NOP,
        NOP,
        NOP,
        flow(JMPC, 0b0010, 12, 0),
        END,
        flow(JMPC, IF_Y, 10, 0),
        NOP,
    ];
    let mut setup = setup(&program, &[PLAIN]);
    validate(&vertex(&setup, &all_outputs(), &raw(true)).unwrap());
    let result = check(&mut setup, &all_outputs(), &raw(true), &[[3.0; 4]]);
    assert_eq!(result[..2], [[3.0; 4], [0.0, 0.0, 0.0, 1.0]]);
}

#[test]
fn what_cannot_be_translated() {
    let add = arithmetic(ADD, 0, 0, 0, 0, 0);
    let failures: [(&str, &[u32]); 9] = [
        ("no end", &[add]),
        ("an end that only one branch comes to", &[flow(IFU, 0, 2, 0), END]),
        ("calls itself", &[flow(CALL, 0, 0, 2), END]),
        ("jumps for ever", &[flow(JMPU, 0, 0, 0), END]),
        ("break", &[flow(LOOP, 0, 2, 0), add, flow(BREAK, 0, 0, 0), END]),
        ("lit", &[arithmetic(LIT, 0, 0, 0, 0, 0), END]),
        ("unknown", &[0x10 << 26, END]),
        ("ends behind the memory", &[flow(IFU, 0, 4095, 255), END]),
        ("goes back behind an if", &[add, flow(IFU, 0, 0, 1), END]),
    ];
    for (what, program) in failures {
        let config = VsConfig { bool_mask: (what == "jumps for ever") as u16, bool_values: 1, ..all_outputs() };
        assert_eq!(vertex(&setup(program, &[PLAIN]), &config, &raw(true)), None, "{what}");
    }
    let config = VsConfig { entry: 0xFFFF, ..all_outputs() };
    assert_eq!(vertex(&setup(&[END], &[PLAIN]), &config, &raw(true)), None);
    // What cannot be reached does not matter.
    assert!(vertex(&setup(&[END, flow(BREAK, 0, 0, 0)], &[PLAIN]), &all_outputs(), &raw(true)).is_some());
}

/// xorshift64.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, limit: u32) -> u32 {
        (self.next() >> 20) as u32 % limit
    }
}

/// Writes programs as an assembler would: blocks inside of each other, each with a last word in which nothing else ends.
struct Assembler {
    random: Random,
    code: Vec<u32>,
    /// Calls to functions that are written behind the main part.
    calls: Vec<usize>,
    loops: u32,
}
impl Assembler {
    fn program(seed: u64) -> Vec<u32> {
        let random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut new = Self { random, code: vec![], calls: vec![], loops: 0 };
        new.block(0, 14);
        new.code.push(END);
        // Functions call functions behind them only. Three deep, as more would come to a fault of the hardware.
        for depth in 1..3 {
            let calls = std::mem::take(&mut new.calls);
            if calls.is_empty() {
                break;
            }
            let functions: Vec<_> = (0..2)
                .map(|_| {
                    let begin = new.code.len();
                    new.loops = 2;
                    new.block(depth, 6);
                    (begin, new.code.len() - begin)
                })
                .collect();
            for call in calls {
                let (begin, len) = functions[new.random.below(2) as usize];
                new.code[call] |= (begin as u32) << 10 | len as u32;
            }
        }
        for call in new.calls {
            new.code[call] = NOP;
        }
        new.code
    }
    fn register(&mut self) -> u32 {
        [0, 0x10][self.random.below(2) as usize] + self.random.below(4)
    }
    fn arithmetic(&mut self) {
        let ops = [ADD, DP3, DP4, DPH, MUL, SGE, SLT, FLR, MAX, MIN, RCP, RSQ, MOV, MOVA, CMP, 0x38, 0x30];
        let op = ops[self.random.below(ops.len() as u32) as usize];
        let (a, b, c) = (self.register(), self.register(), self.register());
        let wide = if self.random.below(2) == 0 { 0x20 + self.random.below(96) } else { a };
        let dest = if self.random.below(3) == 0 { self.random.below(16) } else { 0x10 + self.random.below(4) };
        let (descriptor, address) = (self.random.below(16), self.random.below(4));
        self.code.push(match op {
            CMP => compare(self.random.below(6), self.random.below(6), wide, b),
            0x38 => mad(dest, a, wide, c, descriptor) | address << 22,
            0x30 => madi(dest, a, b, wide, descriptor) | address << 22,
            _ => arithmetic(op, dest, wide, b, descriptor, address),
        });
    }
    fn block(&mut self, depth: u32, len: u32) {
        let mut jumps = vec![];
        for _ in 0..1 + self.random.below(len) {
            // Jumps go to a later place of the same block. They come before it so that none is the last word.
            jumps.retain(|&at: &usize| {
                let lands = self.random.below(3) == 0 && self.code.len() > at + 1;
                if lands {
                    self.code[at] |= (self.code.len() as u32) << 10;
                }
                !lands
            });
            let (condition, bools) = (self.random.below(16), self.random.below(4));
            let at = self.code.len();
            let kind = self.random.below(if depth < 4 { 16 } else { 10 });
            match kind {
                0..9 => self.arithmetic(),
                9 => {
                    jumps.push(at);
                    let count = self.random.below(2);
                    self.code.push(if count == 0 { flow(JMPC, condition, 0, 0) } else { flow(JMPU, bools, 0, count) });
                }
                10..12 => {
                    self.calls.push(at);
                    self.code.push(
                        [flow(CALL, 0, 0, 0), flow(CALLC, condition, 0, 0), flow(CALLU, bools, 0, 0)]
                            [kind as usize % 3],
                    );
                    self.code.push(NOP);
                }
                12..15 => {
                    self.code.push(if kind == 12 { flow(IFU, bools, 0, 0) } else { flow(IFC, condition, 0, 0) });
                    self.block(depth + 1, 4);
                    let first_end = self.code.len();
                    if self.random.below(2) == 0 {
                        self.block(depth + 1, 4);
                    }
                    self.code[at] |= (first_end as u32) << 10 | (self.code.len() - first_end) as u32;
                    self.code.push(NOP);
                }
                _ if self.loops < 3 => {
                    self.loops += 1;
                    self.code.push(flow(LOOP, bools, 0, 0));
                    self.block(depth + 1, 5);
                    self.loops -= 1;
                    self.code[at] |= (self.code.len() as u32 - 1) << 10;
                    self.code.push(NOP);
                }
                _ => self.code.push(NOP),
            }
        }
        let end = self.code.len() as u32;
        for at in jumps {
            // Not over nothing: the end of a block is looked at where an instruction is, not where it goes.
            self.code[at] |= if at as u32 + 1 == end { (end + 1) << 10 } else { end << 10 };
        }
        self.code.extend([NOP, NOP]);
    }
}

#[test]
fn random_programs() {
    let mut jumps = 0;
    for seed in 1..=600 {
        let program = Assembler::program(seed);
        assert!(program.len() < 4000);
        let mut random = Random(seed << 32 | 0x5A5A);
        let number = |random: &mut Random| random.below(41) as f32 / 4.0 - 5.0;
        let swizzles: Vec<u32> = (0..16).map(|_| random.next() as u32).collect();
        let mut setup = setup(&program, &swizzles);
        for uniform in &mut setup.uniforms.f {
            *uniform = [(); 4].map(|()| F24::new(number(&mut random)));
        }
        for n in 0..4 {
            let int = [random.below(3), random.below(20), random.below(4), 0].map(|x| x as u8);
            setup.write_int(n, int);
        }
        let words = vertex(&setup, &all_outputs(), &raw(true)).unwrap_or_else(|| panic!("seed {seed}"));
        if seed % 8 == 0 {
            validate(&words);
        }
        jumps += Evaluator::new(&words).module().functions.iter().flat_map(|f| &f.blocks).count();
        for bools in [0, 5, 10, 15] {
            setup.write_bools(bools);
            let input = [(); 4].map(|()| [(); 4].map(|()| number(&mut random)));
            let result = check(&mut setup, &all_outputs(), &raw(true), &input);
            let mask = random.below(16) as u16;
            let known = VsConfig { bool_mask: mask, bool_values: bools as u16 & mask, ..all_outputs() };
            let again = check(&mut setup, &known, &raw(true), &input);
            assert!(result.as_flattened().iter().zip(again.as_flattened()).all(|(&a, &b)| same(a, b)));
        }
    }
    assert!(jumps > 10_000, "the programs have become too simple: {jumps} blocks");
}

#[test]
fn garbage_is_refused_or_translated() {
    let mut random = Random(77);
    let mut translated = 0;
    for _ in 0..300 {
        // Jumps and calls all over a small part of the memory, or anything anywhere.
        let small = random.below(2) == 0;
        let words: Vec<u32> = (0..4096)
            .map(|_| match (small, random.below(4)) {
                (true, 0) => END,
                (true, _) => {
                    let op = [CALL, CALLC, CALLU, IFU, IFC, LOOP, JMPC, JMPU][random.below(8) as usize];
                    flow(op, random.below(16), random.below(24), random.below(6))
                }
                _ => random.next() as u32,
            })
            .collect();
        let known = VsConfig { bool_mask: random.next() as u16, bool_values: random.next() as u16, ..all_outputs() };
        if let Some(words) = vertex(&setup(&words, &[PLAIN]), &known, &raw(true)) {
            translated += 1;
            validate(&words);
        }
    }
    assert!(translated > 20, "{translated}");
    // As deep as it goes: each word may jump over the next.
    let jumps: Vec<u32> = (0..4095).map(|at| flow(JMPC, 0, (at + 2).min(4095), 0)).chain([END]).collect();
    assert_eq!(vertex(&setup(&jumps, &[PLAIN]), &all_outputs(), &raw(true)), None);
}
