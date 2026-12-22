// SPDX-License-Identifier: GPL-3.0-or-later
// Plays the events that `write_events` (oracle.rs) wrote on the rules of azahar-rf, and prints a hash per game of what
// they answered, asked and copied. Not part of the build. To run it again, with R=<azahar-rf>/src:
//
//   clang++ -std=c++23 -O1 -ffp-contract=off -DFMT_HEADER_ONLY -I$R -I<boost> -I<fmt>/include -I<nihstro>/include
//     oracle.cpp $R/video_core/work_rules/*_rule.cpp -o oracle
//   ./oracle < events.txt > oracle.txt
//
// With TRACE set it prints each answer instead, as `ORACLE_GAME` does for the rules here (answers.txt).
#include <bit>
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <vector>
#include "video_core/pica/regs_external.h"
#include "video_core/pica/regs_internal.h"
#include "video_core/work_rules/repeated_eye_rule.h"
#include "video_core/work_rules/repeated_run_rule.h"
#include "video_core/work_rules/twin_pass_rule.h"
using namespace VideoCore;
// What the rules refer to: nothing is logged here.
void Common::Log::Stop() {}
void Common::Log::FmtLogMessageImpl(Class, Level, const char*, unsigned int, const char*, fmt::string_view,
                                    const fmt::format_args&) {}

static u64 hash;
static bool check[3];
static const bool trace = getenv("TRACE") != nullptr;
static void Note(std::initializer_list<u64> values) {
    for (u64 value : values) {
        hash = std::rotl((hash ^ value) * 0x100000001B3ull, 23);
        if (trace) printf("%" PRIx64 "\n", value);
    }
}
static u64 Word() {
    u64 word = 0;
    if (scanf("%" SCNx64, &word) != 1) abort();
    return word;
}
struct Checker final : RuleVerify {
    u64 rule;
    explicit Checker(u64 rule_) : rule{rule_} {}
    bool Due() override { Note({10, rule}); return check[0]; }
    bool Keep(PAddr start, PAddr end) override { Note({11, rule, start, end}); return check[1]; }
    bool Differs(const char*, PAddr start, PAddr end) override { Note({12, rule, start, end}); return check[2]; }
    void Apart(const char*, const DrawPixelCopy& copy) override { Note({13, copy.source, copy.dest, copy.rows}); }
};
struct Facts final : DrawFacts {
    Pica::RegsInternal regs{};
    bool immediate, colour, depth, covers, exact, costly, has_output, has_copy;
    u64 state, clear, but_lights, output;
    UniformSet read, zero_sign;
    FloatUniforms uniforms{};
    DrawPixelCopy copy;
    DrawTextureRows rows;
    void Read() {
        for (bool* flag : {&immediate, &colour, &depth, &covers, &exact, &costly}) *flag = Word();
        for (u64* value : {&state, &clear, &but_lights}) *value = Word();
        has_output = Word();
        output = Word();
        for (u64* value : {&read[0], &read[1], &zero_sign[0], &zero_sign[1]}) *value = Word();
        has_copy = Word();
        for (u32* value : {&copy.source, &copy.dest, &copy.row_bytes, &copy.stride_bytes, &copy.rows}) *value = Word();
        for (int i = 0; i < 3; i++) {
            rows.known[i] = Word();
            rows.scale[i] = std::bit_cast<float>(u32(Word()));
            rows.offset[i] = std::bit_cast<float>(u32(Word()));
        }
        for (u64 left = Word(); left != 0; left--) {
            const u64 at = Word();
            uniforms[at / 4][at % 4] = Pica::f24::FromFloat32(std::bit_cast<float>(u32(Word())));
        }
        for (u64 left = Word(); left != 0; left--) {
            const u64 at = Word();
            regs.reg_array[at] = Word();
        }
    }
    const Pica::RegsInternal& Regs() const override { return regs; }
    bool IsImmediate() const override { return immediate; }
    bool MayOverwriteColour() override { return colour; }
    bool MayOverwriteDepth() override { return depth; }
    bool MayOverwriteDepthValues() override { return depth; }
    bool CoversViewport() override { return covers; }
    bool CoversViewportExactly() override { return exact; }
    bool CoverTestIsCostly() const override { return costly; }
    bool ViewportSpansTarget() override { return true; }
    bool TextureRows(DrawTextureRows& out) override { out = rows; return true; }
    bool CopiesPixels(DrawPixelCopy& out) override { if (has_copy) out = copy; return has_copy; }
    u64 StateHash(bool as_clear) override { return as_clear ? clear : state; }
    u64 StateHashButLightVectors() override { return but_lights; }
    void ForStateRegisters(bool, const std::function<void(u32, u32)>&) const override {}
    const FloatUniforms& Uniforms() const override { return uniforms; }
    const UniformSet& UniformsRead() override { return read; }
    const UniformSet& UniformsZeroSign() override { return zero_sign; }
    bool OutputHash(u64& out) override { if (has_output) out = output; return has_output; }
};

