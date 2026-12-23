// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from azahar-rf src/core/arm/nce/arm_nce.cpp. Copyright 2026 Azahar Emulator Project.
//! Unit `arm-nce-host`: what a profiling build says of each core every ten seconds.
//!
//! The host's timer is not read for every run: on some hosts the kernel does the read for the program, at a fifth of a
//! microsecond, which for a game that calls the kernel a hundred thousand times a second is the larger part of what a call
//! costs here. One call of `run` in [`TIMED_CALLS`] is timed and stands for the others.

use super::host::{Host, Stop, Usage};
use super::shared::stop;
use super::support::tunable;
use super::sys::timer_now;
use cal3ds_api::regions::PAGE_BITS;
use cal3ds_api::{CpuState, VAddr};
use cal3ds_common::logging::PROFILING;
use cal3ds_mem::{AddressSpace, PageKind};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::atomic::Ordering::Relaxed;

const TIMED_CALLS: u64 = 16;
const REPORT_EVERY_MS: f64 = 10_000.0;

/// What came before a slice too short for the runner, in the same `run`.
#[derive(Clone, Copy, Debug)]
pub(super) enum CameBefore {
    Nothing,
    SliceEnd,
    Svc,
    Fault,
}

/// Times in ticks of the host's generic timer, summed over the timed calls.
#[derive(Clone, Copy, Debug)]
pub(super) enum Figure {
    Total,
    Svc,
    Jit,
    Prepare,
    ShortSlices,
}

/// What a page was before the emulator made an access there: an index of `fault_kinds`, and its marks.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PageBefore {
    kind: usize,
    marks: u32,
}

#[derive(Default)]
pub(super) struct Counts {
    /// When these began.
    since: Option<u64>,
    /// This call is timed.
    timing: bool,
    calls: u64,
    timed_calls: u64,
    times: [u64; 5],

    svc_by_number: HashMap<u32, u32>,
    stub_stops: u64,
    runs: u64,
    svcs: u64,
    preempts: u64,
    faults: u64,
    faults_emulated: u64,
    undefined: u64,
    pub jit_steps: u64,
    pub jit_slices: u64,
    /// Slices the JIT ran for short vectors, and those of them that began with the program's write of the status register
    /// caught by the runner.
    pub vector_slices: u64,
    pub vector_stops: u64,
    jit_short_after: [u64; 4],
    jit_short_ticks: u64,
    /// Without those of the JIT.
    ticks: u64,
    /// The runner's processor's clock at each run, in GHz.
    speed_sum: f64,
    speeds: Option<(f64, f64)>,
    /// What the runs took and how much of it was the program's, from the clock the two sides share.
    guest_ns: f64,
    elapsed_ns: f64,
    /// Address and program counter.
    last_fault: (u32, u32),
    /// Word, signal and state.
    last_undefined: (u32, u32, u32),
    /// Accesses made by the emulator, by what the page was: memory with a pointer by now, not mapped, kept by the renderer
    /// and shown readable, kept by the renderer and not shown, anything else.
    fault_kinds: [u64; 5],
    fault_loads: u64,
    fault_stores: u64,
    fault_pages: HashMap<u32, u32>,
    fault_sites: HashMap<u32, u32>,
    /// By the marks the page had, with 0x1000 for a load on top.
    fault_marks: HashMap<u32, u32>,
    undefined_sites: HashMap<u32, u32>,

    // What the runner's own counts were when these began.
    answered_mark: u32,
    resumes_mark: (u32, u64),
    usage_mark: Usage,
}

impl Counts {
    pub fn starting_at(host: &Host) -> Self {
        Self { usage_mark: host.usage(), ..Self::default() }
    }

    /// The time, if this call is timed.
    pub fn now(&self) -> Option<u64> {
        self.timing.then(timer_now)
    }
    pub fn took(&mut self, figure: Figure, from: Option<u64>) {
        if let Some(from) = from {
            self.times[figure as usize] += timer_now() - from;
        }
    }
    pub fn begin_call(&mut self) -> Option<u64> {
        self.timing = PROFILING && self.calls.is_multiple_of(TIMED_CALLS);
        let now = self.now();
        if self.since.is_none() {
            self.since = now;
        }
        now
    }
    /// Whether it was timed.
    pub fn end_call(&mut self, started: Option<u64>) -> bool {
        self.took(Figure::Total, started);
        self.calls += 1;
        self.timed_calls += u64::from(self.timing);
        std::mem::take(&mut self.timing)
    }

