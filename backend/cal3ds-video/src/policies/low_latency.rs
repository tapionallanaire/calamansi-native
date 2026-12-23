// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: how long before its refresh a picture has to be ready, in the low latency mode.
//!
//! Times are signed nanoseconds.

const MS: i64 = 1_000_000;

/// Reports of the display that are kept.
const WINDOW: usize = 32;
/// Ready this long before the display takes the picture.
const READY_TARGET_NS: i64 = 2 * MS;
/// A picture may be this much later than wanted before it counts as slipped.
const SLIP_SLACK_NS: i64 = 1_500_000;
const MAX_BACKOFF_NS: i64 = 8 * MS;

/// What the frame pacer schedules by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeadTargets {
    pub wanted_lead_ns: i64,
    /// Less than this, and the picture will not make its refresh.
    pub needed_lead_ns: i64,
    pub most_lead_ns: i64,
    /// More than this ahead, and the schedule starts anew.
    pub most_queued_ahead_ns: i64,
    /// Most that the speed is changed by, as a part of it.
    pub max_correction: f64,
    /// The same while more than half a refresh ahead.
    pub max_catch_up: f64,
    /// Change of speed per nanosecond of error.
    pub correction_gain: f64,
}

/// Lead times for the frame pacer that are one or two refreshes shorter than its own.
///
/// The pacer adds the greatest lead to the greatest work it has seen. This takes the two together, for each picture that
/// was shown, and of those the 95th percentile: one slow frame does not count, but jitter that keeps coming back does.
/// It backs off for a while when pictures miss their refresh.
#[derive(Clone, Debug, Default)]
pub struct LowLatencyPacing {
    needs: [i64; WINDOW],
    samples: u32,
    backoff_ns: i64,
    calm_frames: u32,
}
impl LowLatencyPacing {
    /// A picture was shown. `need_ns` is the time it took from the hand-over to the display, without waits for an image
    /// and without the margin the display reports; `None` if it reports none.
    pub fn note_displayed(&mut self, need_ns: Option<i64>, missed_refresh: bool) {
        const MISS_STEP_NS: i64 = 1_500_000;
        /// Pictures in time, one after the other, until the backoff goes down by a step.
        const CALM_FRAMES: u32 = 90;
        const CALM_DECAY_NS: i64 = 500_000;

        if let Some(need) = need_ns {
            self.needs[self.samples as usize % WINDOW] = need.max(0);
            self.samples = self.samples.wrapping_add(1);
        }
        if missed_refresh {
            self.back_off(MISS_STEP_NS);
            return;
        }
        self.calm_frames += 1;
        if self.calm_frames >= CALM_FRAMES {
            self.backoff_ns = (self.backoff_ns - CALM_DECAY_NS).max(0);
            self.calm_frames = 0;
        }
    }
    /// A picture was handed over too late for its refresh.
    pub fn note_slip(&mut self) {
        self.back_off(MS);
    }
    fn back_off(&mut self, step: i64) {
        self.backoff_ns = (self.backoff_ns + step).min(MAX_BACKOFF_NS);
        self.calm_frames = 0;
    }

    /// `period_ns` is that of the display and `step_ns` that of the pictures. `fallback` has the lead and work of the
    /// pacer, for as long as the display has reported too little.
    pub fn targets(&self, period_ns: f64, step_ns: f64, has_reports: bool, fallback: (i64, i64)) -> LeadTargets {
        const MIN_REPORTS: u32 = 8;
        /// In pictures. The pacer itself has 3; this leaves room to back off in scenes where the GPU and the compositor
        /// take more than one and a half refreshes.
        const MOST_LEAD: f64 = 2.0;
        /// In pictures, 2 in the pacer itself.
        const MOST_QUEUED_AHEAD: f64 = 0.75;
        /// Without reports: more than half a refresh, and against jitter.
        const NO_REPORT_BASE_NS: i64 = 2 * MS;
        const NO_REPORT_MARGIN_NS: i64 = 2 * MS;

        let floor = ((period_ns / 8.0) as i64).max(1);
        let most_lead = ((MOST_LEAD * step_ns).round() as i64).max(floor);
        let (need, margin) = if has_reports && self.samples >= MIN_REPORTS {
            (self.need().clamp(floor, most_lead), READY_TARGET_NS)
        } else {
            let (lead, work) = fallback;
            let lead = lead.min((period_ns / 2.0) as i64 + NO_REPORT_BASE_NS);
            (lead + work.clamp(0, most_lead), NO_REPORT_MARGIN_NS)
        };
        let wanted = (need + margin + self.backoff_ns).min(most_lead);
        LeadTargets {
            wanted_lead_ns: wanted,
            needed_lead_ns: (wanted - (margin + SLIP_SLACK_NS)).max(floor),
            most_lead_ns: most_lead,
            most_queued_ahead_ns: ((MOST_QUEUED_AHEAD * step_ns).round() as i64).max(floor),
            // Twice as fast as the pacer itself, for less time out of phase.
            max_correction: 0.006,
            max_catch_up: 0.018,
            correction_gain: 0.0025 / 5_000_000.0,
        }
    }
    /// The 95th percentile of what the last pictures needed.
    fn need(&self) -> i64 {
        let count = WINDOW.min(self.samples as usize);
        let mut needs = self.needs;
        *needs[..count].select_nth_unstable((count - 1).min(count * 19 / 20)).1
    }

    /// What is added to the lead after misses and slips.
    pub fn backoff_ns(&self) -> i64 {
        self.backoff_ns
    }
    pub fn samples(&self) -> u32 {
        self.samples
    }
}
