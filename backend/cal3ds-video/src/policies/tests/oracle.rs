// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: random calls, and what the C++ made of the same ones. `oracle.cpp` beside this folder
//! wrote the hashes, which are FNV-1a over all answers.

use super::*;

/// SplitMix64, the same as in the oracle.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % u64::from(n)) as u32
    }
    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u32) as usize]
    }
}
struct Hash(u64);
impl Hash {
    const NEW: Self = Self(0xCBF2_9CE4_8422_2325);
    fn add(&mut self, value: impl TryInto<i128>) {
        let value = value.try_into().unwrap_or_default() as u64;
        for byte in value.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
        }
    }
}

#[test]
fn small_buffers() {
    fn any(rng: &mut Rng) -> BlurBuffer {
        let addr = PAddr(rng.below(24) * 0x1000);
        let width = if rng.one_in(8) { rng.pick(&[64, 128, 0, 256]) } else { 64 };
        let height = if rng.one_in(8) { rng.pick(&[64, 128, 256, 32]) } else { 64 };
        BlurBuffer { addr, width, height }
    }
    let (mut rng, mut hash, mut frame) = (Rng(4), Hash::NEW, 1);
    let (mut blur, mut stepped) = (BlurTargets::default(), TexelSteppedBuffers::default());
    for _ in 0..60000 {
        if rng.one_in(6) {
            let most = if rng.one_in(10) { 12 } else { 2 };
            frame += 1 + u64::from(rng.below(most));
        }
        let at = if rng.one_in(30) && frame > 3 { frame - 2 } else { frame };
        let (buffer, other) = (any(&mut rng), any(&mut rng));
        let depth = rng.one_in(12);
        match rng.below(6) {
            0 => {
                let (source, target) = blur.note_pair(buffer, other, at);
                hash.add(source);
                hash.add(target);
            }
            1 => hash.add(blur.note_framebuffer(buffer, depth, at)),
            2 => hash.add(blur.is_native(buffer, at)),
            3 => hash.add(stepped.note(buffer, at)),
            4 => {
                if depth {
                    stepped.note_depth_use(buffer, at);
                }
                hash.add(stepped.is_tracked(buffer, at));
            }
            _ => {
                let copy = TiledCopy {
                    target: buffer,
                    source_is_native: rng.one_in(6),
                    target_is_tiled: !rng.one_in(6),
                    target_levels: 1 + u32::from(rng.one_in(6)),
                    output_gap: u32::from(rng.one_in(6)) * 16,
                };
                hash.add(stepped.averages(&copy, at));
            }
        }
    }
    assert_eq!(hash.0, 0xCD5D_B837_CB72_C865);
}

#[test]
fn late_readback() {
    let (mut rng, mut hash, mut frame) = (Rng(5), Hash::NEW, 0);
    let mut reads = LateReadback::default();
    for i in 0..20000 {
        if rng.one_in(12) {
            let most = if rng.one_in(12) { 8 } else { 2 };
            frame += 1 + u64::from(rng.below(most));
        }
        if i % 4000 == 3999 {
            reads = LateReadback::default();
        }
        let addresses = if rng.one_in(9) { 40 } else { 9 };
        let addr = PAddr(rng.below(addresses) * 0x100);
        hash.add(match reads.note_read(addr, 64 << rng.below(2), frame) {
            ReadTiming::Waits => 0,
            ReadTiming::Late => 1,
            ReadTiming::BecomesLate => 2,
        });
        if i % 100 == 0 {
            for (slot, addr, size) in reads.late() {
                hash.add(slot as u64);
                hash.add(addr.0);
                hash.add(size);
            }
        }
    }
    assert_eq!(hash.0, 0x7411_89B5_570F_CE2D);
}

