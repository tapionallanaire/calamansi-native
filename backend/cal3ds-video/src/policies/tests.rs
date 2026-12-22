// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: the cases of `renderer_policies.cpp` and `low_latency_policies.cpp`.

mod oracle;

use super::*;
use crate::surface::{Interval, PixelFormat, SurfaceParams};
use cal3ds_api::PAddr;
use cal3ds_common::math::{Rect, ResolutionScale};
use cal3ds_pica::policies::BlurBuffer;
use cal3ds_pica::regs::{FramebufferConfig, ScissorMode};
use std::time::{Duration, Instant};

const MS: i64 = 1_000_000;
const PERIOD_60HZ: i64 = 16_666_667;

fn buffer(addr: u32, width: u32, height: u32) -> BlurBuffer {
    BlurBuffer { addr: PAddr(addr), width, height }
}
fn range(start: u32, end: u32) -> Interval {
    PAddr(start)..PAddr(end)
}

#[test]
fn blur_targets_are_remembered_for_eight_vblanks() {
    let mut targets = BlurTargets::default();
    let (source, target) = (buffer(0x1840_0100, 64, 64), buffer(0x1840_4180, 64, 64));
    assert_eq!(targets.note_pair(source, target, 10), (true, true));
    assert_eq!(targets.note_pair(source, target, 11), (false, false));
    assert!(targets.is_native(source, 11));
    assert!(targets.is_native(target, 19) && !targets.is_native(target, 20));
    // A frame before the one that was noted.
    assert!(!targets.is_native(target, 10));

    // With depth it is no blur target any more, whatever comes after.
    assert!(targets.note_framebuffer(source, false, 11));
    assert!(!targets.note_framebuffer(source, true, 11));
    targets.note_pair(source, target, 12);
    assert!(!targets.note_framebuffer(source, false, 12) && !targets.is_native(source, 12));
    assert!(targets.note_framebuffer(target, false, 12));
}

#[test]
fn blur_targets_make_room() {
    let mut targets = BlurTargets::default();
    let at = |i: u32| buffer(0x1840_0000 + i * 0x1000, 64, 64);
    assert_eq!(targets.note_pair(buffer(0x1800_0000, 256, 512), at(0), 1), (false, false));
    assert!(!targets.is_native(at(0), 1));
    for i in 0..16 {
        targets.note_pair(at(i), at(i), 100);
    }
    assert!((0..16).all(|i| targets.is_native(at(i), 101)));
    // The first of those that are equally old goes.
    assert_eq!(targets.note_pair(at(16), at(16), 101), (true, false));
    let left: Vec<u32> = (0..17).filter(|&i| targets.is_native(at(i), 101)).collect();
    assert_eq!(left, (1..17).collect::<Vec<_>>());
}

#[test]
fn texel_stepped_buffers() {
    let mut buffers = TexelSteppedBuffers::default();
    let atlas = buffer(0x1841_2000, 128, 128);
    assert!(buffers.note(atlas, 10) && !buffers.note(atlas, 12));
    let copy =
        TiledCopy { target: atlas, target_is_tiled: true, target_levels: 1, output_gap: 0, source_is_native: false };
    assert!(buffers.averages(&copy, 12));
    assert!(!buffers.averages(&TiledCopy { source_is_native: true, ..copy }, 12));
    assert!(!buffers.averages(&TiledCopy { target_is_tiled: false, ..copy }, 12));
    assert!(!buffers.averages(&TiledCopy { target_levels: 2, ..copy }, 12));
    assert!(!buffers.averages(&TiledCopy { output_gap: 64, ..copy }, 12));
    for refused in [buffer(0x1800_0000, 240, 400), buffer(0x1842_0000, 0, 128), buffer(0, 128, 128)] {
        assert!(!buffers.note(refused, 12) && !buffers.is_tracked(refused, 12));
    }
    assert!(buffers.is_tracked(atlas, 20) && !buffers.is_tracked(atlas, 21));

    buffers.note_depth_use(atlas, 21); // Too late to count.
    buffers.note(atlas, 22);
    assert!(buffers.is_tracked(atlas, 22));
    buffers.note_depth_use(atlas, 22);
    assert!(!buffers.note(atlas, 23) && !buffers.averages(&copy, 23));
}

