// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: blocks that run, next to the reference interpreter and to numbers worked out by hand.

use super::*;
use crate::jit_ir::{FpBinary, FpType, FpUnary};
use crate::jit_runtime::{JitRuntime, Translated};
use crate::ref_decode::decode_arm;
use crate::ref_exec::execute;
use crate::{CpuEnv, ExclusiveMonitor, RunContext};
use cal3ds_api::regions::*;
use cal3ds_api::{CpuState, Halt, PAddr, SvcExit};
use cal3ds_mem::AddressSpace;

const CODE: u32 = HEAP_VADDR;
const CODE_BYTES: u32 = 0x10_0000;
const DATA: u32 = CODE + CODE_BYTES;
const NOWHERE: u32 = 0x0400_0000;
const USER: u32 = 0x10;

#[derive(Default)]
struct Env {
    left: u64,
    ran: u64,
    calls: Vec<(u32, u32, u64)>,
}
impl CpuEnv for Env {
    /// Another thread comes back from it.
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        self.calls.push((number, state.ctx.r[15], self.ran));
        state.ctx.r[..15].iter_mut().for_each(|r| *r = !*r);
        state.ctx.fpr[..32].iter_mut().for_each(|s| *s = !*s);
        state.ctx.cpsr ^= 0xF000_0000;
        SvcExit::Continue
    }
    fn ticks_left(&self) -> u64 {
        self.left
    }
    fn add_ticks(&mut self, ticks: u64) {
        self.left = self.left.saturating_sub(ticks);
        self.ran += ticks;
    }
}

/// Numbers that look like chance and are the same each time.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        ((self.0 ^ self.0 >> 22) >> 24) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
    fn of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len() as u32) as usize]
    }
    /// The edges come often.
    fn word(&mut self) -> u32 {
        const EDGES: [u32; 20] = [
            0,
            1,
            2,
            31,
            32,
            33,
            63,
            64,
            0xFF,
            0x100,
            0x7FFF,
            0x8000,
            0xFFFF,
            0x7FFF_FFFF,
            0x8000_0000,
            0x8000_0001,
            0xFFFF_FFFF,
            0x8000_7FFF,
            0x7FFF_8000,
            0x80FF_7F01,
        ];
        if self.below(2) == 0 { self.of(&EDGES) } else { self.next() }
    }
    fn single(&mut self) -> u32 {
        #[rustfmt::skip]
        const EDGES: [u32; 20] = [
            0, 0x8000_0000, 1, 0x8000_0001, 0x007F_FFFF, 0x0080_0000, 0x3F80_0000, 0xBF80_0000, 0x4F00_0000, 0xCF00_0000,
            0x4F80_0000, 0x7F7F_FFFF, 0x7F80_0000, 0xFF80_0000, 0x7FC0_0000, 0x7F80_0001, 0xFFC1_2345, 0x3F00_0000,
            0x4020_0000, 0x3380_0000,
        ];
        match self.below(3) {
            0 => self.of(&EDGES),
            // Of a size that sums and whole numbers are interesting for
            1 => self.next() & 0x80FF_FFFF | (0x70 + self.below(0x30)) << 23,
            _ => self.next(),
        }
    }
    fn double(&mut self) -> u64 {
        #[rustfmt::skip]
        const EDGES: [u64; 16] = [
            0, 1 << 63, 1, 0x000F_FFFF_FFFF_FFFF, 0x0010_0000_0000_0000, 0x3FF0_0000_0000_0000, 0xBFF8_0000_0000_0000,
            0x41DF_FFFF_FFC0_0000, 0xC1E0_0000_0000_0000, 0x41EF_FFFF_FFE0_0000, 0x7FEF_FFFF_FFFF_FFFF,
            0x7FF0_0000_0000_0000, 0xFFF0_0000_0000_0000, 0x7FF8_0000_0000_0000, 0x7FF0_0000_0000_0001,
            0x3690_0000_0000_0000,
        ];
        let any = (self.next() as u64) << 32 | self.next() as u64;
        match self.below(3) {
            0 => self.of(&EDGES),
            1 => any & 0x800F_FFFF_FFFF_FFFF | (0x3F0 + self.below(0x40) as u64) << 52,
            _ => any,
        }
    }
}

/// What the registers of a test hold.
#[derive(Clone, Copy, PartialEq)]
enum Content {
    Any,
    /// Addresses in r1 and r2.
    Addresses,
    /// Floating point numbers that are no NaN and not denormal: the interpreter does with those what the console's C++
    /// interpreter does, and not what the processor and the host do. `nearest`: it negates products before it rounds.
    Numbers {
        nearest: bool,
    },
}

struct Machine {
    memory: std::sync::Arc<GuestMemory>,
    space: AddressSpace,
    monitor: ExclusiveMonitor,
    env: Env,
    runtime: JitRuntime,
    state: CpuState,
    next: u32,
    random: Random,
    fastmem: bool,
    translated: u32,
}

impl Machine {
    fn new() -> Self {
        let memory = GuestMemory::new(true).unwrap();
        let space = memory.space(&PageTable::new());
        space.map(VAddr(CODE), CODE_BYTES + 0x10_0000, PAddr(FCRAM_PADDR));
        assert!(space.host_view().is_some());
        Self {
            memory,
            space,
            monitor: ExclusiveMonitor::new(1),
            env: Env::default(),
            runtime: JitRuntime::new(16 << 20).expect("this host runs it"),
            state: CpuState::default(),
            next: CODE,
            random: Random(1),
            fastmem: true,
            translated: 0,
        }
    }

    /// An address for a program of its own.
    fn place(&mut self) -> u32 {
        if self.next >= CODE + CODE_BYTES {
            self.runtime.clear();
            self.next = CODE;
        }
        self.next += 0x40;
        self.next - 0x40
    }

    fn run(&mut self, ticks: u64, mut code: impl FnMut(Location) -> (IrBlock, Vec<Place>)) -> Halt {
        self.env.left = ticks;
        let (fastmem, translated) = (self.fastmem, &mut self.translated);
        let mut translate = |cx: &TranslateContext<'_>, location: Location| {
            *translated += 1;
            let (program, places) = code(location);
            let cx = TranslateContext { fastmem: fastmem && cx.fastmem, ..*cx };
            Translated::Ir(emit_placed(&cx, &program, &places))
        };
        let mut cx = RunContext { core: 0, space: &self.space, monitor: &self.monitor, env: &mut self.env };
        self.runtime.run(&mut self.state, &mut cx, &mut translate)
    }

    /// One block at the PC, which costs one tick and goes on behind itself.
    fn block(&mut self, steps: &Steps, places: &[Place]) {
        let pc = self.state.ctx.r[15];
        let halt = self.run(1, |location| {
            assert_eq!(location.pc().0, pc);
            (block_of(location, steps), places.to_vec())
        });
        assert_eq!(halt, Halt::SliceEnd);
    }

    fn any_state(&mut self, content: Content) -> CpuState {
        let random = &mut self.random;
        let mut state = CpuState::default();
        state.ctx.r = std::array::from_fn(|_| random.word());
        if content == Content::Addresses {
            state.ctx.r[1] = DATA + random.below(56);
            state.ctx.r[2] = DATA + 0x100 + random.below(56);
        }
        state.ctx.cpsr = random.next() & 0xF80F_0000 | USER;
        state.ctx.fpscr = random.next() & 0xF000_009F | random.below(4) << 22 | random.below(4) << 24;
        if let Content::Numbers { nearest } = content {
            if nearest {
                state.ctx.fpscr &= !(3 << 22);
            }
            let special = |random: &mut Random, number: u32, zero_below: u32| match random.below(12) {
                0 => number & 0x8000_0000,
                1 => number & 0x8000_0000 | 0x7F80_0000 | if zero_below == 64 { 0x7FF0_0000 } else { 0 },
                _ => number,
            };
            state.ctx.fpr = std::array::from_fn(|_| {
                let number = random.next() & 0x80FF_FFFF | (0x60 + random.below(0x40)) << 23;
                special(random, number, 32)
            });
            for d in 5..10 {
                let high = random.next() & 0x800F_FFFF | (0x3E0 + random.below(0x40)) << 20;
                let high = special(random, high, 64);
                let special = high << 1 == 0 || high << 1 == 0xFFE0_0000;
                (state.ctx.fpr[2 * d], state.ctx.fpr[2 * d + 1]) = (if special { 0 } else { random.next() }, high);
            }
        } else if random.below(2) == 0 {
            // Singles in S0 to S9 and in the last ones, doubles in D5 to D9
            state.ctx.fpr = std::array::from_fn(|_| random.single());
            for d in 5..10 {
                let value = random.double();
                (state.ctx.fpr[2 * d], state.ctx.fpr[2 * d + 1]) = (value as u32, (value >> 32) as u32);
            }
        } else {
            for d in 0..16 {
                let value = random.double();
                (state.ctx.fpr[2 * d], state.ctx.fpr[2 * d + 1]) = (value as u32, (value >> 32) as u32);
            }
        }
        (state.tls, state.uprw) = (random.next(), random.next());
        state
    }

    fn window(&self) -> Vec<u32> {
        (0..0x80).map(|n| self.space.read(VAddr(DATA + n * 4))).collect()
    }
    fn fill_window(&mut self) {
        for n in 0..0x80 {
            let value = self.random.next();
            self.space.write(VAddr(DATA + n * 4), value);
        }
    }

    /// The program does what `model` does, with its values in many places.
    fn compare(
        &mut self,
        name: &str,
        steps: &Steps,
        content: Content,
        mut model: impl FnMut(&mut CpuState, &mut Self),
    ) {
        for allocation in 0..10 {
            let places =
                if allocation == 0 { in_guest_registers(&steps.0) } else { anywhere(&steps.0, &mut self.random) };
            let pc = self.place();
            for _ in 0..40 {
                if content == Content::Addresses {
                    self.fill_window();
                }
                let before = self.window();
                let mut start = self.any_state(content);
                start.ctx.r[15] = pc;
                self.state = start;
                self.block(steps, &places);
                let after = self.window();
                for (n, word) in before.iter().enumerate() {
                    self.space.write(VAddr(DATA + n as u32 * 4), *word);
                }
                let mut want = start;
                want.ctx.r[15] += 4;
                model(&mut want, self);
                let inputs = format!("{name}, allocation {allocation} {places:?}\nfrom {start:08x?}");
                assert_eq!(self.state, want, "\n{inputs}");
                assert_eq!(after, self.window(), "memory after {inputs}");
            }
        }
    }
    /// The same with the reference interpreter for a model.
    fn compare_with(&mut self, name: &str, word: u32, content: Content, steps: &Steps) {
        let op = decode_arm(word);
        self.compare(&format!("{name} {word:08x}"), steps, content, |state, machine| {
            state.ctx.r[15] -= 4;
            let mut env = Env::default();
            let mut cx = RunContext { core: 0, space: &machine.space, monitor: &machine.monitor, env: &mut env };
            assert_eq!(execute(&op, state, &mut cx), None, "{word:08x}");
        });
    }
}