#[test]
fn downscaled_targets() {
    // Left, top, right and bottom.
    const VIEWPORTS: [[u32; 4]; 10] = [
        [0, 400, 240, 0],
        [0, 320, 240, 0],
        [0, 800, 480, 0],
        [0, 400, 480, 0],
        [0, 800, 240, 400],
        [240, 400, 480, 0],
        [0, 16, 16, 0],
        [8, 8, 8, 8],
        [0, 200, 240, 0],
        [0, 800, 480, 400],
    ];
    let (mut rng, mut hash) = (Rng(6), Hash::NEW);
    // By the rule of the C++, not the one that is shipped.
    let mut targets = DownscaledTargets::new(1);
    let surface = |addr, width, height, stride, wide: bool| {
        let format = if wide { PixelFormat::Rgba8 } else { PixelFormat::Rgb565 };
        let mut params = SurfaceParams { format, ..surface(addr, width, height, stride) };
        params.update();
        params
    };
    for i in 0..40000 {
        let kind = rng.below(10);
        let width = if rng.one_in(3) { 240 } else { 480 };
        let height = if rng.one_in(3) { 800 } else { 400 };
        let wide = !rng.one_in(8);
        let base = 0x1800_0000 + if rng.one_in(6) { 0x20_0000 } else { 0 };
        let addr = if rng.one_in(3) {
            let rows = if rng.one_in(2) { 51 } else { 12 };
            base + width * 8 * if wide { 4 } else { 2 } * rng.below(rows)
        } else {
            base
        };
        let stride = if rng.one_in(6) { width + 16 } else { width };
        let source = surface(addr, width, height, stride, wide);
        match kind {
            0..3 => {
                let halved = (!rng.one_in(4), rng.one_in(2));
                hash.add(targets.note_transfer(&source, halved));
            }
            3 => hash.add(targets.note_full_size_use(&source)),
            _ => {
                let colour = surface(base, width, if rng.one_in(2) { 800 } else { 400 }, width, wide);
                let [mut left, top, right, bottom] = rng.pick(&VIEWPORTS);
                let (top, right) = (top.min(colour.height), right.min(colour.width));
                if left > right {
                    left = 0;
                }
                let halves = targets.halves(&colour, &Rect { left, top, right, bottom });
                hash.add(halves.map_or(0, |(x, y)| 1 | u32::from(x) << 1 | u32::from(y) << 2));
            }
        }
        if i % 5000 == 4999 {
            targets = DownscaledTargets::new(1);
        }
    }
    assert_eq!(hash.0, 0xFF92_7762_8387_B0E1);
}

#[test]
fn screen_scales() {
    const BASE: u32 = 0x1800_0000;
    let (top, bottom) = (ResolutionScale::from_steps(16), ResolutionScale::from_steps(6));
    let (mut rng, mut hash) = (Rng(7), Hash::NEW);
    let mut scales = ScreenScales::default();
    let mut screens = [FramebufferConfig::default(); 2];
    for _ in 0..60000 {
        match rng.below(20) {
            0 => {
                let frames = if rng.one_in(200) { 700 } else { 1 };
                let named = rng.one_in(3);
                if named {
                    for (config, height) in screens.iter_mut().zip([400, 320]) {
                        config.set_stride(720);
                        config.set_height(height);
                        config.set_address_left1(PAddr(BASE + 0x40_0000 + rng.below(6) * 0x4_0000));
                        let second = if rng.one_in(3) { 0 } else { BASE + 0x40_0000 + rng.below(12) * 0x4_0000 };
                        config.set_address_left2(PAddr(second));
                        config.set_address_right1(PAddr(rng.below(2) * (BASE + 0x70_0000)));
                    }
                }
                for _ in 0..frames {
                    scales.tick(named.then_some(&screens), top, bottom);
                }
            }
            1..4 => {
                let addr = if rng.one_in(8) { 0 } else { BASE + 0x40_0000 + rng.below(20) * 0x2_0000 };
                let bytes = if rng.one_in(8) { 0 } else { 0x2_0000 + rng.below(3) * 0x1_0000 };
                let screen = rng.pick(&[Screen::Top, Screen::Bottom]);
                scales.note_shown(PAddr(addr), bytes, screen);
            }
            4..8 => {
                let dest = BASE + 0x3F_0000 + rng.below(80) * 0x8000;
                let screen = scales.screen_of(&range(dest, dest + rng.below(4) * 0x1_8000));
                hash.add(screen.map_or(0, |screen| screen as u32 + 1));
                let source = BASE + rng.below(20) * 0x4_0000 + rng.below(4) * 0x2000;
                let bytes = (1 + rng.below(4)) * 0xC000;
                if let Some(screen) = screen {
                    scales.note_copied_out(&range(source, source + bytes), screen);
                }
            }
            _ => {
                let mut addr = BASE + rng.below(20) * 0x4_0000;
                if !rng.one_in(4) {
                    addr = BASE + rng.below(4) * 0x4_0000;
                }
                let format = rng.one_in(10).into();
                let viewport = Rect { left: 0, top: 400, right: 240, bottom: 0 };
                let mut area = viewport;
                if rng.one_in(3) {
                    let scissor =
                        [rng.below(3) * 8, rng.below(8) * 40, rng.below(260), rng.below(420)].map(|edge| edge as i32);
                    area = ScreenScales::drawn_area(viewport, ScissorMode(rng.below(4)), scissor);
                }
                let id = scales.note_use((PAddr(addr), 240, 400, format), area, viewport, || {
                    range(addr + area.bottom as u32 * 480, addr + area.top as u32 * 480)
                });
                hash.add(scales.scale_of(id, top, bottom).steps());
            }
        }
    }
    assert_eq!(hash.0, 0x38E8_4A0F_1C43_3435);
}

