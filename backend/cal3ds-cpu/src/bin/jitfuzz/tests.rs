// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `rf-delta-jit-fuzz`: tests of the fuzzer itself, and a short run of each kind.

use super::compare::*;
use super::machine::*;
use super::programs::*;
use super::{plan, tools};
use cal3ds_api::regions::PAGE_SIZE;

fn fuzz_quietly(line: &str) -> Totals {
    let parts: Vec<&str> = line.split_whitespace().collect();
    let [mode, count, seed, reference, test, rest @ ..] = &parts[..] else { panic!("{line}") };
    let plan = plan(mode, count.parse().unwrap(), seed.parse().unwrap(), reference, test, rest).unwrap();
    let totals = fuzz(&plan).expect("no recompiler");
    // A run that compares nothing finds nothing.
    assert!(totals.compared * 2 > plan.count, "{line}: {totals:?}");
    totals
}
fn is_same(line: &str) {
    let totals = fuzz_quietly(line);
    assert!(!totals.failed(), "{line}: {totals:?}");
}

const PLAIN: Options = Options { length: 24, modes: true, newer: false, thumb: false };

#[test]
fn a_program_goes_on_and_keeps_what_it_is_to_keep() {
    for thumb in [false, true] {
        let options = Options { thumb, ..PLAIN };
        let mut machine = Machine::new(&EngineKind::Reference, Mode::PageTable).unwrap().for_programs();
        let mut rng = Rng(5);
        for _ in 0..20000 {
            let keep = 1 << rng.up_to(14);
            let word = Maker { rng: &mut rng, options }.one(Some(keep));
            let program = Program { thumb, code: vec![word] };
            machine.load(&program.image());
            machine.clear_code();
            let start = make_start(&mut rng, &options);
            machine.state = start;
            machine.env.ticks_left = 1;
            assert_eq!(machine.go().0, None, "{}", program.show());
            let now = machine.state.ctx.r;
            for r in (0..15).filter(|r| keep >> r & 1 != 0) {
                assert_eq!(now[r], start.ctx.r[r], "r{r}\n{}{}", show_start(&start), program.show());
            }
            assert_eq!(now[15], CODE_BASE + program.size(), "{}", program.show());
        }
    }
}

