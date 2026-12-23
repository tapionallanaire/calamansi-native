// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jit-fuzz`: programs for one question each, how fast the recompiler is, and what it makes of code
//! (`directbench.cpp`, `directdump.cpp` and the commands of `jitfuzz.cpp`).

use super::compare::RUNNING;
use super::machine::*;
use super::programs::*;
use cal3ds_api::VAddr;
use cal3ds_api::regions::{FCRAM_PADDR, LINEAR_HEAP_VADDR, PAGE_SIZE};
use cal3ds_cpu::jit_asm::Location;
use cal3ds_cpu::jit_direct::{self, Config, Guest, Layout, Origin, Region};
use cal3ds_cpu::jit_runtime::{JitRuntime, Translated};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, Write};
use std::ops::Range;
use std::time::{Duration, Instant};

/// Default NaNs and flush to zero, as games run.
const RUN_FAST: u32 = 0x0300_0000;
/// Where nothing is: a program that goes there is done.
const DONE: u32 = 0x100;

const NO_JIT: &str = "the recompiler does not run on this host";

fn machine(kind: &EngineKind, mode: Mode, program: &[u32]) -> Result<Machine, String> {
    let mut machine = Machine::new(kind, mode).ok_or(NO_JIT)?.for_programs();
    machine.load(&Program::arm(program).image());
    Ok(machine)
}

/// So much time that it does not matter.
const UNLIMITED: u64 = 1_000_000_000;

/// From the start of the program with these registers, given `piece` ticks at a time, until it is done. How long that took.
fn run(machine: &mut Machine, registers: &[(usize, u32)], piece: u64) -> Duration {
    let mut start = cal3ds_api::CpuState::default();
    (start.ctx.cpsr, start.ctx.fpscr) = (USER, RUN_FAST);
    start.ctx.r[15] = CODE_BASE;
    for &(register, value) in registers {
        start.ctx.r[register] = value;
    }
    machine.state = start;
    let from = Instant::now();
    loop {
        machine.env.ticks_left = piece;
        if machine.go().0.is_some() {
            return from.elapsed();
        }
    }
}

fn nanoseconds(time: Duration, times: u32) -> f64 {
    time.as_secs_f64() * 1e9 / times as f64
}

/// A program that goes round and round by returns to an address it has made up, which is nowhere the recompiler has it
/// look at its time: it has to come back all the same. Where it was each time.
pub fn stuck(kind: &EngineKind) -> Result<[u32; 3], String> {
    // ldr lr, [pc]; bx lr; and the address of the first of them
    let mut m = machine(kind, Mode::View, &[0xE59F_E000, 0xE12F_FF1E, CODE_BASE])?;
    m.state.ctx.cpsr = USER;
    Ok([(); 3].map(|()| {
        m.state.ctx.r[15] = CODE_BASE;
        m.env.ticks_left = 3000;
        RUNNING.begin(0, 0);
        m.slice();
        RUNNING.end();
        println!("came back with {} of 3000 ticks left, at {:08x}", m.env.ticks_left, m.state.ctx.r[15]);
        m.state.ctx.r[15]
    }))
}

/// How long a copy loop takes, before and after its accesses have faulted as often as it takes for them to look first.
pub fn demote(kind: &EngineKind) -> Result<(), String> {
    let program = [
        0xE8B1_07F8, // ldm r1!, {r3-r10}
        0xE252_2020, // subs r2, r2, #32
        0xE8A0_07F8, // stm r0!, {r3-r10}
        0xCAFF_FFFB, // bgt to the first
        0xE591_4000, // ldr r4, [r1]
        0xE12F_FF1E, // bx lr
    ];
    let mut m = machine(kind, Mode::ViewFaults, &program)?;
    let mut copy = |to: u32, times: u32| {
        let turn = [(0, DATA_BASE + to), (1, DATA_BASE), (2, 0x800), (14, DONE)];
        nanoseconds((0..times).map(|_| run(&mut m, &turn, UNLIMITED)).sum(), times * 64)
    };
    println!("a turn of the loop (32 bytes), ns: {:.1} before", copy(0x3000, 20000));
    // Page 1 takes no writes.
    println!("  {:.0} where it faults", copy(0x1000, 3));
    println!("  {:.1} after", copy(0x3000, 20000));
    println!("  {:.0} where it faulted", copy(0x1000, 300));
    print!("{}", m.figures());
    Ok(())
}

