// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: what profiling builds write to the log of the program that runs.

use crate::interface::KernelFacts;
use crate::jit_asm::Location;
use crate::jit_direct::Guest;
use crate::{CpuEnv, RunContext};
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_common::logging::trace_markers::note_guest_ticks;
use std::fmt::Write;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The clock is not read for every call: on some hosts that goes through the kernel, at a fifth of a microsecond, which
/// for a game that calls the kernel a hundred thousand times a second would be a good part of what is measured. One run in
/// so many is timed, its supervisor calls with it, and stands for the others.
const TIMED_RUNS: u64 = 16;
const INTERVAL: Duration = Duration::from_secs(10);

/// How often each core's program calls the kernel, how long the core ran and how much emulated time it counted, every ten
/// seconds: to set against the same game run natively, whose emulated time per instruction is an estimate.
#[derive(Default)]
pub struct Figures(Vec<Core>);

struct Core {
    since: Instant,
    calls: u64,
    by_number: [u64; 128],
    runs: u64,
    timed_runs: u64,
    ticks: u64,
    run_time: Duration,
    call_time: Duration,
    /// Runs that came back with time of their slice left,
    with_time_left: u64,
    time_left: u64,
    /// and those of them that were not halted.
    left_unhalted: u64,
    /// By reason: reschedule, breakpoint, fault.
    halted: [u64; 3],
}

impl Default for Core {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            calls: 0,
            by_number: [0; 128],
            runs: 0,
            timed_runs: 0,
            ticks: 0,
            run_time: Duration::ZERO,
            call_time: Duration::ZERO,
            with_time_left: 0,
            time_left: 0,
            left_unhalted: 0,
            halted: [0; 3],
        }
    }
}

impl Figures {
    /// Runs it, and looks at how it goes.
    pub fn measure(&mut self, cx: &mut RunContext<'_>, run: impl FnOnce(&mut RunContext<'_>) -> Halt) -> Halt {
        if self.0.len() <= cx.core {
            self.0.resize_with(cx.core + 1, Core::default);
        }
        let core = &mut self.0[cx.core];
        let timing = core.runs.is_multiple_of(TIMED_RUNS);
        let start = timing.then(Instant::now);
        let mut env = Measured { inner: &mut *cx.env, core, id: cx.core, timing };
        let halt = run(&mut RunContext { core: cx.core, space: cx.space, monitor: cx.monitor, env: &mut env });
        let Measured { inner, core, .. } = env;
        if let Some(start) = start {
            core.run_time += start.elapsed();
            core.timed_runs += 1;
        }
        core.runs += 1;
        let left = inner.ticks_left();
        if left != 0 {
            core.with_time_left += 1;
            core.time_left += left;
            core.left_unhalted += u64::from(halt == Halt::SliceEnd);
        }
        match halt {
            Halt::SliceEnd => {}
            Halt::Reschedule => core.halted[0] += 1,
            Halt::Breakpoint => core.halted[1] += 1,
            Halt::Fault { .. } => core.halted[2] += 1,
        }
        halt
    }
}

struct Measured<'a> {
    inner: &'a mut dyn CpuEnv,
    core: &'a mut Core,
    id: usize,
    timing: bool,
}

impl CpuEnv for Measured<'_> {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        let start = self.timing.then(Instant::now);
        let exit = self.inner.svc(state, number);
        if let Some(start) = start {
            self.core.call_time += start.elapsed();
        }
        self.core.calls += 1;
        self.core.by_number[number as usize & 0x7F] += 1;
        if self.core.calls & 0x3F == 1 && self.core.since.elapsed() >= INTERVAL {
            log::info!("{}", self.core.line(self.id, self.core.since.elapsed()));
            *self.core = Core::default();
        }
        exit
    }
    fn ticks_left(&self) -> u64 {
        self.inner.ticks_left()
    }
    fn add_ticks(&mut self, ticks: u64) {
        note_guest_ticks(ticks);
        self.core.ticks += ticks;
        self.inner.add_ticks(ticks);
    }
    fn breakpoint(&self, pc: VAddr) -> bool {
        self.inner.breakpoint(pc)
    }
    fn debugging(&self) -> bool {
        self.inner.debugging()
    }
    fn kernel_facts(&self) -> Option<KernelFacts> {
        self.inner.kernel_facts()
    }
}