#[test]
fn render_pacing() {
    let (mut rng, mut hash) = (Rng(8), Hash::NEW);
    let mut pace = RenderPacing::default();
    for i in 0..40000 {
        let addr = rng.below(7) * 0x1_0000;
        match rng.below(8) {
            0 => pace.note_shown(PAddr(addr)),
            1 => {
                pace.end_period();
                let held = pace.release_held();
                if held.is_none() {
                    pace.clear_filled();
                }
                hash.add(held.unwrap_or(0));
            }
            2 => {
                if rng.one_in(40) {
                    pace.reset_transient();
                }
            }
            _ => {
                let output = (addr + rng.below(3) * 0x4000).wrapping_sub(0x4000 * rng.below(2));
                let output = if output > 0x8000_0000 { 0 } else { output };
                let target = pace.shown_target(PAddr(output), 0x8000, 0xC000);
                hash.add(target.unwrap_or_default().0);
                match target {
                    Some(buffer) if pace.should_hold(target) => pace.hold(buffer, i),
                    _ => pace.note_filled(target),
                }
            }
        }
    }
    assert_eq!(hash.0, 0x945D_271D_DC9A_83C1);
}

#[test]
fn dynamic_resolution() {
    let (mut rng, mut hash) = (Rng(9), Hash::NEW);
    let mut policy = DynamicResolution::default();
    let mut now = Instant::now();
    let mut state = Governor {
        asked: ResolutionScale::from_steps(20),
        reduction: 0,
        governs: true,
        models: true,
        model_costs_frames: false,
        speed_limit: 1.0,
    };
    let (mut mood, mut game_frames) = (0, 0);
    for i in 0..900_000 {
        if i % 600 == 0 {
            mood = rng.below(5);
            if rng.one_in(12) {
                state.asked = ResolutionScale::from_steps(4 + rng.below(40));
            }
            state.governs = !rng.one_in(12);
            state.models = !rng.one_in(4);
            state.speed_limit = if rng.one_in(8) { rng.pick(&[1.0, 0.5, 2.0, 0.0]) } else { 1.0 };
        }
        if i % 20000 == 0 {
            mood = 4;
        }
        now += Duration::from_nanos(u64::from(16_600_000 + rng.below(200_000)));
        let busy = [16_200_000, 14_500_000, 6_000_000, 9_000_000, 2_000_000][mood as usize];
        if i / 20000 % 3 == 1 && mood == 4 {
            mood = 1;
        }
        if rng.one_in(40000) {
            policy.close_window();
        }
        let most_wait = [5_000_000, 5_000_000, 1_000_000, 3_200_000, 1_000_000][mood as usize];
        policy.note_gpu_wait(Duration::from_nanos(rng.below(most_wait).into()));
        let busy = Duration::from_nanos((busy + rng.below(300_000)).into());
        let work = if mood == 0 { 16_800 } else { 16_000 } + rng.below(400);
        game_frames += u64::from(rng.below(8) != 0);
        let work = Duration::from_micros(work.into());
        let emulated = Duration::from_micros(16_743);
        let Some(load) = policy.vblank(now, busy, work, emulated, game_frames, state.speed_limit) else { continue };
        for part in [load.load, load.waited, load.frame_rate] {
            hash.add(part.to_bits());
        }
        hash.add(load.behind);
        let decision = policy.evaluate(&load, &state);
        (state.reduction, state.model_costs_frames) = (decision.reduction, decision.model_costs_frames);
        let change = decision.change.map_or(0, |change| change as u32 + 1);
        let model = u32::from(decision.model_changed) | u32::from(decision.model_costs_frames) << 1;
        hash.add(model | change << 2 | decision.reduction << 4);
        hash.add(policy.raise_patience());
    }
    assert_eq!(hash.0, 0x319F_281B_3A7B_9F3B);
}