#[test]
fn late_readback() {
    assert!(LateReadback::is_eligible(16, 16, 1));
    assert!(!LateReadback::is_eligible(32, 32, 1) && !LateReadback::is_eligible(8, 8, 2));
    assert!(!LateReadback::is_eligible(0x1_0000, 0x1_0000, 1));

    let mut reads = LateReadback::default();
    let addr = PAddr(0x1805_0000);
    let mut read = |frame| reads.note_read(addr, 1024, frame);
    // The gap is too long, so the streak starts at 10. A second read in a frame does not count.
    for frame in [1, 10, 11, 12, 13, 14, 15, 16, 16] {
        assert_eq!(read(frame), ReadTiming::Waits, "{frame}");
    }
    assert_eq!([read(17), read(17), read(18)], [ReadTiming::BecomesLate, ReadTiming::Late, ReadTiming::Late]);
    // After a pause it waits again, and then it is not news.
    assert_eq!(read(100), ReadTiming::Waits);
    assert_eq!((101..108).map(read).last(), Some(ReadTiming::Late));
    assert_eq!(reads.late().collect::<Vec<_>>(), [(0, addr, 1024)]);

    for i in 1..LateReadback::MAX_ENTRIES as u32 {
        reads.note_read(addr, i, 200);
    }
    let mut one_too_many = (200..300).map(|frame| reads.note_read(PAddr(0), 4, frame));
    assert!(one_too_many.all(|timing| timing == ReadTiming::Waits));
}

fn surface(addr: u32, width: u32, height: u32, stride: u32) -> SurfaceParams {
    let mut params = SurfaceParams {
        addr: PAddr(addr),
        width,
        height,
        stride,
        is_tiled: true,
        format: PixelFormat::Rgba8,
        ..Default::default()
    };
    params.update();
    params
}
fn viewport(width: u32, height: u32) -> Rect<u32> {
    Rect { left: 0, top: height, right: width, bottom: 0 }
}

#[test]
fn downscaled_targets() {
    let mut targets = DownscaledTargets::new(1);
    let target = surface(0x1800_0000, 480, 400, 480);
    let (full, small) = (viewport(480, 400), viewport(240, 320));
    assert_eq!(targets.halves(&target, &full), None);
    assert!(!targets.note_full_size_use(&target) && targets.is_empty());

    assert!(targets.note_transfer(&target, (true, false)));
    assert!(!targets.is_empty());
    assert!(!targets.note_transfer(&target, (true, false)));
    assert_eq!(targets.halves(&target, &full), Some((true, false)));
    // Another stride is something else at the same place (Luigi's Mansion 2).
    assert!(!targets.note_full_size_use(&surface(0x1800_0000, 240, 320, 240)));
    assert_eq!(targets.halves(&target, &viewport(0, 0)), None);

    // The picture in the small viewport is shown in full size, but not that in the large one (Majora's Mask 3D).
    assert!(targets.note_transfer(&target, (true, true)));
    assert_eq!(targets.halves(&target, &small), Some((true, true)));
    assert!(targets.note_full_size_use(&target) && !targets.note_full_size_use(&target));
    assert_eq!(targets.halves(&target, &small), Some((false, false)));
    assert_eq!(targets.halves(&target, &full), Some((true, true)));

    // The ninth target takes the place of the first.
    for i in 1..=8 {
        assert!(targets.note_transfer(&surface(0x1800_0000 + i * 0x10_0000, 480, 400, 480), (false, true)));
    }
    assert_eq!(targets.halves(&target, &full), None);
}

