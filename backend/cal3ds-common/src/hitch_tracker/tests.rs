// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: tests, on a clock of their own.

use super::audio::{MOST, SIZE};
use super::host::parse_schedstat;
use super::tracker::{CATEGORIES, Cause, MS, Report, Times};
use super::*;
use log::Level;
use std::sync::atomic::AtomicI64;

/// Length of a VBlank period.
const VBLANK: i64 = 16 * MS;

/// A tracker with an emulation thread and a clock.
struct Rig {
    tracker: Box<Tracker>,
    thread: ThreadState,
    at: Reading,
    /// What was logged.
    log: String,
}
impl Rig {
    fn new() -> Self {
        let at = Reading { now: 1_000_000 * MS, cpu: Some(0), run_delay: Some(0), core: Some(0) };
        Self { tracker: Box::new(Tracker::new(true)), thread: ThreadState::default(), at, log: String::new() }
    }
    /// A rig that has seen `frames` usual frames of one VBlank.
    fn after(frames: u32) -> Self {
        let mut rig = Self::new();
        rig.vblank();
        for _ in 0..=frames {
            rig.frame(VBLANK);
        }
        rig
    }
    fn open(&mut self, category: Category, mode: ScopeMode) -> Open {
        self.thread.open(category, mode, self.at.now)
    }
    fn close(&mut self, open: Open) {
        self.thread.close(open, self.at.now, &self.tracker.foreign_stall);
    }
    fn work(&mut self, time: i64) {
        self.at.now += time;
        self.at.cpu = self.at.cpu.map(|cpu| cpu + time);
    }
    fn scope(&mut self, category: Category, time: i64) {
        let open = self.open(category, ScopeMode::Exclusive);
        self.at.now += time;
        self.close(open);
    }
    fn vblank(&mut self) -> Report {
        let report = self.tracker.end_vblank(&mut self.thread, &self.at);
        for (level, line) in &report.lines {
            self.log += &format!("{}{line}\n", if *level == Level::Warn { "W " } else { "" });
        }
        for line in report.summary.iter().flat_map(|summary| summary.lines()) {
            self.log += &format!("Hitch summary: {line}\n");
        }
        report
    }
    /// A game frame of one VBlank period, in which the thread works.
    fn frame(&mut self, time: i64) -> Report {
        self.work(time);
        self.tracker.game_frame.fetch_add(1, Relaxed);
        self.vblank()
    }
    fn last_times(&self) -> Times {
        self.tracker.state.lock().vblanks.0[0].times
    }
    fn last_hitch(&self) -> Option<(Cause, i64, i64)> {
        self.tracker.state.lock().hitches.0.front().map(|hitch| (hitch.cause, hitch.excess, hitch.cause_time))
    }
}
fn times(of: &[(Category, i64)]) -> Times {
    let mut times = Times::default();
    for &(category, time) in of {
        times[category as usize] = time;
    }
    times
}

#[test]
fn scopes_take_their_time_from_the_one_around() {
    let mut rig = Rig::after(0);
    let gpu = rig.open(Category::GpuEmulation, ScopeMode::Exclusive);
    rig.work(MS);
    rig.scope(Category::GpuWait, 2 * MS);
    let compile = rig.open(Category::ShaderCompile, ScopeMode::Absorb);
    rig.work(MS);
    rig.scope(Category::TextureUpload, MS); // counts for the compiler, and was no CPU time
    rig.close(compile);
    rig.close(gpu);
    rig.work(5 * MS);
    rig.at.now += 3 * MS; // for no known reason
    rig.vblank();
    let expected = times(&[
        (Category::GpuEmulation, MS),
        (Category::GpuWait, 2 * MS),
        (Category::ShaderCompile, 2 * MS),
        (Category::OffCpu, 4 * MS),
        // 5 ms, but the thread did not run for one of those the compiler has.
        (Category::Guest, 4 * MS),
    ]);
    assert_eq!(rig.last_times(), expected);
}