int main() {
    Checker checkers[3]{Checker{0}, Checker{1}, Checker{2}};
    std::vector<std::unique_ptr<WorkRule>> rules;
    const auto finish = [&] { if (!rules.empty() && !trace) printf("%016" PRIx64 "\n", hash); };
    char kind;
    while (scanf(" %c", &kind) == 1) {
        if (kind == 'N') {
            finish();
            hash = 0;
            check[0] = check[1] = check[2] = false;
            rules.clear();
            rules.push_back(std::make_unique<RepeatedEyeRule>(&checkers[0]));
            rules.push_back(std::make_unique<RepeatedRunRule>(&checkers[1]));
            rules.push_back(std::make_unique<TwinPassRule>([](const DrawPixelCopy& copy) {
                Note({14, copy.source, copy.dest, copy.row_bytes, copy.stride_bytes, copy.rows});
            }, &checkers[2]));
            continue;
        }
        bool any = false;
        const auto ask = [&](auto&& vote) {
            for (auto& rule : rules) {
                const bool left_out = vote(*rule) == Vote::Redundant;
                Note({left_out});
                any |= left_out;
            }
        };
        if (kind == 'D') {
            Facts facts;
            facts.Read();
            ask([&](WorkRule& rule) { return rule.OnDraw(facts); });
        } else if (kind == 'F') {
            const PAddr start = Word(), end = Word();
            Pica::MemoryFillConfig config{};
            config.value_32bit = Word();
            config.control = Word();
            ask([&](WorkRule& rule) { return rule.OnFill(FillFacts{start, end, config}); });
        } else if (kind == 'T') {
            const PAddr source = Word(), source_end = Word(), dest = Word(), dest_end = Word();
            const Pica::DisplayTransferConfig config{};
            ask([&](WorkRule& rule) {
                return rule.OnTransfer(TransferFacts{source, source_end, dest, dest_end, config});
            });
        } else if (kind == 'O') {
            for (auto& rule : rules) rule->OnOtherWork();
        } else if (kind == 'A') {
            const PAddr from = Word(), to = Word();
            const bool write = Word();
            for (auto& rule : rules) rule->OnGameAccess(from, to, write);
        } else if (kind == 'S') {
            for (auto& rule : rules) rule->OnSettle();
        } else if (kind == 'E') {
            Pica::FramebufferConfig screen{};
            screen.address_left1 = Word();
            screen.address_left2 = Word();
            screen.address_right1 = Word();
            screen.address_right2 = Word();
            const bool allowed = Word();
            for (auto& rule : rules) rule->OnFrameEnd(FrameFacts{screen, allowed});
        } else if (kind == 'C') {
            for (bool& answer : check) answer = Word();
        }
        const bool unseen = Word();
        if (any) {
            for (auto& rule : rules) rule->OnDone();
        } else if (unseen) {
            for (auto& rule : rules) rule->OnUnseen();
        }
    }
    finish();
}