/// Fire Emblem Fates shrinks its scene for a blur, goes on drawing over it, and shows that in full size.
#[test]
fn a_picture_that_goes_on_after_it_was_shrunk_is_not_halved() {
    let halved_draws = |mut targets: DownscaledTargets| {
        let target = surface(0x1800_0000, 256, 400, 256);
        let (top, bottom) = (viewport(240, 400), viewport(240, 320));
        let mut halved = 0;
        for _ in 0..10 {
            let mut draw = |targets: &mut DownscaledTargets, viewport, count| {
                for _ in 0..count {
                    halved +=
                        u32::from(targets.halves(&target, viewport).is_some_and(|halves| halves != (false, false)));
                }
            };
            draw(&mut targets, &bottom, 8);
            targets.note_transfer(&surface(0x1801_4000, 240, 320, 256), (false, false));
            draw(&mut targets, &top, 25);
            targets.note_transfer(&target, (true, true));
            draw(&mut targets, &top, 11);
            for _ in 0..2 {
                targets.note_transfer(&surface(0x1800_0000, 240, 400, 256), (false, false));
            }
        }
        halved
    };
    assert_eq!(halved_draws(DownscaledTargets::default()), 0);
    // What the C++ does: all that is drawn after the shrinking.
    assert_eq!(halved_draws(DownscaledTargets::new(1)), 110);
}

#[test]
fn a_target_that_is_always_shrunk_is_halved_after_two_pictures() {
    let mut targets = DownscaledTargets::default();
    let (target, full) = (surface(0x1800_0000, 480, 400, 480), viewport(480, 400));
    let mut picture = |halved, is_shown| {
        let halves = targets.halves(&target, &full);
        targets.note_transfer(&target, halved);
        if is_shown {
            targets.note_full_size_use(&target);
        }
        halves
    };
    let (x, both, none) = ((true, false), (true, true), (false, false));
    assert_eq!([0; 4].map(|_| picture(x, false)), [None, Some(none), Some(x), Some(x)]);
    // Each axis by itself.
    assert_eq!([0; 3].map(|_| picture(both, false)), [Some(x), Some(x), Some(both)]);
    // One use at full size, and it takes two again.
    assert_eq!(picture(both, true), Some(both));
    assert_eq!([0; 3].map(|_| picture(both, false)), [Some(none), Some(none), Some(both)]);
}

const TOP_SCALE: ResolutionScale = ResolutionScale::whole(4);
const BOTTOM_SCALE: ResolutionScale = ResolutionScale::ONE;

#[test]
fn screens_of_a_shared_target() {
    let mut scales = ScreenScales::default();
    let rows = range(0x1800_0000, 0x1804_B000);
    let area = Rect { left: 0, top: 320, right: 240, bottom: 0 };
    scales.note_shown(PAddr(0x1810_0000), 240 * 400 * 3, Screen::Top);
    scales.note_shown(PAddr(0x1820_0000), 240 * 320 * 3, Screen::Bottom);
    let screen = |addr| scales.screen_of(&range(addr, addr + 1));
    let found = [0x1810_0000, 0x1820_0000, 0x1830_0000].map(screen);
    assert_eq!(found, [Some(Screen::Top), Some(Screen::Bottom), None]);

    let draw = |scales: &mut ScreenScales, area: Rect<i32>, rows: &Interval| {
        let viewport = Rect { left: 0, top: 320, right: 240, bottom: 0 };
        scales.note_use((PAddr(0x1800_0000), 240, 320, 0), area, viewport, || rows.clone())
    };
    let first = draw(&mut scales, area, &rows);
    assert_eq!(scales.scale_of(first, TOP_SCALE, BOTTOM_SCALE), TOP_SCALE);
    scales.note_copied_out(&rows, Screen::Bottom);
    assert_eq!(scales.scale_of(first, TOP_SCALE, BOTTOM_SCALE), BOTTOM_SCALE);

    scales.tick(None, TOP_SCALE, BOTTOM_SCALE);
    let steady = draw(&mut scales, area, &rows);
    scales.note_copied_out(&rows, Screen::Bottom);
    assert_eq!(scales.scale_of(steady, TOP_SCALE, BOTTOM_SCALE), BOTTOM_SCALE);
    // A part of the picture is for the same screen.
    let part = Rect { left: 16, top: 200, right: 200, bottom: 16 };
    let part = draw(&mut scales, part, &range(0x1800_2000, 0x1803_0000));
    assert_eq!(scales.scale_of(part, TOP_SCALE, BOTTOM_SCALE), BOTTOM_SCALE);
    assert_eq!(scales.scale_of(part, TOP_SCALE, TOP_SCALE), TOP_SCALE);

    for _ in 0..30 {
        scales.tick(None, TOP_SCALE, BOTTOM_SCALE);
    }
    let known = draw(&mut scales, area, &rows);
    assert_eq!(scales.scale_of(known, TOP_SCALE, BOTTOM_SCALE), BOTTOM_SCALE);
    scales.tick(None, TOP_SCALE, BOTTOM_SCALE);
    let known = draw(&mut scales, area, &rows);
    assert_eq!(scales.scale_of(known, TOP_SCALE, BOTTOM_SCALE), TOP_SCALE);

    scales.note_pixels_between_scales(1_500_000);
    let report = scales.report(TOP_SCALE, BOTTOM_SCALE);
    assert!(report.contains("top screen at 4x, bottom screen at 1x; 2 pictures"), "{report}");
    assert!(report.contains("1.50 M host pixels"), "{report}");
    let steady = "18000000 240x320 area 0,0-240,320: 3 draws, at 4x, copied to the top screen never and to the bottom \
                  screen 31 frames ago, drawn after a copy to the bottom screen";
    assert!(report.contains(steady), "{report}");
}