fn block_of(location: Location, steps: &Steps) -> IrBlock {
    let next = location.advance_pc(4);
    // An address that the program sets itself is where it goes on
    let writes_pc = steps.0.iter().any(|Inst { op, args }| {
        matches!(op, IrOp::BxWritePc { .. }) || *op == IrOp::SetReg && args[0] == Some(Operand::Reg(15))
    });
    let insts = steps.0.iter().map(|Inst { op, args }| match op {
        IrOp::BxWritePc { .. } => Inst { op: IrOp::BxWritePc { end: next }, args: *args },
        _ => Inst { op: *op, args: *args },
    });
    IrBlock {
        location,
        condition: None,
        insts: insts.collect(),
        terminal: if writes_pc { Terminal::Dynamic } else { Terminal::Next(next) },
        ticks: 1,
        guest: vec![(location.pc(), 4)],
    }
}

/// Each value in a place of its own.
fn anywhere(steps: &[Inst], random: &mut Random) -> Vec<Place> {
    let mut free: Vec<Place> =
        (0..6).map(Place::X).chain((3..8).map(Place::V)).chain((0..12).map(Place::Spill)).collect();
    steps
        .iter()
        .map(|_| {
            if free.is_empty() {
                return Place::Spill(63 - random.below(40) as u16);
            }
            let at = random.below(free.len() as u32) as usize;
            free.swap_remove(at)
        })
        .collect()
}

/// Values that are read from the guest's registers stay there, and those that go there are made there, where nobody
/// needs what was there.
fn in_guest_registers(steps: &[Inst]) -> Vec<Place> {
    let uses = |value: usize, step: &Inst| step.args.contains(&Some(Operand::Value(ValueId(value as u32))));
    let mut places: Vec<_> =
        (0..steps.len()).map(|n| if n < 6 { Place::X(n as u8) } else { Place::Spill(n as u16) }).collect();
    let fp = |double: bool, n: u8| (!double && n < 24).then(|| Place::V(abi::guest_fpr(n)));
    for (at, Inst { op, args }) in steps.iter().enumerate() {
        match (op, args[0], args[1]) {
            (IrOp::GetReg, Some(Operand::Reg(r)), _) if r < 15 => {
                places[at] = Place::X(abi::GUEST_GPR[r as usize]);
            }
            (IrOp::GetFp { double }, Some(Operand::Fp(n)), _) => {
                places[at] = fp(*double, n).unwrap_or(places[at]);
            }
            (IrOp::SetReg | IrOp::SetFp { .. }, Some(to), Some(Operand::Value(value))) => {
                let made = value.0 as usize;
                let still_read = |(n, Inst { op, args }): (usize, &Inst)| {
                    let reads = matches!(op, IrOp::GetReg | IrOp::GetFp { .. }) && args[0] == Some(to);
                    reads && steps.iter().enumerate().any(|(user, step)| user > made && uses(n, step))
                };
                let is_read = matches!(steps[made].op, IrOp::GetReg | IrOp::GetFp { .. });
                if is_read || steps.iter().enumerate().any(still_read) {
                    continue;
                }
                let place = match (op, to) {
                    (_, Operand::Reg(r)) if r < 15 => Some(Place::X(abi::GUEST_GPR[r as usize])),
                    (IrOp::SetFp { double }, Operand::Fp(n)) => fp(*double, n),
                    _ => None,
                };
                places[made] = place.unwrap_or(places[made]);
            }
            _ => {}
        }
    }
    places
}

type Make = fn(&mut Steps);

const ADD: IrOp = IrOp::Add { carry: false, flags: false };
const SUB: IrOp = IrOp::Sub { carry: false, flags: false };
fn shift(kind: ShiftKind, carry_out: bool) -> IrOp {
    IrOp::Shift { kind, carry_out }
}
fn mul(long: bool, signed: bool) -> IrOp {
    IrOp::Mul { long, signed }
}
fn fp2(op: FpBinary, double: bool) -> IrOp {
    IrOp::FpBinary { op, double }
}
fn fp1(op: FpUnary, double: bool) -> IrOp {
    IrOp::FpUnary { op, double }
}
fn convert(from: FpType, to: FpType, toward_zero: bool) -> IrOp {
    IrOp::FpConvert { from, to, toward_zero }
}
fn load(log2: u8) -> IrOp {
    IrOp::Load { log2, exclusive: false }
}
fn store(log2: u8) -> IrOp {
    IrOp::Store { log2, exclusive: false }
}

impl Steps {
    /// `op` of r1 and r2 into r0
    fn two(&mut self, op: IrOp) -> Operand {
        let (a, b) = (self.r(1), self.r(2));
        let result = self.op(op, &[a, b]);
        self.set(0, result);
        result
    }
    /// `op` of r1 and a number into r0
    fn one(&mut self, op: IrOp, number: u32) -> Operand {
        let a = self.r(1);
        let result = self.op(op, &[a, imm(number as u64)]);
        self.set(0, result);
        result
    }
    fn nz(&mut self, value: Operand) {
        self.op(IrOp::SetNz, &[value]);
    }
    /// r0 and r3 of a long value
    fn long(&mut self, value: Operand) {
        let (low, high) = (self.op(IrOp::LowWord, &[value]), self.op(IrOp::HighWord, &[value]));
        self.set(0, low);
        self.set(3, high);
    }
    fn fp_two(&mut self, op: IrOp, double: bool, [d, n, m]: [u8; 3]) {
        let (a, b) = (self.fp(double, n), self.fp(double, m));
        let result = self.op(op, &[a, b]);
        self.set_fp(double, d, result);
    }
    fn fp_one(&mut self, op: IrOp, from: bool, to: bool, [d, m]: [u8; 2]) {
        let a = self.fp(from, m);
        let result = self.op(op, &[a]);
        self.set_fp(to, d, result);
    }
    /// The product of halves of r1 and r2
    fn half_product(&mut self, high_a: bool, high_b: bool) -> Operand {
        let (a, b) = (self.r(1), self.r(2));
        let mut half = |value, high| {
            let value = if high { self.op(shift(ShiftKind::Asr, false), &[value, imm(16)]) } else { value };
            self.op(IrOp::ExtendHalf { signed: true }, &[value])
        };
        let (a, b) = (half(a, high_a), half(b, high_b));
        self.op(mul(false, true), &[a, b])
    }
}

use FpBinary as B;
use FpType::*;
use FpUnary as U;
use ShiftKind::*;

