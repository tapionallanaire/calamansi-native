// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `video-root-frame-output`: the pacer against the C++ one, and in front of a simulated display.

use super::*;
use std::collections::VecDeque;

const US: i64 = 1000;

/// SplitMix64, the same as in the oracle.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % u64::from(n)) as u32
    }
}
/// FNV-1a.
struct Hash(u64);
impl Hash {
    fn add(&mut self, word: u64) {
        for byte in word.to_le_bytes() {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01B3);
        }
    }
}

/// What `oracle.cpp` prints: a hash of all answers to 60,000 images each, and how many of them were given times, locked and
/// overloaded, and slips and misses.
#[test]
fn answers_like_the_cpp() {
    const EXPECTED: [(u64, [u32; 5]); 6] = [
        (0x22AA_E31B_B614_94F5, [55782, 19464, 2613, 709, 601]),
        (0x96C2_3A3A_9486_9C10, [51713, 17973, 3698, 944, 814]),
        (0x872A_D8D8_98B0_E625, [43254, 16470, 1668, 449, 592]),
        (0xC792_BE61_91BF_F0D9, [55252, 14972, 1640, 670, 1126]),
        (0x44C2_71FF_1FA5_0223, [50505, 8980, 1901, 675, 997]),
        (0x4CBD_A758_DA94_EF60, [52622, 7491, 2799, 657, 1162]),
    ];
    for (seed, expected) in (1..).zip(EXPECTED) {
        assert_eq!(play_random_calls(seed), expected, "seed {seed}");
    }
}

fn play_random_calls(seed: u64) -> (u64, [u32; 5]) {
    const PERIODS: [i64; 6] = [16_666_667, 16_682_000, 11_111_111, 8_333_333, 6_944_444, 33_000_000];
    const IMAGE_PERIODS: [i64; 4] = [16_713_629, 16_713_629, 8_356_814, 0];

    let mut pacer = Pacer::default();
    let mut rng = Rng(seed);
    let mut hash = Hash(0xCBF2_9CE4_8422_2325);
    let (mut period, mut image) = (PERIODS[0], IMAGE_PERIODS[0]);
    let mut now = 5_000_000_000_i64;
    let (mut id, mut vblank) = (0xFFFF_FC00_u32, 100_u64);
    let (mut late_by, mut work_us, mut margins) = (0, 4000, true);
    let mut reports = [(0, 0, None); 3];
    let mut seen = [0; 3];
    for i in 0..60_000 {
        if i % 1500 == 0 {
            if rng.below(2) == 0 {
                period = PERIODS[rng.below(6) as usize];
                pacer.set_display(period, rng.below(12) != 0);
            }
            if rng.below(3) == 0 {
                image = IMAGE_PERIODS[rng.below(4) as usize];
                pacer.image_period = if image == 0 { VBLANK_PERIOD } else { image as f64 };
            }
            pacer.set_low_latency(rng.below(2) == 0);
            margins = rng.below(3) != 0;
            late_by = if rng.below(4) == 0 { 9000 } else { 1500 };
            work_us = 2000 + rng.below(5) * 3000;
        }
        if rng.below(3000) == 0 {
            pacer.reset();
        }
        let step = if image == 0 { 16_713_629 } else { image };
        let vblanks = match rng.below(1000) {
            0 => 0,
            1 => 200,
            2..40 => 2,
            _ => 1,
        };
        vblank += vblanks as u64;
        now += ((step * vblanks) as f64 / pacer.speed_scale) as i64;
        now += if rng.below(800) == 0 { i64::from(rng.below(300_000)) * US } else { 0 };
        let handed_over = now + i64::from(rng.below(late_by)) * US;
        id = id.wrapping_add(1).max(1);
        if rng.below(20) == 0 {
            pacer.begin_image_wait(handed_over - 500 * US);
        }
        let time = pacer.schedule(id, vblank, handed_over).unwrap_or(0);
        hash.add(time as u64);
        let work = i64::from(work_us + rng.below(3000)) * US;
        if rng.below(10) == 0 {
            pacer.end_image_wait(handed_over + work / 2);
        }
        if rng.below(50) != 0 {
            pacer.note_queued(id, handed_over + work);
        }

        let ready = handed_over + work + i64::from(rng.below(6000)) * US;
        let due = time.max(ready + 3000 * US);
        let shown = (due + period - 1) / period * period;
        let margin = margins.then_some(shown - 3000 * US - ready);
        let (reported, at, margin) = std::mem::replace(&mut reports[i % 3], (id, shown, margin));
        if reported != 0 && rng.below(40) != 0 {
            let reported = if rng.below(200) == 0 { 0 } else { reported };
            pacer.note_displayed(reported, at, margin, handed_over);
        }

        let status = pacer.status();
        hash.add(pacer.speed_scale.to_bits());
        let flags = [pacer.gives_times, status.active, status.locked, status.overloaded];
        hash.add(flags.iter().rev().fold(0, |bits, &flag| bits << 1 | u64::from(flag)));
        for number in [
            status.speed,
            status.period_ms,
            status.lead_ms,
            status.target_ms,
            status.minimum_ms,
            status.work_ms,
            status.ready_ms,
        ] {
            hash.add(number.to_bits());
        }
        hash.add(u64::from(status.slips) << 32 | u64::from(status.misses));
        for (count, flag) in seen.iter_mut().zip([pacer.gives_times, status.locked, status.overloaded]) {
            *count += u32::from(flag);
        }
    }
    let status = pacer.status();
    (hash.0, [seen[0], seen[1], seen[2], status.slips, status.misses])
}