#[test]
fn a_program_is_the_same_each_time() {
    let make = |number| Case::make(3, number, &PLAIN);
    assert!((0..200).all(|number| make(number) == make(number)));
    assert_ne!(make(0).program, make(1).program);
    // All there is comes up.
    let mut names = std::collections::HashSet::new();
    for number in 0..3000 {
        let code = make(number).program.code;
        names.extend(code.into_iter().filter_map(|word| encoding_of(word, false)).map(|row| row.name));
    }
    let console = super::encodings::ARM.iter().chain(&super::encodings::VFP).filter(|row| row.kind == Kind::Console);
    let missing: Vec<_> = console.map(|row| row.name).filter(|name| !names.contains(name)).collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn both_interpreters() {
    is_same("pt 2000 1 ref fast");
    is_same("pt 1500 2 ref fast thumb");
    is_same("cb 300 3 ref fast 60 slice=30");
    is_same("ff 300 4 fast ref");
}

#[test]
fn a_difference_is_found_and_made_small() {
    let path = std::env::temp_dir().join(format!("cal3ds-jitfuzz-{}.txt", std::process::id()));
    let line = format!("pt 1000 6 ref fast spoil save={}", path.display());
    let totals = fuzz_quietly(&line);
    assert!((3..=20).contains(&(totals.different + totals.one_sided)), "{totals:?}");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let cases = parse_cases(&text).unwrap();
    assert!(!cases.is_empty());
    // It was the start that differed: nothing of the program is left.
    for case in &cases {
        assert!(case.program.code.is_empty(), "{}", case.program.show());
    }
}

#[test]
fn shrinking_keeps_what_matters() {
    let mut rng = Rng(9);
    let mut code: Vec<u32> =
        (0..30).map(|_| Maker { rng: &mut rng, options: PLAIN }.one(Some(1 << 5 | 1 << 9))).collect();
    code[11] = 0xE1A0_9005; // mov r9, r5
    code[20] = 0xE3A0_5000; // mov r5, #0
    let case = Case { program: Program::arm(&code), start: make_start(&mut rng, &PLAIN), rng: 0 };
    let mut pair = Pair::new(Mode::PageTable, &EngineKind::Reference, &EngineKind::Fast, 0).unwrap().for_programs();
    assert!(matches!(pair.compare(&case, &made_up_data(), 3000, true), Verdict::Different { .. }));
    let small = pair.shrink(&case, &made_up_data(), 3000, true);
    assert!(small.program.code.is_empty(), "{}", small.program.show());
    // A hint that nobody has given a meaning: the reference interpreter stops there. Nothing but that is left.
    code[11] = 0xE320_F010;
    let case = Case { program: Program::arm(&code), ..case };
    let small = pair.shrink(&case, &made_up_data(), 3000, false);
    let mut expected = [0xE1A0_0000; 12];
    expected[11] = 0xE320_F010;
    assert_eq!(small.program.code, expected);
}

#[test]
fn what_differs_only_the_first_time_is_found() {
    let mut pair = Pair::new(Mode::PageTable, &EngineKind::Reference, &EngineKind::Fast, 0).unwrap().for_programs();
    const OTHER: u32 = 0x20_0000;
    let mut start = make_start(&mut Rng(1), &PLAIN);
    start.ctx.r[2] = OTHER;
    // ldr r0, [r2]; mov r1, #0; str r1, [r2]
    let program = Program::arm(&[0xE592_0000, 0xE3A0_1000, 0xE582_1000]);
    for machine in [&mut pair.reference, &mut pair.test] {
        machine.twice = true;
        machine.memory.map(OTHER, PAGE_SIZE);
    }
    let is_twice = |&rng: &u64| Rng(rng).chance(50);
    let case = Case { program, start, rng: (0..).find(is_twice).unwrap() };
    pair.test.memory.write(OTHER, &[1]);
    let first = pair.compare(&case, &made_up_data(), 3000, false);
    assert!(matches!(first, Verdict::Different { one_sided: false, .. }), "{first:?}");
    assert!(matches!(pair.compare(&case, &made_up_data(), 3000, false), Verdict::Same));
}

#[test]
fn the_halves_of_a_call_go_together() {
    let program = Program { thumb: true, code: vec![0x3001, 0xF000, 0xF801, 0x46C0] };
    let left = |at| without(&program, at).map(|program| program.code);
    assert_eq!(left(0), Some(vec![0x46C0, 0xF000, 0xF801, 0x46C0]));
    assert_eq!(left(1), None);
    assert_eq!(left(2), Some(vec![0x3001, 0x46C0, 0x46C0, 0x46C0]));
    assert_eq!(left(3), None);
    // Another instruction of ARM has the same bits.
    assert_eq!(without(&Program::arm(&[0xF000, 0xF801]), 0).unwrap().code, [0xE1A0_0000, 0xF801]);
}

#[test]
fn only_what_nobody_defines_is_excused() {
    let mut pair = Pair::new(Mode::PageTable, &EngineKind::Reference, &EngineKind::Fast, 0).unwrap().for_programs();
    let mut start = make_start(&mut Rng(1), &PLAIN);
    start.ctx.fpscr = 0;
    start.ctx.fpr.fill(0x3FC0_0000);
    // All are 1.5 but s2, and D16 and D17, which have the same bits in a word as s1 and s3.
    start.ctx.fpr[2] = 0x7FC0_0000;
    start.ctx.fpr[33] = 0x7FF8_0000;
    start.ctx.fpr[35] = 0x7FF8_0000;
    let mut excused = |code: &[u32], thumb: bool| {
        let mut start = start;
        start.ctx.cpsr = 0x10 | if thumb { 0x20 } else { 0 };
        let case = Case { program: Program { thumb, code: code.to_vec() }, start, rng: 0 };
        // (Another r5 is a difference in any case.)
        match pair.compare(&case, &made_up_data(), 3000, true) {
            Verdict::Excused(_) => true,
            Verdict::Different { .. } => false,
            other => panic!("{other:?}"),
        }
    };
    assert!(!excused(&[0xEE70_1AA1], false), "vadd s3, s1, s3");
    assert!(excused(&[0xEE71_1A01], false), "vadd s3, s2, s2");
    assert!(!excused(&[0xEEFD_1AE1], false), "vcvt s3, s3 towards zero, a small whole number");
    assert!(excused(&[0xEEFD_1A61], false), "vcvtr s3, s3 of a half");
    assert!(!excused(&[0xEEF8_1AE1], false), "vcvt s3, s3 from a whole number");
    assert!(!excused(&[0x3001], true), "adds r0, #1");
    assert!(excused(&[0xB117], true), "cbz r7");
}

#[test]
fn seeds_make_programs_of_their_own() {
    for seed in [1u32, 1 << 23, 1 << 24, 1 << 31] {
        assert_ne!(Case::make(seed, 0, &PLAIN), Case::make(0, 0, &PLAIN), "{seed:#x}");
    }
}

#[test]
fn cases_are_read_back() {
    for thumb in [false, true] {
        let cases: Vec<Case> = (0..20).map(|number| Case::make(1, number, &Options { thumb, ..PLAIN })).collect();
        let text: String = cases.iter().map(|case| format_case(case, "one\ntwo")).collect();
        assert_eq!(parse_cases(&text).unwrap(), cases);
        assert!(thumb || Corpus::parse(&text).entries.len() == 20);
    }
    for wrong in ["w 100000 1", "p 1 2 3", "p 0 0 0 0 0\nr 1", "p 0 0 0 0 0\nw 100004 1", "p 0 0 0 0 x"] {
        assert!(parse_cases(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn what_a_command_says() {
    let of = |text: &str| text.parse::<EngineKind>();
    let expected = JitOptions { ir: true, most_instructions: 7, ..JitOptions::default() };
    assert_eq!(of("jit:ir,most=7"), Ok(EngineKind::Jit(expected)));
    let expected = JitOptions { host_returns: false, faults: Some(1), ..JitOptions::default() };
    assert_eq!(of("jit:noreturns,faults=1"), Ok(EngineKind::Jit(expected)));
    assert!(
        ["", "jit:", "jit:most=0", "jit:x", "jitty"].map(|text| of(text).is_ok()) == [false, true, false, false, false]
    );
    let one = plan("ff", 1, 1, "jit", "jit", &["40", "skip=3-5", "time=9", "modes=0"]).unwrap();
    assert!(one.options.newer && !one.options.modes && one.options.length == 40 && one.time == 9);
    assert_eq!(one.skip, Some(3..=5));
    assert!(plan("ff", 1, 1, "jit", "fast", &[]).is_err());
    assert_eq!(of("core:folder=a,b"), Ok(EngineKind::Core { folder: Some("a,b".into()) }));
    assert!(["core:", "core:folder=", "core:ir"].iter().all(|text| of(text).is_err()));
    assert!(plan("ff", 1, 1, "ref", "core", &[]).is_ok() && plan("pt", 1, 1, "ref", "core", &[]).is_err());
    assert!(plan("ff", 1, 1, "fast", "core", &[]).is_err());
    assert!(plan("ff", 1, 1, "core", "core", &[]).is_ok());
    assert!(plan("ff", 1, 1, "core:folder=a", "core:folder=a", &[]).is_err());
    assert!(plan("ff", 1, 1, "jit", "ref", &["thumbs"]).is_err());
    assert!(plan("ff", 1, 1, "jit", "ref", &["5000"]).is_err());
}

#[test]
fn a_game_s_code() {
    // Two routines that call each other's helper, one of which writes over itself.
    let text = "w 100000 e92d4010\nw 100004 eb00000d\nw 100008 e8bd8010\nw 100040 e0800001\nw 100044 e12fff1e\n\
                w 201000 e58f0000\nw 201004 e12fff1e\nw 201008 e1a00000\ne 100000\ne 100040\ne 201000\n";
    let corpus = Corpus::parse(text);
    let mut pair =
        Pair::new(Mode::PageTable, &EngineKind::Reference, &EngineKind::Fast, 0).unwrap().for_corpus(&corpus);
    let mut totals = Totals::default();
    for number in 0..60 {
        let mut rng = Rng(number);
        let (start, data) = make_corpus_start(&mut rng, corpus.entries[number as usize % 3]);
        let case = Case { program: Program::default(), start, rng: 0 };
        totals.count(&pair.compare_corpus(&corpus, &case, &data, 3000, false));
    }
    assert!(!totals.failed() && totals.compared >= 40, "{totals:?}");
    let code = pair.test.memory.read(0x20_1000, PAGE_SIZE as usize);
    assert_eq!(code, bytemuck::cast_slice::<u32, u8>(&corpus.pages()[&0x20_1000]));
}

#[test]
fn a_dump() {
    // add r0, r0, r1; bx lr; and something there is no code for
    let input = "w 100000 e0800001\nw 100004 e12fff1e\nw 100008 e1000090\nu\ne 100000\ne 100000\ne 100008\nk 200000\ne 200000\n";
    let dumped = |input: &str| {
        let mut output = Vec::new();
        tools::dump(input.as_bytes(), &mut output).unwrap();
        String::from_utf8(output).unwrap()
    };
    let output = dumped(input);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines[0], "U 100008 e1000090");
    assert!(lines[1].starts_with("r 100000 2 "), "{output}");
    assert!(lines.iter().any(|line| line.starts_with("p 100004 ")));
    let host: Vec<&str> = lines.iter().find(|line| line.starts_with("c ")).unwrap().split(' ').skip(1).collect();
    assert_eq!(usize::from_str_radix(lines[1].split(' ').nth(3).unwrap(), 16).unwrap(), host.len());
    assert_eq!(lines.iter().filter(|line| line.starts_with("r ")).count(), 1);
    assert_eq!(lines.last(), Some(&"x 100008"));
    // The code of `add w0, w0, w1` is in it, wherever the registers are kept.
    assert_ne!(dumped(&input.replace("e0800001", "e0800002")), output);
}

#[test]
fn the_tools_run() {
    let fast = &EngineKind::Fast;
    let (runs, failed) = tools::back_edge(&EngineKind::Reference, fast).unwrap();
    assert_eq!((runs, failed), (280, 0));
    tools::calls(fast).unwrap();
    tools::modes(fast).unwrap();
    // mov r0, #0; add r0, r0, r2; subs r3, r3, #1; bne to the add; bx lr
    let code = [0xE3A0_0000u32, 0xE080_0002, 0xE253_3001, 0x1AFF_FFFC, 0xE12F_FF1E];
    let code: &[u8] = bytemuck::cast_slice(&code);
    for slice in [0, 100] {
        let plan = tools::Kernel { code, which: 0, turns: 1000, slice, times: 2, events: &[] };
        assert_eq!(tools::kernel(fast, &plan), Ok(vec![(8u32 << 20).wrapping_mul(1000); 2]));
    }
    let corpus = Corpus::parse("w 100000 e0800001\nw 100004 e12fff1e\ne 100000\ne 100004\n");
    tools::bench(&corpus, 1);
}

/// What only an ARM64 host runs. (Under an emulator of one, this proves what the code computes, and no more.)
#[cfg(all(target_arch = "aarch64", unix))]
mod on_arm {
    use super::*;

    #[test]
    fn the_ir_against_the_interpreter() {
        for mode in ["cb", "pt", "fm", "ff"] {
            is_same(&format!("{mode} 1500 11 ref jit:ir"));
            is_same(&format!("{mode} 1000 12 ref jit:ir thumb"));
        }
        is_same("fm 800 13 ref jit:ir,slow slice=40");
    }
    #[test]
    fn the_passes() {
        for mode in ["cb", "pt", "fm", "ff"] {
            is_same(&format!("{mode} 1500 14 ref jit:ir,passes"));
            is_same(&format!("{mode} 1000 15 ref jit:ir,passes,fold thumb"));
        }
        is_same("fm 2000 16 jit:ir jit:ir,passes,fold,stored 80");
        is_same("ff 2000 17 jit:ir,passes jit:mixed,passes,ahead slice=30");
    }
    #[test]
    fn accesses_made_in_another_way() {
        is_same("ff 1500 18 jit:ir jit:faults=1");
        is_same("ff 1500 19 jit jit:ir,passes,faults=1");
        is_same("fm 1500 20 ref jit:mixed,faults=2");
    }
    #[test]
    fn returns_without_those_of_the_host() {
        is_same("fm 2000 26 ref jit:noreturns");
        is_same("ff 1500 27 jit:ir jit:noreturns,ahead,mixed");
        let kind: EngineKind = "jit:noreturns".parse().unwrap();
        tools::calls(&kind).unwrap();
        tools::stuck(&kind).unwrap();
    }
    #[test]
    fn direct_code_against_the_interpreter() {
        is_same("fm 3000 21 ref jit");
        is_same("ff 2000 22 ref jit");
        is_same("fm 1000 23 ref jit 100 slice=30");
        is_same("fm 1000 24 ref jit:mixed,checked");
        is_same("fm 500 25 ref jit thumb");
    }
    #[test]
    fn direct_code_against_the_ir() {
        is_same("fm 3000 31 jit:ir jit");
        is_same("ff 2000 32 jit:ir jit:mixed");
        is_same("fm 1000 33 jit:ir,stored jit:nolink,noconstants,noaddresses,nomerge,nocold,most=5");
        is_same("fm 1000 34 jit:ir jit:fold 80 slice=25");
    }
    #[test]
    fn code_translated_ahead() {
        is_same("fm 3000 41 ref jit:ahead");
        is_same("ff 2000 42 jit:ir jit:ahead,mixed,fold slice=60");
    }
    #[test]
    fn programs_while_a_thread_translates_ahead() {
        is_same("fm 1500 51 ref core");
        is_same("ff 1500 52 jit:ir core slice=60");
        is_same("ff 1000 53 core jit:mixed 80");
        is_same("fm 500 54 ref core thumb");
        let totals = fuzz_quietly("fm 1000 6 jit:ir core spoil");
        assert!((3..=20).contains(&(totals.different + totals.one_sided)), "{totals:?}");
    }
    #[test]
    fn data_that_an_earlier_program_ran_excuse_nothing() {
        let core = EngineKind::Core { folder: None };
        let mut pair = Pair::new(Mode::View, &EngineKind::Reference, &core, 0).unwrap().for_programs();
        let (data, mut start) = (made_up_data(), make_start(&mut Rng(1), &PLAIN));
        start.ctx.r[2] = DATA_BASE;
        for rng in 0..20 {
            // bx r2
            let run = Run { start: &start, data: &data, time: 3000, rng: Rng(rng) };
            pair.test.run_program(&Program::arm(&[0xE12F_FF12]), &run);
            assert!(pair.test.has_run_data());
            let case = Case { program: Program::arm(&[0xE1A0_0000]), start, rng };
            let verdict = pair.compare(&case, &data, 3000, true);
            assert!(matches!(verdict, Verdict::Different { .. }), "{verdict:?}");
        }
    }
    #[test]
    fn constants_are_made() {
        // ldr r0, [pc]; bx lr; and the word
        let code = [0xE59F_0000u32, 0xE12F_FF1E, 0x1234_5678];
        for (kind, is_folded) in [("jit", false), ("jit:fold", true), ("jit:ir,passes,fold", true)] {
            let mut machine = Machine::new(&kind.parse().unwrap(), Mode::View).unwrap().for_programs();
            machine.load(&Program::arm(&code).image());
            machine.state.ctx.cpsr = USER;
            (machine.state.ctx.r[14], machine.state.ctx.r[15], machine.env.ticks_left) = (0x100, CODE_BASE, 3000);
            assert_eq!((machine.go().0, machine.state.ctx.r[0]), (Some(0x100), code[2]), "{kind}");
            assert_eq!(machine.figures().contains("made constants"), is_folded, "{kind}");
        }
        for kind in ["jit:fold", "jit:ahead,fold"] {
            let code = bytemuck::cast_slice(&code);
            let plan = tools::Kernel { code, which: 0, turns: 1, slice: 0, times: 1, events: &[] };
            assert_eq!(tools::kernel(&kind.parse().unwrap(), &plan), Ok(vec![0x1234_5678]), "{kind}");
        }
    }
    #[test]
    fn a_game_while_a_thread_translates_ahead() {
        // Programs that lead from one to the next, without changes of the modes: vectors are mostly excused.
        const APART: u32 = 0x100;
        let mut text = String::new();
        for number in 0..600 {
            let start = CODE_BASE + number * APART;
            let mut code = Case::make(8, number as u64, &Options { modes: false, ..PLAIN }).program.code;
            code.push(0xEA00_0000 | (APART / 4 - code.len() as u32 - 2));
            text += &format!("e {start:x}\n");
            text.extend((start..).step_by(4).zip(code).map(|(at, word)| format!("w {at:x} {word:x}\n")));
        }
        let folder = std::env::temp_dir().join(format!("cal3ds-jitfuzz-game-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let corpus = folder.join("corpus.txt");
        std::fs::write(&corpus, text).unwrap();
        // The second session begins with what the first came through, all of which the thread translates meanwhile.
        for (seed, reference) in [(55, "ref"), (56, "jit:ir")] {
            let [corpus, folder] = [&corpus, &folder].map(|path| path.display());
            is_same(&format!("ff 1500 {seed} {reference} core:folder={folder} corpus={corpus}"));
            let list = std::fs::read_dir(folder.to_string())
                .unwrap()
                .any(|file| file.unwrap().path().extension().is_some_and(|kind| kind == "list"));
            assert!(list, "nothing was left for the next session");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
    #[test]
    fn a_spoiled_program() {
        let totals = fuzz_quietly("fm 1000 6 jit:ir jit spoil");
        assert!((3..=20).contains(&(totals.different + totals.one_sided)), "{totals:?}");
    }
    #[test]
    fn programs_with_a_trap() {
        let jit = &"jit".parse().unwrap();
        for kind in ["jit", "jit:ir", "jit:nolink"] {
            let ends = tools::stuck(&kind.parse().unwrap()).unwrap();
            assert!(ends.iter().all(|end| [CODE_BASE, CODE_BASE + 4].contains(end)), "{kind}: {ends:x?}");
        }
        assert_eq!(tools::back_edge(&"jit:ir".parse().unwrap(), jit).unwrap().1, 0);
        assert_eq!(tools::back_edge(&EngineKind::Reference, jit).unwrap().1, 0);
        tools::demote(jit).unwrap();
        tools::calls(jit).unwrap();
        tools::modes(jit).unwrap();
    }
    #[test]
    fn a_kernel_translated_ahead() {
        let code = [0xE3A0_0000u32, 0xE080_0002, 0xE253_3001, 0x1AFF_FFFC, 0xE12F_FF1E];
        for (kind, slice) in [("jit", 0), ("core", 77), ("jit:ahead", 0), ("jit:ahead", 77), ("jit:ir", 77)] {
            let code = bytemuck::cast_slice(&code);
            let plan = tools::Kernel { code, which: 0, turns: 1000, slice, times: 2, events: &[0x8] };
            assert_eq!(tools::kernel(&kind.parse().unwrap(), &plan).unwrap(), [(8u32 << 20).wrapping_mul(1000); 2]);
        }
        let corpus = Corpus::parse("w 100000 e0800001\nw 100004 e12fff1e\ne 100000\ne 100004\n");
        tools::bench_placing(&corpus, 1).unwrap();
    }
}
