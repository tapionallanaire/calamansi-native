// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: tests.
//!
//! `cases` compares the sources with those of the C++, word for word. Here is what that cannot see: whether they
//! compile, and the points in which they differ on purpose.

use super::*;
use crate::regs::{CompareFunc, LogicOp, ProcTexFilter};
use crate::shader_gen::load;
use bytemuck::Zeroable;
use cases::*;
use std::process::Command;

mod cases;

/// Compiles a source by the rules of Vulkan, with `glslangValidator` if there is one. `naga` knows neither texel
/// buffers nor geometry shaders.
#[track_caller]
fn compile(source: &str, stage: &str) {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("cal3ds-glsl-{}-{number}.{stage}", std::process::id()));
    std::fs::write(&path, format!("#version 450\n{source}")).unwrap();
    let result =
        Command::new("glslangValidator").args(["--target-env", "vulkan1.1", "-o"]).args([null(), &path]).output();
    std::fs::remove_file(&path).unwrap();
    match result {
        Ok(result) => assert!(result.status.success(), "{}\n{source}", String::from_utf8_lossy(&result.stdout)),
        Err(error) => eprintln!("nothing compiled this source, there is no glslangValidator: {error}"),
    }
}
fn null() -> &'static std::path::PathBuf {
    static NULL: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    NULL.get_or_init(|| if cfg!(windows) { "NUL" } else { "/dev/null" }.into())
}

#[test]
fn everything_compiles() {
    for seed in 0..40 {
        compile(&source_of_draw(&random_draw(seed)), "frag");
        let case = random_vertex_case(seed);
        if let Some(source) = source_of_program(&case) {
            compile(&source, "vert");
        }
    }
    for n in 0..8 {
        compile(&trivial_vertex(n & 1 != 0, n & 2 != 0, n & 4 != 0), "vert");
        compile(&fixed_geometry(&random_vertex_case(n).gs_config(), n & 1 != 0), "geom");
    }
}

/// Position, colour and first texture coordinates in outputs 0 to 2, and descriptors for all four components, with
/// 0b0011 written, and with none.
fn case(program: &[u32]) -> VertexCase {
    let mut case = VertexCase::zeroed();
    case.code[..program.len()].copy_from_slice(program);
    let plain = 0x1B << 5 | 0x1B << 14 | 0x1B << 23;
    case.swizzles[..3].copy_from_slice(&[plain | 0b1111, plain | 0b0011, plain]);
    case.outputs = 3;
    case.output_total = 3;
    case.output_map = std::array::from_fn(|n| if n < 3 { n as u32 } else { 16 });
    case.output_attributes[..3].copy_from_slice(&[0x0302_0100, 0x0B0A_0908, 0x1F1F_0D0C]);
    case
}
const fn arithmetic(op: u32, dest: u32, src1: u32, src2: u32, descriptor: u32) -> u32 {
    op << 26 | dest << 21 | src1 << 12 | src2 << 7 | descriptor
}
const ADD: u32 = arithmetic(0, 0x10, 0x20, 0x10, 0);

/// Of `renderer_policies.cpp`: a loop, a comparison, branches, a call, and jumps to both sides.
#[test]
fn programs_of_the_cpp_tests() {
    let compare = 0x2E << 26 | 2 << 24 | 5 << 21 | 0x10 << 12 | 3 << 7;
    let forward = [
        arithmetic(0x12, 0, 0, 0, 0),
        arithmetic(0x13, 0x10, 0x20, 0, 0) | 1 << 19,
        ADD | 2 << 19,
        flow(LOOP, 0, 5, 0),
        ADD | 3 << 19,
        NOP,
        compare,
        flow(IFC, 0b1001, 9, 1),
        ADD,
        ADD,
        flow(CALLU, 1, 15, 2),
        flow(JMPC, 0b1110, 13, 0),
        ADD,
        arithmetic(0x13, 0, 0x10, 0, 0),
        END,
        ADD,
        arithmetic(0x13, 1, 0x10, 0, 0),
    ];
    let backward = [ADD, ADD, flow(JMPU, 0, 1, 0), arithmetic(0x13, 0, 0x10, 0, 0), END];
    for program in [&forward[..], &backward] {
        let mut case = case(program);
        case.load_flags[1] = (load::SIGNED | load::ZERO_W).into();
        case.load_flags[2] = load::UNSIGNED.into();
        for bits in 0..32 {
            (case.extra, case.wide) = (bits & 15, bits >> 4);
            compile(&source_of_program(&case).unwrap(), "vert");
        }
    }
    let source = source_of_program(&case(&forward)).unwrap();
    assert!(source.contains("if (all(bvec2(conditional_code.x, !conditional_code.y))) {"), "{source}");
    assert!(source.contains("if (jmp_to <= 13u) {") && !source.contains("switch"), "{source}");
    // A bool whose value is known leaves no question behind.
    let known = source_of_program(&VertexCase { bool_mask: 2, bool_values: 2, ..case(&forward) }).unwrap();
    assert!(source.contains("uniforms.b & 2u") && !known.contains("uniforms.b &") && known.contains("sub_15_17();"));
    let known = source_of_program(&VertexCase { bool_mask: 2, ..case(&forward) }).unwrap();
    assert!(!known.contains("sub_15_17"), "{known}");
    assert!(source_of_program(&case(&backward)).unwrap().contains("switch (jmp_to) {"));

    let failures: [&[u32]; 6] = [
        &[ADD],
        &[flow(CALL, 0, 0, 2), END],
        &[flow(LOOP, 0, 2, 0), ADD, flow(0x20, 0, 0, 0), END],
        &[arithmetic(0x07, 0, 0, 0, 0), END],
        &[arithmetic(0x04, 0, 0, 0, 0), END],
        &[0x10 << 26, END],
    ];
    for program in failures {
        assert_eq!(source_of_program(&case(program)), None, "{program:X?}");
    }
}

