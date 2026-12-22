// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-fs-spirv`: what a fragment shader reads and writes.
//!
//! Set 0 has the uniforms at binding 2 and the tables at 3 (lighting and fog), 4 and 5 (procedural texture). Set 1 has the
//! textures, and set 2 the colour attachment at binding 2.

use super::Generator;
use super::module::{Id, Image, Module, PerVertex, Scalar, Ty, V, Var};
use crate::fs_config::FsConfig;
use crate::regs::{DepthBuffering, TextureType};
use crate::shader_gen::{FsUniforms, LightSource, Profile, attribute};
use rspirv::spirv::{BuiltIn, Capability, Dim, StorageClass};
use std::mem::offset_of;

/// What is known of the surface: how it is turned, or its basis.
pub enum Basis<'m> {
    Quaternion(Var<'m>),
    /// Quaternions of the three corners, and the place between them. Those of two corners may have opposite signs, which
    /// is the same rotation but not halfway between them, and here that can still be put right.
    Corners(PerVertex<'m>, Var<'m>),
    /// The rotated normal and tangent: [`attribute::TANGENT`].
    Vectors(Var<'m>, Var<'m>),
}

pub struct Interface<'m> {
    uniforms: Id,
    pub primary_color: Var<'m>,
    pub texcoords: [Var<'m>; 3],
    pub texcoord0_w: Var<'m>,
    pub basis: Basis<'m>,
    pub view: Var<'m>,
    /// `gl_FragCoord`.
    pub position: Var<'m>,
    /// The depth of a draw with W-buffering as the vertex stage gives it: [`attribute::W_DEPTH`].
    pub w_depth: Option<Var<'m>>,
    pub color: Var<'m>,
    /// Not there if the viewport maps the depth.
    pub depth: Option<Var<'m>>,
    pub textures: [Image<'m>; 3],
    /// Only if a unit reads the fragment's own pixel.
    pub own_color: Option<Image<'m>>,
    pub lighting_table: Image<'m>,
    /// Two values an entry: noise, and the maps for colour and alpha.
    pub proctex_maps: Image<'m>,
    pub proctex_colors: Image<'m>,
}

/// Type and place of a member of the uniform block.
#[derive(Clone, Copy)]
pub struct Member {
    ty: Ty,
    /// 0 for a member that is no array.
    len: usize,
    offset: usize,
}
macro_rules! members {
    ($($name:ident: $ty:ident $([$len:literal])? = $field:ident $([$at:literal])?;)*) => {
        /// Members of [`FsUniforms`] that a shader reads, besides the lights.
        pub mod member {
            use super::*;
            $(pub const $name: Member = Member {
                ty: Ty::$ty,
                len: 0 $(+ $len)?,
                offset: offset_of!(FsUniforms, $field) $(+ $at * 4)?,
            };)*
        }
        const MEMBERS: &[Member] = &[$(member::$name),*];
    };
}
members! {
    ALPHATEST_REF: I32 = alphatest_ref;
    DEPTH_SCALE: F32 = depth_scale;
    DEPTH_OFFSET: F32 = depth_offset;
    SCISSOR_X1: I32 = scissor;
    SCISSOR_Y1: I32 = scissor[1];
    SCISSOR_X2: I32 = scissor[2];
    SCISSOR_Y2: I32 = scissor[3];
    FOG_LUT_OFFSET: I32 = fog_lut_offset;
    PROCTEX_NOISE_LUT_OFFSET: I32 = proctex_noise_lut_offset;
    PROCTEX_COLOR_MAP_OFFSET: I32 = proctex_color_map_offset;
    PROCTEX_ALPHA_MAP_OFFSET: I32 = proctex_alpha_map_offset;
    PROCTEX_LUT_OFFSET: I32 = proctex_lut_offset;
    PROCTEX_DIFF_LUT_OFFSET: I32 = proctex_diff_lut_offset;
    PROCTEX_BIAS: F32 = proctex_bias;
    SHADOW_TEXTURE_BIAS: I32 = shadow_texture_bias;
    LIGHTING_LUT_OFFSET: IVEC4[6] = lighting_lut_offset;
    FOG_COLOR: VEC3 = fog_color;
    PROCTEX_NOISE_F: VEC2 = proctex_noise_f;
    PROCTEX_NOISE_A: VEC2 = proctex_noise_a;
    PROCTEX_NOISE_P: VEC2 = proctex_noise_p;
    GLOBAL_AMBIENT: VEC3 = global_ambient;
    CONST_COLOR: VEC4[6] = const_color;
    COMBINER_BUFFER_COLOR: VEC4 = combiner_buffer_color;
    LOD_BIAS: VEC3 = lod_bias;
    BORDER_COLOR: VEC4[3] = border_color;
    TEXTURE_SIZE: VEC4[3] = texture_size;
}
/// Where the lights are, which are no [`Member`].
const LIGHTS: usize = offset_of!(FsUniforms, lights);

/// A member of a light, with its type and offset.
#[derive(Clone, Copy, PartialEq)]
pub enum LightMember {
    Specular0,
    Specular1,
    Diffuse,
    Ambient,
    Position,
    /// Of a directional light, whose position is a direction of length one.
    Distance,
    SpotDirection,
    DistanceBias,
    DistanceScale,
}
const LIGHT_MEMBERS: [(Ty, usize); 9] = [
    (Ty::VEC3, offset_of!(LightSource, specular0)),
    (Ty::VEC3, offset_of!(LightSource, specular1)),
    (Ty::VEC3, offset_of!(LightSource, diffuse)),
    (Ty::VEC3, offset_of!(LightSource, ambient)),
    (Ty::VEC3, offset_of!(LightSource, position)),
    (Ty::F32, offset_of!(LightSource, position) + 12),
    (Ty::VEC3, offset_of!(LightSource, spot_direction)),
    (Ty::F32, offset_of!(LightSource, distance_bias)),
    (Ty::F32, offset_of!(LightSource, distance_scale)),
];

impl<'m> Interface<'m> {
    /// `config` with `profile` applied.
    pub fn new(m: &'m Module, config: &FsConfig, profile: &Profile) -> Self {
        let input = |ty, location| m.interface(StorageClass::Input, ty, location);
        let basis = if profile.shader_barycentric && config.lighting.enable() {
            m.capability(Capability::FragmentBarycentricKHR);
            m.extension("SPV_KHR_fragment_shader_barycentric");
            Basis::Corners(
                m.per_vertex_input(Ty::VEC4, attribute::NORMQUAT),
                m.builtin(StorageClass::Input, Ty::VEC3, BuiltIn::BaryCoordKHR),
            )
        } else if !profile.geometry_shader && !profile.shader_barycentric {
            Basis::Vectors(input(Ty::VEC3, attribute::NORMQUAT), input(Ty::VEC3, attribute::TANGENT))
        } else {
            Basis::Quaternion(input(Ty::VEC4, attribute::NORMQUAT))
        };
        let writes_depth = !config.framebuffer.depth_from_viewport();
        let has_w_depth = writes_depth && config.framebuffer.depthmap_enable() == DepthBuffering::W_BUFFERING;
        let (texel, dim) = match config.texture.texture0_type() {
            TextureType::TEXTURE_CUBE => (Scalar::Float, Dim::DimCube),
            TextureType::SHADOW_2D => (Scalar::Uint, Dim::Dim2D),
            _ => (Scalar::Float, Dim::Dim2D),
        };
        Self {
            uniforms: uniforms(m),
            primary_color: input(Ty::VEC4, attribute::COLOUR),
            texcoords: [attribute::TEXCOORD0, attribute::TEXCOORD1, attribute::TEXCOORD2].map(|n| input(Ty::VEC2, n)),
            texcoord0_w: input(Ty::F32, attribute::TEXCOORD0_W),
            basis,
            view: input(Ty::VEC3, attribute::VIEW),
            position: m.builtin(StorageClass::Input, Ty::VEC4, BuiltIn::FragCoord),
            w_depth: has_w_depth.then(|| input(Ty::F32, attribute::W_DEPTH)),
            color: m.interface(StorageClass::Output, Ty::VEC4, 0),
            depth: writes_depth.then(|| m.builtin(StorageClass::Output, Ty::F32, BuiltIn::FragDepth)),
            textures: [
                m.texture(texel, dim, 1, 0),
                m.texture(Scalar::Float, Dim::Dim2D, 1, 1),
                m.texture(Scalar::Float, Dim::Dim2D, 1, 2),
            ],
            own_color: (config.texture.own_pixel() != 0).then(|| m.input_attachment(2, 2)),
            lighting_table: m.table(0, 3),
            proctex_maps: m.table(0, 4),
            proctex_colors: m.table(0, 5),
        }
    }
}
fn uniforms(m: &Module) -> Id {
    let light = m.uniform_struct(&LIGHT_MEMBERS.map(|(ty, offset)| (m.member_type(ty), offset)));
    let lights = m.uniform_array(light, 8, size_of::<LightSource>());
    let mut members: Vec<_> = MEMBERS
        .iter()
        .map(|member| {
            let ty = m.member_type(member.ty);
            (if member.len == 0 { ty } else { m.uniform_array(ty, member.len, 16) }, member.offset)
        })
        .collect();
    members.push((lights, LIGHTS));
    members.sort_by_key(|&(_, offset)| offset);
    m.uniform_block(0, 2, &members)
}

impl<'m> Generator<'m, '_> {
    pub fn uniform(&self, member: Member) -> V<'m> {
        assert_eq!(member.len, 0);
        self.m.uniform(self.io.uniforms, member.ty, &[index_of(member.offset)])
    }
    pub fn uniform_at(&self, member: Member, index: usize) -> V<'m> {
        assert!(index < member.len);
        self.m.uniform(self.io.uniforms, member.ty, &[index_of(member.offset), index as i32])
    }
    /// The level of detail bias of a texture unit.
    pub fn lod_bias(&self, unit: usize) -> V<'m> {
        self.m.uniform(self.io.uniforms, Ty::F32, &[index_of(member::LOD_BIAS.offset), unit as i32])
    }
    /// Where a lighting table begins in the table with all of them.
    pub fn lighting_lut_offset(&self, table: u32) -> V<'m> {
        let path = [index_of(member::LIGHTING_LUT_OFFSET.offset), table as i32 / 4, table as i32 % 4];
        self.m.uniform(self.io.uniforms, Ty::I32, &path)
    }
    pub fn light(&self, num: u32, member: LightMember) -> V<'m> {
        self.m.uniform(
            self.io.uniforms,
            LIGHT_MEMBERS[member as usize].0,
            &[index_of(LIGHTS), num as i32, member as i32],
        )
    }
}
/// The number of the member at an offset. They are in the order of their offsets.
fn index_of(offset: usize) -> i32 {
    let before = MEMBERS.iter().filter(|member| member.offset < offset).count();
    before as i32 + i32::from(LIGHTS < offset)
}
