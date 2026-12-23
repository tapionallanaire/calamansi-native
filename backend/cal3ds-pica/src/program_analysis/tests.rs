// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-list-repeat`: the `ProgramAnalysis` case of `tests/video_core/pica_policies.cpp`, and what is told of
//! programs against what they do.

use super::*;
use crate::F24;
use crate::accelerated::tests::Random;
use crate::shader::{ShaderEngine, ShaderUnit};

const END: u32 = 0x22 << 26;
const NOP: u32 = 0x21 << 26;
const ADD: u32 = 0x00;
const MUL: u32 = 0x08;
const RCP: u32 = 0x0E;
const MOVA: u32 = 0x12;
const MOV: u32 = 0x13;
const CMP_EQUAL: u32 = 0x2E;
const IFC: u32 = 0x28;
const JMPC: u32 = 0x2C;
const JMPU: u32 = 0x2D;
/// Writes all, and every source as it is.
const PLAIN: u32 = 0x1B << 5 | 0x1B << 14 | 0x1B << 23 | 0xF;
/// Uniform, temporary.
const C: u32 = 0x20;
const R: u32 = 0x10;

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
fn bits(set: UniformSet) -> Vec<usize> {
    (0..96).filter(|i| set[i / 64] >> (i % 64) & 1 != 0).collect()
}
/// The first output is the position. Unlit, no textures.
fn registers() -> RegsInternal {
    let mut regs = RegsInternal::default();
    regs.vs.set_output_mask(1);
    regs.rasterizer.set_vs_output_total(1);
    regs.rasterizer.vs_output_attributes_mut()[0].set_raw(0x0302_0100);
    regs.lighting.set_disable(true);
    regs
}
fn matters(regs: &RegsInternal, setup: &mut ShaderSetup) -> (Vec<usize>, UniformSet) {
    let (matter, zero_sign) = ProgramAnalysis::default().floats_that_matter(regs, setup, &mut Interpreter);
    (bits(matter), zero_sign)
}

#[test]
fn walks_go_by_the_bools() {
    let code = [
        flow(0x27, 0, 3, 1), // if b0, up to 3, else one from there
        arithmetic(ADD, 0, C + 5, 0),
        flow(0x29, 2, 2, 0), // loop by i2
        arithmetic(ADD, 0, C + 70, 0),
        END,
    ];
    let reads = |bools| walk(&code, 0, bools).unwrap();
    let (on, off, both) = (reads(Some(1)), reads(Some(0)), reads(None));
    assert_eq!((bits(on.floats), on.ints, on.indexed), (vec![5], 4, false));
    assert_eq!((bits(off.floats), off.ints), (vec![70], 0));
    assert_eq!((bits(both.floats), both.ints), (vec![5, 70], 4));
    assert!(walk(&[arithmetic(ADD, 0, C + 10, 0) | 1 << 19, END], 0, Some(0)).unwrap().indexed);
}

#[test]
fn walks_find_the_wide_operand() {
    let last_wide = |op: u32| op << 26 | (C + 7) << 7 | 3 << 14;
    let code = [
        last_wide(0x1A),
        0x38 << 26 | (C + 8) << 10, // mad
        0x30 << 26 | (C + 9) << 5,  // madi
        CMP_EQUAL << 26 | (C + 95) << 12,
        flow(JMPU, 0, 6, 1), // if b0 is off
        arithmetic(MOV, 0, C + 1, 0),
        END,
    ];
    assert_eq!(bits(walk(&code, 0, Some(0)).unwrap().floats), [7, 8, 9, 95]);
    assert_eq!(bits(walk(&code, 0, Some(1)).unwrap().floats), [1, 7, 8, 9, 95]);
}

