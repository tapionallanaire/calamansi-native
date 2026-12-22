// SPDX-License-Identifier: GPL-3.0-or-later
// Unit `pica-fs-spirv`: the fragment shaders of the C++ for the cases in `cases.rs`. It is not part of any build.
//
// To make `golden.txt` anew, run the test `golden`, then this with the paths of in.bin and out.bin in the folder
// `cal3ds-fs-oracle` of the temporary files, then `golden` again, and copy golden.txt from there.
//
// It is built with pica_fs_config.cpp and spv_fs_shader_gen.cpp of the C++ tree, all of sirit, the headers of boost, fmt
// (FMT_HEADER_ONLY) and xxHash (XXH_INLINE_ALL), and in place of common/settings.h this:
//
//     namespace Settings {
//     struct Factor { float v = 1; float GetValue() const { return v; } void SetValue(float x) { v = x; } };
//     struct Values { Factor resolution_factor; };
//     extern Values values;
//     }

#include <cstdio>
#include <fstream>
#include <iterator>
#include <vector>
#include <cstring>
#include "video_core/shader/generator/pica_fs_config.h"
#include "video_core/shader/generator/spv_fs_shader_gen.h"
#include "common/settings.h"
using namespace Pica;
using namespace Pica::Shader;
namespace Settings { Values values = {}; }
namespace Common::Log {
void FmtLogMessageImpl(Class, Level, const char*, unsigned, const char*, fmt::string_view, const fmt::format_args&) {}
void Stop() {}
}
// Input: `Case` of cases.rs. Output: for each the FSConfig, that after the changes, the depth range, and the module with its
// length.
int main(int argc, char** argv) {
    std::ifstream in(argv[1], std::ios::binary);
    std::vector<char> data((std::istreambuf_iterator<char>(in)), {});
    std::ofstream out(argv[2], std::ios::binary);
    constexpr size_t R = sizeof(RegsInternal) + 32;
    static_assert(sizeof(RegsInternal) == 0xC00);
    for (size_t at = 0; at + R <= data.size(); at += R) {
        static RegsInternal regs;
        std::memcpy(&regs, &data[at], sizeof(regs));
        u32 w[8];
        std::memcpy(w, &data[at + sizeof(regs)], 32);
        Settings::values.resolution_factor.SetValue(w[7] / 4.f);
        FSConfig config{regs};
        out.write((char*)&config, sizeof(config));
        Profile p{};
        p.is_vulkan = 1;
        p.has_geometry_shader = w[0] & 1;
        p.has_fragment_shader_barycentric = w[0] >> 1 & 1;
        p.has_custom_border_color = w[0] >> 2 & 1;
        p.has_blend_minmax_factor = w[0] >> 3 & 1;
        p.has_logic_op = w[0] >> 4 & 1;
        config.framebuffer.depth_from_viewport.Assign(w[5] & 1);
        config.texture.raw |= w[6];
        config.lighting.FoldFlatTables(w[3], w[4]);
        if (w[5] & 2) config.KeepDepthOnly();
        FSConfig applied = config;
        applied.ApplyProfile(p);
        out.write((char*)&applied, sizeof(applied));
        const auto range = GetViewportDepthRange(regs.rasterizer);
        float r[3] = {range ? 1.f : 0.f, range ? range->min_depth : 0.f, range ? range->max_depth : 0.f};
        out.write((char*)r, 12);
        auto words = Generator::SPIRV::GenerateFragmentShader(config, p, w[1], w[2]);
        u32 n = words.size();
        out.write((char*)&n, 4);
        out.write((char*)words.data(), n * 4);
    }
}
