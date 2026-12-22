// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-exec`: tests, among them those of dynarmic (`tests/A32`, 0BSD) for ARMv6 instructions.

use super::*;
use crate::ref_decode::{decode_arm, decode_thumb};
use crate::{CpuEnv, ExclusiveMonitor};
use cal3ds_api::{PAddr, regions::*};
use cal3ds_mem::{GuestMemory, PageTable};
use std::collections::HashSet;

const BASE: u32 = HEAP_VADDR;
const PAGES: u32 = 4;

struct Env {
    left: u64,
    reported: u64,
    /// Number, r15 and the ticks reported until then.
    calls: Vec<(u32, u32, u64)>,
    exit: SvcExit,
    /// What an SVC leaves of the slice.
    left_after_svc: Option<u64>,
    breakpoints: Vec<u32>,
    debugging: bool,
}

impl CpuEnv for Env {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.calls.push((number, state.ctx.r[15], self.reported));
        self.left = self.left_after_svc.unwrap_or(self.left);
        self.exit
    }
    fn ticks_left(&self) -> u64 {
        self.left
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.reported += ticks;
        self.left = self.left.saturating_sub(ticks);
    }
    fn breakpoint(&self, pc: VAddr) -> bool {
        self.breakpoints.contains(&pc.0)
    }
    fn debugging(&self) -> bool {
        self.debugging
    }
}

struct Machine {
    core: RefInterpreter,
    state: CpuState,
    space: AddressSpace,
    monitor: ExclusiveMonitor,
    env: Env,
}

impl Machine {
    fn new() -> Self {
        let space = GuestMemory::new(true).unwrap().space(&PageTable::new());
        space.map(VAddr(BASE), PAGES * PAGE_SIZE, PAddr(FCRAM_PADDR));
        let env = Env {
            left: 0,
            reported: 0,
            calls: vec![],
            exit: SvcExit::Continue,
            left_after_svc: None,
            breakpoints: vec![],
            debugging: false,
        };
        let mut state = CpuState::default();
        state.ctx.cpsr = 0x1D0;
        state.ctx.r[15] = BASE;
        Self { core: RefInterpreter::new(), state, space, monitor: ExclusiveMonitor::new(2), env }
    }
    fn arm(code: &[u32]) -> Self {
        let machine = Self::new();
        machine.space.write_block(VAddr(BASE), bytemuck::cast_slice(code));
        machine
    }
    fn thumb(code: &[u16]) -> Self {
        let mut machine = Self::new();
        machine.space.write_block(VAddr(BASE), bytemuck::cast_slice(code));
        machine.state.ctx.cpsr |= THUMB;
        machine
    }
    fn with(mut self, registers: &[(usize, u32)]) -> Self {
        for &(index, value) in registers {
            self.state.ctx.r[index] = value;
        }
        self
    }

    fn cx(&mut self) -> (&mut RefInterpreter, &mut CpuState, RunContext<'_>) {
        let cx = RunContext { core: 0, space: &self.space, monitor: &self.monitor, env: &mut self.env };
        (&mut self.core, &mut self.state, cx)
    }
    fn step(&mut self) -> Halt {
        let (core, state, mut cx) = self.cx();
        core.step(state, &mut cx)
    }
    #[track_caller]
    fn steps(mut self, count: usize) -> Self {
        for _ in 0..count {
            assert_eq!(self.step(), Halt::SliceEnd);
        }
        self
    }
    fn run(&mut self, ticks: u64) -> Halt {
        self.env.left = ticks;
        let (core, state, mut cx) = self.cx();
        core.run(state, &mut cx)
    }
    fn execute(&mut self, op: &DecodedOp) -> Option<Halt> {
        let (_, state, mut cx) = self.cx();
        execute(op, state, &mut cx)
    }

    fn r(&self, index: usize) -> u32 {
        self.state.ctx.r[index]
    }
    fn pc(&self) -> u32 {
        self.r(15).wrapping_sub(BASE)
    }
    fn cpsr(&self) -> u32 {
        self.state.ctx.cpsr
    }
}

struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

/// One instruction after another, each with registers, flags and a mode of its own, against memory that they all share.
struct Comparison {
    machine: Machine,
    random: Random,
    hash: u64,
    seen: HashSet<Handler>,
}

impl Comparison {
    const WINDOW: u32 = BASE + 0x2800;