/// A part that ends the program does not hide what is behind it.
#[test]
fn walks_go_on_behind_a_part_that_ends() {
    let read = |n| arithmetic(MOV, 0, C + n, 0);
    let all = |code: &[u32], bools| bits(walk(code, 0, bools).unwrap().floats);
    assert_eq!(all(&[flow(IFC, 0, 3, 1), read(1), END, read(2), read(3), END], Some(0)), [1, 2, 3]);
    assert_eq!(all(&[flow(0x27, 0, 3, 1), read(1), END, read(2), read(3), END], None), [1, 2, 3]);
    // Out of a loop by a break on a condition.
    assert_eq!(all(&[flow(0x29, 0, 3, 0), flow(0x23, 0, 0, 0), read(1), END, read(2), END], Some(0)), [1, 2]);
}

#[test]
fn what_is_kept_goes_by_program_and_bools() {
    let mut setup =
        setup(&[flow(0x27, 3, 2, 1), arithmetic(MOV, 0, C, 0), arithmetic(MOV, 0, C + 1, 0), END], &[PLAIN]);
    let mut programs = ProgramAnalysis::default();
    for _ in 0..2 {
        setup.write_bools(8);
        assert_eq!(bits(programs.floats_read(&mut setup, 0)), [0]);
        setup.write_bools(0);
        assert_eq!(bits(programs.floats_read(&mut setup, 0)), [1]);
        assert_eq!(bits(programs.floats_read(&mut setup, 1)), [0, 1]);
    }
    let before = programs.runnable_hash(&mut setup, 0);
    // What cannot be reached makes no difference.
    setup.write_program(4, &[arithmetic(MOV, 0, C + 9, 0)]);
    assert_eq!(programs.runnable_hash(&mut setup, 0), before);
    setup.write_program(2, &[arithmetic(MOV, 0, C + 2, 0)]);
    assert_ne!(programs.runnable_hash(&mut setup, 0), before);
    assert_eq!(bits(programs.floats_read(&mut setup, 0)), [2]);
    setup.write_program(2, &[arithmetic(MOV, 0, C + 2, 0) | 1 << 19]);
    assert_eq!(programs.floats_read_with_tables(&mut setup, 0), [!0; 2]);
    assert_eq!(programs.floats_read(&mut setup, 0), [0; 2]);
    // Places behind the memory have nothing.
    assert_eq!(programs.floats_read(&mut setup, 0xFFFF), [0; 2]);
}

#[test]
fn temporaries_are_read_first_until_they_are_written_in_full() {
    let read_first = |code: &[u32], swizzle| temporaries::read_first(code, &[swizzle, PLAIN & !1], 0);
    let sum = arithmetic(ADD, R + 4, R + 2, R + 3);
    assert_eq!(read_first(&[arithmetic(MOV, R + 2, 0, 0), sum, END], 0xF), 1 << 3);
    // All but w.
    assert_eq!(read_first(&[arithmetic(MOV, R + 2, 0, 0) | 1, sum, END], PLAIN), 1 << 2 | 1 << 3);
    // What only one source is read of does not read the second.
    assert_eq!(read_first(&[arithmetic(MOV, R + 4, 0, R + 9), arithmetic(RCP, 0, 0, R + 9), END], PLAIN), 0);
    // A comparison has no destination, though there are bits.
    assert_eq!(read_first(&[arithmetic(CMP_EQUAL, R + 5, 0, 0), arithmetic(MOV, 0, R + 5, 0), END], PLAIN), 1 << 5);
    let write = arithmetic(MOV, R + 2, 0, 0);
    let read = arithmetic(MOV, 0, R + 2, 0);
    // Both parts of an if have to write it.
    assert_eq!(read_first(&[flow(IFC, 0, 2, 1), write, write, read, END], PLAIN), 0);
    assert_eq!(read_first(&[flow(IFC, 0, 2, 1), write, NOP, read, END], PLAIN), 1 << 2);
    // A loop runs once at least, a call always, a call on a condition maybe not.
    assert_eq!(read_first(&[flow(0x29, 0, 1, 0), write, read, END], PLAIN), 0);
    assert_eq!(read_first(&[flow(0x24, 0, 3, 1), read, END, write], PLAIN), 0);
    assert_eq!(read_first(&[flow(0x25, 0, 3, 1), read, END, write], PLAIN), 1 << 2);
    assert_eq!(read_first(&[flow(JMPC, 0, 1, 0), END], PLAIN), 0xFFFF);
    // One that calls itself.
    assert_eq!(read_first(&[flow(0x24, 0, 0, 1), END], PLAIN), 0xFFFF);
}