/// How long it takes to go to another floating point mode and back, and through a loop in it.
pub fn modes(kind: &EngineKind) -> Result<(), String> {
    // 0, #0x00400000 and #0x00030000
    for (bits, name) in [(0, "the same mode"), (0x501, "another rounding"), (0x803, "vectors of four")] {
        let program = [
            0xEEF1_1A10,        // vmrs r1, fpscr
            0xE381_2000 | bits, // orr r2, r1, #bits
            0xE3A0_3014,        // 0x08: mov r3, #20
            0xEEE1_2A10,        // vmsr fpscr, r2
            0xE58D_3000,        // 0x10: str r3, [sp]
            0xEE08_4A00,        // vmla.f32 s8, s16, s0
            0xE59D_3000,        // ldr r3, [sp]
            0xEE4A_4A20,        // vmla.f32 s9, s20, s1
            0xE253_3001,        // subs r3, r3, #1
            0x1AFF_FFF9,        // bne 0x10
            0xEEE1_1A10,        // vmsr fpscr, r1
            0xEB00_0003,        // bl 0x40
            0xE250_0001,        // subs r0, r0, #1
            0x1AFF_FFF3,        // bne 0x08
            0xE1A0_F00B,        // mov pc, r11
            0xE1A0_0000,        // nop
            0xE12F_FF1E,        // 0x40: bx lr
        ];
        let mut m = machine(kind, Mode::View, &program)?;
        let times = [(); 3].map(|()| run(&mut m, &[(0, 300), (11, DONE), (13, DATA_BASE + 0x100)], UNLIMITED));
        println!("{name:<16}: {:.0} ns for there and back with 20 turns of the loop", nanoseconds(times[2], 300));
    }
    Ok(())
}

/// How long calls take of a routine that calls another one, from many places.
pub fn calls(kind: &EngineKind) -> Result<(), String> {
    const PLACES: u32 = 24;
    const TURNS: u32 = 20000;
    let mut program = vec![0xE3A0_4000]; // mov r4, #0
    let mut calls = Vec::new();
    for _ in 0..PLACES {
        program.push(0xE284_4001); // add r4, r4, #1
        calls.push(program.len());
        program.push(0);
    }
    program.push(0xE250_0001); // subs r0, r0, #1
    program.push(branch(1u32.wrapping_sub(program.len() as u32 + 1), false, 0x1000_0000)); // bne
    program.push(0xE1A0_F00B); // mov pc, r11
    let routine = program.len();
    // push {r5, lr}; add r5, r4, r4; the call; add r4, r4, r5; pop {r5, pc}
    program.extend([0xE92D_4020, 0xE084_5004, 0, 0xE084_4005, 0xE8BD_8020]);
    let leaf = program.len();
    program.extend([0xE021_1004, 0xE12F_FF1E]); // eor r1, r1, r4; bx lr
    let to = |from: usize, target: usize| branch((target - from - 1) as u32, true, ALWAYS);
    for call in calls {
        // Every other one calls the inner routine.
        program[call] = to(call, if call % 4 == 1 { leaf } else { routine });
    }
    program[routine + 2] = to(routine + 2, leaf);
    let mut m = machine(kind, Mode::View, &program)?;
    for _ in 0..3 {
        let time = run(&mut m, &[(0, TURNS), (11, DONE), (13, DATA_BASE + 0x800)], UNLIMITED);
        println!("{:.2} ns a call from the loop", nanoseconds(time, TURNS * PLACES));
    }
    Ok(())
}

