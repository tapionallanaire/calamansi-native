//! When the next frame is due, and what gives way when the device can't keep up: the pictures in between
//! (`TwinRest`) or, in fast forward, some of the game's own (`FastForwardSkip`).

use std::time::{Duration, Instant};

/// 268111856 / 4481136 = 59.8312 Hz, the console's own refresh.
pub fn console_frame() -> Duration {
    Duration::from_secs_f64(zakuro_core::CYCLES_PER_FRAME as f64 / 268_111_856.0)
}

/// What happens to a deadline the loop missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lateness {
    /// Up to one step of debt stays, so alternating heavy and light frames keep the timeline.
    KeepOneStep,
    /// The timeline starts over once it is this many steps behind (what epochs below 6 do).
    RestartAfter(u32),
}

pub fn next_deadline(deadline: Instant, now: Instant, step: Duration, lateness: Lateness) -> Instant {
    let next = deadline + step;
    match lateness {
        Lateness::KeepOneStep => next.max(now.checked_sub(step).unwrap_or(now)),
        Lateness::RestartAfter(steps) if now.saturating_duration_since(next) > step * steps => now,
        Lateness::RestartAfter(_) => next,
    }
}

/// How the panel compares with the console's 59.83 Hz, learnt from frames its vsync paces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelRate {
    /// Close enough to 60 Hz to pace the game by itself.
    Console,
    /// 90 or 120 Hz stayed in effect: the timer has to pace, at exactly 60 so frames land on refreshes.
    Faster,
    /// A "60 Hz" mode that really runs at 58 or 59: following it would slow the game down.
    Slower,
}

pub struct PanelWatch {
    pub rate: PanelRate,
    since: Instant,
    frames: u32,
    last: Instant,
    /// No frame of this window was heavy or came late.
    steady: bool,
    /// Windows above 60.5 Hz in a row.
    fast: u32,
}

impl PanelWatch {
    /// Frames between looks, 2 s on a 60 Hz panel.
    const WINDOW: u32 = 120;
    /// One window can run fast on a 60 Hz panel too, while the display queue fills up again after a long frame.
    const FAST_WINDOWS: u32 = 2;

    pub fn new(now: Instant) -> Self {
        Self { rate: PanelRate::Console, since: now, frames: 0, last: now, steady: true, fast: 0 }
    }

    /// Frames stopped coming from vsync (another speed): the next window starts over.
    pub fn restart(&mut self, now: Instant) {
        *self = Self { rate: self.rate, ..Self::new(now) };
    }

    /// Takes one frame that waited for vsync and the time its emulation took.
    pub fn frame(&mut self, now: Instant, work: Duration) {
        self.frames += 1;
        // heavy frames and stalls miss vsyncs on their own, and say nothing about a slow panel
        self.steady &= work < Duration::from_millis(10) && now.saturating_duration_since(self.last) < Duration::from_millis(25);
        self.last = now;
        if self.frames < Self::WINDOW {
            return;
        }
        let elapsed = now.saturating_duration_since(self.since);
        let rate = f64::from(self.frames) / elapsed.as_secs_f64().max(1e-9);
        let fast = if rate > 60.5 { self.fast + 1 } else { 0 };
        if fast >= Self::FAST_WINDOWS {
            self.rate = PanelRate::Faster;
        } else if self.steady && (55.0..59.5).contains(&rate) {
            self.rate = PanelRate::Slower;
        }
        self.restart(now);
        self.fast = fast;
    }
}

/// How many of the game's pictures go undrawn for each one drawn while the game runs faster than normal
/// (`Gpu::set_frame_skip`): one more whenever the loop can't keep the speed asked for, one fewer once it has had
/// time to spare for a while.
#[derive(Default)]
pub struct FastForwardSkip {
    skip: u32,
    loops: u32,
    work: Duration,
    /// windows with time to spare in a row
    spare: u32,
}

impl FastForwardSkip {
    /// Loops in a window, half a second at normal speed.
    const WINDOW: u32 = 30;
    /// A window has time to spare when its work took under this share of its time.
    const SPARE_SHARE: f32 = 0.6;
    /// Windows with time to spare before one more picture is drawn again, so a scene on the edge doesn't swing.
    const SPARE_WINDOWS: u32 = 8;