#[test]
fn only_what_the_fragments_get_matters() {
    let mut regs = registers();
    regs.vs.set_output_mask(0b11);
    regs.rasterizer.set_vs_output_total(2);
    regs.rasterizer.vs_output_attributes_mut()[1].set_raw(0x1F1F_0D0C); // texture coordinate 0
    let mut setup = setup(&[arithmetic(ADD, 0, C + 1, 0), arithmetic(ADD, 1, C + 2, 0), END], &[PLAIN]);
    assert_eq!(matters(&regs, &mut setup).0, [1]);
    regs.texturing.main_config_mut().set_texture0_enable(true);
    assert_eq!(matters(&regs, &mut setup).0, [1, 2]);
}

#[test]
fn a_product_with_nothing_depends_on_that_alone() {
    let regs = registers();
    let mut setup = setup(
        &[arithmetic(MUL, R, C + 1, 0), arithmetic(MUL, R, C + 2, R), arithmetic(ADD, 0, C + 3, R), END],
        &[PLAIN],
    );
    setup.uniforms.f[1] = [F24::new(3.0); 4];
    let mut programs = ProgramAnalysis::default();
    let mut matters = |setup: &mut ShaderSetup| bits(programs.floats_that_matter(&regs, setup, &mut Interpreter).0);
    assert_eq!(matters(&mut setup), [2, 3]);
    // With another value it is found anew.
    setup.uniforms.f[2] = [F24::ONE; 4];
    assert_eq!(matters(&mut setup), [1, 2, 3]);
    setup.uniforms.f[2] = [F24::ZERO; 4];
    assert_eq!(matters(&mut setup), [2, 3]);
}

#[test]
fn a_reciprocal_tells_zeroes_apart() {
    let regs = registers();
    let mut setup = setup(
        &[arithmetic(RCP, R, C + 1, 0), arithmetic(MOV, R + 1, C + 2, 0), arithmetic(ADD, 0, R, R + 1), END],
        &[PLAIN],
    );
    // The second source is a temporary, so both are read.
    let (matter, zero_sign) = matters(&regs, &mut setup);
    assert_eq!((matter, bits(zero_sign)), (vec![1, 2], vec![1]));
}

#[test]
fn both_sides_of_a_branch_on_the_vertex_count() {
    let regs = registers();
    let branch = |other: u32| {
        [
            arithmetic(CMP_EQUAL, 0, C + 1, 0),
            flow(IFC, 2, 3, 1),
            arithmetic(MOV, R, C + 2, 0),
            other,
            arithmetic(MOV, 0, R, 0),
            END,
        ]
    };
    let mut one = setup(&branch(arithmetic(MOV, R, C + 3, 0)), &[PLAIN]);
    assert_eq!(matters(&regs, &mut one).0, [1, 2, 3]);
    // What is not plain arithmetic is not gone into: all that is read counts then, and the sign of every zero.
    let mut other = setup(&branch(flow(0x24, 0, 6, 1)), &[PLAIN]);
    other.write_program(6, &[arithmetic(MOV, R, C + 4, 0)]);
    assert_eq!(matters(&regs, &mut other), (vec![1, 2, 4], [0; 2]), "the run goes by the call");
    other.uniforms.f[1] = [F24::ONE; 4];
    assert_eq!(matters(&regs, &mut other), (vec![1, 2, 4], [!0; 2]), "other vertices do");
}

#[test]
fn an_address_that_one_side_sets_is_not_known_after_it() {
    let regs = registers();
    let mut setup = setup(
        &[
            arithmetic(CMP_EQUAL, 0, C + 1, 0),
            flow(IFC, 0b1010, 3, 0),
            arithmetic(MOVA, 0, C + 2, 0),
            arithmetic(MOV, 0, C + 10, 0) | 1 << 19,
            END,
        ],
        &[PLAIN],
    );
    setup.uniforms.f[2] = [F24::new(5.0); 4];
    // Vertices of zeroes read c15, others c10.
    assert_eq!(matters(&regs, &mut setup).1, [!0; 2]);
    setup.uniforms.f[2] = [F24::ZERO; 4];
    assert_eq!(matters(&regs, &mut setup).0, [1, 2, 10]);
}