#[test]
fn an_open_scope_is_split_at_the_vblank() {
    let mut rig = Rig::after(0);
    let outer = rig.open(Category::Compose, ScopeMode::Exclusive);
    rig.work(MS);
    let inner = rig.open(Category::GpuBehind, ScopeMode::Exclusive);
    rig.at.now += 2 * MS;
    rig.vblank();
    assert_eq!(rig.last_times(), times(&[(Category::Compose, MS), (Category::GpuBehind, 2 * MS)]));
    rig.at.now += 3 * MS;
    rig.close(inner);
    rig.work(4 * MS);
    rig.close(outer);
    rig.vblank();
    assert_eq!(rig.last_times(), times(&[(Category::Compose, 4 * MS), (Category::GpuBehind, 3 * MS)]));
}

#[test]
fn scopes_deeper_than_the_stack_count_for_the_last() {
    let mut rig = Rig::after(0);
    let open: Vec<_> = (0..14).map(|_| rig.open(Category::Compose, ScopeMode::Exclusive)).collect();
    assert_eq!(open.iter().filter(|&&open| open == Open::Tracked).count(), 12);
    rig.work(MS);
    open.into_iter().rev().for_each(|open| rig.close(open));
    rig.vblank();
    assert_eq!(rig.last_times(), times(&[(Category::Compose, MS)]));
}

#[test]
fn without_cpu_time_everything_is_the_guest() {
    let mut rig = Rig::new();
    rig.at.cpu = None;
    rig.vblank();
    rig.scope(Category::Limiter, 6 * MS);
    rig.at.now += 10 * MS;
    rig.vblank();
    assert_eq!(rig.last_times(), times(&[(Category::Guest, 10 * MS), (Category::Limiter, 6 * MS)]));
}

#[test]
fn a_hitch_is_more_than_two_fifths_of_a_vblank() {
    let mut rig = Rig::after(20);
    rig.frame(VBLANK + VBLANK * 2 / 5);
    assert_eq!(rig.last_hitch(), None);
    rig.scope(Category::TextureUpload, VBLANK * 2 / 5 + 1);
    let report = rig.frame(VBLANK);
    let excess = VBLANK * 2 / 5 + 1;
    assert_eq!(rig.last_hitch(), Some((Cause::Category(Category::TextureUpload), excess, excess)));
    assert!(report.lines[0].1.starts_with("Hitch: frame 23 took 22.4 ms over 1 vblanks (usual 16.0 over 1): texture"));
}

#[test]
fn nothing_is_judged_before_there_are_sixteen_frames() {
    let mut rig = Rig::after(15);
    rig.frame(3 * VBLANK);
    assert_eq!(rig.last_hitch(), None);
    rig.frame(3 * VBLANK);
    assert!(rig.last_hitch().is_some());
}

#[test]
fn causes() {
    // The game took two VBlanks more, both on time.
    let mut rig = Rig::after(20);
    rig.work(VBLANK);
    rig.vblank();
    rig.work(VBLANK);
    rig.vblank();
    rig.frame(VBLANK);
    assert_eq!(rig.last_hitch(), Some((Cause::Game, 2 * VBLANK, 2 * VBLANK)));

    // The render thread waited for a pipeline, and this thread for the render thread.
    let mut other = ThreadState::default();
    let open = other.open(Category::ShaderCompile, ScopeMode::AnyThread, rig.at.now);
    assert_eq!(other.open(Category::ShaderCompile, ScopeMode::Exclusive, 0), Open::Untracked);
    rig.scope(Category::RenderThread, 20 * MS);
    other.close(open, rig.at.now, &rig.tracker.foreign_stall);
    rig.frame(VBLANK);
    assert_eq!(rig.last_hitch(), Some((Cause::Pipeline, 20 * MS, 20 * MS)));

    // The limiter is not to blame, whatever it did.
    rig.scope(Category::Limiter, 20 * MS);
    rig.frame(VBLANK);
    assert_eq!(rig.last_hitch(), Some((Cause::Unknown, 20 * MS, 0)));
    // What it slept too long is.
    rig.scope(Category::Limiter, 20 * MS);
    rig.thread.move_time(Category::Limiter, Category::LimiterOvershoot, 15 * MS);
    rig.frame(VBLANK);
    assert_eq!(rig.last_hitch(), Some((Cause::Category(Category::LimiterOvershoot), 20 * MS, 15 * MS)));
}