    fn new() -> Self {
        let (machine, mut random) = (Machine::new(), Random(1));
        for at in (0..PAGES * PAGE_SIZE).step_by(4) {
            machine.space.write(VAddr(BASE + at), random.next());
        }
        Self { machine, random, hash: 0xCBF2_9CE4_8422_2325, seen: HashSet::new() }
    }

    fn add(&mut self, value: u32) {
        self.hash = (self.hash ^ u64::from(value)).wrapping_mul(0x100_0000_01B3);
    }

    /// What differs on purpose, or is unpredictable in a way that is not worth keeping; the VFP has its own tests.
    fn is_left_out(op: &DecodedOp) -> bool {
        use Handler::*;
        let (rd, rn) = (op.rd(), op.rn());
        match op.handler {
            Undefined | Bkpt | Svc => true,
            VfpData | Vldm | Vldr | VmovDouble | VmovFromElement | VmovSingle | VmovToElement | VmovTwoSingles
            | Vmrs | Vmsr | Vstm | Vstr => true,
            // Writing back r15, and a pair that begins with it.
            Ldr | Str | Ldrb | Strb | Ldrh | Strh | Ldrsb | Ldrsh | Ldrd | Strd | Ldrt | Strt | Ldrbt | Strbt => {
                rn == 15 && op.load_store().index != Index::Offset || rd == 15 && matches!(op.handler, Ldrd | Strd)
            }
            Ldrexd => rd == 15,
            Strexd => op.rm() == 15,
            Umull | Umlal | Smull | Smlal | Umaal | Smlalxy | Smlald | Smlsld => rd == rn,
            _ => false,
        }
    }

    fn check(&mut self, code: u32, op: &DecodedOp) {
        let thumb = op.size == 2;
        let (machine, random) = (&mut self.machine, &mut self.random);
        const POOL: [u32; 6] = [0x8000_0000, 0x7FFF_FFFF, u32::MAX, 0, 0x8000, 0x7FFF_8000];
        const MODES: [u32; 8] = [16, 16, 16, 16, 19, 31, 17, 23];

        let system = &mut machine.core.system;
        system.change_mode(&mut machine.state, MODES[(random.next() >> 29) as usize]);
        for register in &mut machine.state.ctx.r[..15] {
            let x = random.next();
            *register = match x >> 29 {
                0..=3 => Self::WINDOW + 0x40 + (x & 0x7C) + if x >> 8 & 15 == 0 { x >> 12 & 3 } else { 0 },
                4 => x & 31,
                5 => POOL[x as usize % POOL.len()],
                _ => random.next(),
            };
        }
        let x = random.next();
        let endian = if x & 7 == 0 { BIG_ENDIAN } else { 0 };
        machine.state.ctx.cpsr = x & 0xF80F_01C0 | endian | if thumb { THUMB } else { 0 } | system.mode();
        if x >> 3 & 7 == 0 {
            system.spsr = random.next();
        }
        // The last instruction of a page is a block of its own.
        let at = BASE + PAGE_SIZE - u32::from(op.size);
        if thumb {
            machine.space.write(VAddr(at), code as u16);
        } else {
            machine.space.write(VAddr(at), code);
        }
        machine.state.ctx.r[15] = at;
        machine.monitor.clear(0);
        machine.core.clear_code();
        assert_eq!(machine.step(), Halt::SliceEnd, "{code:08X}");

        self.seen.insert(op.handler);
        let mut window = [0u32; 64];
        self.machine.space.read_block(VAddr(Self::WINDOW), bytemuck::cast_slice_mut(&mut window));
        let CpuState { ctx, .. } = self.machine.state;
        let spsr = self.machine.core.system.spsr;
        ctx.r.into_iter().chain([ctx.cpsr, spsr]).chain(window).for_each(|value| self.add(value));
    }
}

