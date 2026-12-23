// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-glue-ahead`: helpers of its tests, and for arm64 programs that run.

use super::*;
use crate::jit_direct::Layout;
use cal3ds_api::PAddr;
use cal3ds_api::regions::{FCRAM_PADDR, HEAP_VADDR};
use cal3ds_mem::GuestMemory;
use std::sync::atomic::AtomicU32;

/// A folder that goes away with the value.
pub struct TempDir(pub PathBuf);
impl TempDir {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("cal3ds-jit-glue-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Of user mode, in ARM or Thumb.
pub fn location(pc: u32) -> Location {
    Location::new(VAddr(pc), 0x10, 0)
}
pub fn config() -> Config {
    Config {
        layout: Layout {
            pc: 84,
            fp_registers: 96,
            fpscr_nzcv: 20,
            thread_words: 360,
            dispatch_table: 1176,
            page_access: 1200,
        },
        thread_words: 0,
        alu_interworks: true,
        always_little_endian: false,
        hook_hint_instructions: false,
        count_cycles: true,
        link_blocks: true,
        guard_size: 1 << 33,
        pinned_fp_registers: 24,
        most_instructions: 512,
        entry_table: true,
        host_returns: true,
        literal_constants: true,
        literal_addresses: true,
        merge_time: true,
        cold_apart: true,
    }
}

pub const CODE: u32 = HEAP_VADDR;
pub const BX_LR: u32 = 0xE12F_FF1E;

/// Functions that each add 1 to r0 and call the next, 0x20 bytes apart. The last one only adds.
pub fn chain(functions: usize) -> Vec<u32> {
    let mut words = Vec::new();
    for n in 1..=functions {
        // push {lr}; add r0, r0, #1; bl the next; pop {pc}
        let calls = [0xE52D_E004, 0xE280_0001, 0xEB00_0004, 0xE49D_F004];
        let last = [0xE280_0001, BX_LR];
        words.extend_from_slice(if n == functions { &last } else { &calls });
        words.resize(n * 8, 0xE7F0_00F0); // udf
    }
    words
}

/// 2 MiB at CODE, and the memory it is in.
fn guest_memory() -> (Arc<cal3ds_mem::GuestMemory>, AddressSpace) {
    let memory = GuestMemory::new(true).unwrap();
    let space = memory.space(&PageTable::new());
    space.map(VAddr(CODE), 0x20_0000, PAddr(FCRAM_PADDR));
    (memory, space)
}
fn write(space: &AddressSpace, at: u32, words: &[u32]) {
    for (n, word) in words.iter().enumerate() {
        space.write(VAddr(at + n as u32 * 4), *word);
    }
}

#[test]
fn areas() {
    let mut areas = Areas::default();
    assert!(areas.add(0x1000..0x5000));
    assert!(!areas.add(0x1000..0x5000), "it is there");
    assert!(!areas.add(0x1000..0x1000));
    assert_eq!(areas.of_word(0x4FFC), Some(&(0x1000..0x5000)));
    assert_eq!(areas.of_word(0x4FFE), None, "half of the word is outside");
    areas.cut(0x2000..0x3000);
    assert_eq!(areas.0, [0x1000..0x2000, 0x3000..0x5000]);
    // What is announced again takes the place of what was left.
    assert!(areas.add(0x1000..0x5000));
    assert_eq!(areas.0, vec![0x1000..0x5000]);
}

#[test]
fn options() {
    let all = Options { without: 0, take: 0..=u32::MAX, alone: false, verify: false, count: false, unlinked: false };
    assert_eq!(Options::parse(0, ""), all);
    assert_eq!(Options::parse(0, "100000-1fFffc"), Options { take: 0x10_0000..=0x1F_FFFC, ..all.clone() });
    assert_eq!(Options::parse(0, "0x10-0X20"), Options { take: 0x10..=0x20, ..all.clone() });
    let both = Options { take: 0x10..=0x20, alone: true, verify: true, ..all };
    assert_eq!(Options::parse(0, "10-20 alone verify"), both);
    let config = Options { without: 2 | 8, ..both }.config(&config());
    assert!(!config.literal_constants && config.literal_addresses && !config.merge_time && config.cold_apart);
}

/// Of a program at 0x1000, which is one block.
fn translate_ir(code: &[u32], location: Location, use_it: impl FnOnce(&IrBlock, &dyn Guest)) {
    struct Program<'a>(&'a [u32]);
    impl Guest for Program<'_> {
        fn read_code(&self, addr: VAddr) -> Option<u32> {
            self.0.get((addr.0.checked_sub(0x1000)? / 4) as usize).copied()
        }
        fn read_only_word(&self, _: VAddr) -> Option<u32> {
            None
        }
        fn is_known(&self, _: Location) -> bool {
            false
        }
        fn is_checked(&self, _: VAddr) -> bool {
            false
        }
    }
    let (_memory, space) = guest_memory();
    let (config, guest, slow) = (config(), Program(code), Default::default());
    let cx = TranslateContext { config: &config, guest: &guest, space: &space, fastmem: false, slow_accesses: &slow };
    use_it(&jit_thumb::translate(&cx, location), &guest);
}