    pub fn ran(&mut self, stop: &Stop, ns_per_count: f64, speed: Option<f64>, ticks: u64) {
        self.runs += 1;
        let speed = speed.unwrap_or(0.0);
        self.speed_sum += speed;
        let (min, max) = self.speeds.unwrap_or((speed, speed));
        self.speeds = Some((min.min(speed), max.max(speed)));
        self.guest_ns += stop.guest_counts as f64 * ns_per_count;
        self.elapsed_ns += stop.elapsed_counts as f64 * ns_per_count;
        self.stub_stops += u64::from(stop.via_stub);
        self.ticks += ticks;
        match stop.reason {
            stop::SVC => {
                self.svcs += 1;
                if PROFILING {
                    *self.svc_by_number.entry(stop.arg & 0x7F).or_default() += 1;
                }
            }
            stop::PREEMPT => self.preempts += 1,
            _ => {}
        }
    }
    pub fn short_slice(&mut self, after: CameBefore, ticks: u64, from: Option<u64>) {
        self.jit_short_after[after as usize] += 1;
        self.jit_short_ticks += ticks;
        self.took(Figure::ShortSlices, from);
    }
    /// The program stopped at an instruction that the host did not run.
    pub fn stopped_at(&mut self, stop: &Stop, state: &CpuState, space: &AddressSpace) -> PageBefore {
        let pc = state.ctx.r[15];
        if stop.reason != stop::FAULT {
            self.undefined += 1;
            self.last_undefined = (stop.arg, stop.arg2, state.ctx.cpsr);
            if PROFILING {
                *self.undefined_sites.entry(pc).or_default() += 1;
            }
            return PageBefore::default();
        }
        self.faults += 1;
        self.last_fault = (stop.arg, pc);
        if !PROFILING {
            return PageBefore::default();
        }
        /// Of `GuestMemory::describe_page`.
        const READABLE: u32 = 2;
        let page = (stop.arg >> PAGE_BITS) as usize;
        let marks = space.mem.describe_page(VAddr(stop.arg));
        let kind = space.table.kinds[page].load(Relaxed);
        let kind = match () {
            _ if !space.table.ptrs[page].load(Relaxed).is_null() => 0,
            _ if kind == PageKind::Unmapped as u8 => 1,
            _ if kind == PageKind::Cached as u8 => {
                if marks & READABLE != 0 {
                    2
                } else {
                    3
                }
            }
            _ => 4,
        };
        PageBefore { kind, marks }
    }
    /// The emulator made the access.
    pub fn emulated(&mut self, stop: &Stop, page: PageBefore, is_load: bool) {
        self.faults_emulated += 1;
        if PROFILING {
            *(if is_load { &mut self.fault_loads } else { &mut self.fault_stores }) += 1;
            self.fault_kinds[page.kind] += 1;
            *self.fault_pages.entry(stop.arg >> PAGE_BITS).or_default() += 1;
            *self.fault_sites.entry(self.last_fault.1).or_default() += 1;
            *self.fault_marks.entry(page.marks | if is_load { 0x1000 } else { 0 }).or_default() += 1;
        }
    }

    /// Every ten seconds. Each core begins to count again then.
    pub fn report(&mut self, core: usize, host: &Host, space: &AddressSpace) {
        let now = timer_now();
        let timer_ms = host.timer_ns_per_count() / 1e6;
        end_runner_on_request(host, now, timer_ms);
        let ms = (now - self.since.unwrap_or(now)) as f64 * timer_ms;
        if ms >= REPORT_EVERY_MS {
            self.lines(core, host, space, ms / 1e3).iter().for_each(|line| log::info!("{line}"));
            let block = host.core(core);
            *self = Self {
                since: Some(now),
                answered_mark: block.answered_calls.load(Relaxed),
                resumes_mark: (block.resumes.load(Relaxed), block.resume_wait_sum.load(Relaxed)),
                usage_mark: host.usage(),
                ..Self::default()
            };
        }
    }

