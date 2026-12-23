// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `pica-glsl-gen`: fragment shaders.

use super::{SEPARATE_SHADERS, helpers, put};
use crate::fs_config::{Flat, FsConfig, Light, Lut};
use crate::regs::{
    AlphaModifier, BlendEquation, BlendFactor, ColorModifier, CompareFunc, DepthBuffering, FogMode, LightingBumpMode,
    LightingConfig, LightingLutInput, LightingSampler, LogicOp, ProcTexClamp, ProcTexCombiner, ProcTexFilter,
    ProcTexShift, ScissorMode, TevOperation, TevSource, TextureType,
};
use crate::shader_gen::{Profile, attribute};

pub fn generate(config: &FsConfig, custom_normal: bool, profile: &Profile) -> String {
    let mut config = *config;
    config.apply_profile(profile);
    let basis = if profile.shader_barycentric && config.lighting.enable() {
        Basis::Corners
    } else if profile.shader_barycentric || profile.geometry_shader {
        Basis::Quaternion
    } else {
        Basis::Vectors
    };
    let interlock = profile.shader_interlock && config.framebuffer.shadow_rendering();
    let mut writer = Writer { config: &config, custom_normal, interlock, basis, out: SEPARATE_SHADERS.to_owned() };
    writer.interface();
    writer.bindings();
    writer.functions();
    writer.main();
    writer.out
}

/// How the shader gets to know which way the surface lies.
#[derive(Clone, Copy, PartialEq)]
enum Basis {
    /// The quaternion, which a geometry shader has turned to the right side.
    Quaternion,
    /// The quaternions of the three vertices, to be turned and interpolated here.
    Corners,
    /// Normal and tangent: [`attribute::TANGENT`].
    Vectors,
}

struct Writer<'a> {
    /// With the profile applied.
    config: &'a FsConfig,
    custom_normal: bool,
    /// Shadow maps are written under a lock of the fragment's place, instead of by comparing and exchanging.
    interlock: bool,
    basis: Basis,
    out: String,
}