/// The digest is what `InterpreterMainLoop` of the C++ gave for the same steps, compiled and run on the PC.
#[test]
fn arm_instructions_match_the_cpp() {
    // What has so few bits to choose that chance does not find it.
    const RARE: [u32; 11] = [
        0xE10F_1000, // mrs r1, cpsr
        0xE14F_2000, // mrs r2, spsr
        0xE320_F000, // nop, yield, wfe, wfi, sev
        0xE320_F001,
        0xE320_F002,
        0xE320_F003,
        0xE320_F004,
        0xF57F_F01F, // clrex
        0xF101_0200, // setend be, le
        0xF101_0000,
        0xE6BF_3FB4, // rev16 r3, r4
    ];
    let mut comparison = Comparison::new();
    for code in RARE.repeat(16) {
        comparison.check(code, &decode_arm(code));
    }
    for _ in 0..64 {
        // Bits 20 to 27 and 4 to 7 say what an instruction is.
        for kind in 0..1 << 12 {
            let x = comparison.random.next();
            let condition = match x >> 28 {
                0..10 => 14,
                10 => 15,
                _ => comparison.random.next() & 15,
            };
            let mut code = x & 0x000F_FF0F | (kind >> 4) << 20 | (kind & 15) << 4 | condition << 28;
            if kind >> 9 == 2 && comparison.random.next() & 3 != 0 {
                // An offset that stays near.
                code &= !0xF00;
            }
            let op = decode_arm(code);
            if !Comparison::is_left_out(&op) {
                comparison.check(code, &op);
            }
        }
    }
    let is_vfp = |handler: &Handler| format!("{handler:?}").starts_with('V');
    let is_thumb = |handler: &Handler| format!("{handler:?}").starts_with("Thumb");
    let missing: Vec<_> = Handler::ALL
        .iter()
        .filter(|handler| !comparison.seen.contains(handler) && !is_vfp(handler) && !is_thumb(handler))
        .collect();
    assert_eq!(missing, [&Handler::Undefined, &Handler::Bkpt, &Handler::Svc]);
    assert_eq!(comparison.hash, 0x88D1_3A15_3C99_38D2);
}

/// As above, with every halfword four times.
#[test]
fn thumb_instructions_match_the_cpp() {
    let mut comparison = Comparison::new();
    for _ in 0..4 {
        for code in 0..=u16::MAX {
            let op = decode_thumb(code);
            if !Comparison::is_left_out(&op) {
                comparison.check(code.into(), &op);
            }
        }
    }
    assert_eq!(comparison.hash, 0x388D_16A4_F37F_8E6F);
}

/// In user mode `execute` does what the interpreter does, which also knows the other modes.
#[test]
fn execute_is_a_step_in_user_mode() {
    let mut machine = Machine::new();
    let start = machine.state;
    let mut random = Random(7);
    for kind in 0..1 << 12 {
        let code = random.next() & 0x000F_FF0F | (kind >> 4) << 20 | (kind & 15) << 4 | 0xE000_0000;
        let op = decode_arm(code);
        if op.handler == Handler::Svc {
            continue;
        }
        let mut run = |step: bool| {
            machine.space.write_block(VAddr(BASE), &[0; (PAGES * PAGE_SIZE) as usize]);
            machine.space.write(VAddr(BASE), code);
            machine.core.clear_code();
            machine.monitor.clear(0);
            machine.state = start;
            let mut random = Random(kind | 1);
            machine.state.ctx.r[..15].fill_with(|| BASE + 0x1000 + (random.next() & 0x1FFC));
            let halt = if step { machine.step() } else { machine.execute(&op).unwrap_or(Halt::SliceEnd) };
            let mut memory = vec![0; (PAGES * PAGE_SIZE) as usize];
            machine.space.read_block(VAddr(BASE), &mut memory);
            (halt, machine.state, memory)
        };
        assert!(run(true) == run(false), "{code:08X}");
    }
}

#[test]
fn the_slice_ends_where_its_ticks_do() {
    // mov r0, r0 costs 1; the branch to the start costs more.
    let branch = u64::from(decode_arm(0xEAFF_FFFC).ticks);
    let mut machine = Machine::arm(&[0xE280_0001, 0xE280_0001, 0xEAFF_FFFC]);
    assert_eq!(machine.run(0), Halt::SliceEnd);
    assert_eq!((machine.pc(), machine.env.reported), (0, 0));
    assert_eq!(machine.run(1), Halt::SliceEnd);
    assert_eq!((machine.pc(), machine.r(0), machine.env.reported), (4, 1, 1));
    // In the middle of a block it goes on, and an instruction that began is not cut short.
    assert_eq!(machine.run(2), Halt::SliceEnd);
    assert_eq!((machine.pc(), machine.r(0), machine.env.reported), (0, 2, 2 + branch));
    assert_eq!(machine.run(10 * (2 + branch)), Halt::SliceEnd);
    assert_eq!((machine.pc(), machine.r(0)), (0, 22));
}