    pub(super) fn lines(&self, core: usize, host: &Host, space: &AddressSpace, seconds: f64) -> Vec<String> {
        let mut lines = Vec::new();
        let rate = |count: u64| count as f64 / seconds;
        // For a time summed over the timed calls.
        let per_ms = host.timer_ns_per_count() / 1e6 * self.calls as f64 / self.timed_calls.max(1) as f64 / seconds;
        let ms = |figure: Figure| self.times[figure as usize] as f64 * per_ms;
        let ns_per_count = host.ns_per_count();
        let block = host.core(core);

        let resumes = block.resumes.load(Relaxed).wrapping_sub(self.resumes_mark.0);
        let resume_wait = block.resume_wait_sum.load(Relaxed).wrapping_sub(self.resumes_mark.1);
        lines.push(format!(
            "Native code execution's supervisor calls/s by number on core {core}:{}; {:.0}/s through stubs, {:.0}/s answered \
             in the runner, {} sites patched; from command to the program running {:.2} us; a round of the clock {:.2} ns",
            most(&self.svc_by_number, 5, 2, seconds),
            rate(self.stub_stops),
            rate(block.answered_calls.load(Relaxed).wrapping_sub(self.answered_mark).into()),
            block.sites_patched.load(Relaxed),
            resume_wait as f64 * ns_per_count / 1e3 / f64::from(resumes.max(1)),
            ns_per_count,
        ));
        let short: u64 = self.jit_short_after.iter().sum();
        lines.push(format!(
            "Native code execution, core {core}: {:.0} runs/s, {:.0} supervisor calls/s, {:.0} slices ended/s, {:.0} \
             faults/s ({:.0} made here; last at {:08X} by {:08X}), {:.0} undefined/s (last {:08X}), JIT {:.0} single/s \
             {:.0} slices/s ({short} short in all, {:.0} for short vectors, {:.0} of those from a write of the status \
             register caught, of {} such writes in the code); the program ran {:.1} ms/s of {:.1} ms/s in the runner; ms/s \
             in this core's run: {:.1} in all, {:.1} supervisor calls, {:.1} JIT",
            rate(self.runs),
            rate(self.svcs),
            rate(self.preempts),
            rate(self.faults),
            rate(self.faults_emulated),
            self.last_fault.0,
            self.last_fault.1,
            rate(self.undefined),
            self.last_undefined.0,
            rate(self.jit_steps),
            rate(self.jit_slices),
            rate(self.vector_slices),
            rate(self.vector_stops),
            host.fpscr_writes_caught(),
            self.guest_ns / 1e6 / seconds,
            self.elapsed_ns / 1e6 / seconds,
            ms(Figure::Total),
            ms(Figure::Svc),
            ms(Figure::Jit),
        ));
        let (slowest, fastest) = self.speeds.unwrap_or_default();
        let [nothing, slice_end, svc, fault] = self.jit_short_after.map(rate);
        lines.push(format!(
            "Native code execution's times, core {core}: {:.0} calls/s of run using {:.1}M ticks/s; the runner's processor \
             at {:.2} GHz ({slowest:.2} to {fastest:.2}); {:.1} ms/s preparing runs; short slices run by the JIT after \
             nothing {nothing:.0}/s, a slice's end {slice_end:.0}/s, a supervisor call {svc:.0}/s, a fault {fault:.0}/s, \
             {:.0} ticks each, {:.1} ms/s",
            rate(self.calls),
            self.ticks as f64 / 1e6 / seconds,
            self.speed_sum / self.runs.max(1) as f64,
            ms(Figure::Prepare),
            self.jit_short_ticks as f64 / short.max(1) as f64,
            ms(Figure::ShortSlices),
        ));
        if self.undefined != 0 {
            let mut sites = String::new();
            for (pc, count) in top(&self.undefined_sites, 6) {
                let word = space.to_phys(VAddr(pc & !3)).map_or(0, |_| space.read::<u32>(VAddr(pc & !3)));
                _ = write!(sites, " {pc:08X} ({word:08X}):{:.0}", rate(count.into()));
            }
            lines.push(format!(
                "Native code execution's instructions the host did not run, core {core}: {:.0}/s at {} places (address, the \
                 word there, a second):{sites}; the last by signal {} with the status register {:08X}",
                rate(self.undefined),
                self.undefined_sites.len(),
                self.last_undefined.1,
                self.last_undefined.2,
            ));
        }
        if self.faults_emulated != 0 {
            let table = |table: &HashMap<u32, u32>, digits| {
                format!("{} in all;{}", table.len(), most(table, 6, digits, seconds))
            };
            let [plain, unmapped, readable, hidden, other] = self.fault_kinds.map(rate);
            lines.push(format!(
                "Native code execution's accesses made by the emulator, core {core}: {:.0} loads/s and {:.0} stores/s; the \
                 page was plain memory by then {plain:.0}/s, not mapped {unmapped:.0}/s, kept by the renderer and readable \
                 {readable:.0}/s, kept by the renderer and not shown {hidden:.0}/s, something else {other:.0}/s; pages: {}; \
                 instructions: {}; by the page's marks (1 cached, 2 readable, 4 watched, 8 armed, 10 shut, 20 holds newer, \
                 40 a surface's cell, 80 a cell the GPU writes, 100 and 200 the runner's table for writes and reads, 400 a \
                 byte a surface covers, 800 a byte the GPU writes, 1000 a load): {}",
                rate(self.fault_loads),
                rate(self.fault_stores),
                table(&self.fault_pages, 5),
                table(&self.fault_sites, 8),
                table(&self.fault_marks, 4),
            ));
        }
        if core == 0 {
            // What the runner's thread cost as the kernel counts it, and the changes to the address space (of all cores).
            let (usage, mark) = (host.usage(), &self.usage_mark);
            let small = |get: fn(&Usage) -> u32| f64::from(get(&usage).wrapping_sub(get(mark))) / seconds;
            let large = |get: fn(&Usage) -> u64| rate(get(&usage) - get(mark));
            lines.push(format!(
                "Native code execution's runner: its thread took {:.0} page faults/s, ran {:.1} ms/s in the program and \
                 {:.1} ms/s in the kernel, was taken off its processor {:.0}/s, waited for an event {:.0}/s and went to \
                 sleep {:.0}/s; {} instructions replaced; beside what the renderer keeps the runner made {:.0} stores/s and \
                 {:.0} loads/s, {:.0}/s more to plain memory by now, {:.0}/s handed over, {} instructions through stubs for \
                 it ({} given back); the address space: {:.0} maps/s and {:.0} unmaps/s of {:.0} pages/s, handed over \
                 {:.0}/s in {:.1} ms/s",
                small(|usage| usage.faults),
                small(|usage| usage.user_ms),
                small(|usage| usage.kernel_ms),
                small(|usage| usage.switches),
                small(|usage| usage.rests),
                small(|usage| usage.sleeps),
                host.words_replaced(),
                small(|usage| usage.stores_beside),
                small(|usage| usage.loads_beside),
                small(|usage| usage.plain),
                small(|usage| usage.handed),
                usage.sites,
                usage.sites_dropped,
                large(|usage| usage.maps),
                large(|usage| usage.unmaps),
                large(|usage| usage.pages),
                large(|usage| usage.flushes),
                large(|usage| usage.flush_time) * host.timer_ns_per_count() / 1e6,
            ));
        }
        lines
    }
}