impl Writer<'_> {
    // Declarations.

    fn interface(&mut self) {
        if self.interlock {
            self.out += "#extension GL_ARB_fragment_shader_interlock : enable\n";
        }
        if self.basis == Basis::Corners {
            self.out += "#extension GL_EXT_fragment_shader_barycentric : enable\n";
        }

        let mut input = |variable, location| put!(self.out, "layout(location = {location}) in {variable};\n");
        input("vec4 primary_color", attribute::COLOUR);
        input("vec2 texcoord0", attribute::TEXCOORD0);
        input("vec2 texcoord1", attribute::TEXCOORD1);
        input("vec2 texcoord2", attribute::TEXCOORD2);
        input("float texcoord0_w", attribute::TEXCOORD0_W);
        match self.basis {
            Basis::Quaternion => input("vec4 normquat", attribute::NORMQUAT),
            Basis::Corners => input("pervertexEXT vec4 normquats[]", attribute::NORMQUAT),
            Basis::Vectors => {
                input("vec3 basis_normal", attribute::NORMQUAT);
                input("vec3 basis_tangent", attribute::TANGENT);
            }
        }
        input("vec3 view", attribute::VIEW);
        let framebuffer = &self.config.framebuffer;
        if framebuffer.depthmap_enable() == DepthBuffering::W_BUFFERING && !framebuffer.depth_from_viewport() {
            input("float w_depth", attribute::W_DEPTH);
        }
        self.out += "layout(location = 0) out vec4 color;\n\n";
    }

    fn bindings(&mut self) {
        let config = self.config;
        self.out += helpers::UNIFORMS;
        for (binding, name) in [(3, "lf"), (4, "rg"), (5, "rgba")] {
            put!(self.out, "layout(set = 0, binding = {binding}) uniform samplerBuffer texture_buffer_lut_{name};\n");
        }
        let texture0 = match config.texture.texture0_type() {
            TextureType::SHADOW_2D => "usampler2D tex0",
            TextureType::SHADOW_CUBE => "usampler2D tex0[6]",
            TextureType::TEXTURE_CUBE => "samplerCube tex0",
            _ => "sampler2D tex0",
        };
        for (binding, texture) in [texture0, "sampler2D tex1", "sampler2D tex2"].into_iter().enumerate() {
            put!(self.out, "layout(set = 1, binding = {binding}) uniform {texture};\n");
        }
        if self.blends() != [false; 2] {
            // The colour below, read as a texture.
            self.out += "layout(set = 1, binding = 3) uniform sampler2D tex_color;\n";
        }
        if config.framebuffer.shadow_rendering() {
            self.out += "layout(set = 2, binding = 0, r32ui) uniform uimage2D shadow_buffer;\n";
        }
        if self.custom_normal {
            self.out += "layout(set = 2, binding = 1) uniform sampler2D tex_normal;\n";
        }
        if config.texture.own_pixel() != 0 {
            // The colour attachment of the pass, read where the fragment is.
            self.out += "layout(input_attachment_index = 0, set = 2, binding = 2) uniform subpassInput own_color;\n";
        }
        self.out.push('\n');
    }

    fn functions(&mut self) {
        let config = self.config;
        let texture0 = config.texture.texture0_type();
        self.out += helpers::BASIC;
        if config.framebuffer.shadow_rendering() {
            self.out += helpers::SHADOW_WRITE;
        }
        if matches!(texture0, TextureType::SHADOW_2D | TextureType::SHADOW_CUBE) {
            self.out += helpers::SHADOW_READ;
        }
        if texture0 == TextureType::SHADOW_2D {
            self.out += helpers::SHADOW_2D_TEXEL;
            self.out += "vec4 shadowTexture(vec2 uv, float w) {\n";
            if !config.texture.shadow_texture_orthographic() {
                self.out += "uv /= w;\n";
            }
            self.out += helpers::SHADOW_2D_BODY;
        } else if texture0 == TextureType::SHADOW_CUBE {
            self.out += helpers::SHADOW_CUBE;
        }
        if config.lighting.enable() {
            self.out += helpers::LIGHTING_TABLES;
            if self.basis == Basis::Corners {
                self.out += helpers::OPPOSITE_QUATERNIONS;
            }
        }
        if config.proctex.enable() {
            self.procedural_texture();
        }
        for unit in 0..4 {
            put!(self.out, "vec4 sampleTexUnit{unit}() {{\n");
            self.sample(unit);
            self.out += "}\n";
        }
    }

    // Textures.

    fn sample(&mut self, unit: usize) {
        let config = &self.config.texture;
        let bit = |bits: u32| bits >> unit & 1 != 0;
        let texture_type = if unit == 0 { config.texture0_type() } else { TextureType::TEXTURE_2D };
        if unit == 3 {
            self.out += if self.config.proctex.enable() { "return ProcTex();\n" } else { "return vec4(0.0);\n" };
            return;
        }
        if texture_type == TextureType::DISABLED {
            self.out += "return vec4(0.0);\n";
            return;
        }
        if bit(config.own_pixel()) {
            // The texture is the colour buffer the draw goes into, taken at the fragment's own pixel.
            self.out += "return subpassLoad(own_color);\n";
            return;
        }

        let coord =
            ["texcoord0", "texcoord1", if config.texture2_use_coord1() { "texcoord1" } else { "texcoord2" }][unit];
        for (axis, _) in ["x", "y"].iter().zip(config.border(unit)).filter(|(_, enabled)| *enabled) {
            put!(self.out, "if ({coord}.{axis} < 0 || {coord}.{axis} > 1) {{\nreturn tex_border_color[{unit}];\n}}\n");
        }
        // A texture whose rows go from the top (an ETC1 texture kept in its blocks) has t turned over.
        let from_top = bit(config.rows_from_top());
        match texture_type {
            TextureType::TEXTURE_2D => {
                let mut at = coord;
                if from_top {
                    put!(self.out, "vec2 tc = vec2({coord}.x, 1.0 - {coord}.y);\n");
                    at = "tc";
                }
                if bit(config.single_level()) {
                    put!(self.out, "return textureLod(tex{unit}, {at}, 0.0);\n");
                } else if config.hardware_lod() {
                    put!(self.out, "return texture(tex{unit}, {at}, tex_lod_bias[{unit}]);\n");
                } else {
                    put!(
                        self.out,
                        "return textureLod(tex{unit}, {at}, \
                         getLod({at} * vec2(textureSize(tex{unit}, 0))) + tex_lod_bias[{unit}]);\n"
                    );
                }
            }
            // TODO (wwylele): find the exact LOD formula for projection texture
            TextureType::PROJECTION_2D if from_top => {
                self.out += "return textureProj(tex0, vec3(texcoord0.x, texcoord0_w - texcoord0.y, texcoord0_w));\n";
            }
            TextureType::PROJECTION_2D => self.out += "return textureProj(tex0, vec3(texcoord0, texcoord0_w));\n",
            TextureType::TEXTURE_CUBE => self.out += "return texture(tex0, vec3(texcoord0, texcoord0_w));\n",
            TextureType::SHADOW_2D => self.out += "return shadowTexture(texcoord0, texcoord0_w);\n",
            TextureType::SHADOW_CUBE => self.out += "return shadowTextureCube(texcoord0, texcoord0_w);\n",
            other => {
                log::error!(target: "HW.GPU", "Unhandled texture type {other:?}");
                self.out += "return texture(tex0, texcoord0);\n";
            }
        }
    }

    fn procedural_texture(&mut self) {
        let config = &self.config.proctex;
        let filter = config.lut_filter();
        self.out += helpers::PROCTEX_TABLE;
        if config.noise_enable() {
            self.out += helpers::PROCTEX_NOISE;
        }

        self.out += "vec4 SampleProcTexColor(float lut_coord, int level) {\n";
        put!(self.out, "int lut_width = {} >> level;\n", config.lut_width);
        // Offsets for level 4-7 seem to be hardcoded.
        let [a, b, c, d] = config.lut_offsets;
        put!(self.out, "int lut_offsets[8] = int[]({a}, {b}, {c}, {d}, 0xF0, 0xF8, 0xFC, 0xFE);\n");
        self.out += "int lut_offset = lut_offsets[level];\n";
        // For the color lut, coord=0.0 is lut[offset] and coord=1.0 is lut[offset+width-1].
        self.out += "lut_coord *= float(lut_width - 1);\n";
        self.out += match filter {
            ProcTexFilter::LINEAR | ProcTexFilter::LINEAR_MIPMAP_NEAREST | ProcTexFilter::LINEAR_MIPMAP_LINEAR => {
                "int lut_index_i = int(lut_coord) + lut_offset;
float lut_index_f = fract(lut_coord);
return texelFetch(texture_buffer_lut_rgba, lut_index_i + proctex_lut_offset) + \
lut_index_f * texelFetch(texture_buffer_lut_rgba, lut_index_i + proctex_diff_lut_offset);
"
            }
            ProcTexFilter::NEAREST | ProcTexFilter::NEAREST_MIPMAP_NEAREST | ProcTexFilter::NEAREST_MIPMAP_LINEAR => {
                "lut_coord += float(lut_offset);
return texelFetch(texture_buffer_lut_rgba, int(round(lut_coord)) + proctex_lut_offset);
"
            }
            _ => "return vec4(0.0);\n",
        };
        self.out += "}\nvec4 ProcTex() {\n";

        let coord = match config.coord() {
            coord @ 0..3 => coord,
            _ => {
                log::error!(target: "Render", "Unexpected proctex.coord >= 3");
                0
            }
        };
        put!(self.out, "vec2 uv = abs(texcoord{coord});\n");
        // This LOD formula is the same as the LOD upper limit defined in OpenGL.
        // f(x, y) <= m_u + m_v + m_w
        // (See OpenGL 4.6 spec, 8.14.1 - Scale Factor and Level-of-Detail)
        // Note: this is different from the one normal 2D textures use.
        self.out += "vec2 duv = max(abs(dFdx(uv)), abs(dFdy(uv)));\n";
        // Unlike normal texture, the bias is inside the log2.
        put!(
            self.out,
            "float lod = log2(abs(float({}) * proctex_bias) * (duv.x + duv.y));\n\
             if (proctex_bias == 0.0) lod = 0.0;\n\
             lod = clamp(lod, {:?}, {:?});\n",
            config.lut_width,
            f32::from(config.lod_min),
            f32::from(config.lod_max).min(7.0)
        );

        // Get shift offset before noise generation.
        put!(self.out, "float u_shift = {};\n", proctex_shift("uv.y", config.u_shift(), config.u_clamp()));
        put!(self.out, "float v_shift = {};\n", proctex_shift("uv.x", config.v_shift(), config.v_clamp()));
        if config.noise_enable() {
            self.out += "uv += proctex_noise_a * ProcTexNoiseCoef(uv);\nuv = abs(uv);\n";
        }
        self.out += "float u = uv.x + u_shift;\nfloat v = uv.y + v_shift;\n";
        put!(self.out, "u = {};\n", proctex_clamp("u", config.u_clamp()));
        put!(self.out, "v = {};\n", proctex_clamp("v", config.v_clamp()));

        let mapped = |combiner, table| format!("ProcTexLookupLUT(proctex_{table}_map_offset, {})", combined(combiner));
        put!(self.out, "float lut_coord = {};\n", mapped(config.color_combiner(), "color"));
        self.out += match filter {
            ProcTexFilter::NEAREST_MIPMAP_NEAREST | ProcTexFilter::LINEAR_MIPMAP_NEAREST => {
                "vec4 final_color = SampleProcTexColor(lut_coord, int(round(lod)));\n"
            }
            ProcTexFilter::NEAREST_MIPMAP_LINEAR | ProcTexFilter::LINEAR_MIPMAP_LINEAR => {
                "int lod_i = int(lod);
float lod_f = fract(lod);
vec4 final_color = mix(SampleProcTexColor(lut_coord, lod_i), \
SampleProcTexColor(lut_coord, min(lod_i + 1, 7)), lod_f);
"
            }
            _ => "vec4 final_color = SampleProcTexColor(lut_coord, 0);\n",
        };
        if config.separate_alpha() {
            // Note: in separate alpha mode, the alpha channel skips the color LUT look up stage. It uses the output of
            // CombineAndMap directly instead.
            put!(self.out, "float final_alpha = {};\n", mapped(config.alpha_combiner(), "alpha"));
            self.out += "return vec4(final_color.xyz, final_alpha);\n}\n";
        } else {
            self.out += "return final_color;\n}\n";
        }
    }

    // The main function.

    fn main(&mut self) {
        let (framebuffer, texture) = (&self.config.framebuffer, &self.config.texture);
        // We round the interpolated primary color to the nearest 1/255th.
        // This maintains the PICA's 8 bits of precision.
        self.out += "
void main() {
vec4 rounded_primary_color = byteround(primary_color);
vec4 primary_fragment_color = vec4(0.0);
vec4 secondary_fragment_color = vec4(0.0);
";
        // Do not do any sort of processing if it's obvious we're not going to pass the alpha test.
        if framebuffer.alpha_test_func() == CompareFunc::NEVER {
            self.out += "discard;\n}\n";
            return;
        }
        self.scissor();
        self.depth();
        let write_depth = if framebuffer.depth_from_viewport() { "" } else { "gl_FragDepth = depth;\n" };
        if framebuffer.color_unused() {
            // Nobody reads the colour: where the fragment is and how deep is all that is left.
            self.out += write_depth;
            self.out += "}\n";
            return;
        }

        self.lighting();
        self.out += "vec4 combiner_buffer = vec4(0.0);
vec4 next_combiner_buffer = tev_combiner_buffer_color;
vec4 combiner_output = vec4(0.0);
vec3 color_results_1 = vec3(0.0);
vec3 color_results_2 = vec3(0.0);
vec3 color_results_3 = vec3(0.0);
float alpha_results_1 = 0.0;
float alpha_results_2 = 0.0;
float alpha_results_3 = 0.0;
";
        for index in 0..6 {
            self.stage(index);
        }
        put!(self.out, "if ({}) discard;\n", alpha_test_fails(framebuffer.alpha_test_func()));

        match texture.fog_mode() {
            FogMode::FOG => self.fog(),
            FogMode::GAS => {
                // TODO: Implement me
                log::error!(target: "Render", "Unimplemented gas mode");
                // Replace the output color with a transparent pixel, (just discarding the pixel causes graphical
                // issues in some MH games).
                self.out += "color = vec4(0.0);\n}\n";
                return;
            }
            _ => {}
        }

        if framebuffer.shadow_rendering() {
            self.out += helpers::SHADOW_START;
            self.out += if self.interlock { helpers::SHADOW_INTERLOCKED } else { helpers::SHADOW_EXCHANGED };
        } else {
            self.out += write_depth;
            // Round the final fragment color to maintain the PICA's 8 bits of precision.
            self.out += "combiner_output = byteround(combiner_output);\n";
            self.blending();
            self.out += "color = combiner_output;\n";
        }

        match framebuffer.logic_op() {
            LogicOp::CLEAR => self.out += "color = vec4(0);\n",
            LogicOp::SET => self.out += "color = vec4(1);\n",
            // `COPY_INVERTED` needs the format of the framebuffer and is not done. With `NO_OP` the colour has to go,
            // but not necessarily the depth. A fragment shader alone cannot do that, so the mask of the colour does.
            LogicOp::COPY | LogicOp::COPY_INVERTED | LogicOp::NO_OP => {}
            other => log::error!(target: "HW.GPU", "Unhandled logic_op {other:?}"),
        }
        self.out += "}\n";
    }

    fn scissor(&mut self) {
        let mode = self.config.framebuffer.scissor_test_mode();
        if mode == ScissorMode::DISABLED {
            return;
        }
        // Negate the condition if we have to keep only the pixels inside the scissor box.
        let not = if mode == ScissorMode::INCLUDE { "!" } else { "" };
        put!(
            self.out,
            "if ({not}(gl_FragCoord.x >= float(scissor_x1) && gl_FragCoord.y >= float(scissor_y1) && \
             gl_FragCoord.x < float(scissor_x2) && gl_FragCoord.y < float(scissor_y2))) discard;\n"
        );
    }

    fn depth(&mut self) {
        let framebuffer = &self.config.framebuffer;
        self.out += if framebuffer.depth_from_viewport() {
            // The viewport depth range already applied the PICA depth mapping.
            "float depth = gl_FragCoord.z;\n"
        } else if framebuffer.depthmap_enable() == DepthBuffering::W_BUFFERING {
            // With W-buffering the depth is (z / w * scale + offset) * w = z * scale + offset * w, linear in the clip
            // coordinates: the vertex stage works it out at the vertices and it comes here interpolated with
            // perspective, which is the same number without a division for every fragment.
            "float depth = w_depth;\n"
        } else {
            // The PICA depth range is [-1, 0]. The vertex shader puts out the negated Z value, otherwise unmodified,
            // so all there is to do before the depth mapping of the PICA is to negate it again.
            "float z_over_w = -gl_FragCoord.z;\nfloat depth = z_over_w * depth_scale + depth_offset;\n"
        };
    }

    fn fog(&mut self) {
        // Get index into fog LUT.
        self.out += if self.config.texture.fog_flip() {
            "float fog_index = (1.0 - float(depth)) * 128.0;\n"
        } else {
            "float fog_index = depth * 128.0;\n"
        };
        // Generate clamped fog factor from LUT for given fog index, and blend the fog.
        self.out += "float fog_i = clamp(floor(fog_index), 0.0, 127.0);
float fog_f = fog_index - fog_i;
vec2 fog_lut_entry = texelFetch(texture_buffer_lut_lf, int(fog_i) + fog_lut_offset).rg;
float fog_factor = fog_lut_entry.r + fog_lut_entry.g * fog_f;
fog_factor = clamp(fog_factor, 0.0, 1.0);
combiner_output.rgb = mix(fog_color.rgb, combiner_output.rgb, fog_factor);
";
    }

    /// Whether the shader does the blending of colour and alpha: only minimum and maximum, see
    /// [`crate::fs_config::FramebufferFsConfig::NO_BLEND_EMULATION`].
    fn blends(&self) -> [bool; 2] {
        let framebuffer = &self.config.framebuffer;
        [framebuffer.rgb_blend, framebuffer.alpha_blend]
            .map(|[equation, ..]| matches!(BlendEquation(equation), BlendEquation::MIN | BlendEquation::MAX))
    }
    fn blending(&mut self) {
        let blends = self.blends();
        if blends == [false; 2] {
            return;
        }
        self.out += "vec4 source_color = combiner_output;\n";
        self.out += "vec4 dest_color = texelFetch(tex_color, ivec2(gl_FragCoord.xy), 0);\n";
        let framebuffer = &self.config.framebuffer;
        let parts = [("rgb", framebuffer.rgb_blend), ("a", framebuffer.alpha_blend)];
        for ((part, [equation, source, dest]), _) in parts.into_iter().zip(blends).filter(|(_, enabled)| *enabled) {
            let function = if BlendEquation(equation) == BlendEquation::MIN { "min" } else { "max" };
            let [source, dest] = [source, dest].map(|factor| blend_factor(BlendFactor(factor)));
            put!(
                self.out,
                "combiner_output.{part} = \
                 {function}(source_color.{part} * ({source}).{part}, dest_color.{part} * ({dest}).{part});\n"
            );
        }
    }

    // Texture combiners.

    fn stage(&mut self, index: usize) {
        let config = &self.config.texture;
        let stage = config.stage(index);
        let does_nothing = stage.color_op() == TevOperation::REPLACE
            && stage.alpha_op() == TevOperation::REPLACE
            && stage.color_source1() == TevSource::PREVIOUS
            && stage.alpha_source1() == TevSource::PREVIOUS
            && stage.color_modifier1() == ColorModifier::SOURCE_COLOR
            && stage.alpha_modifier1() == AlphaModifier::SOURCE_ALPHA
            && stage.color_multiplier() == 1
            && stage.alpha_multiplier() == 1;
        if !does_nothing {
            // The first stage has no previous one, and takes its third source instead.
            let source = |source, third| {
                source_text(if index == 0 && source == TevSource::PREVIOUS { third } else { source }, index)
            };
            for (n, modifier, from) in [
                (1, stage.color_modifier1(), stage.color_source1()),
                (2, stage.color_modifier2(), stage.color_source2()),
                (3, stage.color_modifier3(), stage.color_source3()),
            ] {
                let value = modified_color(modifier, &source(from, stage.color_source3()));
                put!(self.out, "color_results_{n} = {value};\n");
            }
            // Round the output of each TEV stage to maintain the PICA's 8 bits of precision.
            put!(
                self.out,
                "vec3 color_output_{index} = byteround(clamp({}, vec3(0.0), vec3(1.0)));\n",
                color_combiner(stage.color_op())
            );

            if stage.color_op() == TevOperation::DOT3_RGBA {
                // The result of this operation is also placed to the alpha component.
                put!(self.out, "float alpha_output_{index} = color_output_{index}[0];\n");
            } else {
                for (n, modifier, from) in [
                    (1, stage.alpha_modifier1(), stage.alpha_source1()),
                    (2, stage.alpha_modifier2(), stage.alpha_source2()),
                    (3, stage.alpha_modifier3(), stage.alpha_source3()),
                ] {
                    let value = modified_alpha(modifier, &source(from, stage.alpha_source3()));
                    put!(self.out, "alpha_results_{n} = {value};\n");
                }
                put!(
                    self.out,
                    "float alpha_output_{index} = byteround(clamp({}, 0.0, 1.0));\n",
                    alpha_combiner(stage.alpha_op())
                );
            }
            put!(
                self.out,
                "combiner_output = vec4(clamp(color_output_{index} * {}.0, vec3(0.0), vec3(1.0)), \
                 clamp(alpha_output_{index} * {}.0, 0.0, 1.0));\n",
                stage.color_multiplier(),
                stage.alpha_multiplier()
            );
        }

        self.out += "combiner_buffer = next_combiner_buffer;\n";
        if config.stage_updates_color(index) {
            self.out += "next_combiner_buffer.rgb = combiner_output.rgb;\n";
        }
        if config.stage_updates_alpha(index) {
            self.out += "next_combiner_buffer.a = combiner_output.a;\n";
        }
    }

    // Lighting.

    fn lighting(&mut self) {
        let config = &self.config.lighting;
        if !config.enable() {
            return;
        }
        self.out += "vec4 diffuse_sum = vec4(0.0, 0.0, 0.0, 1.0);
vec4 specular_sum = vec4(0.0, 0.0, 0.0, 1.0);
vec3 light_vector = vec3(0.0);
float light_distance = 0.0;
vec3 refl_value = vec3(0.0);
vec3 spot_dir = vec3(0.0);
vec3 half_vector = vec3(0.0);
float dot_product = 0.0;
float clamp_highlights = 1.0;
float geo_factor = 1.0;
";
        self.surface();
        self.turn_surface();

        if config.enable_shadow() {
            let not = if config.shadow_invert() { "vec4(1.0) - " } else { "" };
            put!(self.out, "vec4 shadow = {not}sampleTexUnit{}();\n", config.shadow_selector());
        } else {
            self.out += "vec4 shadow = vec4(1.0);\n";
        }
        for slot in 0..config.src_num() as usize {
            self.light(slot);
        }

        // Apply shadow attenuation to alpha components if enabled.
        if config.shadow_alpha() {
            if config.enable_primary_alpha() {
                self.out += "diffuse_sum.a *= shadow.a;\n";
            }
            if config.enable_secondary_alpha() {
                self.out += "specular_sum.a *= shadow.a;\n";
            }
        }
        self.out += "diffuse_sum.rgb += lighting_global_ambient;
primary_fragment_color = clamp(diffuse_sum, vec4(0.0), vec4(1.0));
secondary_fragment_color = clamp(specular_sum, vec4(0.0), vec4(1.0));
";
    }

    /// Normal and tangent on the surface, with the bump map in them. A map changes one of them, and the other stays a
    /// unit vector.
    fn surface(&mut self) {
        const FLAT_NORMAL: &str = "vec3 surface_normal = vec3(0.0, 0.0, 1.0);\n";
        const FLAT_TANGENT: &str = "vec3 surface_tangent = vec3(1.0, 0.0, 0.0);\n";
        let config = &self.config.lighting;
        let selector = config.bump_selector();
        if self.custom_normal {
            self.out += "vec3 surface_normal = 2.0 * (texture(tex_normal, texcoord0)).rgb - 1.0;\n";
            self.out += FLAT_TANGENT;
            return;
        }
        match config.bump_mode() {
            LightingBumpMode::NORMAL_MAP => {
                put!(self.out, "vec3 surface_normal = 2.0 * (sampleTexUnit{selector}()).rgb - 1.0;\n");
                // Recompute Z-component of perturbation if 'renorm' is enabled, this provides a higher precision
                // result.
                if config.bump_renorm() {
                    self.out += "surface_normal.z = sqrt(max((1.0 - (surface_normal.x*surface_normal.x + \
                                 surface_normal.y*surface_normal.y)), 0.0));\n";
                }
                self.out += FLAT_TANGENT;
            }
            LightingBumpMode::TANGENT_MAP => {
                // Mathematically, recomputing Z-component of the tangent vector won't affect the relevant computation
                // below, which is also confirmed on 3DS. So we don't bother recomputing here even if 'renorm' is
                // enabled.
                put!(self.out, "vec3 surface_tangent = 2.0 * (sampleTexUnit{selector}()).rgb - 1.0;\n");
                self.out += FLAT_NORMAL;
            }
            _ => {
                self.out += FLAT_NORMAL;
                self.out += FLAT_TANGENT;
            }
        }
    }
    /// From the surface to eye space.
    fn turn_surface(&mut self) {
        let mode = self.config.lighting.bump_mode();
        let has_normal_map = self.custom_normal || mode == LightingBumpMode::NORMAL_MAP;
        if self.basis == Basis::Vectors {
            self.out += "vec3 base_normal = normalize(basis_normal);\n";
            if !has_normal_map && mode != LightingBumpMode::TANGENT_MAP {
                self.out += "vec3 normal = base_normal;\nvec3 tangent = normalize(basis_tangent);\n";
                return;
            }
            self.out += "vec3 ortho_tangent = basis_tangent - base_normal * dot(basis_tangent, base_normal);
float ot_len_sq = dot(ortho_tangent, ortho_tangent);
vec3 base_tangent = ot_len_sq > 0.0 ? ortho_tangent * inversesqrt(ot_len_sq) : normalize(basis_tangent);
vec3 base_bitangent = cross(base_normal, base_tangent);
";
            self.out += if has_normal_map {
                "vec3 normal = surface_normal.x * base_tangent + surface_normal.y * base_bitangent + \
surface_normal.z * base_normal;
vec3 tangent = base_tangent;
"
            } else {
                "vec3 normal = base_normal;
vec3 tangent = surface_tangent.x * base_tangent + surface_tangent.y * base_bitangent + \
surface_tangent.z * base_normal;
"
            };
            return;
        }
        if self.basis == Basis::Corners {
            // Quaternion correction, which else a geometry shader does.
            self.out += "vec4 normquat_0 = normquats[0];
vec4 normquat_1 = mix(normquats[1], -normquats[1], bvec4(AreQuaternionsOpposite(normquats[0], normquats[1])));
vec4 normquat_2 = mix(normquats[2], -normquats[2], bvec4(AreQuaternionsOpposite(normquats[0], normquats[2])));
vec4 normquat = gl_BaryCoordEXT.x * normquat_0 + gl_BaryCoordEXT.y * normquat_1 + gl_BaryCoordEXT.z * normquat_2;
";
        }
        self.out += "vec4 normalized_normquat = normalize(normquat);
vec3 normal = quaternion_rotate(normalized_normquat, surface_normal);
vec3 tangent = quaternion_rotate(normalized_normquat, surface_tangent);
";
    }

    fn light(&mut self, slot: usize) {
        let config = &self.config.lighting;
        let light = config.light(slot);
        let source = format!("light_src[{}]", light.num());
        if light.directional() {
            // The direction to a directional light and its distance are the same for every fragment, and come worked
            // out.
            put!(self.out, "light_vector = {source}.position;\nlight_distance = {source}.position_length;\n");
        } else {
            put!(self.out, "light_vector = {source}.position + view;\n");
            self.out += "light_distance = length(light_vector);\nlight_vector = normalize(light_vector);\n";
        }
        put!(self.out, "spot_dir = {source}.spot_direction;\n");
        self.out += "half_vector = normalize(view) + light_vector;\n";
        // Compute dot product of light_vector and normal, adjust if lighting is one-sided or two-sided.
        self.out += if light.two_sided_diffuse() {
            "dot_product = abs(dot(light_vector, normal));\n"
        } else {
            "dot_product = max(dot(light_vector, normal), 0.0);\n"
        };
        // If enabled, clamp specular component if lighting result is zero.
        if config.clamp_highlights() {
            self.out += "clamp_highlights = sign(dot_product);\n";
        }

        // A term whose colour is black adds nothing: it is left out, with what only feeds it.
        let speculars = [!light.specular_0_zero(), !light.specular_1_zero()];
        let (diffuse, ambient) = (!light.diffuse_zero(), !light.ambient_zero());
        let adds_something = speculars != [false; 2] || diffuse || ambient;

        let mut spot = "1.0".to_owned();
        if adds_something
            && light.spot_atten_enable()
            && config.config().supports(LightingSampler::SPOTLIGHT_ATTENUATION)
        {
            let scale = config.lut(Lut::Sp).scale();
            spot = if light.spot_one() {
                format!("{scale:?}")
            } else {
                let table = LightingSampler::spotlight_attenuation(light.num());
                format!("({scale:?} * {})", self.lookup(Lut::Sp, table, light))
            };
        }
        let mut distance = "1.0".to_owned();
        if adds_something && light.dist_atten_enable() {
            distance = format!(
                "LookupLightingLUTUnsigned({}, clamp({source}.dist_atten_scale * light_distance + \
                 {source}.dist_atten_bias, 0.0, 1.0))",
                LightingSampler::distance_attenuation(light.num()).0
            );
        }

        let geometric = [light.geometric_factor_0(), light.geometric_factor_1()];
        if geometric[0] && speculars[0] || geometric[1] && speculars[1] {
            self.out += "geo_factor = dot(half_vector, half_vector);
geo_factor = geo_factor == 0.0 ? 0.0 : min(dot_product / geo_factor, 1.0);
";
        }
        // The value of a table if it is on, the configuration has it, and something takes it.
        let table = |used: bool, lut: Lut| (used && config.uses(lut)).then(|| self.table(lut, light));
        let distributions = [table(speculars[0], Lut::D0), table(speculars[1], Lut::D1)]
            .map(|value| value.unwrap_or_else(|| "1.0".to_owned()));
        // Green and blue of the reflection are the red one where they are not looked up.
        let reflections = [(Lut::Rr, "r", "1.0"), (Lut::Rg, "g", "refl_value.r"), (Lut::Rb, "b", "refl_value.r")]
            .map(|(lut, channel, other)| (channel, table(speculars[1], lut).unwrap_or_else(|| other.to_owned())));
        // Note: only the last entry in the light slots applies the Fresnel factor.
        let fresnel = table(slot + 1 == config.src_num() as usize, Lut::Fr);

        for (channel, value) in reflections {
            put!(self.out, "refl_value.{channel} = {value};\n");
        }
        if let Some(fresnel) = fresnel {
            if config.enable_primary_alpha() {
                put!(self.out, "diffuse_sum.a = {fresnel};\n");
            }
            if config.enable_secondary_alpha() {
                put!(self.out, "specular_sum.a = {fresnel};\n");
            }
        }

        let shadow = |used: bool| if used && light.shadow_enable() { " * shadow.rgb" } else { "" };
        // The attenuations are scalars: multiplied with each other first, they scale the colour once.
        let diffuse = diffuse.then(|| {
            let shadow = shadow(config.shadow_primary());
            format!("({source}.diffuse * dot_product{shadow})")
        });
        let ambient = ambient.then(|| format!("{source}.ambient"));
        if let Some(term) = sum(diffuse, ambient) {
            put!(self.out, "diffuse_sum.rgb += {term} * ({distance} * {spot});\n");
        }

        let [d0, d1] = distributions;
        let scaled = |n: usize, term: String| {
            speculars[n].then(|| if geometric[n] { format!("({term} * geo_factor)") } else { term })
        };
        let specular_0 = scaled(0, format!("({d0} * {source}.specular_0)"));
        let specular_1 = scaled(1, format!("({d1} * refl_value * {source}.specular_1)"));
        if let Some(term) = sum(specular_0, specular_1) {
            let shadow = shadow(config.shadow_secondary());
            put!(self.out, "specular_sum.rgb += {term} * (clamp_highlights * {distance} * {spot}){shadow};\n");
        }
    }

    /// A shared table's value times its scale. A table that holds 0 or 1 everywhere is that value, with no lookup.
    fn table(&self, lut: Lut, light: Light) -> String {
        let table = self.config.lighting.lut(lut);
        let scale = table.scale();
        match table.flat() {
            Some(Flat::Zero) => "0.0".to_owned(),
            Some(Flat::One) => format!("{scale:?}"),
            None => format!("({scale:?} * {})", self.lookup(lut, lut.sampler(), light)),
        }
    }
    fn lookup(&self, lut: Lut, sampler: LightingSampler, light: Light) -> String {
        let config = &self.config.lighting;
        let table = config.lut(lut);
        let input = match table.input() {
            LightingLutInput::NH => "dot(normal, normalize(half_vector))",
            LightingLutInput::VH => "dot(normalize(view), normalize(half_vector))",
            LightingLutInput::NV => "dot(normal, normalize(view))",
            LightingLutInput::LN => "dot(light_vector, normal)",
            LightingLutInput::SP => "dot(light_vector, spot_dir)",
            // CP input is only available with configuration 7.
            LightingLutInput::CP if config.config() == LightingConfig::CONFIG7 => {
                // Note: even if the normal vector is modified by normal map, which is not the normal of the tangent
                // plane anymore, the half angle vector is still projected using the modified normal vector. Note: the
                // half angle vector projection is confirmed not normalized before the dot product. The result is in
                // fact not cos(phi) as the name suggested.
                "dot(normalize(half_vector) - normal * dot(normal, normalize(half_vector)), tangent)"
            }
            LightingLutInput::CP => "0.0",
            other => {
                log::error!(target: "HW.GPU", "Unknown lighting LUT input {other:?}");
                "0.0"
            }
        };
        let sampler = sampler.0;
        if !table.abs_input() {
            // LUT index is in the range of (-1.0, 1.0).
            return format!("LookupLightingLUTSigned({sampler}, {input})");
        }
        // LUT index is in the range of (0.0, 1.0). As in the C++, this goes by the light in the slot with the number
        // of the light, not by the light itself.
        if config.light(light.num() as usize).two_sided_diffuse() {
            format!("LookupLightingLUTUnsigned({sampler}, abs({input}))")
        } else {
            format!("LookupLightingLUTUnsigned({sampler}, max({input}, 0.0))")
        }
    }
}

