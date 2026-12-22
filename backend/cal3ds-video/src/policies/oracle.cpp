// SPDX-License-Identifier: GPL-3.0-or-later
// Prints a hash of what each heuristic of azahar-rf answers to random calls. tests/oracle.rs, and policies/tests.rs in
// cal3ds-pica for the first three, make the same calls and compare. Not part of the build. To run it again:
//
//   clang++ -std=c++23 -O1 -ffp-contract=off -DFMT_HEADER_ONLY -I<azahar-rf>/src -I<boost> -I<fmt>/include
//     -I<nihstro>/include oracle.cpp <azahar-rf>/src/video_core/rasterizer_cache/surface_params.cpp -o oracle
//   ./oracle [name]
//
// With TRACE set it prints each answer, to find the first one that differs.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <optional>
#include <string>
#include <vector>
#include "video_core/heuristics/blur_target_policy.h"
#include "video_core/heuristics/downscaled_target_policy.h"
#include "video_core/heuristics/late_readback_policy.h"
#include "video_core/heuristics/pacing_policy.h"
#include "video_core/heuristics/resolution_policy.h"
#include "video_core/heuristics/scale_policy.h"
#include "video_core/heuristics/subpixel_cull_policy.h"
#include "video_core/heuristics/front_buffer_pacing_policy.h"
#include "video_core/heuristics/low_latency_pacing_policy.h"
using namespace VideoCore;
// What the headers refer to and never call here.
void Common::Log::Stop() {}
void Common::Log::FmtLogMessageImpl(Class, Level, const char*, unsigned int, const char*, fmt::string_view,
                                    const fmt::format_args&) {}
std::string_view VideoCore::PixelFormatAsString(PixelFormat) { return {}; }
struct Rng {
    u64 s;
    u64 next() {
        s += 0x9E3779B97F4A7C15ull;
        u64 z = s;
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
        z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
        return z ^ (z >> 31);
    }
    u32 below(u32 n) { return u32(next() % n); }
    bool one_in(u32 n) { return below(n) == 0; }
};
struct Hash {
    u64 h = 0xcbf29ce484222325ull;
    u64 n = 0;
    u64 hits = 0;
    void add(u64 v) {
        for (int i = 0; i < 8; i++) {
            h ^= (v >> (8 * i)) & 0xff;
            h *= 0x100000001b3ull;
        }
        n++;
        if (getenv("TRACE")) printf("%llu %llx\n", (unsigned long long)n, (unsigned long long)v);
    }
    void f(float v) {
        u32 b;
        std::memcpy(&b, &v, 4);
        add(b);
    }
};
static void done(const char* n, Hash& h) {
    fprintf(stderr, "%s 0x%016llx hits %llu\n", n, (unsigned long long)h.h, (unsigned long long)h.hits);
}

