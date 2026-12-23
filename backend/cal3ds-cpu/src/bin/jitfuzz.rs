// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jit-fuzz`: Differential fuzzer for the ARM recompiler.
//!
//! Random programs are run on two engines, each from the same start and with memory of its own, and everything the guest
//! can see is compared at the end: registers, flags, floating point state, memory, calls of the kernel, and where it
//! stopped. In the C++ (`tools/jitfuzz`) both engines are recompilers that differ in how they are set up. Here they may
//! also be the interpreters, code that was translated ahead of time, and the emulator's own `JitCore`, which translates
//! ahead on a thread while programs run: what differs there may not differ the next time.
//!
//! A program ends in a way that does not depend on how the code was cut into blocks: by running into a word that is
//! undefined (everything around the program is that word), which raises an exception at a known place. Programs that are
//! still running when their time is up are not compared (their end depends on where the recompiler looks at the time),
//! only counted. The interpreters are not the processor in all that they do, but what the C++ interpreter is: what is
//! known of that is in `machine::excuse_of`, and counted apart.
//!
//! Direct code does not look at its time where it calls (see `jit_direct::Config::entry_table`), so a corpus in which
//! calls go round without ever returning, as no compiler makes them, does not come back. The C++ is the same.
//!
//! The instruction generator follows dynarmic's own fuzz test (0BSD, Copyright (c) 2016 MerryMage).

#[path = "jitfuzz/compare.rs"]
mod compare;
#[path = "jitfuzz/encodings.rs"]
mod encodings;
#[path = "jitfuzz/machine.rs"]
mod machine;
#[path = "jitfuzz/programs.rs"]
mod programs;
#[cfg(test)]
#[path = "jitfuzz/tests.rs"]
mod tests;
#[path = "jitfuzz/tools.rs"]
mod tools;

use compare::{Plan, fuzz, parse_cases, replay, watch};
use machine::{EngineKind, Mode};
use programs::{Corpus, Options};
use std::str::FromStr;
use std::time::Duration;

const USAGE: &str = "\
cal3ds-jitfuzz MODE COUNT SEED REFERENCE TEST [LENGTH] [OPTION...]
    MODE: cb (every access to memory is a call), pt (a table of pages is looked up in the code), fm (through the host's
        MMU, with a signal for the rest), ff (the same with pages that the renderer has taken)
    REFERENCE, TEST: ref (the reference interpreter), fast (the fast one, only against ref), jit or jit:OPTION,... with
        ir (nothing translated directly), mixed (half of it), slow (the IR without the MMU), checked (direct code looks
        before each access), fold (loads from the program are constants), ahead (some translated ahead of time, some of
        that from code that has changed), stored (the IR's code by way of its form in a file), passes (the IR's passes
        and its allocator), nolink, noconstants, noaddresses, nomerge, nocold, noreturns, most=N,
        faults=N (so many of an access until it is made in another way); core or core:folder=PATH, only in fm and ff:
        what the emulator runs on, whose own thread translates ahead while programs run. With a folder a second run has it
        begin with all that the first came to
    LENGTH: most instructions of a program, 24
    thumb; spoil: some programs begin differently, to see that it is found; modes=0: no changes of the floating point
        mode; slice=N: time in pieces of at most N; time=N: how much in all; from=N: begins at program N; skip=A-B;
        cut=N: only the first N instructions of each; show: prints every program; corpus=FILE: a game's code instead;
        save=FILE: programs that differ are added to it, made small
cal3ds-jitfuzz replay MODE FILE REFERENCE TEST [OPTION...]: the programs of such a file
cal3ds-jitfuzz stuck|demote|modes|calls|backedge ENGINE
cal3ds-jitfuzz kernel ENGINE FILE WHICH TURNS [SLICE [TIMES]] [events=HEX,...]
cal3ds-jitfuzz bench CORPUS [PASSES] [place]: how long the direct translator takes
cal3ds-jitfuzz dump: what it makes of the code in standard input (see `tools::dump`)";

fn number<T: TryFrom<u64>>(text: &str) -> Result<T, String> {
    let hexadecimal = text.strip_prefix("0x").map(|digits| u64::from_str_radix(digits, 16));
    let number = hexadecimal.unwrap_or_else(|| text.parse()).map_err(|_| format!("no number: {text}"))?;
    T::try_from(number).map_err(|_| format!("too large: {text}"))
}

