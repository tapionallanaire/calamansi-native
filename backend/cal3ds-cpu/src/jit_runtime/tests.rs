// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: programs that run. For arm64 only.
//!
//! What the direct translator has no code for goes through small blocks made here by hand, in place of `jit_ops`.
#![cfg(all(target_arch = "aarch64", unix))]

use super::*;
use crate::jit_asm::assembler::{AddSub, Assembler};
use crate::jit_direct::translate;
use crate::{CpuEnv, ExclusiveMonitor};
use cal3ds_api::PAddr;
use cal3ds_api::regions::*;
use cal3ds_mem::{GuestMemory, PageMark, PageTable};
use std::mem::offset_of;

const CODE: u32 = HEAP_VADDR;
const DATA: u32 = HEAP_VADDR + 0x10_0000;
/// Neither mapped.
const NOWHERE: u32 = 0x0400_0000;
const BX_LR: u32 = 0xE12F_FF1E;
const TO_ITSELF: u32 = 0xEAFF_FFFE;
const USER: u32 = 0x10;

#[derive(Default)]
struct Env {
    left: u64,
    ran: u64,
    /// Number, PC and the time that had passed.
    calls: Vec<(u32, u32, u64)>,
    debugging: bool,
}
impl CpuEnv for Env {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.calls.push((number, state.ctx.r[15], self.ran));
        match number {
            1 => return SvcExit::Stop,
            // Another thread.
            2 => {
                state.ctx.r[..15].iter_mut().for_each(|r| *r = !*r);
                state.ctx.fpr[..32].iter_mut().for_each(|s| *s = !*s);
                state.ctx.cpsr ^= 0xF000_0000;
                state.tls = 0x1234;
            }
            3 => panic!("the kernel is lost"),
            4 => state.ctx.fpscr ^= 1 << 22,
            _ => {}
        }
        SvcExit::Continue
    }
    fn ticks_left(&self) -> u64 {
        self.left
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.left = self.left.saturating_sub(ticks);
        self.ran += ticks;
    }
    fn debugging(&self) -> bool {
        self.debugging
    }
}

struct Machine {
    _memory: Arc<GuestMemory>,
    space: AddressSpace,
    monitor: ExclusiveMonitor,
    env: Env,
    runtime: JitRuntime,
    state: CpuState,
    translated: Vec<Location>,
    way: Way,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Direct,
    /// A region comes with those it leads to.
    Together,
    /// By blocks made here, where they can.
    ByHand,
}

impl Machine {
    fn new(program: &[u32]) -> Self {
        let memory = GuestMemory::new(true).unwrap();
        let space = memory.space(&PageTable::new());
        space.map(VAddr(CODE), 0x20_0000, PAddr(FCRAM_PADDR));
        assert!(space.host_view().is_some());
        let mut machine = Self {
            _memory: memory,
            space,
            monitor: ExclusiveMonitor::new(2),
            env: Env::default(),
            runtime: JitRuntime::new(16 << 20).expect("this host runs it"),
            state: CpuState::default(),
            translated: Vec::new(),
            way: Way::Direct,
        };
        machine.write(CODE, program);
        machine.state.ctx.r[15] = CODE;
        machine.state.ctx.cpsr = USER;
        machine
    }
    fn write(&self, at: u32, words: &[u32]) {
        for (n, word) in words.iter().enumerate() {
            self.space.write(VAddr(at + n as u32 * 4), *word);
        }
    }
    fn without_tables(mut self) -> Self {
        self.runtime = JitRuntime::with(16 << 20, false).unwrap();
        assert!(!self.runtime.0.config.entry_table);
        self
    }
    fn change_code(&mut self, at: u32, words: &[u32]) {
        self.write(at, words);
        self.runtime.invalidate(VAddr(at), words.len() as u32 * 4);
    }
    fn go(&mut self, ticks: u64, step: bool) -> Halt {
        self.env.left = ticks;
        let translated = &mut self.translated;
        let way = self.way;
        let mut translate = |cx: &TranslateContext<'_>, location: Location| {
            translated.push(location);
            let direct = |location| if way == Way::ByHand { None } else { translate(cx.config, cx.guest, location) };
            let Some(region) = direct(location) else { return Translated::Ir(by_hands(cx, location)) };
            if way == Way::Direct {
                return Translated::Direct(region);
            }
            Translated::together(location, Arc::new(region), cx.guest, |target| direct(target).map(Arc::new))
        };
        let mut cx = RunContext { core: 1, space: &self.space, monitor: &self.monitor, env: &mut self.env };
        if step {
            self.runtime.step(&mut self.state, &mut cx, &mut translate)
        } else {
            self.runtime.run(&mut self.state, &mut cx, &mut translate)
        }
    }
    fn run(&mut self, ticks: u64) -> Halt {
        self.go(ticks, false)
    }
    fn r(&self) -> &[u32; 16] {
        &self.state.ctx.r
    }
}

