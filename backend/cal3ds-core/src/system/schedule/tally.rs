// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/core.cpp (`SliceTally`). Copyright Citra / Azahar Emulator Project contributors.
//! Unit `core-root-system`: profiling builds log every ten seconds what the slices of the cores look like, and what
//! cuts them short: a core that is behind the others and runs alone, or what is next on a core's timer.

use super::MAX_CORES;
use cal3ds_common::logging::PROFILING;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const SHORT: i64 = 8_000;
const PERIOD: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct SliceTally {
    since: Option<Instant>,
    checks: u64,
    /// By core: ran or idled alone, because it was behind.
    catch_ups: [u64; MAX_CORES],
    catch_up_ticks: i64,
    rounds: u64,
    /// By the core whose event made the round short.
    short: [u64; MAX_CORES],
    short_ticks: i64,
    short_by_event: HashMap<&'static str, u64>,
    /// Short rounds whose event was the one that made the short round before as well.
    same_event: u64,
    last_event: Option<i64>,
    /// What the core that set a short round did with it: nothing to run, ran all of it, ran less.
    idle: u64,
    ran_all: u64,
    ran_less: u64,
    ran_less_ticks: i64,
}

impl SliceTally {
    /// At each slice.
    pub(super) fn report(&mut self) {
        if !PROFILING {
            return;
        }
        self.checks += 1;
        if !self.checks.is_multiple_of(256) {
            return;
        }
        let passed = self.since.get_or_insert_with(Instant::now).elapsed();
        if passed >= PERIOD {
            log::info!("{}", self.text(passed.as_secs_f64()));
            *self = Self { since: Some(Instant::now()), last_event: self.last_event, ..Self::default() };
        }
    }
    pub(super) fn note_catch_up(&mut self, core: usize, ticks: i64) {
        if PROFILING {
            self.catch_ups[core] += 1;
            self.catch_up_ticks += ticks;
        }
    }
    /// `next` is what comes next on the core that made the round `ticks` long. Returns whether that is short.
    pub(super) fn note_round(&mut self, ticks: i64, core: Option<usize>, next: Option<(&'static str, i64)>) -> bool {
        self.rounds += 1;
        let Some(core) = core.filter(|_| ticks < SHORT) else { return false };
        self.short[core] += 1;
        self.short_ticks += ticks;
        let (name, time) = next.unzip();
        *self.short_by_event.entry(name.unwrap_or("nothing")).or_default() += 1;
        self.same_event += u64::from(time.is_some() && time == self.last_event);
        self.last_event = time;
        true
    }
    /// The core that made a round short had `given` ticks and ran `ran` of them; `None` if it had nothing to run.
    pub(super) fn note_short_run(&mut self, given: i64, ran: Option<i64>) {
        match ran {
            None => self.idle += 1,
            Some(ran) if ran >= given => self.ran_all += 1,
            Some(ran) => {
                self.ran_less += 1;
                self.ran_less_ticks += ran;
            }
        }
    }

    fn text(&self, seconds: f64) -> String {
        let rate = |count: u64| format!("{:.0}/s", count as f64 / seconds);
        let each = |ticks: i64, count: u64| ticks as f64 / count.max(1) as f64;
        let by_core = |counts: &[u64; MAX_CORES]| counts.map(rate).join(", ");
        let (short, catch_ups) = (self.short.iter().sum(), self.catch_ups.iter().sum());
        let mut events: Vec<_> = self.short_by_event.iter().collect();
        events.sort_by_key(|(name, count)| (std::cmp::Reverse(**count), **name));
        let events: Vec<_> = events.iter().take(4).map(|(name, count)| format!("{name} {}", rate(**count))).collect();
        format!(
            "Slices: {} rounds of all cores, {} under {SHORT} ticks ({:.0} ticks each; set by cores 0 to 3: {}; next on \
             that core's timer: {}; the same event as the short round before {}; that core then had nothing to run {}, \
             ran all of it {}, ran less {}, {:.0} ticks each); {} of a core behind the others alone ({:.0} ticks each; \
             cores 0 to 3: {})",
            rate(self.rounds),
            rate(short),
            each(self.short_ticks, short),
            by_core(&self.short),
            events.join("; "),
            rate(self.same_event),
            rate(self.idle),
            rate(self.ran_all),
            rate(self.ran_less),
            each(self.ran_less_ticks, self.ran_less),
            rate(catch_ups),
            each(self.catch_up_ticks, catch_ups),
            by_core(&self.catch_ups),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_rounds_are_told_apart() {
        let mut tally = SliceTally::default();
        assert!(!tally.note_round(SHORT, Some(0), Some(("VBlank", 5))));
        assert!(!tally.note_round(100, None, None));
        for (name, time) in [("DSP tick", 7), ("DSP tick", 7), ("VBlank", 9), ("DSP tick", 11)] {
            assert!(tally.note_round(1000, Some(1), Some((name, time))));
        }
        tally.note_short_run(1000, None);
        tally.note_short_run(1000, Some(1010));
        tally.note_short_run(1000, Some(300));
        let text = tally.text(1.0);
        for part in [
            "Slices: 6/s rounds of all cores, 4/s under 8000 ticks (1000 ticks each; set by cores 0 to 3: 0/s, 4/s, 0/s, 0/s",
            "timer: DSP tick 3/s; VBlank 1/s; the same event as the short round before 1/s",
            "nothing to run 1/s, ran all of it 1/s, ran less 1/s, 300 ticks each",
        ] {
            assert!(text.contains(part), "{text}");
        }
    }
}