/// A display with a queue: at each refresh it shows the next image that is ready and due.
struct Display {
    period: f64,
    refresh: i64,
    /// Number, time asked for, and when it is ready.
    queue: VecDeque<(u32, i64, i64)>,
    reports_margins: bool,
    /// Of each image shown, the number and the refresh.
    shown: Vec<(u32, i64)>,
}
impl Display {
    /// The display takes an image this long before it shows it.
    const TAKES: i64 = 4 * MS;

    fn run_until(&mut self, now: i64, pacer: &mut Pacer) {
        loop {
            let time = SECOND + (self.refresh as f64 * self.period) as i64;
            if time > now {
                return;
            }
            // The last of the images that are due takes the place of those before it.
            let mut next = None;
            while let Some(&(id, asked, ready)) = self.queue.front()
                && asked <= time
                && ready + Self::TAKES <= time
            {
                next = Some((id, ready));
                self.queue.pop_front();
            }
            if let Some((id, ready)) = next {
                self.shown.push((id, self.refresh));
                pacer.note_displayed(id, time, self.reports_margins.then_some(time - Self::TAKES - ready), now);
            } else if self.shown.is_empty() {
                pacer.note_displayed(0, time, None, now);
            }
            self.refresh += 1;
        }
    }
}

struct Run {
    display: Display,
    pacer: Pacer,
    speeds: Vec<f64>,
}
impl Run {
    /// How many refreshes each image was on screen, after the first `skip` images.
    fn stays(&self, skip: usize) -> Vec<i64> {
        self.display.shown[skip..].windows(2).map(|pair| pair[1].1 - pair[0].1).collect()
    }
}

