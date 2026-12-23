// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: vertex and geometry shaders, all but a game's program.

use super::{SEPARATE_SHADERS, control_flow, program, put};
use crate::regs::Semantic;
use crate::shader::ShaderSetup;
use crate::shader_gen::{GsConfig, VsConfig, VsExtra, attribute, load};

/// [`crate::shader_gen::VsPicaUniforms`].
const PICA_UNIFORMS: &str = "
layout(set = 0, binding = 0, std140) uniform vs_pica_data {
    uint b;
    uvec4 i[4];
    vec4 f[97];
} uniforms;
";
/// [`crate::shader_gen::VsUniforms`], up to `wide`.
const UNIFORMS: &str = "
layout(set = 0, binding = 1, std140) uniform vs_data {
    bool enable_clip1;
    bool flip_viewport;
    float depth_scale;
    float depth_offset;
    vec4 clip_coef;
    mat4 freecam_matrix;
    bool freecam_skip_2d;
";
const POSITION_HELPERS: &str = "};

const vec2 EPSILON_Z = vec2(0.000001f, -1.00001f);

vec4 SanitizeVertex(vec4 vtx_pos) {
    float ndc_z = vtx_pos.z / vtx_pos.w;
    if (ndc_z > 0.f && ndc_z < EPSILON_Z[0]) {
        vtx_pos.z = 0.f;
    }
    if (ndc_z < -1.f && ndc_z > EPSILON_Z[1]) {
        vtx_pos.z = -vtx_pos.w;
    }
    return vtx_pos;
}

vec4 ApplyFreeCam(vec4 clip_pos) {
    if (freecam_skip_2d && abs(clip_pos.w - 1.0) < 0.0001) {
        return clip_pos;
    }
    return freecam_matrix * clip_pos;
}
";
/// For a top screen shown at another shape than the console's: the picture is drawn squeezed by as much as showing it
/// stretches it. A vertex without perspective (w of one) is what a game draws flat, its HUD: that is squeezed about the
/// middle of the screen.
const WIDE_HELPER: &str = "
vec4 ApplyWide(vec4 clip_pos) {
    if (abs(clip_pos.w - 1.0) < 0.0001) {
        clip_pos.y *= wide.z;
        if (wide.w > 0.0) {
            clip_pos.y = floor(clip_pos.y * wide.w + 0.5) / wide.w;
        }
    } else {
        clip_pos.xy *= wide.xy;
    }
    return clip_pos;
}
";
const TANGENT_BASIS_HELPER: &str = "
void EmitTangentBasis(vec4 q) {
    float len_sq = dot(q, q);
    float s = len_sq > 0.0 ? (2.0 / len_sq) : 0.0;
    float sx = s * q.x;
    float sy = s * q.y;
    float sz = s * q.z;
    float xx = sx * q.x;
    float yy = sy * q.y;
    float zz = sz * q.z;
    float xy = sx * q.y;
    float xz = sx * q.z;
    float xw = sx * q.w;
    float yz = sy * q.z;
    float yw = sy * q.w;
    float zw = sz * q.w;
    basis_normal = vec3(xz + yw, yz - xw, 1.0 - (xx + yy));
    basis_tangent = vec3(1.0 - (yy + zz), xy + zw, xz - yw);
}
";

/// A shader without `wide` is as if there were no such thing, and those kept from before stay good.
fn uniforms(wide: bool) -> String {
    let (member, helper) = if wide { ("    vec4 wide;\n", WIDE_HELPER) } else { ("", "") };
    [UNIFORMS, member, POSITION_HELPERS, helper].concat()
}

/// What the rasterizer gets.
fn outputs(clip_planes: bool, tangent_basis: bool) -> String {
    let mut out = String::new();
    let mut output = |variable, location| put!(out, "layout(location = {location}) out {variable};\n");
    output("vec4 primary_color", attribute::COLOUR);
    output("vec2 texcoord0", attribute::TEXCOORD0);
    output("vec2 texcoord1", attribute::TEXCOORD1);
    output("vec2 texcoord2", attribute::TEXCOORD2);
    output("float texcoord0_w", attribute::TEXCOORD0_W);
    if tangent_basis {
        output("vec3 basis_normal", attribute::NORMQUAT);
        output("vec3 basis_tangent", attribute::TANGENT);
    } else {
        output("vec4 normquat", attribute::NORMQUAT);
    }
    output("vec3 view", attribute::VIEW);
    output("float w_depth", attribute::W_DEPTH);
    // Invariant: the same vertices come to the very same position in every pipeline the shader is built into. The
    // renderer draws depth first with one pipeline and tests "equal" against it with another, which holds only where
    // the two agree.
    out += "out gl_PerVertex {\n    invariant vec4 gl_Position;\n";
    if clip_planes {
        out += "    float gl_ClipDistance[2];\n";
    }
    out += "};\n";
    out
}

/// From `vtx_pos`, the position as the PICA has it, to what the host needs. Every vertex stage puts out the depth with
/// W-buffering; a fragment shader takes it where the draw has W-buffering.
fn put_position(out: &mut String, clip_planes: bool, wide: bool) {
    *out += "    vtx_pos = SanitizeVertex(vtx_pos);\n";
    *out += "    if (flip_viewport) {\n        vtx_pos.y = -vtx_pos.y;\n    }\n";
    *out += "    w_depth = vtx_pos.z * depth_scale + depth_offset * vtx_pos.w;\n";
    let position = "ApplyFreeCam(vec4(vtx_pos.x, vtx_pos.y, -vtx_pos.z, vtx_pos.w))";
    if wide {
        put!(*out, "    gl_Position = ApplyWide({position});\n");
    } else {
        put!(*out, "    gl_Position = {position};\n");
    }
    if clip_planes {
        // The first is the fixed clipping plane of the PICA, z <= 0.
        *out += "    gl_ClipDistance[0] = -vtx_pos.z;
    if (enable_clip1) {
        gl_ClipDistance[1] = dot(clip_coef, vtx_pos);
    } else {
        gl_ClipDistance[1] = 0.0;
    }
";
    }
}

pub fn trivial_vertex(clip_planes: bool, wide: bool, tangent_basis: bool) -> String {
    let mut out = SEPARATE_SHADERS.to_owned();
    for (variable, location) in [
        ("vec4 vert_position", attribute::POSITION),
        ("vec4 vert_color", attribute::COLOUR),
        ("vec2 vert_texcoord0", attribute::TEXCOORD0),
        ("vec2 vert_texcoord1", attribute::TEXCOORD1),
        ("vec2 vert_texcoord2", attribute::TEXCOORD2),
        ("float vert_texcoord0_w", attribute::TEXCOORD0_W),
        ("vec4 vert_normquat", attribute::NORMQUAT),
        ("vec3 vert_view", attribute::VIEW),
    ] {
        put!(out, "layout(location = {location}) in {variable};\n");
    }
    out += &outputs(clip_planes, tangent_basis);
    out += &uniforms(wide);
    if tangent_basis {
        out += TANGENT_BASIS_HELPER;
    }
    out += "
void main() {
    primary_color = vert_color;
    texcoord0 = vert_texcoord0;
    texcoord1 = vert_texcoord1;
    texcoord2 = vert_texcoord2;
    texcoord0_w = vert_texcoord0_w;
";
    out += if tangent_basis { "    EmitTangentBasis(vert_normquat);\n" } else { "    normquat = vert_normquat;\n" };
    out += "    view = vert_view;\n    vec4 vtx_pos = vert_position;\n";
    put_position(&mut out, clip_planes, wide);
    out += "}\n";
    out
}

/// Gives the outputs of a program their meaning.
struct Semantics {
    map: [Option<(u32, u32)>; 24],
    /// How many outputs there are.
    count: u32,
    /// An output is `{prefix}{number}{suffix}`.
    prefix: &'static str,
    suffix: &'static str,
}
impl Semantics {
    fn new(config: &GsConfig, prefix: &'static str, suffix: &'static str) -> Self {
        Self { map: config.semantic_map(), count: config.gs_outputs, prefix, suffix }
    }
    /// `len` semantics from `first` on. What no output has is 1.
    fn list(&self, first: Semantic, len: usize) -> String {
        let Self { prefix, suffix, .. } = self;
        let values = self.map[first.0 as usize..][..len].iter().map(|&place| match place {
            Some((output, component)) if output < self.count => {
                format!("{prefix}{output}{suffix}.{}", ["x", "y", "z", "w"][component as usize])
            }
            _ => "1.0".to_owned(),
        });
        values.collect::<Vec<_>>().join(", ")
    }
    fn put_position(&self, out: &mut String, clip_planes: bool, wide: bool) {
        put!(*out, "    vec4 vtx_pos = vec4({});\n", self.list(Semantic::POSITION_X, 4));
        put_position(out, clip_planes, wide);
    }
    /// All but position and quaternion.
    fn put_attributes(&self, out: &mut String) {
        put!(*out, "    vec4 vtx_color = vec4({});\n", self.list(Semantic::COLOR_R, 4));
        *out += "    primary_color = min(abs(vtx_color), vec4(1.0));\n";
        put!(*out, "    texcoord0 = vec2({});\n", self.list(Semantic::TEXCOORD0_U, 2));
        put!(*out, "    texcoord1 = vec2({});\n", self.list(Semantic::TEXCOORD1_U, 2));
        put!(*out, "    texcoord0_w = {};\n", self.list(Semantic::TEXCOORD0_W, 1));
        put!(*out, "    view = vec3({});\n", self.list(Semantic::VIEW_X, 3));
        put!(*out, "    texcoord2 = vec2({});\n", self.list(Semantic::TEXCOORD2_U, 2));
    }
}

pub fn vertex(setup: &ShaderSetup, config: &VsConfig, extra: &VsExtra) -> control_flow::Result<String> {
    let (code, inputs) = program::translate(setup, config, extra.accurate_mul)?;
    let used_inputs = (0..16).filter(|n| inputs >> n & 1 != 0);

    let mut out = SEPARATE_SHADERS.to_owned();
    out += PICA_UNIFORMS;
    let wide = config.wide_top_screen != 0;
    out += &uniforms(wide);
    for n in used_inputs.clone() {
        // Attributes keep the type that the host reads them with.
        let prefix = match extra.load_flags[n] {
            flags if flags & load::FLOAT != 0 => "",
            flags if flags & load::SIGNED != 0 => "i",
            flags if flags & load::UNSIGNED != 0 => "u",
            _ => "",
        };
        put!(out, "layout(location = {n}) in {prefix}vec4 vs_in_typed_reg{n};\nvec4 vs_in_reg{n};\n");
    }
    out.push('\n');

    if extra.geometry_shader {
        for n in 0..config.outputs {
            put!(out, "layout(location = {n}) out vec4 vs_out_attr{n};\n");
        }
        out += "void EmitVtx() {}\n";
    } else {
        out += &outputs(extra.clip_planes, extra.tangent_basis);
        if extra.tangent_basis {
            out += TANGENT_BASIS_HELPER;
        }
        for n in 0..config.outputs {
            put!(out, "vec4 vs_out_attr{n};\n");
        }
        let semantics = Semantics::new(&config.gs, "vs_out_attr", "");
        put!(
            out,
            "vec4 GetVertexQuaternion() {{\n    return vec4({});\n}}\n\nvoid EmitVtx() {{\n",
            semantics.list(Semantic::QUATERNION_X, 4)
        );
        semantics.put_position(&mut out, extra.clip_planes, wide);
        out += if extra.tangent_basis {
            "    EmitTangentBasis(GetVertexQuaternion());\n"
        } else {
            "    normquat = GetVertexQuaternion();\n"
        };
        semantics.put_attributes(&mut out);
        out += "}\n";
    }

    out += "bool exec_shader();\n\nvoid main() {\n";
    for n in used_inputs {
        put!(out, "    vs_in_reg{n} = vec4(vs_in_typed_reg{n});\n");
        if extra.load_flags[n] & load::ZERO_W != 0 {
            put!(out, "    vs_in_reg{n}.w = 0;\n");
        }
    }
    for n in 0..config.outputs {
        put!(out, "    vs_out_attr{n} = vec4(0.0, 0.0, 0.0, 1.0);\n");
    }
    out += "\n    exec_shader();\n    EmitVtx();\n}\n\n";
    out += &code;
    Ok(out)
}

pub fn fixed_geometry(config: &GsConfig, clip_planes: bool) -> String {
    let mut out = SEPARATE_SHADERS.to_owned();
    out += "\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\n\n";
    out += &outputs(clip_planes, false);
    // Always with the scales of the wide screen: they are ones where nothing is to change.
    out += &uniforms(true);
    out.push('\n');
    for n in 0..config.vs_outputs {
        put!(out, "layout(location = {n}) in vec4 vs_out_attr{n}[];\n");
    }
    // An array of nothing is no GLSL, so without outputs there is one element that nobody uses.
    put!(out, "\nstruct Vertex {{\n    vec4 attributes[{}];\n}};\n\n", config.gs_outputs.max(1));

    let semantics = Semantics::new(config, "vtx.attributes[", "]");
    put!(
        out,
        "vec4 GetVertexQuaternion(Vertex vtx) {{\n    return vec4({});\n}}\n\n",
        semantics.list(Semantic::QUATERNION_X, 4)
    );
    out += "void EmitVtx(Vertex vtx, bool quats_opposite) {\n";
    semantics.put_position(&mut out, clip_planes, true);
    out += "    vec4 vtx_quat = GetVertexQuaternion(vtx);\n";
    out += "    normquat = mix(vtx_quat, -vtx_quat, bvec4(quats_opposite));\n";
    semantics.put_attributes(&mut out);
    out += "    EmitVertex();\n}\n";

    out += "
bool AreQuaternionsOpposite(vec4 qa, vec4 qb) {
    return (dot(qa, qb) < 0.0);
}

void EmitPrim(Vertex vtx0, Vertex vtx1, Vertex vtx2) {
    EmitVtx(vtx0, false);
    EmitVtx(vtx1, AreQuaternionsOpposite(GetVertexQuaternion(vtx0), GetVertexQuaternion(vtx1)));
    EmitVtx(vtx2, AreQuaternionsOpposite(GetVertexQuaternion(vtx0), GetVertexQuaternion(vtx2)));
    EndPrimitive();
}

void main() {
    Vertex prim_buffer[3];
";
    for vertex in (0..3).filter(|_| config.gs_outputs != 0) {
        let attributes: Vec<_> = (0..config.vs_outputs).map(|n| format!("vs_out_attr{n}[{vertex}]")).collect();
        let (count, attributes) = (config.gs_outputs, attributes.join(", "));
        put!(out, "    prim_buffer[{vertex}].attributes = vec4[{count}]({attributes});\n");
    }
    out += "    EmitPrim(prim_buffer[0], prim_buffer[1], prim_buffer[2]);\n}\n";
    out
}