fn plan(mode: &str, count: u64, seed: u32, reference: &str, test: &str, rest: &[&str]) -> Result<Plan, String> {
    let mut plan = Plan {
        title: format!("mode {mode}, {reference} against {test}, seed {seed}"),
        mode: mode.parse()?,
        count,
        seed,
        reference: reference.parse()?,
        test: test.parse()?,
        options: Options { length: 24, modes: true, newer: false, thumb: false },
        spoil: false,
        slice: 0,
        first: 0,
        show: false,
        cut: None,
        skip: None,
        corpus: None,
        time: 3000,
        save: None,
    };
    if [&plan.reference, &plan.test].contains(&&EngineKind::Fast) && (plan.reference.is_jit() || plan.test.is_jit())
    // Only it knows where the interpreters are not the processor.
    {
        return Err("fast is compared with ref, and ref with jit".into());
    }
    if !plan.mode.has_view() && (plan.reference.is_core() || plan.test.is_core()) {
        return Err("core reaches memory in its own way: fm or ff".into());
    }
    if plan.reference == plan.test && matches!(plan.test, EngineKind::Core { folder: Some(_) }) {
        return Err("each core needs a folder of its own".into());
    }
    plan.options.newer = plan.reference.is_jit() && plan.test.is_jit();
    let mut time = None;
    for (i, option) in rest.iter().enumerate() {
        match option.split_once('=') {
            None if *option == "thumb" => plan.options.thumb = true,
            None if *option == "spoil" => plan.spoil = true,
            None if *option == "show" => plan.show = true,
            None if i == 0 => plan.options.length = number(option)?,
            Some(("modes", value)) => plan.options.modes = number::<u32>(value)? != 0,
            Some(("slice", value)) => plan.slice = number(value)?,
            Some(("from", value)) => plan.first = number(value)?,
            Some(("cut", value)) => plan.cut = Some(number(value)?),
            Some(("time", value)) => time = Some(number(value)?),
            Some(("save", value)) => plan.save = Some(value.into()),
            Some(("skip", value)) => {
                let (first, last) = value.split_once('-').unwrap_or((value, value));
                plan.skip = Some(number(first)?..=number(last)?);
            }
            Some(("corpus", value)) => {
                plan.corpus = Some(Corpus::load(value)?);
                plan.time = 8000;
            }
            _ => return Err(format!("no option {option}")),
        }
    }
    if plan.options.length >= 1000 {
        return Err("programs of at most 999 instructions".into());
    }
    plan.time = time.unwrap_or(plan.time);
    Ok(plan)
}

/// What the process ends with.
fn command(arguments: &[&str]) -> Result<u8, String> {
    let engine = |text: &str| EngineKind::from_str(text);
    let no_jit = || "the recompiler does not run on this host".to_string();
    match *arguments {
        ["stuck", kind] => {
            watch(Duration::from_secs(10));
            tools::stuck(&engine(kind)?)?;
        }
        ["demote", kind] => tools::demote(&engine(kind)?)?,
        ["modes", kind] => tools::modes(&engine(kind)?)?,
        ["calls", kind] => tools::calls(&engine(kind)?)?,
        ["backedge", kind] => {
            let (_, failed) = tools::back_edge(&engine("jit:ir")?, &engine(kind)?)?;
            return Ok((failed != 0) as u8);
        }
        ["kernel", kind, file, which, turns, ref rest @ ..] => {
            let code = std::fs::read(file).map_err(|error| format!("{file}: {error}"))?;
            let (events, rest): (Vec<&str>, Vec<&str>) = rest.iter().partition(|option| option.starts_with("events="));
            let events: Vec<u64> = events
                .iter()
                .flat_map(|list| list["events=".len()..].split(','))
                .map(|event| u64::from_str_radix(event, 16).map_err(|_| format!("no event {event}")))
                .collect::<Result<_, _>>()?;
            let plan = tools::Kernel {
                code: &code,
                which: number(which)?,
                turns: number(turns)?,
                slice: rest.first().map_or(Ok(0), |slice| number(slice))?,
                times: rest.get(1).map_or(Ok(3), |times| number(times))?,
                events: &events,
            };
            tools::kernel(&engine(kind)?, &plan)?;
        }
        ["bench", corpus, ref rest @ ..] => {
            let corpus = Corpus::load(corpus)?;
            let passes = rest.first().map_or(Ok(3), |passes| number(passes))?;
            match rest.get(1) {
                Some(_) => tools::bench_placing(&corpus, passes)?,
                None => tools::bench(&corpus, passes),
            }
        }
        ["dump"] => {
            let output = std::io::BufWriter::new(std::io::stdout().lock());
            tools::dump(std::io::stdin().lock(), output).map_err(|error| error.to_string())?;
        }
        ["replay", mode, file, reference, test, ref rest @ ..] => {
            let text = std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
            let cases = parse_cases(&text).map_err(|error| format!("{file}, {error}"))?;
            watch(Duration::from_secs(5));
            let totals = replay(&plan(mode, 0, 0, reference, test, rest)?, &cases).ok_or_else(no_jit)?;
            return Ok(totals.failed() as u8);
        }
        [mode, count, seed, reference, test, ref rest @ ..] if Mode::from_str(mode).is_ok() => {
            let plan = plan(mode, number(count)?, number(seed)?, reference, test, rest)?;
            // (Made small, a program runs many times.)
            watch(Duration::from_secs(if plan.corpus.is_some() { 120 } else { 30 }));
            return Ok(fuzz(&plan).ok_or_else(no_jit)?.failed() as u8);
        }
        _ => return Err(USAGE.into()),
    }
    Ok(0)
}

/// `core` says in the log every few seconds how much was translated ahead, and how much of that was taken. The rest of it
/// is about programs that access what is not there, as they do all the time.
struct FromTheRecompiler;
impl log::Log for FromTheRecompiler {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target().starts_with("cal3ds_cpu::jit_glue")
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            println!("  {}", record.args());
        }
    }
    fn flush(&self) {}
}

fn main() -> std::process::ExitCode {
    if log::set_logger(&FromTheRecompiler).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match command(&arguments) {
        Ok(code) => code.into(),
        Err(error) => {
            eprintln!("{error}");
            2.into()
        }
    }
}
