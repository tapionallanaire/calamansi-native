// SPDX-License-Identifier: GPL-3.0-or-later
// Writes oracle.txt: what the C++ OutputPacer of azahar-rf does with simulated emulations. pacer_tests.rs runs the
// same simulation and compares. Not part of the build. To run it again:
//
//   clang++ -std=c++20 -O2 -I<azahar-rf>/src oracle.cpp <azahar-rf>/src/audio_core/output_pacer.cpp -o oracle
//   ./oracle > oracle.txt
//
// A line stands for 64 requests of the device: scenario, silent, ahead and spare frames, hash of rates, margins and
// levels, sum of the samples, last sample. The last two may differ by the rounding of the filter.
#include <algorithm>
#include <bit>
#include <cstdint>
#include <cstdio>
#include <memory>
#include "audio_core/output_pacer.h"

using namespace AudioCore;
using u64 = std::uint64_t;

struct Rng {
    u64 state;
    u64 Below(u64 n) {
        state += 0x9E3779B97F4A7C15ull;
        u64 z = (state ^ (state >> 30)) * 0xBF58476D1CE4E5B9ull;
        z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
        return (z ^ (z >> 31)) % n;
    }
};

// Times in frames of the device. A VBlank makes 547 samples.
struct Scenario {
    u64 period, jitter;           // between two VBlanks
    u64 hitch_every, hitch;       // in VBlanks, and how long
    bool catch_up;                // whether the time of a hitch is made up for
    u64 least, most;              // frames the device asks for
    double speed;                 // that is reported
    int steady; // 2: changes at random
    u32 depth;  // 3: changes at random
};
constexpr Scenario SCENARIOS[] = {
    {547, 0, 0, 0, false, 160, 160, 1.0, 0, 0},      {564, 60, 0, 0, false, 192, 192, 0.97, 0, 0},
    {547, 100, 90, 1309, true, 131, 131, 1.0, 0, 0}, {547, 0, 200, 9000, false, 256, 256, 1.0, 0, 0},
    {182, 40, 0, 0, false, 160, 160, 3.0, 0, 0},     {547, 100, 90, 2600, true, 131, 131, 1.0, 1, 0},
    {560, 50, 90, 2600, false, 192, 192, 1.0, 1, 0}, {547, 80, 0, 0, false, 160, 160, 1.0, 0, 1},
    {547, 100, 50, 900, true, 160, 160, 1.0, 0, 2},  {547, 120, 70, 3000, true, 64, 700, 1.0, 2, 3},
    {800, 300, 40, 1500, true, 64, 700, 0.7, 2, 3},  {545, 0, 300, 20000, true, 480, 480, 1.004, 1, 0},
};

struct Source {
    OutputFifo& fifo;
    u64 made = 0;
    Rng rng{99};
    bool refuses = false;

    void Make(std::size_t count) {
        for (std::size_t i = 0; i < count; i++, made++) {
            const auto k = static_cast<std::uint32_t>(made);
            const s16 frame[2] = {static_cast<s16>(static_cast<int>((k * k * 7 + k * 131) % 20001) - 10000),
                                  static_cast<s16>(static_cast<int>(k * 97 % 60001) - 30000)};
            fifo.Push(frame, 1);
        }
    }
};

int main() {
    for (std::size_t index = 0; index < std::size(SCENARIOS); index++) {
        const Scenario& s = SCENARIOS[index];
        auto fifo = std::make_unique<OutputFifo>();
        OutputPacer pacer;
        Source source{*fifo};
        Rng rng{index};
        u64 now = 0, nominal = s.period, due = nominal, stalled_until = 0, vblanks = 0, spare = 0;
        bool steady = s.steady == 1;
        u32 depth = s.depth == 3 ? 0 : s.depth;
        for (int line = 0; line < 60; line++) {
            u64 silent = 0, ahead = 0, spared = 0, hash = 0;
            std::int64_t sum = 0;
            s16 last = 0;
            for (int i = 0; i < 64; i++) {
                const std::size_t frames = s.least + rng.Below(s.most - s.least + 1);
                now += frames;
                while (due <= now) {
                    const u64 left_out = std::min<u64>(spare, 480);
                    spare -= left_out;
                    source.Make(547 - left_out);
                    vblanks++;
                    nominal += s.period;
                    if (s.hitch_every != 0 && vblanks % s.hitch_every == 0) {
                        if (s.catch_up) {
                            stalled_until = nominal + s.hitch;
                        } else {
                            nominal += s.hitch;
                        }
                    }
                    due = std::max(nominal + rng.Below(s.jitter + 1), stalled_until);
                }
                if (s.steady == 2 && rng.Below(300) == 0) {
                    steady = !steady;
                }
                if (s.depth == 3 && rng.Below(200) == 0) {
                    depth = static_cast<u32>(rng.Below(3));
                }
                s16 buffer[2 * 1024];
                const auto queue = [](void* context) {
                    auto& source = *static_cast<Source*>(context);
                    if (source.rng.Below(50) == 0) {
                        return false;
                    }
                    source.Make(160);
                    return true;
                };
                const OutputPacer::Refill refill{steady ? +queue : nullptr, &source};
                const auto r = pacer.Render(*fifo, buffer, frames, s.speed, refill, depth);
                silent += r.silent_frames;
                ahead += r.ahead_frames;
                spared += r.spare_frames;
                spare += r.spare_frames;
                for (const u64 value : {std::bit_cast<u64>(r.rate), u64{r.margin}, u64{r.waiting}}) {
                    hash = (hash ^ value) * 0x100000001B3ull;
                    hash ^= hash >> 32;
                }
                for (std::size_t k = 0; k < 2 * frames; k++) {
                    sum += buffer[k] * static_cast<int>(k % 3 + 1);
                }
                last = buffer[2 * frames - 1];
            }
            std::printf("%zu %llu %llu %llu %016llx %lld %d\n", index, silent, ahead, spared, hash,
                        static_cast<long long>(sum), last);
        }
    }
}