#[test]
fn transfers_that_start_before_the_rows_on_display() {
    let mut scales = ScreenScales::default();
    // New Super Mario Bros. 2 copies 256x416, 16 rows before the 400 that the top screen shows, right beside a buffer of
    // the bottom one.
    scales.note_shown(PAddr(0x1800_2000), 0x32000, Screen::Top);
    scales.note_shown(PAddr(0x1803_6000), 0x32000, Screen::Top);
    scales.note_shown(PAddr(0x1806_8000), 0x28000, Screen::Bottom);
    let (top, bottom) = (range(0x1800_0000, 0x1803_4000), range(0x1806_8000, 0x1809_0000));
    assert_eq!(scales.screen_of(&range(0x1803_4000, 0x1806_8000)), Some(Screen::Top));

    // The picture of the top screen goes there, and then a part of it to the bottom one, without a draw between.
    let area = Rect { left: 0, top: 400, right: 240, bottom: 0 };
    for _ in 0..5 {
        let target = (PAddr(0x180B_8000), 256, 416, 3);
        let id = scales.note_use(target, area, area, || range(0x180B_A000, 0x180E_BF00));
        assert_eq!(scales.scale_of(id, TOP_SCALE, BOTTOM_SCALE), TOP_SCALE);
        for (source, dest, screen) in [
            (range(0x180B_8000, 0x180E_C000), &top, Screen::Top),
            (range(0x180C_4000, 0x180E_C000), &bottom, Screen::Bottom),
        ] {
            assert_eq!(scales.screen_of(dest), Some(screen));
            scales.note_copied_out(&source, screen);
        }
        assert_eq!(scales.scale_of(id, TOP_SCALE, BOTTOM_SCALE), TOP_SCALE);
        scales.tick(None, TOP_SCALE, BOTTOM_SCALE);
    }
}

#[test]
fn drawn_area_is_cut_by_the_scissor() {
    let whole = Rect { left: 0, top: 400, right: 240, bottom: 0 };
    let area = |mode, scissor| ScreenScales::drawn_area(whole, mode, scissor);
    // Super Mario 3D Land: rows of the bottom screen in a viewport of the top one. The last row and column are included.
    let cut = Rect { left: 0, top: 320, right: 100, bottom: 80 };
    assert_eq!(area(ScissorMode::INCLUDE, [0, 80, 99, 319]), cut);
    assert_eq!(area(ScissorMode::EXCLUDE, [0, 80, 99, 319]), whole);
    assert_eq!(area(ScissorMode::INCLUDE, [240, 0, 300, 400]), whole);
}