#[test]
fn a_standstill_is_no_hitch() {
    let mut rig = Rig::after(20);
    let said = |report: Report| report.lines.into_iter().next().unwrap();
    rig.at.now += 500 * MS;
    let (level, line) = said(rig.frame(0));
    assert_eq!(level, Level::Warn);
    assert!(line.ends_with("its thread ran for 0 ms of that and waited for the rest"), "{line}");

    let (level, line) = said(rig.frame(700 * MS));
    assert_eq!(level, Level::Info);
    assert!(line.ends_with("its thread at work for 700 ms of that"), "{line}");

    rig.tracker.note_paused(true);
    rig.tracker.note_paused(false);
    rig.at.now += 1500 * MS;
    let (_, line) = said(rig.frame(0));
    assert_eq!(line, "Emulation stood still for 1.5 s, paused by the app");
    // The frame after it was not seen from its start.
    assert!(rig.frame(3 * VBLANK).lines.is_empty());
    assert_eq!(rig.last_hitch(), None);
    assert!(rig.frame(499 * MS).lines[0].1.starts_with("Hitch: "));
}

#[test]
fn a_new_session_starts_when_tracking_goes_on() {
    let mut rig = Rig::after(20);
    rig.thread.tracked = false;
    rig.at.now += 900 * MS;
    assert!(rig.vblank().lines.is_empty());
    assert_eq!(rig.tracker.overlay_text(rig.at.now), "hitches: waiting for frames");
}

#[test]
fn the_overlay_and_the_log_do_not_take_each_others_counts() {
    let mut rig = Rig::after(0);
    rig.tracker.forget_counts(Reader::Overlay);
    let line = |text: &str, start: &str| {
        text.lines().find_map(|line| line.strip_prefix(start)).unwrap_or_default().split(';').next().unwrap().to_owned()
    };
    let fills = |text: &str| line(text, "game to gpu, a vblank: handed over 0.0 command lists, ");
    let textures = |text: &str| line(text, "textures sampled, by format: draws a vblank ");
    let mut sampled_in = u32::MAX;
    let mut log = None;
    for second in 0..5 {
        for _ in 0..10 {
            rig.tracker.counters.gpu_calls(GpuCall::Fill, 1 + second);
            rig.tracker.counters.texture_sampled(3, "ETC1", 2 << 20, 1 << 18, &mut sampled_in);
            log = log.or(rig.frame(100 * MS).summary);
        }
        let overlay = rig.tracker.overlay_text(rig.at.now);
        assert!(fills(&overlay).starts_with(&format!("{}.0 fills", 1 + second)), "{overlay}");
        assert!(textures(&overlay).ends_with("ETC1 1.0 (1 textures, 2.00 MiB, 0.25 on the console)"), "{overlay}");
    }
    // 150 over the 51 VBlanks since the start.
    let log = log.unwrap();
    assert!(fills(&log).starts_with("2.9 fills"), "{log}");
    assert!(textures(&log).ends_with("ETC1 1.0 (1 textures, 2.00 MiB, 0.25 on the console)"), "{log}");
    let nothing_new = rig.tracker.overlay_text(rig.at.now);
    assert!(fills(&nothing_new).starts_with("0.0 fills") && textures(&nothing_new).is_empty());
}