/// The C++ leaves the outer loop with the counter of the inner one.
#[test]
fn a_loop_gives_the_outer_one_its_counter_back() {
    let nested = [flow(LOOP, 0, 3, 0), flow(LOOP, 1, 2, 0), ADD | 3 << 19, ADD | 3 << 19, END];
    let source = source_of_program(&case(&nested)).unwrap();
    compile(&source, "vert");
    let at = |text: &str| source.find(text).unwrap_or_else(|| panic!("no {text} in\n{source}"));
    assert!(at("int outer1 = address_registers.z;") < at("address_registers.z = int(uniforms.i[1].y);"));
    let restored = at("if (--loop_depth != 0u) { address_registers.z = outer1; }");
    assert!(at("++loop1") < restored);
    assert!(restored < restored + source[restored..].find("reg_tmp0.xyzw = ").unwrap());
    let single = source_of_program(&case(&[flow(LOOP, 0, 1, 0), ADD, END])).unwrap();
    assert!(!single.contains("loop_depth") && !single.contains("outer"), "{single}");
}

/// The C++ writes the main part as a loop around a switch here, too.
#[test]
fn only_the_piece_that_jumps_back_gets_a_switch() {
    let program = [flow(JMPU, 0, 4, 0), flow(IFU, 1, 4, 0), ADD, flow(JMPU, 2, 2, 0), END];
    let source = source_of_program(&case(&program)).unwrap();
    compile(&source, "vert");
    let body = |name: &str| {
        let from = source.split_once(&format!("bool {name}() {{\n")).unwrap().1;
        from.split_once("\n}\n").unwrap().0
    };
    assert!(body("sub_0_4096").contains("if (jmp_to <= 4u) {") && !body("sub_0_4096").contains("switch"), "{source}");
    assert!(body("sub_2_4").contains("switch (jmp_to) {"), "{source}");
}

/// Else the check would decide about the next instruction.
#[test]
fn a_reciprocal_that_goes_nowhere_leaves_no_check_behind() {
    for op in [0x0E, 0x0F] {
        let source =
            |dest, descriptor| source_of_program(&case(&[arithmetic(op, dest, 0, 0, descriptor), ADD, END])).unwrap();
        assert!(source(0x10, 1).contains(".x > 0.0)") || source(0x10, 1).contains(".x != 0.0)"));
        for (dest, descriptor) in [(0x10, 2), (5, 0)] {
            let source = source(dest, descriptor);
            assert!(!source.contains("if (vs_in_reg0"), "{source}");
        }
    }
}

/// For these the C++ writes something that is no GLSL, or reads past a table.
#[test]
fn values_that_the_cpp_has_no_shader_for() {
    let mut draw = Draw::zeroed();
    let merger = draw.regs.framebuffer.output_merger_mut();
    merger.alpha_test_mut().set_func(CompareFunc::ALWAYS);
    merger.set_logic_op(LogicOp::COPY_INVERTED);
    draw.regs.lighting.set_disable(true);
    let source = source_of_draw(&draw);
    compile(&source, "frag");
    assert!(source.ends_with("color = combiner_output;\n}\n"), "{source}");
    compile(&fixed_geometry(&GsConfig::zeroed(), true), "geom");
    for filter in 0..8 {
        // The seed is one with a procedural texture.
        let mut draw = (0..).map(random_draw).find(|draw| source_of_draw(draw).contains("SampleProcTexColor")).unwrap();
        draw.regs.texturing.proctex_lut_mut().set_filter(ProcTexFilter(filter));
        let source = source_of_draw(&draw);
        compile(&source, "frag");
        assert_eq!(source.contains("return vec4(0.0);\n}\nvec4 ProcTex()"), filter > 5, "{source}");
        assert!(!source.contains("lod_i + 1)") || source.contains("min(lod_i + 1, 7)"));
    }
}