#[test]
fn render_pacing() {
    let mut pace = RenderPacing::default();
    let buffers = [PAddr(0x1800_0000), PAddr(0x1810_0000)];
    buffers.iter().for_each(|&buffer| pace.note_shown(buffer));
    let size = 240 * 400 * 3;
    let [first, second] = buffers.map(|buffer| pace.shown_target(buffer, size, size));
    assert_eq!([first, second], buffers.map(Some));
    assert_eq!(pace.shown_target(PAddr(0x1840_0000), size, size), None);
    assert_eq!(pace.shown_target(PAddr(0), u32::MAX, size), None);

    // It takes some periods with two pictures.
    for _ in 0..RenderPacing::PERIODS_AHEAD {
        pace.note_filled(first);
        assert!(!pace.should_hold(second));
        pace.note_filled(second);
        pace.end_period();
        pace.clear_filled();
    }
    assert!(!pace.should_hold(second), "the first picture of a period");
    pace.note_filled(first);
    assert!(!pace.should_hold(first) && !pace.should_hold(None));
    assert!(pace.should_hold(second));
    pace.hold(buffers[1], 12345);
    pace.reset_transient(); // Does nothing now.
    assert!(pace.has_held() && !pace.should_hold(first));
    pace.end_period();
    assert_eq!((pace.release_held(), pace.release_held()), (Some(12345), None));
    // What was held is the first picture of this period.
    assert!(pace.should_hold(first));

    pace.reset_transient();
    pace.note_filled(first);
    assert!(!pace.should_hold(second));
    assert!(pace.mark_reported() && !pace.mark_reported());
}

const HOT: GpuLoad = GpuLoad { load: 0.96, waited: 0.25, frame_rate: 0.9, behind: true };
const COOL: GpuLoad = GpuLoad { load: 0.30, waited: 0.0, frame_rate: 1.0, behind: false };

#[test]
fn dynamic_resolution() {
    let mut policy = DynamicResolution::default();
    let mut now = Governor {
        asked: ResolutionScale::whole(4),
        reduction: 0,
        governs: true,
        models: true,
        model_costs_frames: false,
        speed_limit: 1.0,
    };
    let mut run = |now: &mut Governor, load: &GpuLoad, windows: usize| {
        let changes: Vec<_> = (0..windows)
            .map(|_| {
                let decision = policy.evaluate(load, now);
                (now.reduction, now.model_costs_frames) = (decision.reduction, decision.model_costs_frames);
                decision.change
            })
            .collect();
        (changes, policy.raise_patience())
    };

    assert_eq!(run(&mut now, &HOT, 2).0, [None; 2]);
    assert!(now.model_costs_frames);
    assert_eq!(run(&mut now, &HOT, 1).0, [Some(ScaleChange::Lowered)]);
    assert_eq!(now.reduction, 1);
    // Two windows to settle, ten with room.
    assert_eq!(run(&mut now, &COOL, 11).0, [None; 11]);
    assert_eq!(run(&mut now, &COOL, 1).0, [Some(ScaleChange::RaisedRoom)]);
    assert_eq!((now.reduction, now.model_costs_frames), (0, false));
    // That was wrong, so the next try takes twice as long.
    now.models = false;
    let (changes, patience) = run(&mut now, &HOT, 5);
    assert_eq!((changes.last(), patience), (Some(&Some(ScaleChange::Lowered)), 120));

    // As busy as it can be without being in the way: only a try.
    let busy = GpuLoad { load: 0.8, ..COOL };
    let (changes, _) = run(&mut now, &busy, 2 + 120);
    assert_eq!(changes.iter().position(Option::is_some), Some(121));
    assert_eq!(changes[121], Some(ScaleChange::RaisedTry));
    // A raise that lasts makes the next one easy again.
    assert_eq!(run(&mut now, &busy, 2 + 39).1, 120);
    assert_eq!(run(&mut now, &busy, 1).1, DynamicResolution::CALM_WINDOWS);

    now.reduction = 9;
    let stay = policy.evaluate(&HOT, &Governor { speed_limit: 2.0, ..now });
    assert_eq!((stay.reduction, stay.change), (2, None));
    assert_eq!(policy.evaluate(&HOT, &Governor { governs: false, ..now }).reduction, 0);
}

