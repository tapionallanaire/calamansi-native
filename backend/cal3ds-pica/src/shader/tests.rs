// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-shader-exec`: `tests/video_core/shader.cpp` for the interpreter, and what it leaves out.

use super::bytecode::{Instruction, Op};
use super::*;
use cal3ds_api::StateMode;

mod against_cpp;

const NAN: f32 = f32::NAN;
const INF: f32 = f32::INFINITY;
const END: u32 = 0x22 << 26;
const NOP: u32 = 0x21 << 26;
/// Writes all, and every source as it is.
const PLAIN: u32 = swizzle(0b1111, [0, 1, 2, 3]);

/// The selector is for all three sources.
const fn swizzle(mask: u32, selector: [u32; 4]) -> u32 {
    let selector = selector[0] << 6 | selector[1] << 4 | selector[2] << 2 | selector[3];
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
fn run_on(setup: &ShaderSetup, unit: &mut ShaderUnit, inputs: &[[f32; 4]]) -> [f32; 4] {
    for (to, from) in unit.input.iter_mut().zip(inputs) {
        *to = from.map(F24::new);
    }
    unit.temporary = Zeroable::zeroed();
    Interpreter.run(setup, unit, None);
    unit.output[unit.bank()][0].map(F24::get)
}
fn run(setup: &ShaderSetup, inputs: &[[f32; 4]]) -> [f32; 4] {
    run_on(setup, &mut ShaderUnit::default(), inputs)
}
/// Result of one instruction on the x of its operands.
fn op(op: u32) -> impl Fn(&[f32]) -> f32 {
    let setup = setup(&[arithmetic(op, 0, 0, 1), END], &[PLAIN]);
    move |inputs| run(&setup, &inputs.iter().map(|&x| [x, 0.0, 0.0, 0.0]).collect::<Vec<_>>())[0]
}
fn reload<T: State>(value: &mut T, mut fresh: T) {
    let mut bytes = Vec::new();
    value.save(&mut StateWriter::new(&mut bytes, StateMode::RunAhead));
    let mut reader = StateReader::new(&bytes, StateMode::RunAhead);
    fresh.load(&mut reader).unwrap();
    assert_eq!(reader.remaining(), 0);
    *value = fresh;
}
#[track_caller]
fn close(a: f32, b: f32) {
    assert!((a - b).abs() <= b.abs() * 1e-5, "{a} is not {b}");
}

#[test]
fn add() {
    let add = op(0x00);
    assert_eq!(add(&[1.0, -1.0]), 0.0);
    assert_eq!(add(&[0.0, -0.0]), -0.0);
    assert!(add(&[INF, -INF]).is_nan());
    assert!(add(&[INF, 1.0]).is_infinite());
    assert!(add(&[INF, -1.0]).is_infinite());
}

#[test]
fn call() {
    // Calls 2, which calls 4, which is EX2. Both calls end at once.
    let setup = setup(&[flow(0x24, 0, 2, 1), END, flow(0x24, 0, 4, 1), END, arithmetic(0x05, 0, 0, 0), END], &[PLAIN]);
    close(run(&setup, &[[0.0; 4]])[0], 1.0);
}

/// Bug of the hardware: the first of four calls that end at once does not get back to where it came from.
#[test]
fn the_last_of_four_returns_is_lost() {
    let mut code = [END; 9];
    for at in [0, 2, 4, 6] {
        code[at] = flow(0x24, 0, at as u32 + 2, 1);
    }
    code[8] = NOP;
    let steps = Interpreter.trace(&setup(&code, &[]), &ShaderRegs::default(), &Zeroable::zeroed());
    assert_eq!(steps.iter().map(|step| step.at).collect::<Vec<_>>(), [0, 2, 4, 6, 8, 3]);
}

#[test]
fn dot_products() {
    for (op, sum, first_zero) in [(0x01, 3.0, 0.0), (0x02, 4.0, 0.0), (0x03, 4.0, 1.0)] {
        let setup = setup(&[arithmetic(op, 0, 0, 1), END], &[PLAIN]);
        let dot = |a: f32, b: f32| run(&setup, &[[a; 4], [b; 4]])[0];
        assert_eq!(dot(INF, 0.0), 0.0);
        assert!(dot(NAN, 0.0).is_nan());
        assert_eq!(dot(1.0, 1.0), sum);
        assert_eq!(dot(0.0, 1.0), first_zero);
    }
    // From x to w: another order gives 1.
    let setup = setup(&[arithmetic(0x02, 0, 0, 1), END], &[PLAIN]);
    assert_eq!(run(&setup, &[[1.0, 1e20, -1e20, 0.0], [1.0; 4]])[0], 0.0);
}

#[test]
fn lg2() {
    let lg2 = op(0x06);
    assert!(lg2(&[NAN]).is_nan() && lg2(&[-1.0]).is_nan());
    assert_eq!(lg2(&[0.0]), -INF);
    close(lg2(&[4.0]), 2.0);
    close(lg2(&[64.0]), 6.0);
    close(lg2(&[1e24]), 79.726_27);
}
#[test]
fn ex2() {
    let ex2 = op(0x05);
    assert!(ex2(&[NAN]).is_nan());
    assert_eq!(ex2(&[-800.0]), 0.0);
    close(ex2(&[0.0]), 1.0);
    close(ex2(&[2.0]), 4.0);
    close(ex2(&[6.0]), 64.0);
    close(ex2(&[79.726_27]), 1e24);
    assert_eq!(ex2(&[800.0]), INF);
}

#[test]
fn mul() {
    let mul = op(0x08);
    assert_eq!(mul(&[1.0, -1.0]), -1.0);
    assert_eq!(mul(&[-1.0, 1.0]), -1.0);
    assert_eq!(mul(&[INF, 0.0]), 0.0);
    assert!(mul(&[NAN, 0.0]).is_nan());
    assert_eq!(mul(&[INF, INF]), INF);
    assert_eq!(mul(&[INF, -INF]), -INF);
}

#[test]
fn sge_and_slt() {
    let (sge, slt) = (op(0x09), op(0x0A));
    for (inputs, at_least, less) in [
        ([INF, 0.0], 1.0, 0.0),
        ([0.0, INF], 0.0, 1.0),
        ([NAN, 0.0], 0.0, 0.0),
        ([0.0, NAN], 0.0, 0.0),
        ([INF, INF], 1.0, 0.0),
        ([INF, -INF], 1.0, 0.0),
        ([-INF, INF], 0.0, 1.0),
        ([1.0, -1.0], 1.0, 0.0),
        ([-1.0, 1.0], 0.0, 1.0),
    ] {
        assert_eq!((sge(&inputs), slt(&inputs)), (at_least, less), "{inputs:?}");
    }
}

#[test]
fn flr() {
    let flr = op(0x0B);
    assert_eq!([0.5, -0.5, 1.5, -1.5].map(|x| flr(&[x])), [0.0, -1.0, 1.0, -2.0]);
    assert!(flr(&[NAN]).is_nan());
    assert_eq!(flr(&[INF]), INF);
}

#[test]
fn max_and_min() {
    let (max, min) = (op(0x0C), op(0x0D));
    assert_eq!((max(&[1.0, 0.0]), min(&[1.0, 0.0])), (1.0, 0.0));
    assert_eq!((max(&[0.0, 1.0]), min(&[0.0, 1.0])), (1.0, 0.0));
    assert_eq!((max(&[0.0, INF]), min(&[0.0, INF])), (INF, 0.0));
    // 3dbrew says that the maximum is -INF here.
    assert_eq!((max(&[0.0, -INF]), min(&[0.0, -INF])), (0.0, -INF));
    assert!(max(&[0.0, NAN]).is_nan() && min(&[0.0, NAN]).is_nan());
    assert_eq!((max(&[NAN, 0.0]), min(&[NAN, 0.0])), (0.0, 0.0));
    assert_eq!((max(&[-INF, INF]), min(&[-INF, INF])), (INF, -INF));
}

#[test]
fn rcp_and_rsq() {
    let (rcp, rsq) = (op(0x0E), op(0x0F));
    assert_eq!(rcp(&[0.0]), INF);
    assert_eq!((rcp(&[INF]), rsq(&[INF])), (0.0, 0.0));
    assert!([-2.0, -INF, NAN].iter().all(|&x| rsq(&[x]).is_nan()));
    assert!(rcp(&[NAN]).is_nan());
    for x in [16.0f32, 8.0, 4.0, 2.0, 1.0, 0.5, 0.25, 0.125, 0.0625] {
        close(rcp(&[x]), 1.0 / x);
        close(rsq(&[x]), 1.0 / x.sqrt());
    }
}

#[test]
fn setemit() {
    struct Last(Option<(u8, bool, bool)>);
    impl Emitter for Last {
        fn set(&mut self, vertex: u8, primitive: bool, winding: bool) {
            self.0 = Some((vertex, primitive, winding));
        }
        fn emit(&mut self, _: &AttributeBuffer) {}
    }
    for bits in 0..16 {
        let setup = setup(&[0x2B << 26 | bits << 22, END], &[]);
        let mut last = Last(None);
        Interpreter.run(&setup, &mut ShaderUnit::default(), Some(&mut last));
        assert_eq!(last.0, Some(((bits >> 2) as u8, bits & 2 != 0, bits & 1 != 0)));
    }
}

/// `mova a0.x, v0.x` and `mov o0, c[base + a0.x]`.
fn table_reader(base: u32) -> ShaderSetup {
    let read = arithmetic(0x13, 0, 0x20 + base, 0) | 1 << 19;
    let mut setup = setup(&[arithmetic(0x12, 0, 0, 0), read, END], &[PLAIN]);
    for (i, uniform) in setup.uniforms.f.iter_mut().enumerate() {
        *uniform = [i as f32, i as f32, i as f32, -1.0].map(F24::new);
    }
    setup
}
#[test]
fn uniforms_are_read_by_address() {
    let setup = table_reader(0);
    for i in 0..96 {
        // The fraction is cut off.
        let address = i as f32 + (i % 17) as f32 / 17.0;
        assert_eq!(run(&setup, &[[address, 0.0, 0.0, 0.0]]), [i as f32, i as f32, i as f32, -1.0]);
    }
}
#[test]
fn addresses_wrap_at_128_and_read_ones_behind_the_uniforms() {
    let setup = table_reader(40);
    let ones = [(60.0, 1.0), (74.0, 1.0), (87.0, 1.0), (-42.0, 1.0), (-70.0, 1.0)];
    let uniforms = [(0.0, 40.0), (13.0, 53.0), (50.0, 90.0), (88.0, 0.0), (-40.0, 0.0), (-73.0, 95.0), (-127.0, 41.0)];
    // Too far for a signed byte.
    let ignored = [(128.0, 40.0), (-129.0, 40.0), (1e20, 40.0), (NAN, 40.0)];
    for (address, value) in ones.into_iter().chain(uniforms).chain(ignored) {
        let w = if ones.contains(&(address, value)) { 1.0 } else { -1.0 };
        assert_eq!(run(&setup, &[[address, 0.0, 0.0, 0.0]]), [value, value, value, w], "{address}");
    }
}

#[test]
fn dest_mask_and_source_swizzle() {
    let iota = [1.0, 2.0, 3.0, 4.0];
    for mask in 0..16 {
        let written = |i: usize| if mask & 8 >> i != 0 { iota[i] } else { 0.0 };
        let setup = setup(&[arithmetic(0x13, 0, 0, 0), END], &[swizzle(mask, [0, 1, 2, 3])]);
        assert_eq!(run(&setup, &[iota]), std::array::from_fn(written));
    }
    for bits in 0..256 {
        let selector = [bits >> 6, bits >> 4 & 3, bits >> 2 & 3, bits & 3];
        let setup = setup(&[arithmetic(0x13, 0, 0, 0), END], &[swizzle(0xF, selector)]);
        assert_eq!(run(&setup, &[iota]), selector.map(|i| iota[i as usize]));
    }
}

#[test]
fn mad() {
    let setup = setup(&[0x38 << 26 | 1 << 10 | 2 << 5, END], &[PLAIN]);
    let mad = |a: f32, b: f32, c: f32| run(&setup, &[[a; 4], [b; 4], [c; 4]]);
    assert_eq!(mad(0.0, 0.0, 0.0), [0.0; 4]);
    assert_eq!(mad(1.0, 1.0, 1.0), [2.0; 4]);
    assert_eq!(mad(INF, 0.0, 0.0), [0.0; 4]);
    assert!(mad(NAN, 0.0, 0.0).iter().all(|x| x.is_nan()));
}

/// The C++ runs this only with the JIT, because of its interpreter's counter after an inner loop.
#[test]
fn nested_loop() {
    let code = [
        arithmetic(0x13, 0x10, 0, 0),
        flow(0x29, 0, 3, 0),
        flow(0x29, 1, 3, 0),
        arithmetic(0x00, 0x10, 0x10, 0),
        arithmetic(0x13, 0, 0x10, 0),
        END,
    ];
    // Two loops cannot end at the same instruction, so the inner one gets a word behind its body.
    let code = [code[0], flow(0x29, 0, 4, 0), code[2], code[3], NOP, code[4], END];
    for (outer, inner, step) in [(4u8, 4u8, 1u8), (4, 7, 2), (9, 4, 2), (9, 7, 1)] {
        let mut setup = setup(&code, &[PLAIN]);
        setup.uniforms.i[0] = [outer, 0, step, 0];
        setup.uniforms.i[1] = [inner, 0, 1, 0];
        let mut unit = ShaderUnit::default();
        let x = run_on(&setup, &mut unit, &[[1.0, 0.0, 0.0, 0.0]])[0];
        assert_eq!(x, (u32::from(outer + 1) * u32::from(inner + 1) + 1) as f32);
        // With the JIT it is (outer + 1) * step.
        assert_eq!(unit.address[2], step.into());
    }
}

#[test]
fn conditional() {
    for bits in 0..16u32 {
        let [reference_x, code_x, reference_y, code_y] = [0, 1, 2, 3].map(|bit| bits >> bit & 1);
        let (x, y) = (reference_x == code_x, reference_y == code_y);
        for (op, holds) in [x || y, x && y, x, y].into_iter().enumerate() {
            let condition = reference_x << 3 | reference_y << 2 | op as u32;
            let (yes, no) = (arithmetic(0x13, 0, 0, 0), arithmetic(0x13, 0, 0x10, 0));
            let setup = setup(&[flow(0x28, condition, 3, 2), yes, END, no, END], &[PLAIN]);
            let mut unit = ShaderUnit { condition: [code_x as u8, code_y as u8], ..Default::default() };
            assert_eq!(run_on(&setup, &mut unit, &[[1.0; 4]])[0], holds as u32 as f32);
        }
    }
}

#[test]
fn a_program_without_an_end_stops_at_the_last_word() {
    let mut setup = ShaderSetup::new();
    setup.write_program(0, &[NOP; PROGRAM_WORDS]);
    setup.write_program(PROGRAM_WORDS - 1, &[arithmetic(0x13, 0, 0, 0)]);
    setup.write_swizzles(0, &[PLAIN]);
    assert_eq!(run(&setup, &[[1.0; 4]]), [0.0; 4]);
    assert_eq!(Interpreter.trace(&setup, &ShaderRegs::default(), &Zeroable::zeroed()).len(), PROGRAM_WORDS);
}

/// The second vertex does not write its output, and so has the one of two emits ago.
#[test]
fn outputs_have_two_banks() {
    #[derive(Default)]
    struct Values(Vec<f32>);
    impl Emitter for Values {
        fn set(&mut self, _: u8, _: bool, _: bool) {}
        fn emit(&mut self, output: &AttributeBuffer) {
            self.0.push(output[0][0].get());
        }
    }
    let emit = 0x2A << 26;
    let write = |input| arithmetic(0x13, 0, input, 0);
    let mut setup = setup(&[write(0), emit, write(1), emit, emit, emit, END], &[PLAIN]);
    let mut unit = ShaderUnit::default();
    unit.input[1] = [F24::ONE; 4];
    unit.input[0] = [F24::new(5.0); 4];
    let mut values = Values::default();
    Interpreter.prepare(&mut setup, 0);
    Interpreter.run(&setup, &mut unit, Some(&mut values));
    assert_eq!(values.0, [5.0, 1.0, 5.0, 1.0]);
}

/// Without an emitter the C++ interpreter ends the program, and its JIT goes on. So does this.
#[test]
fn emit_in_a_vertex_shader_does_nothing() {
    let setup = setup(&[0x2A << 26, 0x2B << 26, arithmetic(0x13, 0, 0, 0), END], &[PLAIN]);
    let mut unit = ShaderUnit::default();
    assert_eq!(run_on(&setup, &mut unit, &[[2.0; 4]]), [2.0; 4]);
    assert_eq!(unit.output_bank, 0);
}

/// Vertex and geometry shader take turns on one engine.
#[test]
fn the_entry_point_belongs_to_the_setup() {
    let code = [arithmetic(0x13, 0, 0, 0), END, arithmetic(0x13, 0, 1, 0), END];
    let (mut first, mut second) = (setup(&code, &[PLAIN]), setup(&code, &[PLAIN]));
    let mut engine = engine(false);
    engine.prepare(&mut first, 0);
    assert!(engine.prepare_if_ready(&mut second, 2));
    let mut unit = ShaderUnit::default();
    unit.input[1] = [F24::ONE; 4];
    engine.run(&first, &mut unit, None);
    assert_eq!(unit.output[0][0], [F24::ZERO; 4]);
    engine.run(&second, &mut unit, None);
    assert_eq!(unit.output[0][0], [F24::ONE; 4]);
}

#[test]
fn what_cannot_be_reached_does_not_count() {
    let code = [flow(0x26, 3, 4, 1), END, NOP, NOP, arithmetic(0x13, 0, 0, 0), END];
    let mut setup = setup(&code, &[PLAIN]);
    let before = setup.reached(0);
    assert_eq!(before.tested_bools, 1 << 3);
    let whole = setup.program_hash();
    setup.write_program(2, &[arithmetic(0x00, 0, 0, 0), 0x1234]);
    setup.write_swizzles(1, &[7]);
    assert_ne!(setup.program_hash(), whole);
    assert_eq!(setup.reached(0), before);
    setup.write_program(4, &[arithmetic(0x13, 0, 1, 0)]);
    assert_ne!(setup.reached(0).code_hash, before.code_hash);
}

#[test]
fn a_program_gets_32_sets_of_bools() {
    let mut code: Vec<u32> = (0..6).map(|bool| flow(0x2D, bool, 10, 0)).collect();
    code.resize(11, END);
    let mut setup = setup(&code, &[PLAIN]);
    for bools in 0..32 {
        assert_eq!(setup.bool_specialization(bools | 0x8000, 0), (0x3F, bools));
    }
    assert_eq!(setup.bool_specialization(32, 0), (0, 0));
    assert_eq!(setup.bool_specialization(31, 0), (0x3F, 31), "one that is there already stays");
}

#[test]
fn a_copied_program_has_the_same_hashes() {
    let mut from = setup(&[NOP, END], &[PLAIN]);
    from.write_program(1, &[0]);
    let mut to = ShaderSetup::new();
    to.replace_program(&from.program, from.program_len);
    to.replace_swizzles(&from.swizzles, from.swizzle_len);
    assert_eq!(to.program_len, 2);
    assert_eq!((to.program_hash(), to.swizzle_hash()), (from.program_hash(), from.swizzle_hash()));
}

#[test]
fn a_loaded_setup_forgets_the_program_before() {
    let mut old = setup(&[NOP, END], &[PLAIN]);
    let mut bytes = Vec::new();
    old.save(&mut StateWriter::new(&mut bytes, StateMode::SaveState));
    let hashes = (old.program_hash(), old.swizzle_hash());
    old.write_program(0, &[1; 100]);
    old.write_swizzles(0, &[1; 100]);
    old.uniforms_dirty = false;
    let epoch = old.uniforms_epoch;
    old.load(&mut StateReader::new(&bytes, StateMode::SaveState)).unwrap();
    assert_eq!((old.program_hash(), old.swizzle_hash()), hashes);
    assert!(old.program[2..].iter().chain(&old.swizzles[1..]).all(|&word| word == 0));
    assert!(old.uniforms_dirty && old.uniforms_epoch != epoch);
}

#[test]
fn every_operation_has_its_number() {
    let ops = [(0x05, Op::Ex2), (0x12, Op::Mova), (0x18, Op::DphI), (0x20, Op::Break), (0x22, Op::End)];
    let more = [(0x29, Op::Loop), (0x2D, Op::JmpU), (0x2F, Op::Cmp), (0x37, Op::MadI), (0x38, Op::Mad)];
    for (number, op) in ops.into_iter().chain(more) {
        assert_eq!(Instruction(number << 26 | 0x3FF_FFFF).op(), op);
    }
    assert_eq!(Instruction(0x10 << 26).op(), Op::Unknown);
}
