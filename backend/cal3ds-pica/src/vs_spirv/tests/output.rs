// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: inputs, the way to the rasterizer, and the shaders that no program is behind.

use super::*;
use crate::shader_gen::attribute::*;

type Vec4 = [f32; 4];

/// What the stage has to put out for a position, written down once more.
fn expected_position(position: Vec4, uniforms: &VsUniforms, wide: bool) -> (Vec4, [f32; 2], f32) {
    let [x, mut y, mut z, w] = position;
    let ndc = z / w;
    if ndc > 0.0 && ndc < 0.000001 {
        z = 0.0;
    }
    if ndc < -1.0 && ndc > -1.00001 {
        z = -w;
    }
    if uniforms.flip_viewport != 0 {
        y = -y;
    }
    let coefficients = uniforms.clip_coef;
    let plane = coefficients[0] * x + coefficients[1] * y + coefficients[2] * z + coefficients[3] * w;
    let clip = [-z, if uniforms.enable_clip1 != 0 { plane } else { 0.0 }];
    let depth = z * uniforms.depth_scale + uniforms.depth_offset * w;
    let flat = |w: f32| (w - 1.0).abs() < 0.0001;
    let mut out = [x, y, -z, w];
    if !(uniforms.free_camera_skip_2d != 0 && flat(w)) {
        let columns = uniforms.free_camera;
        out = std::array::from_fn(|row| (0..4).map(|n| columns[n][row] * out[n]).sum());
    }
    if wide {
        let [scale_x, scale_y, scale_flat, height] = uniforms.wide;
        if flat(out[3]) {
            out[1] *= scale_flat;
            if height > 0.0 {
                out[1] = (out[1] * height + 0.5).floor() / height;
            }
        } else {
            out[0] *= scale_x;
            out[1] *= scale_y;
        }
    }
    (out, clip, depth)
}
fn rotate(q: Vec4, axis: [f32; 3]) -> [f32; 3] {
    let length = q.iter().map(|x| x * x).sum::<f32>().sqrt();
    let [x, y, z, w] = q.map(|x| if length > 0.0 { x / length } else { 0.0 });
    let cross =
        |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross([x, y, z], axis).map(|x| 2.0 * x);
    let u = cross([x, y, z], t);
    std::array::from_fn(|n| axis[n] + w * t[n] + u[n])
}
#[track_caller]
fn close(a: &[f32], b: &[f32]) {
    assert_eq!(a.len(), b.len());
    assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1e-5 * b.abs().max(1.0)), "{a:?} is not {b:?}");
}

fn uniforms() -> Vec<VsUniforms> {
    let still = std::array::from_fn(|row| std::array::from_fn(|column| (row == column) as u8 as f32));
    let plain = VsUniforms {
        depth_scale: -0.75,
        depth_offset: 0.125,
        clip_coef: [0.5, -1.0, 2.0, 0.25],
        free_camera: still,
        free_camera_skip_2d: 1,
        wide: [1.0, 1.0, 1.0, 0.0],
        ..VsUniforms::zeroed()
    };
    let camera = [[0.5, 1.0, 0.0, 0.0], [-1.0, 0.5, 0.25, 0.0], [0.0, 0.0, 1.0, 0.5], [3.0, -2.0, 0.0, 1.0]];
    vec![
        plain,
        VsUniforms { enable_clip1: 1, flip_viewport: 1, wide: [0.8, 0.9, 0.7, 0.0], ..plain },
        VsUniforms { enable_clip1: 7, free_camera: camera, wide: [0.8, 0.9, 0.7, 540.0], ..plain },
        VsUniforms { free_camera: camera, free_camera_skip_2d: 0, ..plain },
    ]
}
const POSITIONS: [Vec4; 7] = [
    [0.3, -0.7, -2.0, 4.0],
    [0.3, -0.7, -0.5, 1.0],
    [1.0, 2.0, 0.000001, 2.0],
    [1.0, 2.0, 0.00001, 2.0],
    [1.0, 2.0, -3.00001, 3.0],
    [1.0, 2.0, -3.1, 3.0],
    [-5.0, 0.123, -0.25, 1.00005],
];