#[test]
fn reductions_of_a_scale() {
    let most = [1.0, 1.5, 2.0, 2.25, 3.0, 4.0, 4.75, 5.0, 6.0]
        .map(|factor| DynamicResolution::most_reduction(ResolutionScale::from_factor(factor)));
    assert_eq!(most, [0, 0, 0, 1, 1, 2, 2, 2, 3]);
    assert_eq!(DynamicResolution::reduced(ResolutionScale::from_factor(4.75), 2).factor(), 2.75);
}

#[test]
fn gpu_load_of_a_window() {
    let mut policy = DynamicResolution::default();
    let start = Instant::now();
    let frame = Duration::from_millis(16);
    let vblank = |policy: &mut DynamicResolution, i: u32, work: u64| {
        policy.note_gpu_wait(Duration::from_millis(4));
        policy.vblank(start + frame * i, frame / 2, Duration::from_micros(work), frame, u64::from(i / 2), 1.0)
    };
    // The first call only opens the window, and the wait before it does not count.
    assert!((0..30).all(|i| vblank(&mut policy, i, 16000).is_none()));
    let load = vblank(&mut policy, 30, 16000);
    assert_eq!(load, Some(GpuLoad { load: 0.5, waited: 0.25, frame_rate: 0.5, behind: false }));
    // The next one starts at once.
    assert!((31..60).all(|i| vblank(&mut policy, i, 16100).is_none()));
    assert!(vblank(&mut policy, 60, 16100).is_some_and(|load| load.behind));
    policy.close_window();
    assert!((61..91).all(|i| vblank(&mut policy, i, 16000).is_none()));
}

#[test]
fn low_latency_pacing() {
    let mut policy = LowLatencyPacing::default();
    let period = PERIOD_60HZ as f64;
    let targets = |policy: &LowLatencyPacing| policy.targets(period, period, true, (16 * MS, 4 * MS));
    // One slow frame of 32 does not count.
    (0..31).for_each(|_| policy.note_displayed(Some(11 * MS), false));
    policy.note_displayed(Some(24 * MS), false);
    assert_eq!(policy.samples(), 32);
    let calm = targets(&policy);
    assert_eq!((calm.wanted_lead_ns, calm.needed_lead_ns), (13 * MS, 9_500_000));
    assert_eq!((calm.most_lead_ns, calm.most_queued_ahead_ns), (33_333_334, 12_500_000));
    // Two do.
    let mut twice = policy.clone();
    twice.note_displayed(Some(24 * MS), false);
    assert_eq!(targets(&twice).wanted_lead_ns, 26 * MS);

    policy.note_displayed(Some(11 * MS), true);
    assert_eq!(policy.backoff_ns(), 1_500_000);
    policy.note_slip();
    assert_eq!(targets(&policy).wanted_lead_ns, calm.wanted_lead_ns + 2_500_000);
    (0..20).for_each(|_| policy.note_displayed(Some(11 * MS), true));
    assert_eq!(policy.backoff_ns(), 8 * MS);
    (0..90).for_each(|_| policy.note_displayed(Some(11 * MS), false));
    assert_eq!(policy.backoff_ns(), 7_500_000);

    // Without reports the lead of the pacer counts, up to half a refresh and 2 ms.
    let policy = LowLatencyPacing::default();
    let fallback = policy.targets(period, period, false, (20 * MS, 2 * MS));
    assert_eq!(fallback.wanted_lead_ns, 8_333_333 + 2 * MS + 2 * MS + 2 * MS);
    assert_eq!(targets(&policy), policy.targets(period, period, false, (16 * MS, 4 * MS)));
}