#[test]
fn the_audio_ring_wraps_while_it_is_read() {
    let ring = Box::new(super::audio::AudioRing::new());
    let time = AtomicI64::new(0);
    let report = OutputReport { sample_rate: 48000, wanted: 480, buffered: 960, rate: 1.0, ..Default::default() };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for index in 0..SIZE as i64 * 20 {
                time.store(index * MS, Relaxed);
                ring.push(&report, index * MS);
            }
        });
        for _ in 0..2 {
            scope.spawn(|| {
                for _ in 0..200 {
                    let mut text = String::new();
                    ring.summarize(&mut text, time.load(Relaxed));
                    assert!(
                        text.is_empty() || text.starts_with("\naudio: 20-20 ms waiting (usually 20), 0 gaps of 0 ms")
                    );
                }
            });
        }
    });
    let mut text = String::new();
    ring.summarize(&mut text, time.load(Relaxed));
    let expected = "\naudio: 20-20 ms waiting (usually 20), 0 gaps of 0 ms in all, 0 ms thrown away, asked for 10.0 ms \
                    every 1.0 ms (longest 1)";
    assert_eq!(text, expected);
    const { assert!(MOST < SIZE) };

    text.clear();
    ring.summarize(&mut text, time.load(Relaxed) + 11_000 * MS);
    assert_eq!(text, "\naudio: the device is not asking for sound");
}

#[test]
fn values_that_do_not_fit_the_audio_ring() {
    let ring = Box::new(super::audio::AudioRing::new());
    let most = u32::MAX;
    for rate in [9.0, f32::NAN] {
        let report = OutputReport {
            wanted: most,
            missing: most,
            buffered: most,
            dropped: 0,
            ahead: 0,
            margin: 48,
            sample_rate: 1000,
            rate,
        };
        ring.push(&report, 0);
    }
    let mut text = String::new();
    ring.summarize(&mut text, 0);
    let start = "\naudio: 65535-65535 ms waiting (usually 65535), margin 48 ms, speed 0.0-400.0%, 1 gaps of 131070 ms in all, 0 ms";
    assert!(text.starts_with(start), "{text}");
}

#[test]
fn the_kernels_count_of_run_delay() {
    assert_eq!(parse_schedstat(b"123 456 7\n"), Some(456));
    assert_eq!(parse_schedstat(b"123"), None);
    assert_eq!(parse_schedstat(b""), None);
}

/// The functions other crates call. Tests of this crate count as a profiling build, so tracking is on.
#[test]
fn from_outside() {
    set_enabled(false);
    assert!(is_enabled());
    let frame = current_game_frame();
    end_period();
    note_game_frame();
    assert_eq!(current_game_frame(), frame + 1);
    let start = now_ns();
    {
        let _compose = hitch_scope(Category::Compose, ScopeMode::Exclusive);
        let _wait = hitch_scope(Category::GpuWait, ScopeMode::Absorb);
        std::thread::sleep(Duration::from_millis(20));
    }
    end_period();
    assert!(now_ns() - start >= 20 * MS);
    let report = take_report().unwrap();
    assert!(report.contains("gpu wait "), "{report}");
    let reading = Reading::take();
    let known = cfg!(any(target_os = "linux", target_os = "android"));
    assert_eq!((reading.cpu.is_some(), reading.core.is_some()), (known, known));
}

/// The same numbers as in the C++ program that made `reference.txt`.
struct Random(u32);
impl Random {
    fn below(&mut self, end: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % end
    }
    fn time(&mut self, end: u32) -> i64 {
        self.below(end).into()
    }
    fn category(&mut self) -> Category {
        CATEGORIES[self.below(13) as usize]
    }
}

fn nest(rig: &mut Rig, r: &mut Random, depth: u32) {
    let category = r.category();
    let mode = match r.below(8) {
        0 => ScopeMode::Absorb,
        1 => ScopeMode::AnyThread,
        _ => ScopeMode::Exclusive,
    };
    let open = rig.open(category, mode);
    rig.at.now += r.time(200_000);
    if depth < 14 && r.below(100) < 85 {
        nest(rig, r, depth + 1);
    }
    rig.at.now += r.time(200_000);
    rig.close(open);
}