/// One instruction as `jit_ops` would make a block of it.
fn by_hands(cx: &TranslateContext<'_>, location: Location) -> Block {
    const STATE: u8 = host_reg::STATE;
    const PC: u32 = state::PC;
    let pc = location.pc().0;
    let (word, len) = if location.thumb() {
        (cx.space.read::<u16>(VAddr(pc)) as u32, 2)
    } else {
        (cx.space.try_read(VAddr(pc)).unwrap_or(0xDEAD_DEAD), 4)
    };
    let mut code = Assembler::default();
    let mut block = Block { guest: vec![(VAddr(pc), len)], storable: true, ..Block::default() };
    let gpr = |at: u32| abi::GUEST_GPR[(word >> at & 15) as usize];
    code.add_sub_imm(AddSub::SUB.x(), host_reg::TICKS, host_reg::TICKS, 1);
    code.mov_imm(16, pc + len);
    code.str_w(16, STATE, PC);
    let call = |code: &mut Assembler, block: &mut Block, callout: Callout| {
        block.calls.push((code.offset(), callout));
        code.word(0);
    };
    let access = |code: &mut Assembler, block: &mut Block, callout: Callout| {
        code.mov(16, gpr(16));
        call(code, block, callout);
    };
    let mut link = None;
    match word {
        _ if location.thumb() && word >> 8 == 0xDF => {
            code.mov_imm(16, word & 0xFF);
            call(&mut code, &mut block, Callout::Svc);
        }
        // bx lr
        _ if location.thumb() => {
            assert_eq!(word, 0x4770);
            code.mov(16, abi::GUEST_GPR[14]);
            code.str_w(16, STATE, PC);
            code.ldr_w(17, STATE, PC + 4);
            code.bfi(false, 17, 31, 0, 1);
            code.str_w(17, STATE, PC + 4);
        }
        // svc
        _ if word >> 24 == 0xEF => {
            code.mov_imm(16, word & 0xFF_FFFF);
            call(&mut code, &mut block, Callout::Svc);
        }
        // ldr rt, [rn] through the view
        _ if word & 0xFFF0_0FFF == 0xE590_0000 => {
            if cx.goes_direct(location, 5) {
                code.mov(16, gpr(16));
                let fast = code.offset();
                code.mem_register(
                    crate::jit_asm::assembler::Access::LOAD_W,
                    gpr(12),
                    host_reg::MEMORY,
                    16,
                    crate::jit_asm::assembler::HostExtend::Uxtw,
                    false,
                );
                let done = code.new_label();
                code.branch(done);
                block.fastmem.push(FastmemAccess { offset: fast, slow_path: code.offset(), number: 5 });
                call(&mut code, &mut block, Callout::Read { log2: 2 });
                code.mov(gpr(12), 16);
                code.bind(done);
            } else {
                block.storable = false;
                access(&mut code, &mut block, Callout::Read { log2: 2 });
                code.mov(gpr(12), 16);
            }
            link = Some(pc + 4);
        }
        // ldrex rt, [rn] and strex rd, rm, [rn], also of the other sizes
        _ if word & 0xFF90_0FFF == 0xE190_0F9F => {
            let log2 = [2, 3, 0, 1][(word >> 21 & 3) as usize];
            access(&mut code, &mut block, Callout::ReadExclusive { log2 });
            code.mov(gpr(12), 16);
            if log2 == 3 {
                code.lsr_x(abi::GUEST_GPR[(word >> 12 & 15) as usize + 1], 16, 32);
            }
        }
        _ if word & 0xFF90_0FF0 == 0xE180_0F90 => {
            let log2 = [2, 3, 0, 1][(word >> 21 & 3) as usize];
            code.mov(17, gpr(0));
            if log2 == 3 {
                code.bfi(true, 17, abi::GUEST_GPR[(word & 15) as usize + 1], 32, 32);
            }
            access(&mut code, &mut block, Callout::WriteExclusive { log2 });
            code.mov(gpr(12), 16);
        }
        // movw rd, #imm16
        _ if word >> 20 == 0xE30 => {
            code.mov_imm(gpr(12), word >> 4 & 0xF000 | word & 0xFFF);
            link = Some(pc + 4);
        }
        // mcr p15, 0, rt, c13, c0, 2
        _ if word & 0xFFFF_0FFF == 0xEE0D_0F50 => code.str_w(gpr(12), STATE, offset_of!(State, uprw) as u32),
        // mcr p15, 0, rt, c7, c10, 5
        _ if word & 0xFFFF_0FFF == 0xEE07_0FBA => code.dmb_ish(),
        // vmsr fpscr, rt: the modes only
        _ if word & 0xFFFF_0FFF == 0xEEE1_0A10 => {
            code.ldr_w(17, STATE, PC + 4);
            code.lsr_x(16, gpr(12), 16);
            code.bfi(false, 17, 16, 16, 16);
            code.str_w(17, STATE, PC + 4);
            code.msr_fpcr(gpr(12));
            call(&mut code, &mut block, Callout::RefreshEntryTable);
        }
        // nop, bkpt, udf
        _ if [0xE320_F000, 0xE120_0070, 0xE7F0_00F0].contains(&word) => {
            let kind = match word >> 20 {
                0xE32 => Exception::Yield,
                0xE12 => Exception::Breakpoint,
                _ => Exception::Undefined,
            };
            code.mov_imm(16, kind as u32);
            code.mov_imm(17, pc);
            call(&mut code, &mut block, Callout::Exception);
        }
        0xDEAD_DEAD => {
            code.mov_imm(16, pc);
            code.str_w(16, STATE, PC);
            call(&mut code, &mut block, Callout::Interpret);
        }
        // adds rd, rn, #imm8
        _ if word & 0xFFF0_0F00 == 0xE290_0000 => {
            code.add_sub_imm(AddSub { flags: true, ..AddSub::ADD }, gpr(12), gpr(16), word & 0xFF);
            link = Some(pc + 4);
        }
        // b
        _ if word >> 24 == 0xEA => link = Some(pc.wrapping_add(8).wrapping_add_signed((word << 8) as i32 >> 6)),
        // bx lr
        BX_LR => {
            code.mov(16, abi::GUEST_GPR[14]);
            code.str_w(16, STATE, PC);
        }
        _ => panic!("{word:08x} at {pc:#x}"),
    }
    if let Some(target) = link {
        code.mov_imm(16, target);
        code.str_w(16, STATE, PC);
        if !location.single_step() {
            let out = code.new_label();
            code.tbz(true, host_reg::TICKS, 63, out);
            block
                .links
                .push(Link { offset: code.offset(), target: Location(location.0 & !0xFFFF_FFFF | target as u64) });
            code.word(0);
            code.bind(out);
        }
    }
    call(&mut code, &mut block, Callout::ReturnToDispatcher);
    code.finish().unwrap();
    block.code = code.code;
    block
}