/// `test_svc.cpp`, and what an SVC does to the slice and to a reservation.
#[test]
fn svc() {
    // svc 0x1ee; mov r0, #41 << 8; b .
    let code = [0xEF00_01EE, 0xE3A0_0C29, 0xEAFF_FFFE];
    let mut machine = Machine::arm(&code).steps(2);
    assert_eq!(machine.env.calls, [(0x1EE, BASE + 4, decode_arm(code[0]).ticks.into())]);
    assert_eq!((machine.pc(), machine.r(0)), (8, 41 << 8));

    // nop; svc 0x32; nop; b .
    let code = [0xE320_F000, 0xEF00_0032, 0xE320_F000, 0xEAFF_FFFE];
    let until_svc = u64::from(decode_arm(code[0]).ticks + decode_arm(code[1]).ticks);
    machine = Machine::arm(&code);
    machine.env.exit = SvcExit::Stop;
    machine.monitor.load::<u32>(0, &machine.space, VAddr(BASE));
    assert_eq!(machine.run(100), Halt::Reschedule);
    assert_eq!((machine.pc(), machine.env.reported), (8, until_svc));
    assert_eq!(machine.env.calls, [(0x32, BASE + 8, until_svc)], "the kernel sees the time");
    assert!(!machine.monitor.store(0, &machine.space, VAddr(BASE), 0u32));

    // It goes on, but the kernel took the rest of the slice.
    machine = Machine::arm(&code);
    machine.env.left_after_svc = Some(1);
    assert_eq!(machine.run(100), Halt::SliceEnd);
    assert_eq!((machine.pc(), machine.env.reported), (12, until_svc + 1));

    // svcne
    let mut machine = Machine::arm(&[0x1F00_0032]);
    machine.state.ctx.cpsr |= Z;
    assert!(machine.steps(1).env.calls.is_empty());
}

#[test]
fn faults_stay_at_the_instruction() {
    // nop; then bkpt, cdp, bkpteq with Z clear.
    let fault = |pc| Halt::Fault { pc: VAddr(BASE + pc) };
    for code in [0xE120_0070, 0xEE00_0100] {
        let mut machine = Machine::arm(&[0xE320_F000, code]);
        assert_eq!(machine.run(100), fault(4), "{code:08X}");
        assert_eq!(machine.pc(), 4);
        machine = Machine::arm(&[0xE320_F000, code & 0x0FFF_FFFF, 0xE120_0070]);
        assert_eq!(machine.run(100), fault(8), "its condition does not hold");
    }
    assert_eq!(Machine::thumb(&[0xBE00]).run(100), fault(0));
    assert_eq!(Machine::thumb(&[0xDE00]).run(100), fault(0));
    // mov pc, #16
    let mut machine = Machine::arm(&[0xE3A0_F010]);
    assert_eq!(machine.run(100), Halt::Fault { pc: VAddr(16) });
    assert_eq!(machine.step(), Halt::Fault { pc: VAddr(16) });
}

#[test]
fn breakpoints() {
    let mut machine = Machine::arm(&[0xE280_0001, 0xE280_0001, 0xE280_0001, 0xEAFF_FFFB]);
    machine.env.breakpoints = vec![BASE + 8];
    assert_eq!(machine.run(6), Halt::SliceEnd, "not asked for in the middle of a block");
    machine.state.ctx.r[15] = BASE;
    machine.state.ctx.r[0] = 0;
    machine.env.debugging = true;
    assert_eq!(machine.run(100), Halt::Breakpoint);
    assert_eq!((machine.pc(), machine.r(0)), (8, 2));
    assert_eq!(machine.run(100), Halt::Breakpoint);
    assert_eq!((machine.pc(), machine.r(0)), (8, 2));
    assert_eq!(machine.step(), Halt::SliceEnd, "off the breakpoint");
    assert_eq!((machine.pc(), machine.r(0)), (12, 3));
    assert_eq!(machine.run(100), Halt::Breakpoint);
    assert_eq!((machine.pc(), machine.r(0)), (8, 5));
}

/// Only a look at the PC tells that `ldrb pc` went elsewhere: it does not end a block.
#[test]
fn a_load_into_the_pc_that_ends_no_block() {
    // ldrb pc, [r1], with 0 there; at 4, behind the block it leaves: nothing mapped.
    let mut machine = Machine::arm(&[0xE5D1_F000, 0xE3A0_0001]).with(&[(1, BASE + 0x100)]);
    assert_eq!(machine.run(100), Halt::Fault { pc: VAddr(4) });
    assert_eq!(machine.r(0), 0);
}

