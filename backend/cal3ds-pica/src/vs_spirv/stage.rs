// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-vs-spirv`: the last stage before the rasterizer, whichever it is.

use super::module::{Id, Module};
use crate::regs::Semantic;
use crate::shader_gen::attribute;
use rspirv::spirv::{GlslStd450Op as Glsl, Op, StorageClass};

#[derive(Clone, Copy)]
pub struct Features {
    pub clip_planes: bool,
    pub wide: bool,
    /// See [`attribute::TANGENT`].
    pub tangent_basis: bool,
}

/// Its uniform block and its outputs.
pub struct Stage {
    features: Features,
    /// [`crate::shader_gen::VsUniforms`].
    uniforms: Id,
    per_vertex: Id,
    pub colour: Id,
    pub texcoords: [Id; 3],
    pub texcoord0_w: Id,
    pub view: Id,
    normquat: Id,
    tangent: Option<Id>,
    w_depth: Id,
}

/// Members of the uniform block. `wide` is declared only where it is used.
mod member {
    pub const ENABLE_CLIP1: i32 = 0;
    pub const FLIP_VIEWPORT: i32 = 1;
    pub const DEPTH_SCALE: i32 = 2;
    pub const DEPTH_OFFSET: i32 = 3;
    pub const CLIP_COEF: i32 = 4;
    pub const FREE_CAMERA: i32 = 5;
    pub const FREE_CAMERA_SKIP_2D: i32 = 6;
    pub const WIDE: i32 = 7;
}

/// Values by [`Semantic`]. What no output has is 1.
pub type Semantics = [Id; 24];
/// `load` gives the value of an output.
pub fn semantics(
    m: &mut Module,
    map: &[Option<(u32, u32)>; 24],
    outputs: u32,
    mut load: impl FnMut(&mut Module, u32) -> Id,
) -> Semantics {
    let one = m.f32(1.0);
    let mut loaded = [None; 16];
    map.map(|place| match place {
        Some((output, component)) if output < outputs => {
            let value = *loaded[output as usize].get_or_insert_with(|| load(m, output));
            m.component(value, component)
        }
        _ => one,
    })
}
/// A vector from the semantics that begin with `first`.
pub fn construct(m: &mut Module, ty: Id, values: &Semantics, first: Semantic) -> Id {
    let t = m.types;
    let len = [(t.vec2, 2), (t.vec3, 3), (t.vec4, 4)].iter().find(|(vector, _)| *vector == ty).expect("a vector").1;
    m.op(Op::CompositeConstruct, ty, &values[first.0 as usize..][..len])
}

impl Stage {
    pub fn new(m: &mut Module, features: Features) -> Self {
        let t = m.types;
        let matrix = m.uniform_array(t.vec4, 4);
        let members =
            [(t.u32, 0), (t.u32, 4), (t.f32, 8), (t.f32, 12), (t.vec4, 16), (matrix, 32), (t.u32, 96), (t.vec4, 112)];
        let members = if features.wide { &members[..] } else { &members[..member::WIDE as usize] };
        let uniforms = m.uniform_block(1, members);
        let mut output = |ty, location| m.interface_variable(StorageClass::Output, ty, location);
        Self {
            features,
            uniforms,
            colour: output(t.vec4, attribute::COLOUR),
            texcoords: [attribute::TEXCOORD0, attribute::TEXCOORD1, attribute::TEXCOORD2].map(|n| output(t.vec2, n)),
            texcoord0_w: output(t.f32, attribute::TEXCOORD0_W),
            view: output(t.vec3, attribute::VIEW),
            normquat: output(if features.tangent_basis { t.vec3 } else { t.vec4 }, attribute::NORMQUAT),
            tangent: features.tangent_basis.then(|| output(t.vec3, attribute::TANGENT)),
            w_depth: output(t.f32, attribute::W_DEPTH),
            per_vertex: m.per_vertex(features.clip_planes),
        }
    }

    fn uniform(&self, m: &mut Module, ty: Id, member: i32) -> Id {
        let member = m.i32(member);
        let at = m.chain(StorageClass::Uniform, ty, self.uniforms, &[member]);
        m.load(ty, at)
    }
    fn flag(&self, m: &mut Module, member: i32) -> Id {
        let t = m.types;
        let (value, zero) = (self.uniform(m, t.u32, member), m.u32(0));
        m.op(Op::INotEqual, t.bool, &[value, zero])
    }