#[test]
fn instructions_are_counted() {
    let count = |code: &[u32], thumb: bool, offset: u32| {
        let mut count = 0;
        let at = location(0x1000 + offset).with_thumb(thumb);
        translate_ir(code, at, |block, guest| count = instructions_in(block, guest));
        count
    };
    // add r0, r0, #1; ldm r1, {r2-r9}, which takes more than one tick; bx lr
    assert_eq!(count(&[0xE280_0001, 0xE891_03FC, BX_LR], false, 0), 3);
    // adds r0, #1; adds r0, #1; bl
    assert_eq!(count(&[0x3001_3001, 0xF800_F000], true, 0), 3);
    // The same, with the bl over the end of a word.
    assert_eq!(count(&[0x3001_3001, 0xF000_3001, 0xF800], true, 0), 4);
    assert_eq!(count(&[0xF800_F000], true, 0), 1);
    // The first half of a bl without the second; bx lr; nothing is mapped.
    assert_eq!(count(&[0xF000_3001, 0x3001], true, 0), 2);
    assert_eq!(count(&[0x4770_3001], true, 2), 1);
    assert_eq!(count(&[], true, 0), 1);
    assert_eq!(count(&[], false, 0), 1);
}

#[test]
fn a_block_without_links() {
    // b to itself
    translate_ir(&[0xEAFF_FFFE], location(0x1000), |block, guest| {
        let (_memory, space) = guest_memory();
        let (config, slow) = (config(), Default::default());
        let cx = TranslateContext { config: &config, guest, space: &space, fastmem: false, slow_accesses: &slow };
        let linked = jit_ops::emit(&cx, block);
        let mut made = linked.clone();
        unlink(&mut made);
        let [link] = linked.links[..] else { panic!("{:?}", linked.links) };
        assert!(made.links.is_empty());
        assert_eq!(made.code[link.offset as usize / 4], 0xD503_201F);
        assert_eq!(made.calls, linked.calls, "the way to the dispatcher is there");
    });
}

#[test]
fn words_in_memory() {
    let (_memory, space) = guest_memory();
    let at = CODE + 0xFF8;
    write(&space, at, &[1, 2, 3, 4]);
    assert!(holds(&space, at, &[1, 2, 3, 4]), "over the end of a page");
    assert!(!holds(&space, at, &[1, 2, 3, 5]));
    assert!(!holds(&space, at, &[0, 2]));
    assert!(!holds(&space, 0x0400_0000, &[0]), "nothing is mapped there");
    assert!(holds(&space, CODE + 0x1F_FFFC, &[0]));
    assert!(!holds(&space, CODE + 0x1F_FFFC, &[0, 0]), "the second is not mapped");
}

