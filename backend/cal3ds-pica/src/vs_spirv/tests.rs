// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: the modules are valid, and do what the interpreter does.
//!
//! The cases of `tests/video_core/renderer_policies.cpp` and "Tangent Basis Shader Generation" of `shader.cpp` are among
//! these. Where the C++ only looks at the header of a module, it runs here.

use super::*;
use crate::regs::{RegsInternal, VsOutputAttributes};
use crate::shader::{AttributeBuffer, Interpreter, ShaderEngine, ShaderUnit};
use crate::shader_gen::{VsPicaUniforms, VsUniforms, load};
use crate::{F24, shader_gen};
use bytemuck::{Zeroable, bytes_of};
use evaluator::{Evaluator, Value, Vertex};
use rspirv::spirv::BuiltIn;
use std::collections::HashMap;

mod against_interpreter;
mod evaluator;
mod output;

const END: u32 = 0x22 << 26;
const NOP: u32 = 0x21 << 26;
const PLAIN: u32 = swizzle(0b1111, [0, 1, 2, 3], false);
macro_rules! ops {
    ($($name:ident = $op:literal),*) => { $(const $name: u32 = $op;)* };
}
ops! { ADD = 0x00, DP3 = 0x01, DP4 = 0x02, DPH = 0x03, EX2 = 0x05, LG2 = 0x06, LIT = 0x07, MUL = 0x08, SGE = 0x09 }
ops! { SLT = 0x0A, FLR = 0x0B, MAX = 0x0C, MIN = 0x0D, RCP = 0x0E, RSQ = 0x0F, MOVA = 0x12, MOV = 0x13, BREAK = 0x20 }
ops! { CALL = 0x24, CALLC = 0x25, CALLU = 0x26, IFU = 0x27, IFC = 0x28, LOOP = 0x29, JMPC = 0x2C, JMPU = 0x2D, CMP = 0x2E }
/// Conditions of a flow instruction: x is set, y is set.
const IF_X: u32 = 0b1010;
const IF_Y: u32 = 0b0111;

/// The selector and the sign are for all three sources.
const fn swizzle(mask: u32, selector: [u32; 4], negate: bool) -> u32 {
    let source = selector[0] << 7 | selector[1] << 5 | selector[2] << 3 | selector[3] << 1 | negate as u32;
    mask | source << 4 | source << 13 | source << 22
}
/// Registers as in the instruction: 0x10 is the first temporary, 0x20 the first uniform.
const fn arithmetic(op: u32, dest: u32, src1: u32, src2: u32, descriptor: u32, address: u32) -> u32 {
    op << 26 | dest << 21 | address << 19 | src1 << 12 | src2 << 7 | descriptor
}
/// `x` and `y` are comparisons.
const fn compare(x: u32, y: u32, src1: u32, src2: u32) -> u32 {
    CMP << 26 | x << 24 | y << 21 | src1 << 12 | src2 << 7
}
/// The second operand is the one that can be a uniform.
const fn mad(dest: u32, src1: u32, src2: u32, src3: u32, descriptor: u32) -> u32 {
    7 << 29 | dest << 24 | src1 << 17 | src2 << 10 | src3 << 5 | descriptor
}
/// The third is.
const fn madi(dest: u32, src1: u32, src2: u32, src3: u32, descriptor: u32) -> u32 {
    6 << 29 | dest << 24 | src1 << 17 | src2 << 12 | src3 << 5 | descriptor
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
/// Every output register is an output.
fn all_outputs() -> VsConfig {
    VsConfig { outputs: 16, output_map: std::array::from_fn(|n| n as u32), ..VsConfig::zeroed() }
}
/// For a geometry shader, so that the outputs of the program can be seen.
fn raw(accurate_mul: bool) -> VsExtra {
    VsExtra { geometry_shader: true, accurate_mul, ..VsExtra::default() }
}

/// Checks a module with naga, as far as that knows what is in it, and with `spirv-val` if there is one (the Android NDK
/// has it in `shader-tools`).
fn validate(words: &[u32]) {
    assert_eq!(words[..2], [0x0723_0203, 0x0001_0300]);
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let evaluator = Evaluator::new(words);
    // `spirv-val` does not miss this one.
    assert_eq!(evaluator.has(BuiltIn::ClipDistance), evaluator.capabilities().contains(&Capability::ClipDistance));
    if evaluator.is_vertex_shader() {
        let module = naga::front::spv::parse_u8_slice(&bytes, &Default::default()).unwrap();
        // Of a shader for a geometry shader it misses the position, and says so last.
        if evaluator.has(BuiltIn::Position) {
            let flags = naga::valid::ValidationFlags::all();
            naga::valid::Validator::new(flags, naga::valid::Capabilities::all()).validate(&module).unwrap();
        }
    }
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("cal3ds-vs-{}-{number}.spv", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let result = std::process::Command::new("spirv-val").args(["--target-env", "vulkan1.1"]).arg(&path).output();
    std::fs::remove_file(&path).unwrap();
    match result {
        Ok(result) => assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr)),
        Err(error) => eprintln!("only naga looked at this module, there is no spirv-val: {error}"),
    }
}
fn same(a: f32, b: f32) -> bool {
    a == b || a.is_nan() && b.is_nan()
}
/// Runs the program with the generated shader and with the interpreter, and compares all outputs.
#[track_caller]
fn check(setup: &mut ShaderSetup, config: &VsConfig, extra: &VsExtra, input: &[[f32; 4]]) -> [[f32; 4]; 16] {
    let words = vertex(setup, config, extra).expect("a shader");
    let mut evaluator = Evaluator::new(&words);
    let mut attributes: AttributeBuffer = Zeroable::zeroed();
    for (to, from) in attributes.iter_mut().zip(input) {
        *to = from.map(F24::new);
    }
    let inputs = (0..16).map(|n| (n, Value::vector(&attributes[n as usize].map(F24::get)))).collect();
    let result = evaluator.run(&inputs, [bytes_of(&VsPicaUniforms::new(setup)), &[]]).remove(0);

    let start = [F24::ZERO, F24::ZERO, F24::ZERO, F24::ONE];
    let mut unit = ShaderUnit::default();
    unit.input = attributes;
    unit.temporary = [start; 16];
    unit.output = [[start; 16]; 2];
    Interpreter.prepare(setup, config.entry);
    Interpreter.run(setup, &mut unit, None);
    let expected = unit.output[0].map(|output| output.map(F24::get));
    for (register, expected) in expected.iter().enumerate() {
        let output = &result.outputs[&(register as u32)];
        assert!(
            output.iter().zip(expected).all(|(&a, &b)| same(a, b)),
            "o{register} is {output:?}, not {expected:?}\n{:08X?}",
            &setup.program[..setup.program_len as usize],
        );
    }
    expected
}