    /// Position, clip distances and the depth with W-buffering.
    pub fn put_position(&self, m: &mut Module, position: Id) {
        let t = m.types;
        let position = sanitize(m, position);
        let flip = self.flag(m, member::FLIP_VIEWPORT);
        let y = m.component(position, 1);
        let flipped = m.op(Op::FNegate, t.f32, &[y]);
        let y = m.op(Op::Select, t.f32, &[flip, flipped, y]);
        let position = m.with(position, 1, y);
        let [x, y, z, w] = m.components(position);

        let scale = self.uniform(m, t.f32, member::DEPTH_SCALE);
        let offset = self.uniform(m, t.f32, member::DEPTH_OFFSET);
        let scaled = m.op(Op::FMul, t.f32, &[z, scale]);
        let moved = m.op(Op::FMul, t.f32, &[offset, w]);
        let depth = m.op(Op::FAdd, t.f32, &[scaled, moved]);
        m.store(self.w_depth, depth);

        let depth_out = m.op(Op::FNegate, t.f32, &[z]);
        let mut clip = m.op(Op::CompositeConstruct, t.vec4, &[x, y, depth_out, w]);
        clip = self.free_camera(m, clip);
        if self.features.wide {
            clip = self.widen(m, clip);
        }
        let first = m.i32(0);
        let at = m.chain(StorageClass::Output, t.vec4, self.per_vertex, &[first]);
        m.store(at, clip);

        if self.features.clip_planes {
            // The PICA clips z to be 0 or less, and against one plane that the game can choose. Both go by the position
            // before the camera.
            let enabled = self.flag(m, member::ENABLE_CLIP1);
            let coefficients = self.uniform(m, t.vec4, member::CLIP_COEF);
            let distance = m.op(Op::Dot, t.f32, &[coefficients, position]);
            let zero = m.f32(0.0);
            let distance = m.op(Op::Select, t.f32, &[enabled, distance, zero]);
            let clip_distance = m.i32(1);
            for (n, distance) in [depth_out, distance].into_iter().enumerate() {
                let n = m.i32(n as i32);
                let at = m.chain(StorageClass::Output, t.f32, self.per_vertex, &[clip_distance, n]);
                m.store(at, distance);
            }
        }
    }
    fn free_camera(&self, m: &mut Module, clip: Id) -> Id {
        let t = m.types;
        let skip_2d = self.flag(m, member::FREE_CAMERA_SKIP_2D);
        let flat = is_flat(m, clip);
        let stays = m.op(Op::LogicalAnd, t.bool, &[skip_2d, flat]);
        let member = m.i32(member::FREE_CAMERA);
        let moved = m.components::<4>(clip).into_iter().enumerate().map(|(n, value)| {
            let n = m.u32(n as u32);
            let at = m.chain(StorageClass::Uniform, t.vec4, self.uniforms, &[member, n]);
            let column = m.load(t.vec4, at);
            m.op(Op::VectorTimesScalar, t.vec4, &[column, value])
        });
        let columns: Vec<_> = moved.collect();
        let moved = columns.into_iter().reduce(|sum, column| m.op(Op::FAdd, t.vec4, &[sum, column])).expect("four");
        let stays = m.splat(t.bvec4, stays);
        m.op(Op::Select, t.vec4, &[stays, clip, moved])
    }
    /// For a top screen shown at another shape: [`crate::shader_gen::VsUniforms::wide`].
    fn widen(&self, m: &mut Module, clip: Id) -> Id {
        let t = m.types;
        let wide = self.uniform(m, t.vec4, member::WIDE);
        let [scale_x, scale_y, scale_flat, height] = m.components(wide);
        let [x, y] = m.components(clip);
        let flat = is_flat(m, clip);
        let scaled = m.op(Op::FMul, t.f32, &[x, scale_x]);
        let new_x = m.op(Op::Select, t.f32, &[flat, x, scaled]);

        let flat_y = m.op(Op::FMul, t.f32, &[y, scale_flat]);
        let (zero, half, one) = (m.f32(0.0), m.f32(0.5), m.f32(1.0));
        let snaps = m.op(Op::FOrdGreaterThan, t.bool, &[height, zero]);
        let height = m.op(Op::Select, t.f32, &[snaps, height, one]);
        let pixels = m.op(Op::FMul, t.f32, &[flat_y, height]);
        let pixels = m.op(Op::FAdd, t.f32, &[pixels, half]);
        let pixels = m.glsl(Glsl::Floor, t.f32, &[pixels]);
        let snapped = m.op(Op::FDiv, t.f32, &[pixels, height]);
        let flat_y = m.op(Op::Select, t.f32, &[snaps, snapped, flat_y]);
        let scaled = m.op(Op::FMul, t.f32, &[y, scale_y]);
        let new_y = m.op(Op::Select, t.f32, &[flat, flat_y, scaled]);
        let clip = m.with(clip, 0, new_x);
        m.with(clip, 1, new_y)
    }