/// A loop whose conditional branch back follows a comparison, entered at that comparison and followed by a long run of
/// code, given its time in small pieces (as the emulator does from one event to the next): it must come to its end as
/// other code does, with the same registers. With time paid ahead for the blocks after the loop at its branch back, a
/// return with less time than that left at the comparison again without a step on, every time (found in Mario Kart 7's
/// number formatting, 2026-11-29). How many runs, and how many of those failed.
pub fn back_edge(reference: &EngineKind, test: &EngineKind) -> Result<(u32, u32), String> {
    let mut program = vec![
        0xEA00_0001, // 0x00: b 0x0C (the comparison)
        0xE282_2003, // 0x04: add r2, r2, #3
        0xE240_0001, // 0x08: sub r0, r0, #1
        0xE350_0000, // 0x0C: cmp r0, #0
        0x1AFF_FFFB, // 0x10: bne 0x04
        // The flags are set again before anything after the loop looks at them, so the comparison is made with the branch
        // (and the program is left there, at the comparison).
        0xE353_0000, // 0x14: cmp r3, #0
    ];
    program.extend([0xE283_3001; 40]); // add r3, r3, #1
    program.push(0xE1A0_F00B); // mov pc, r11
    let mut sides = [machine(reference, Mode::View, &program)?, machine(test, Mode::View, &program)?];
    let (mut runs, mut failed) = (0, 0);
    for slice in 1..=40 {
        for turns in (1..=20).step_by(3) {
            let ends = sides.each_mut().map(|m| {
                m.clear_code();
                (m.env.slice, m.env.ticks_left) = (slice, 200_000);
                m.state = Default::default();
                (m.state.ctx.cpsr, m.state.ctx.fpscr) = (USER, RUN_FAST);
                for (register, value) in [(0, turns), (11, DONE), (13, DATA_BASE + 0x800), (15, CODE_BASE)] {
                    m.state.ctx.r[register] = value;
                }
                (m.go().0, m.state.ctx.r)
            });
            runs += 1;
            if ends[0].0 != Some(DONE) || ends[0] != ends[1] {
                failed += 1;
                if failed <= 5 {
                    let [a, b] = ends.map(|(stopped_at, r)| {
                        let end = if stopped_at.is_some() { "ended" } else { "DID NOT END" };
                        format!("{end} (r2 {}, r3 {}, pc {:08x})", r[2], r[3], r[15])
                    });
                    println!("slice {slice}, {turns} turns: reference {a}, test {b}");
                }
            }
        }
    }
    println!("backedge: {runs} runs, {failed} failed");
    Ok((runs, failed))
}

pub struct Kernel<'a> {
    /// ARM code as it lies at `CODE_BASE`: it is entered at its first word with r0 = `which`, r1 = a work area, r2 = its
    /// size and r3 = `turns`, and returns a sum in r0.
    pub code: &'a [u8],
    pub which: u32,
    pub turns: u32,
    /// Not 0: the time is given in pieces of that many ticks, as the emulator gives it from one event to the next.
    pub slice: u64,
    /// The first of them has what is translated when it is needed in it.
    pub times: u32,
    /// More counters, by the processor's own numbers.
    pub events: &'a [u64],
}

/// What a program of the guest's costs: time, and by the processor's counters the host's instructions and cycles in user
/// mode. The same bytes can be run on a 32-bit processor itself, where they must give the same sum. The sums.
pub fn kernel(kind: &EngineKind, plan: &Kernel<'_>) -> Result<Vec<u32>, String> {
    const WORK_SIZE: u32 = 16 << 20;
    let mut m = Machine::new(kind, Mode::View).ok_or(NO_JIT)?;
    let physical = cal3ds_api::PAddr(DATA_BASE - LINEAR_HEAP_VADDR + FCRAM_PADDR);
    m.memory.space.map(VAddr(DATA_BASE), WORK_SIZE, physical);
    m.memory.map(CODE_BASE, (plan.code.len() as u32).max(1));
    m.memory.write(CODE_BASE, plan.code);
    m.code.push(CODE_BASE..CODE_BASE + plan.code.len() as u32);
    // (Nobody knows whether the program writes among its code.)
    m.announce(CODE_BASE..CODE_BASE + (plan.code.len() as u32).next_multiple_of(PAGE_SIZE), false);
    if matches!(kind, EngineKind::Jit(options) if options.ahead) {
        let placed = m.place_all(Location::new(VAddr(CODE_BASE), USER, RUN_FAST));
        println!("translated ahead: {placed} pieces");
    }
    let piece = if plan.slice == 0 { UNLIMITED } else { plan.slice };
    let mut counters = Counters::new(plan.events);
    let mut sums = Vec::new();
    for _ in 0..plan.times {
        let start = [
            (0, plan.which),
            (1, DATA_BASE + 0x10000),
            (2, 8 << 20),
            (3, plan.turns),
            (13, DATA_BASE + WORK_SIZE - 64),
            (14, DONE),
        ];
        counters.start();
        let time = run(&mut m, &start, piece);
        let counted = counters.stop();
        print!("{} {}: {:.3} ms, result {:08x}", plan.which, plan.turns, time.as_secs_f64() * 1e3, m.state.ctx.r[0]);
        match &counted[..] {
            [Some(instructions), Some(cycles), ..] => print!(", instructions {instructions}, cycles {cycles}"),
            _ => print!(", no counters"),
        }
        for (event, count) in plan.events.iter().zip(&counted[2.min(counted.len())..]) {
            print!(", event {event:x}: {}", count.map_or("none".into(), |count| count.to_string()));
        }
        let end = m.state.ctx.r[15];
        println!("{}", if end == DONE { String::new() } else { format!(" (STOPPED AT {end:08x})") });
        sums.push(m.state.ctx.r[0]);
    }
    print!("{}", m.figures());
    Ok(sums)
}

