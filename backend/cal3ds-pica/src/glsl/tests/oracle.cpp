// SPDX-License-Identifier: GPL-3.0-or-later
// Unit `pica-glsl-gen`: the GLSL of the C++ for the cases in `cases.rs`. It is not part of any build.
//
// To make `golden.txt` anew, run the test `golden`, then this in the folder `cal3ds-glsl-oracle` of the temporary files,
// then `golden` again, and copy golden.txt from there.
//
// It is built with ENABLE_FREECAM, with pica_fs_config.cpp, shader_gen.cpp and the three glsl_*.cpp of the C++ tree, the
// headers of boost, nihstro, fmt (FMT_HEADER_ONLY) and xxHash (XXH_INLINE_ALL), and in place of common/settings.h with
// what fs_spirv/tests/oracle.cpp has for it.

#include <cstring>
#include <fstream>
#include <iterator>
#include <memory>
#include <regex>
#include <string>
#include <vector>
#include "common/settings.h"
#include "video_core/pica/regs_internal.h"
#include "video_core/pica/shader_setup.h"
#include "video_core/shader/generator/glsl_fs_shader_gen.h"
#include "video_core/shader/generator/glsl_shader_gen.h"
#include "video_core/shader/generator/pica_fs_config.h"
#include "video_core/shader/generator/shader_gen.h"
using namespace Pica;
using namespace Pica::Shader;
using namespace Pica::Shader::Generator;

namespace Settings { Values values = {}; }
namespace Common::Log {
void FmtLogMessageImpl(Class, Level, const char*, unsigned, const char*, fmt::string_view, const fmt::format_args&) {}
void Stop() {}
}
namespace Pica {
ShaderSetup::ShaderSetup() = default;
ShaderSetup::~ShaderSetup() = default;
void ShaderSetup::DoProgramCodeFixup() {}
ShaderSetup::Reached ShaderSetup::GetReached(u32) { return {}; }
ShaderSetup::BoolSpecialization ShaderSetup::GetBoolSpecialization(u16, u32) { return {}; }
}

struct Draw {
    RegsInternal regs;
    u32 profile, custom_normal, flat_zero, flat_one, depth, texture_bits;
};
struct VertexCase {
    u32 code[512], swizzles[128], entry, outputs, output_map[16], bool_mask, bool_values, wide, output_total;
    u32 output_attributes[7], extra, load_flags[16];
};
template <typename T>
static std::vector<T> Read(const char* path) {
    std::ifstream in(path, std::ios::binary);
    std::vector<char> data((std::istreambuf_iterator<char>(in)), {});
    std::vector<T> all(data.size() / sizeof(T));
    std::memcpy((void*)all.data(), data.data(), all.size() * sizeof(T));
    return all;
}
static void Replace(std::string& text, const std::string& from, const std::string& to) {
    for (size_t at = 0; (at = text.find(from, at)) != text.npos; at += to.size()) {
        text.replace(at, from.size(), to);
    }
}
static std::ofstream out("out.txt", std::ios::binary);
// Takes the variant for Vulkan, and evens out what the Rust writes in another way: spaces, line breaks, names that are
// defined for an extension and used once, and where the depth of a texture stands.
static void Write(std::string text) {
    for (size_t at; (at = text.find("#ifdef VULKAN\n")) != text.npos;) {
        const size_t other = text.find("#else\n", at), end = text.find("#endif\n", at);
        const std::string kept = text.substr(at + 14, other - at - 14);
        text.replace(at, end + 7 - at, kept);
    }
    for (const char* name : {"beginInvocationInterlock", "endInvocationInterlock"}) {
        Replace(text, std::string("#define ") + name + " " + name + "ARB\n", "");
        Replace(text, std::string(name) + "()", std::string(name) + "ARB()");
    }
    Replace(text, "#define pervertex pervertexEXT\n", "");
    Replace(text, "in pervertex ", "in pervertexEXT ");
    Replace(text, "#define gl_BaryCoord gl_BaryCoordEXT\n", "");
    Replace(text, "gl_BaryCoord.", "gl_BaryCoordEXT.");
    Replace(text, "#define destFactor texelFetch(tex_color, ivec2(gl_FragCoord.xy), 0)\n", "");
    Replace(text, "= destFactor;", "= texelFetch(tex_color, ivec2(gl_FragCoord.xy), 0);");
    Replace(text, "layout (", "layout(");
    Replace(text, "location=", "location = ");
    Replace(text, "layout(binding = 2, std140)", "layout(set = 0, binding = 2, std140)");
    Replace(text, "vec4 vtx_pos = SanitizeVertex(vert_position);", "vec4 vtx_pos = vert_position;\nvtx_pos = SanitizeVertex(vtx_pos);");
    Replace(text, "}vec4", "}\nvec4");
    Replace(text, "discard; }", "discard;\n}");
    Replace(text, "color = vec4(0.0); }", "color = vec4(0.0);\n}");
    // Whole numbers.
    text = std::regex_replace(text, std::regex("(\\b[0-9]+\\.)(?![0-9f])"), "$010");
    // The level behind the last one.
    Replace(text, "SampleProcTexColor(lut_coord, lod_i + 1)", "SampleProcTexColor(lut_coord, min(lod_i + 1, 7))");
    out << text << '\0';
}