#[test]
fn trivial_shaders() {
    let quaternion = [0.5, -0.25, 1.0, 2.0];
    let colour = [2.0, -0.5, 0.25, 1.0];
    let texcoords = [[0.1, 0.2], [0.3, 0.4], [0.5, 0.6]];
    let view = [7.0, 8.0, 9.0];
    for bits in 0..8 {
        let (clip_planes, wide, tangent_basis) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
        let words = trivial_vertex(clip_planes, wide, tangent_basis);
        validate(&words);
        let mut evaluator = Evaluator::new(&words);
        assert_eq!(evaluator.locations(StorageClass::Input), (0..8).collect::<Vec<_>>());
        assert_eq!(evaluator.locations(StorageClass::Output), (1..9 + tangent_basis as u32).collect::<Vec<_>>());
        for (uniforms, position) in uniforms().iter().flat_map(|u| POSITIONS.map(|p| (u, p))) {
            let inputs = HashMap::from([
                (POSITION, Value::vector(&position)),
                (COLOUR, Value::vector(&colour)),
                (TEXCOORD0, Value::vector(&texcoords[0])),
                (TEXCOORD1, Value::vector(&texcoords[1])),
                (TEXCOORD2, Value::vector(&texcoords[2])),
                (TEXCOORD0_W, Value::F(0.7)),
                (NORMQUAT, Value::vector(&quaternion)),
                (VIEW, Value::vector(&view)),
            ]);
            let vertex = evaluator.run(&inputs, [&[], bytes_of(uniforms)]).remove(0);
            let (expected, clip, depth) = expected_position(position, uniforms, wide);
            close(&vertex.position, &expected);
            close(&vertex.clip, if clip_planes { &clip } else { &[] });
            close(&vertex.outputs[&W_DEPTH], &[depth]);
            // The CPU has clamped the colour already.
            assert_eq!(vertex.outputs[&COLOUR], colour);
            assert_eq!([TEXCOORD0, TEXCOORD1, TEXCOORD2].map(|n| vertex.outputs[&n].clone()), texcoords);
            assert_eq!(vertex.outputs[&TEXCOORD0_W], [0.7]);
            assert_eq!(vertex.outputs[&VIEW], view);
            if tangent_basis {
                close(&vertex.outputs[&NORMQUAT], &rotate(quaternion, [0.0, 0.0, 1.0]));
                close(&vertex.outputs[&TANGENT], &rotate(quaternion, [1.0, 0.0, 0.0]));
            } else {
                assert_eq!(vertex.outputs[&NORMQUAT], quaternion);
            }
        }
    }
}

/// Position, colour, coordinates and quaternion in outputs 0 to 3. The view vector has none.
fn registers() -> RegsInternal {
    let mut regs = RegsInternal::zeroed();
    regs.vs.set_output_mask(0b10_0111);
    regs.rasterizer.set_vs_output_total(4);
    regs.rasterizer.vs_output_attributes_mut()[..4]
        .copy_from_slice(&[0x0302_0100, 0x0B0A_0908, 0x1F10_0D0C, 0x0706_0504].map(|raw| VsOutputAttributes([raw])));
    regs
}