/// Emulates that many VBlanks at the speed the pacer asks for. `work` is what the emulation and the GPU take for one, in
/// microseconds. The emulation comes to a VBlank late by its work.
fn run(
    hz: f64,
    announced_hz: f64,
    vblanks: u64,
    reports_margins: bool,
    low_latency: bool,
    mut work: impl FnMut(u64) -> (i64, i64),
) -> Run {
    let mut pacer = Pacer::default();
    pacer.set_display((1e9 / announced_hz) as i64, true);
    pacer.set_low_latency(low_latency);
    let queue = VecDeque::new();
    let mut display = Display { period: 1e9 / hz, refresh: 0, queue, reports_margins, shown: Vec::new() };
    let mut speeds = Vec::new();
    let mut due = (2 * SECOND) as f64;
    let mut gpu_free = 0;
    for vblank in 1..=vblanks {
        due += VBLANK_PERIOD / pacer.speed_scale;
        let (cpu, gpu) = work(vblank);
        // The GPU is at most one image behind, and time lost to it is not made up for.
        let now = gpu_free.max(due as i64 + cpu * US);
        due = due.max((now - 20 * MS) as f64);
        display.run_until(now, &mut pacer);
        let id = vblank as u32;
        let time = pacer.schedule(id, vblank, now).unwrap_or(0);
        let queued = now + gpu * US;
        gpu_free = queued;
        // Told at once, though it is still to come.
        pacer.note_queued(id, queued);
        display.queue.push_back((id, time, queued));
        speeds.push(pacer.speed_scale);
    }
    Run { display, pacer, speeds }
}

#[test]
fn one_image_per_refresh_at_60_hz() {
    for (reports_margins, low_latency) in [(false, false), (true, false), (false, true), (true, true)] {
        // Uneven work, and a display that is not quite as fast as it says.
        let mut rng = Rng(7);
        let jitter = |_| (i64::from(rng.below(4000)), 3000 + i64::from(rng.below(2000)));
        let run = run(59.97, 60.0, 6000, reports_margins, low_latency, jitter);
        let what = format!("margins {reports_margins}, low latency {low_latency}");

        assert!(run.stays(600).iter().all(|&stay| stay == 1), "{what}");
        let status = run.pacer.status();
        assert!(run.pacer.gives_times && status.active && status.locked && !status.overloaded, "{what}: {status:?}");
        assert!((status.period_ms - 1000.0 / 59.97).abs() < 1e-3, "{what}: {status:?}");
        assert!((status.lead_ms - status.target_ms).abs() < 3.0, "{what}: {status:?}");
        // The speed is that of the display, with what holds the lead.
        let nominal = VBLANK_PERIOD * 59.97 / 1e9;
        let most = if low_latency { 0.018 } else { MAX_CATCH_UP };
        assert!(run.speeds[..].iter().all(|speed| (speed / nominal - 1.0).abs() < most + 1e-3), "{what}");
        let mean = run.speeds[3000..].iter().sum::<f64>() / 3000.0;
        assert!((mean / nominal - 1.0).abs() < 2e-4, "{what}: {mean}");
    }
}

#[test]
fn low_latency_keeps_less_lead() {
    let lead = |low_latency| run(60.0, 60.0, 3000, true, low_latency, |i| (i as i64 % 7 * 300, 5000)).pacer.status();
    let (usual, low) = (lead(false), lead(true));
    assert!(low.lead_ms < usual.lead_ms, "{low:?} {usual:?}");
}

#[test]
fn two_refreshes_per_image_at_120_hz() {
    let run = run(120.0, 120.0, 3000, true, false, |i| (i as i64 % 5 * 700, 3000));
    assert!(run.pacer.status().locked);
    assert!(run.stays(600).iter().all(|&stay| stay == 2));
}

/// 90 Hz is no multiple: the images are spaced by their numbers, and the speed stays.
#[test]
fn an_even_pattern_at_90_hz() {
    let run = run(90.0, 90.0, 3000, true, false, |i| (i as i64 % 5 * 700, 3000));
    let status = run.pacer.status();
    assert!(status.active && !status.locked);
    assert!(run.speeds.iter().all(|&speed| speed == 1.0));
    // 1.504 refreshes each.
    let stays = run.stays(600);
    assert!(stays.iter().all(|stay| (1..=2).contains(stay)));
    // An image may slip to the refresh beside its own at the edge between the two, so never three times the same.
    assert!(stays.windows(3).filter(|three| three[0] == three[1] && three[1] == three[2]).count() < stays.len() / 100);
    let mean = stays.iter().sum::<i64>() as f64 / stays.len() as f64;
    assert!((mean - 90.0 * VBLANK_PERIOD / 1e9).abs() < 0.01, "{mean}");
}