// The tests of the C++

#[test]
fn svc() {
    let mut m = Machine::new(&[0xEF00_01EE, 0xE30A_0071, TO_ITSELF]);
    m.state.ctx.cpsr = 0x1D0;
    assert_eq!(m.run(3), Halt::SliceEnd);
    assert_eq!(m.env.calls, [(0x1EE, CODE + 4, 1)]);
    assert_eq!((m.r()[15], m.r()[0]), (CODE + 8, 41073));
    assert_eq!((m.env.left, m.env.ran), (0, 3));
}

#[test]
fn coprocessor() {
    for (word, uprw, r1) in [
        (0xEE1D_1F70, 0xCAFE, 0xF00D), // mrc p15, 0, r1, c13, c0, 3
        (0xEE1D_1F50, 0xCAFE, 0xCAFE), // mrc p15, 0, r1, c13, c0, 2
        (0xEE0D_0F50, 0xAAAA, 0),      // mcr p15, 0, r0, c13, c0, 2
        (0xEE07_0FBA, 0xCAFE, 0),      // mcr p15, 0, r0, c7, c10, 5
    ] {
        let mut m = Machine::new(&[word, TO_ITSELF]);
        (m.state.tls, m.state.uprw, m.state.ctx.r[0]) = (0xF00D, 0xCAFE, 0xAAAA);
        assert_eq!(m.run(2), Halt::SliceEnd);
        assert_eq!((m.state.tls, m.state.uprw, m.r()[1]), (0xF00D, uprw, r1), "{word:08x}");
    }
}

// What this runtime adds

#[test]
fn everything_goes_in_and_out_and_through_a_call() {
    for number in [0u32, 2] {
        let mut m = Machine::new(&[0xEF00_0000 | number, 0xEF00_0001]);
        m.state.ctx.r[..15].iter_mut().enumerate().for_each(|(n, r)| *r = 0x8101_0101u32.wrapping_mul(n as u32 + 1));
        m.state.ctx.fpr = std::array::from_fn(|n| 0x9001_0001u32.wrapping_mul(n as u32 + 1));
        m.state.ctx.cpsr = 0xA80A_0010;
        m.state.ctx.fpscr = 0x6000_0010;
        let mut want = m.state;
        if number == 2 {
            Env::default().svc(&mut want, 2);
        }
        want.ctx.r[15] = CODE + 8;
        assert_eq!(m.run(100), Halt::Reschedule);
        assert_eq!(m.state, want);
        assert_eq!(m.env.ran, 2);
    }
}

#[test]
fn a_loop_ends_with_its_time_and_goes_on_later() {
    for way in [Way::Direct, Way::Together, Way::ByHand] {
        // adds r0, r0, #1; b
        let mut m = Machine::new(&[0xE290_0001, 0xEAFF_FFFD]);
        m.way = way;
        assert_eq!(m.run(1000), Halt::SliceEnd);
        assert_eq!(m.r()[0], 500);
        assert_eq!(m.run(500), Halt::SliceEnd);
        assert_eq!((m.r()[0], m.env.ran), (750, 1500));
        let translated = m.translated.len();
        assert!(translated <= 2);

        // Code that changes. The other half of the loop still leads to it.
        m.change_code(CODE, &[0xE290_0010]);
        m.run(100);
        assert_eq!(m.r()[0], 750 + 50 * 16);
        assert!(m.translated.len() > translated);
        m.runtime.clear();
        assert!(!m.runtime.contains(Location::new(VAddr(CODE), USER, 0)));
        m.run(100);
        assert_eq!(m.r()[0], 750 + 100 * 16);
    }
}

#[test]
fn one_step() {
    let mut m = Machine::new(&[0xE290_0001, 0xEF00_0009, 0xEAFF_FFFC]);
    for n in 0..7 {
        assert_eq!(m.r()[15], CODE + n % 3 * 4);
        assert_eq!(m.go(1000, true), Halt::SliceEnd);
    }
    assert_eq!((m.r()[0], m.env.ran, m.env.calls.len()), (3, 7, 2));
    assert!(m.translated.iter().all(|location| location.single_step()));
    // The code for steps is none for a run.
    m.run(10);
    assert!(m.env.ran >= 17);
}