    /// The rotation of the surface, for fragment lighting.
    pub fn put_quaternion(&self, m: &mut Module, quaternion: Id) {
        if let Some(tangent_out) = self.tangent {
            let [normal, tangent] = basis(m, quaternion);
            m.store(self.normquat, normal);
            m.store(tangent_out, tangent);
        } else {
            m.store(self.normquat, quaternion);
        }
    }
    /// Colour, texture coordinates and view vector.
    pub fn put_attributes(&self, m: &mut Module, values: &Semantics) {
        let t = m.types;
        let colour = construct(m, t.vec4, values, Semantic::COLOR_R);
        let colour = m.glsl(Glsl::FAbs, t.vec4, &[colour]);
        let ones = m.vec4([1.0; 4]);
        let colour = m.glsl(Glsl::FMin, t.vec4, &[colour, ones]);
        m.store(self.colour, colour);
        let coordinates = [Semantic::TEXCOORD0_U, Semantic::TEXCOORD1_U, Semantic::TEXCOORD2_U];
        for (output, first) in self.texcoords.into_iter().zip(coordinates) {
            let value = construct(m, t.vec2, values, first);
            m.store(output, value);
        }
        m.store(self.texcoord0_w, values[Semantic::TEXCOORD0_W.0 as usize]);
        let view = construct(m, t.vec3, values, Semantic::VIEW_X);
        m.store(self.view, view);
    }
}

/// Moves z onto the near and far planes where it is outside of them by no more than rounding.
fn sanitize(m: &mut Module, position: Id) -> Id {
    let t = m.types;
    let (z, w) = (m.component(position, 2), m.component(position, 3));
    let ndc = m.op(Op::FDiv, t.f32, &[z, w]);
    let mut between = |low, high| {
        let (low, high) = (m.f32(low), m.f32(high));
        let above = m.op(Op::FOrdGreaterThan, t.bool, &[ndc, low]);
        let below = m.op(Op::FOrdLessThan, t.bool, &[ndc, high]);
        m.op(Op::LogicalAnd, t.bool, &[above, below])
    };
    let near = between(0.0, 0.000001);
    let far = between(-1.00001, -1.0);
    let zero = m.f32(0.0);
    let new_z = m.op(Op::Select, t.f32, &[near, zero, z]);
    let minus_w = m.op(Op::FNegate, t.f32, &[w]);
    let new_z = m.op(Op::Select, t.f32, &[far, minus_w, new_z]);
    m.with(position, 2, new_z)
}
/// Whether something is drawn without perspective: its w is 1.
fn is_flat(m: &mut Module, clip: Id) -> Id {
    let t = m.types;
    let (w, one, near) = (m.component(clip, 3), m.f32(1.0), m.f32(0.0001));
    let distance = m.op(Op::FSub, t.f32, &[w, one]);
    let distance = m.glsl(Glsl::FAbs, t.f32, &[distance]);
    m.op(Op::FOrdLessThan, t.bool, &[distance, near])
}
/// The rotated z and x axes of a quaternion:
///
/// - normal: `(s(xz + yw), s(yz - xw), 1 - s(xx + yy))`
/// - tangent: `(1 - s(yy + zz), s(xy + zw), s(xz - yw))`
///
/// with `s = 2 / dot(q, q)`, or 0 for the zero quaternion. Every term is a product of two components, so q and -q give
/// the same.
fn basis(m: &mut Module, q: Id) -> [Id; 2] {
    let t = m.types;
    let (zero, one, two) = (m.f32(0.0), m.f32(1.0), m.f32(2.0));
    let length = m.op(Op::Dot, t.f32, &[q, q]);
    let valid = m.op(Op::FOrdGreaterThan, t.bool, &[length, zero]);
    let length = m.op(Op::Select, t.f32, &[valid, length, one]);
    let s = m.op(Op::FDiv, t.f32, &[two, length]);
    let s = m.op(Op::Select, t.f32, &[valid, s, zero]);
    let q = m.components::<4>(q);
    let scaled = [0, 1, 2].map(|n| m.op(Op::FMul, t.f32, &[s, q[n]]));
    let mut product = |a: usize, b: usize| m.op(Op::FMul, t.f32, &[scaled[a], q[b]]);
    let (xx, yy, zz) = (product(0, 0), product(1, 1), product(2, 2));
    let (xy, xz, xw) = (product(0, 1), product(0, 2), product(0, 3));
    let (yz, yw, zw) = (product(1, 2), product(1, 3), product(2, 3));
    let mut add = |a, b| m.op(Op::FAdd, t.f32, &[a, b]);
    let (normal_x, normal_z) = (add(xz, yw), add(xx, yy));
    let (tangent_x, tangent_y) = (add(yy, zz), add(xy, zw));
    let mut sub = |a, b| m.op(Op::FSub, t.f32, &[a, b]);
    let normal = [normal_x, sub(yz, xw), sub(one, normal_z)];
    let tangent = [sub(one, tangent_x), tangent_y, sub(xz, yw)];
    [normal, tangent].map(|axis| m.op(Op::CompositeConstruct, t.vec3, &axis))
}