/// A GPU that takes longer than a refresh cannot be helped with lead.
#[test]
fn gives_up_while_overloaded_and_comes_back() {
    let overloaded = |vblanks| run(60.0, 60.0, vblanks, true, false, |i| (0, if i < 1500 { 22_000 } else { 3000 }));
    let run = overloaded(1499);
    assert!(run.pacer.overloaded && !run.pacer.gives_times && run.pacer.status().active);
    assert!((run.speeds.last().unwrap() - VBLANK_PERIOD * 60.0 / 1e9).abs() < 1e-9);
    let run = overloaded(3000);
    assert!(!run.pacer.overloaded && run.pacer.gives_times);
    let stays = run.stays(2200);
    assert!(stays.len() > 700 && stays.iter().all(|&stay| stay == 1));
}

#[test]
fn no_times_without_a_display_that_takes_them() {
    let pacer = FramePacer::new();
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let period = Duration::from_nanos(16_666_667);
    assert_eq!(pacer.schedule(1, 1, at(0)), 0);
    pacer.set_display(period, false);
    pacer.note_displayed(0, monotonic_ns(start) as u64, None);
    assert_eq!(pacer.schedule(2, 2, at(1)), 0);
    // It takes times, but has not reported yet.
    pacer.set_display(period, true);
    assert_eq!(pacer.schedule(3, 3, at(2)), 0);
    assert_eq!((pacer.is_active(), pacer.speed_scale()), (false, 1.0));

    let refresh = monotonic_ns(start) + SECOND;
    pacer.note_displayed(0, refresh as u64, None);
    // Half a refresh before one of the display's.
    let time = pacer.schedule(4, 4, at(3)) as i64;
    let past_refresh = (time + 8_333_333 - refresh).rem_euclid(16_666_667);
    assert!(past_refresh.min(16_666_667 - past_refresh) < 100, "{past_refresh}");
    assert!(pacer.is_active() && pacer.speed_scale() != 1.0 && pacer.status().locked);

    pacer.reset();
    assert_eq!((pacer.is_active(), pacer.speed_scale()), (false, 1.0));
    assert_ne!(pacer.schedule(5, 5, at(4)), 0);
    // Not a word from the display for a quarter of a second.
    assert_eq!(pacer.schedule(6, 6, at(60_000)), 0);
    assert!(!pacer.is_active() && !pacer.status().active);
}

/// A wait for an image of the display is no work, also if it is not over when the frame is queued.
#[test]
fn waits_for_the_display_are_not_work() {
    let work_after = |waits: fn(&FramePacer, Instant)| {
        let pacer = FramePacer::new();
        pacer.set_display(Duration::from_nanos(16_666_667), true);
        let start = Instant::now();
        pacer.note_displayed(0, monotonic_ns(start) as u64, None);
        pacer.schedule(1, 1, start);
        waits(&pacer, start);
        pacer.note_queued(1, start + Duration::from_millis(12));
        pacer.status().work_ms
    };
    assert_eq!(work_after(|_, _| {}), 12.0);
    assert_eq!(
        work_after(|pacer, start| pacer.image_wait(start + Duration::from_millis(2), start + Duration::from_millis(7))),
        7.0
    );
    assert_eq!(work_after(|pacer, start| pacer.begin_image_wait(start + Duration::from_millis(5))), 5.0);
}

#[test]
fn instants_and_the_display_have_one_clock() {
    let start = Instant::now();
    let ns = monotonic_ns(start);
    assert_eq!(monotonic_ns(start + Duration::from_micros(5)) - ns, 5000);
    assert_eq!(ns - monotonic_ns(start - Duration::from_micros(5)), 5000);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let uptime = std::fs::read_to_string("/proc/uptime").unwrap();
        let uptime: f64 = uptime.split(' ').next().unwrap().parse().unwrap();
        // The uptime counts sleep too.
        assert!(ns > 0 && ns as f64 / 1e9 < uptime + 1.0, "{ns} {uptime}");
    }
}