/// Functions that are called by an address in a register and return by theirs: all by the entry table.
#[test]
fn calls_and_returns() {
    calls_and_returns_of(|m| m);
    calls_and_returns_of(Machine::without_tables);
}
fn calls_and_returns_of(change: fn(Machine) -> Machine) {
    // mov r4, #0; loop: blx r5; blx r6; subs r7, r7, #1; bne loop; svc 1
    let mut m = Machine::new(&[0xE3A0_4000, 0xE12F_FF35, 0xE12F_FF36, 0xE257_7001, 0x1AFF_FFFB, 0xEF00_0001]);
    m = change(m);
    m.write(CODE + 0x1000, &[0xE284_4001, BX_LR]); // add r4, r4, #1
    // push {r4, lr}; blx r5; pop {r0, lr}; add r4, r4, #15; bx lr
    m.write(CODE + 0x2000, &[0xE92D_4010, 0xE12F_FF35, 0xE8BD_4001, 0xE284_400F, BX_LR]);
    (m.state.ctx.r[5], m.state.ctx.r[6], m.state.ctx.r[7]) = (CODE + 0x1000, CODE + 0x2000, 1000);
    m.state.ctx.r[13] = DATA + 0x1000;
    assert_eq!(m.run(1_000_000), Halt::Reschedule);
    assert_eq!((m.r()[4], m.r()[13], m.r()[15]), (17_000, DATA + 0x1000, CODE + 24));
    assert!(m.translated.len() < 12);
    // The first of them changes, and is found through the table by both.
    m.change_code(CODE + 0x1000, &[0xE284_4002]);
    (m.state.ctx.r[15], m.state.ctx.r[7]) = (CODE, 10);
    m.run(1_000_000);
    assert_eq!(m.r()[4], 10 * 19);
}

#[test]
fn a_program_that_makes_up_returns_is_stopped() {
    for tables in [true, false] {
        // It goes to itself, and nowhere looks at its time when there is a table.
        let mut m = Machine::new(&[BX_LR]);
        if !tables {
            m = m.without_tables();
        }
        assert_eq!(m.runtime.0.config.entry_table, tables, "there is room low in the address space");
        m.state.ctx.r[14] = CODE;
        assert_eq!(m.run(1000), Halt::SliceEnd);
        assert_eq!((m.r()[15], m.runtime.counters().forced_out), (CODE, tables as u64));
        assert!(m.env.ran >= 1000);
        // Afterwards it runs as before.
        m.change_code(CODE, &[0xEF00_0001]);
        assert_eq!(m.run(10), Halt::Reschedule);
    }
}

/// Far functions that call each other, in code memory that they do not all fit in.
#[test]
fn room_is_made_while_it_runs() {
    const COUNT: u32 = 12_000;
    const APART: u32 = 0x400;
    for way in [Way::Direct, Way::Together] {
        let mut m = Machine::new(&[]);
        m.way = way;
        m.runtime = JitRuntime::new(0).unwrap();
        m.space.map(VAddr(CODE), 0x100_0000, PAddr(FCRAM_PADDR));
        for n in 0..COUNT {
            // add r0, r0, #1 as often as there is room, and b to the next
            let mut words = vec![0xE280_0001; APART as usize / 4 - 1];
            words.push(0xEAFF_FFFF);
            m.write(CODE + n * APART, &words);
        }
        m.write(CODE + COUNT * APART, &[0xEF00_0001]);
        assert_eq!(m.run(10_000_000), Halt::Reschedule);
        assert_eq!(m.r()[0], COUNT * (APART / 4 - 1));
        assert_eq!(m.env.ran, (COUNT * APART / 4 + 1) as u64);
        assert!(!m.runtime.contains(Location::new(VAddr(CODE), USER, 0)), "it was full");
    }
}

#[test]
fn to_thumb_and_back() {
    // blx r5; blx r5; svc 1
    let mut m = Machine::new(&[0xE12F_FF35, 0xE12F_FF35, 0xEF00_0001]);
    // svc 7; bx lr
    m.write(CODE + 0x1000, &[0x4770_DF07]);
    m.state.ctx.r[5] = CODE + 0x1001;
    assert_eq!(m.run(100), Halt::Reschedule);
    let calls: Vec<_> = m.env.calls.iter().map(|&(number, pc, _)| (number, pc)).collect();
    assert_eq!(calls, [(7, CODE + 0x1002), (7, CODE + 0x1002), (1, CODE + 12)]);
    assert_eq!(m.state.ctx.cpsr & 0x20, 0);
}

