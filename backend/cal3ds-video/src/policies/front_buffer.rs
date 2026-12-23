// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `raster-cache-policies`: when to write to a buffer that the display is showing (Android).
//!
//! Times are signed nanoseconds, points in time of `CLOCK_MONOTONIC`.

/// Periods of a display that can be written to without tearing. In modes of 90 Hz and more the panel reads almost all
/// of the time: the 0.63 ms between two pictures at 120 Hz are less than a copy of the screen takes. More than the
/// upper end is a display that idles, or a wrong value.
const ACTIVE_PERIOD_NS: std::ops::RangeInclusive<i64> = 14_000_000..=25_000_000;

/// State of the emulator and of one display.
#[derive(Clone, Copy, Debug)]
pub struct Display {
    pub enabled: bool,
    pub is_main_window: bool,
    pub is_low_refresh_rate: bool,
    pub vsync: bool,
    pub frame_limit_percent: f64,
    pub period_ns: i64,
    pub refresh_hz: f64,
    /// Highest refresh rate that the panel has.
    pub max_refresh_hz: f64,
    pub platform_supported: bool,
    /// Size of the picture. Only looked at for a second display, whose copies the CPU makes.
    pub source: (u32, u32),
}

/// When the display does not read the buffer, counted from the anchor of its clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdleWindow {
    /// A copy may begin.
    pub start_ns: i64,
    /// A copy may no longer begin.
    pub end_ns: i64,
    /// Time per refresh in which the panel gets no data.
    pub porch_ns: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopySchedule {
    pub sleep_until_ns: i64,
    pub target_cycle_ns: i64,
    /// When the display reads the buffer next. 0 if the clock is not known.
    pub target_vsync_ns: i64,
    /// An earlier picture has the refresh that this one would have had.
    pub deferred: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CopyFeedback {
    /// Time that was left.
    pub margin_ns: i64,
    /// What the frame pacer is to take for it.
    pub pacer_margin_ns: i64,
    /// The copy was not done in time.
    pub wrapped: bool,
    /// Use the swapchain from now on.
    pub fall_back: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecondaryClock {
    pub anchor_ns: i64,
    pub period_ns: i64,
    pub locked: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SecondaryProbe {
    /// Ask the display when this frame's transfer ends, and pass it to [`FrontBufferPacing::note_release_fence`].
    pub send: bool,
    /// The clock was not found. Use the swapchain from now on.
    pub timed_out: bool,
}

/// Paces copies to the front buffer into the time in which the display does not read it.
///
/// The clock of the main display is its VSync, the start of a transfer. That of a second display comes from the release
/// fences of its frames, which is the end of a transfer. If copies are late again and again, or no clock is found, this
/// gives up until it is made anew: after a change of the surface or the mode, a reset, or a loaded state.
#[derive(Clone, Debug, Default)]
pub struct FrontBufferPacing {
    last_target_ns: Option<i64>,
    wraps: u32,
    disengaged: bool,
    /// 0 before the first fence.
    anchor_ns: i64,
    /// 0 before it is measured.
    secondary_period_ns: i64,
    secondary_frames: u64,
}
impl FrontBufferPacing {
    /// Late copies until it gives up. One in time makes up for one that was late.
    pub const MAX_WRAPS: u32 = 8;
    /// Pictures of a second display until its clock has to be found, about two seconds.
    pub const CLOCK_TIMEOUT_FRAMES: u32 = 120;

    /// `None` where the front buffer cannot be used.
    pub fn idle_window(&self, display: &Display) -> Option<IdleWindow> {
        /// Least ratio of the highest refresh rate to the one in use. The panel then gets a picture in half of the time
        /// or less. One that has no more than 60 Hz takes all but 1 ms.
        const MIN_RATIO: f64 = 1.8;
        /// Not less than a quarter of the period is taken for a transfer, however fast the panel.
        const RATIO_CAP: f64 = 4.0;
        /// After the end of the transfer as it is estimated.
        const TRANSFER_GUARD_NS: i64 = 700_000;
        /// A copy takes the GPU 1.0 to 1.6 ms, and the barrier comes after it.
        const END_MARGIN_NS: i64 = 1_800_000;
        /// After the end of the transfer as the second display told it.
        const SECONDARY_START_GUARD_NS: i64 = 1_200_000;
        /// The CPU copies in 0.3 to 0.8 ms.
        const SECONDARY_END_MARGIN_NS: i64 = 1_000_000;
        const MIN_WINDOW_NS: i64 = 3_000_000;
        /// More is too much for the CPU to copy.
        const MAX_SECONDARY_PIXELS: u64 = 1280 * 960;

        if self.disengaged
            || !display.enabled
            || display.is_low_refresh_rate
            || !display.vsync
            || !display.platform_supported
            // Faster or slower than the console is not paced.
            || display.frame_limit_percent != 100.0
            || !ACTIVE_PERIOD_NS.contains(&display.period_ns)
            || display.refresh_hz <= 0.0
            || display.max_refresh_hz <= 0.0
        {
            return None;
        }
        let ratio = display.max_refresh_hz / display.refresh_hz;
        let pixels = u64::from(display.source.0) * u64::from(display.source.1);
        if ratio < MIN_RATIO || (!display.is_main_window && pixels > MAX_SECONDARY_PIXELS) {
            return None;
        }

        let transfer_ns = (display.period_ns as f64 / ratio.min(RATIO_CAP)) as i64;
        let porch_ns = display.period_ns - transfer_ns;
        let (start_ns, end_ns) = if display.is_main_window {
            (transfer_ns + TRANSFER_GUARD_NS, display.period_ns - END_MARGIN_NS)
        } else {
            (SECONDARY_START_GUARD_NS, porch_ns - SECONDARY_END_MARGIN_NS)
        };
        (end_ns - start_ns >= MIN_WINDOW_NS).then_some(IdleWindow { start_ns, end_ns, porch_ns })
    }

    /// When to copy, so that it falls into the window. `cycle_end_ns` is the time from the anchor to the next transfer:
    /// the period for the main display, the porch for a second one. 0 stands for the period.
    pub fn schedule(
        &self,
        now_ns: i64,
        anchor_ns: i64,
        period_ns: i64,
        window: &IdleWindow,
        cycle_end_ns: i64,
    ) -> CopySchedule {
        if anchor_ns <= 0 || period_ns <= 0 {
            return CopySchedule { sleep_until_ns: now_ns, ..CopySchedule::default() };
        }
        // The anchor may be in the future.
        let since = now_ns - anchor_ns;
        let phase = since.rem_euclid(period_ns);
        let mut cycle = now_ns - phase;
        let mut start = now_ns;
        if phase < window.start_ns {
            start = cycle + window.start_ns;
        } else if phase > window.end_ns {
            cycle += period_ns;
            start = cycle + window.start_ns;
        }

        let mut vsync = cycle + if cycle_end_ns > 0 { cycle_end_ns } else { period_ns };
        // One picture per refresh. The points in time are compared, with half a period to spare, and not numbers of
        // refreshes: a real panel is a little off the period it says it has (16.656 ms for 16.667), so that a number would
        // jump every half minute and hold back a frame for nothing.
        let deferred = self.last_target_ns.is_some_and(|last| vsync <= last + period_ns / 2);
        if let Some(last) = self.last_target_ns.filter(|_| deferred) {
            let deficit = last + period_ns - vsync;
            let advance = ((deficit + period_ns / 2) / period_ns).max(1) * period_ns;
            cycle += advance;
            vsync += advance;
            start = cycle + window.start_ns;
        }
        CopySchedule { sleep_until_ns: start.max(now_ns), target_cycle_ns: cycle, target_vsync_ns: vsync, deferred }
    }

    /// The copy for a refresh is done, after a sleep of `slept_ns` until its window.
    pub fn note_copied(&mut self, done_ns: i64, target_vsync_ns: i64, slept_ns: i64) -> CopyFeedback {
        /// Taken off the margin, so that the pacer aims for the middle of the window and 3 ms of jitter do no harm.
        const PACER_CUSHION_NS: i64 = 2_500_000;

        if target_vsync_ns <= 0 {
            return CopyFeedback::default();
        }
        self.last_target_ns = Some(target_vsync_ns);

        let margin = target_vsync_ns - done_ns;
        let wrapped = margin < 0;
        if wrapped {
            self.wraps += 1;
            self.disengaged |= self.wraps >= Self::MAX_WRAPS;
        } else {
            self.wraps = self.wraps.saturating_sub(1);
        }
        CopyFeedback {
            margin_ns: margin.max(0),
            // The sleep was no work.
            pacer_margin_ns: (margin + slept_ns.max(0) - PACER_CUSHION_NS).max(0),
            wrapped,
            fall_back: self.disengaged,
        }
    }

    /// When a second display was done with the transfer of a frame. `nominal_period_ns` is the period it says it has.
    pub fn note_release_fence(&mut self, fence_ns: i64, nominal_period_ns: i64) -> SecondaryClock {
        /// Refreshes between two fences that a period can be measured from: with less the jitter of a frame counts too
        /// much, with more the number of refreshes is not sure.
        const PROBE_REFRESHES: std::ops::RangeInclusive<i64> = 5..=300;

        if fence_ns <= 0 {
            return self.secondary_clock();
        }
        let before = std::mem::replace(&mut self.anchor_ns, fence_ns);
        if before > 0 && fence_ns > before {
            let time = (fence_ns - before) as f64;
            let known = [self.secondary_period_ns, nominal_period_ns].into_iter().find(|&period| period > 0);
            let refreshes = (time / known.unwrap_or(16_666_667) as f64).round() as i64;
            if PROBE_REFRESHES.contains(&refreshes) {
                let measured = (time / refreshes as f64).round() as i64;
                if ACTIVE_PERIOD_NS.contains(&measured) {
                    self.secondary_period_ns = match self.secondary_period_ns {
                        0 => measured,
                        old => (old * 3 + measured) / 4,
                    };
                }
            }
        }
        self.secondary_clock()
    }
    /// Once per picture of a second display.
    pub fn step_secondary(&mut self) -> SecondaryProbe {
        /// Three probes to find the clock, then one every two seconds: it drifts by less than 0.1 ms, and the compositor
        /// has next to nothing to do.
        const FIRST_PROBES: [u64; 3] = [10, 25, 40];
        const PROBE_INTERVAL: u64 = 120;

        self.secondary_frames += 1;
        if !self.secondary_clock().locked && self.secondary_frames >= u64::from(Self::CLOCK_TIMEOUT_FRAMES) {
            self.disengaged = true;
            return SecondaryProbe { send: false, timed_out: true };
        }
        let send =
            FIRST_PROBES.contains(&self.secondary_frames) || self.secondary_frames.is_multiple_of(PROBE_INTERVAL);
        SecondaryProbe { send, timed_out: false }
    }
    pub fn secondary_clock(&self) -> SecondaryClock {
        SecondaryClock {
            anchor_ns: self.anchor_ns,
            period_ns: self.secondary_period_ns,
            locked: self.anchor_ns > 0 && ACTIVE_PERIOD_NS.contains(&self.secondary_period_ns),
        }
    }

    /// It has given up.
    pub fn is_disengaged(&self) -> bool {
        self.disengaged
    }
}