/// Counters of the processor for this thread in user mode, on the processor it is on now. Without any where there are
/// none to be had.
struct Counters(Vec<Option<i32>>);

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Counters {
    const DISABLED_WITHOUT_KERNEL_AND_HYPERVISOR: u64 = 1 | 1 << 5 | 1 << 6;
    const ENABLE: u32 = 0x2400;
    const DISABLE: u32 = 0x2401;
    const RESET: u32 = 0x2403;

    fn new(events: &[u64]) -> Self {
        const HARDWARE: u32 = 0;
        const RAW: u32 = 4;
        let hardware = [1, 0].map(|config| (HARDWARE, config)); // Instructions, cycles
        let all = hardware.into_iter().chain(events.iter().map(|&event| (RAW, event)));
        Self(all.map(|(kind, config)| Self::open(kind, config)).collect())
    }
    fn open(kind: u32, config: u64) -> Option<i32> {
        // `perf_event_attr` as it was at first: type and size, config, period, sample and read formats, flags, and
        // three words that stay 0.
        const SIZE: u64 = 64;
        let flags = Self::DISABLED_WITHOUT_KERNEL_AND_HYPERVISOR;
        let attr: [u64; 8] = [kind as u64 | SIZE << 32, config, 0, 0, 0, flags, 0, 0];
        // SAFETY: the kernel reads `SIZE` bytes from `attr`.
        let file = unsafe {
            libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, libc::sched_getcpu(), -1, 0 as libc::c_ulong)
        };
        (file >= 0).then_some(file as i32)
    }
    fn each(&self, request: u32) {
        for &file in self.0.iter().flatten() {
            // SAFETY: a counter of our own; the requests take no pointer.
            unsafe { libc::ioctl(file, request as _, 0) };
        }
    }
    fn start(&mut self) {
        self.each(Self::RESET);
        self.each(Self::ENABLE);
    }
    fn stop(&mut self) -> Vec<Option<u64>> {
        self.each(Self::DISABLE);
        let read = |&file: &i32| {
            let mut count = 0u64;
            // SAFETY: a counter has 8 bytes to give.
            (unsafe { libc::read(file, (&raw mut count).cast(), 8) } == 8).then_some(count)
        };
        self.0.iter().map(|file| file.as_ref().and_then(read)).collect()
    }
}
#[cfg(any(target_os = "linux", target_os = "android"))]
impl Drop for Counters {
    fn drop(&mut self) {
        for &file in self.0.iter().flatten() {
            // SAFETY: opened by us, closed once.
            unsafe { libc::close(file) };
        }
    }
}
#[cfg(not(any(target_os = "linux", target_os = "android")))]
impl Counters {
    fn new(_: &[u64]) -> Self {
        Self(Vec::new())
    }
    fn start(&mut self) {}
    fn stop(&mut self) -> Vec<Option<u64>> {
        self.0.iter().map(|_| None).collect()
    }
}

// How long it takes to translate, and what comes out

/// The program image: nothing writes there.
const READ_ONLY: Range<u32> = 0x0010_0000..0x0400_0000;

/// Code from a file, without memory of a guest.
struct Listed<'a> {
    word: &'a dyn Fn(u32) -> Option<u32>,
    is_known: &'a dyn Fn(Location) -> bool,
}
impl Guest for Listed<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        (self.word)(addr.0)
    }
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        READ_ONLY.contains(&addr.0).then(|| (self.word)(addr.0).unwrap_or(0x1234_5678))
    }
    fn is_known(&self, location: Location) -> bool {
        (self.is_known)(location)
    }
    fn is_checked(&self, _: VAddr) -> bool {
        false
    }
}