/// More modes than there are tables.
#[test]
fn each_mode_has_its_own_code() {
    // loop: vmsr fpscr, r0; blx r5; add r0, r0, r1; subs r7, r7, #1; bne loop; svc 1
    let mut m = Machine::new(&[0xEEE1_0A10, 0xE12F_FF35, 0xE080_0001, 0xE257_7001, 0x1AFF_FFFA, 0xEF00_0001]);
    // vdiv.f32 s0, s1, s2; vmov r2, s0; add r3, r3, r2; bx lr
    m.write(CODE + 0x1000, &[0xEE80_0A81, 0xEE10_2A10, 0xE083_3002, BX_LR]);
    m.state.ctx.fpr[1] = 1f32.to_bits();
    m.state.ctx.fpr[2] = 3f32.to_bits();
    // Rounding goes round, with flush to zero in every other four, and default NaNs in the last eight.
    (m.state.ctx.r[1], m.state.ctx.r[5], m.state.ctx.r[7]) = (1 << 22, CODE + 0x1000, 16);
    assert_eq!(m.run(1_000_000), Halt::Reschedule);
    // To nearest and up are 3EAAAAAB, down and to zero 3EAAAAAA.
    assert_eq!(m.r()[3], 0x3EAA_AAAAu32.wrapping_mul(16) + 8);
    assert_eq!(m.state.ctx.fpscr & 0xFFFF_0000 & !USER, 15 << 22 | m.state.ctx.fpscr & 0xF000_0000);
    let modes: std::collections::HashSet<_> = m.translated.iter().map(|location| location.0 >> 32).collect();
    assert_eq!(modes.len(), 16);
    // The kernel changes it too.
    let mut m = Machine::new(&[0xEF00_0004, 0xE12F_FF35, 0xEF00_0001]);
    m.write(CODE + 0x1000, &[0xEE80_0A81, 0xEE10_2A10, BX_LR]);
    (m.state.ctx.fpr[1], m.state.ctx.fpr[2]) = (1f32.to_bits(), 3f32.to_bits());
    m.state.ctx.fpscr = 3 << 22;
    m.state.ctx.r[5] = CODE + 0x1000;
    m.run(100);
    assert_eq!((m.r()[2], m.state.ctx.fpscr), (0x3EAA_AAAA, 2 << 22 | 0x10));
}

#[test]
fn accesses_that_the_host_refuses() {
    // loop: ldr r0, [r1]; str r0, [r2, #4]!; subs r7, r7, #1; bne loop; svc 1
    let mut m = Machine::new(&[0xE591_0000, 0xE5A2_0004, 0xE257_7001, 0x1AFF_FFFB, 0xEF00_0001]);
    (m.state.ctx.r[1], m.state.ctx.r[2], m.state.ctx.r[7]) = (NOWHERE, DATA, 100);
    m.write(DATA, &[!0; 101]);
    // The loop goes on in the code it is in until it is left.
    assert_eq!(m.run(70), Halt::SliceEnd);
    assert_eq!(m.run(1_000_000), Halt::Reschedule);
    assert_eq!((m.r()[0], m.r()[2]), (0, DATA + 400));
    let read = |at| m.space.read::<u32>(VAddr(at));
    assert_eq!((read(DATA), read(DATA + 4), read(DATA + 400)), (!0, 0, 0));
    // The load looks before from the 16th time on.
    let counters = m.runtime.counters();
    assert!((16..20).contains(&counters.faults) && counters.checked == 1, "{counters:?}");
    assert_eq!(counters.faults + counters.not_open, 100);
    // Now there is something, and it is still right.
    m.space.map(VAddr(NOWHERE), PAGE_SIZE, PAddr(FCRAM_PADDR + 0x40_0000));
    m.write(NOWHERE, &[77]);
    (m.state.ctx.r[15], m.state.ctx.r[7]) = (CODE, 3);
    m.run(1_000_000);
    assert_eq!((m.r()[0], m.runtime.counters()), (77, counters));
}

/// Every kind of access, to pages that are open and to pages the renderer has taken: there the host refuses it, and the
/// runtime carries it out. Nothing else may differ.
#[test]
fn refused_accesses_do_the_same() {
    const LINEAR: u32 = LINEAR_HEAP_VADDR;
    #[rustfmt::skip]
    let accesses = [
        0xE5D9_0003, // ldrb r0, [r9, #3]
        0xE1D9_10D5, // ldrsb r1, [r9, #5]
        0xE1D9_20B6, // ldrh r2, [r9, #6]
        0xE159_30FA, // ldrsh r3, [r9, #-10]
        0xE499_4004, // ldr r4, [r9], #4
        0xE719_410A, // ldr r4, [r9, -r10, lsl #2]
        0xE7F9_400A, // ldrb r4, [r9, r10]!
        0xE049_40B2, // strh r4, [r9], #-2
        0xE5C9_4001, // strb r4, [r9, #1]
        0xE1C9_60D8, // ldrd r6, r7, [r9, #8]
        0xE1C9_60F8, // strd r6, r7, [r9, #8]
        0xE8B9_00FF, // ldmia r9!, {r0-r7}
        0xE929_41FF, // stmdb r9!, {r0-r8, lr}
        0xE999_0202, // ldmib r9, {r1, r9}
        0xEDD9_2A02, // vldr s5, [r9, #8]
        0xED99_3B00, // vldr d3, [r9]
        0xED09_BB02, // vstr d11, [r9, #-8]
        0xECB9_0A08, // vldmia r9!, {s0-s7}
        0xED29_8B10, // vstmdb r9!, {d8-d15}
        0xEC99_EA04, // vldmia r9, {s28-s31}
    ];
    // Once refused, and once not even tried.
    for (tables, checked) in [(true, false), (true, true), (false, false)] {
        let mut m = Machine::new(&[]);
        if !tables {
            m = m.without_tables();
        }
        m._memory.register_table(&m.space.table);
        m.space.map(VAddr(LINEAR), 0x20_0000, PAddr(FCRAM_PADDR));
        // The base is r9 or the stack pointer, which is a host address, in a page or at the end of one.
        for (word, base, at) in accesses.iter().flat_map(|&word| {
            [9, 13].into_iter().flat_map(move |base| [0x10_0100, 0x10_0FF4, 0x10_1004].map(|at| (word, base, at)))
        }) {
            let word = word & !0xF_0000 | base << 16;
            m.change_code(CODE, &[word, 0xEF00_0001]);
            m.runtime.clear();
            if checked {
                m.runtime.0.direct_checked.insert(CODE);
            }
            let mut start = CpuState::default();
            start.ctx.r = std::array::from_fn(|n| 0x8765_4321u32.wrapping_mul(2 * n as u32 + 1));
            start.ctx.fpr = std::array::from_fn(|n| 0x3F81_2345 + 0x0101_0101 * n as u32);
            start.ctx.r[10] = 12;
            start.ctx.r[base as usize] = LINEAR + at;
            start.ctx.r[15] = CODE;
            start.ctx.cpsr = USER | 0xB000_0000;
            let area = 0x10_0000..0x10_2000u32;
            let results = [false, true].map(|taken| {
                for n in area.clone().step_by(4) {
                    m.space.write(VAddr(CODE + n), n.wrapping_mul(0x9E37_79B1));
                }
                let pages = PAddr(FCRAM_PADDR + area.start);
                m._memory.mark(pages, area.len() as u32, PageMark::Cached, taken);
                let before = m.runtime.counters();
                m.state = start;
                assert_eq!(m.run(100), Halt::Reschedule);
                let after = m.runtime.counters();
                let slow = after.faults + after.not_open > before.faults + before.not_open;
                assert_eq!(slow, taken, "{word:08x} at {at:#x}");
                m._memory.mark(pages, area.len() as u32, PageMark::Cached, false);
                let data: Vec<u32> = area.clone().step_by(4).map(|n| m.space.read(VAddr(CODE + n))).collect();
                (m.state, data)
            });
            assert_eq!(results[0].0, results[1].0, "{word:08x} at {at:#x}");
            assert!(results[0].1 == results[1].1, "memory after {word:08x} at {at:#x}");
        }
        assert_eq!(m.runtime.counters().not_open > 0, checked);
    }
}

