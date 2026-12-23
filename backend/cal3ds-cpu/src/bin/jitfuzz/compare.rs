// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jit-fuzz`: the same programs on two engines, what comes out of them side by side, and a program that
//! differs made small.

use super::machine::*;
use super::programs::*;
use cal3ds_api::CpuState;
use cal3ds_cpu::jit_direct::STATISTICS;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

pub struct Pair {
    pub reference: Machine,
    pub test: Machine,
}

#[derive(Debug)]
pub enum Verdict {
    Same,
    /// Something is different, and is allowed to be.
    Excused(&'static str),
    /// Neither came to its end. (Where they are then depends on where the recompiler looks at the time.)
    Running,
    /// Only one came to its end, or both are somewhere else.
    Different {
        one_sided: bool,
        text: String,
    },
}

/// One program and what it begins with.
#[derive(Clone, Debug, PartialEq)]
pub struct Case {
    pub program: Program,
    pub start: CpuState,
    /// What chance decides inside of an engine, as where code of the other kind is.
    pub rng: u64,
}

impl Case {
    pub fn make(seed: u32, number: u64, options: &Options) -> Self {
        let mut rng = Rng::of_program(seed, number);
        let program = Maker { rng: &mut rng, options: *options }.program();
        let start = make_start(&mut rng, options);
        Self { program, start, rng: rng.next() }
    }
}

const REFERENCE: u32 = 0;
const TEST: u32 = 1;

impl Pair {
    /// `None`: no recompiler on this host.
    pub fn new(mode: Mode, reference: &EngineKind, test: &EngineKind, slice: u64) -> Option<Self> {
        let machine = |kind| {
            let mut machine = Machine::new(kind, mode)?;
            machine.env.slice = slice;
            machine.twice = reference.is_core() || test.is_core();
            Some(machine)
        };
        Some(Self { reference: machine(reference)?, test: machine(test)? })
    }
    pub fn for_programs(self) -> Self {
        Self { reference: self.reference.for_programs(), test: self.test.for_programs() }
    }
    pub fn for_corpus(self, corpus: &Corpus) -> Self {
        Self { reference: self.reference.for_corpus(corpus), test: self.test.for_corpus(corpus) }
    }

    /// `spoil`: the test begins with another r5, to see that a difference is found.
    pub fn compare(&mut self, case: &Case, data: &[u8], time: u64, spoil: bool) -> Verdict {
        self.compare_by(&case.start, data, case.rng, time, spoil, |machine, run| {
            machine.run_program(&case.program, run)
        })
    }
    pub fn compare_corpus(&mut self, corpus: &Corpus, case: &Case, data: &[u8], time: u64, spoil: bool) -> Verdict {
        self.compare_by(&case.start, data, case.rng, time, spoil, |machine, run| machine.run_corpus(corpus, run))
    }