/// The state of the C++'s recompiler, so that what comes out can be held against what the C++ makes.
fn listed_config() -> Config {
    Config {
        layout: Layout { pc: 0x54, fp_registers: 0x60, fpscr_nzcv: 0x14, dispatch_table: 0x498, ..Layout::default() },
        guard_size: 8 << 30,
        pinned_fp_registers: 24,
        ..Config::default()
    }
}

/// How long the direct translator takes for a program's code: every entry is translated, as they come.
pub fn bench(corpus: &Corpus, passes: u32) {
    let config = listed_config();
    // By pages, or the time is that of looking for the words.
    let pages: HashMap<u32, Vec<u32>> = corpus.pages().into_iter().collect();
    let word = |at: u32| {
        let word = pages.get(&(at & !0xFFF))?[(at & 0xFFF) as usize / 4];
        (word != 0 && word != STOP_WORD).then_some(word)
    };
    for _ in 0..passes {
        let mut known = HashSet::new();
        let (mut regions, mut refused, mut instructions, mut host, mut over_500) = (0, 0, 0, 0, 0);
        let mut longest = Duration::ZERO;
        let start = Instant::now();
        for &entry in &corpus.entries {
            let location = Location::new(VAddr(entry), USER, RUN_FAST);
            if known.contains(&location) {
                continue;
            }
            let from = Instant::now();
            let is_known = |location| known.contains(&location);
            let region = jit_direct::translate(&config, &Listed { word: &word, is_known: &is_known }, location);
            let took = from.elapsed();
            longest = longest.max(took);
            over_500 += (took > Duration::from_micros(500)) as u32;
            let Some(region) = region else {
                refused += 1;
                continue;
            };
            known.extend(region.entries.iter().map(|(entry, _)| *entry));
            regions += 1;
            instructions += region.num_instructions;
            host += region.code.len();
        }
        let us = start.elapsed().as_secs_f64() * 1e6;
        println!(
            "{} words, {} entries: {regions} regions ({refused} refused), {instructions} instructions, {} KB of code, {} \
             blocks; {:.1} ms, {:.1} us a region, {:.3} us an instruction, longest {} us, {over_500} over 500 us",
            corpus.words.len(),
            corpus.entries.len(),
            host * 4 / 1024,
            known.len(),
            us / 1000.0,
            us / regions as f64,
            us / instructions as f64,
            longest.as_micros()
        );
    }
}

/// The code of every entry put in place, translated ahead or when it is needed. It is never run.
pub fn bench_placing(corpus: &Corpus, passes: u32) -> Result<(), String> {
    let memory = Memory::new(Mode::View);
    let config = direct_config(&memory.space);
    let word = |at: u32| corpus.words.get(&(at & !3)).copied().filter(|&word| word != 0);
    let ms = |time: Duration| time.as_secs_f64() * 1e3;
    let locations = || corpus.entries.iter().map(|&entry| Location::new(VAddr(entry), USER, RUN_FAST));
    for ahead in (0..passes).flat_map(|_| [false, true]) {
        let mut runtime = JitRuntime::new(CODE_BYTES).ok_or(NO_JIT)?;
        runtime.use_space(&memory.space);
        let start = Instant::now();
        let mut made: Vec<(Location, Region)> = Vec::new();
        let mut refused = 0;
        if ahead {
            let mut known = HashSet::new();
            for location in locations() {
                let is_known = |location| known.contains(&location);
                if is_known(location) {
                    continue;
                }
                match jit_direct::translate(&config, &Listed { word: &word, is_known: &is_known }, location) {
                    Some(region) => {
                        known.extend(region.entries.iter().map(|(entry, _)| *entry));
                        made.push((location, region));
                    }
                    None => refused += 1,
                }
            }
        }
        let between = Instant::now();
        let (mut placed, mut translating, mut longest) = (0, Duration::ZERO, Duration::ZERO);
        for (location, region) in made {
            let from = Instant::now();
            runtime.insert(location, Translated::Direct(region));
            longest = longest.max(from.elapsed());
            placed += 1;
        }
        for location in locations().filter(|_| !ahead) {
            let from = Instant::now();
            let is_known = |location| runtime.contains(location);
            if is_known(location) {
                continue;
            }
            let region = jit_direct::translate(&config, &Listed { word: &word, is_known: &is_known }, location);
            translating += from.elapsed();
            match region {
                Some(region) => {
                    runtime.insert(location, Translated::Direct(region));
                    placed += 1;
                }
                None => refused += 1,
            }
            longest = longest.max(from.elapsed());
        }
        println!(
            "{}: ahead {:.1} ms; then {:.1} ms, {:.1} of them to translate: {placed} put in place, {refused} refused, \
             longest {:.2} ms",
            if ahead { "translated ahead" } else { "when needed" },
            ms(between - start),
            ms(between.elapsed()),
            ms(translating),
            ms(longest)
        );
    }
    Ok(())
}