#[test]
fn accesses_of_blocks_that_the_host_refuses() {
    // ldr r0, [r1]; b
    let mut m = Machine::new(&[0xE591_0000, 0xEAFF_FFFD]);
    m.way = Way::ByHand;
    m.write(DATA, &[55]);
    m.state.ctx.r[1] = DATA;
    m.run(100);
    assert_eq!((m.r()[0], m.translated.len()), (55, 2));
    m.state.ctx.r[1] = NOWHERE;
    m.run(14);
    assert_eq!((m.r()[0], m.translated.len()), (0, 2));
    m.run(100);
    let first = Location::new(VAddr(CODE), USER, 0);
    assert_eq!(m.translated.iter().filter(|location| **location == first).count(), 2, "after the 8th");
    m.state.ctx.r[1] = DATA;
    m.run(100);
    assert_eq!((m.r()[0], m.runtime.0.slow_accesses.len()), (55, 1));
}

#[test]
fn exclusive_accesses() {
    // ldrex r0, [r1]; strex r2, r3, [r1]; strex r4, r3, [r1]; ldrexd r6, [r1]; strexd r8, r6, [r5]; svc 1
    let program = [0xE191_0F9F, 0xE181_2F93, 0xE181_4F93, 0xE1B1_6F9F, 0xE1A5_8F96, 0xEF00_0001];
    let mut m = Machine::new(&program);
    m.write(DATA, &[5, 6]);
    (m.state.ctx.r[1], m.state.ctx.r[3], m.state.ctx.r[5]) = (DATA, 9, DATA + 8);
    assert_eq!(m.run(100), Halt::Reschedule);
    assert_eq!((m.r()[0], m.r()[2], m.r()[4], m.space.read::<u32>(VAddr(DATA))), (5, 0, 1, 9));
    assert_eq!((m.r()[6], m.r()[7], m.r()[8]), (9, 6, 1), "not at another address");
    // Between two slices another core may take it.
    for taken in [false, true] {
        m.state.ctx.r[15] = CODE;
        assert_eq!(m.run(1), Halt::SliceEnd);
        if taken {
            assert_eq!(m.monitor.load::<u32>(0, &m.space, VAddr(DATA)), 9);
            assert!(m.monitor.store(0, &m.space, VAddr(DATA), 9u32));
        }
        m.run(1);
        assert_eq!(m.r()[2], taken as u32);
    }
}

