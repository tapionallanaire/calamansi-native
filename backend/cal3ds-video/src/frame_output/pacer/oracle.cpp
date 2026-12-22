// SPDX-License-Identifier: GPL-3.0-or-later
// Not part of any build. Writes the hashes in tests.rs from the C++ frame pacer itself. `stub/` has empty headers of the
// names that frame_pacer.cpp includes and that this file stands in for. With the C++ sources in $RF:
//
//   mkdir -p stub/common stub/core && touch stub/common/trace_markers.h stub/core/core_timing.h
//   g++ -std=c++20 -O1 -ffp-contract=off -Istub -I$RF/src oracle.cpp -o oracle && ./oracle

#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <limits>
#include <mutex>

namespace std::chrono {
/// NoteDisplayed reads the clock.
struct fake_clock {
    using duration = nanoseconds;
    using rep = duration::rep;
    using period = duration::period;
    using time_point = chrono::time_point<fake_clock>;
    static inline long long at = 0;
    static time_point now() {
        return time_point{nanoseconds{at}};
    }
};
} // namespace std::chrono
#define steady_clock fake_clock

constexpr double SCREEN_REFRESH_RATE = 268'111'856.0 / 4'481'136.0;
namespace Common::TraceMarkers {
constexpr unsigned NoPresentTimes = 65536, NoDisplayRateLock = 131072;
static unsigned Experiments() {
    return 0;
}
} // namespace Common::TraceMarkers

#include "video_core/frame_pacer.cpp"

struct Rng {
    u64 state;
    u32 Below(u32 n) {
        state += 0x9E3779B97F4A7C15;
        u64 z = (state ^ (state >> 30)) * 0xBF58476D1CE4E5B9;
        z = (z ^ (z >> 27)) * 0x94D049BB133111EB;
        return static_cast<u32>((z ^ (z >> 31)) % n);
    }
};
struct Hash {
    u64 value = 0xCBF29CE484222325;
    void Add(u64 word) {
        for (int i = 0; i < 8; i++) {
            value = (value ^ (word >> (8 * i) & 0xFF)) * 0x100000001B3;
        }
    }
    void Add(double number) {
        u64 bits;
        std::memcpy(&bits, &number, 8);
        Add(bits);
    }
};
struct Report {
    u32 id;
    s64 at;
    s64 margin;
};

int main() {
    using Clock = VideoCore::FramePacer::Clock;
    const auto point = [](s64 at) { return Clock::time_point{std::chrono::nanoseconds{at}}; };
    constexpr s64 US = 1000;
    for (u64 seed = 1; seed <= 6; seed++) {
        VideoCore::FramePacer pacer;
        Rng rng{seed};
        Hash hash;
        const s64 periods[] = {16'666'667, 16'682'000, 11'111'111, 8'333'333, 6'944'444, 33'000'000};
        const s64 image_periods[] = {16'713'629, 16'713'629, 8'356'814, 0};
        s64 period = periods[0], image = image_periods[0], now = 5'000'000'000;
        u32 id = 0xFFFFFC00, late_by = 0, work_us = 4000;
        u64 vblank = 100;
        bool margins = true;
        std::array<Report, 3> reports{};
        std::array<u32, 3> seen{};
        for (u32 i = 0; i < 60'000; i++) {
            if (i % 1500 == 0) {
                if (rng.Below(2) == 0) {
                    period = periods[rng.Below(6)];
                    pacer.SetDisplay(std::chrono::nanoseconds{period}, rng.Below(12) != 0);
                }
                if (rng.Below(3) == 0) {
                    image = image_periods[rng.Below(4)];
                    pacer.SetImagePeriod(static_cast<double>(image));
                }
                pacer.SetLowLatency(rng.Below(2) == 0);
                margins = rng.Below(3) != 0;
                late_by = rng.Below(4) == 0 ? 9000 : 1500;
                work_us = 2000 + rng.Below(5) * 3000;
            }
            if (rng.Below(3000) == 0) {
                pacer.Reset();
            }
            // Handed over at the speed asked for, unevenly, and at times after a load.
            const s64 step = image == 0 ? 16'713'629 : image;
            const u32 rare = rng.Below(1000);
            const u32 vblanks = rare == 0 ? 0 : rare == 1 ? 200 : rare < 40 ? 2 : 1;
            vblank += vblanks;
            now += static_cast<s64>(static_cast<double>(step * vblanks) / pacer.SpeedScale());
            now += rng.Below(800) == 0 ? static_cast<s64>(rng.Below(300'000)) * US : 0;
            const s64 handed_over = now + static_cast<s64>(rng.Below(late_by)) * US;
            id++;
            if (id == 0) {
                id = 1;
            }
            if (rng.Below(20) == 0) {
                pacer.BeginImageWait(point(handed_over - 500 * US));
            }
            const u64 time = pacer.Schedule(id, vblank, point(handed_over));
            hash.Add(time);
            const s64 work = static_cast<s64>(work_us + rng.Below(3000)) * US;
            if (rng.Below(10) == 0) {
                pacer.EndImageWait(point(handed_over + work / 2));
            }
            if (rng.Below(50) != 0) {
                pacer.NoteQueued(id, point(handed_over + work));
            }

            // The display takes it a while after that, and says so two images later. Some are skipped.
            const s64 ready = handed_over + work + static_cast<s64>(rng.Below(6000)) * US;
            const s64 due = std::max(static_cast<s64>(time), ready + 3000 * US);
            const s64 shown = (due + period - 1) / period * period;
            const Report report = reports[i % 3];
            reports[i % 3] = Report{id, shown, margins ? shown - 3000 * US - ready : pacer.NO_MARGIN};
            std::chrono::fake_clock::at = handed_over;
            if (report.id != 0 && rng.Below(40) != 0) {
                pacer.NoteDisplayed(rng.Below(200) == 0 ? 0 : report.id, static_cast<u64>(report.at), report.margin);
            }

            const auto status = pacer.GetStatus();
            hash.Add(pacer.SpeedScale());
            hash.Add(static_cast<u64>(pacer.IsActive()) | static_cast<u64>(status.active) << 1 |
                     static_cast<u64>(status.locked) << 2 | static_cast<u64>(status.overloaded) << 3);
            for (const double number : {status.speed, status.period_ms, status.lead_ms, status.target_ms,
                                        status.minimum_ms, status.work_ms, status.ready_ms}) {
                hash.Add(number);
            }
            hash.Add(static_cast<u64>(status.slips) << 32 | status.misses);
            seen[0] += pacer.IsActive();
            seen[1] += status.locked;
            seen[2] += status.overloaded;
        }
        const auto status = pacer.GetStatus();
        std::printf("(0x%016llX, [%u, %u, %u, %u, %u]),\n", static_cast<unsigned long long>(hash.value), seen[0], seen[1],
                    seen[2], status.slips, status.misses);
    }
}