#[test]
fn calls_on_a_stack() {
    let (_memory, space) = guest_memory();
    let mut code = Areas::default();
    code.add(CODE..CODE + 0x100);
    // bl; blx r3; blx to Thumb; mov r0, r0
    write(&space, CODE, &[0xEB00_0000, 0xE12F_FF33, 0xFA00_0000, 0xE1A0_0000]);
    write(&space, CODE + 0x100, &[0xEB00_0000, 0]);
    let sp = CODE + 0x1F_FFC0;
    let words = [7, CODE + 4, CODE, CODE + 8, CODE + 6, CODE + 12, CODE + 16, CODE + 0x104];
    write(&space, sp, &words);
    let line = |sp| {
        let mut state = CpuState::default();
        (state.ctx.r[13], state.ctx.r[15]) = (sp, CODE + 0x20);
        watch::line(&state, &space, [&Areas::default(), &code], VAddr(CODE + 4), 2)
    };
    let found = line(sp);
    assert!(found.starts_with(&format!(
        "Watched write {:08X} = 0000FF33: stopped at pc {:08X} ",
        CODE + 4,
        CODE + 0x20
    )));
    let calls = format!("calls on the stack: {:08X} {:08X} {:08X}", CODE + 4, CODE + 8, CODE + 12);
    assert!(found.ends_with(&calls), "{found}");
    write(&space, sp - 0x100, &[CODE + 4; 20]);
    assert_eq!(line(sp - 0x100).split("stack:").nth(1).unwrap().split_whitespace().count(), 14);
    assert!(line(0x0400_0000).ends_with("stack:"), "it is not mapped");
}

#[test]
fn a_file_takes_the_place_of_another() {
    let folder = TempDir::new();
    let path = folder.0.join("jit").join("file");
    write_beside(&path, [b"a", b"bc"]).unwrap();
    write_beside(&path, [b"d", b""]).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"d");
    assert!(!beside(&path).exists());
}

/// Programs that run.
#[cfg(all(target_arch = "aarch64", unix))]
mod runs {
    use super::*;
    use crate::ref_exec::RefInterpreter;
    use crate::{CpuEnv, ExclusiveMonitor};
    use cal3ds_api::SvcExit;
    use std::time::Duration;

    const PROGRAM: u64 = 0x0004_0000_0012_3400;
    /// In the area of the code, for constants.
    const LITERALS: u32 = CODE + 0x1000;
    const STACK: u32 = CODE + 0x10_0000;

    #[derive(Default)]
    struct Env {
        left: u64,
        ran: u64,
        breakpoint: Option<u32>,
    }
    impl CpuEnv for Env {
        fn svc(&mut self, _: &mut CpuState, _: u32) -> SvcExit {
            SvcExit::Stop
        }
        fn ticks_left(&self) -> u64 {
            self.left
        }
        fn add_ticks(&mut self, ticks: u64) {
            self.left = self.left.saturating_sub(ticks);
            self.ran += ticks;
        }
        fn breakpoint(&self, pc: VAddr) -> bool {
            self.breakpoint == Some(pc.0)
        }
        fn debugging(&self) -> bool {
            self.breakpoint.is_some()
        }
    }

    struct Machine {
        _memory: Arc<GuestMemory>,
        space: AddressSpace,
        monitor: ExclusiveMonitor,
        env: Env,
        core: JitCore,
    }