/// Instructions as whoever translates them would make them.
#[rustfmt::skip]
const CASES: &[(&str, u32, Make)] = &[
    ("adds r0, r1, r2", 0xE091_0002, |s| { s.two(ADDS); }),
    ("add r0, r1, #0xff000000", 0xE281_04FF, |s| { s.one(ADD, 0xFF00_0000); }),
    ("adds r0, r1, #0xff000000", 0xE291_04FF, |s| { s.one(ADDS, 0xFF00_0000); }),
    ("adds r0, r1, #0x80000000", 0xE291_0102, |s| { s.one(ADDS, 0x8000_0000); }),
    ("adds r0, r1, #0", 0xE291_0000, |s| { s.one(ADDS, 0); }),
    ("subs r0, r1, #0", 0xE251_0000, |s| { s.one(IrOp::Sub { carry: false, flags: true }, 0); }),
    ("subs r0, r1, #0xff000000", 0xE251_04FF, |s| { s.one(IrOp::Sub { carry: false, flags: true }, 0xFF00_0000); }),
    ("cmn r1, #1", 0xE371_0001, |s| { let a = s.r(1); s.op(ADDS, &[a, imm(1)]); }),
    ("rsbs r0, r1, #0", 0xE271_0000, |s| {
        let a = s.r(1);
        let result = s.op(IrOp::Sub { carry: false, flags: true }, &[imm(0), a]);
        s.set(0, result);
    }),
    ("rsb r0, r1, #255", 0xE261_00FF, |s| { let a = s.r(1); let result = s.op(SUB, &[imm(255), a]); s.set(0, result); }),
    ("adcs r0, r1, r2", 0xE0B1_0002, |s| { s.two(IrOp::Add { carry: true, flags: true }); }),
    ("adc r0, r1, r2", 0xE0A1_0002, |s| { s.two(IrOp::Add { carry: true, flags: false }); }),
    ("sbcs r0, r1, r2", 0xE0D1_0002, |s| { s.two(IrOp::Sub { carry: true, flags: true }); }),
    // The guest's C is a value, and its flags are put aside for it
    ("sbc r0, r1, r2", 0xE0C1_0002, |s| {
        let (a, b, c) = (s.r(1), s.r(2), s.op(IrOp::GetC, &[]));
        let result = s.op(IrOp::Sub { carry: true, flags: false }, &[a, b, c]);
        s.set(0, result);
    }),
    ("adcs r0, r1, #1", 0xE2B1_0001, |s| {
        let (a, c) = (s.r(1), s.op(IrOp::GetC, &[]));
        let result = s.op(IrOp::Add { carry: true, flags: true }, &[a, imm(1), c]);
        s.set(0, result);
    }),
    ("sub sp, sp, #8", 0xE24D_D008, |s| { let a = s.r(13); let result = s.op(SUB, &[a, imm(8)]); s.set(13, result); }),
    ("mov sp, r1", 0xE1A0_D001, |s| { let a = s.r(1); s.set(13, a); }),
    ("mov r0, #0x3fc", 0xE3A0_0FFF, |s| s.set(0, imm(0x3FC))),
    ("mvn r0, r1", 0xE1E0_0001, |s| { s.one(IrOp::Xor, !0); }),
    ("ands r0, r1, r2", 0xE011_0002, |s| { let value = s.two(IrOp::And); s.nz(value); }),
    ("and r0, r1, #0xff00", 0xE201_0CFF, |s| { s.one(IrOp::And, 0xFF00); }),
    ("orr r0, r1, #0x3fc", 0xE381_0FFF, |s| { s.one(IrOp::Or, 0x3FC); }),
    ("eor r0, r1, #0x81", 0xE221_0081, |s| { s.one(IrOp::Xor, 0x81); }),
    ("bic r0, r1, #0xff0", 0xE3C1_0EFF, |s| { s.one(IrOp::AndNot, 0xFF0); }),
    ("bic r0, r1, #0x81", 0xE3C1_0081, |s| { s.one(IrOp::AndNot, 0x81); }),
    ("bics r0, r1, r2", 0xE1D1_0002, |s| { let value = s.two(IrOp::AndNot); s.nz(value); }),
    ("teq r1, #0x80000000", 0xE331_0102, |s| {
        let a = s.r(1);
        let value = s.op(IrOp::Xor, &[a, imm(0x8000_0000)]);
        s.nz(value);
        s.op(IrOp::SetC, &[imm(1)]);
    }),
    ("lsls r0, r1, #7", 0xE1B0_0381, |s| { let value = s.one(shift(Lsl, true), 7); s.nz(value); }),
    ("lsls r0, r1, #0", 0xE1B0_0001, |s| { let value = s.one(shift(Lsl, true), 0); s.nz(value); }),
    ("lsrs r0, r1, #1", 0xE1B0_00A1, |s| { let value = s.one(shift(Lsr, true), 1); s.nz(value); }),
    ("lsrs r0, r1, #32", 0xE1B0_0021, |s| { let value = s.one(shift(Lsr, true), 32); s.nz(value); }),
    ("asrs r0, r1, #31", 0xE1B0_0FC1, |s| { let value = s.one(shift(Asr, true), 31); s.nz(value); }),
    ("asrs r0, r1, #32", 0xE1B0_0041, |s| { let value = s.one(shift(Asr, true), 32); s.nz(value); }),
    ("rors r0, r1, #13", 0xE1B0_06E1, |s| { let value = s.one(shift(Ror, true), 13); s.nz(value); }),
    ("rrxs r0, r1", 0xE1B0_0061, |s| { let value = s.one(shift(Rrx, true), 0); s.nz(value); }),
    ("rrx r0, r1", 0xE1A0_0061, |s| { s.one(shift(Rrx, false), 0); }),
    ("lsls r0, r1, r2", 0xE1B0_0211, |s| { let value = s.two(shift(Lsl, true)); s.nz(value); }),
    ("lsrs r0, r1, r2", 0xE1B0_0231, |s| { let value = s.two(shift(Lsr, true)); s.nz(value); }),
    ("asrs r0, r1, r2", 0xE1B0_0251, |s| { let value = s.two(shift(Asr, true)); s.nz(value); }),
    ("rors r0, r1, r2", 0xE1B0_0271, |s| { let value = s.two(shift(Ror, true)); s.nz(value); }),
    ("lsl r0, r1, r2", 0xE1A0_0211, |s| { s.two(shift(Lsl, false)); }),
    ("lsr r0, r1, r2", 0xE1A0_0231, |s| { s.two(shift(Lsr, false)); }),
    ("asr r0, r1, r2", 0xE1A0_0251, |s| { s.two(shift(Asr, false)); }),
    ("ror r0, r1, r2", 0xE1A0_0271, |s| { s.two(shift(Ror, false)); }),
    ("mul r0, r1, r2", 0xE000_0291, |s| { s.two(mul(false, false)); }),
    ("umull r0, r3, r1, r2", 0xE083_0291, |s| { let (a, b) = (s.r(1), s.r(2)); let v = s.op(IrOp::MulLong { signed: false }, &[a, b]); s.long(v); }),
    ("smull r0, r3, r1, r2", 0xE0C3_0291, |s| { let (a, b) = (s.r(1), s.r(2)); let v = s.op(IrOp::MulLong { signed: true }, &[a, b]); s.long(v); }),
    ("smlal r0, r3, r1, r2", 0xE0E3_0291, |s| {
        let (a, b, low, high) = (s.r(1), s.r(2), s.r(0), s.r(3));
        let product = s.op(IrOp::MulLong { signed: true }, &[a, b]);
        let sum = s.op(IrOp::Pack, &[low, high]);
        let sum = s.op(IrOp::AddLong, &[sum, product]);
        s.long(sum);
    }),
    ("umaal r0, r3, r1, r2", 0xE043_0291, |s| {
        let (a, b, low, high) = (s.r(1), s.r(2), s.r(0), s.r(3));
        let product = s.op(IrOp::MulLong { signed: false }, &[a, b]);
        let low = s.op(IrOp::Widen { signed: false }, &[low]);
        let high = s.op(IrOp::Widen { signed: false }, &[high]);
        let sum = s.op(IrOp::AddLong, &[product, low]);
        let sum = s.op(IrOp::AddLong, &[sum, high]);
        s.long(sum);
    }),
    ("smmulr r0, r1, r2", 0xE750_F231, |s| {
        let (a, b) = (s.r(1), s.r(2));
        let product = s.op(IrOp::MulLong { signed: true }, &[a, b]);
        let high = s.op(IrOp::HighWord, &[product]);
        let round = s.op(IrOp::Bit, &[product, imm(31)]);
        let result = s.op(IrOp::Add { carry: true, flags: false }, &[high, imm(0), round]);
        s.set(0, result);
    }),
    ("smlatb r0, r1, r2, r3", 0xE100_32A1, |s| {
        let product = s.half_product(true, false);
        let c = s.r(3);
        let q = s.op(IrOp::Overflow { subtract: false }, &[product, c]);
        s.op(IrOp::SetQ, &[q]);
        let result = s.op(ADD, &[product, c]);
        s.set(0, result);
    }),
    ("smlawt r0, r1, r2, r3", 0xE120_32C1, |s| {
        let (a, b, c) = (s.r(1), s.r(2), s.r(3));
        let a = s.op(IrOp::Widen { signed: true }, &[a]);
        let b = s.op(shift(Asr, false), &[b, imm(16)]);
        let low = s.op(IrOp::LowWord, &[a]);
        let product = s.op(IrOp::MulLong { signed: true }, &[low, b]);
        let product = s.op(IrOp::ShiftLong { kind: Lsr }, &[product, imm(16)]);
        let product = s.op(IrOp::LowWord, &[product]);
        let q = s.op(IrOp::Overflow { subtract: false }, &[product, c]);
        s.op(IrOp::SetQ, &[q]);
        let result = s.op(ADD, &[product, c]);
        s.set(0, result);
    }),
    ("sxtb r0, r1", 0xE6AF_0071, |s| { s.one(IrOp::ExtendByte { signed: true }, 0); }),
    ("uxtb r0, r1", 0xE6EF_0071, |s| { s.one(IrOp::ExtendByte { signed: false }, 0); }),
    ("sxth r0, r1", 0xE6BF_0071, |s| { s.one(IrOp::ExtendHalf { signed: true }, 0); }),
    ("uxth r0, r1", 0xE6FF_0071, |s| { s.one(IrOp::ExtendHalf { signed: false }, 0); }),
    ("rev r0, r1", 0xE6BF_0F31, |s| { s.one(IrOp::ByteReverse, 0); }),
    ("rev16 r0, r1", 0xE6BF_0FB1, |s| { s.one(IrOp::HalfReverse, 0); }),
    ("revsh r0, r1", 0xE6FF_0FB1, |s| {
        let a = s.r(1);
        let a = s.op(IrOp::HalfReverse, &[a]);
        let result = s.op(IrOp::ExtendHalf { signed: true }, &[a]);
        s.set(0, result);
    }),
    ("clz r0, r1", 0xE16F_0F11, |s| { s.one(IrOp::CountLeadingZeros, 0); }),
    ("ssat r0, #1, r1", 0xE6A0_0011, |s| { s.one(IrOp::SaturateNoted { signed: true }, 1); }),
    ("ssat r0, #9, r1", 0xE6A8_0011, |s| { s.one(IrOp::SaturateNoted { signed: true }, 9); }),
    ("ssat r0, #16, r1", 0xE6AF_0011, |s| { s.one(IrOp::SaturateNoted { signed: true }, 16); }),
    ("ssat r0, #32, r1", 0xE6BF_0011, |s| { s.one(IrOp::SaturateNoted { signed: true }, 32); }),
    ("usat r0, #0, r1", 0xE6E0_0011, |s| { s.one(IrOp::SaturateNoted { signed: false }, 0); }),
    ("usat r0, #8, r1", 0xE6E8_0011, |s| { s.one(IrOp::SaturateNoted { signed: false }, 8); }),
    ("usat r0, #31, r1", 0xE6FF_0011, |s| { s.one(IrOp::SaturateNoted { signed: false }, 31); }),
    ("qadd r0, r1, r2", 0xE102_0051, |s| { s.two(IrOp::SaturatedAdd { subtract: false }); }),
    ("qsub r0, r1, r2", 0xE122_0051, |s| { s.two(IrOp::SaturatedAdd { subtract: true }); }),
    ("usad8 r0, r1, r2", 0xE780_F211, |s| { s.two(IrOp::AbsoluteDifferences); }),
    ("sel r0, r1, r2", 0xE681_0FB2, |s| {
        let (a, b, ge) = (s.r(1), s.r(2), s.op(IrOp::GetGe, &[]));
        let result = s.op(IrOp::Select, &[ge, a, b]);
        s.set(0, result);
    }),
    ("addeq r0, r1, r2", 0x0081_0002, |s| {
        s.op(IrOp::CondBegin { cond: 0 }, &[]);
        s.two(ADD);
        s.op(IrOp::CondEnd, &[]);
    }),
    ("addshi r0, r1, r2", 0x8091_0002, |s| {
        s.op(IrOp::CondBegin { cond: 8 }, &[]);
        s.two(ADDS);
        s.op(IrOp::CondEnd, &[]);
    }),
    ("mrs r0, cpsr", 0xE10F_0000, |s| { let value = s.op(IrOp::GetCpsr, &[]); s.set(0, value); }),
    ("msr cpsr_f, r1", 0xE128_F001, |s| { let a = s.r(1); s.op(IrOp::SetNzcvq, &[a]); }),
    ("msr cpsr_s, r1", 0xE124_F001, |s| { let a = s.r(1); s.op(IrOp::SetGeFromCpsr, &[a]); }),
    ("bx r1", 0xE12F_FF11, |s| { let a = s.r(1); s.op(IrOp::BxWritePc { end: HERE }, &[a]); }),
    ("bx r1", 0xE12F_FF11, |s| {
        // The same where the modes are written: the short way is not taken
        let (a, fpscr) = (s.r(1), s.op(IrOp::GetFpscr, &[]));
        s.op(IrOp::SetFpscr, &[fpscr]);
        s.op(IrOp::BxWritePc { end: HERE }, &[a]);
    }),
    ("mrc p15, 0, r0, c13, c0, 3", 0xEE1D_0F70, |s| { let v = s.op(IrOp::CoprocessorRead, &[imm(3)]); s.set(0, v); }),
    ("mrc p15, 0, r0, c13, c0, 2", 0xEE1D_0F50, |s| { let v = s.op(IrOp::CoprocessorRead, &[imm(2)]); s.set(0, v); }),
    ("mcr p15, 0, r1, c13, c0, 2", 0xEE0D_1F50, |s| { let v = s.r(1); s.op(IrOp::CoprocessorWrite, &[imm(2), v]); }),
    ("mcr p15, 0, r1, c7, c10, 5", 0xEE07_1FBA, |s| {
        s.op(IrOp::DataMemoryBarrier, &[]);
        s.op(IrOp::DataSynchronizationBarrier, &[]);
    }),

    ("vadd.f32 s0, s1, s2", 0xEE30_0A81, |s| s.fp_two(fp2(B::Add, false), false, [0, 1, 2])),
    ("vsub.f32 s1, s1, s2", 0xEE70_0AC1, |s| s.fp_two(fp2(B::Sub, false), false, [1, 1, 2])),
    ("vmul.f32 s17, s25, s26", 0xEE6C_8A8D, |s| s.fp_two(fp2(B::Mul, false), false, [17, 25, 26])),
    ("vnmul.f32 s0, s1, s2", 0xEE20_0AC1, |s| s.fp_two(fp2(B::NegMul, false), false, [0, 1, 2])),
    ("vdiv.f32 s28, s1, s2", 0xEE80_EA81, |s| s.fp_two(fp2(B::Div, false), false, [28, 1, 2])),
    ("vadd.f64 d0, d5, d6", 0xEE35_0B06, |s| s.fp_two(fp2(B::Add, true), true, [0, 5, 6])),
    ("vsub.f64 d12, d5, d9", 0xEE35_CB49, |s| s.fp_two(fp2(B::Sub, true), true, [12, 5, 9])),
    ("vmul.f64 d5, d5, d6", 0xEE25_5B06, |s| s.fp_two(fp2(B::Mul, true), true, [5, 5, 6])),
    ("vdiv.f64 d11, d5, d6", 0xEE85_BB06, |s| s.fp_two(fp2(B::Div, true), true, [11, 5, 6])),
    ("vsqrt.f32 s0, s1", 0xEEB1_0AE0, |s| s.fp_one(fp1(U::Sqrt, false), false, false, [0, 1])),
    ("vsqrt.f64 d0, d5", 0xEEB1_0BC5, |s| s.fp_one(fp1(U::Sqrt, true), true, true, [0, 5])),
    ("vabs.f32 s0, s1", 0xEEB0_0AE0, |s| s.fp_one(fp1(U::Abs, false), false, false, [0, 1])),
    ("vneg.f64 d0, d5", 0xEEB1_0B45, |s| s.fp_one(fp1(U::Neg, true), true, true, [0, 5])),
    ("vmov.f32 s0, s25", 0xEEB0_0A6C, |s| s.fp_one(fp1(U::Move, false), false, false, [0, 25])),
    ("vmov.f64 d14, d5", 0xEEB0_EB45, |s| s.fp_one(fp1(U::Move, true), true, true, [14, 5])),
    ("vcvt.f64.f32 d0, s1", 0xEEB7_0AE0, |s| s.fp_one(convert(F32, F64, false), false, true, [0, 1])),
    ("vcvt.f32.f64 s0, d5", 0xEEB7_0BC5, |s| s.fp_one(convert(F64, F32, false), true, false, [0, 5])),
    ("vcvt.s32.f32 s0, s1", 0xEEBD_0AE0, |s| s.fp_one(convert(F32, I32, true), false, false, [0, 1])),
    ("vcvt.u32.f32 s0, s1", 0xEEBC_0AE0, |s| s.fp_one(convert(F32, U32, true), false, false, [0, 1])),
    ("vcvtr.s32.f32 s0, s1", 0xEEBD_0A60, |s| s.fp_one(convert(F32, I32, false), false, false, [0, 1])),
    ("vcvtr.u32.f32 s0, s1", 0xEEBC_0A60, |s| s.fp_one(convert(F32, U32, false), false, false, [0, 1])),
    ("vcvt.s32.f64 s0, d5", 0xEEBD_0BC5, |s| s.fp_one(convert(F64, I32, true), true, false, [0, 5])),
    ("vcvtr.s32.f64 s0, d5", 0xEEBD_0B45, |s| s.fp_one(convert(F64, I32, false), true, false, [0, 5])),
    ("vcvtr.u32.f64 s0, d5", 0xEEBC_0B45, |s| s.fp_one(convert(F64, U32, false), true, false, [0, 5])),
    ("vcvt.f32.s32 s0, s1", 0xEEB8_0AE0, |s| s.fp_one(convert(I32, F32, false), false, false, [0, 1])),
    ("vcvt.f32.u32 s0, s1", 0xEEB8_0A60, |s| s.fp_one(convert(U32, F32, false), false, false, [0, 1])),
    ("vcvt.f64.s32 d0, s1", 0xEEB8_0BE0, |s| s.fp_one(convert(I32, F64, false), false, true, [0, 1])),
    ("vcvt.f64.u32 d13, s1", 0xEEB8_DB60, |s| s.fp_one(convert(U32, F64, false), false, true, [13, 1])),
    ("vcmp.f32 s1, s2", 0xEEF4_0A41, |s| {
        let (a, b) = (s.fp(false, 1), s.fp(false, 2));
        s.op(IrOp::FpCompare { double: false, signal: false }, &[a, b]);
    }),
    ("vcmpe.f64 d5, d6", 0xEEB4_5BC6, |s| {
        let (a, b) = (s.fp(true, 5), s.fp(true, 6));
        s.op(IrOp::FpCompare { double: true, signal: true }, &[a, b]);
    }),
    ("vcmpe.f32 s1, #0", 0xEEF5_0AC0, |s| {
        let a = s.fp(false, 1);
        s.op(IrOp::FpCompare { double: false, signal: true }, &[a, imm(0)]);
    }),
    ("vmrs r0, fpscr", 0xEEF1_0A10, |s| { let value = s.op(IrOp::GetFpscr, &[]); s.set(0, value); }),
    ("vmrs apsr_nzcv, fpscr", 0xEEF1_FA10, |s| { let v = s.op(IrOp::GetFpscrNzcv, &[]); s.op(IrOp::SetNzcv, &[v]); }),
    ("vmov r0, r3, d5", 0xEC53_0B15, |s| { let v = s.fp(true, 5); s.long(v); }),
    ("vmov d13, r1, r2", 0xEC42_1B1D, |s| {
        let (a, b) = (s.r(1), s.r(2));
        let value = s.op(IrOp::Pack, &[a, b]);
        s.set_fp(true, 13, value);
    }),
    ("vmov d1, r1, r2", 0xEC42_1B11, |s| {
        let (a, b) = (s.r(1), s.r(2));
        let value = s.op(IrOp::Pack, &[a, b]);
        s.set_fp(true, 1, value);
    }),
    ("vmov s0, r1", 0xEE00_1A10, |s| { let a = s.r(1); s.set_fp(false, 0, a); }),
];