const MAIN: Display = Display {
    enabled: true,
    is_main_window: true,
    is_low_refresh_rate: false,
    vsync: true,
    frame_limit_percent: 100.0,
    period_ns: PERIOD_60HZ,
    refresh_hz: 60.0,
    max_refresh_hz: 120.0,
    platform_supported: true,
    source: (0, 0),
};
const SECOND: Display = Display { is_main_window: false, source: (320, 240), ..MAIN };

#[test]
fn front_buffer_windows() {
    let window = |display: &Display| FrontBufferPacing::default().idle_window(display);
    // 8.33 ms of transfer on a panel that has 120 Hz.
    let main = IdleWindow { start_ns: 9_033_333, end_ns: 14_866_667, porch_ns: 8_333_334 };
    assert_eq!(window(&MAIN), Some(main));
    let faster = window(&Display { max_refresh_hz: 144.0, ..MAIN }).unwrap();
    assert!(faster.start_ns < main.start_ns);
    assert_eq!(window(&SECOND), Some(IdleWindow { start_ns: 1_200_000, end_ns: 7_333_334, porch_ns: 8_333_334 }));
    assert!(window(&Display { source: (1280, 960), ..SECOND }).is_some());
    // The size does not matter for the main display.
    assert!(window(&Display { source: (1920, 1080), ..MAIN }).is_some());

    let at_120hz = |display| Display { period_ns: 8_333_333, refresh_hz: 120.0, ..display };
    for refused in [
        at_120hz(MAIN),
        at_120hz(SECOND),
        Display { max_refresh_hz: 60.0, ..MAIN },
        Display { max_refresh_hz: 90.0, ..MAIN },
        Display { max_refresh_hz: 60.0, ..SECOND },
        Display { enabled: false, ..MAIN },
        Display { is_low_refresh_rate: true, ..MAIN },
        Display { vsync: false, ..MAIN },
        Display { frame_limit_percent: 200.0, ..MAIN },
        Display { platform_supported: false, ..MAIN },
        Display { period_ns: 30 * MS, ..MAIN },
        Display { refresh_hz: 0.0, ..MAIN },
        Display { source: (1920, 1080), ..SECOND },
    ] {
        assert_eq!(window(&refused), None, "{refused:?}");
    }
}

#[test]
fn front_buffer_schedule() {
    const VSYNC: i64 = 100 * PERIOD_60HZ;
    let mut policy = FrontBufferPacing::default();
    let window = policy.idle_window(&MAIN).unwrap();
    let at = |policy: &FrontBufferPacing, phase| {
        let schedule = policy.schedule(VSYNC + phase, VSYNC, PERIOD_60HZ, &window, 0);
        (schedule.sleep_until_ns - VSYNC, schedule.target_vsync_ns - VSYNC, schedule.deferred)
    };
    let next = PERIOD_60HZ + window.start_ns;
    assert_eq!(at(&policy, 4 * MS), (window.start_ns, PERIOD_60HZ, false));
    assert_eq!(at(&policy, 11 * MS), (11 * MS, PERIOD_60HZ, false));
    assert_eq!(at(&policy, 15_500_000), (next, 2 * PERIOD_60HZ, false));
    // Before the anchor.
    assert_eq!(at(&policy, -MS), (window.start_ns, PERIOD_60HZ, false));
    assert_eq!(at(&policy, -PERIOD_60HZ), (window.start_ns - PERIOD_60HZ, 0, false));
    // No clock.
    let unknown = CopySchedule { sleep_until_ns: 5, ..Default::default() };
    assert_eq!(policy.schedule(5, 0, PERIOD_60HZ, &window, 0), unknown);
    assert_eq!(policy.note_copied(5, 0, 0), CopyFeedback::default());

    let copied = policy.note_copied(VSYNC + 10_500_000, VSYNC + PERIOD_60HZ, 5 * MS);
    let margin = PERIOD_60HZ - 10_500_000;
    assert_eq!((copied.margin_ns, copied.pacer_margin_ns), (margin, margin + 2_500_000));
    assert!(!copied.wrapped && !copied.fall_back);
    // The refresh is taken.
    assert_eq!(at(&policy, 12 * MS), (next, 2 * PERIOD_60HZ, true));
}