    /// Takes one loop's emulation time and the time it had at `level` times the normal speed, and gives the
    /// pictures to leave undrawn per one drawn: none at level 1, at most `2 * level - 1`.
    pub fn refresh(&mut self, level: u32, work: Duration, interval: Duration) -> u32 {
        if level <= 1 {
            *self = Self::default();
            return 0;
        }
        self.loops += 1;
        self.work += work;
        if self.loops == Self::WINDOW {
            let time = interval * Self::WINDOW;
            if self.work > time {
                self.skip += 1;
                self.spare = 0;
            } else if self.work < time.mul_f32(Self::SPARE_SHARE) {
                self.spare += 1;
                if self.spare == Self::SPARE_WINDOWS {
                    self.skip = self.skip.saturating_sub(1);
                    self.spare = 0;
                }
            } else {
                self.spare = 0;
            }
            (self.loops, self.work) = (0, Duration::ZERO);
        }
        self.skip = self.skip.min(2 * level - 1);
        self.skip
    }
}

/// Lets frame interpolation give way, so the game keeps its speed rather than its smoothness. It rests for
/// `REST` refreshes when a refresh's emulation runs past `BUDGET` of the refresh, and when the loop's average time
/// (emulation and present, about the last 32 refreshes) runs past `LATE` of it: a GPU that can't keep up shows only
/// there. A rest for lateness doubles each time lateness returns within two seconds, up to 64 times, so a scene the
/// GPU can't draw twice stays without instead of swinging between the two.
pub struct TwinRest {
    frame_time: Duration,
    /// refreshes left without pictures in between
    left: u32,
    /// the length of the last rest for lateness
    late_len: u32,
    /// refreshes since the last rest ended
    since_rest: u32,
    average_frame: Duration,
    /// refreshes rested since the last `take_rested`
    rested: u32,
}

impl TwinRest {
    const REST: u32 = 4;
    const BUDGET: f32 = 0.95;
    const LATE: f32 = 1.10;

    pub fn new(frame_time: Duration) -> Self {
        Self { frame_time, left: 0, late_len: 0, since_rest: u32::MAX, average_frame: frame_time, rested: 0 }
    }

    /// Takes one refresh's emulation time and the last loop's whole time, and says whether the next picture may
    /// have one in between.
    pub fn refresh(&mut self, work: Duration, last_frame: Duration) -> bool {
        // a pause or a load counts as one refresh behind, not seconds of it
        self.average_frame = (self.average_frame * 31 + last_frame.min(self.frame_time * 2)) / 32;
        if self.average_frame > self.frame_time.mul_f32(Self::LATE) {
            if self.left == 0 {
                self.late_len = if self.since_rest < 120 {
                    (self.late_len * 2).clamp(Self::REST, Self::REST * 64)
                } else {
                    Self::REST
                };
            }
            // measured afresh after the rest
            self.average_frame = self.frame_time;
            self.left = self.left.max(self.late_len);
        } else if work > self.frame_time.mul_f32(Self::BUDGET) {
            self.left = self.left.max(Self::REST);
        } else {
            self.left = self.left.saturating_sub(1);
        }
        self.since_rest = if self.left > 0 { 0 } else { self.since_rest.saturating_add(1) };
        self.rested += u32::from(self.left > 0);
        self.left == 0
    }

    pub fn take_rested(&mut self) -> u32 {
        std::mem::take(&mut self.rested)
    }
}