#[rustfmt::skip]
const MEMORY: &[(&str, u32, Make)] = &[
    ("ldr r0, [r1]", 0xE591_0000, |s| { let a = s.r(1); let v = s.op(load(2), &[a]); s.set(0, v); }),
    ("ldrb r0, [r1]", 0xE5D1_0000, |s| { let a = s.r(1); let v = s.op(load(0), &[a]); s.set(0, v); }),
    ("ldrh r0, [r1]", 0xE1D1_00B0, |s| { let a = s.r(1); let v = s.op(load(1), &[a]); s.set(0, v); }),
    ("ldrsh r1, [r1]", 0xE1D1_10F0, |s| {
        let a = s.r(1);
        let v = s.op(load(1), &[a]);
        let v = s.op(IrOp::ExtendHalf { signed: true }, &[v]);
        s.set(1, v);
    }),
    ("str r3, [r1]", 0xE581_3000, |s| { let (a, v) = (s.r(1), s.r(3)); s.op(store(2), &[a, v]); }),
    ("strh r3, [r1]", 0xE1C1_30B0, |s| { let (a, v) = (s.r(1), s.r(3)); s.op(store(1), &[a, v]); }),
    ("strb r3, [r1]", 0xE5C1_3000, |s| { let (a, v) = (s.r(1), s.r(3)); s.op(store(0), &[a, v]); }),
    ("str r1, [r1]", 0xE581_1000, |s| { let a = s.r(1); s.op(store(2), &[a, a]); }),
    ("swp r0, r3, [r1]", 0xE101_0093, |s| {
        let (a, v) = (s.r(1), s.r(3));
        let old = s.op(load(2), &[a]);
        s.op(store(2), &[a, v]);
        s.set(0, old);
    }),
    ("vldr s0, [r1]", 0xED91_0A00, |s| { let a = s.r(1); let v = s.op(load(2), &[a]); s.set_fp(false, 0, v); }),
    ("vldr d5, [r1]", 0xED91_5B00, |s| { let a = s.r(1); let v = s.op(load(3), &[a]); s.set_fp(true, 5, v); }),
    ("vldr d13, [r1]", 0xED91_DB00, |s| { let a = s.r(1); let v = s.op(load(3), &[a]); s.set_fp(true, 13, v); }),
    ("vstr s1, [r1]", 0xEDC1_0A00, |s| { let (a, v) = (s.r(1), s.fp(false, 1)); s.op(store(2), &[a, v]); }),
    ("vstr d5, [r1]", 0xED81_5B00, |s| { let (a, v) = (s.r(1), s.fp(true, 5)); s.op(store(3), &[a, v]); }),
    ("ldmia r1, {r0, r3}", 0xE891_0009, |s| {
        let a = s.r(1);
        let host = s.op(IrOp::HostAddress, &[a]);
        let first = s.op(IrOp::LoadAt { log2: 2 }, &[host, imm(0)]);
        let second = s.op(IrOp::LoadAt { log2: 2 }, &[host, imm(4)]);
        s.set(0, first);
        s.set(3, second);
    }),
    ("stmdb r2, {r0, r3}", 0xE902_0009, |s| {
        let (a, first, second) = (s.r(2), s.r(0), s.r(3));
        let host = s.op(IrOp::HostAddress, &[a]);
        s.op(IrOp::StoreAt { log2: 2 }, &[host, imm(-8i32 as u32 as u64), first]);
        s.op(IrOp::StoreAt { log2: 2 }, &[host, imm(-4i32 as u32 as u64), second]);
    }),
    ("ldr r0, [r1, #0x3fc]", 0xE591_03FC, |s| {
        let a = s.r(1);
        let host = s.op(IrOp::HostAddress, &[a]);
        let v = s.op(IrOp::LoadAt { log2: 2 }, &[host, imm(0x3FC)]);
        s.set(0, v);
    }),
    ("ldrb r0, [r1, #-0x101]", 0xE551_0101, |s| {
        let a = s.r(1);
        let host = s.op(IrOp::HostAddress, &[a]);
        let v = s.op(IrOp::LoadAt { log2: 0 }, &[host, imm(-0x101i32 as u32 as u64)]);
        s.set(0, v);
    }),
    // Flags that are aside and a status that is in the state stay where they are at a call of the runtime
    ("usat r0, #8, r1", 0xE6E8_0011, |s| {
        let a = s.r(1);
        let v = s.op(IrOp::SaturateNoted { signed: false }, &[a, imm(8)]);
        s.op(load(2), &[a]);
        s.set(0, v);
    }),
];

#[test]
fn as_the_reference_interpreter_does() {
    let mut machine = Machine::new();
    for (name, word, make) in CASES {
        let mut steps = Steps::default();
        make(&mut steps);
        let computes = name.starts_with('v') && !name.starts_with("vm");
        let content = match *name {
            _ if name.starts_with("vnmul") => Content::Numbers { nearest: true },
            _ if computes || name.starts_with("vmul") => Content::Numbers { nearest: false },
            _ => Content::Any,
        };
        machine.compare_with(name, *word, content, &steps);
    }
    assert!(machine.translated as usize >= CASES.len() * 10);
}