/// Of two terms that may be left out.
fn sum(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("({a} + {b})")),
        (a, b) => a.or(b),
    }
}

/// What the alpha test drops. The function says what is kept.
fn alpha_test_fails(func: CompareFunc) -> String {
    let operator = match func {
        CompareFunc::ALWAYS => return "false".to_owned(),
        CompareFunc::EQUAL => "!=",
        CompareFunc::NOT_EQUAL => "==",
        CompareFunc::LESS_THAN => ">=",
        CompareFunc::LESS_THAN_OR_EQUAL => ">",
        CompareFunc::GREATER_THAN => "<=",
        // `GREATER_THAN_OR_EQUAL`. `NEVER` does not come here, and the field has no other values.
        _ => "<",
    };
    format!("int(combiner_output.a * 255.0) {operator} alphatest_ref")
}

fn blend_factor(factor: BlendFactor) -> &'static str {
    match factor {
        BlendFactor::ZERO => "vec4(0.f)",
        BlendFactor::ONE => "vec4(1.f)",
        BlendFactor::SOURCE_COLOR => "source_color",
        BlendFactor::ONE_MINUS_SOURCE_COLOR => "vec4(1.f) - source_color",
        BlendFactor::DEST_COLOR => "dest_color",
        BlendFactor::ONE_MINUS_DEST_COLOR => "vec4(1.f) - dest_color",
        BlendFactor::SOURCE_ALPHA => "source_color.aaaa",
        BlendFactor::ONE_MINUS_SOURCE_ALPHA => "vec4(1.f) - source_color.aaaa",
        BlendFactor::DEST_ALPHA => "dest_color.aaaa",
        BlendFactor::ONE_MINUS_DEST_ALPHA => "vec4(1.f) - dest_color.aaaa",
        BlendFactor::CONSTANT_COLOR => "blend_color",
        BlendFactor::ONE_MINUS_CONSTANT_COLOR => "vec4(1.f) - blend_color",
        BlendFactor::CONSTANT_ALPHA => "blend_color.aaaa",
        BlendFactor::ONE_MINUS_CONSTANT_ALPHA => "vec4(1.f) - blend_color.aaaa",
        other => {
            log::error!(target: "Render", "Unknown blend factor {other:?}");
            "vec4(1.f)"
        }
    }
}