#[test]
fn front_buffer_pacing() {
    const PERIODS: [i64; 6] = [PERIOD_60HZ, 16_602_000, 16_949_153, 20_000_000, 8_333_333, 30_000_000];
    let (mut rng, mut hash) = (Rng(10), Hash::NEW);
    let mut policy = FrontBufferPacing::default();
    let (mut now, mut anchor, mut fence) = (1_000 * MS, 1_000 * MS, 1_000 * MS);
    let (mut period, mut max_refresh_hz, mut is_main_window) = (PERIODS[0], 120.0, true);
    for i in 0..60000 {
        if i % 3000 == 0 {
            policy = FrontBufferPacing::default();
            period = if rng.one_in(2) { PERIODS[0] } else { rng.pick(&PERIODS) };
            max_refresh_hz = if rng.one_in(2) { 120.0 } else { rng.pick(&[120.0, 144.0, 60.0, 90.0, 240.0, 480.0]) };
            is_main_window = rng.one_in(2);
        }
        let jitter = if rng.one_in(20) { 40_000_000 } else { 2_000_000 };
        now += period - MS + i64::from(rng.below(jitter));
        if rng.one_in(4) {
            anchor = now - i64::from(rng.below(40_000_000)) + 10 * MS;
        }
        let display = Display {
            enabled: !rng.one_in(40),
            is_main_window,
            is_low_refresh_rate: rng.one_in(40),
            vsync: !rng.one_in(40),
            frame_limit_percent: if rng.one_in(40) { 200.0 } else { 100.0 },
            period_ns: period,
            refresh_hz: 1e9 / period as f64,
            max_refresh_hz,
            platform_supported: !rng.one_in(40),
            source: (if rng.one_in(20) { 1920 } else { 320 }, if rng.one_in(3) { 960 } else { 240 }),
        };
        let window = policy.idle_window(&display);
        hash.add(window.is_some());
        let IdleWindow { start_ns, end_ns, porch_ns } =
            window.unwrap_or(IdleWindow { start_ns: 0, end_ns: 0, porch_ns: 0 });
        [start_ns, end_ns, porch_ns].into_iter().for_each(|time| hash.add(time));
        if let Some(window) = window {
            let copy = policy.schedule(now, anchor, period, &window, if is_main_window { 0 } else { porch_ns });
            [copy.sleep_until_ns, copy.target_cycle_ns, copy.target_vsync_ns]
                .into_iter()
                .for_each(|time| hash.add(time));
            hash.add(copy.deferred);
            let most = if rng.one_in(3) { 9_000_000 } else { 3_000_000 };
            let done = copy.sleep_until_ns + i64::from(rng.below(most));
            let copied = policy.note_copied(done, copy.target_vsync_ns, copy.sleep_until_ns - now);
            hash.add(copied.margin_ns);
            hash.add(copied.pacer_margin_ns);
            hash.add(u32::from(copied.wrapped) | u32::from(copied.fall_back) << 1);
        }
        let probe = policy.step_secondary();
        hash.add(u32::from(probe.send) | u32::from(probe.timed_out) << 1);
        if probe.send || rng.one_in(60) {
            fence += period * i64::from(rng.below(320)) + i64::from(rng.below(200_000));
            fence -= if rng.one_in(9) { 2 * MS } else { 0 };
            let told = if rng.one_in(20) { 0 } else { fence };
            let clock = policy.note_release_fence(told, if rng.one_in(3) { 0 } else { period });
            hash.add(clock.anchor_ns);
            hash.add(clock.period_ns);
            hash.add(clock.locked);
        }
    }
    assert_eq!(hash.0, 0xCD22_6CA8_81E6_A29F);
}

#[test]
fn low_latency_pacing() {
    let (mut rng, mut hash) = (Rng(11), Hash::NEW);
    let mut policy = LowLatencyPacing::default();
    for i in 0..60000 {
        if i % 5000 == 0 {
            policy = LowLatencyPacing::default();
        }
        let need = i64::from(rng.below(24_000_000)) - MS;
        let reported = !rng.one_in(8);
        let missed = rng.one_in(if i / 5000 % 2 == 1 { 200 } else { 20 });
        policy.note_displayed(reported.then_some(need), missed);
        if rng.one_in(300) {
            policy.note_slip();
        }
        let period = 1e9 / f64::from(60 + rng.below(3) * 30);
        let step = if rng.one_in(3) { period * 2.0 } else { period };
        let has_reports = !rng.one_in(5);
        let fallback = (rng.below(20_000_000).into(), i64::from(rng.below(9_000_000)) - MS);
        let targets = policy.targets(period, step, has_reports, fallback);
        hash.add(targets.wanted_lead_ns);
        hash.add(targets.needed_lead_ns);
        hash.add(targets.most_lead_ns);
        hash.add(targets.most_queued_ahead_ns);
        hash.add(policy.backoff_ns());
        hash.add(policy.samples());
    }
    assert_eq!(hash.0, 0xDF1D_E3C8_2CC1_1C6A);
}