/// p50, p95 and p99 (nearest rank), zeros when there are no samples. Sorts them.
pub fn percentiles(samples: &mut [f32]) -> [f32; 3] {
    if samples.is_empty() {
        return [0.0; 3];
    }
    samples.sort_by(f32::total_cmp);
    let at = |p: f32| samples[((p * samples.len() as f32).ceil() as usize).clamp(1, samples.len()) - 1];
    [at(0.50), at(0.95), at(0.99)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(16);
    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn alternating_heavy_and_light_frames_keep_the_timeline() {
        let start = Instant::now();
        let heavy = next_deadline(start, start + ms(20), STEP, Lateness::KeepOneStep);
        assert_eq!(heavy, start + STEP);
        assert_eq!(next_deadline(heavy, start + ms(21), STEP, Lateness::KeepOneStep), start + STEP * 2);
    }

    #[test]
    fn a_long_pause_leaves_one_step_of_debt_or_none() {
        let start = Instant::now();
        let now = start + Duration::from_secs(10);
        assert_eq!(next_deadline(start, now, STEP, Lateness::KeepOneStep), now - STEP);
        assert_eq!(next_deadline(start, now, STEP, Lateness::RestartAfter(1)), now);
        // one step late is kept as it is before epoch 6 too
        assert_eq!(next_deadline(start, start + ms(30), STEP, Lateness::RestartAfter(1)), start + STEP);
    }

    #[test]
    fn the_panel_is_judged_by_light_frames_only() {
        let watched = |windows: u32, hz: f64, work: Duration, stall: Duration| {
            let start = Instant::now();
            let mut watch = PanelWatch::new(start);
            for frame in 1..=PanelWatch::WINDOW * windows {
                let late = if frame > 50 { stall } else { Duration::ZERO };
                watch.frame(start + Duration::from_secs_f64(f64::from(frame) / hz) + late, work);
            }
            watch.rate
        };
        let rate = |hz, work| watched(2, hz, work, Duration::ZERO);
        assert_eq!(rate(60.04, ms(6)), PanelRate::Console);
        assert_eq!(rate(59.94, ms(6)), PanelRate::Console);
        assert_eq!(rate(61.0, ms(6)), PanelRate::Faster);
        // the Thor's fast mode is really 117.86 Hz, so half of it would be 58.93
        assert_eq!(rate(58.93, ms(6)), PanelRate::Slower);
        assert_eq!(rate(58.0, ms(15)), PanelRate::Console);
        assert_eq!(rate(30.0, ms(6)), PanelRate::Console);
        // one stall makes a 60 Hz window average 58.5, and refilling the queue makes one run at 61
        assert_eq!(watched(1, 60.0, ms(6), ms(50)), PanelRate::Console);
        assert_eq!(watched(1, 61.0, ms(6), Duration::ZERO), PanelRate::Console);
    }

    #[test]
    fn fast_forward_skips_more_while_late_and_less_after_time_to_spare() {
        let interval = Duration::from_micros(8_333);
        let mut skip = FastForwardSkip::default();
        let mut window = |level, work_us| {
            (0..FastForwardSkip::WINDOW).map(|_| skip.refresh(level, Duration::from_micros(work_us), interval)).last().unwrap()
        };
        assert_eq!(window(2, 7_000), 0);
        assert_eq!([window(2, 16_700), window(2, 12_000), window(2, 9_000), window(2, 9_000)], [1, 2, 3, 3]);
        assert_eq!(window(2, 6_000), 3);
        for _ in 1..FastForwardSkip::SPARE_WINDOWS {
            assert_eq!(window(2, 3_000), 3);
        }
        assert_eq!(window(2, 3_000), 2);
        // off: all pictures are drawn, and nothing is remembered
        assert_eq!(window(1, 16_700), 0);
        assert_eq!(window(3, 7_000), 0);
    }

    #[test]
    fn pictures_in_between_rest_after_heavy_work() {
        let mut twins = TwinRest::new(STEP);
        assert!(twins.refresh(ms(8), ms(8)));
        assert!(!twins.refresh(ms(32), ms(8)));
        let allowed: Vec<bool> = (0..4).map(|_| twins.refresh(ms(8), ms(8))).collect();
        assert_eq!(allowed, [false, false, false, true]);
        assert_eq!((twins.take_rested(), twins.take_rested()), (4, 0));
    }

    #[test]
    fn lateness_that_returns_soon_doubles_the_rest_up_to_64_times() {
        let mut twins = TwinRest::new(STEP);
        let mut lengths = Vec::new();
        for _ in 0..9 {
            while twins.refresh(ms(8), ms(32)) {}
            lengths.push(twins.late_len);
            while !twins.refresh(ms(8), STEP) {}
        }
        assert_eq!(lengths, [4, 8, 16, 32, 64, 128, 256, 256, 256]);
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        assert_eq!(percentiles(&mut []), [0.0; 3]);
        assert_eq!(percentiles(&mut [7.0]), [7.0; 3]);
        let mut samples: Vec<f32> = (1..=100).rev().map(|n| n as f32).collect();
        assert_eq!(percentiles(&mut samples), [50.0, 95.0, 99.0]);
    }
}