fn source_text(source: TevSource, stage: usize) -> String {
    match source {
        TevSource::PRIMARY_COLOR => "rounded_primary_color",
        TevSource::PRIMARY_FRAGMENT_COLOR => "primary_fragment_color",
        TevSource::SECONDARY_FRAGMENT_COLOR => "secondary_fragment_color",
        TevSource::TEXTURE0 => "sampleTexUnit0()",
        TevSource::TEXTURE1 => "sampleTexUnit1()",
        TevSource::TEXTURE2 => "sampleTexUnit2()",
        TevSource::TEXTURE3 => "sampleTexUnit3()",
        TevSource::PREVIOUS_BUFFER => "combiner_buffer",
        TevSource::CONSTANT => return format!("const_color[{stage}]"),
        TevSource::PREVIOUS => "combiner_output",
        other => {
            log::error!(target: "Render", "Unknown source op {other:?}");
            "vec4(0.0)"
        }
    }
    .to_owned()
}
fn modified_color(modifier: ColorModifier, source: &str) -> String {
    let component = match modifier {
        ColorModifier::SOURCE_COLOR | ColorModifier::ONE_MINUS_SOURCE_COLOR => "rgb",
        ColorModifier::SOURCE_ALPHA | ColorModifier::ONE_MINUS_SOURCE_ALPHA => "aaa",
        ColorModifier::SOURCE_RED | ColorModifier::ONE_MINUS_SOURCE_RED => "rrr",
        ColorModifier::SOURCE_GREEN | ColorModifier::ONE_MINUS_SOURCE_GREEN => "ggg",
        ColorModifier::SOURCE_BLUE | ColorModifier::ONE_MINUS_SOURCE_BLUE => "bbb",
        other => {
            log::error!(target: "Render", "Unknown color modifier op {other:?}");
            return "vec3(0.0)".to_owned();
        }
    };
    // The lowest bit says "one minus".
    let one_minus = if modifier.0 & 1 != 0 { "vec3(1.0) - " } else { "" };
    format!("{one_minus}{source}.{component}")
}
fn modified_alpha(modifier: AlphaModifier, source: &str) -> String {
    // The lowest bit says "one minus". The field has no other values.
    let component = ["a", "r", "g", "b"][modifier.0 as usize >> 1 & 3];
    let one_minus = if modifier.0 & 1 != 0 { "1.0 - " } else { "" };
    format!("{one_minus}{source}.{component}")
}
fn color_combiner(op: TevOperation) -> &'static str {
    match op {
        TevOperation::REPLACE => "color_results_1",
        TevOperation::MODULATE => "color_results_1 * color_results_2",
        TevOperation::ADD => "color_results_1 + color_results_2",
        TevOperation::ADD_SIGNED => "color_results_1 + color_results_2 - vec3(0.5)",
        TevOperation::LERP => "mix(color_results_2, color_results_1, color_results_3)",
        TevOperation::SUBTRACT => "color_results_1 - color_results_2",
        TevOperation::MULTIPLY_THEN_ADD => "fma(color_results_1, color_results_2, color_results_3)",
        TevOperation::ADD_THEN_MULTIPLY => "min(color_results_1 + color_results_2, vec3(1.0)) * color_results_3",
        TevOperation::DOT3_RGB | TevOperation::DOT3_RGBA => {
            "vec3(dot(color_results_1 - vec3(0.5), color_results_2 - vec3(0.5)) * 4.0)"
        }
        other => {
            log::error!(target: "Render", "Unknown color combiner operation: {other:?}");
            "vec3(0.0)"
        }
    }
}
fn alpha_combiner(op: TevOperation) -> &'static str {
    match op {
        TevOperation::REPLACE => "alpha_results_1",
        TevOperation::MODULATE => "alpha_results_1 * alpha_results_2",
        TevOperation::ADD => "alpha_results_1 + alpha_results_2",
        TevOperation::ADD_SIGNED => "alpha_results_1 + alpha_results_2 - 0.5",
        TevOperation::LERP => "mix(alpha_results_2, alpha_results_1, alpha_results_3)",
        TevOperation::SUBTRACT => "alpha_results_1 - alpha_results_2",
        TevOperation::MULTIPLY_THEN_ADD => "fma(alpha_results_1, alpha_results_2, alpha_results_3)",
        TevOperation::ADD_THEN_MULTIPLY => "min(alpha_results_1 + alpha_results_2, 1.0) * alpha_results_3",
        other => {
            log::error!(target: "Render", "Unknown alpha combiner operation: {other:?}");
            "0.0"
        }
    }
}