#[test]
fn packed_numbers() {
    let mut machine = Machine::new();
    for family in [1u32, 2, 3, 5, 6, 7] {
        for operation in [0, 1, 2, 3, 4, 7] {
            // <family><operation> r0, r1, r2
            let word = 0xE601_0F12 | family << 20 | operation << 5;
            let (signed, saturate, halving) = (family < 4, family & 3 == 2, family & 3 == 3);
            let mut s = Steps::default();
            let exchange = matches!(operation, 1 | 2);
            if exchange && saturate {
                // Several steps for whoever translates it, as in the C++
                let (a, b) = (s.r(1), s.r(2));
                let mut half = |value, high| {
                    let value = if high { s.op(shift(Lsr, false), &[value, imm(16)]) } else { value };
                    s.op(IrOp::ExtendHalf { signed }, &[value])
                };
                let [al, ah, bl, bh] = [half(a, false), half(a, true), half(b, false), half(b, true)];
                let (low, high) = if operation == 1 { (SUB, ADD) } else { (ADD, SUB) };
                let (low, high) = (s.op(low, &[al, bh]), s.op(high, &[ah, bl]));
                // Q stays as it is
                let [low, high] = [low, high].map(|sum| s.op(IrOp::Saturate { signed }, &[sum, imm(16)]));
                let low = s.op(IrOp::ExtendHalf { signed: false }, &[low]);
                let high = s.op(shift(Lsl, false), &[high, imm(16)]);
                let result = s.op(IrOp::Or, &[low, high]);
                s.set(0, result);
                machine.compare_with("packed", word, Content::Any, &s);
                continue;
            }
            if exchange {
                s.two(IrOp::PackedExchange { signed, halving, subtract_low: operation == 1 });
            } else {
                let half = operation == 0 || operation == 3;
                let subtract = operation == 3 || operation == 7;
                let op = IrOp::PackedAdd { half, signed, saturate, halving, subtract };
                if saturate || halving {
                    s.two(op);
                } else {
                    s.two(IrOp::PackedAddGe { half, signed, subtract });
                    // The same without GE
                    let mut plain = Steps::default();
                    plain.two(op);
                    machine.compare("packed", &plain, Content::Any, |state, machine| {
                        let cpsr = state.ctx.cpsr;
                        let mut env = Env::default();
                        let mut cx =
                            RunContext { core: 0, space: &machine.space, monitor: &machine.monitor, env: &mut env };
                        state.ctx.r[15] -= 4;
                        execute(&decode_arm(word), state, &mut cx);
                        state.ctx.cpsr = cpsr;
                    });
                }
            }
            machine.compare_with("packed", word, Content::Any, &s);
        }
    }
}

#[test]
fn memory() {
    for fastmem in [true, false] {
        let mut machine = Machine::new();
        machine.fastmem = fastmem;
        for (name, word, make) in MEMORY {
            let mut steps = Steps::default();
            make(&mut steps);
            machine.compare_with(name, *word, Content::Addresses, &steps);
        }
        // Ordered ones have to be at a multiple of their size
        for log2 in 0..4u8 {
            let aligned = |s: &mut Steps| {
                let a = s.r(1);
                s.op(IrOp::AndNot, &[a, imm(7)])
            };
            let mut steps = Steps::default();
            let a = aligned(&mut steps);
            let v = steps.op(IrOp::LoadOrdered { log2 }, &[a]);
            if log2 == 3 {
                steps.long(v)
            } else {
                steps.set(0, v)
            }
            let mask = u64::MAX >> (64 - (8 << log2));
            machine.compare("ordered load", &steps, Content::Addresses, |c, m| {
                let value = m.space.read::<u64>(VAddr(c.ctx.r[1] & !7)) & mask;
                c.ctx.r[0] = value as u32;
                if log2 == 3 {
                    c.ctx.r[3] = (value >> 32) as u32;
                }
            });
            let mut steps = Steps::default();
            let (a, low, high) = (aligned(&mut steps), steps.r(4), steps.r(5));
            let v = if log2 == 3 { steps.op(IrOp::Pack, &[low, high]) } else { low };
            steps.op(IrOp::StoreOrdered { log2 }, &[a, v]);
            machine.compare("ordered store", &steps, Content::Addresses, |c, m| {
                let at = VAddr(c.ctx.r[1] & !7);
                let value = (c.ctx.r[5] as u64) << 32 | c.ctx.r[4] as u64;
                m.space.write(at, m.space.read::<u64>(at) & !mask | value & mask);
            });
        }
    }
}

/// The host refuses accesses to what is not mapped. The runtime makes them then, and from some time on at once.
#[test]
fn accesses_that_are_refused() {
    let mut machine = Machine::new();
    let mut steps = Steps::default();
    let a = steps.r(1);
    let host = steps.op(IrOp::HostAddress, &[a]);
    let first = steps.op(load(2), &[a]);
    let second = steps.op(IrOp::LoadAt { log2: 3 }, &[host, imm(0x2000)]);
    let third = steps.op(IrOp::LoadOrdered { log2: 1 }, &[a]);
    steps.op(IrOp::StoreAt { log2: 2 }, &[host, imm(-4i32 as u32 as u64), a]);
    steps.op(store(3), &[a, second]);
    let low = steps.op(IrOp::LowWord, &[second]);
    steps.set(0, first);
    steps.set(2, low);
    steps.set(3, third);
    for places in [in_guest_registers(&steps.0), anywhere(&steps.0, &mut Random(5)), anywhere(&steps.0, &mut Random(6))]
    {
        let pc = machine.place();
        let before = machine.translated;
        for _ in 0..40 {
            machine.state = machine.any_state(Content::Any);
            (machine.state.ctx.r[1], machine.state.ctx.r[15]) = (NOWHERE, pc);
            machine.state.ctx.fpscr = 0;
            let mut want = machine.state;
            let read: u32 = machine.space.read(VAddr(NOWHERE));
            (want.ctx.r[0], want.ctx.r[2], want.ctx.r[3]) = (read, read, read & 0xFFFF);
            want.ctx.r[15] += 4;
            machine.block(&steps, &places);
            assert_eq!(machine.state, want);
        }
        assert!((2..=6).contains(&(machine.translated - before)), "translated {}", machine.translated - before);
    }
}

#[test]
fn exclusive_accesses() {
    let mut machine = Machine::new();
    for log2 in 0..4 {
        let size = 1u32 << log2;
        let mut load = Steps::default();
        let a = load.r(1);
        let value = load.op(IrOp::Load { log2, exclusive: true }, &[a]);
        if log2 == 3 {
            load.long(value)
        } else {
            load.set(0, value)
        }
        let mut store = Steps::default();
        let (a, low, high) = (store.r(1), store.r(4), store.r(5));
        let value = if log2 == 3 { store.op(IrOp::Pack, &[low, high]) } else { low };
        let failed = store.op(IrOp::Store { log2, exclusive: true }, &[a, value]);
        store.set(6, failed);
        let mut clear = Steps::default();
        clear.op(IrOp::ClearExclusive, &[]);
        for seed in 0..12 {
            let places = |steps: &Steps| anywhere(&steps.0, &mut Random(seed));
            let [at_load, at_store, at_clear] = [(); 3].map(|_| machine.place());
            let old = 0x1122_3344_5566_7788u64;
            let mask = u64::MAX >> (64 - 8 * size);
            machine.space.write(VAddr(DATA), old);
            machine.state = machine.any_state(Content::Any);
            machine.state.ctx.r[1] = DATA;
            let new = (machine.state.ctx.r[5] as u64) << 32 | machine.state.ctx.r[4] as u64;
            let go = |machine: &mut Machine, pc, steps: &Steps| {
                machine.state.ctx.r[15] = pc;
                machine.block(steps, &places(steps));
            };
            go(&mut machine, at_store, &store);
            assert_eq!((machine.state.ctx.r[6], machine.space.read(VAddr(DATA))), (1, old), "without a load");
            go(&mut machine, at_load, &load);
            assert_eq!(machine.state.ctx.r[0], (old & mask) as u32);
            if log2 == 3 {
                assert_eq!(machine.state.ctx.r[3], (old >> 32) as u32);
            }
            go(&mut machine, at_clear, &clear);
            go(&mut machine, at_store, &store);
            assert_eq!((machine.state.ctx.r[6], machine.space.read(VAddr(DATA))), (1, old), "it was given up");
            go(&mut machine, at_load, &load);
            go(&mut machine, at_store, &store);
            let want = old & !mask | new & mask;
            assert_eq!((machine.state.ctx.r[6], machine.space.read(VAddr(DATA))), (0, want));
            go(&mut machine, at_store, &store);
            assert_eq!(machine.state.ctx.r[6], 1, "once only");
        }
    }
}