#[test]
fn exceptions_and_panics() {
    let mut m = Machine::new(&[0xE320_F000, 0xE7F0_00F0]);
    assert_eq!(m.run(100), Halt::Fault { pc: VAddr(CODE + 4) });
    assert_eq!((m.r()[15], m.env.ran), (CODE + 4, 2));

    let mut m = Machine::new(&[0xE320_F000, 0xE120_0070]);
    assert_eq!(m.run(100), Halt::Fault { pc: VAddr(CODE + 4) });
    m.env.debugging = true;
    assert_eq!(m.run(100), Halt::Breakpoint);
    assert_eq!(m.r()[15], CODE + 4);

    // Where nothing is
    m.state.ctx.r[15] = NOWHERE;
    assert_eq!(m.run(100), Halt::Fault { pc: VAddr(NOWHERE) });

    // From the kernel, and from a translator that was called by the program's code and before it.
    let mut m = Machine::new(&[0xE290_0001, 0xEF00_0003, 0xE12F_FF35]);
    m.write(CODE + 0x1000, &[0x1234_5678, 0]);
    m.state.ctx.r[5] = CODE + 0x1000;
    let panic = |m: &mut Machine| {
        let panic = catch_unwind(AssertUnwindSafe(|| m.run(100))).unwrap_err();
        let text = panic.downcast::<String>().map(|text| *text);
        text.unwrap_or_else(|panic| panic.downcast::<&str>().unwrap().to_string())
    };
    m.way = Way::ByHand;
    assert_eq!(panic(&mut m), "the kernel is lost");
    assert_eq!((m.r()[0], m.r()[15]), (1, CODE + 8));
    m.way = Way::Direct;
    m.write(CODE + 0x1000, &[0xEC00_0000]);
    assert!(panic(&mut m).starts_with("ec000000 at"));
    m.state.ctx.r[15] = CODE + 0x1000;
    assert!(panic(&mut m).starts_with("ec000000 at"));
    // And it still works.
    m.change_code(CODE + 0x1000, &[0xEF00_0001]);
    assert_eq!(m.run(100), Halt::Reschedule);
}

/// Another address space for the same code: none of it is used.
#[test]
fn another_view() {
    let mut m = Machine::new(&[0xE591_0000, 0xEF00_0001]);
    m.state.ctx.r[1] = DATA;
    m.write(DATA, &[1]);
    m.run(100);
    let other = Machine::new(&[0xE591_0000, 0xEF00_0001]);
    other.write(DATA, &[2]);
    m.space = other.space;
    m.state.ctx.r[15] = CODE;
    assert_eq!(m.run(100), Halt::Reschedule);
    assert_eq!(m.r()[0], 2);
}

#[test]
fn a_block_from_disk_runs() {
    let mut m = Machine::new(&[0xE290_0001, 0xEAFF_FFFD]);
    let first = Location::new(VAddr(CODE), USER, 0);
    let mut kept: HashMap<Location, Vec<u8>> = HashMap::new();
    for round in 0..2 {
        m.runtime = JitRuntime::new(16 << 20).unwrap();
        m.state.ctx.r[..].fill(0);
        m.state.ctx.r[15] = CODE;
        m.env = Env { left: 100, ..Env::default() };
        let mut made = 0;
        let mut translate = |cx: &TranslateContext<'_>, location: Location| {
            if let Some(bytes) = kept.get(&location) {
                return Translated::Ir(stored::restore(location, bytes, cx).unwrap());
            }
            made += 1;
            let block = by_hands(cx, location);
            kept.insert(location, stored::store(location, &block, cx.config, cx.guest).unwrap());
            Translated::Ir(block)
        };
        let mut cx = RunContext { core: 0, space: &m.space, monitor: &m.monitor, env: &mut m.env };
        assert_eq!(m.runtime.run(&mut m.state, &mut cx, &mut translate), Halt::SliceEnd);
        assert_eq!((m.r()[0], made), (50, if round == 0 { 2 } else { 0 }));
        assert!(m.runtime.contains(first));
    }
}

// Programs made at random against an interpreter of the few instructions in them

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// AND, EOR, SUB, RSB, ADD, ADC, SBC, ORR, BIC, MOV, MVN, CMP, TST with a shifted register or an immediate; LDR and STR
/// (words) by r11 to r13, which stay in the data; forward branches.
fn random_instruction(random: &mut Random, left: u32) -> u32 {
    let cond = if random.below(3) == 0 { random.below(14) } else { 14 } << 28;
    let register = |random: &mut Random| random.below(11);
    match random.below(8) {
        0 if left > 2 => cond | 0x0A00_0000 | random.below(left - 2),
        1 | 2 => {
            let base = 11 + random.below(3);
            let load = random.below(2);
            let up = random.below(2);
            let (rt, offset) = (register(random), random.below(0x40) * 4);
            cond | 0x0500_0000 | up << 23 | load << 20 | base << 16 | rt << 12 | offset
        }
        _ => {
            let op = [0, 1, 2, 3, 4, 5, 6, 8, 10, 12, 13, 14, 15][random.below(13) as usize];
            let s = if op == 8 || op == 10 { 1 } else { random.below(2) };
            let rd = if op == 8 || op == 10 { 0 } else { register(random) };
            let rn = if op == 13 || op == 15 { 0 } else { register(random) };
            let operand = if random.below(2) == 0 {
                1 << 25 | random.below(0x1000)
            } else {
                random.below(32) << 7 | random.below(4) << 5 | register(random)
            };
            cond | op << 21 | s << 20 | rn << 16 | rd << 12 | operand
        }
    }
}

