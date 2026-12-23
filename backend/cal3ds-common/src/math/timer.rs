// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-math-strings`: stopwatch and wall clock (`common/timer.h`).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Stopwatch. Unlike the C++ it does not follow the wall clock, so setting the clock does not end a timeout.
#[derive(Clone, Debug)]
pub struct Timer {
    updated: Instant,
    started: Option<Instant>,
    running: bool,
}

impl Timer {
    /// Not started, but updated.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self { updated: Instant::now(), started: None, running: false }
    }
    pub fn start(&mut self) {
        self.started = Some(Instant::now());
        self.running = true;
    }
    pub fn stop(&mut self) {
        self.updated = Instant::now();
        self.running = false;
    }
    pub fn update(&mut self) {
        self.updated = Instant::now();
    }
    /// Since the last [`Self::update`] or [`Self::stop`].
    pub fn time_difference(&self) -> Duration {
        self.updated.elapsed()
    }
    /// Leaves the time since the last update out of the elapsed time, to make up for a paused game.
    pub fn add_time_difference(&mut self) {
        let difference = self.time_difference();
        self.started = self.started.map(|started| started + difference);
    }
    /// Since the start, until now or the stop. 1 ms before the first start, so that rates can divide by it.
    pub fn elapsed(&self) -> Duration {
        self.since_start().unwrap_or(Duration::from_millis(1))
    }
    /// `hours:minutes:seconds:milliseconds`, all 0 before the first start.
    pub fn elapsed_formatted(&self) -> String {
        let ms = self.since_start().unwrap_or_default().as_millis();
        let seconds = ms / 1000;
        format!("{:02}:{:02}:{:02}:{:03}", seconds / 3600, seconds / 60 % 60, seconds % 60, ms % 1000)
    }
    fn since_start(&self) -> Option<Duration> {
        let end = if self.running { Instant::now() } else { self.updated };
        self.started.map(|started| end.saturating_duration_since(started))
    }
}

/// Wall clock, since 1970 in UTC.
pub fn unix_time() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Seconds since 1970 as a clock on the wall of the user shows them, with daylight saving time.
pub fn local_unix_seconds() -> i64 {
    let now = unix_time().as_secs() as i64;
    now + local_offset(now)
}

/// The local time as `minutes:seconds:milliseconds`.
pub fn local_time_formatted() -> String {
    let now = unix_time();
    let seconds = now.as_secs() as i64;
    let local = seconds + local_offset(seconds);
    format!("{:02}:{:02}:{:03}", local.div_euclid(60).rem_euclid(60), local.rem_euclid(60), now.subsec_millis())
}

/// Seconds that the local time is ahead of UTC.
#[cfg(unix)]
fn local_offset(time: i64) -> i64 {
    let time = time as libc::time_t;
    // SAFETY: `tm` is plain data that localtime_r fills in; it stays zero, that is UTC, if the call fails.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut local);
        local.tm_gmtoff as i64
    }
}
/// Seconds that the local time is ahead of UTC.
#[cfg(windows)]
fn local_offset(time: i64) -> i64 {
    unsafe extern "C" {
        fn _localtime64_s(local: *mut [i32; 9], time: *const i64) -> i32;
        fn _mkgmtime64(utc: *mut [i32; 9]) -> i64;
    }
    // SAFETY: `struct tm` of the Windows C runtime is nine ints.
    unsafe {
        let mut local = [0; 9];
        if _localtime64_s(&mut local, &time) == 0 { _mkgmtime64(&mut local) - time } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopwatch() {
        let mut timer = Timer::new();
        assert_eq!(timer.elapsed(), Duration::from_millis(1));
        assert_eq!(timer.elapsed_formatted(), "00:00:00:000");
        timer.start();
        std::thread::sleep(Duration::from_millis(5));
        assert!(timer.elapsed() >= Duration::from_millis(5));
        timer.stop();
        let stopped = timer.elapsed();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(timer.elapsed(), stopped);
        assert!(timer.time_difference() >= Duration::from_millis(5));

        timer.started = Some(timer.updated - Duration::from_millis(3 * 3_600_000 + 25 * 60_000 + 45_678));
        assert_eq!(timer.elapsed_formatted(), "03:25:45:678");
        timer.add_time_difference();
        assert!(timer.elapsed() <= Duration::from_millis(3 * 3_600_000 + 25 * 60_000 + 45_673));
    }

    #[test]
    fn local_time() {
        let offset = local_unix_seconds() - unix_time().as_secs() as i64;
        assert!((-13 * 3600..=15 * 3600).contains(&offset), "{offset}");
        assert_eq!(local_time_formatted().len(), "00:00:000".len());
    }
}