int main() {
    static_assert(sizeof(Draw) == 0xC00 + 24);
    for (const Draw& draw : Read<Draw>("draws.bin")) {
        FSConfig config{draw.regs};
        Profile p{};
        p.is_vulkan = 1;
        p.has_separable_shaders = 1;
        p.has_geometry_shader = draw.profile & 1;
        p.has_fragment_shader_barycentric = draw.profile >> 1 & 1;
        p.has_custom_border_color = draw.profile >> 2 & 1;
        p.has_blend_minmax_factor = draw.profile >> 3 & 1;
        p.has_logic_op = draw.profile >> 4 & 1;
        p.has_fragment_shader_interlock = draw.profile >> 5 & 1;
        config.framebuffer.depth_from_viewport.Assign(draw.depth & 1);
        config.texture.raw |= draw.texture_bits;
        config.lighting.FoldFlatTables(draw.flat_zero, draw.flat_one);
        if (draw.depth & 2) {
            config.KeepDepthOnly();
        }
        UserConfig user{};
        user.use_custom_normal.Assign(draw.custom_normal);
        Write(GLSL::GenerateFragmentShader(config, user, p));
    }

    const auto programs = Read<VertexCase>("programs.bin");
    const auto fill = [](PicaGSConfigState& state, const VertexCase& c) {
        state.vs_output_attributes_count = state.gs_output_attributes_count = c.outputs;
        state.vs_output_total = c.output_total;
        std::memcpy((void*)state.vs_output_attributes.data(), c.output_attributes, sizeof(c.output_attributes));
    };
    for (const VertexCase& c : programs) {
        auto setup = std::make_unique<ShaderSetup>();
        for (u32 i = 0; i < 512; ++i) {
            setup->UpdateProgramCode(i, c.code[i]);
        }
        for (u32 i = 0; i < 128; ++i) {
            setup->UpdateSwizzleData(i, c.swizzles[i]);
        }
        PicaVSConfig config{};
        config.state.main_offset = c.entry;
        config.state.num_outputs = c.outputs;
        std::memcpy(config.state.output_map.data(), c.output_map, sizeof(c.output_map));
        config.state.bool_uniform_mask = c.bool_mask;
        config.state.bool_uniform_values = c.bool_values;
        config.state.wide_top_screen = c.wide;
        fill(config.state.gs_state, c);
        ExtraVSConfig extra{};
        extra.use_clip_planes = c.extra & 1;
        extra.use_geometry_shader = c.extra >> 1 & 1;
        extra.sanitize_mul = c.extra >> 2 & 1;
        extra.use_tangent_basis = c.extra >> 3 & 1;
        extra.separable_shader = 1;
        for (u32 i = 0; i < 16; ++i) {
            extra.load_flags[i] = static_cast<AttribLoadFlags>(c.load_flags[i]);
        }
        Write(GLSL::GenerateVertexShader(*setup, config, extra));
    }
    for (u32 i = 0; i < 32; ++i) {
        PicaFixedGSConfig config{RegsInternal{}};
        fill(config.state, programs[i]);
        Write(GLSL::GenerateFixedGeometryShader(config, ExtraFixedGSConfig{u8(i % 2), 1}));
    }
    for (u32 i = 0; i < 8; ++i) {
        Write(GLSL::GenerateTrivialVertexShader(i & 1, true, i & 2, i & 4));
    }
}