/// What no instruction of the ARM11 does by itself, or the interpreter has no word for.
#[test]
fn other_whole_numbers() {
    let mut m = Machine::new();
    let mut check = |name: &str, make: Make, model: fn(&mut CpuState)| {
        let mut steps = Steps::default();
        make(&mut steps);
        m.compare(name, &steps, Content::Any, |state, _| model(state));
    };
    fn long(state: &CpuState) -> u64 {
        (state.ctx.r[2] as u64) << 32 | state.ctx.r[1] as u64
    }
    fn set(state: &mut CpuState, value: u64) {
        (state.ctx.r[0], state.ctx.r[3]) = (value as u32, (value >> 32) as u32);
    }
    fn packed(s: &mut Steps) -> Operand {
        let (a, b) = (s.r(1), s.r(2));
        s.op(IrOp::Pack, &[a, b])
    }
    fn by_register(s: &mut Steps, kind: ShiftKind) {
        let (value, amount) = (packed(s), s.r(4));
        let result = s.op(IrOp::ShiftLong { kind }, &[value, amount]);
        s.long(result);
    }
    fn by(s: &mut Steps, kind: ShiftKind, amount: u64) {
        let value = packed(s);
        let result = s.op(IrOp::ShiftLong { kind }, &[value, imm(amount)]);
        s.long(result);
    }
    check("lsl 64", |s| by_register(s, Lsl), |c| set(c, long(c).checked_shl(c.ctx.r[4] & 0xFF).unwrap_or(0)));
    check("lsr 64", |s| by_register(s, Lsr), |c| set(c, long(c).checked_shr(c.ctx.r[4] & 0xFF).unwrap_or(0)));
    check("asr 64", |s| by_register(s, Asr), |c| set(c, ((long(c) as i64) >> (c.ctx.r[4] & 0xFF).min(63)) as u64));
    check("ror 64", |s| by_register(s, Ror), |c| set(c, long(c).rotate_right(c.ctx.r[4] & 63)));
    check("lsl 64 by 13", |s| by(s, Lsl, 13), |c| set(c, long(c) << 13));
    check("lsl 64 by 0", |s| by(s, Lsl, 0), |c| set(c, long(c)));
    check("lsr 64 by 64", |s| by(s, Lsr, 64), |c| set(c, 0));
    check("asr 64 by 33", |s| by(s, Asr, 33), |c| set(c, (long(c) as i64 >> 33) as u64));
    check("asr 64 by 99", |s| by(s, Asr, 99), |c| set(c, (long(c) as i64 >> 63) as u64));
    check("ror 64 by 7", |s| by(s, Ror, 7), |c| set(c, long(c).rotate_right(7)));
    check(
        "lsl by 40",
        |s| {
            let v = s.one(shift(Lsl, true), 40);
            s.nz(v);
        },
        |c| {
            c.ctx.r[0] = 0;
            c.ctx.cpsr = c.ctx.cpsr & !0xE000_0000 | 0x4000_0000;
        },
    );
    check(
        "ror by 64",
        |s| {
            let v = s.one(shift(Ror, true), 64);
            s.nz(v);
        },
        |c| {
            let v = c.ctx.r[1];
            c.ctx.r[0] = v;
            c.ctx.cpsr = c.ctx.cpsr & !0xE000_0000 | v & 0x8000_0000 | ((v == 0) as u32) << 30 | v >> 31 << 29;
        },
    );
    check(
        "sub 64",
        |s| {
            let (a, b, c) = (packed(s), s.r(4), s.r(5));
            let b = s.op(IrOp::Pack, &[b, c]);
            let result = s.op(IrOp::SubLong, &[a, b]);
            s.long(result);
        },
        |c| set(c, long(c).wrapping_sub((c.ctx.r[5] as u64) << 32 | c.ctx.r[4] as u64)),
    );
    check(
        "rev 64",
        |s| {
            let v = packed(s);
            let v = s.op(IrOp::ByteReverseLong, &[v]);
            s.long(v);
        },
        |c| set(c, long(c).swap_bytes()),
    );
    check(
        "sxtw",
        |s| {
            let v = s.r(1);
            let v = s.op(IrOp::Widen { signed: true }, &[v]);
            s.long(v);
        },
        |c| set(c, c.ctx.r[1] as i32 as u64),
    );
    check(
        "add a long number",
        |s| {
            let v = packed(s);
            let v = s.op(IrOp::AddLong, &[v, imm(0x1_0000_FFFF_8000)]);
            s.long(v);
        },
        |c| set(c, long(c).wrapping_add(0x1_0000_FFFF_8000)),
    );
    check(
        "is zero",
        |s| {
            let v = packed(s);
            let v = s.op(IrOp::IsZero { wide: true }, &[v]);
            s.set(0, v);
        },
        |c| c.ctx.r[0] = (long(c) == 0) as u32,
    );
    check(
        "is zero 32",
        |s| {
            s.one(IrOp::IsZero { wide: false }, 0);
        },
        |c| c.ctx.r[0] = (c.ctx.r[1] == 0) as u32,
    );
    check(
        "bit 40",
        |s| {
            let v = packed(s);
            let v = s.op(IrOp::Bit, &[v, imm(40)]);
            s.set(0, v);
        },
        |c| c.ctx.r[0] = c.ctx.r[2] >> 8 & 1,
    );
    check(
        "overflow",
        |s| {
            s.two(IrOp::Overflow { subtract: true });
        },
        |c| c.ctx.r[0] = (c.ctx.r[1] as i32).overflowing_sub(c.ctx.r[2] as i32).1 as u32,
    );
    check(
        "sdiv",
        |s| {
            s.two(IrOp::Divide { signed: true });
        },
        |c| {
            let (a, b) = (c.ctx.r[1] as i32, c.ctx.r[2] as i32);
            c.ctx.r[0] = if b == 0 { 0 } else { a.wrapping_div(b) as u32 };
        },
    );
    check(
        "udiv",
        |s| {
            s.two(IrOp::Divide { signed: false });
        },
        |c| c.ctx.r[0] = c.ctx.r[1].checked_div(c.ctx.r[2]).unwrap_or(0),
    );
    check(
        "choose",
        |s| {
            s.two(IrOp::Choose { cond: 12, wide: false });
        },
        |c| {
            let flags = c.ctx.cpsr >> 28;
            let greater = flags & 4 == 0 && (flags >> 3 & 1) == (flags & 1);
            c.ctx.r[0] = if greater { c.ctx.r[1] } else { c.ctx.r[2] };
        },
    );
    check(
        "choose 64",
        |s| {
            let (a, b, c) = (packed(s), s.r(4), s.r(5));
            let b = s.op(IrOp::Pack, &[b, c]);
            let v = s.op(IrOp::Choose { cond: 2, wide: true }, &[a, b]);
            s.long(v);
        },
        |c| {
            let other = (c.ctx.r[5] as u64) << 32 | c.ctx.r[4] as u64;
            set(c, if c.ctx.cpsr & 1 << 29 != 0 { long(c) } else { other })
        },
    );
    // Carries that are known, in the middle of the guest's flags
    for (make, carry, subtract) in [
        (
            (|s| {
                let (a, b) = (s.r(1), s.r(2));
                let v = s.op(IrOp::Add { carry: true, flags: false }, &[a, b, imm(1)]);
                s.set(0, v);
            }) as Make,
            1,
            false,
        ),
        (
            |s| {
                let (a, b) = (s.r(1), s.r(2));
                let v = s.op(IrOp::Sub { carry: true, flags: false }, &[a, b, imm(0)]);
                s.set(0, v);
            },
            0,
            true,
        ),
    ] {
        let mut steps = Steps::default();
        make(&mut steps);
        m.compare("known carry", &steps, Content::Any, move |c, _| {
            let b = if subtract { !c.ctx.r[2] } else { c.ctx.r[2] };
            c.ctx.r[0] = c.ctx.r[1].wrapping_add(b).wrapping_add(carry);
        });
    }
}

/// `shsax`, `uasx` and `smuad` at their edges, and sums of differences: from `test_arm_instructions.cpp`.
#[test]
fn packed_numbers_of_the_c_tests() {
    let mut m = Machine::new();
    let mut run = |make: Make, r: &[(usize, u32)]| {
        let mut steps = Steps::default();
        make(&mut steps);
        let pc = m.place();
        m.state = CpuState::default();
        (m.state.ctx.cpsr, m.state.ctx.r[15]) = (0x1D0, pc);
        for (n, value) in r {
            m.state.ctx.r[*n] = *value;
        }
        m.block(&steps, &in_guest_registers(&steps.0));
        (m.state.ctx.r[0], m.state.ctx.cpsr)
    };
    // The registers of the C++ test in the places of `two`
    let halved = run(
        |s| {
            s.two(IrOp::PackedExchange { signed: true, halving: true, subtract_low: false });
        },
        &[(1, 0x4000_9D9D), (2, 0x4000_9D9D)],
    );
    // (0x4000 - 0x9D9D) / 2 and (0x9D9D + 0x4000) / 2
    assert_eq!(halved, (0x5131_EECE, 0x1D0));
    let uasx = run(
        |s| {
            s.two(IrOp::PackedExchange { signed: false, halving: false, subtract_low: true });
        },
        &[(1, 0x8000_8000), (2, 0x5B77_8000)],
    );
    assert_eq!(uasx, (0x0000_2489, 0x1D0 | 0xF << 16));
    // smuad r0, r1, r2: twice the product of the most negative halves
    let smuad = run(
        |s| {
            let low = s.half_product(false, false);
            let high = s.half_product(true, true);
            let q = s.op(IrOp::Overflow { subtract: false }, &[low, high]);
            s.op(IrOp::SetQ, &[q]);
            let sum = s.op(ADD, &[low, high]);
            s.set(0, sum);
        },
        &[(1, 0x8000_8000), (2, 0x8000_8000)],
    );
    assert_eq!(smuad, (0x8000_0000, 0x1D0 | 1 << 27));
    for (a, b, sum) in
        [(0u32, 0u32, 0u32), (0xFFFF_FFFF, 0, 4 * 255), (0, 0xFFFF_FFFF, 4 * 255), (0x0102_0304, 0x0403_0201, 8)]
    {
        assert_eq!(
            run(
                |s| {
                    s.two(IrOp::AbsoluteDifferences);
                },
                &[(1, a), (2, b)]
            )
            .0,
            sum
        );
    }
}

fn half_of(value: u16) -> f64 {
    let (sign, exponent, fraction) = (value >> 15, value >> 10 & 31, (value & 0x3FF) as f64);
    let size = if exponent == 0 {
        fraction / 1024.0 * 2f64.powi(-14)
    } else {
        (1.0 + fraction / 1024.0) * 2f64.powi(exponent as i32 - 15)
    };
    if sign != 0 { -size } else { size }
}