/// Lets a made-up game run, with everything that can be counted.
fn play(vblanks: u32) -> String {
    use {GpuCall::*, PixelMove::*};
    const CALLS: [GpuCall; 9] = [
        CommandList,
        Fill,
        Transfer,
        OtherCommand,
        RegisterRead,
        MemoryRead,
        MemoryWrite,
        MemoryReadNewer,
        MemoryWriteSurface,
    ];
    const MOVES: [PixelMove; 6] = [Blit, Copy, Relayout, SecondImage, Clear, Spared];
    const REFRESH: i64 = 8_333_333;
    let rig = &mut Rig::new();
    rig.at.now = 1_000_000 * MS;
    let r = &mut Random(0x2545F491);
    let mut sampled_in = [u32::MAX; 6];
    rig.tracker.set_display_timing(true, REFRESH, "mailbox");
    for v in 0..vblanks {
        if v % 500 == 490 {
            let (how, b, c) = (r.below(4), r.below(1000), r.below(50));
            let c_ms = f64::from(c);
            rig.tracker.state.lock().pacing = DisplayPacing {
                active: how != 0,
                locked: how == 1,
                overloaded: how == 2,
                speed: 0.99 + f64::from(b) / 50000.0,
                lead_ms: c_ms + 0.5,
                target_ms: c_ms + 1.25,
                work_ms: c_ms / 2.0,
                ready_ms: c_ms / 3.0,
                slips: b,
                misses: c,
            };
        }
        if v % 400 == 250 {
            let how = r.below(3);
            let mut share = || r.below(100) as f32 / 100.0;
            let load = (how != 0).then(&mut share);
            let asked_scale = if how == 1 { 1.5 } else { 2.0 };
            rig.tracker.state.lock().host_gpu = HostGpu { load, waited: share(), scale: 1.5, asked_scale };
        }
        if v % 1000 == 900 {
            rig.tracker.set_display_timing(false, 0, "none");
        }
        if v % 1000 == 990 {
            rig.tracker.set_display_timing(true, REFRESH, "fifo");
        }
        let start = rig.at.now;
        for core in 0..5 {
            let (thread, priority, ticks) = (r.below(15), r.below(64), r.below(4_000_000));
            rig.thread.note_guest_slice(core, false, thread, priority, ticks.into());
            rig.thread.note_guest_slice(core, true, 0, 0, r.below(1_000_000).into());
            if r.below(3) == 0 {
                rig.thread.note_command_list_done(r.below(15));
            }
            if r.below(3) == 0 {
                rig.thread.note_guest_thread_waits(r.below(15));
            }
        }
        for _ in 0..r.below(3) {
            nest(rig, r, 0);
        }
        if r.below(24) == 0 {
            let category = r.category();
            rig.scope(category, 8 * MS + r.time(30_000_000));
        }
        if r.below(12) == 0 {
            let mut other = ThreadState::default();
            let open = other.open(Category::ShaderCompile, ScopeMode::AnyThread, rig.at.now);
            rig.at.now += r.time(25_000_000);
            other.close(open, rig.at.now, &rig.tracker.foreign_stall);
        }
        if r.below(8) == 0 {
            let (from, to) = (r.category(), r.category());
            rig.thread.move_time(from, to, r.time(300_000));
        }
        let counters = &rig.tracker.counters;
        for _ in 0..r.below(6) {
            counters.gpu_calls(CALLS[r.below(9) as usize], 1);
        }
        for _ in 0..r.below(4) {
            let kind = MOVES[r.below(6) as usize];
            counters.pixels_moved(kind, r.below(400_000).into());
        }
        let lists = |r: &mut Random| {
            let words = 1 + r.below(5000);
            let same_words = r.below(words);
            ListWords { words, same_words, lists: 1, identical_lists: u32::from(r.below(2) == 0) }
        };
        if r.below(2) == 0 {
            counters.command_lists(lists(r));
        }
        if r.below(4) == 0 {
            counters.called_lists(lists(r));
        }
        let mut differ = [0; 7];
        let (mut same, mut fresh) = (0, 0);
        match r.below(12) {
            0 => {}
            2 => fresh = 1,
            group @ 3..=9 => differ[group as usize - 3] = 1,
            _ => same = 1,
        }
        counters.draw_sites(1, same, fresh, differ);
        let texture = r.below(6) as usize;
        let name = ["RGBA8", "ETC1", "L8"][texture % 3];
        let size = texture as u64 + 1;
        counters.texture_sampled(texture % 3 * 5, name, size * 70_000, size * 9_000, &mut sampled_in[texture]);
        let lights = r.below(9);
        counters.lit_draw(lights, r.below(lights + 1));
        if r.below(3) == 0 {
            counters.draw_as_clear(r.below(900_000).into());
        }
        counters.full_area_draw(r.below(18));
        if v % 2 == 0 && r.below(16) != 0 {
            rig.tracker.game_frame.fetch_add(1, Relaxed);
        }
        let mut cpu = 0;
        if v % 600 == 599 {
            let how = r.below(3);
            if how == 0 {
                rig.tracker.note_paused(true);
            }
            rig.at.now += 500 * MS + r.time(900_000_000);
            if how == 0 {
                rig.tracker.note_paused(false);
            }
            if how == 1 {
                cpu = 400 * MS;
            }
        }
        if rig.at.now - start < 16_743_000 {
            rig.at.now = start + 16_743_000 + r.time(400_000);
        }
        cpu += (rig.at.now - start) / 100 * r.time(101);
        rig.at.cpu = rig.at.cpu.map(|before| before + cpu);
        rig.at.run_delay = rig.at.run_delay.map(|before| before + r.time(900_000));
        rig.at.core = Some(r.below(8));
        rig.vblank();

        let frame = rig.tracker.game_frame.load(Relaxed);
        let submitted = rig.at.now - r.time(3_000_000);
        let desired = (r.below(2) != 0).then_some(submitted + 30 * MS);
        rig.tracker.present_queued(v + 1, frame, submitted, desired, rig.at.now);
        rig.at.now += r.time(100_000);
        if v >= 2 && r.below(12) != 0 {
            let late = if r.below(16) == 0 { 2 } else { 0 };
            let displayed = (submitted / REFRESH + 1 + late) * REFRESH;
            let log_presents = (100..120).contains(&(v % 1000));
            let margin = r.time(6_000_000);
            for line in rig.tracker.present_shown(v - 1, displayed, margin, rig.at.now, log_presents) {
                rig.log += &format!("{line}\n");
            }
        }
        for _ in 0..2 {
            let (wanted, buffered, kind) = (240 + r.below(2) * 240, r.below(3000), r.below(20));
            let report = OutputReport {
                sample_rate: 48000,
                wanted,
                missing: if kind == 0 { r.below(wanted) } else { 0 },
                buffered,
                dropped: if kind == 1 { r.below(500) } else { 0 },
                ahead: if kind < 4 { r.below(300) } else { 0 },
                margin: 1200,
                rate: 0.98 + r.below(1000) as f32 / 25000.0,
            };
            rig.tracker.audio.push(&report, rig.at.now);
        }
    }
    std::mem::take(&mut rig.log)
}