/// Both sides set it, and the run's side to what it held before.
#[test]
fn an_address_that_both_sides_set_is_not_known_after_them() {
    let regs = registers();
    let mut setup = setup(
        &[
            arithmetic(CMP_EQUAL, 0, C + 1, 0),
            flow(IFC, 0b1010, 3, 1),
            arithmetic(MOVA, 0, C + 2, 0),
            arithmetic(MOVA, 0, C + 3, 0),
            arithmetic(MOV, 0, C + 10, 0) | 1 << 19,
            END,
        ],
        &[PLAIN],
    );
    setup.uniforms.f[3] = [F24::new(5.0); 4];
    // Vertices of zeroes read c10, others c15.
    assert_eq!(matters(&regs, &mut setup).1, [!0; 2]);
}

/// Only a vertex that goes through the branch at the end of a loop's body gets another turn.
#[test]
fn sides_that_part_at_the_end_of_a_loop_tell_nothing() {
    let regs = registers();
    let mut setup = setup(
        &[
            flow(0x29, 0, 4, 0),
            arithmetic(MOV, 0, R, 0),
            arithmetic(CMP_EQUAL, 0, C + 1, 0),
            flow(IFC, 2, 5, 0), // not for a vertex of zeroes
            arithmetic(MOV, R, C + 2, 0),
            END,
        ],
        &[PLAIN],
    );
    setup.write_int(0, [1, 0, 0, 0]);
    assert_eq!(matters(&regs, &mut setup), (vec![1, 2], [!0; 2]));
}

/// A call on a condition at the end of a call returns past where its sides would meet.
#[test]
fn sides_that_do_not_meet_tell_nothing() {
    let regs = registers();
    let mut setup = setup(
        &[
            flow(0x24, 0, 3, 2),
            arithmetic(MOV, 0, R, 0),
            END,
            arithmetic(CMP_EQUAL, 0, C + 1, 0),
            flow(0x25, 2, 5, 1),
            arithmetic(MOV, R, C + 2, 0),
        ],
        &[PLAIN],
    );
    assert_eq!(matters(&regs, &mut setup), (vec![1, 2], [!0; 2]));
    // One side ends the program.
    let code = [arithmetic(CMP_EQUAL, 0, C + 1, 0), flow(IFC, 0b1010, 3, 0), END, arithmetic(MOV, 0, C + 2, 0), END];
    assert_eq!(matters(&regs, &mut self::setup(&code, &[PLAIN])), (vec![1, 2], [!0; 2]));
}