#[test]
fn exclusive_accesses() {
    let at = BASE + 0x100;
    let start = |code: &[u32]| {
        let machine = Machine::arm(code).with(&[(1, at), (4, 0x1122_3344), (5, 0x5566_7788)]);
        machine.space.write(VAddr(at), 0x0102_0304_0506_0708u64);
        machine
    };
    // ldrex, ldrexb, ldrexh, ldrexd r2, [r1]; the store of r4 to it with the result in r0; the same store again.
    for (load, store, little, big) in [
        (0xE191_2F9F, 0xE181_0F94, [0x0506_0708, 0x0102_0304_1122_3344], [0x0807_0605, 0x0102_0304_4433_2211]),
        (0xE1D1_2F9F, 0xE1C1_0F94, [0x08, 0x0102_0304_0506_0744], [0x08, 0x0102_0304_0506_0744]),
        (0xE1F1_2F9F, 0xE1E1_0F94, [0x0708, 0x0102_0304_0506_3344], [0x0807, 0x0102_0304_0506_4433]),
        (0xE1B1_2F9F, 0xE1A1_0F94, [0x0506_0708, 0x5566_7788_1122_3344], [0x0807_0605, 0x8877_6655_4433_2211]),
    ] {
        for (endian, [loaded, stored]) in [(0, little), (BIG_ENDIAN, big)] {
            let mut machine = start(&[load, store, store]);
            machine.state.ctx.cpsr |= endian;
            machine = machine.steps(2);
            assert_eq!((machine.r(0), u64::from(machine.r(2))), (0, loaded), "{load:08X}");
            assert_eq!(machine.space.read::<u64>(VAddr(at)), stored, "{store:08X}");
            if load == 0xE1B1_2F9F {
                assert_eq!(machine.r(3), if endian == 0 { 0x0102_0304 } else { 0x0403_0201 });
            }
            assert_eq!(machine.steps(1).r(0), 1, "used up");
        }
        // clrex, and a store of another core.
        assert_eq!(start(&[load, 0xF57F_F01F, store]).steps(3).r(0), 1);
        let machine = start(&[load, store]).steps(1);
        machine.monitor.load::<u8>(1, &machine.space, VAddr(at));
        assert!(machine.monitor.store(1, &machine.space, VAddr(at), 8u8));
        assert_eq!(machine.steps(1).r(0), 1);
    }
}

/// The cases of `test_coprocessor.cpp` for what the console has.
#[test]
fn thread_registers() {
    // mrc p15, 0, r0, c13, c0, 3; the same with 2; mcr of r1 to it; the write of the other one, which does nothing; dmb.
    let codes = [0xEE1D_0F70, 0xEE1D_2F50, 0xEE0D_1F50, 0xEE0D_1F70, 0xEE07_0FBA];
    for step in [true, false] {
        let mut machine = Machine::arm(&codes).with(&[(1, 5)]);
        (machine.state.tls, machine.state.uprw) = (0x1FF8_2000, 9);
        for code in codes {
            let halt = if step { machine.step() } else { machine.execute(&decode_arm(code)).unwrap_or(Halt::SliceEnd) };
            assert_eq!(halt, Halt::SliceEnd);
        }
        assert_eq!((machine.r(0), machine.r(2)), (0x1FF8_2000, 9));
        assert_eq!((machine.state.tls, machine.state.uprw), (0x1FF8_2000, 5));
    }
}

#[test]
fn smlald_adds_in_64_bits() {
    // smlald r0, r1, r2, r3
    let machine = Machine::arm(&[0xE741_0312]).with(&[(0, 1), (2, 0x8000_8000), (3, 0x8000_8000)]).steps(1);
    assert_eq!((machine.r(0), machine.r(1)), (0x8000_0001, 0));
}

/// `vmsr fpscr, r0; vmrs apsr_nzcv, fpscr`, and an instruction of the VFP that does not exist.
#[test]
fn vfp_instructions_reach_the_vfp() {
    let machine = Machine::arm(&[0xEEE1_0A10, 0xEEF1_FA10]).with(&[(0, 0x6000_0000)]).steps(2);
    assert_eq!((machine.cpsr(), machine.pc()), (0x6000_01D0, 8));
    let undefined = 0xEEBC_0A40 | 1 << 17; // the extension 14
    assert_eq!(decode_arm(undefined).handler, Handler::VfpData);
    assert_eq!(Machine::arm(&[undefined]).step(), Halt::Fault { pc: VAddr(BASE) });
}