fn top(table: &HashMap<u32, u32>, count: usize) -> Vec<(u32, u32)> {
    let mut entries: Vec<_> = table.iter().map(|(key, count)| (*key, *count)).collect();
    entries.sort_unstable_by_key(|(key, count)| (std::cmp::Reverse(*count), *key));
    entries.truncate(count);
    entries
}
/// The entries that were counted most often, a second.
fn most(table: &HashMap<u32, u32>, count: usize, digits: usize, seconds: f64) -> String {
    let entries = top(table, count).into_iter();
    entries.map(|(key, count)| format!(" {key:0digits$X}:{:.0}", f64::from(count) / seconds)).collect()
}

/// Checking aid, looked at once a second: `debug.azahar.nce_end_runner` set to a new value ends the runner as a crash
/// would, to see the JIT take the game over. A value already there at the first look is not acted on.
fn end_runner_on_request(host: &Host, now: u64, timer_ms: f64) {
    /// When to look next, and what was there.
    static LOOK: Mutex<(u64, Option<i64>)> = Mutex::new((0, None));
    let mut look = LOOK.lock();
    if now < look.0 {
        return;
    }
    look.0 = now + (1e3 / timer_ms) as u64;
    let value = tunable("end_runner", 0);
    if look.1.replace(value).is_some_and(|before| before != value) && value != 0 {
        log::warn!("Native code execution: the runner is ended on request (debug.azahar.nce_end_runner)");
        host.end_runner_for_test();
    }
}