    fn compare_by(
        &mut self,
        start: &CpuState,
        data: &[u8],
        rng: u64,
        mut time: u64,
        spoil: bool,
        run_on: impl Fn(&mut Machine, &Run<'_>) -> Outcome,
    ) -> Verdict {
        let mut other = *start;
        other.ctx.r[5] ^= if spoil { 0x1_0000 } else { 0 };
        for again in [true, false] {
            RUNNING.side.store(REFERENCE, Relaxed);
            let a = run_on(&mut self.reference, &Run { start, data, time, rng: Rng(rng) });
            RUNNING.side.store(TEST, Relaxed);
            let b = run_on(&mut self.test, &Run { start: &other, data, time, rng: Rng(rng) });
            // Both came back: who watches has nothing to say about what one program takes when it is made small.
            RUNNING.turns.fetch_add(2, Relaxed);
            // (A difference of the first time counts too, also where the second time comes to the same.)
            let mut turns = vec![(&a, &b)];
            turns.extend(a.first.as_deref().zip(b.first.as_deref()));
            let one_sided = turns.iter().any(|(a, b)| a.stopped_at.is_some() != b.stopped_at.is_some());
            // Time is not the same to all engines: one that was nearly there gets there with more of it.
            if one_sided && again {
                time *= 4;
                continue;
            }
            turns.retain(|(a, b)| a.stopped_at.is_some() || b.stopped_at.is_some());
            if turns.is_empty() {
                return Verdict::Running;
            }
            let text: String = turns.iter().map(|(a, b)| difference(a, b)).collect();
            if text.is_empty() {
                return Verdict::Same;
            }
            let wrote = (a.wrote_code || b.wrote_code).then_some("the program wrote into its own code");
            // A core has the code of earlier programs too, in part long after that was invalidated: once more without it.
            let ran_data = |machine: &mut Machine, start| {
                machine.has_run_data() && {
                    machine.clear_code();
                    run_on(machine, &Run { start, data, time, rng: Rng(rng) });
                    machine.has_run_data()
                }
            };
            let excuse = a.excuse.or(b.excuse).or(wrote).or_else(|| {
                let ran = ran_data(&mut self.reference, start) || ran_data(&mut self.test, &other);
                ran.then_some("data that is run as code, and may change itself")
            });
            return match excuse {
                Some(excuse) => Verdict::Excused(excuse),
                None => Verdict::Different { one_sided, text },
            };
        }
        unreachable!("the second time decides")
    }

    /// A smaller program that is still different: its end cut off, then instructions taken out one by one.
    pub fn shrink(&mut self, case: &Case, data: &[u8], time: u64, spoil: bool) -> Case {
        let mut case = case.clone();
        let mut differs = |case: &Case| matches!(self.compare(case, data, time, spoil), Verdict::Different { .. });
        loop {
            let before = case.program.clone();
            let mut cut = case.program.code.len();
            while cut > 0 {
                let mut smaller = case.clone();
                smaller.program.code.truncate(case.program.code.len() - cut);
                let breaks_call = smaller.program.thumb && smaller.program.code.last().is_some_and(is_first_half);
                if !breaks_call && differs(&smaller) {
                    case = smaller;
                    cut = cut.min(case.program.code.len());
                } else {
                    cut /= 2;
                }
            }
            // In place, so that branches lead to where they did.
            for at in (0..case.program.code.len()).rev() {
                let Some(program) = without(&case.program, at) else { continue };
                let smaller = Case { program, ..case.clone() };
                if differs(&smaller) {
                    case = smaller;
                }
            }
            if case.program == before {
                return case;
            }
        }
    }
}

/// The first half of a call of Thumb.
fn is_first_half(half: &u32) -> bool {
    half >> 11 == 0x1E
}

/// The program with nothing in place of the instruction at `at`. `None` if there is none already, or if it is the first
/// half of a call of Thumb, which goes with the second: each alone is something else to each engine.
pub fn without(program: &Program, at: usize) -> Option<Program> {
    let nop = if program.thumb { 0x46C0 } else { 0xE1A0_0000 };
    let one = program.code[at];
    if one == nop || program.thumb && is_first_half(&one) {
        return None;
    }
    let mut smaller = program.clone();
    smaller.code[at] = nop;
    if program.thumb && one >> 11 == 0x1F && at > 0 {
        smaller.code[at - 1] = nop;
    }
    Some(smaller)
}

/// Everything the guest can see that is not the same. Empty: nothing.
pub fn difference(a: &Outcome, b: &Outcome) -> String {
    let mut out = String::new();
    let mut line = |name: &str, a: u32, b: u32| {
        if a != b {
            writeln!(out, "  {name}: {a:08x} against {b:08x}").unwrap();
        }
    };
    let (one, two) = (&a.state, &b.state);
    for i in 0..16 {
        line(&format!("r{i}"), one.ctx.r[i], two.ctx.r[i]);
    }
    line("cpsr", one.ctx.cpsr, two.ctx.cpsr);
    line("fpscr", one.ctx.fpscr, two.ctx.fpscr);
    line("fpexc", one.ctx.fpexc, two.ctx.fpexc);
    for i in 0..64 {
        line(&format!("s{i}"), one.ctx.fpr[i], two.ctx.fpr[i]);
    }
    line("the thread's own word", one.uprw, two.uprw);
    line("the thread's address", one.tls, two.tls);
    line("kernel calls", a.calls, b.calls);
    line("what they were given", a.call_sum, b.call_sum);
    if a.stopped_at != b.stopped_at {
        let at = |outcome: &Outcome| outcome.stopped_at.map_or("nowhere".into(), |pc| format!("{pc:08x}"));
        writeln!(out, "  stopped at {} against {}", at(a), at(b)).unwrap();
    }
    for addr in a.stray.symmetric_difference(&b.stray).take(6) {
        let side = if a.stray.contains(addr) { "the reference" } else { "the test" };
        writeln!(out, "  {addr:08x}, where nothing is: written by {side} only").unwrap();
    }
    let bytes = a.data.iter().zip(&b.data).enumerate().filter(|(_, (a, b))| a != b);
    for (i, (a, b)) in bytes.take(6) {
        writeln!(out, "  memory {:08x}: {a:02x} against {b:02x}", DATA_BASE + i as u32).unwrap();
    }
    out
}

pub fn show_start(state: &CpuState) -> String {
    let mut text = format!("  start: cpsr {:08x} fpscr {:08x}\n ", state.ctx.cpsr, state.ctx.fpscr);
    for (i, r) in state.ctx.r.iter().enumerate() {
        text += &format!(" r{i}={r:08x}{}", if i == 7 { "\n " } else { "" });
    }
    text + "\n"
}

// Failures in a file

/// Lines that [`parse_cases`] reads. An ARM program is a corpus for `bench` and `dump` too.
pub fn format_case(case: &Case, comment: &str) -> String {
    let list = |words: &[u32]| words.iter().map(|word| format!(" {word:x}")).collect::<String>();
    let CpuState { ctx, tls, uprw } = &case.start;
    let mut text = String::new();
    for line in comment.lines() {
        text += &format!("# {line}\n");
    }
    text += &format!("p {:x} {:x} {:x} {tls:x} {uprw:x}\n", case.rng, ctx.cpsr, ctx.fpscr);
    text += &format!("r{}\nf{}\n", list(&ctx.r), list(&ctx.fpr));
    if case.program.thumb {
        return text + &format!("t{}\n\n", list(&case.program.code));
    }
    for (i, word) in case.program.code.iter().enumerate() {
        text += &format!("w {:x} {word:x}\n", CODE_BASE + i as u32 * 4);
    }
    text + &format!("e {CODE_BASE:x}\n\n")
}

pub fn parse_cases(text: &str) -> Result<Vec<Case>, String> {
    let mut cases: Vec<Case> = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let wrong = || format!("line {}: {line}", number + 1);
        let mut parts = line.split_whitespace();
        let Some(what) = parts.next().filter(|what| !what.starts_with('#') && *what != "e") else { continue };
        let numbers: Vec<u64> =
            parts.map(|part| u64::from_str_radix(part, 16)).collect::<Result<_, _>>().map_err(|_| wrong())?;
        let words: Vec<u32> = numbers.iter().map(|&number| number as u32).collect();
        if what == "p" {
            let [_, cpsr, fpscr, tls, uprw] = words[..] else { return Err(wrong()) };
            let mut start = CpuState { tls, uprw, ..CpuState::default() };
            (start.ctx.cpsr, start.ctx.fpscr) = (cpsr, fpscr);
            let program = Program { thumb: cpsr & 0x20 != 0, code: Vec::new() };
            cases.push(Case { program, start, rng: numbers[0] });
            continue;
        }
        let case = cases.last_mut().ok_or_else(wrong)?;
        match what {
            "r" => case.start.ctx.r = words.try_into().map_err(|_| wrong())?,
            "f" => case.start.ctx.fpr = words.try_into().map_err(|_| wrong())?,
            "t" => case.program.code = words,
            "w" if words.len() == 2 && words[0] == CODE_BASE + case.program.code.len() as u32 * 4 => {
                case.program.code.push(words[1]);
            }
            _ => return Err(wrong()),
        }
        if case.program.code.len() as u32 * case.program.size() > CODE_SIZE {
            return Err(wrong());
        }
    }
    Ok(cases)
}

// A program that does not come back, or ends all

pub struct Running {
    /// The number of the program,
    program: AtomicU64,
    seed: AtomicU32,
    side: AtomicU32,
    /// and how often one was begun or ended: odd while one is running.
    turns: AtomicU64,
}
pub static RUNNING: Running =
    Running { program: AtomicU64::new(0), seed: AtomicU32::new(0), side: AtomicU32::new(0), turns: AtomicU64::new(0) };

impl Running {
    pub fn begin(&self, seed: u32, program: u64) {
        self.seed.store(seed, Relaxed);
        self.program.store(program, Relaxed);
        self.turns.fetch_add(1, Relaxed);
    }
    pub fn end(&self) {
        self.turns.fetch_add(1, Relaxed);
    }
    fn which(&self) -> (u64, u32, &'static str) {
        let side = if self.side.load(Relaxed) == REFERENCE { "the reference" } else { "the test" };
        (self.program.load(Relaxed), self.seed.load(Relaxed), side)
    }
}

/// From now on a program that never comes back (it should, when the time given is up) is named instead of waited for, and
/// so is one that ends the whole process.
pub fn watch(limit: Duration) {
    std::thread::spawn(move || {
        let (mut last, mut since) = (0, Instant::now());
        loop {
            std::thread::sleep(limit.min(Duration::from_millis(500)));
            let turns = RUNNING.turns.load(Relaxed);
            if turns != last || turns.is_multiple_of(2) {
                (last, since) = (turns, Instant::now());
            } else if since.elapsed() > limit {
                let (program, seed, side) = RUNNING.which();
                println!("program {program} (seed {seed}) DOES NOT COME BACK on the side of {side}");
                std::process::exit(3);
            }
        }
    });
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        before(info);
        if !RUNNING.turns.load(Relaxed).is_multiple_of(2) {
            let (program, seed, side) = RUNNING.which();
            println!("program {program} (seed {seed}) ABORTS on the side of {side}");
            std::process::exit(4);
        }
    }));
    #[cfg(unix)]
    for signal in [libc::SIGABRT, libc::SIGILL, libc::SIGTRAP] {
        // SAFETY: the handler only reads atomics, writes to a descriptor and leaves.
        unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

/// Code that is no code, or broke off by itself. (No memory may be asked for here.)
#[cfg(unix)]
extern "C" fn on_signal(_: libc::c_int) {
    use std::io::Write;
    let mut line = [0u8; 160];
    let mut rest = &mut line[..];
    let (program, seed, side) = RUNNING.which();
    let _ = writeln!(rest, "program {program} (seed {seed}) ABORTS on the side of {side}");
    let left = rest.len();
    // SAFETY: `line` has that many bytes.
    unsafe {
        libc::write(1, line.as_ptr().cast(), line.len() - left);
        libc::_exit(4)
    }
}

// Many programs

/// What the command line says.
pub struct Plan {
    /// What was asked for, for the report
    pub title: String,
    pub mode: Mode,
    pub count: u64,
    pub seed: u32,
    pub reference: EngineKind,
    pub test: EngineKind,
    pub options: Options,
    pub spoil: bool,
    pub slice: u64,
    pub first: u64,
    pub show: bool,
    /// Only so many instructions of each program are kept; what follows them is where a program stops.
    pub cut: Option<usize>,
    pub skip: Option<std::ops::RangeInclusive<u64>>,
    pub corpus: Option<Corpus>,
    pub time: u64,
    /// Where programs that differ are added to, made small.
    pub save: Option<String>,
}

#[derive(Debug, Default)]
pub struct Totals {
    pub compared: u64,
    pub kernel_calls: u64,
    pub running: u64,
    pub one_sided: u64,
    pub different: u64,
    pub excused: HashMap<&'static str, u64>,
}

impl Totals {
    pub fn failed(&self) -> bool {
        self.different + self.one_sided != 0
    }
    pub fn count(&mut self, verdict: &Verdict) {
        match verdict {
            Verdict::Same => self.compared += 1,
            Verdict::Running => self.running += 1,
            Verdict::Excused(why) => *self.excused.entry(why).or_default() += 1,
            Verdict::Different { one_sided: true, .. } => self.one_sided += 1,
            Verdict::Different { .. } => self.different += 1,
        }
    }
}

/// `None`: no recompiler on this host.
pub fn fuzz(plan: &Plan) -> Option<Totals> {
    let new_pair = || {
        let pair = Pair::new(plan.mode, &plan.reference, &plan.test, plan.slice)?;
        Some(match &plan.corpus {
            Some(corpus) => pair.for_corpus(corpus),
            None => pair.for_programs(),
        })
    };
    let mut pair = new_pair()?;
    let made_up = made_up_data();
    let mut totals = Totals::default();
    for number in plan.first..plan.first + plan.count {
        if plan.skip.as_ref().is_some_and(|skip| skip.contains(&number)) {
            continue;
        }
        let (mut case, data) = match &plan.corpus {
            Some(corpus) => {
                let mut rng = Rng::of_program(plan.seed, number);
                let entry = rng.of(&corpus.entries);
                let (start, data) = make_corpus_start(&mut rng, entry);
                (Case { program: Program::default(), start, rng: rng.next() }, data)
            }
            None => (Case::make(plan.seed, number, &plan.options), made_up.clone()),
        };
        if let Some(cut) = plan.cut {
            case.program.code.truncate(cut);
        }
        let shown = || match &plan.corpus {
            // The first instructions at the entry
            Some(corpus) => {
                let words = (0..60).map_while(|i| corpus.words.get(&(case.start.ctx.r[15] + i * 4)).copied());
                let lines = words.enumerate().map(|(i, word)| {
                    format!("  {:08x}  {}\n", case.start.ctx.r[15] + i as u32 * 4, describe(word, false))
                });
                show_start(&case.start) + &lines.collect::<String>()
            }
            None => show_start(&case.start) + &case.program.show(),
        };
        if plan.show {
            println!("program {number}:\n{}", shown());
        }
        let spoil = plan.spoil && number % 50 == 7;
        RUNNING.begin(plan.seed, number);
        let compare = |pair: &mut Pair| match &plan.corpus {
            Some(corpus) => pair.compare_corpus(corpus, &case, &data, plan.time, spoil),
            None => pair.compare(&case, &data, plan.time, spoil),
        };
        let mut verdict = compare(&mut pair);
        if let Verdict::Different { .. } = verdict
            && !same_elsewhere(&pair.reference.memory, &pair.test.memory)
        {
            // (First, as what it kept goes into the files that the new one begins with.)
            drop(pair);
            pair = new_pair()?;
            verdict = compare(&mut pair);
        }
        totals.kernel_calls += pair.reference.env.calls as u64;
        totals.count(&verdict);
        if let Verdict::Different { one_sided, text } = &verdict
            && (if *one_sided { totals.one_sided } else { totals.different }) <= 5
        {
            let title = format!("program {number} (seed {}) DIFFERS, reference against test:", plan.seed);
            println!("{title}\n{text}{}", shown());
            if plan.corpus.is_none() {
                let small = pair.shrink(&case, &data, plan.time, spoil);
                println!("made small:\n{}", small.program.show());
                if let Some(path) = &plan.save {
                    append(path, &format_case(&small, &format!("{}\n{title}\n{text}", plan.title)));
                }
            }
        }
        RUNNING.end();
    }
    report(plan, &pair, &totals);
    Some(totals)
}

fn append(path: &str, text: &str) {
    use std::io::Write;
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path);
    if let Err(error) = file.and_then(|mut file| file.write_all(text.as_bytes())) {
        println!("{path}: {error}");
    }
}