#[test]
fn code_is_kept_until_it_is_invalidated() {
    // mov r0, #5; mov r1, #13; add r2, r1, r0; b .
    let mut machine = Machine::arm(&[0xE3A0_0005, 0xE3A0_100D, 0xE081_2000, 0xEAFF_FFFE]);
    let mut result = |change: &dyn Fn(&mut RefInterpreter, &AddressSpace)| {
        change(&mut machine.core, &machine.space);
        machine.state.ctx.r[15] = BASE;
        machine.run(20);
        (machine.r(2), machine.pc())
    };
    assert_eq!(result(&|_, _| ()), (18, 12));
    assert_eq!(result(&|_, space| space.write(VAddr(BASE + 4), 0xE3A0_1007u32)), (18, 12));
    assert_eq!(result(&|core, _| core.invalidate_code(VAddr(BASE + 4), 4)), (12, 12));
    assert_eq!(
        result(&|core, space| {
            space.write(VAddr(BASE + 4), 0xE3A0_1008u32);
            core.clear_code();
        }),
        (13, 12)
    );
    assert_eq!(
        result(&|core, space| {
            space.write(VAddr(BASE + 4), 0xE3A0_1009u32);
            core.switch_process(2, space);
        }),
        (14, 12)
    );
}

#[test]
fn dynarmic_unintended_modification_in_set_c_flag() {
    // cmp pc, #55552; tst r12, r4, ror r4; mov r0, r7, lsr #13; cmp r1, #0x3E80000; adc r4, r5, #35328
    let machine = Machine::arm(&[0xE35F_0CD9, 0xE11C_0474, 0xE1A0_06A7, 0xE351_07FA, 0xE2A5_4C8A])
        .with(&[(1, 0x267E_A626), (4, 0x4ECD_2D0D), (5, 0xCF89_B8C7), (7, 0x015E_2AA5), (12, 0x7754_47C0)])
        .steps(5);
    assert_eq!((machine.r(0), machine.r(4)), (0x0000_0AF1, 0xCF8A_42C8));
    assert_eq!((machine.pc(), machine.cpsr()), (0x14, 0x2000_01D0));
}

#[test]
fn dynarmic_edge_cases_of_media_instructions() {
    // shsax r11, sp, r9
    let machine = Machine::arm(&[0xE63D_BF59]).with(&[(9, 0x1749_8000), (13, 0x2F7F_B1D4)]).steps(1);
    assert_eq!((machine.r(11), machine.cpsr()), (0x57BF_E48E, 0x1D0));
    // uasx r9, r4, r5
    let machine = Machine::arm(&[0xE654_9F35]).with(&[(4, 0x8ED3_8F4C), (5, 0x0000_261D)]).steps(1);
    assert_eq!((machine.r(9), machine.cpsr()), (0xB4F0_8F4C, 0x0003_01D0));
    // smuad r0, r1, r2
    let machine = Machine::arm(&[0xE700_F211]).with(&[(1, 0x8000_8000), (2, 0x8000_8000)]).steps(1);
    assert_eq!((machine.r(0), machine.cpsr()), (0x8000_0000, 0x0800_01D0));
    // smlsldhi r4, r1, r4, r3; usada8 r8, r2, r4, r6
    let mut machine = Machine::arm(&[0x8741_4354, 0xE788_6412]).with(&[
        (1, 0x417A_D918),
        (2, 0x64F8_B70B),
        (3, 0xCCA0_373E),
        (4, 0xBC72_2361),
        (6, 0xCA92_6DE8),
    ]);
    machine.state.ctx.cpsr = 0xB000_0010;
    let machine = machine.steps(2);
    assert_eq!([1, 4, 8].map(|index| machine.r(index)), [0x417A_D918, 0xB685_EC9F, 0xCA92_6F76]);
    assert_eq!(machine.cpsr(), 0xB000_0010);
}