struct Interpreter<'a> {
    r: [u32; 16],
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    data: &'a mut dyn FnMut(u32, Option<u32>) -> u32,
}
impl Interpreter<'_> {
    fn execute(&mut self, word: u32) {
        let next = self.r[15] + 4;
        self.r[15] = next;
        let holds = match word >> 29 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => !self.z && self.n == self.v,
            _ => true,
        };
        if holds == (word >> 28 & 1 != 0 && word >> 28 != 15) {
            return;
        }
        let of = |at: u32| (word >> at & 15) as usize;
        if word >> 25 & 7 == 5 {
            self.r[15] = (next + 4).wrapping_add_signed((word << 8) as i32 >> 6);
            return;
        }
        if word >> 26 & 3 == 1 {
            let offset = word & 0xFFF;
            let offset = if word >> 23 & 1 != 0 { offset } else { offset.wrapping_neg() };
            let addr = self.r[of(16)].wrapping_add(offset);
            if word >> 20 & 1 != 0 {
                self.r[of(12)] = (self.data)(addr, None);
            } else {
                (self.data)(addr, Some(self.r[of(12)]));
            }
            return;
        }
        let (b, carry) = if word >> 25 & 1 != 0 {
            let value = (word & 0xFF).rotate_right(word >> 7 & 30);
            (value, if word >> 8 & 15 == 0 { self.c } else { value >> 31 != 0 })
        } else {
            let (m, by) = (self.r[of(0)], word >> 7 & 31);
            let bit = |n: u32| m >> n & 1 != 0;
            match (word >> 5 & 3, by) {
                (0, 0) => (m, self.c),
                (0, _) => (m << by, bit(32 - by)),
                (1, 0) => (0, bit(31)),
                (1, _) => (m >> by, bit(by - 1)),
                (2, 0) => ((m as i32 >> 31) as u32, bit(31)),
                (2, _) => ((m as i32 >> by) as u32, bit(by - 1)),
                (_, 0) => ((self.c as u32) << 31 | m >> 1, bit(0)),
                (_, _) => (m.rotate_right(by), bit(by - 1)),
            }
        };
        let a = self.r[of(16)];
        let add = |a: u32, b: u32, c: bool| {
            let sum = a as u64 + b as u64 + c as u64;
            let result = sum as u32;
            (result, sum >> 32 != 0, ((a ^ result) & (b ^ result)) >> 31 != 0)
        };
        let logic = |value: u32| (value, carry, self.v);
        let (value, c, v) = match word >> 21 & 15 {
            0 | 8 => logic(a & b),
            1 => logic(a ^ b),
            2 | 10 => add(a, !b, true),
            3 => add(b, !a, true),
            4 => add(a, b, false),
            5 => add(a, b, self.c),
            6 => add(a, !b, self.c),
            12 => logic(a | b),
            13 => logic(b),
            14 => logic(a & !b),
            _ => logic(!b),
        };
        if word >> 20 & 1 != 0 {
            (self.n, self.z, self.c, self.v) = (value >> 31 != 0, value == 0, c, v);
        }
        if !matches!(word >> 21 & 15, 8 | 10) {
            self.r[of(12)] = value;
        }
    }
}

#[test]
fn random_programs() {
    const LEN: u32 = 60;
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut machines = [Machine::new(&[]), Machine::new(&[]).without_tables()];
    for round in 0..800 {
        let m = &mut machines[round % 2];
        let mut program: Vec<u32> = (0..LEN).map(|n| random_instruction(&mut random, LEN - n)).collect();
        program.push(0xEF00_0001);
        m.change_code(CODE, &program);
        let mut start = CpuState::default();
        start.ctx.r = std::array::from_fn(|_| random.next().wrapping_mul(random.next() | 1));
        // Every other program has one of its bases where nothing is, or at the edge of it.
        start.ctx.r[11] = [DATA + 0x400, NOWHERE, CODE + 0x20_0000, CODE + 0x1F_FFC0][random.below(4) as usize];
        start.ctx.r[12] = DATA + 0x500;
        start.ctx.r[13] = [DATA + 0x600, NOWHERE + 0x1000][random.below(4) as usize / 3];
        start.ctx.r[15] = CODE;
        start.ctx.cpsr = USER | random.next() & 0xF000_0000;
        let fill: Vec<u32> = (0..0x200).map(|_| random.next()).collect();
        m.write(DATA + 0x200, &fill);
        m.write(CODE + 0x1F_FE00, &fill[..0x80]);

        // The interpreter's memory: what it writes goes there only.
        let mut written: HashMap<u32, u32> = HashMap::new();
        let space = &m.space;
        let mut data = |addr: u32, value: Option<u32>| match value {
            Some(value) if space.is_mapped(VAddr(addr), 4) => written.insert(addr, value).unwrap_or(0),
            Some(_) => 0,
            None => written.get(&addr).copied().unwrap_or_else(|| space.read(VAddr(addr))),
        };
        let bit = |n: u32| start.ctx.cpsr >> n & 1 != 0;
        let mut other = Interpreter { r: start.ctx.r, n: bit(31), z: bit(30), c: bit(29), v: bit(28), data: &mut data };
        while other.r[15] < CODE + LEN * 4 {
            other.execute(program[((other.r[15] - CODE) / 4) as usize]);
        }
        let flags = (other.n as u32) << 3 | (other.z as u32) << 2 | (other.c as u32) << 1 | other.v as u32;
        let mut want = start;
        want.ctx.r = other.r;
        want.ctx.r[15] += 4;
        want.ctx.cpsr = USER | flags << 28;
        m.state = start;
        assert_eq!(m.run(1_000_000), Halt::Reschedule);
        m.state.ctx.fpexc = 0;
        assert_eq!(m.state, want, "round {round}: {program:08x?}");
        for (addr, value) in written {
            assert_eq!(m.space.read::<u32>(VAddr(addr)), value, "round {round} at {addr:#x}: {program:08x?}");
        }
    }
    assert!(machines.iter().all(|m| m.runtime.counters().faults > 20));
}