/// Writes programs of nested blocks.
struct Writer<'a> {
    random: &'a mut Random,
    code: Vec<u32>,
}
impl Writer<'_> {
    fn below(&mut self, end: u32) -> u32 {
        self.random.next() % end
    }
    fn arithmetic(&mut self) {
        let (temporary, input) = (R + self.below(4), self.below(2));
        let uniform = C + self.below(12);
        let wide = [uniform, uniform, temporary, input][self.below(4) as usize];
        let narrow = [R + self.below(4), input][self.below(2) as usize];
        let dest = if self.below(3) == 0 { 0 } else { R + self.below(4) };
        let descriptor = self.below(8);
        // The address registers come from uniforms alone: tables that the vertex picks from are not followed.
        let address = if wide == uniform && self.below(4) == 0 { 1 + self.below(3) } else { 0 };
        let word = match self.below(14) {
            0 => arithmetic(MOVA, 0, uniform, 0) | descriptor,
            1 | 2 => {
                let comparisons = self.below(6) << 24 | self.below(6) << 21;
                arithmetic(CMP_EQUAL, 0, wide, narrow) | comparisons | descriptor
            }
            3 | 4 => 0x38 << 26 | dest << 24 | narrow << 17 | wide << 10 | temporary << 5 | address << 22 | descriptor,
            op => {
                const OPS: [u32; 9] = [ADD, 1, 2, MUL, MUL, 9, 0xC, 0xD, MOV];
                arithmetic(OPS[op as usize - 5], dest, wide, narrow) | address << 19 | descriptor
            }
        };
        self.code.push(word);
    }
    fn block(&mut self, depth: u32) {
        for _ in 0..1 + self.below(4) {
            let (at, condition) = (self.code.len(), self.below(16));
            match self.below(if depth == 0 { 4 } else { 7 }) {
                0..4 => self.arithmetic(),
                4 => {
                    self.code.push(0);
                    self.block(depth - 1);
                    self.code.push(NOP);
                    self.code[at] = flow(0x29, condition & 3, self.code.len() as u32 - 1, 0);
                }
                5 => {
                    self.code.push(0);
                    self.block(depth - 1);
                    self.code[at] = flow(JMPC, condition, self.code.len() as u32, 0);
                }
                _ => {
                    let op = 0x27 + self.below(2);
                    self.code.push(0);
                    self.block(depth - 1);
                    let target = self.code.len();
                    if condition & 1 != 0 {
                        self.block(depth - 1);
                    }
                    self.code[at] = flow(op, condition, target as u32, (self.code.len() - target) as u32);
                }
            }
            self.code.push(NOP);
        }
    }
}

/// Changes every uniform that is said not to matter, and runs the program on many vertices.
#[test]
fn what_does_not_matter_changes_nothing() {
    let mut random = Random(5);
    let (mut told, mut spared) = (0, 0);
    let regs = registers();
    for number in 0..6000 {
        let mut writer = Writer { random: &mut random, code: Vec::new() };
        writer.block(3);
        writer.code.push(END);
        let code = writer.code;
        // Small enough not to run into infinities.
        let mut value = || [(); 4].map(|_| F24::new([0.0, 0.0, 1.0, -1.0, 0.5, 2.0][random.next() as usize % 6]));
        let uniforms: [_; 96] = std::array::from_fn(|_| value());
        let others: [_; 96] = std::array::from_fn(|_| value());
        let vertices: [_; 12] = std::array::from_fn(|_| [value(), value()]);
        let swizzles: [u32; 8] = std::array::from_fn(|_| random.next() & !(1 << 4 | 1 << 13 | 1 << 22));
        let mut setup = setup(&code, &swizzles);
        setup.uniforms.f = uniforms;
        setup.write_bools(random.next());
        (0..4).for_each(|i| setup.write_int(i, [random.next() as u8 % 3, random.next() as u8 % 8, 1, 0]));

        let (matter, zero_sign) = ProgramAnalysis::default().floats_that_matter(&regs, &mut setup, &mut Interpreter);
        if zero_sign == ALL {
            continue;
        }
        told += 1;
        let run = |setup: &ShaderSetup| {
            vertices.map(|vertex| {
                let mut unit = ShaderUnit::default();
                unit.input[..2].copy_from_slice(&vertex);
                Interpreter.run(setup, &mut unit, None);
                unit.output[0][0].map(F24::get)
            })
        };
        let before = run(&setup);
        for (index, uniform) in setup.uniforms.f.iter_mut().enumerate() {
            if matter[index / 64] >> (index % 64) & 1 == 0 {
                spared += u32::from(index < 12);
                *uniform = others[index];
            }
        }
        if before.as_flattened().iter().all(|value| value.is_finite()) {
            assert_eq!(run(&setup), before, "program {number}: {code:08X?} {matter:X?}");
        }
    }
    assert!(told > 3000 && spared > 10_000, "{told} {spared}: the programs tell too little");
}

#[test]
fn an_entry_point_behind_the_memory_tells_nothing() {
    let mut regs = registers();
    regs.vs.set_main_offset(0x1000);
    let mut setup = setup(&[END], &[PLAIN]);
    assert_eq!(matters(&regs, &mut setup), (vec![], [!0; 2]));
}