#[test]
fn dynarmic_stepping() {
    const NOP: u32 = 0xE320_F000;
    // blx r0; bx r0
    for (code, link) in [(0xE12F_FF30, BASE + 4), (0xE12F_FF10, 0)] {
        let machine = Machine::arm(&[code, NOP, NOP]).with(&[(0, BASE + 8)]).steps(1);
        assert_eq!((machine.r(14), machine.pc(), machine.cpsr()), (link, 8, 0x1D0));
    }
    // bx r0 to the next instruction, or a nop; more nops; b .
    for first in [0xE12F_FF10, NOP] {
        let mut code = [NOP; 21];
        (code[0], code[20]) = (first, 0xEAFF_FFFE);
        let mut machine = Machine::arm(&code).with(&[(0, BASE + 4)]);
        for i in 1..=5 {
            machine = machine.steps(1);
            assert_eq!(machine.pc(), i * 4);
        }
        assert_eq!(machine.run(20), Halt::SliceEnd);
        assert_eq!((machine.pc(), machine.cpsr()), (80, 0x1D0));
    }
}

#[test]
fn dynarmic_thumb() {
    // lsls r0, r1, #2 and #31; revsh r4, r3
    let machine = Machine::thumb(&[0x0088]).with(&[(0, 1), (1, 2)]).steps(1);
    assert_eq!((machine.r(0), machine.pc(), machine.cpsr()), (8, 2, 0x1F0));
    let machine = Machine::thumb(&[0x07C8]).with(&[(1, u32::MAX)]).steps(1);
    assert_eq!((machine.r(0), machine.cpsr()), (0x8000_0000, 0xA000_01F0));
    let machine = Machine::thumb(&[0xBADC]).with(&[(3, 0x1234_5678)]).steps(1);
    assert_eq!((machine.r(4), machine.cpsr()), (0x7856, 0x1F0));

    // blx +67712, bl +234584, bl -42
    for (code, target, cpsr) in
        [([0xF010, 0xEC3E], 0x10880, 0x1D0), ([0xF039, 0xFA2A], 0x39458, 0x1F0), ([0xF7FF, 0xFFE9], 0xFFFF_FFD6, 0x1F0)]
    {
        let machine = Machine::thumb(&code).steps(2);
        assert_eq!((machine.r(14), machine.pc(), machine.cpsr()), (BASE + 5, target, cpsr));
    }
}

/// The two cases that a wrong elimination of flags broke. Memory has the low byte of its address in each byte.
#[test]
fn dynarmic_thumb_flags() {
    let patterned = |code: &[u16]| {
        let machine = Machine::thumb(code);
        let pattern: Vec<u8> = (0..PAGE_SIZE).map(|at| at as u8).collect();
        machine.space.write_block(VAddr(BASE + PAGE_SIZE), &pattern);
        machine
    };
    // ldr r3, [r3, #28]
    let machine = patterned(&[0x69DB]).with(&[(3, BASE + 0x1678)]).steps(1);
    assert_eq!(machine.r(3), 0x9796_9594);

    // muls r6, r1, r6; cmp r7, r10; adcs r3, r3; str r4, [sp, #708]; add r5, r2
    let machine = patterned(&[0x434E, 0x4557, 0x415B, 0x94B1, 0x4415])
        .with(&[
            (1, 0xDBAA_6333),
            (2, 0xF8A7_BC0E),
            (3, 0x989F_6096),
            (4, 0x19CD_7783),
            (5, 0xE1CF_5B7F),
            (6, 0x9BB1_AA6C),
            (7, 0x6B70_0F5C),
            (10, 0x217D_83DE),
            (13, BASE + 0x14F7),
        ])
        .steps(5);
    assert_eq!([3, 5, 6].map(|index| machine.r(index)), [0x313E_C12D, 0xDA77_178D, 0x4904_B784]);
    assert_eq!((machine.pc(), machine.cpsr()), (10, 0x3000_01F0));
    assert_eq!(machine.space.read::<u32>(VAddr(BASE + 0x14F7 + 708)), 0x19CD_7783);

    // add r2, r5; lsls r5, r3, #25; pop {r2, r5, r6}; movs r6, #102; strb r1, [r6, #17], which goes nowhere here
    let machine = patterned(&[0x442A, 0x065D, 0xBC64, 0x2666, 0x7471])
        .with(&[(2, 0xA423_25B8), (3, 0x0DA0_CDB6), (5, 0x31D6_8AE1), (13, BASE + 0x16AD)])
        .steps(5);
    assert_eq!([2, 5, 6, 13].map(|index| machine.r(index)), [0xB0AF_AEAD, 0xB4B3_B2B1, 0x66, BASE + 0x16B9]);
    assert_eq!((machine.pc(), machine.cpsr()), (10, 0x2000_01F0));
}