void blur() {
    Rng r{1};
    Hash h;
    BlurTapDetector d;
    const f32 steps[] = {0.f, 0.25f, 0.2f, 1.f, -1.25f, 4.f, 4.5f, 2.5f};
    BlurTapDetector::TapDraw t{};
    for (int i = 0; i < 20000; i++) {
        if (i == 0 || r.one_in(8)) {
            t = {};
            u32 size = r.one_in(6) ? 512 : 64;
            t.dst_addr = 0x18400000 + r.below(2) * 0x1000;
            t.dst_width = size;
            t.dst_height = 64 + r.below(2) * 64;
            t.src_addr = r.one_in(20) ? 0 : 0x18500000;
            t.src_width = 64;
            t.src_height = 64;
            t.src_format = r.below(2);
            t.vp_width = 64.f;
            t.vp_height = r.one_in(8) ? 0.5f : 64.f;
        }
        t.count = r.one_in(8) ? r.below(8) : 4 + r.below(3);
        if (t.count > 6) t.count = 7;
        f32 dx = steps[r.below(8)], dy = steps[r.below(8)];
        bool swap = r.one_in(4), uv = r.one_in(2);
        f32 sc = r.one_in(10) ? 1.02f + r.below(4) * 0.02f : 1.f;
        f32 sz = r.one_in(10) ? 16.f + r.below(3) * 16.f : 64.f;
        static const int cx[] = {0, 1, 0, 1, 0, 1}, cy[] = {0, 0, 1, 1, 1, 0};
        for (u32 v = 0; v < 6; v++) {
            f32 x = cx[v] * sz, y = cy[v] * sz;
            t.px[v] = x + (uv ? 0.f : dx);
            t.py[v] = y + (uv ? 0.f : dy);
            f32 u = x * sc + (uv ? dx : 0.f), w = y * sc + (uv ? dy : 0.f);
            t.tx[v] = swap ? w : u;
            t.ty[v] = swap ? u : w;
        }
        if (r.one_in(20)) t.tx[r.below(4)] += 0.05f + r.below(3) * 0.02f;
        if (r.one_in(40)) t.py[r.below(4)] = std::numeric_limits<f32>::quiet_NaN();
        if (r.one_in(50)) d.Reset();
        bool m = d.NoteDraw(t);
        h.add(m);
        h.hits += m;
    }
    done("blur", h);
}
void filter() {
    Rng r{2};
    Hash h;
    const f32 st[] = {0.f, 0.5f, -1.5f, 1.f, 3.f, 3.5f, 64.f, 0.45f};
    for (int i = 0; i < 20000; i++) {
        MultiUnitFilterDetector::Draw d{};
        d.count = r.one_in(10) ? r.below(9) : 6;
        f32 bw = 8.f + r.below(60), bh = 8.f + r.below(60);
        for (auto& u : d.units) {
            u.enabled = !r.one_in(6);
            u.is_2d = !r.one_in(6);
            u.linear_filter = !r.one_in(5);
            u.addr = 0x18400000 + (r.one_in(5) ? 0x1000 : 0);
            u.width = r.one_in(20) ? 0 : 128;
            u.height = r.one_in(8) ? 512 : 128;
            u.format = r.one_in(10);
            f32 k = 1.f / (1.f + 0.5f * r.below(5)), ky = r.one_in(3) ? k * (0.7f + 0.1f * r.below(6)) : k;
            f32 ox = st[r.below(8)], oy = st[r.below(8)];
            if (r.one_in(2)) {
                k = ky = 1.f;
            }
            static const int cx[] = {0, 1, 0, 1, 0, 1}, cy[] = {0, 0, 1, 0, 1, 1};
            for (int v = 0; v < 6; v++) {
                u.tx[v] = cx[v] * bw * k + ox;
                u.ty[v] = cy[v] * bh * ky + oy;
            }
            if (r.one_in(15)) u.tx[r.below(6)] += 0.05f + 0.02f * r.below(2);
            if (r.one_in(30)) u.ty[r.below(6)] = std::numeric_limits<f32>::infinity();
        }
        h.add(MultiUnitFilterDetector::CandidateUnits(d));
        u32 m = MultiUnitFilterDetector::DetectUnits(d);
        h.add(m);
        h.hits += m != 0;
    }
    done("filter", h);
}
void cull() {
    Rng r{3};
    Hash h;
    for (int i = 0; i < 20000; i++) {
        u32 n = r.one_in(10) ? r.below(200) : 3 * (1 + r.below(64));
        std::vector<f32> x(n), y(n), w(n);
        f32 bw = r.one_in(20) ? -1.f : 1.f + r.below(3);
        f32 ax = 0, ay = 0;
        u32 thin = r.below(4);
        for (u32 v = 0; v < n; v++) {
            if (v % 3 == 0) {
                ax = r.below(400 * 256) / 256.f;
                ay = r.below(240 * 256) / 256.f;
            }
            x[v] = ax + r.below(thin == 0 ? 20000 : 200) / 256.f;
            y[v] = ay + r.below(thin == 1 ? 200 : 20000) / 256.f;
            w[v] = bw * (r.one_in(3000) ? 1.0001f : 1.f);
        }
        if (n && r.one_in(20)) x[r.below(n)] = std::numeric_limits<f32>::quiet_NaN();
        auto d = SubpixelCullPolicy::EvaluateTriangleList(x, y, w);
        h.add(d.culled_triangle_mask);
        h.add(d.all_culled);
        h.hits += d.any_culled;
    }
    done("cull", h);
}
void small() {
    Rng r{4};
    Hash h;
    BlurTargetPolicy b;
    TexelSteppedPolicy t;
    u64 frame = 1;
    const u32 ws[] = {64, 128, 0, 256};
    const u32 hs[] = {64, 128, 256, 32};
    for (int i = 0; i < 60000; i++) {
        if (r.one_in(6)) frame += 1 + r.below(r.one_in(10) ? 12 : 2);
        u64 at = r.one_in(30) && frame > 3 ? frame - 2 : frame;
        auto buf = [&](PAddr& a, u32& w, u32& hh) {
            a = r.below(24) * 0x1000;
            w = r.one_in(8) ? ws[r.below(4)] : 64;
            hh = r.one_in(8) ? hs[r.below(4)] : 64;
        };
        PAddr a, c;
        u32 w, hh, w2, h2;
        buf(a, w, hh);
        buf(c, w2, h2);
        bool depth = r.one_in(12);
        switch (r.below(6)) {
            case 0: {
                auto n = b.NoteBlurPair(a, w, hh, c, w2, h2, at);
                h.add(n.src_added);
                h.add(n.dst_added);
                break;
            }
            case 1: {
                bool v = b.EvaluateFramebuffer(a, w, hh, depth, at);
                h.add(v);
                h.hits += v;
                break;
            }
            case 2: {
                bool v = b.IsNativeBlurTarget(a, w, hh, at);
                h.add(v);
                break;
            }
            case 3:
                h.add(t.NoteBuffer(a, w, hh, at));
                break;
            case 4:
                if (depth) t.NoteDepthUse(a, w, hh, at);
                h.add(t.IsTracked(a, w, hh, at));
                break;
            case 5: {
                TexelSteppedPolicy::TextureCopyRequest q{a, w, hh, false, true, 1, 0, at};
                q.src_is_native = r.one_in(6);
                q.dst_is_tiled = !r.one_in(6);
                q.dst_levels = 1 + r.one_in(6);
                q.output_gap = r.one_in(6) * 16;
                bool v = t.ShouldDownscaleTextureCopy(q);
                h.add(v);
                h.hits += v;
                break;
            }
        }
    }
    done("small", h);
}
void late() {
    Rng r{5};
    Hash h;
    LateReadbackPolicy p;
    u64 frame = 0;
    for (int i = 0; i < 20000; i++) {
        if (r.one_in(12)) frame += 1 + r.below(r.one_in(12) ? 8 : 2);
        if (i % 4000 == 3999) p.Reset();
        PAddr a = r.below(r.one_in(9) ? 40 : 9) * 0x100;
        u32 s = 64 << r.below(2);
        auto d = p.NoteRead(a, s, frame);
        h.add(d.promoted + d.newly_promoted);
        h.hits += d.newly_promoted;
        if (i % 100 == 0)
            for (size_t k = 0; k < p.Count(); k++)
                if (p.EntryAt(k).late) {
                    h.add(k);
                    h.add(p.EntryAt(k).addr);
                    h.add(p.EntryAt(k).size);
                }
    }
    done("late", h);
}
void down() {
    Rng r{6};
    Hash h;
    DownscaledTargetPolicy p;
    auto mk = [&](PAddr a, u32 w, u32 hh, u32 s, u32 f) {
        SurfaceParams q{};
        q.addr = a;
        q.width = w;
        q.height = hh;
        q.stride = s;
        q.is_tiled = true;
        q.pixel_format = f ? PixelFormat::RGBA8 : PixelFormat::RGB565;
        q.UpdateParams();
        return q;
    };
    const u32 vps[][4] = {{0, 400, 240, 0},   {0, 320, 240, 0}, {0, 800, 480, 0}, {0, 400, 480, 0}, {0, 800, 240, 400},
                          {240, 400, 480, 0}, {0, 16, 16, 0},   {8, 8, 8, 8},     {0, 200, 240, 0}, {0, 800, 480, 400}};
    for (int i = 0; i < 40000; i++) {
        u32 kind = r.below(10);
        u32 w = r.one_in(3) ? 240 : 480;
        u32 hh = r.one_in(3) ? 800 : 400;
        u32 f = !r.one_in(8);
        PAddr base = 0x18000000 + (r.one_in(6) ? 0x200000 : 0);
        PAddr a = base + (r.one_in(3) ? w * 8 * (f ? 4 : 2) * r.below(r.one_in(2) ? 51 : 12) : 0);
        u32 st = r.one_in(6) ? w + 16 : w;
        auto s = mk(a, w, hh, st, f);
        if (kind < 3) {
            bool x = !r.one_in(4), y = r.one_in(2);
            h.add(p.NoteDisplayTransferSource(s, x, y));
        } else if (kind == 3)
            h.add(p.NoteFullSizeUse(s));
        else {
            auto c = mk(base, w, r.one_in(2) ? 800 : 400, w, f);
            auto& v = vps[r.below(10)];
            Common::Rectangle<u32> vp{v[0], std::min(v[1], c.height), std::min(v[2], c.width), v[3]};
            if (vp.left > vp.right) vp.left = 0;
            auto d = p.EvaluateScale(c, vp);
            h.add(d.found | (d.found && d.half_x) << 1 | (d.found && d.half_y) << 2);
            h.hits += d.found && d.half_x;
        }
        if (i % 5000 == 4999) p.Reset();
    }
    done("down", h);
}
void scales() {
    Rng r{7};
    Hash h;
    ScalePolicy p;
    auto top = Common::ResolutionScale::FromSteps(16), bot = Common::ResolutionScale::FromSteps(6);
    using I = ScalePolicy::SurfaceInterval;
    const PAddr B = 0x18000000;
    std::array<Pica::FramebufferConfig, 2> sc{};
    std::memset(&sc, 0, sizeof sc);
    for (int i = 0; i < 60000; i++) {
        u32 k = r.below(20);
        if (k == 0) {
            u32 n = r.one_in(200) ? 700 : 1;
            bool with = r.one_in(3);
            if (with) {
                for (int s = 0; s < 2; s++) {
                    sc[s].stride = 720;
                    sc[s].height.Assign(s ? 320 : 400);
                    sc[s].address_left1 = B + 0x400000 + r.below(6) * 0x40000;
                    sc[s].address_left2 = r.one_in(3) ? 0 : B + 0x400000 + r.below(12) * 0x40000;
                    sc[s].address_right1 = r.below(2) * (B + 0x700000);
                    sc[s].address_right2 = 0;
                }
            }
            for (u32 q = 0; q < n; q++) p.TickFrame(with ? sc.data() : nullptr, top, bot);
        } else if (k < 4) {
            PAddr a = r.one_in(8) ? 0 : B + 0x400000 + r.below(20) * 0x20000;
            u32 by = r.one_in(8) ? 0 : 0x20000 + r.below(3) * 0x10000;
            p.NoteShownBuffer(a, by, r.below(2));
        } else if (k < 8) {
            PAddr a = B + 0x3F0000 + r.below(80) * 0x8000;
            u32 by = r.below(4) * 0x18000;
            int s = p.ScreenOfBuffer(I{a, a + by});
            h.add(s + 1);
            PAddr sa = B + r.below(20) * 0x40000 + r.below(4) * 0x2000;
            u32 sb = (1 + r.below(4)) * 0xC000;
            if (s >= 0) {
                p.NoteCopiedOut(I{sa, sa + sb}, s);
                h.hits++;
            }
        } else {
            PAddr a = B + r.below(20) * 0x40000;
            if (!r.one_in(4)) a = B + r.below(4) * 0x40000;
            u32 f = r.one_in(10);
            Common::Rectangle<s32> vp{0, 400, 240, 0};
            auto ar = vp;
            if (r.one_in(3)) {
                s32 x1 = r.below(3) * 8, y1 = r.below(8) * 40, x2 = r.below(260), y2 = r.below(420);
                u32 md = r.below(4);
                ar = ScalePolicy::DrawnArea(vp, static_cast<Pica::RasterizerRegs::ScissorMode>(md), x1, y1, x2, y2);
            }
            auto& u = p.NoteTargetUse(a, 240, 400, f, ar, vp,
                                      [&] { return I{a + u32(ar.bottom) * 480, a + u32(ar.top) * 480}; });
            auto s = p.ScaleOf(u, top, bot);
            h.add(s.Steps());
            h.hits += s == bot;
        }
    }
    done("scales", h);
}
void pace() {
    Rng r{8};
    Hash h;
    PacingPolicy p;
    for (int i = 0; i < 40000; i++) {
        PAddr a = r.below(7) * 0x10000;
        switch (r.below(8)) {
            case 0:
                p.NoteShown(a);
                break;
            case 1:
                p.EndPeriod();
                h.add(p.HasHeld() ? p.HeldDelay() : 0);
                if (p.HasHeld())
                    p.ReleaseHeld();
                else
                    p.ClearFilled();
                break;
            case 2:
                if (r.one_in(40)) p.ResetTransient();
                break;
            default: {
                PAddr o = a + r.below(3) * 0x4000 - 0x4000 * r.below(2);
                if (o > 0x80000000) o = 0;
                PAddr t = p.FindShownTarget(o, 0x8000, 0xC000);
                h.add(t);
                if (p.ShouldHold(t, true)) {
                    h.hits++;
                    p.Hold(t, i);
                } else
                    p.NoteFilled(t);
            }
        }
    }
    done("pace", h);
}
void reso() {
    Rng r{9};
    Hash h;
    ResolutionPolicy p;
    u32 red = 0;
    bool costs = false;
    auto now = std::chrono::steady_clock::time_point{};
    u64 gf = 0;
    u32 mood = 0;
    auto asked = Common::ResolutionScale::FromSteps(20);
    bool gov = true, mod = true;
    double lim = 1.0;
    for (int i = 0; i < 900000; i++) {
        if (i % 600 == 0) {
            mood = r.below(5);
            if (r.one_in(12)) asked = Common::ResolutionScale::FromSteps(4 + r.below(40));
            gov = !r.one_in(12);
            mod = !r.one_in(4);
            const double ls[] = {1.0, 0.5, 2.0, 0.0};
            lim = r.one_in(8) ? ls[r.below(4)] : 1.0;
        }
        if (i % 20000 == 0) mood = 4;
        now += std::chrono::nanoseconds(16'600'000 + r.below(200'000));
        u32 busy = mood == 0   ? 16'200'000
                   : mood == 1 ? 14'500'000
                   : mood == 2 ? 6'000'000
                   : mood == 3 ? 9'000'000
                               : 2'000'000;
        if (i / 20000 % 3 == 1) {
            mood = mood == 4 ? 1 : mood;
        }
        if (r.one_in(40000)) p.CloseWindow();
        u32 wait = r.below(mood < 2 ? 5'000'000 : mood == 3 ? 3'200'000 : 1'000'000);
        p.NoteGpuWait(std::chrono::nanoseconds(wait));
        u32 bj = r.below(300'000);
        u32 wk = (mood == 0 ? 16'800 : 16'000) + r.below(400);
        gf += r.below(8) != 0;
        ResolutionPolicy::WindowMetrics m{};
        if (p.AccumulateVBlank(now, std::chrono::nanoseconds(busy + bj), std::chrono::microseconds(wk),
                               std::chrono::microseconds(16'743), gf, lim, m)) {
            h.f(m.load);
            h.f(m.waited);
            h.f(m.frame_rate);
            h.add(m.behind);
            auto d = p.EvaluateWindow(m, asked, red, gov, mod, costs, lim);
            costs = d.model_costs_frames;
            red = d.reduction;
            h.add(d.model_changed | d.model_costs_frames << 1 | u32(d.scale_action) << 2 | d.reduction << 4);
            h.add(p.RaisePatience());
            h.hits += d.scale_action != ResolutionPolicy::ScaleAction::None;
        }
    }
    done("reso", h);
}
void front() {
    Rng r{10};
    Hash h;
    using P = FrontBufferPacingPolicy;
    P p;
    s64 now = 1'000'000'000, anchor = now;
    const s64 per[] = {16'666'667, 16'602'000, 16'949'153, 20'000'000, 8'333'333, 30'000'000};
    const double mx[] = {120, 144, 60, 90, 240, 480};
    s64 period = per[0];
    bool mainw = true;
    double maxhz = 120;
    s64 fence = now;
    for (int i = 0; i < 60000; i++) {
        if (i % 3000 == 0) {
            p.Reset();
            period = r.one_in(2) ? per[0] : per[r.below(6)];
            maxhz = r.one_in(2) ? 120 : mx[r.below(6)];
            mainw = r.one_in(2);
        }
        now += period - 1'000'000 + r.below(r.one_in(20) ? 40'000'000 : 2'000'000);
        if (r.one_in(4)) anchor = now - s64(r.below(40'000'000)) + 10'000'000;
        P::EligibilityInputs in{};
        in.enabled = !r.one_in(40);
        in.is_main_window = mainw;
        in.is_low_refresh_rate = r.one_in(40);
        in.is_vsync_enabled = !r.one_in(40);
        in.frame_limit_percent = r.one_in(40) ? 200 : 100;
        in.active_period_ns = period;
        in.active_refresh_hz = 1e9 / double(period);
        in.max_supported_refresh_hz = maxhz;
        in.platform_supported = !r.one_in(40);
        in.src_width = r.one_in(20) ? 1920 : 320;
        in.src_height = r.one_in(3) ? 960 : 240;
        auto e = p.EvaluateEligibility(in);
        h.add(e.allow);
        h.add(e.safe_start_ns);
        h.add(e.safe_end_ns);
        h.add(e.idle_porch_ns);
        if (e.allow) {
            auto c =
                p.ComputeCopySchedule(now, anchor, period, e.safe_start_ns, e.safe_end_ns, mainw ? 0 : e.idle_porch_ns);
            h.add(c.sleep_until_ns);
            h.add(c.target_cycle_base_ns);
            h.add(c.target_vsync_ns);
            h.add(c.deferred_for_monotonic_slot);
            h.hits += c.deferred_for_monotonic_slot;
            s64 dn = c.sleep_until_ns + r.below(r.one_in(3) ? 9'000'000 : 3'000'000);
            auto f = p.RecordCopyComplete(dn, c.target_vsync_ns, c.sleep_until_ns - now);
            h.add(f.margin_ns);
            h.add(f.effective_pacer_margin_ns);
            h.add(f.wrapped | f.should_fallback << 1);
        }
        auto s = p.StepSecondaryFrame();
        h.add(s.send_probe | s.timed_out_fallback << 1);
        if (s.send_probe || r.one_in(60)) {
            fence += s64(period) * r.below(320) + r.below(200'000) - (r.one_in(9) ? 2'000'000 : 0);
            auto k = p.RecordSecondaryReleaseFence(r.one_in(20) ? 0 : fence, r.one_in(3) ? 0 : period);
            h.add(k.anchor_ns);
            h.add(k.period_ns);
            h.add(k.locked);
        }
    }
    done("front", h);
}
void lat() {
    Rng r{11};
    Hash h;
    LowLatencyPacingPolicy p;
    for (int i = 0; i < 60000; i++) {
        if (i % 5000 == 0) p.Reset();
        s64 need = s64(r.below(24'000'000)) - 1'000'000;
        bool hm = !r.one_in(8);
        bool miss = r.one_in(i / 5000 % 2 ? 200 : 20);
        p.NoteDisplayed(need, hm, miss);
        if (r.one_in(300)) p.NoteSlip();
        double per = 1e9 / (60 + r.below(3) * 30), st = r.one_in(3) ? per * 2 : per;
        bool hr = !r.one_in(5);
        s64 fl = r.below(20'000'000), fw = s64(r.below(9'000'000)) - 1'000'000;
        auto t = p.ComputeTargets(per, st, hr, fl, fw);
        h.add(t.wanted_lead_ns);
        h.add(t.needed_lead_ns);
        h.add(t.most_lead_ns);
        h.add(t.most_queued_ahead_ns);
        h.add(p.MissBackoffNs());
        h.add(p.SampleCount());
        h.hits += t.wanted_lead_ns < t.most_lead_ns;
    }
    done("lat", h);
}
int main(int c, char** v) {
    std::string s = c > 1 ? v[1] : "";
#define R(n) \
    if (s.empty() || s == #n) n();
    R(blur) R(filter) R(cull) R(small) R(late) R(down) R(scales) R(pace) R(reso) R(front) R(lat)
}