#[test]
fn a_program_up_to_the_rasterizer() {
    let mut regs = registers();
    regs.vs.set_main_offset(2);
    let copy = |to: u32, from: u32| arithmetic(MOV, to, from, 0, 0, 0);
    // o7 is not in the mask, so what is written there is dropped.
    let program = [NOP, NOP, copy(0, 0), copy(1, 1), copy(2, 2), copy(5, 3), copy(7, 3), copy(0x1F, 3), END];
    let mut setup = setup(&program, &[PLAIN]);
    let input: [Vec4; 4] =
        [[1.0, 2.0, -3.0, 4.0], [-0.5, 3.0, 0.25, -2.0], [0.1, 0.2, 0.3, 0.4], [-1.0, 0.5, 0.25, 0.125]];
    let inputs = (0..4).map(|n| (n, Value::vector(&input[n as usize]))).collect();
    for bits in 0..8 {
        let mut config = VsConfig::from_regs(&regs, &mut setup);
        config.wide_top_screen = (bits & 1) as u8;
        let extra = VsExtra { clip_planes: bits & 2 != 0, tangent_basis: bits & 4 != 0, ..VsExtra::default() };
        let words = super::vertex(&setup, &config, &extra).unwrap();
        validate(&words);
        let mut evaluator = Evaluator::new(&words);
        for uniforms in uniforms() {
            let vertex = evaluator.run(&inputs, [&[0; 1632], bytes_of(&uniforms)]).remove(0);
            let (expected, clip, depth) = expected_position(input[0], &uniforms, bits & 1 != 0);
            close(&vertex.position, &expected);
            close(&vertex.clip, if extra.clip_planes { &clip } else { &[] });
            close(&vertex.outputs[&W_DEPTH], &[depth]);
            assert_eq!(vertex.outputs[&COLOUR], [0.5, 1.0, 0.25, 1.0]);
            assert_eq!(vertex.outputs[&TEXCOORD0], [0.1, 0.2]);
            assert_eq!(vertex.outputs[&TEXCOORD0_W], [0.3]);
            // What has no output is 1.
            assert_eq!([TEXCOORD1, TEXCOORD2].map(|n| vertex.outputs[&n].clone()), [[1.0; 2]; 2]);
            assert_eq!(vertex.outputs[&VIEW], [1.0; 3]);
            if extra.tangent_basis {
                close(&vertex.outputs[&NORMQUAT], &rotate(input[3], [0.0, 0.0, 1.0]));
                close(&vertex.outputs[&TANGENT], &rotate(input[3], [1.0, 0.0, 0.0]));
            } else {
                assert_eq!(vertex.outputs[&NORMQUAT], input[3]);
            }
        }
    }
}

#[test]
fn basis_is_the_same_for_both_signs() {
    let mut evaluator = Evaluator::new(&trivial_vertex(false, false, true));
    let mut run = |quaternion: Vec4| {
        let mut inputs: HashMap<_, _> = [(POSITION, 4), (COLOUR, 4), (TEXCOORD0, 2), (TEXCOORD1, 2), (TEXCOORD2, 2)]
            .map(|(location, len)| (location, Value::vector(&vec![1.0; len])))
            .into();
        inputs.insert(TEXCOORD0_W, Value::F(1.0));
        inputs.insert(VIEW, Value::vector(&[1.0; 3]));
        inputs.insert(NORMQUAT, Value::vector(&quaternion));
        let vertex: Vertex = evaluator.run(&inputs, [&[], bytes_of(&uniforms()[0])]).remove(0);
        [NORMQUAT, TANGENT].map(|n| vertex.outputs[&n].clone())
    };
    let q = [0.3, -0.7, 0.1, 0.9];
    assert_eq!(run(q), run(q.map(|x| -x)));
    assert_eq!(run([0.0; 4]), [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0]]);
}