/// What the direct translator makes of a program's code.
///
/// In: lines `w ADDRESS WORD` (guest memory), `f FPSCR` (its mode), `n COUNT` (the most instructions at once), `s COUNT`
/// (floating point registers that stay in those of the host), `e ADDRESS` (translate from there, unless it has been
/// already) and `k ADDRESS` (there is code for it, as a store of code translated ahead knows), all numbers hexadecimal.
/// `C`, `A`, `H`, `M`, `K`, `T` and `B` with 0 or 1 set `literal_constants`, `literal_addresses`, `host_returns`,
/// `merge_time`, `cold_apart`, `count_cycles` and `link_blocks` of [`Config`], `W BITS` which words of the thread's state
/// may be read. `u`: every word given so far that the translator has no code for.
///
/// Out: for each region `r ENTRY INSTRUCTIONS HOST_WORDS`, then for each piece of it `p GUEST_PC OFFSET` (bit 0 set: the
/// end of the block behind it; 2: code out of the way) and its code as `c WORD...`; `x ENTRY` if there is none; `U ADDRESS WORD` for `u`.
pub fn dump(input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    let mut config = listed_config();
    let mut words = BTreeMap::new();
    let mut known = HashSet::new();
    let mut fpscr = 0;
    for line in input.lines() {
        let line = line?;
        let mut parts = line.split_whitespace();
        let what = parts.next().unwrap_or("");
        let numbers: Vec<u32> = parts.map_while(|part| u32::from_str_radix(part, 16).ok()).collect();
        let location = |at: u32| Location::new(VAddr(at), USER, fpscr);
        match (what, &numbers[..]) {
            ("w", &[address, word, ..]) => {
                words.insert(address, word);
            }
            ("u", _) => {
                for (&address, &word) in &words {
                    if !jit_direct::supports(&config, location(address), word) {
                        writeln!(output, "U {address:x} {word:x}")?;
                    }
                }
            }
            ("f", &[value, ..]) => fpscr = value,
            ("n", &[value, ..]) => config.most_instructions = value as usize,
            ("s", &[value, ..]) => config.pinned_fp_registers = value as u8,
            ("C", &[value, ..]) => config.literal_constants = value != 0,
            ("A", &[value, ..]) => config.literal_addresses = value != 0,
            ("H", &[value, ..]) => config.host_returns = value != 0,
            ("M", &[value, ..]) => config.merge_time = value != 0,
            ("K", &[value, ..]) => config.cold_apart = value != 0,
            ("T", &[value, ..]) => config.count_cycles = value != 0,
            ("B", &[value, ..]) => config.link_blocks = value != 0,
            ("W", &[value, ..]) => config.thread_words = value as u8,
            ("k", &[at, ..]) => {
                known.insert(location(at));
            }
            ("e", &[at, ..]) if !known.contains(&location(at)) => {
                let word = |at: u32| words.get(&at).copied();
                let is_known = |location| known.contains(&location);
                let guest = Listed { word: &word, is_known: &is_known };
                let Some(region) = jit_direct::translate(&config, &guest, location(at)) else {
                    writeln!(output, "x {at:x}")?;
                    continue;
                };
                known.extend(region.entries.iter().map(|(entry, _)| *entry));
                writeln!(output, "r {at:x} {:x} {:x}", region.num_instructions, region.code.len())?;
                for (offset, origin) in &region.origins {
                    let pc = match origin {
                        Origin::Instruction(pc) => pc.0,
                        Origin::BlockEnd(pc) => pc.0 | 1,
                        Origin::Cold => 2,
                    };
                    writeln!(output, "p {pc:x} {offset:x}")?;
                }
                let code: String = region.code.iter().map(|word| format!(" {word:x}")).collect();
                writeln!(output, "c{code}")?;
            }
            _ => {}
        }
    }
    Ok(())
}
