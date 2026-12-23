// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `common-hitch-tracker`: what the audio output reported lately.

use super::OutputReport;
use super::tracker::{SECOND, to_ms};
use std::fmt::Write;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

pub const SIZE: usize = 4096;
/// Requests a summary looks at, at most.
pub const MOST: usize = 2048;

struct Entry {
    /// Frames wanted, missing, buffered and dropped, 16 bits each from the lowest.
    report: AtomicU64,
    /// The speed in millionths in the lower half, then the frames mixed ahead and the margin.
    rates: AtomicU64,
    time: AtomicI64,
}

/// A ring written by the audio thread alone, which must not wait for a lock.
pub struct AudioRing {
    entries: [Entry; SIZE],
    next: AtomicU32,
    sample_rate: AtomicU32,
}

impl AudioRing {
    pub const fn new() -> Self {
        Self {
            entries: [const { Entry { report: AtomicU64::new(0), rates: AtomicU64::new(0), time: AtomicI64::new(0) } };
                SIZE],
            next: AtomicU32::new(0),
            sample_rate: AtomicU32::new(0),
        }
    }

    pub fn push(&self, report: &OutputReport, now: i64) {
        let packed = |fields: [u32; 4]| {
            fields.into_iter().rev().fold(0, |all, frames| all << 16 | u64::from(frames.min(0xFFFF)))
        };
        let next = self.next.load(Ordering::Relaxed);
        let entry = &self.entries[next as usize % SIZE];
        let counts = packed([report.wanted, report.missing, report.buffered, report.dropped]);
        let rate = (report.rate.clamp(0.0, 4.0) * 1e6) as u32;
        entry.report.store(counts, Ordering::Relaxed);
        entry.rates.store(packed([0, 0, report.ahead, report.margin]) | u64::from(rate), Ordering::Relaxed);
        entry.time.store(now, Ordering::Relaxed);
        self.sample_rate.store(report.sample_rate, Ordering::Relaxed);
        self.next.store(next.wrapping_add(1), Ordering::Release);
    }

    /// The last ten seconds: how much sound was waiting each time the device asked for some, and how often there was not
    /// enough.
    pub fn summarize(&self, text: &mut String, now: i64) {
        let next = self.next.load(Ordering::Acquire);
        let rate = self.sample_rate.load(Ordering::Relaxed);
        if next == 0 || rate == 0 {
            return;
        }
        let mut levels = Vec::with_capacity(MOST);
        let (mut wanted, mut dropped) = (0, 0);
        let (mut gaps, mut late) = (Stretches::default(), Stretches::default());
        let mut margin = 0;
        let (mut slowest, mut fastest) = (u32::MAX, 0);
        let (mut newest, mut oldest, mut longest_pause) = (0, 0, 0);
        // The oldest entry may be the one that is being written.
        for back in 1..=next.min(SIZE as u32 - 1) {
            let entry = &self.entries[next.wrapping_sub(back) as usize % SIZE];
            let time = entry.time.load(Ordering::Relaxed);
            if levels.len() == MOST || time < now - 10 * SECOND {
                break;
            }
            let report = entry.report.load(Ordering::Relaxed);
            let rates = entry.rates.load(Ordering::Relaxed);
            let field = |of: u64, which: u32| of >> (16 * which) & 0xFFFF;
            wanted += field(report, 0);
            gaps.add(field(report, 1));
            dropped += field(report, 3);
            late.add(field(rates, 2));
            slowest = slowest.min(rates as u32);
            fastest = fastest.max(rates as u32);
            if levels.is_empty() {
                margin = field(rates, 3);
                newest = time;
            } else {
                longest_pause = longest_pause.max(oldest - time);
            }
            oldest = time;
            levels.push(field(report, 2));
        }
        if levels.is_empty() {
            text.push_str("\naudio: the device is not asking for sound");
            return;
        }
        levels.sort_unstable();
        let count = levels.len();
        let period = if count > 1 { to_ms(newest - oldest) / (count - 1) as f64 } else { 0.0 };
        let ms = |frames: u64| 1000.0 * frames as f64 / f64::from(rate);
        let _ = write!(
            text,
            "\naudio: {:.0}-{:.0} ms waiting (usually {:.0})",
            ms(levels[0]),
            ms(levels[count - 1]),
            ms(levels[count / 2])
        );
        if margin != 0 {
            let percent = |millionths: u32| f64::from(millionths) / 10000.0;
            let (slowest, fastest) = (percent(slowest), percent(fastest));
            let _ = write!(text, ", margin {:.0} ms, speed {slowest:.1}-{fastest:.1}%", ms(margin));
        }
        let _ = write!(
            text,
            ", {} gaps of {:.0} ms in all, {:.0} ms thrown away, asked for {:.1} ms every {period:.1} ms (longest {:.0})",
            gaps.count,
            ms(gaps.frames),
            ms(dropped),
            ms(wanted) / count as f64,
            to_ms(longest_pause)
        );
        if late.frames != 0 {
            let _ = write!(text, ", {:.0} ms mixed ahead of a late emulation {} times", ms(late.frames), late.count);
        }
    }
}

/// Requests in a row that came up short are one gap, however many they were.
#[derive(Default)]
struct Stretches {
    count: u32,
    frames: u64,
    inside: bool,
}
impl Stretches {
    fn add(&mut self, frames: u64) {
        self.count += u32::from(frames != 0 && !self.inside);
        self.inside = frames != 0;
        self.frames += frames;
    }
}