/// `reference.txt` is what the C++ tracker logs of the same game, built with a clock that the program sets and with the
/// emulated time after a command list forgotten at a standstill.
#[test]
fn says_what_the_cpp_says() {
    let text = play(620);
    for (index, (ours, theirs)) in text.lines().zip(include_str!("reference.txt").lines()).enumerate() {
        assert_eq!(ours, theirs, "line {}", index + 1);
    }
    assert_eq!(text.lines().count(), include_str!("reference.txt").lines().count());

    // FNV-1a of a longer game, in which the display also stops to report times.
    let long = play(3000);
    let hash =
        long.bytes().fold(0xCBF29CE484222325, |hash: u64, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100000001B3));
    assert_eq!(hash, 0xFEB1A2522371CE98);
}

#[test]
fn the_times_between_frames_are_kept_in_order() {
    let times = FrameTimes::new();
    assert!(times.last(90).is_empty());
    for at in 1..=300 {
        times.note(1_000_000 * at * (at + 1) / 2);
    }
    // the newest last, and no more than are kept
    assert_eq!(times.last(2), [299_000, 300_000]);
    assert_eq!((times.last(1000).len(), times.last(1000)[0]), (256, 45_000));
    // a pause is no frame time
    times.last.store(0, Relaxed);
    times.note(i64::MAX);
    assert_eq!(times.last(1), [300_000]);
}
