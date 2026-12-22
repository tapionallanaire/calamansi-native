// SPDX-License-Identifier: GPL-3.0-or-later
// Unit `vulkan-stand-in`: `StandInConfigure` of the C++ for the cases in `configure.rs`. It is not part of any build.
//
// To make `golden.txt` anew, run the test `golden`, then this with the paths of in.bin and out.bin in the folder
// `cal3ds-stand-in-oracle` of the temporary files, then `golden` again, and copy golden.txt from there.
//
// It is built with pica_fs_config.cpp of the C++ tree, the headers of boost, fmt (FMT_HEADER_ONLY) and xxHash
// (XXH_INLINE_ALL), in place of common/settings.h with what cal3ds-pica/src/fs_spirv/tests/oracle.cpp has for it, and with
// configure.inc: of vk_stand_in.cpp the part from `namespace Vulkan {` to the constructor, and from `StandInWhyNotKnown`
// to the end without the two members of `StandIn` that call these.

#include <algorithm>
#include <cstring>
#include <fstream>
#include <iterator>
#include <vector>
#include "common/settings.h"
#include "video_core/pica/regs_internal.h"
#include "video_core/renderer_vulkan/vk_stand_in_config.h"
#include "video_core/shader/generator/pica_fs_config.h"
#include "video_core/shader/generator/shader_gen.h"
#include "configure.inc"

namespace Settings { Values values = {}; }
namespace Common::Log {
void FmtLogMessageImpl(Class, Level, const char*, unsigned, const char*, fmt::string_view, const fmt::format_args&) {}
void Stop() {}
}

struct Case {
    Pica::Shader::FSConfig config;
    u32 custom_normal, unit0_type, rate_log2, padding;
};
static_assert(sizeof(Case) == 272 + 16);

// Output: for each case the variant, or all ones, and the configuration, or the reason.
int main(int argc, char** argv) {
    std::ifstream in(argv[1], std::ios::binary);
    std::vector<char> data((std::istreambuf_iterator<char>(in)), {});
    std::ofstream out(argv[2], std::ios::binary);
    std::vector<Case> cases(data.size() / sizeof(Case), Case{Pica::Shader::FSConfig{Pica::RegsInternal{}}});
    std::memcpy((void*)cases.data(), data.data(), cases.size() * sizeof(Case));
    for (const Case& c : cases) {
        Pica::Shader::UserConfig user{};
        user.use_custom_normal.Assign(c.custom_normal);
        const auto type = static_cast<Pica::TexturingRegs::TextureConfig::TextureType>(c.unit0_type);
        Vulkan::StandInConfig config{};
        u32 variant = ~0u;
        if (!Vulkan::StandInConfigure(c.config, user, type, c.rate_log2, config, variant)) {
            std::memset((void*)&config, 0, sizeof(config));
            std::strncpy(reinterpret_cast<char*>(&config), Vulkan::StandInWhyNotKnown(c.config, user, type), 200);
        }
        out.write(reinterpret_cast<const char*>(&variant), 4);
        out.write(reinterpret_cast<const char*>(&config), sizeof(config));
    }
}