    impl Machine {
        fn new(core: JitCore, program: &[u32]) -> Self {
            let (memory, space) = guest_memory();
            write(&space, CODE, program);
            Self { _memory: memory, space, monitor: ExclusiveMonitor::new(2), env: Env::default(), core }
        }
        fn titled(folder: Option<&Path>, program: &[u32]) -> Self {
            let core = JitCore::new(folder.map(Path::to_owned)).expect("this host runs it");
            Self::new(core.for_title(PROGRAM), program)
        }
        fn state(&self, r0: u32) -> CpuState {
            let mut state = CpuState::default();
            state.ctx.r[0] = r0;
            state.ctx.r[13] = STACK;
            state.ctx.r[14] = CODE + 0x800; // An svc there ends it.
            state.ctx.r[15] = CODE;
            state.ctx.cpsr = 0x10;
            write(&self.space, CODE + 0x800, &[0xEF00_0001]);
            state
        }
        fn call_on(&mut self, core: &mut dyn CpuCore, mut state: CpuState) -> (Halt, CpuState, u64) {
            self.env = Env { left: 1_000_000, breakpoint: self.env.breakpoint, ran: 0 };
            let mut cx = RunContext { core: 0, space: &self.space, monitor: &self.monitor, env: &mut self.env };
            let halt = core.run(&mut state, &mut cx);
            (halt, state, self.env.ran)
        }
        /// r0 after the program ran, which is compared with what the interpreter makes of it.
        fn call(&mut self, r0: u32) -> u32 {
            let start = self.state(r0);
            let mut core = self.core.clone();
            let (halt, state, ran) = self.call_on(&mut core, start.clone());
            let (wanted_halt, wanted, wanted_ran) = self.call_on(&mut RefInterpreter::new(), start);
            assert_eq!((halt, ran), (wanted_halt, wanted_ran));
            assert_eq!(state.ctx.r, wanted.ctx.r);
            assert_eq!(state.ctx.cpsr, wanted.ctx.cpsr);
            assert_eq!(halt, Halt::Reschedule);
            state.ctx.r[0]
        }
        fn announce(&mut self) {
            self.core.code_loaded(&self.space, VAddr(CODE), 0x2000, true, true);
        }
        fn figures(&self) -> [u64; 4] {
            let glue = self.core.glue();
            let figures = &glue.title.ahead.as_ref().unwrap().store.figures;
            [&figures.taken, &figures.missed, &figures.stale, &figures.along].map(|figure| figure.load(Relaxed))
        }
        fn wait_for(&self, what: impl Fn(&store::Store) -> bool) {
            let store = self.core.glue().title.ahead.as_ref().unwrap().store.clone();
            let start = Instant::now();
            while !what(&store) {
                assert!(start.elapsed() < Duration::from_secs(60), "it never came");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn code_is_translated_ahead_and_taken() {
        let folder = TempDir::new();
        let list = folder.0.join(format!("{PROGRAM:016X}.list"));
        // What was only translated because it might come next is not in the list, though it ran. When it is missed in the
        // next session, it gets there: in the end nothing is.
        for session in 0..10 {
            let places = std::fs::metadata(&list).map_or(0, |list| list.len() as usize / 16 - 1);
            assert_eq!(session == 0, places == 0);
            let mut machine = Machine::titled(Some(&folder.0), &chain(6));
            machine.announce();
            // The first translation says what code looks like: from then on the thread can work.
            let mut start = machine.state(0);
            start.ctx.r[15] = CODE + 0x800;
            let mut core = machine.core.clone();
            assert_eq!(machine.call_on(&mut core, start).0, Halt::Reschedule);
            machine.wait_for(|store| store.size().regions >= places);
            assert_eq!(machine.call(10), 16);
            let [taken, missed, stale, along] = machine.figures();
            assert_eq!(stale, 0);
            assert!(session != 0 || missed != 0, "the first was needed at once");
            if missed == 0 {
                assert_ne!(taken, 0);
                assert_ne!(along, 0, "what it leads to comes with it");
                return;
            }
        }
        panic!("something is always missed");
    }

    #[test]
    fn what_was_translated_ahead_is_what_is_translated_now() {
        let mut machine = Machine::titled(None, &chain(6));
        machine.core.glue().options.verify = true;
        machine.announce();
        assert_eq!(machine.call(0), 6);
        machine.core.clear_code();
        assert_eq!(machine.call(0), 6);
        assert_ne!(machine.figures()[0], 0);
    }

    #[test]
    fn changed_code_is_not_taken() {
        let mut machine = Machine::titled(None, &chain(2));
        machine.announce();
        assert_eq!(machine.call(0), 2);
        let before = machine.figures();
        // add r0, r0, #0x40 in the second function
        write(&machine.space, CODE + 0x20, &[0xE280_0040]);
        machine.core.invalidate_code(VAddr(CODE + 0x20), 4);
        assert_eq!(machine.call(0), 0x41);
        assert!(machine.figures()[2] > before[2], "it had changed");
    }

    #[test]
    fn constants_are_taken_back() {
        // ldr r0, [pc, #0xFF8]; bx lr
        let mut machine = Machine::titled(None, &[0xE59F_0FF8, BX_LR]);
        write(&machine.space, LITERALS, &[7]);
        machine.announce();
        assert_eq!(machine.call(0), 7);
        // Written behind its back: it is a constant.
        write(&machine.space, LITERALS, &[8]);
        let start = machine.state(0);
        let mut core = machine.core.clone();
        assert_eq!(machine.call_on(&mut core, start).1.ctx.r[0], 7);
        machine.core.invalidate_code(VAddr(LITERALS), 4);
        assert_eq!(machine.call(0), 8);
        // The page becomes one that the program writes to.
        machine.core.invalidate_code(VAddr(LITERALS), 0x1000);
        assert_eq!(machine.call(0), 8);
        write(&machine.space, LITERALS, &[9]);
        assert_eq!(machine.call(0), 9, "it is read from memory now");
    }

    #[test]
    fn code_that_can_be_written_is_translated_ahead_without_constants() {
        // The first function of a chain, and what loads a word: ldr r0, [pc, #0xEF8]; bx lr
        let mut machine = Machine::titled(None, &chain(6));
        write(&machine.space, CODE + 0x100, &[0xE59F_0EF8, BX_LR]);
        write(&machine.space, LITERALS, &[7]);
        machine.core.code_loaded(&machine.space, VAddr(CODE), 0x2000, false, true);
        assert_eq!(machine.call(0), 6);
        machine.wait_for(|store| store.size().regions >= 4);
        machine.core.clear_code();
        assert_eq!(machine.call(0), 6);
        assert_ne!(machine.figures()[0], 0, "it was there already");

        let mut load = machine.state(0);
        load.ctx.r[15] = CODE + 0x100;
        for value in [7, 8] {
            write(&machine.space, LITERALS, &[value]);
            let mut core = machine.core.clone();
            assert_eq!(machine.call_on(&mut core, load.clone()).1.ctx.r[0], value);
        }
    }

    #[test]
    fn a_title_that_is_named_late() {
        let mut machine = Machine::new(JitCore::new(None).unwrap(), &chain(3));
        machine.announce();
        assert_eq!(machine.call(0), 3);
        assert!(machine.core.glue().title.ahead.is_none());
        machine.core = machine.core.clone().for_title(PROGRAM);
        machine.core.clear_code();
        assert_eq!(machine.call(0), 3);
        assert_ne!(machine.figures()[1], 0);
        // Its code was announced before, and is copied when it is missed there.
        assert_eq!(machine.core.glue().title.ahead.as_ref().unwrap().copies(), 1);
    }

    #[test]
    fn processes_have_their_own_code() {
        let mut one = Machine::titled(None, &chain(3));
        let mut two = Machine::new(one.core.clone(), &chain(5));
        one.announce();
        two.announce();
        for _ in 0..3 {
            assert_eq!(one.call(0), 3);
            assert_eq!(two.call(0), 5);
        }
        assert_eq!(one.core.glue().processes.len(), 2);
        drop(two);
        let mut three = Machine::new(one.core.clone(), &chain(4));
        assert_eq!(three.call(0), 4);
        assert_eq!(one.core.glue().processes.len(), 2, "that of the one that ended is gone");
        assert_eq!(one.call(0), 3);
    }

    #[test]
    fn run_ahead_uses_nothing_that_is_kept() {
        let mut machine = Machine::titled(None, &chain(3));
        assert!(!machine.core.set_run_ahead(false));
        assert!(!machine.core.set_run_ahead(true), "there was no code");
        machine.announce();
        assert_eq!(machine.call(0), 3);
        assert_eq!(machine.figures(), [0; 4]);
        assert!(machine.core.set_run_ahead(false));
        assert!(!machine.core.clone().set_run_ahead(false), "the other cores hear of the same");
        assert_eq!(machine.call(0), 3);
        assert_ne!(machine.figures()[1], 0);
    }

    #[test]
    fn blocks_of_the_other_recompiler_are_kept() {
        // Thumb goes through the IR: adds r0, r0, r1; adds r0, #5; bx lr
        let folder = TempDir::new();
        let mut machine = Machine::titled(Some(&folder.0), &[0x3005_1840, 0x4770_4770]);
        machine.announce();
        let run = |machine: &mut Machine| {
            let mut start = machine.state(3);
            start.ctx.r[1] = 4;
            start.ctx.cpsr |= 0x20;
            let mut core = machine.core.clone();
            let (halt, state, _) = machine.call_on(&mut core, start.clone());
            let (_, wanted, _) = machine.call_on(&mut RefInterpreter::new(), start);
            assert_eq!((halt, state.ctx.r), (Halt::Reschedule, wanted.ctx.r));
            state.ctx.r[0]
        };
        assert_eq!(run(&mut machine), 12);
        let kept = |machine: &Machine| {
            let mut glue = machine.core.glue();
            let blocks = glue.title.blocks.as_mut().unwrap();
            let at = Location::new(VAddr(CODE), 0x30, 0);
            (0..4).filter(|&n| blocks.lookup(at, n).is_some()).count()
        };
        assert_eq!(kept(&machine), 1);
        machine.core.clear_code();
        assert_eq!(run(&mut machine), 12);
        assert_eq!(kept(&machine), 1, "it was taken, not made again");
        write(&machine.space, CODE, &[0x3006_1840]);
        machine.core.clear_code();
        assert_eq!(run(&mut machine), 13);
        assert_eq!(kept(&machine), 2);
    }

    #[test]
    fn a_debugger_stops_it_anywhere() {
        let mut machine = Machine::titled(None, &chain(3));
        machine.env.breakpoint = Some(CODE + 0x24);
        let mut core = machine.core.clone();
        let start = machine.state(0);
        let (halt, state, _) = machine.call_on(&mut core, start);
        assert_eq!((halt, state.ctx.r[15], state.ctx.r[0]), (Halt::Breakpoint, CODE + 0x24, 1));
        let mut cx = RunContext { core: 0, space: &machine.space, monitor: &machine.monitor, env: &mut machine.env };
        let mut state = state;
        assert_eq!(core.step(&mut state, &mut cx), Halt::SliceEnd);
        assert_eq!((state.ctx.r[15], state.ctx.r[0]), (CODE + 0x28, 2));
    }

    #[test]
    fn every_instruction_takes_a_tick() {
        // The function of a chain, with a load of many registers and an instruction whose condition does not hold.
        let mut program = chain(4);
        program.extend([0xE891_03FC, 0xE350_0000, 0x0280_0001, 0xE280_0001, BX_LR]);
        program[24] = 0xE280_0001;
        program[25] = 0xEA00_0005; // b to what was added
        let folder = TempDir::new();
        let mut machine = Machine::titled(Some(&folder.0), &program);
        machine.core.glue().options.count = true;
        machine.announce();
        let mut start = machine.state(1);
        start.ctx.r[1] = LITERALS;
        // By single steps of the interpreter: one more for the svc.
        let (mut state, mut steps, mut reference) = (start.clone(), 0, RefInterpreter::new());
        machine.env.left = 1_000_000;
        let mut cx = RunContext { core: 0, space: &machine.space, monitor: &machine.monitor, env: &mut machine.env };
        loop {
            steps += 1;
            if reference.step(&mut state, &mut cx) != Halt::SliceEnd {
                break;
            }
        }
        let mut core = machine.core.clone();
        for _ in 0..2 {
            let (halt, found, ran) = machine.call_on(&mut core, start.clone());
            assert_eq!((halt, ran, found.ctx.r), (Halt::Reschedule, steps, state.ctx.r));
            core.clear_code();
        }
        assert_eq!(machine.figures(), [0; 4], "nothing is taken or kept");
        let mut glue = machine.core.glue();
        assert!(glue.title.blocks.as_mut().unwrap().lookup(location(CODE), 0).is_none());
    }

    /// (All in one test: there is one watch.)
    #[test]
    fn a_watched_write_is_reported_where_it_was_made() {
        const DATA: u32 = CODE + 0x8000;
        #[rustfmt::skip]
        let program = [
            0xE52D_E004, // 00 push {lr}
            0xEB00_0001, // 04 bl 10
            0xE280_0001, // 08 add r0, r0, #1
            0xE49D_F004, // 0C pop {pc}
            0xE3A0_2003, // 10 mov r2, #3
            0xE581_0000, // 14 str r0, [r1]
            0xE252_2001, // 18 subs r2, r2, #1
            0xE280_0001, // 1C add r0, r0, #1
            0x1AFF_FFFB, // 20 bne 14
            0xEA00_0000, // 24 b 2C
            0xE7F0_00F0, // 28
            0xE5C1_0004, // 2C strb r0, [r1, #4]
            BX_LR,       // 30
        ];
        for (unlinked, debugging) in [(false, false), (true, false), (false, true)] {
            let mut machine = Machine::titled(None, &program);
            machine.env.breakpoint = debugging.then_some(0);
            machine.core.glue().options.unlinked = unlinked;
            machine.announce();
            let space = machine.space.clone();
            space.set_watchpoint(VAddr(DATA), 8, true);
            space.set_watch_handler(Some(Arc::new(|addr, len, kind| {
                if kind == cal3ds_mem::AccessKind::Write && (DATA..DATA + 8).contains(&addr.0) {
                    note_watched_write(addr, len);
                }
            })));
            let mut start = machine.state(0x1234_5678);
            start.ctx.r[1] = DATA;
            let mut core = machine.core.clone();
            let plain = machine.call_on(&mut core, start.clone());
            set_debug_watch(None); // What was noted without a watch is forgotten.
            assert!(watch::LINES.lock().is_empty(), "nobody asked");

            set_debug_watch(Some(&space));
            let watched = machine.call_on(&mut core, start);
            set_debug_watch(None);
            space.set_watch_handler(None);
            assert_eq!(watched, plain, "the same comes of it, in the same time");
            let lines = std::mem::take(&mut *watch::LINES.lock());
            let has = |line: &String, what: &str| assert!(line.contains(what), "{what} in {lines:#?}");
            if debugging {
                // It goes instruction by instruction, and each write is reported right behind its store.
                let stores = [0x18, 0x18, 0x18, 0x30];
                assert_eq!(lines.len(), stores.len(), "{lines:#?}");
                for (line, pc) in lines.iter().zip(stores) {
                    has(line, &format!("stopped at pc {:08X} ", CODE + pc));
                }
                has(&lines[1], &format!("Watched write {DATA:08X} = 12345679: "));
                has(&lines[1], &format!("r0 12345679 r1 {DATA:08X} r2 00000002"));
                continue;
            }
            // Linked blocks do not look at the time on the way forward: the last one of the loop is missed for the next.
            let of_loop = if unlinked { 3 } else { 2 };
            assert_eq!(lines.len(), of_loop + 1, "{lines:#?}");
            for (n, line) in lines[..of_loop].iter().enumerate() {
                has(line, &format!("Watched write {DATA:08X} = {:08X}: ", 0x1234_5678 + n));
                has(line, &format!("r0 {:08X} r1 {DATA:08X} r2 {:08X}", 0x1234_5679 + n, 2 - n));
            }
            has(&lines[0], &format!("stopped at pc {:08X} lr {:08X} sp {:08X}", CODE + 0x14, CODE + 8, STACK - 4));
            has(&lines[of_loop], &format!("Watched write {:08X} = 0000007B: ", DATA + 4));
            if unlinked {
                has(&lines[2], &format!("stopped at pc {:08X} ", CODE + 0x24));
                has(&lines[3], &format!("stopped at pc {:08X} ", CODE + 8));
            }
        }
    }

    #[test]
    fn dumps() {
        let mut machine = Machine::titled(None, &chain(2));
        machine.call(0);
        let (mut lines, mut code) = (Vec::new(), Vec::new());
        machine.core.dump_block_locations(1, &mut lines).unwrap();
        machine.core.dump_translated_code(1, &mut code).unwrap();
        let lines = String::from_utf8(lines).unwrap();
        let mut rest = &code[..];
        for line in lines.lines() {
            let numbers: Vec<u64> = line.split(' ').map(|n| u64::from_str_radix(n, 16).unwrap()).collect();
            let [1, address, size, location] = numbers[..] else { panic!("{line}") };
            let u32_at = |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().unwrap());
            let u64_at = |at: usize| u64::from(u32_at(at)) | u64::from(u32_at(at + 4)) << 32;
            assert_eq!((&rest[..4], u32_at(4)), (&b"RBLK"[..], 1));
            assert_eq!((u64_at(8), u64_at(16), u64::from(u32_at(24))), (address, location, size));
            rest = &rest[32 + u32_at(28) as usize * 8 + size as usize..];
        }
        assert!(rest.is_empty() && lines.lines().count() >= 2);
    }
}
