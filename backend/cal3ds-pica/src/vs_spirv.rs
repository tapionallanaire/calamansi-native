// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: VS/GS shader configs, uniform blocks and SPIR-V vertex and geometry generation.
//!
//! SPIR-V vertex and geometry shaders, written with `rspirv`. They are SPIR-V 1.3, for Vulkan 1.1.
//!
//! - `control_flow` cuts a program into structured pieces and collects what each uses.
//! - `program` writes those pieces, one function each.
//! - `stage` writes what all stages share: the uniform block, the outputs, and the way from a position of the PICA to one
//!   of the host.
//! - `module` is a thin layer over `rspirv`.
//!
//! Uniforms are in set 0: [`VsPicaUniforms`] at binding 0 and [`VsUniforms`] at binding 1.
//!
//! [`VsPicaUniforms`]: crate::shader_gen::VsPicaUniforms
//! [`VsUniforms`]: crate::shader_gen::VsUniforms

use crate::regs::Semantic;
use crate::shader::ShaderSetup;
use crate::shader_gen::{GsConfig, VsConfig, VsExtra, attribute};
use module::Module;
use rspirv::spirv::{Capability, ExecutionMode, ExecutionModel, Op, StorageClass};
use stage::{Features, Stage};

pub(crate) mod control_flow;
mod module;
mod program;
mod stage;
#[cfg(test)]
mod tests;

/// The game's shader. `None` if it uses something that only the GLSL path or the CPU can do: a program that may not end,
/// that calls itself, or that has an instruction without a translation, `break` among them.
pub fn vertex(setup: &ShaderSetup, config: &VsConfig, extra: &VsExtra) -> Option<Vec<u32>> {
    program::generate(setup, config, extra)
        .inspect_err(|error| log::info!("SPIR-V vertex shader generation failed: {error}"))
        .ok()
}

/// Passes [`crate::OutputVertex`] on: for vertices shaded by the CPU.
pub fn trivial_vertex(clip_planes: bool, wide: bool, tangent_basis: bool) -> Vec<u32> {
    let mut m = Module::new();
    let stage = Stage::new(&mut m, Features { clip_planes, wide, tangent_basis });
    let t = m.types;
    let input = |m: &mut Module, ty, location| (ty, m.interface_variable(StorageClass::Input, ty, location));
    let position = input(&mut m, t.vec4, attribute::POSITION);
    let normquat = input(&mut m, t.vec4, attribute::NORMQUAT);
    let passed_on = [
        (t.vec4, attribute::COLOUR, stage.colour),
        (t.vec2, attribute::TEXCOORD0, stage.texcoords[0]),
        (t.vec2, attribute::TEXCOORD1, stage.texcoords[1]),
        (t.vec2, attribute::TEXCOORD2, stage.texcoords[2]),
        (t.f32, attribute::TEXCOORD0_W, stage.texcoord0_w),
        (t.vec3, attribute::VIEW, stage.view),
    ]
    .map(|(ty, location, output)| (input(&mut m, ty, location), output));

    m.capability(Capability::Shader);
    let main = m.begin_function(t.void, &[]).0;
    for ((ty, input), output) in passed_on {
        let value = m.load(ty, input);
        m.store(output, value);
    }
    let quaternion = m.load(normquat.0, normquat.1);
    stage.put_quaternion(&mut m, quaternion);
    let position = m.load(position.0, position.1);
    stage.put_position(&mut m, position);
    m.ret();
    m.end_function();
    m.finish(ExecutionModel::Vertex, main)
}

/// Fixes the quaternions of a triangle: q and -q are the same rotation, but halfway between them is none. So those of the
/// second and third vertex are negated where they are on the other side than the first. For hosts whose fragment shaders
/// cannot do that themselves, for want of barycentric coordinates.
///
/// It goes with a [`vertex`] shader made for a geometry shader, which leaves the rest of the vertex stage to this one.
pub fn fixed_geometry(config: &GsConfig, clip_planes: bool) -> Vec<u32> {
    let mut m = Module::new();
    // Always with the scales of the wide screen: they are ones where nothing is to change.
    let stage = Stage::new(&mut m, Features { clip_planes, wide: true, tangent_basis: false });
    let t = m.types;
    let three = m.u32(3);
    let triangle = m.array(t.vec4, three);
    let inputs: Vec<_> =
        (0..config.vs_outputs).map(|i| m.interface_variable(StorageClass::Input, triangle, i)).collect();

    m.capability(Capability::Geometry);
    let main = m.begin_function(t.void, &[]).0;
    let map = config.semantic_map();
    let outputs = config.vs_outputs.min(config.gs_outputs);
    let vertices = [0, 1, 2].map(|vertex| {
        stage::semantics(&mut m, &map, outputs, |m, output| {
            let vertex = m.u32(vertex);
            let at = m.chain(StorageClass::Input, t.vec4, inputs[output as usize], &[vertex]);
            m.load(t.vec4, at)
        })
    });
    let quaternions = vertices.each_ref().map(|v| stage::construct(&mut m, t.vec4, v, Semantic::QUATERNION_X));
    let zero = m.f32(0.0);
    let opposite = [1, 2].map(|vertex| {
        let dot = m.op(Op::Dot, t.f32, &[quaternions[0], quaternions[vertex]]);
        m.op(Op::FOrdLessThan, t.bool, &[dot, zero])
    });
    for (n, vertex) in vertices.iter().enumerate() {
        let position = stage::construct(&mut m, t.vec4, vertex, Semantic::POSITION_X);
        stage.put_position(&mut m, position);
        let mut quaternion = quaternions[n];
        if n > 0 {
            let opposite = m.splat(t.bvec4, opposite[n - 1]);
            let negated = m.op(Op::FNegate, t.vec4, &[quaternion]);
            quaternion = m.op(Op::Select, t.vec4, &[opposite, negated, quaternion]);
        }
        stage.put_quaternion(&mut m, quaternion);
        stage.put_attributes(&mut m, vertex);
        m.effect(Op::EmitVertex, &[]);
    }
    m.effect(Op::EndPrimitive, &[]);
    m.ret();
    m.end_function();
    m.execution_mode(main, ExecutionMode::Triangles, &[]);
    m.execution_mode(main, ExecutionMode::Invocations, &[1]);
    m.execution_mode(main, ExecutionMode::OutputTriangleStrip, &[]);
    m.execution_mode(main, ExecutionMode::OutputVertices, &[3]);
    m.finish(ExecutionModel::Geometry, main)
}