#[test]
fn front_buffer_follows_a_panel_that_is_a_little_fast() {
    let mut policy = FrontBufferPacing::default();
    let window = policy.idle_window(&MAIN).unwrap();
    for refresh in 0..3000 {
        let vsync = 1_000_000_000_000 + refresh * 16_656_000;
        let schedule = policy.schedule(vsync + 11 * MS, vsync, PERIOD_60HZ, &window, 0);
        assert!(!schedule.deferred, "{refresh}");
        assert!(!policy.note_copied(vsync + 12 * MS, schedule.target_vsync_ns, 0).wrapped);
    }
}

#[test]
fn front_buffer_gives_up_after_late_copies() {
    let mut policy = FrontBufferPacing::default();
    let mut copy = |refresh: i64, late| policy.note_copied(refresh * PERIOD_60HZ + late, refresh * PERIOD_60HZ, 0);
    for refresh in 1..8 {
        let late = copy(refresh, MS);
        assert!(late.wrapped && !late.fall_back);
    }
    assert!(!copy(20, -4 * MS).wrapped);
    assert!(!copy(21, MS).fall_back);
    assert!(copy(22, MS).fall_back && copy(23, -MS).fall_back);
    assert!(policy.is_disengaged());
    assert_eq!(policy.idle_window(&MAIN), None);
}

#[test]
fn front_buffer_finds_the_clock_of_a_second_display() {
    let mut policy = FrontBufferPacing::default();
    let probes: Vec<_> = (1..=120).map(|_| policy.step_secondary()).collect();
    let sent: Vec<_> = (1..=120).filter(|&frame| probes[frame - 1].send).collect();
    assert_eq!(sent, [10, 25, 40]);
    assert_eq!(probes.iter().position(|probe| probe.timed_out), Some(119));
    assert!(policy.is_disengaged());

    // 60.23 Hz.
    const PERIOD: i64 = 16_602_000;
    let mut policy = FrontBufferPacing::default();
    let first = 500_000_000_000;
    assert!(!policy.note_release_fence(first, PERIOD_60HZ).locked);
    assert!(!policy.note_release_fence(first + 2 * PERIOD, PERIOD_60HZ).locked);
    let anchor = first + 17 * PERIOD;
    let clock = policy.note_release_fence(anchor, PERIOD_60HZ);
    assert_eq!(clock, SecondaryClock { anchor_ns: anchor, period_ns: PERIOD, locked: true });
    assert_eq!(policy.note_release_fence(0, PERIOD_60HZ), clock);
    let sent: Vec<_> = (1..=250).filter(|_| policy.step_secondary().send).collect();
    assert_eq!(sent, [10, 25, 40, 120, 240]);
    assert!(!policy.is_disengaged());

    let display = Display { period_ns: PERIOD, refresh_hz: 1e9 / PERIOD as f64, ..SECOND };
    let window = policy.idle_window(&display).unwrap();
    let at = |phase| policy.schedule(anchor + phase, anchor, PERIOD, &window, window.porch_ns);
    let soon = at(400_000);
    assert_eq!((soon.sleep_until_ns, soon.target_vsync_ns), (anchor + 1_200_000, anchor + window.porch_ns));
    let during_transfer = at(10 * MS);
    assert_eq!(during_transfer.sleep_until_ns, anchor + PERIOD + 1_200_000);
    assert_eq!(during_transfer.target_vsync_ns, anchor + PERIOD + window.porch_ns);
    let copied = policy.note_copied(soon.sleep_until_ns + 500_000, soon.target_vsync_ns, 800_000);
    assert!(!copied.wrapped && copied.margin_ns > 5 * MS);
}