impl Core {
    fn line(&self, id: usize, time: Duration) -> String {
        let seconds = time.as_secs_f64();
        let rate = |count: u64| count as f64 / seconds;
        let mut by_number: Vec<_> = self.by_number.iter().enumerate().filter(|(_, count)| **count != 0).collect();
        by_number.sort_by_key(|&(_, count)| std::cmp::Reverse(*count));
        let mut top = String::new();
        for (number, count) in by_number.into_iter().take(5) {
            let _ = write!(top, " {number:02X}:{:.0}", rate(*count));
        }
        let timed = self.runs as f64 / self.timed_runs.max(1) as f64 / seconds * 1e3;
        let [reschedule, breakpoint, fault] = self.halted.map(rate);
        // (A run that comes back with time left and was not halted has counted its time in other ticks than the timer's.)
        format!(
            "JIT core {id}: {:.0} supervisor calls/s; by number:{top}; {:.0} runs/s using {:.1}M ticks/s; ms/s in this core's \
             run: {:.1} in all, {:.1} supervisor calls; runs that came back with time left {:.0}/s ({:.0} ticks left each), \
             {:.0}/s of them not halted; halted {:.0}/s (reschedule {reschedule:.0}, breakpoint {breakpoint:.0}, fault \
             {fault:.0})",
            rate(self.calls),
            rate(self.runs),
            rate(self.ticks) / 1e6,
            self.run_time.as_secs_f64() * timed,
            self.call_time.as_secs_f64() * timed,
            rate(self.with_time_left),
            self.time_left as f64 / self.with_time_left.max(1) as f64,
            rate(self.left_unhalted),
            reschedule + breakpoint + fault,
        )
    }
}

/// Says which of the instructions a program waits with (YIELD, WFE, WFI, SEV) are in what was translated: they do nothing,
/// so a program that waits in a loop of them runs that loop for all the time it is given.
pub fn note_hints(guest: &dyn Guest, location: Location, code: impl Iterator<Item = Range<u32>>) {
    const NAMES: [&str; 4] = ["YIELD", "WFE", "WFI", "SEV"];
    static COUNTS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
    let step = if location.thumb() { 2 } else { 4 };
    for pc in code.flat_map(|range| range.step_by(step)) {
        let Some(hint) = guest.read_code(VAddr(pc & !3)).and_then(|word| hint_in(word, pc, location.thumb())) else {
            continue;
        };
        let count = COUNTS[hint].fetch_add(1, Relaxed) + 1;
        // The first few of each, then every time the count doubles.
        if count <= 4 || count.is_power_of_two() {
            let set = if location.thumb() { "Thumb" } else { "ARM" };
            log::info!("Guest code waits with {} at {pc:08X} ({set}): {count} places translated so far", NAMES[hint]);
        }
    }
}
/// `word` is the whole word that `pc` is in. From 0 on for YIELD, WFE, WFI and SEV.
fn hint_in(word: u32, pc: u32, thumb: bool) -> Option<usize> {
    let half = (word >> ((pc & 2) * 8)) & 0xFFFF;
    let hint = match thumb {
        true if half & 0xFF0F == 0xBF00 => half >> 4 & 0xF,
        false if word & 0x0FFF_FFF0 == 0x0320_F000 => word & 0xF,
        _ => return None,
    };
    (1..=4).contains(&hint).then(|| hint as usize - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints() {
        assert_eq!(hint_in(0xE320_F003, 0, false), Some(2), "WFI");
        assert_eq!(hint_in(0xE320_F000, 0, false), None, "NOP");
        assert_eq!(hint_in(0xE320_F014, 0, false), None);
        assert_eq!(hint_in(0xBF40_BF10, 0, true), Some(0), "YIELD");
        assert_eq!(hint_in(0xBF40_BF10, 2, true), Some(3), "SEV");
        assert_eq!(hint_in(0xBF50_BF18, 0, true), None, "IT");
        assert_eq!(hint_in(0xBF50_BF18, 2, true), None);
    }

    #[test]
    fn a_line() {
        let mut core = Core { calls: 100, runs: 32, timed_runs: 2, ticks: 20_000_000, ..Core::default() };
        core.by_number[0x32] = 90;
        core.by_number[0x24] = 10;
        core.halted[0] = 60;
        core.run_time = Duration::from_millis(100);
        let line = core.line(1, Duration::from_secs(10));
        assert!(
            line.starts_with("JIT core 1: 10 supervisor calls/s; by number: 32:9 24:1; 3 runs/s using 2.0M"),
            "{line}"
        );
        assert!(line.contains("run: 160.0 in all"), "{line}");
    }
}