fn proctex_shift(v: &str, mode: ProcTexShift, clamp: ProcTexClamp) -> String {
    let offset = if clamp == ProcTexClamp::MIRRORED_REPEAT { "1.0" } else { "0.5" };
    match mode {
        ProcTexShift::NONE => "0.0".to_owned(),
        ProcTexShift::ODD => format!("{offset} * float((int({v}) / 2) % 2)"),
        ProcTexShift::EVEN => format!("{offset} * float(((int({v}) + 1) / 2) % 2)"),
        other => {
            log::error!(target: "HW.GPU", "Unknown shift mode {other:?}");
            "0.0".to_owned()
        }
    }
}
fn proctex_clamp(v: &str, mode: ProcTexClamp) -> String {
    match mode {
        ProcTexClamp::TO_ZERO => format!("{v} > 1.0 ? 0 : {v}"),
        ProcTexClamp::TO_EDGE => format!("min({v}, 1.0)"),
        ProcTexClamp::SYMMETRICAL_REPEAT => format!("fract({v})"),
        ProcTexClamp::MIRRORED_REPEAT => format!("int({v}) % 2 == 0 ? fract({v}) : 1.0 - fract({v})"),
        ProcTexClamp::PULSE => format!("{v} > 0.5 ? 1.0 : 0.0"),
        other => {
            log::error!(target: "HW.GPU", "Unknown clamp mode {other:?}");
            format!("min({v}, 1.0)")
        }
    }
}
fn combined(combiner: ProcTexCombiner) -> &'static str {
    match combiner {
        ProcTexCombiner::U => "u",
        ProcTexCombiner::U2 => "(u * u)",
        ProcTexCombiner::V => "v",
        ProcTexCombiner::V2 => "(v * v)",
        ProcTexCombiner::ADD => "((u + v) * 0.5)",
        ProcTexCombiner::ADD2 => "((u * u + v * v) * 0.5)",
        ProcTexCombiner::SQRT_ADD2 => "min(sqrt(u * u + v * v), 1.0)",
        ProcTexCombiner::MIN => "min(u, v)",
        ProcTexCombiner::MAX => "max(u, v)",
        ProcTexCombiner::R_MAX => "min(((u + v) * 0.5 + sqrt(u * u + v * v)) * 0.5, 1.0)",
        other => {
            log::error!(target: "HW.GPU", "Unknown combiner {other:?}");
            "0.0"
        }
    }
}