#[test]
fn other_floating_point() {
    let mut m = Machine::new();
    // Values in S1, S2, S4 and D5 to D7; results in S0 or D0
    let mut run = |fpscr: u32, singles: [f32; 3], doubles: [f64; 3], make: &dyn Fn(&mut Steps)| {
        let mut steps = Steps::default();
        make(&mut steps);
        let mut results = Vec::new();
        for seed in 0..6 {
            let pc = m.place();
            m.state = CpuState::default();
            (m.state.ctx.cpsr, m.state.ctx.r[15], m.state.ctx.fpscr) = (USER, pc, fpscr);
            for (s, value) in [1, 2, 4].into_iter().zip(singles) {
                m.state.ctx.fpr[s] = value.to_bits();
            }
            for (d, value) in [5, 6, 7].into_iter().zip(doubles) {
                (m.state.ctx.fpr[2 * d], m.state.ctx.fpr[2 * d + 1]) =
                    (value.to_bits() as u32, (value.to_bits() >> 32) as u32);
            }
            m.block(&steps, &anywhere(&steps.0, &mut Random(seed)));
            let ctx = &m.state.ctx;
            results.push((ctx.fpr[0], (ctx.fpr[1] as u64) << 32 | ctx.fpr[0] as u64, ctx.fpscr & 0x9F));
        }
        assert!(results.iter().all(|result| *result == results[0]), "{results:x?}");
        results[0]
    };
    let single = |result: (u32, u64, u32)| f32::from_bits(result.0);
    let double = |result: (u32, u64, u32)| f64::from_bits(result.1);
    let no = [0.0; 3];

    // In one step: the product is not rounded
    let (a, b) = (1.0f32 + f32::EPSILON, 1.0f32 - f32::EPSILON);
    for subtract in [false, true] {
        let sum = run(0, [-1.0, a, b], [0.0; 3], &|s| {
            let args = [s.fp(false, 1), s.fp(false, 2), s.fp(false, 4)];
            let v = s.op(IrOp::FpMulAdd { double: false, subtract }, &args);
            s.set_fp(false, 0, v);
        });
        assert_eq!(single(sum), (if subtract { -a } else { a }).mul_add(b, -1.0));
        let sum = run(0, [0.0; 3], [0.5, 1.0 / 3.0, 3.0], &|s| {
            let args = [s.fp(true, 5), s.fp(true, 6), s.fp(true, 7)];
            let v = s.op(IrOp::FpMulAdd { double: true, subtract }, &args);
            s.set_fp(true, 0, v);
        });
        assert_eq!(double(sum), (if subtract { -1.0f64 / 3.0 } else { 1.0 / 3.0 }).mul_add(3.0, 0.5));
    }
    for (max, want) in [(true, 7.0), (false, 7.0)] {
        let v = run(0, [f32::NAN, 7.0, 0.0], no.map(f64::from), &|s| {
            let args = [s.fp(false, 1), s.fp(false, 2)];
            let v = s.op(IrOp::FpMinMax { double: false, max }, &args);
            s.set_fp(false, 0, v);
        });
        assert_eq!(single(v), want);
        let v = run(0, no, [-1.0, 2.0, 0.0], &|s| {
            let args = [s.fp(true, 5), s.fp(true, 6)];
            let v = s.op(IrOp::FpMinMax { double: true, max }, &args);
            s.set_fp(true, 0, v);
        });
        assert_eq!(double(v), if max { 2.0 } else { -1.0 });
    }
    use Rounding::*;
    for value in [2.5f32, -2.5, 3.5, 0.3, -0.7, 9.0] {
        for (rounding, want) in [
            (Nearest, value.round_ties_even()),
            (Up, value.ceil()),
            (Down, value.floor()),
            (Zero, value.trunc()),
            (AwayFromZero, value.round()),
            (Current, value.floor()),
        ] {
            // The mode is down
            let v = run(2 << 22, [value, 0.0, 0.0], [value.into(), 0.0, 0.0], &|s| {
                s.fp_one(IrOp::FpRound { double: false, rounding }, false, false, [0, 1])
            });
            assert_eq!(single(v), want, "{value} {rounding:?}");
            assert_eq!(v.2, if rounding == Current && want != value { 0x10 } else { 0 }, "inexact");
            let v = run(2 << 22, no, [value.into(), 0.0, 0.0], &|s| {
                s.fp_one(IrOp::FpRound { double: true, rounding }, true, true, [0, 5])
            });
            assert_eq!(double(v), want.into());
            // To a whole number
            for double in [false, true] {
                let whole = Fixed { signed: true, half: false, fraction: 0 };
                let v = run(2 << 22, [value, 0.0, 0.0], [value.into(), 0.0, 0.0], &|s| {
                    let op = IrOp::FpToFixed { double, fixed: whole, rounding };
                    s.fp_one(op, double, false, [0, if double { 5 } else { 1 }])
                });
                assert_eq!(v.0, want as i32 as u32, "{value} {rounding:?}");
            }
        }
    }
    // With bits behind the point. What does not fit is the furthest that does.
    for (value, signed, half, fraction, want) in [
        (1.25f32, true, true, 4, 20u32),
        (-1.25, true, true, 4, -20i32 as u32),
        (5000.0, true, true, 4, 0x7FFF),
        (-5000.0, true, true, 4, 0xFFFF_8000),
        (5000.0, false, true, 4, 0xFFFF),
        (-1.0, false, true, 4, 0),
        (0.5, false, false, 32, 0x8000_0000),
        (-3.75, true, false, 2, -15i32 as u32),
        // Towards zero, also what is not a whole number of steps
        (-0.5, true, true, 0, 0),
        (-1.75, true, true, 0, -1i32 as u32),
        (1.75, true, true, 0, 1),
        (-1.3, true, true, 4, -20i32 as u32),
    ] {
        let fixed = Fixed { signed, half, fraction };
        for double in [false, true] {
            let v = run(0, [value, 0.0, 0.0], [value.into(), 0.0, 0.0], &|s| {
                let op = IrOp::FpToFixed { double, fixed, rounding: Zero };
                s.fp_one(op, double, false, [0, if double { 5 } else { 1 }])
            });
            assert_eq!(v.0, want, "{value} {fixed:?}");
        }
    }
    for (word, signed, half, fraction, want) in [
        (20u32, true, true, 4, 1.25f64),
        (-20i32 as u32, true, true, 4, -1.25),
        (0xFFFF_FFEC, false, true, 4, 65516.0 / 16.0),
        (0x8000_0000, false, false, 32, 0.5),
        (0x8000_0000, true, false, 0, -2147483648.0),
    ] {
        let fixed = Fixed { signed, half, fraction };
        for to in [false, true] {
            let v = run(3 << 22, [f32::from_bits(word), 0.0, 0.0], [0.0; 3], &|s| {
                s.fp_one(IrOp::FpFromFixed { double: to, fixed, rounding: Nearest }, false, to, [0, 1])
            });
            assert_eq!(if to { double(v) } else { single(v).into() }, want, "{word:x} {fixed:?}");
        }
    }
    // Not as FPSCR says, and what follows does it again
    let third = 0x7FFF_FFFFu32;
    for (rounding, want) in [(Nearest, 2147483648.0f32), (Down, 2147483520.0), (Current, 2147483520.0)] {
        let v = run(3 << 22, [f32::from_bits(third), 1.0, 3.0], [0.0; 3], &|s| {
            let whole = Fixed { signed: true, half: false, fraction: 0 };
            s.fp_one(IrOp::FpFromFixed { double: false, fixed: whole, rounding }, false, false, [0, 1]);
            s.fp_two(fp2(B::Div, false), false, [1, 2, 4]);
        });
        assert_eq!(single(v), want, "{rounding:?}");
        assert_eq!(f32::from_bits((v.1 >> 32) as u32).to_bits(), 0x3EAA_AAAA, "towards zero");
    }
    // Half precision
    for bits in [0x3C00u16, 0xC000, 0x0001, 0x7BFF, 0x3555] {
        for wide in [false, true] {
            let v = run(0, [f32::from_bits(bits as u32 | 0xABCD_0000), 0.0, 0.0], [0.0; 3], &|s| {
                s.fp_one(IrOp::FpFromHalf { double: wide }, false, wide, [0, 1])
            });
            assert_eq!(if wide { double(v) } else { single(v).into() }, half_of(bits));
            let v = run(0, [half_of(bits) as f32, 0.0, 0.0], [half_of(bits), 0.0, 0.0], &|s| {
                s.fp_one(IrOp::FpToHalf { double: wide }, wide, false, [0, if wide { 5 } else { 1 }])
            });
            assert_eq!(v.0, bits as u32);
        }
    }
}

/// All of a status register at once, and that the modes hold from there on.
#[test]
fn status_registers() {
    let mut m = Machine::new();
    let mut fpscr = Steps::default();
    let v = fpscr.r(1);
    fpscr.op(IrOp::SetFpscr, &[v]);
    let read = fpscr.op(IrOp::GetFpscr, &[]);
    fpscr.set(3, read);
    fpscr.fp_two(fp2(B::Div, false), false, [0, 1, 2]);
    let read = fpscr.op(IrOp::GetFpscr, &[]);
    fpscr.set(4, read);
    m.compare("fpscr", &fpscr, Content::Numbers { nearest: false }, |c, m| {
        let modes = c.ctx.r[1] & 0xF7F7_009F | c.ctx.r[1] & 1 << 27;
        c.ctx.fpscr = modes;
        c.ctx.r[3] = modes;
        // Lengths of vectors are for whoever translates
        let vectors = modes & 0x0037_0000;
        c.ctx.fpscr &= !vectors;
        c.ctx.r[15] -= 4;
        let mut env = Env::default();
        let mut cx = RunContext { core: 0, space: &m.space, monitor: &m.monitor, env: &mut env };
        execute(&decode_arm(0xEE80_0A81), c, &mut cx); // vdiv.f32 s0, s1, s2
        c.ctx.fpscr |= vectors;
        c.ctx.r[4] = c.ctx.fpscr;
    });

    let mut cpsr = Steps::default();
    let v = cpsr.r(1);
    cpsr.op(IrOp::SetCpsr, &[v]);
    let read = cpsr.op(IrOp::GetCpsr, &[]);
    cpsr.set(0, read);
    m.compare("cpsr", &cpsr, Content::Any, |c, _| {
        c.ctx.cpsr = c.ctx.r[1] & 0xFF0F_FFFF;
        // The IT state is not read back
        c.ctx.r[0] = c.ctx.cpsr & !0x0600_FC00;
    });
}

#[test]
fn kernel_calls() {
    let mut m = Machine::new();
    for allocation in 0..4 {
        let pc = m.place();
        let mut start = m.any_state(Content::Any);
        (start.ctx.r[1], start.ctx.r[15]) = (0x4000_4000, pc);
        let next = Location::new(VAddr(pc + 4), start.ctx.cpsr, start.ctx.fpscr);
        let mut s = Steps::default();
        let a = s.r(1);
        // Flags aside, status in the state, and the stack pointer a plain address
        let v = s.op(IrOp::SaturateNoted { signed: true }, &[a, imm(8)]);
        s.set(0, v);
        let sum = s
            .op(IrOp::PackedAdd { half: true, signed: true, saturate: true, halving: false, subtract: false }, &[a, a]);
        s.set(2, sum);
        s.set(13, a);
        s.op(IrOp::Svc, &[imm(0x1EE), Operand::Imm(next.0)]);
        let places = anywhere(&s.0, &mut Random(allocation));
        m.state = start;
        m.env = Env::default();
        m.block(&s, &places);
        // The kernel sees the time without the block's
        assert_eq!(m.env.calls, [(0x1EE, pc + 4, 0)]);
        let mut want = start;
        (want.ctx.r[0], want.ctx.r[2], want.ctx.r[13], want.ctx.r[15]) = (127, 0x7FFF_7FFF, 0x4000_4000, pc + 4);
        want.ctx.cpsr |= 1 << 27;
        Env::default().svc(&mut want, 0);
        assert_eq!(m.state, want);
        assert_eq!(m.env.ran, 1);
    }

    // The reference interpreter in the middle: add r0, r1, r2
    let mut s = Steps::default();
    let pc = m.place();
    m.space.write(VAddr(pc), 0xE081_0002u32);
    m.state = m.any_state(Content::Any);
    s.op(IrOp::Interpret, &[Operand::Imm(Location::new(VAddr(pc), USER, m.state.ctx.fpscr).0)]);
    m.state.ctx.r[15] = pc;
    let want = m.state.ctx.r[1].wrapping_add(m.state.ctx.r[2]);
    let halt = m.run(1, |location| {
        (IrBlock { terminal: Terminal::Dynamic, ..block_of(location, &s) }, anywhere(&s.0, &mut Random(1)))
    });
    assert_eq!((halt, m.state.ctx.r[0], m.state.ctx.r[15]), (Halt::SliceEnd, want, pc + 4));

    // Hints come to nothing
    let mut s = Steps::default();
    let pc = m.place();
    s.op(IrOp::SetPc, &[imm(pc as u64 + 4)]);
    s.op(IrOp::Raise(Exception::Yield), &[imm(pc as u64)]);
    let mut want = m.any_state(Content::Any);
    want.ctx.r[15] = pc;
    m.state = want;
    m.block(&s, &anywhere(&s.0, &mut Random(1)));
    want.ctx.r[15] += 4;
    assert_eq!(m.state, want);

    // The same in place of the interpreter: the program goes on behind a hint, and stays at what it cannot do
    for (thumb, exception, bytes, halt) in [
        (false, Exception::Yield, 4, Halt::SliceEnd),
        (true, Exception::WaitForEvent, 2, Halt::SliceEnd),
        (true, Exception::Undefined, 0, Halt::Fault { pc: VAddr(0) }),
    ] {
        let pc = m.place();
        let mut want = m.any_state(Content::Any);
        want.ctx.r[15] = pc;
        want.ctx.cpsr |= (thumb as u32) << 5;
        m.state = want;
        let got = m.run(1, |location| {
            let mut s = Steps::default();
            s.op(IrOp::Interpret, &[imm(location.0), imm(exception as u64)]);
            (IrBlock { terminal: Terminal::Dynamic, ..block_of(location, &s) }, vec![Place::X(0)])
        });
        want.ctx.r[15] += bytes;
        let halt = if let Halt::Fault { .. } = halt { Halt::Fault { pc: VAddr(pc) } } else { halt };
        assert_eq!((got, m.state), (halt, want), "{exception:?}");
    }
}