fn report(plan: &Plan, pair: &Pair, totals: &Totals) {
    let Totals { compared, kernel_calls, running, one_sided, different, excused } = totals;
    println!(
        "{}: {} programs, {compared} the same ({kernel_calls} kernel calls), {running} still running when their time was \
         up, {one_sided} on one side only, {different} DIFFERENT",
        plan.title, plan.count
    );
    for (why, count) in excused {
        println!("  {count} differ for a reason: {why}");
    }
    print!("{}{}", pair.reference.figures(), pair.test.figures());
    let [regions, blocks, instructions, host, slow] = [
        &STATISTICS.regions,
        &STATISTICS.blocks,
        &STATISTICS.instructions,
        &STATISTICS.host_instructions,
        &STATISTICS.slow_accesses,
    ]
    .map(|count| count.load(Relaxed));
    if regions != 0 {
        println!(
            "  translated directly: {regions} regions, {blocks} blocks, {instructions} instructions into {host} of the \
             host's; {slow} accesses carried out by calls"
        );
    }
}

/// Programs that were kept, once more.
pub fn replay(plan: &Plan, cases: &[Case]) -> Option<Totals> {
    let mut pair = Pair::new(plan.mode, &plan.reference, &plan.test, plan.slice)?.for_programs();
    let data = made_up_data();
    let mut totals = Totals::default();
    for (number, case) in cases.iter().enumerate() {
        RUNNING.begin(0, number as u64);
        let verdict = pair.compare(case, &data, plan.time, false);
        RUNNING.end();
        totals.count(&verdict);
        match verdict {
            Verdict::Different { text, .. } => {
                println!("program {number}: DIFFERS\n{text}{}{}", show_start(&case.start), case.program.show());
            }
            verdict => println!("program {number}: {verdict:?}"),
        }
    }
    Some(totals)
}