#[test]
fn attributes_have_the_type_of_the_host_format() {
    let copy = |n: u32| arithmetic(MOV, n, n, 0, 0, 0);
    let setup = setup(&[copy(0), copy(1), copy(2), copy(3), copy(5), END], &[PLAIN]);
    let mut extra = raw(true);
    extra.load_flags[..6].copy_from_slice(&[
        load::FLOAT,
        load::SIGNED | load::ZERO_W,
        load::UNSIGNED,
        load::FLOAT | load::ZERO_W,
        load::SIGNED,
        0,
    ]);
    let words = super::vertex(&setup, &all_outputs(), &extra).unwrap();
    validate(&words);
    let mut evaluator = Evaluator::new(&words);
    // Only what the program reads is declared.
    assert_eq!(evaluator.locations(StorageClass::Input), [0, 1, 2, 3, 5]);
    let ints = |values: [i32; 4]| Value::V(values.map(|x| Value::I(x as u32)).to_vec());
    let floats = Value::vector(&[1.0, 2.0, 3.0, 4.0]);
    let inputs = HashMap::from([
        (0, floats.clone()),
        (1, ints([-1, 2, -3, 4])),
        (2, ints([1, 2, 3, 255])),
        (3, floats.clone()),
        (5, floats),
    ]);
    let vertex = evaluator.run(&inputs, [&[0; 1632], &[]]).remove(0);
    assert_eq!(vertex.outputs[&1], [-1.0, 2.0, -3.0, 0.0]);
    assert_eq!(vertex.outputs[&2], [1.0, 2.0, 3.0, 255.0]);
    assert_eq!(vertex.outputs[&3], [1.0, 2.0, 3.0, 0.0]);
    assert_eq!(vertex.outputs[&5], [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn geometry_shader_turns_quaternions_round() {
    let config = GsConfig::from_regs(&registers());
    let position = |n: usize| POSITIONS[n];
    let quaternions = [[0.5, 0.5, 0.5, 0.5], [-0.4, -0.6, -0.5, -0.5], [0.6, 0.4, -0.1, 0.5]];
    let colours = [[-0.5, 3.0, 0.25, -2.0], [0.0, 0.25, 0.5, 1.0], [1.0; 4]];
    let each = |of: &dyn Fn(usize) -> Vec4| Value::V((0..3).map(|n| Value::vector(&of(n))).collect());
    let inputs = HashMap::from([
        (0, each(&position)),
        (1, each(&|n| colours[n])),
        (2, each(&|n| [n as f32, 0.5, 0.75, 9.0])),
        (3, each(&|n| quaternions[n])),
    ]);
    for clip_planes in [false, true] {
        let words = fixed_geometry(&config, clip_planes);
        validate(&words);
        let mut evaluator = Evaluator::new(&words);
        for uniforms in uniforms() {
            let vertices = evaluator.run(&inputs, [&[], bytes_of(&uniforms)]);
            assert_eq!(vertices.len(), 3);
            for (n, vertex) in vertices.iter().enumerate() {
                let (expected, clip, depth) = expected_position(position(n), &uniforms, true);
                close(&vertex.position, &expected);
                close(&vertex.clip, if clip_planes { &clip } else { &[] });
                close(&vertex.outputs[&W_DEPTH], &[depth]);
                let sign = if n == 1 { -1.0 } else { 1.0 };
                assert_eq!(vertex.outputs[&NORMQUAT], quaternions[n].map(|x| x * sign));
                assert_eq!(vertex.outputs[&COLOUR], colours[n].map(|x| x.abs().min(1.0)));
                assert_eq!(vertex.outputs[&TEXCOORD0], [n as f32, 0.5]);
                assert_eq!(vertex.outputs[&TEXCOORD0_W], [0.75]);
                assert_eq!(vertex.outputs[&VIEW], [1.0; 3]);
            }
        }
    }
    // Its inputs are the outputs of the vertex shader that goes with it.
    let program = setup(&[END], &[PLAIN]);
    let vertex = VsConfig { outputs: 4, gs: config, ..shader_gen::VsConfig::zeroed() };
    let vertex = Evaluator::new(&super::vertex(&program, &vertex, &raw(false)).unwrap());
    let geometry = Evaluator::new(&fixed_geometry(&config, false));
    assert_eq!(vertex.locations(StorageClass::Output), geometry.locations(StorageClass::Input));
}

#[test]
fn programs_of_the_cpp_tests() {
    let swizzles = [
        PLAIN,
        swizzle(0b1000, [3, 2, 1, 0], true),
        swizzle(0b1110, [1, 1, 1, 1], false),
        swizzle(0b0011, [0, 1, 2, 3], true),
        swizzle(0b1100, [0, 1, 2, 3], false),
    ];
    let of = |op, dest, a, b, descriptor| arithmetic(op, dest, a, b, descriptor, 0);
    let arithmetic_program = [
        of(MOV, 0x10, 0x00, 0x00, 0),
        of(ADD, 0x11, 0x20, 0x01, 0),
        of(MUL, 0x12, 0x10, 0x11, 0),
        of(FLR, 0x12, 0x12, 0x00, 2),
        of(MAX, 0x12, 0x12, 0x02, 3),
        of(MIN, 0x12, 0x21, 0x12, 0),
        of(DP3, 0x13, 0x22, 0x10, 1),
        of(DP4, 0x13, 0x23, 0x10, 2),
        of(DPH, 0x13, 0x10, 0x14, 3),
        of(RCP, 0x14, 0x13, 0x00, 1),
        of(RSQ, 0x14, 0x13, 0x00, 2),
        of(EX2, 0x15, 0x14, 0x00, 1),
        of(LG2, 0x15, 0x15, 0x00, 3),
        of(SGE, 0x16, 0x10, 0x11, 0),
        of(SLT, 0x16, 0x16, 0x12, 2),
        mad(0x00, 0x10, 0x25, 0x11, 0),
        madi(0x01, 0x12, 0x16, 0x26, 2),
        of(MOV, 0x02, 0x15, 0x00, 3),
        END,
    ];
    let flow_program = [
        of(MOVA, 0, 0, 0, 4),
        arithmetic(MOV, 0x10, 0x20, 0, 0, 1),
        arithmetic(ADD, 0x10, 0x21, 0x10, 0, 2),
        flow(LOOP, 0, 5, 0),
        arithmetic(ADD, 0x10, 0x22, 0x10, 0, 3),
        NOP,
        compare(2, 5, 0x23, 0x10),
        flow(IFC, 0b1001, 9, 1),
        of(ADD, 0x10, 0x24, 0x10, 0),
        of(MUL, 0x10, 0x25, 0x10, 0),
        flow(CALLU, 1, 15, 2),
        flow(JMPC, IF_X, 13, 0),
        of(ADD, 0x10, 0x26, 0x10, 0),
        of(MOV, 0, 0x10, 0, 0),
        END,
        of(ADD, 0x10, 0x27, 0x10, 0),
        of(MOV, 1, 0x10, 0, 0),
    ];
    let backward =
        [of(MOV, 0x10, 0, 0, 0), of(ADD, 0x10, 0x20, 0x10, 0), flow(JMPU, 0, 1, 0), of(MOV, 0, 0x10, 0, 0), END];
    let mut regs = registers();
    regs.vs.set_output_mask(7);
    for program in [&arithmetic_program[..], &flow_program, &backward] {
        let mut setup = setup(program, &swizzles);
        let mut config = VsConfig::from_regs(&regs, &mut setup);
        let mut extra = VsExtra { clip_planes: true, ..VsExtra::default() };
        extra.load_flags[1] = load::SIGNED | load::ZERO_W;
        extra.load_flags[2] = load::UNSIGNED;
        for bits in 0..32 {
            config.wide_top_screen = bits & 1;
            extra.accurate_mul = bits & 2 != 0;
            extra.geometry_shader = bits & 4 != 0;
            extra.clip_planes = bits & 8 != 0;
            // `jmpu` back to a bool that is set would never end.
            (config.bool_mask, config.bool_values) = if bits & 16 != 0 { (3, 2) } else { (0, 0) };
            validate(&super::vertex(&setup, &config, &extra).unwrap());
        }
    }
    // No output at all.
    let config = VsConfig::from_regs(&RegsInternal::zeroed(), &mut setup(&[END], &[PLAIN]));
    let extra = VsExtra { clip_planes: true, tangent_basis: true, ..VsExtra::default() };
    let program = setup(&[of(MOV, 0, 0, 0, 0), END], &[PLAIN]);
    validate(&super::vertex(&program, &config, &extra).unwrap());
    let nothing = GsConfig::zeroed();
    validate(&fixed_geometry(&nothing, true));
}