/// Where a block goes on, by the PC it leaves and Thumb.
#[test]
fn ways_out() {
    let mut m = Machine::new();
    let mut go = |condition: Option<u8>, exit: &dyn Fn(Location) -> Terminal, bit: Option<u32>, cpsr: u32| {
        let pc = m.place();
        m.state = CpuState::default();
        (m.state.ctx.cpsr, m.state.ctx.r[15], m.state.ctx.r[1]) = (cpsr | USER, pc, bit.unwrap_or(0));
        let ran = m.env.ran;
        let mut left = 1;
        // The first block takes one tick, or seven if its condition does not hold
        m.run(1, |location| {
            assert_eq!(left, 1, "only one block is run");
            left = 0;
            let mut s = Steps::default();
            if bit.is_some() {
                let v = s.r(1);
                s.op(IrOp::SetCheckBit, &[v]);
            }
            let condition = condition.map(|cond| Condition { cond, failed: location.advance_pc(0x20), ticks: 7 });
            let program = IrBlock { condition, terminal: exit(location), ..block_of(location, &s) };
            let places = in_guest_registers(&program.insts);
            (program, places)
        });
        (m.state.ctx.r[15].wrapping_sub(pc), m.state.ctx.cpsr & 1 << 5 != 0, m.env.ran - ran)
    };
    let to = |bytes: i32| move |location: Location| Terminal::Next(location.advance_pc(bytes));
    const Z: u32 = 1 << 30;
    assert_eq!(go(None, &to(0), None, 0), (0, false, 1));
    assert_eq!(go(Some(0), &to(0), None, Z), (0, false, 1));
    let thumb = |location: Location| Terminal::Next(location.advance_pc(0x10).with_thumb(true));
    let branch = move |location: Location| Terminal::If {
        cond: 0,
        then: Box::new(thumb(location)),
        other: Box::new(Terminal::Next(location)),
    };
    let check = move |location: Location| Terminal::CheckBit {
        then: Box::new(Terminal::Next(location.advance_pc(0))),
        other: Box::new(Terminal::CheckHalt(Box::new(Terminal::Next(location.advance_pc(-8).with_thumb(true))))),
    };
    assert_eq!(go(None, &check, Some(1), 0), (0, false, 1));
    assert_eq!(go(None, &check, Some(0), 0), (-8i32 as u32, true, 1));
    // Forwards the time is not looked at, so another block is asked for
    let mut seen = Vec::new();
    for (cpsr, condition) in [(Z, None), (0, None), (0, Some(0u8))] {
        let pc = m.place();
        m.state = CpuState::default();
        (m.state.ctx.cpsr, m.state.ctx.r[15]) = (cpsr | USER, pc);
        let ran = m.env.ran;
        m.run(20, |location| {
            seen.push((location.pc().0.wrapping_sub(pc), location.thumb()));
            let first = location.pc().0 == pc;
            let condition =
                condition.filter(|_| first).map(|cond| Condition { cond, failed: location.advance_pc(0x20), ticks: 7 });
            let exit = if first { branch(location) } else { Terminal::Halt };
            let mut program = IrBlock { condition, terminal: exit, ..block_of(location, &Steps::default()) };
            if first && cpsr == 0 && condition.is_none() {
                program.terminal = Terminal::NextFast(location.advance_pc(8));
            }
            (program, vec![])
        });
        seen.push((m.state.ctx.r[15].wrapping_sub(pc), false));
        seen.push(((m.env.ran - ran) as u32, false));
    }
    assert_eq!(
        seen,
        [
            (0, false),
            (0x10, true),
            (0x10, false),
            (2, false),
            (0, false),
            (8, false),
            (8, false),
            (2, false),
            (0, false),
            (0x20, false),
            (0x20, false),
            (8, false),
        ]
    );
}

/// From `test_thumb_instructions.cpp`, as whoever translates Thumb makes blocks of them.
#[test]
fn thumb_programs_of_the_c_tests() {
    let mut m = Machine::new();
    let mut run = |r: [u32; 16], make: &dyn Fn(&mut Steps), memory: &[(u32, u32)]| {
        let mut steps = Steps::default();
        make(&mut steps);
        let mut last = None;
        for allocation in 0..8 {
            for (at, value) in memory {
                m.space.write(VAddr(*at), *value);
            }
            let places = if allocation == 0 {
                in_guest_registers(&steps.0)
            } else {
                anywhere(&steps.0, &mut Random(allocation))
            };
            let pc = m.place();
            m.state = CpuState::default();
            m.state.ctx.r = r;
            (m.state.ctx.r[15], m.state.ctx.cpsr) = (pc, 0x1F0);
            m.block(&steps, &places);
            m.state.ctx.r[15] = 0;
            let now = (m.state.ctx.r, m.state.ctx.cpsr);
            assert_eq!(*last.get_or_insert(now), now, "allocation {allocation}");
        }
        last.unwrap()
    };
    // lsls r0, r1, #2 and #31
    for (value, amount, result, cpsr) in
        [(1, 2, 4, 0x1F0), (0xFFFF_FFFF, 31, 0x8000_0000, 0xA000_01F0), (0xC000_0001, 2, 4, 0x2000_01F0)]
    {
        let mut r = [0; 16];
        r[1] = value;
        let got = run(
            r,
            &|s| {
                let v = s.one(shift(Lsl, true), amount);
                s.nz(v);
            },
            &[],
        );
        assert_eq!((got.0[0], got.1), (result, cpsr));
    }
    // muls r6, r1, r6; cmp r7, r10; adcs r3, r3; str r4, [sp, #708]; add r5, r2
    let mut start = [
        0x2154_ABB5,
        0xDBAA_6333,
        0xF8A7_BC0E,
        0x989F_6096,
        0x19CD_7783,
        0xE1CF_5B7F,
        0x9BB1_AA6C,
        0x6B70_0F5C,
        0xC04F_6CB2,
        0xC8DF_07F0,
        0x217D_83DE,
        0xE77F_DFFA,
        0x98BC_CEAF,
        DATA,
        0xDB9D_5405,
        0,
    ];
    let (r, cpsr) = run(
        start,
        &|s| {
            let (a, b) = (s.r(1), s.r(6));
            let product = s.op(mul(false, false), &[a, b]);
            s.set(6, product);
            s.nz(product);
            let (a, b) = (s.r(7), s.r(10));
            s.op(IrOp::Sub { carry: false, flags: true }, &[a, b]);
            let a = s.r(3);
            let sum = s.op(IrOp::Add { carry: true, flags: true }, &[a, a]);
            s.set(3, sum);
            let (sp, v) = (s.r(13), s.r(4));
            let at = s.op(ADD, &[sp, imm(708)]);
            s.op(store(2), &[at, v]);
            let (a, b) = (s.r(5), s.r(2));
            let sum = s.op(ADD, &[a, b]);
            s.set(5, sum);
        },
        &[],
    );
    (start[3], start[5], start[6]) = (0x313E_C12D, 0xDA77_178D, 0x4904_B784);
    assert_eq!((r, cpsr), (start, 0x3000_01F0));
    assert_eq!(m.space.read::<u32>(VAddr(DATA + 708)), 0x19CD_7783);
}

/// Without the view: a word in two pages that are apart in the console's memory, a page without a pointer, and writes
/// that somebody wants to hear of.
#[test]
fn pages_are_looked_up() {
    #[derive(Default)]
    struct Log(parking_lot::Mutex<Vec<(PAddr, u32)>>);
    impl cal3ds_mem::WriteLog for Log {
        fn before_write(&self, addr: PAddr, len: u32) {
            self.0.lock().push((addr, len));
        }
        fn view_made_writable(&self, _: *const u8, _: *mut u8, _: usize, _: usize) {}
    }
    let mut m = Machine::new();
    m.fastmem = false;
    let (page, far) = (DATA + 0x8_0000, PAddr(FCRAM_PADDR + 0x40_0000));
    m.space.map(VAddr(page + PAGE_SIZE), PAGE_SIZE, far);
    let (load, copy) = (|log2| IrOp::Load { log2, exclusive: false }, IrOp::Store { log2: 2, exclusive: false });
    let mut steps = Steps::default();
    let from = steps.r(1);
    let value = steps.op(load(2), &[from]);
    steps.set(0, value);
    let to = steps.r(2);
    steps.op(copy, &[to, value]);
    let byte = steps.op(load(0), &[to]);
    steps.set(3, byte);
    let log = std::sync::Arc::new(Log::default());
    for logs in [false, true] {
        m.memory.set_write_log(logs.then(|| log.clone() as _));
        for (from, to) in [(0xFFE, 0x100), (0x100, 0xFFD), (0x1000, 0x1FF8), (0x10_0000, 0x200), (0x300, 0x10_0000)] {
            for seed in 0..8 {
                let pc = m.place();
                let mapped = |at: u32| at < 0x10_0000;
                m.space.write(VAddr(page + 0xFFE), 0x4433_2211_u32 + seed);
                m.space.write(VAddr(page + 0x100), 0x8877_6655_u32 + seed);
                m.space.write(VAddr(page + 0x1000), 0xCCBB_AA99_u32 + seed);
                m.space.write(VAddr(page + 0x300), 0x0102_0304_u32 + seed);
                let want = if mapped(from) { m.space.read::<u32>(VAddr(page + from)) } else { 0 };
                log.0.lock().clear();
                m.state.ctx.r[15] = pc;
                (m.state.ctx.r[1], m.state.ctx.r[2]) = (page + from, page + to);
                m.block(&steps, &anywhere(&steps.0, &mut Random(seed as u64)));
                let stored = if mapped(to) { want } else { 0 };
                assert_eq!((m.state.ctx.r[0], m.state.ctx.r[3]), (want, stored & 0xFF), "{from:x} {to:x}");
                assert_eq!(m.space.read::<u32>(VAddr(page + to)), stored, "{from:x} {to:x}");
                assert_eq!(!log.0.lock().is_empty(), logs && mapped(to), "{from:x} {to:x}");
            }
        }
    }
}
