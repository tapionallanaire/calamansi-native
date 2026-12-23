// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-thumb-frontend`: tests. The IR is evaluated here and compared with the reference interpreter, for random
//! instructions, random programs, and what dynarmic tests (`tests/A32`, 0BSD).

use super::table::{ARM, Row, VFP};
use super::*;
use crate::jit_direct::{Config, Guest};
use crate::jit_ir::{FpBinary, FpType, FpUnary};
use crate::jit_runtime::SlowAccesses;
use crate::ref_decode::{decode_arm, decode_thumb};
use crate::{CpuEnv, ExclusiveMonitor, RunContext, ref_exec, vfp};
use cal3ds_api::{CpuState, Halt, PAddr, SvcExit, regions::*};
use cal3ds_mem::{AddressSpace, GuestMemory, PageTable};
use std::collections::HashMap;

#[cfg(all(target_arch = "aarch64", unix))]
mod running;

const CODE: u32 = HEAP_VADDR;
const DATA: u32 = HEAP_VADDR + PAGE_SIZE;
const DATA_BYTES: u32 = 2 * PAGE_SIZE;
const THUMB: u32 = 0x20;
const BIG_ENDIAN: u32 = 0x200;
const USER: u32 = 0x10;

#[derive(Default)]
struct Env {
    calls: Vec<(u32, u32)>,
}
impl CpuEnv for Env {
    fn svc(&mut self, state: &mut CpuState, number: u32) -> SvcExit {
        // The kernel looks at 8 bits, and the interpreter leaves off more than 16.
        self.calls.push((number & 0xFFFF, state.ctx.r[15]));
        SvcExit::Continue
    }
    fn ticks_left(&self) -> u64 {
        1 << 40
    }
    fn add_ticks(&mut self, _: u64) {}
}

struct Memory<'a>(&'a AddressSpace);
impl Guest for Memory<'_> {
    fn read_code(&self, addr: VAddr) -> Option<u32> {
        self.0.try_read(addr)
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

struct Machine {
    space: AddressSpace,
    monitor: ExclusiveMonitor,
    env: Env,
    state: CpuState,
    config: Config,
    fastmem: bool,
    ticks: u32,
    /// Something went to the interpreter.
    interpreted: bool,
}

fn exception(kind: u64) -> Exception {
    [Exception::Undefined, Exception::Unpredictable, Exception::Breakpoint, Exception::NoExecute]
        .into_iter()
        .find(|&exception| exception as u64 == kind)
        .unwrap()
}

impl Machine {
    fn new() -> Self {
        let space = GuestMemory::new(true).unwrap().space(&PageTable::new());
        space.map(VAddr(CODE), 3 * PAGE_SIZE, PAddr(FCRAM_PADDR));
        // Each byte is the low one of its address, as in the tests of dynarmic.
        for at in (0..DATA_BYTES).step_by(4) {
            space.write(VAddr(DATA + at), (at & 0xFF) * 0x0101_0101 + 0x0302_0100);
        }
        let mut state = CpuState::default();
        state.ctx.r[15] = CODE;
        state.ctx.cpsr = USER;
        let config = Config { alu_interworks: false, ..Config::default() };
        let (monitor, env) = (ExclusiveMonitor::new(2), Env::default());
        Self { space, monitor, env, state, config, fastmem: false, ticks: 0, interpreted: false }
    }
    fn arm(code: &[u32]) -> Self {
        let machine = Self::new();
        machine.space.write_block(VAddr(CODE), bytemuck::cast_slice(code));
        machine
    }
    fn thumb(code: &[u16]) -> Self {
        let mut machine = Self::new();
        machine.space.write_block(VAddr(CODE), bytemuck::cast_slice(code));
        machine.state.ctx.cpsr |= THUMB;
        machine
    }
    fn with(mut self, registers: &[(usize, u32)]) -> Self {
        for &(index, value) in registers {
            self.state.ctx.r[index] = value;
        }
        self
    }
    /// All that is mapped, from the code on.
    fn data(&self) -> Vec<u8> {
        let mut data = vec![0; (PAGE_SIZE + DATA_BYTES) as usize];
        self.space.read_block(VAddr(CODE), &mut data);
        data
    }

    fn translate(&self, location: Location) -> IrBlock {
        let (guest, slow_accesses) = (Memory(&self.space), SlowAccesses::default());
        translate(
            &TranslateContext {
                config: &self.config,
                guest: &guest,
                space: &self.space,
                fastmem: self.fastmem,
                slow_accesses: &slow_accesses,
            },
            location,
        )
    }
    fn here(&self) -> Location {
        let ctx = &self.state.ctx;
        Location::new(VAddr(ctx.r[15]), ctx.cpsr, ctx.fpscr)
    }
    fn block(&mut self) -> Result<(), Exception> {
        let block = self.translate(self.here());
        self.evaluate(&block)
    }
    fn holds(&self, condition: u8) -> bool {
        assert!(condition < ALWAYS);
        let [n, z, c, v] = [31, 30, 29, 28].map(|bit| self.state.ctx.cpsr >> bit & 1 != 0);
        let holds = match condition / 2 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            _ => !z && n == v,
        };
        holds == (condition % 2 == 0)
    }
    fn blocks(mut self, count: usize) -> Self {
        for _ in 0..count {
            self.block().unwrap();
        }
        self
    }
    fn interpret(&mut self) -> Option<Halt> {
        let pc = VAddr(self.state.ctx.r[15]);
        let op = match self.state.ctx.cpsr & THUMB {
            0 => decode_arm(self.space.read(pc)),
            _ => decode_thumb(self.space.read(pc)),
        };
        let mut cx = RunContext { core: 0, space: &self.space, monitor: &self.monitor, env: &mut self.env };
        ref_exec::execute(&op, &mut self.state, &mut cx)
    }

    fn enter(&mut self, to: Location) {
        let ctx = &mut self.state.ctx;
        ctx.r[15] = to.pc().0;
        ctx.cpsr = ctx.cpsr & !Location::CPSR_MODES | to.cpsr().value();
        assert_eq!(to.fpscr().value(), ctx.fpscr & Location::FPSCR_MODES);
        assert!(!to.single_step());
    }

    /// What the module's documentation says of each operation.
    fn evaluate(&mut self, block: &IrBlock) -> Result<(), Exception> {
        if let Some(all) = block.condition
            && !self.holds(all.cond)
        {
            self.ticks += all.ticks;
            self.enter(all.failed);
            return Ok(());
        }
        self.ticks += block.ticks;
        let mut values: Vec<u64> = Vec::new();
        let (mut jumped, mut left) = (false, false);
        // Where the instructions begin whose values may be used, and whether they are left out.
        let (mut region, mut in_region, mut skips) = (0, false, false);
        for inst in &block.insts {
            assert!(!left, "{block:?}");
            if let IrOp::CondBegin { .. } | IrOp::CondEnd = inst.op {
                let begins = inst.op != IrOp::CondEnd;
                assert_ne!(begins, in_region, "{block:?}");
                in_region = begins;
                skips = matches!(inst.op, IrOp::CondBegin { cond } if !self.holds(cond));
                region = values.len() as u32;
            }
            let old = |arg: &&Option<Operand>| matches!(arg, Some(Operand::Value(ValueId(id))) if *id < region);
            assert_eq!(inst.args.iter().find(old), None, "{block:?}");
            if skips || matches!(inst.op, IrOp::CondBegin { .. } | IrOp::CondEnd) {
                values.push(0);
                continue;
            }
            let arg = |n: usize| match inst.args[n] {
                Some(Operand::Value(ValueId(id))) => values[id as usize],
                Some(Operand::Imm(value)) => value,
                Some(Operand::Reg(index) | Operand::Fp(index)) => index.into(),
                None => panic!("{inst:?} has no argument {n}"),
            };
            let word = |n| arg(n) as u32;
            let (fpscr, cpsr) = (self.state.ctx.fpscr, self.state.ctx.cpsr);
            let c = cpsr >> 29 & 1;
            let ctx = &mut self.state.ctx;
            let mut flags = |mask: u32, value: u32| ctx.cpsr = ctx.cpsr & !mask | value & mask;
            let result: u64 = match inst.op {
                IrOp::GetReg => {
                    assert!(arg(0) < 15);
                    ctx.r[arg(0) as usize].into()
                }
                IrOp::SetReg if arg(0) == 15 => {
                    jumped = true;
                    let thumb = word(1) & 1;
                    ctx.r[15] = word(1) & if thumb != 0 { !1 } else { !3 };
                    ctx.cpsr =
                        ctx.cpsr & !Location::CPSR_MODES | block.location.cpsr().value() & BIG_ENDIAN | thumb << 5;
                    0
                }
                IrOp::SetReg => {
                    ctx.r[arg(0) as usize] = word(1);
                    0
                }
                IrOp::GetFp { double: false } => {
                    assert!(arg(0) < 32);
                    ctx.fpr[arg(0) as usize].into()
                }
                IrOp::GetFp { double: true } => {
                    let at = arg(0) as usize * 2;
                    u64::from(ctx.fpr[at + 1]) << 32 | u64::from(ctx.fpr[at])
                }
                IrOp::SetFp { double: false } => {
                    assert!(arg(0) < 32);
                    ctx.fpr[arg(0) as usize] = word(1);
                    0
                }
                IrOp::SetFp { double: true } => {
                    let at = arg(0) as usize * 2;
                    [ctx.fpr[at], ctx.fpr[at + 1]] = [word(1), (arg(1) >> 32) as u32];
                    0
                }
                IrOp::GetCpsr => cpsr.into(),
                IrOp::SetNzcv => {
                    flags(0xF000_0000, word(0));
                    0
                }
                IrOp::SetNz => {
                    flags(0xC000_0000, word(0) & 1 << 31 | u32::from(word(0) == 0) << 30);
                    0
                }
                IrOp::SetQ => {
                    assert!(arg(0) < 2);
                    ctx.cpsr |= word(0) << 27;
                    0
                }
                IrOp::SetGe => {
                    flags(0x000F_0000, word(0) << 16);
                    0
                }
                IrOp::Add { carry, flags: sets } | IrOp::Sub { carry, flags: sets } => {
                    let subtract = matches!(inst.op, IrOp::Sub { .. });
                    let (a, b) = (word(0), if subtract { !word(1) } else { word(1) });
                    let c = if carry { c } else { subtract.into() };
                    let wide = u64::from(a) + u64::from(b) + u64::from(c);
                    let r = wide as u32;
                    if sets {
                        let v = (a ^ r) & (b ^ r);
                        let nz = r & 1 << 31 | u32::from(r == 0) << 30;
                        flags(0xF000_0000, nz | (wide >> 32 << 29) as u32 | v >> 31 << 28);
                    }
                    r.into()
                }
                IrOp::Mul { long, signed } => {
                    let product = match signed {
                        true => (i64::from(word(0) as i32) * i64::from(word(1) as i32)) as u64,
                        false => u64::from(word(0)) * u64::from(word(1)),
                    };
                    if long { product >> 32 } else { product & 0xFFFF_FFFF }
                }
                IrOp::And => (word(0) & word(1)).into(),
                IrOp::Or => (word(0) | word(1)).into(),
                IrOp::Xor => (word(0) ^ word(1)).into(),
                IrOp::AndNot => (word(0) & !word(1)).into(),
                IrOp::Shift { kind, carry_out } => {
                    let (mut value, mut carry) = (word(0), c);
                    assert!(arg(1) < 256 && (kind != ShiftKind::Rrx || arg(1) == 1));
                    for _ in 0..arg(1) {
                        (value, carry) = match kind {
                            ShiftKind::Lsl => (value << 1, value >> 31),
                            ShiftKind::Lsr => (value >> 1, value & 1),
                            ShiftKind::Asr => ((value as i32 >> 1) as u32, value & 1),
                            ShiftKind::Ror => (value.rotate_right(1), value & 1),
                            ShiftKind::Rrx => (value >> 1 | carry << 31, value & 1),
                        };
                    }
                    if carry_out {
                        flags(1 << 29, carry << 29);
                    }
                    value.into()
                }
                IrOp::ExtendByte { signed: true } => (word(0) as i8 as u32).into(),
                IrOp::ExtendByte { signed: false } => arg(0) & 0xFF,
                IrOp::ExtendHalf { signed: true } => (word(0) as i16 as u32).into(),
                IrOp::ExtendHalf { signed: false } => arg(0) & 0xFFFF,
                IrOp::ByteReverse => word(0).swap_bytes().into(),
                IrOp::HalfReverse => word(0).swap_bytes().rotate_right(16).into(),
                IrOp::CountLeadingZeros => word(0).leading_zeros().into(),
                IrOp::Saturate { signed } => {
                    let value = i64::from(word(0) as i32);
                    let (low, high) = match signed {
                        true => (-1i64 << (arg(1) - 1), (1i64 << (arg(1) - 1)) - 1),
                        false => (0, (1i64 << arg(1)) - 1),
                    };
                    (value.clamp(low, high) as u32).into()
                }
                IrOp::PackedAdd { half, signed, saturate, halving, subtract } => {
                    let width = if half { 16 } else { 8 };
                    let lane = |value: u32, at: u32| {
                        let value = i64::from(value >> at) & ((1 << width) - 1);
                        if signed && value >> (width - 1) != 0 { value - (1 << width) } else { value }
                    };
                    let mut result = 0;
                    for at in (0..32).step_by(width) {
                        let (a, b) = (lane(word(0), at), lane(word(1), at));
                        let mut value = if subtract { a - b } else { a + b };
                        if saturate {
                            let low = if signed { -1 << (width - 1) } else { 0 };
                            value = value.clamp(low, low + (1 << width) - 1);
                        }
                        value >>= u32::from(halving);
                        result |= (value as u32 & ((1u64 << width) - 1) as u32) << at;
                    }
                    result.into()
                }
                IrOp::Load { log2, exclusive } => {
                    let (space, at, monitor) = (&self.space, VAddr(word(0)), &self.monitor);
                    match (log2, exclusive) {
                        (0, false) => space.read::<u8>(at).into(),
                        (1, false) => space.read::<u16>(at).into(),
                        (2, false) => space.read::<u32>(at).into(),
                        (0, true) => monitor.load::<u8>(0, space, at).into(),
                        (1, true) => monitor.load::<u16>(0, space, at).into(),
                        (2, true) => monitor.load::<u32>(0, space, at).into(),
                        _ => panic!("{inst:?}"),
                    }
                }
                IrOp::Store { log2, exclusive } => {
                    let (space, at, monitor, value) = (&self.space, VAddr(word(0)), &self.monitor, word(1));
                    let stored = match (log2, exclusive) {
                        (0, true) => monitor.store(0, space, at, value as u8),
                        (1, true) => monitor.store(0, space, at, value as u16),
                        (2, true) => monitor.store(0, space, at, value),
                        _ => {
                            match log2 {
                                0 => space.write(at, value as u8),
                                1 => space.write(at, value as u16),
                                _ => space.write(at, value),
                            }
                            true
                        }
                    };
                    (!stored).into()
                }
                IrOp::ClearExclusive => {
                    self.monitor.clear(0);
                    0
                }
                IrOp::FpBinary { op, double } => {
                    let (a, b) = (arg(0), arg(1));
                    let negated = |(value, raised): (u64, u32)| (value ^ 1 << 63, raised);
                    let (value, raised) = if double {
                        match op {
                            FpBinary::Add => vfp::add64(a, b, fpscr),
                            FpBinary::Sub => vfp::sub64(a, b, fpscr),
                            FpBinary::Mul => vfp::mul64(a, b, fpscr),
                            FpBinary::NegMul => negated(vfp::mul64(a, b, fpscr)),
                            FpBinary::Div => vfp::div64(a, b, fpscr),
                        }
                    } else {
                        let (a, b) = (a as u32, b as u32);
                        let (value, raised) = match op {
                            FpBinary::Add => vfp::add32(a, b, fpscr),
                            FpBinary::Sub => vfp::sub32(a, b, fpscr),
                            FpBinary::Mul => vfp::mul32(a, b, fpscr),
                            FpBinary::NegMul => {
                                let (value, raised) = vfp::mul32(a, b, fpscr);
                                (value ^ 1 << 31, raised)
                            }
                            FpBinary::Div => vfp::div32(a, b, fpscr),
                        };
                        (value.into(), raised)
                    };
                    ctx.fpscr |= raised;
                    value
                }
                IrOp::FpUnary { op, double } => {
                    let sign = 1 << if double { 63 } else { 31 };
                    match op {
                        FpUnary::Move => arg(0),
                        FpUnary::Abs => arg(0) & !sign,
                        FpUnary::Neg => arg(0) ^ sign,
                        FpUnary::Sqrt => {
                            let (value, raised) = if double {
                                vfp::sqrt64(arg(0), fpscr)
                            } else {
                                let (value, raised) = vfp::sqrt32(word(0), fpscr);
                                (value.into(), raised)
                            };
                            ctx.fpscr |= raised;
                            value
                        }
                    }
                }
                IrOp::FpCompare { double, signal } => {
                    let (nzcv, raised) = match double {
                        true => vfp::compare64(arg(0), arg(1), signal, fpscr),
                        false => vfp::compare32(word(0), word(1), signal, fpscr),
                    };
                    ctx.fpscr = ctx.fpscr & !0xF000_0000 | nzcv | raised;
                    0
                }
                IrOp::FpConvert { from, to, toward_zero } => {
                    let mode = if toward_zero { fpscr | vfp::fpscr::ROUND_TO_ZERO } else { fpscr };
                    let narrow = |(value, raised): (u32, u32)| (u64::from(value), raised);
                    let (value, raised) = match (from, to) {
                        (FpType::F32, FpType::F64) => vfp::single_to_double(word(0), mode),
                        (FpType::F64, FpType::F32) => narrow(vfp::double_to_single(arg(0), mode)),
                        (FpType::I32, FpType::F64) => vfp::i32_to_f64(word(0) as i32, mode),
                        (FpType::U32, FpType::F64) => vfp::u32_to_f64(word(0), mode),
                        (FpType::I32, FpType::F32) => narrow(vfp::i32_to_f32(word(0) as i32, mode)),
                        (FpType::U32, FpType::F32) => narrow(vfp::u32_to_f32(word(0), mode)),
                        (FpType::F64, FpType::U32) => narrow(vfp::f64_to_u32(arg(0), mode)),
                        (FpType::F32, FpType::U32) => narrow(vfp::f32_to_u32(word(0), mode)),
                        (FpType::F64, FpType::I32) => {
                            let (value, raised) = vfp::f64_to_i32(arg(0), mode);
                            (u64::from(value as u32), raised)
                        }
                        (FpType::F32, FpType::I32) => {
                            let (value, raised) = vfp::f32_to_i32(word(0), mode);
                            (u64::from(value as u32), raised)
                        }
                        _ => panic!("{inst:?}"),
                    };
                    ctx.fpscr |= raised;
                    value
                }
                IrOp::GetFpscr => fpscr.into(),
                IrOp::SetFpscr => {
                    assert!(jumped);
                    ctx.fpscr = word(0);
                    0
                }
                IrOp::CoprocessorRead => match arg(0) {
                    2 => self.state.uprw.into(),
                    3 => self.state.tls.into(),
                    _ => panic!("{inst:?}"),
                },
                IrOp::CoprocessorWrite => {
                    assert_eq!(arg(0), 2);
                    self.state.uprw = word(1);
                    0
                }
                IrOp::Svc => {
                    let (number, next) = (word(0), Location(arg(1)));
                    self.enter(next);
                    self.env.svc(&mut self.state, number);
                    self.monitor.clear(0);
                    (jumped, left) = (true, true);
                    0
                }
                IrOp::Interpret => {
                    self.enter(Location(arg(0)));
                    if inst.args[1].is_some() {
                        return Err(exception(arg(1)));
                    }
                    if self.interpret().is_some() {
                        return Err(Exception::Undefined);
                    }
                    self.interpreted = true;
                    (jumped, left) = (true, true);
                    0
                }
                op => panic!("{op:?} is not made by the front end"),
            };
            values.push(result);
        }

        assert!(!in_region, "{block:?}");
        let mut terminal = &block.terminal;
        loop {
            match terminal {
                Terminal::Next(to) => {
                    assert!(!jumped);
                    self.enter(*to);
                    return Ok(());
                }
                Terminal::If { cond, then, other } => terminal = if self.holds(*cond) { then } else { other },
                Terminal::Dynamic | Terminal::Return => {
                    assert!(jumped);
                    return Ok(());
                }
                _ => panic!("{block:?}"),
            }
        }
    }
}

/// SplitMix64.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ z >> 31) as u32
    }
    /// A number at a limit, an address of data, or any.
    fn value(&mut self) -> u32 {
        const LIMITS: [u32; 10] =
            [0, 1, !0, 0x7FFF_FFFF, 0x8000_0000, 0x8000_8000, 0x7FFF_7FFF, 0x8080_8080, 0x0000_8000, 0xFFFF_0000];
        let x = self.next();
        match self.next() % 8 {
            0 | 1 => LIMITS[x as usize % LIMITS.len()],
            2 => x & 63,
            3..=5 => DATA + 0x400 + x % (DATA_BYTES - 0x800),
            _ => x,
        }
    }
    /// A number of the VFP of any size, and no NaN: what sign they have in the end is for the processor.
    fn float(&mut self) -> u32 {
        let x = self.next();
        match self.next() % 4 {
            0 => x & 0x8000_0000,
            1 => x & 0x80FF_FFFF | 0x3F00_0000,
            2 => x & 0x801F_FFFF | 0x4140_0000,
            _ => x & !0x0080_0000 & !0x0010_0000,
        }
    }
    fn state(&mut self, modes: u32) -> CpuState {
        let mut state = CpuState::default();
        state.ctx.r.fill_with(|| self.value());
        state.ctx.fpr.fill_with(|| self.float());
        state.ctx.r[15] = CODE;
        state.ctx.cpsr = self.next() & 0xF80F_0000 | USER | modes;
        state.ctx.fpscr = self.next() & 0xF3C0_009F;
        (state.tls, state.uprw) = (self.next(), self.next());
        state
    }
}

/// Runs one instruction in both. The exception if there is one, and then nothing is compared.
#[track_caller]
fn compare(ours: &mut Machine, reference: &mut Machine, state: CpuState, half_steps: usize) -> Result<(), Exception> {
    (ours.state, reference.state) = (state, state);
    ours.interpreted = false;
    ours.config.most_instructions = 1;
    ours.block()?;
    let word: u32 = ours.space.read(VAddr(CODE));
    for _ in 0..half_steps {
        assert_eq!(reference.interpret(), None, "{word:08X}");
    }
    let what = || format!("{word:08X} from {state:X?}");
    assert_eq!(ours.state, reference.state, "{}", what());
    assert_eq!(ours.env.calls, reference.env.calls, "{}", what());
    Ok(())
}

fn both() -> [Machine; 2] {
    [Machine::new(), Machine::new()]
}

/// Of a later processor than the interpreter's. They have a test of their own.
fn is_later(op: Op) -> bool {
    use Op::*;
    matches!(op, Movw | Movt | Bfc | Bfi | Ubfx | Sbfx | Mls | Rbit | Isb | Lda | Ldab | Ldah | Stl | Stlb | Stlh)
}

#[test]
fn arm_instructions_do_what_the_interpreter_does() {
    let mut random = Random(1);
    let [mut ours, mut reference] = both();
    let mut done: HashMap<String, usize> = HashMap::new();
    let mut check = |row: &Row, unconditional: bool| {
        for _ in 0..3000 {
            let mut word = random.next() & !row.mask | row.expect;
            if !unconditional && row.mask >> 28 == 0 && (word >> 28 == 15 || random.next() % 4 != 0) {
                word = word & 0x0FFF_FFFF | 0xE000_0000;
            }
            let op = decode(word);
            if is_later(op) || op == Op::Nop {
                continue;
            }
            for machine in [&ours, &reference] {
                machine.space.write(VAddr(CODE), word);
            }
            let modes = if random.next() % 4 == 0 { BIG_ENDIAN } else { 0 };
            let mut state = random.state(modes);
            if random.next() % 2 == 0 {
                let vectors = [0x0001_0000, 0x0003_0000, 0x0007_0000, 0x0031_0000, 0x0033_0000];
                state.ctx.fpscr |= vectors[random.next() as usize % 5];
            }
            // The interpreter negates a product before it rounds it.
            if op == Op::Vnmul {
                state.ctx.fpscr &= !vfp::fpscr::ROUND_TO_ZERO;
            }
            // It forgets the sign of what it takes for zero before it negates it.
            if matches!(op, Op::Vnmla | Op::Vnmls | Op::Vnmul) {
                state.ctx.fpscr &= !(1 << 24);
            }
            // It takes the console's D0 to D15 for more, which short vectors show.
            if bits(word, 8, 4) == 11 && word & 0x0040_00A0 != 0 {
                state.ctx.fpscr &= !0x0037_0000;
            }
            let result = compare(&mut ours, &mut reference, state, 1);
            if result.is_ok() && !ours.interpreted {
                *done.entry(format!("{op:?}")).or_default() += 1;
            }
        }
        assert!(ours.data() == reference.data(), "{:?} stores something else", row.op);
    };
    for row in VFP.iter().chain(&ARM) {
        check(row, row.mask >> 28 != 0);
    }
    println!("{done:?}");
    for row in VFP.iter().chain(&ARM) {
        if is_later(row.op) || row.op == Op::Nop {
            continue;
        }
        let count = done.get(&format!("{:?}", row.op)).copied().unwrap_or(0);
        let expected = !matches!(row.op, Op::Udf | Op::Missing | Op::Interpret | Op::Coprocessor | Op::Bkpt);
        assert!(!expected || count > 100, "{:?}: {count}", row.op);
    }
}

#[test]
fn thumb_instructions_do_what_the_interpreter_does() {
    let mut random = Random(2);
    let [mut ours, mut reference] = both();
    let mut compared = 0;
    for half in 0..=u16::MAX {
        // `cbz`, `it` and hints are not of the console's processor: the interpreter takes them for something else.
        if matches!(half >> 8, 0xB1 | 0xB3 | 0xB7..=0xB9 | 0xBB | 0xBF) {
            continue;
        }
        for _ in 0..8 {
            // Behind the first half of a `bl` comes the second, or something else.
            let second = if random.next() % 4 == 0 { random.next() } else { random.next() | 0xE800 & !1 };
            let is_pair = half >> 11 == 0b11110 && second as u16 >> 11 & 0b11101 == 0b11101;
            if half >> 11 == 0b11110
                && (is_wide_branch(half.into(), second & 0xFFFF) != is_pair
                    || second >> 11 & 31 == 29 && second & 1 != 0)
            {
                continue; // only of Thumb-2, or unpredictable
            }
            for machine in [&ours, &reference] {
                machine.space.write_block(VAddr(CODE), bytemuck::cast_slice(&[half, second as u16]));
            }
            let modes = THUMB | if random.next() % 4 == 0 { BIG_ENDIAN } else { 0 };
            let result = compare(&mut ours, &mut reference, random.state(modes), 1 + usize::from(is_pair));
            compared += usize::from(result.is_ok());
        }
        if half & 0xFF == 0xFF {
            assert!(ours.data() == reference.data(), "{half:04X} or one before it stores something else");
        }
    }
    assert!(compared > 400_000, "{compared}");
}

/// Programs without branches, but with conditions: what is known of the flags goes on from one to the next.
#[test]
fn programs_do_what_the_interpreter_does() {
    // A call of the kernel, which looks at all registers. What nobody looks at is not made.
    const END: u32 = 0xEF00_0000;
    let mut random = Random(3);
    let [mut ours, mut reference] = both();
    let is_plain = |word: u32| {
        !matches!(decode(word), Op::Udf | Op::Missing | Op::Bkpt | Op::B | Op::Bl | Op::BlxImm | Op::BlxReg | Op::Bx | Op::Isb)
            && !is_later(decode(word))
            && !matches!(decode(word), Op::Nop | Op::Interpret)
            && !matches!(decode(word), Op::Vnmul | Op::Vnmla | Op::Vnmls) // see above
            && !(bits(word, 12, 4) == 15 && word >> 26 & 3 != 3) // the PC
            && word & 0x0E10_8000 != 0x0810_8000 // `ldm` with it
    };
    let mut finished = 0;
    #[cfg(all(target_arch = "aarch64", unix))]
    let mut jit = running::Jit::new();
    for case in 0..30_000 {
        let thumb = case % 2 != 0;
        let mut code = [END; 16];
        if thumb {
            let mut halves = [0xDF00_u16; 32];
            for half in &mut halves[..12] {
                *half = loop {
                    // Up to the end of the loads and stores, and most of them set flags.
                    let half = (random.next() % 0x9000) as u16;
                    if half >> 8 != 0x47 && !(half >> 10 == 0x11 && half & 0x87 == 0x87) {
                        break half;
                    }
                };
            }
            code.copy_from_slice(bytemuck::cast_slice(&halves));
        } else {
            for word in &mut code[..10] {
                *word = loop {
                    let rows: &[Row] = if random.next() % 8 == 0 { &VFP[VFP.len() - 60..] } else { &ARM };
                    let row = &rows[random.next() as usize % rows.len()];
                    // Three conditions, so that some follow each other.
                    let condition = [14, 14, 0, 0, 0, 1, 12][random.next() as usize % 7];
                    let word = random.next() & !row.mask | row.expect;
                    let word = if row.mask >> 28 == 0 { word & 0x0FFF_FFFF | condition << 28 } else { word };
                    if is_plain(word) {
                        break word;
                    }
                };
            }
        }
        let state = random.state(if thumb { THUMB } else { 0 });
        for machine in [&mut ours, &mut reference] {
            machine.space.write_block(VAddr(CODE), bytemuck::cast_slice(&code));
            machine.state = state;
            machine.env.calls.clear();
            machine.monitor.clear(0);
        }
        ours.config.most_instructions = 1 + random.next() as usize % 12;
        let end = (0, CODE + if thumb { 26 } else { 44 });
        let data = cfg!(all(target_arch = "aarch64", unix)).then(|| ours.data());
        let mut left = 60;
        while ours.env.calls.last() != Some(&end) && left != 0 && ours.block().is_ok() {
            left -= 1;
        }
        // It ran into something unpredictable, or changed to big endian data in the middle.
        while reference.state.ctx.r[15] != ours.state.ctx.r[15] {
            let at = reference.state.ctx.r[15];
            assert_eq!(
                reference.interpret(),
                None,
                "{at:X}, not {:X}: {code:08X?} from {state:X?}",
                ours.state.ctx.r[15]
            );
        }
        let is_finished = ours.env.calls.last() == Some(&end);
        finished += usize::from(is_finished);
        assert_eq!(ours.state, reference.state, "{code:08X?} from {state:X?}");
        assert!(case % 64 != 0 || ours.data() == reference.data());
        #[cfg(all(target_arch = "aarch64", unix))]
        if let Some(data) = data
            && is_finished
            // The interpreter forgets the sign of what it takes for zero, and the processor does not.
            && (state.ctx.fpscr | ours.state.ctx.fpscr) & 1 << 24 == 0
        {
            let (mut state, data) = jit.run(&state, &data, ours.config.most_instructions);
            // The interpreter keeps the bits of FPSCR that mean nothing to dynarmic, and notes denormal numbers also
            // where they are not taken for zero (bit 7).
            let mut want = ours.state;
            want.ctx.fpscr &= 0xFFF7_001F;
            state.ctx.fpscr &= !(1 << 7);
            assert_eq!(state, want, "{code:08X?}");
            assert!(data == ours.data(), "{code:08X?} from {state:X?}");
        }
    }
    assert!(finished > 15_000, "{finished}");
}

/// What dynarmic has in `thumb16.inc`: undefined is what no row is for, and `udf`.
#[test]
fn thumb_has_the_instructions_of_dynarmic() {
    #[rustfmt::skip]
    const ROWS: [&str; 79] = [
        "00000...........", "00001...........", "00010...........", "0001100.........", "0001101.........",
        "0001110.........", "0001111.........", "00100...........", "00101...........", "00110...........",
        "00111...........", "0100000000......", "0100000001......", "0100000010......", "0100000011......",
        "0100000100......", "0100000101......", "0100000110......", "0100000111......", "0100001000......",
        "0100001001......", "0100001010......", "0100001011......", "0100001100......", "0100001101......",
        "0100001110......", "0100001111......", "01000100........", "01000101........", "01000110........",
        "01001...........", "0101000.........", "0101001.........", "0101010.........", "0101011.........",
        "0101100.........", "0101101.........", "0101110.........", "0101111.........", "01100...........",
        "01101...........", "01110...........", "01111...........", "10000...........", "10001...........",
        "10010...........", "10011...........", "10100...........", "10101...........", "101100000.......",
        "101100001.......", "1011111101000000", "1011111101010000", "1011111100100000", "1011111100110000",
        "1011111100010000", "10111111....0000", "10111111........", "1011001000......", "1011001001......",
        "1011001010......", "1011001011......", "1011010.........", "1011110.........", "101101100101.000",
        "10110110011.0...", "1011101000......", "1011101001......", "1011101011......", "10111110........",
        "11000...........", "11001...........", "010001110....000", "010001111....000", "1011.0.1........",
        "11011110........", "11011111........", "1101............", "11100...........",
    ];
    let matches = |row: &str, half: u16| {
        row.bytes().enumerate().all(|(n, bit)| bit == b'.' || (half >> (15 - n) & 1 != 0) == (bit == b'1'))
    };
    let mut machine = Machine::new();
    for half in 0..0xE800_u16 {
        machine.space.write(VAddr(CODE), half);
        machine.state = CpuState::default();
        machine.state.ctx.r[15] = CODE;
        machine.state.ctx.cpsr = THUMB;
        let known = half >> 8 != 0xDE && ROWS.iter().any(|row| matches(row, half));
        machine.config.most_instructions = 1;
        assert_eq!(machine.block() != Err(Exception::Undefined), known, "{half:04X}");
    }
}

#[test]
fn it_blocks() {
    // cmp r0, #0; ite eq; moveq r1, #1; movne r1, #2; adds r2, #1
    let code = [0x2800, 0xBF0C, 0x2101, 0x2102, 0x3201, 0xE7FE];
    for (r0, expected) in [(0, 1), (5, 2)] {
        let mut machine = Machine::thumb(&code).with(&[(0, r0)]);
        while machine.state.ctx.r[15] != CODE + 10 {
            machine.block().unwrap();
        }
        let ctx = &machine.state.ctx;
        assert_eq!((ctx.r[1], ctx.r[2]), (expected, 1));
        // `adds` is behind the block and sets the flags. The moves do not.
        assert_eq!(ctx.cpsr, THUMB | USER);
    }
    // The flags of the comparison are still there behind the moves.
    let code = [0x2800, 0xBF08, 0x2107, 0xE7FE]; // it eq
    let machine = Machine::thumb(&code).blocks(2);
    assert_eq!((machine.state.ctx.r[1], machine.state.ctx.cpsr), (7, THUMB | USER | 0x6000_0000));

    let of = |code: &[u16]| Machine::thumb(code).block();
    assert_eq!(of(&[0xBFF8]), unpredictable()); // it nv
    assert_eq!(of(&[0xBFEC]), unpredictable()); // ite al
    let inside = |half: u16| {
        // Of a block of two.
        let mut machine = Machine::thumb(&[0xBF04, half, 0x2000, 0xE7FE]);
        machine.state.ctx.cpsr |= 1 << 30;
        machine.config.most_instructions = 1;
        machine.block().and_then(|()| machine.block())
    };
    assert_eq!(inside(0x0008), unpredictable()); // lsls r0, r1, #0
    assert_eq!(inside(0x0048), Ok(()));
    assert_eq!(inside(0xE000), unpredictable()); // b, not the last
    assert_eq!(inside(0x4700), unpredictable()); // bx r0
    assert_eq!(inside(0xBF08), unpredictable()); // it
    assert_eq!(inside(0xD000), unpredictable()); // beq
    assert_eq!(inside(0xBE00), Err(Exception::Breakpoint));
    // These two do not look at the condition.
    for (half, exception) in [(0xBE00, Exception::Breakpoint), (0xBA80, Exception::Undefined)] {
        let mut machine = Machine::thumb(&[0xBF08, half, 0xE7FE]); // it eq, and Z is clear
        machine.block().unwrap();
        assert_eq!(machine.block(), Err(exception), "{half:04X}");
    }
}

#[test]
fn branches_that_came_with_thumb_2() {
    let go = |code: &[u16], r0: u32| {
        let machine = Machine::thumb(code).with(&[(0, r0)]).blocks(1);
        assert_eq!(machine.state.ctx.cpsr & 0x0600_FE20, THUMB);
        machine.state.ctx.r[15].wrapping_sub(CODE) as i32
    };
    // cbz r0, cbnz r0
    assert_eq!([go(&[0xB310], 0), go(&[0xB310], 9), go(&[0xB910], 0), go(&[0xB910], 9)], [72, 2, 2, 8]);
    // From clang -target thumbv7: b.w #+0x100000, b.w #-4, beq.w #+0x1000
    assert_eq!(go(&[0xF100, 0xB800], 0), 0x0010_0004);
    assert_eq!(go(&[0xF7FF, 0xBFFE], 0), 0);
    let mut machine = Machine::thumb(&[0xF001, 0x8000]);
    machine.state.ctx.cpsr |= 1 << 30;
    machine.block().unwrap();
    assert_eq!(machine.state.ctx.r[15], CODE + 0x1004);
    assert_eq!(Machine::thumb(&[0xF000, 0xE801]).block(), unpredictable()); // blx to half a word
}

#[test]
fn a_bl_may_lie_on_two_pages_and_its_halves_are_instructions() {
    let mut machine = Machine::thumb(&[]);
    machine.space.write(VAddr(DATA - 2), 0xF000_u16);
    machine.space.write(VAddr(DATA), 0xF802_u16);
    machine.state.ctx.r[15] = DATA - 2;
    machine.block().unwrap();
    assert_eq!((machine.state.ctx.r[15], machine.state.ctx.r[14]), (DATA + 6, DATA + 3));
    // Into the middle, and at the end of all there is.
    machine.state.ctx.r[14] = CODE;
    machine.state.ctx.r[15] = DATA;
    machine.block().unwrap();
    assert_eq!((machine.state.ctx.r[15], machine.state.ctx.r[14]), (CODE + 4, DATA + 3));
    let end = DATA + DATA_BYTES;
    machine.space.write(VAddr(end - 2), 0xF000_u16);
    machine.state.ctx.r[15] = end - 2;
    machine.block().unwrap();
    assert_eq!((machine.state.ctx.r[15], machine.state.ctx.r[14]), (end, end + 2));
    assert_eq!(machine.block(), Err(Exception::NoExecute));
}

#[test]
fn instructions_of_armv7() {
    let run = |word: u32, r1: u32| {
        let machine = Machine::arm(&[word, 0xEAFF_FFFE]).with(&[(0, 0x1234_5678), (1, r1), (2, 3), (3, 5)]).blocks(1);
        machine.state.ctx.r[0]
    };
    // Nothing comes of hints, barriers and preloads.
    for word in [0xE320_F002, 0xF57F_F05B, 0xF57F_F04F, 0xF5D1_F000, 0xF7D1_F002, 0xF712_FD87] {
        let after = Machine::arm(&[word, 0xEAFF_FFFE]).blocks(1).state;
        let mut expected = Machine::arm(&[]).state;
        expected.ctx.r[15] += 4;
        assert_eq!(after, expected);
    }
    // From clang -target armv7a.
    assert_eq!(run(0xE30A_0BCD, 0), 0xABCD); // movw r0, #0xABCD
    assert_eq!(run(0xE34A_0BCD, 0), 0xABCD_5678); // movt r0, #0xABCD
    assert_eq!(run(0xE7CB_021F, 0), 0x1234_5008); // bfc r0, #4, #8, which goes over 0x567
    assert_eq!(run(0xE7CB_0211, 0xFFAB), 0x1234_5AB8); // bfi r0, r1, #4, #8
    assert_eq!(run(0xE7E7_0251, 0xF80), 0xF8); // ubfx r0, r1, #4, #8
    assert_eq!(run(0xE7A7_0251, 0xF80), 0xFFFF_FFF8); // sbfx r0, r1, #4, #8
    assert_eq!(run(0xE6FF_0F31, 0x8000_0034), 0x2C00_0001); // rbit r0, r1
    assert_eq!(run(0xE060_3291, 2), !0); // mls r0, r1, r2, r3
    for (word, exception) in [
        (0xE710_F211, Exception::Undefined),     // sdiv r0, r1, r2
        (0xEEA0_0A81, Exception::Undefined),     // vfma.f32 s0, s1, s2
        (0xF200_0840, Exception::Undefined),     // vadd.i8 q0, q0, q0
        (0xE4B0_1000, Exception::Undefined),     // ldrt r1, [r0], #0
        (0xE1A0_0090, Exception::Undefined),     // nothing
        (0xF080_0000, Exception::Unpredictable), // the condition "never"
        (0xE090_F001, Exception::Unpredictable), // adds pc, r0, r1
        (0xF120_0070, Exception::Unpredictable), // bkpt with it
        (0xE120_0070, Exception::Breakpoint),
        (0x1120_0070, Exception::Breakpoint), // bkptne, and Z is clear
    ] {
        assert_eq!(Machine::arm(&[word]).block(), Err(exception), "{word:08X}");
    }
    assert_eq!(Machine::arm(&[0x0120_0070, 0xEAFF_FFFE]).blocks(1).state.ctx.r[15], CODE + 4); // bkpteq
}

/// Those of dynarmic, with the program and its data where there is memory here.
#[test]
fn dynarmic_thumb_tests() {
    type Registers<'a> = &'a [(usize, u32)];
    let cases: [(&[u16], Registers<'_>, Registers<'_>, u32); 7] = [
        (&[0x0088], &[(0, 1), (1, 2)], &[(0, 8), (1, 2), (15, 2)], 0x30), // lsls r0, r1, #2
        (&[0x07C8], &[(0, 1), (1, !0)], &[(0, 0x8000_0000), (1, !0), (15, 2)], 0xA000_0030), // lsls r0, r1, #31
        (&[0xBADC], &[(3, 0x1234_5678)], &[(3, 0x1234_5678), (4, 0x7856), (15, 2)], 0x30), // revsh r4, r3
        (&[0x69DB], &[(3, DATA + 0x678)], &[(3, 0x9796_9594), (15, 2)], 0x30), // ldr r3, [r3, #28]
        (&[0xF010, 0xEC3E], &[], &[(14, CODE + 5), (15, CODE + 0x10880)], 0x10), // blx +#67712
        (&[0xF039, 0xFA2A], &[], &[(14, CODE + 5), (15, CODE + 0x39458)], 0x30), // bl +#234584
        (&[0xF7FF, 0xFFE9], &[], &[(14, CODE + 5), (15, CODE - 42)], 0x30), // bl -#42
    ];
    for (code, before, after, cpsr) in cases {
        let mut program = code.to_vec();
        program.extend([0xE7FE; 2]);
        let mut machine = Machine::thumb(&program).with(before);
        machine.config.most_instructions = 1;
        machine.block().unwrap();
        for &(index, value) in after {
            let value = if index == 15 && value < 0x100 { CODE + value } else { value };
            assert_eq!(machine.state.ctx.r[index], value, "r{index} of {code:04X?}");
        }
        assert_eq!(machine.state.ctx.cpsr, cpsr, "{code:04X?}");
    }

    // muls r6, r1, r6; cmp r7, r10; adcs r3, r3; str r4, [sp, #708]; add r5, r2
    let mut machine = Machine::thumb(&[0x434E, 0x4557, 0x415B, 0x94B1, 0x4415, 0xE7FE]);
    machine.state.ctx.r = [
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
        CODE,
    ];
    let mut expected = machine.state.ctx.r;
    (expected[3], expected[5], expected[6], expected[15]) = (0x313E_C12D, 0xDA77_178D, 0x4904_B784, CODE + 10);
    let machine = machine.blocks(1);
    assert_eq!((machine.state.ctx.r, machine.state.ctx.cpsr), (expected, 0x3000_0030));
    assert_eq!(machine.space.read::<u32>(VAddr(DATA + 708)), 0x19CD_7783);

    // add r2, r5; lsls r5, r3, #25; pop {r2, r5, r6}; movs r6, #102; strb r1, [r6, #17]
    let machine = Machine::thumb(&[0x442A, 0x065D, 0xBC64, 0x2666, 0x7471, 0xE7FE]);
    let machine = machine.with(&[(3, 0x0DA0_CDB6), (5, 0x31D6_8AE1), (13, DATA + 0x6AD)]).blocks(1);
    let r = &machine.state.ctx.r;
    assert_eq!([r[2], r[5], r[6], r[13]], [0xB0AF_AEAD, 0xB4B3_B2B1, 0x66, DATA + 0x6B9]);
    assert_eq!(machine.state.ctx.cpsr, 0x2000_0030);
}

#[test]
fn dynarmic_arm_tests() {
    let run = |code: &[u32], registers: &[(usize, u32)]| {
        let mut code = code.to_vec();
        code.push(0xEAFF_FFFE);
        Machine::arm(&code).with(registers).blocks(1).state.ctx
    };
    // cmp pc, #55552; tst r12, r4, ror r4; mov r0, r7, lsr #13; cmp r1, #0x3E80000; adc r4, r5, #35328
    let ctx = run(
        &[0xE35F_0CD9, 0xE11C_0474, 0xE1A0_06A7, 0xE351_07FA, 0xE2A5_4C8A],
        &[(1, 0x267E_A626), (4, 0x4ECD_2D0D), (5, 0xCF89_B8C7), (7, 0x015E_2AA5), (12, 0x7754_47C0)],
    );
    assert_eq!([ctx.r[0], ctx.r[4], ctx.cpsr], [0xAF1, 0xCF8A_42C8, 0x2000_0010]);
    let ctx = run(&[0xE63D_BF59], &[(9, 0x1749_8000), (13, 0x2F7F_B1D4)]); // shsax r11, sp, r9
    assert_eq!([ctx.r[11], ctx.cpsr], [0x57BF_E48E, 0x10]);
    let ctx = run(&[0xE654_9F35], &[(4, 0x8ED3_8F4C), (5, 0x261D)]); // uasx r9, r4, r5
    assert_eq!([ctx.r[9], ctx.cpsr], [0xB4F0_8F4C, 0x0003_0010]);
    let ctx = run(&[0xE700_F211], &[(1, 0x8000_8000), (2, 0x8000_8000)]); // smuad r0, r1, r2
    assert_eq!([ctx.r[0], ctx.cpsr], [0x8000_0000, 0x0800_0010]);
    // movw sp, #41073; smmulr lr, sp, sp; shadd16ge r10, r7, lr; clrex; sxtahhi r8, r9, r9, ror #16
    let code = [0xE30A_D071, 0xE75E_FD3D, 0xA637_AF1E, 0xF57F_F01F, 0x86B9_8879, 0xEAFF_FFFE];
    let mut machine = Machine::arm(&code);
    while machine.state.ctx.r[15] != CODE + 20 {
        machine.block().unwrap();
    }

    // vmsr fpscr, r0; vcmp.f32 s16, s20; vmrs apsr_nzcv, fpscr; bx lr
    let mut machine = Machine::arm(&[0xEEE1_0A10, 0xEEB4_8A4A, 0xEEF1_FA10, 0xE12F_FF1E]);
    (machine.state.ctx.fpr[16], machine.state.ctx.fpr[20]) = (0xFF7F_FFFF, 0xFF7F_FFFF);
    machine.state.ctx.fpscr = 0x3EE2_2AC0;
    let machine = machine.with(&[(0, 0x6000_0000), (14, DATA + 1)]).blocks(2);
    let ctx = &machine.state.ctx;
    assert_eq!([ctx.r[15], ctx.cpsr, ctx.fpscr], [DATA, 0x6000_0030, 0x6000_0000]);

    // The thread registers, and a barrier.
    let mut machine = Machine::arm(&[0xEE1D_1F70, 0xEE1D_2F50, 0xEE0D_0F50, 0xEE07_0FBA, 0xEAFF_FFFE]);
    (machine.state.tls, machine.state.uprw) = (0xF00D, 0xCAFE);
    let machine = machine.with(&[(0, 0xAAAA)]).blocks(1);
    assert_eq!(machine.state.ctx.r[1..3], [0xF00D, 0xCAFE]);
    assert_eq!((machine.state.uprw, machine.interpreted), (0xAAAA, false));
}

#[test]
fn a_call_of_the_kernel_goes_on_behind_it() {
    let arm = Machine::arm(&[0xEF12_3456]).blocks(1);
    assert_eq!(arm.env.calls, [(0x3456, CODE + 4)]);
    let block = arm.translate(Location(CODE.into()));
    assert_eq!(block.insts[0].args[0], Some(Operand::Imm(0x12_3456)));
    assert_eq!(Machine::thumb(&[0xDF18]).blocks(1).env.calls, [(0x18, CODE + 2)]);
}

#[test]
fn a_write_of_the_pc_changes_to_thumb_as_configured() {
    for (interworks, expected) in [(true, (CODE + 0x100, THUMB | USER)), (false, (CODE + 0x100, USER))] {
        let mut machine = Machine::arm(&[0xE1A0_F00E]).with(&[(14, CODE + 0x101)]); // mov pc, lr
        machine.config.alu_interworks = interworks;
        let ctx = machine.blocks(1).state.ctx;
        assert_eq!((ctx.r[15], ctx.cpsr), expected);
        // In Thumb it never does.
        let mut machine = Machine::thumb(&[0x46F7]).with(&[(14, CODE + 0x100)]);
        machine.config.alu_interworks = interworks;
        let ctx = machine.blocks(1).state.ctx;
        assert_eq!((ctx.r[15], ctx.cpsr), (CODE + 0x100, THUMB | USER));
    }
}

#[test]
fn conditions_and_where_blocks_end() {
    let at = |offset: u32| Location((CODE + offset).into());
    // cmp r0, #0; addeq r1, r1, #1; addne r2, r2, #1; add r3, r3, #1; bne .-16
    let machine = Machine::arm(&[0xE350_0000, 0x0281_1001, 0x1282_2001, 0xE283_3001, 0x1AFF_FFFA]);
    let conditions = |block: &IrBlock| {
        let begins = block.insts.iter().filter_map(|inst| match inst.op {
            IrOp::CondBegin { cond } => Some(cond),
            _ => None,
        });
        begins.collect::<Vec<_>>()
    };
    let all = machine.translate(at(0));
    assert_eq!((all.condition, conditions(&all)), (None, vec![0, 1]));
    assert_eq!(all.terminal, Terminal::branch(1, at(0), at(20)));
    assert_eq!((all.ticks, &all.guest[..]), (5, &[(VAddr(CODE), 20)][..]));
    // At the start of a block the condition is that of the block, up to where it changes.
    let machine = Machine::arm(&[0x0281_1001, 0x0282_2001, 0xE283_3001, 0x0283_3001, 0x1283_3001, 0x0A00_0000]);
    let block = machine.translate(at(0));
    assert_eq!(block.condition, Some(Condition { cond: 0, failed: at(8), ticks: 2 }));
    assert_eq!((conditions(&block), &block.terminal), (vec![1], &Terminal::Next(at(28))));
    // A return has to leave the block: addne r1, r1, #1; bxeq lr
    let machine = Machine::arm(&[0xE281_1001, 0x012F_FF1E]);
    let block = machine.translate(at(0));
    assert_eq!((block.terminal.clone(), block.ticks, conditions(&block).len()), (Terminal::Next(at(4)), 1, 0));
    let block = machine.translate(at(4));
    assert_eq!(block.condition, Some(Condition { cond: 0, failed: at(8), ticks: 1 }));
    assert_eq!(block.terminal, Terminal::Return);

    // Where the direct translator takes over the block ends, but it has the first instruction in any case.
    let mut machine = Machine::arm(&[0xE350_0000; 1024]);
    machine.fastmem = true;
    let block = machine.translate(at(0));
    assert_eq!((block.terminal, block.ticks), (Terminal::Next(at(4)), 1));
    let big = at(0).with_big_endian(true);
    assert_eq!(machine.translate(big).guest, [(VAddr(CODE), machine.config.most_instructions as u32 * 4)]);
    machine.config.always_little_endian = true;
    assert_eq!(machine.translate(big).terminal, Terminal::Next(at(4).with_big_endian(true)));

    // One instruction, and the location behind it is that of a run.
    let step = machine.translate(at(0).with_single_step(true));
    assert_eq!((step.terminal, step.guest[0].1), (Terminal::Next(at(4)), 4));
    machine.space.write(VAddr(CODE), 0x0281_1001_u32);
    let step = machine.translate(at(0).with_single_step(true));
    assert_eq!((step.insts.len(), step.insts[0].op, step.terminal), (1, IrOp::Interpret, Terminal::Dynamic));

    // The end of memory is a block of its own.
    machine.fastmem = false;
    let end = 3 * PAGE_SIZE;
    machine.space.write(VAddr(CODE + end - 4), 0xE350_0000_u32);
    assert_eq!(machine.translate(at(end - 4)).terminal, Terminal::Next(at(end)));
    let nothing = machine.translate(at(end));
    assert_eq!((nothing.insts.len(), &nothing.guest[..]), (1, &[(VAddr(CODE + end), 4)][..]));
}

#[test]
fn flags_that_nobody_looks_at_are_not_made() {
    // Eight `adds`-like logic instructions, of which only the last counts.
    let machine = Machine::thumb(&[0x4008, 0x4048, 0x4308, 0x4388, 0x43C8, 0x4008, 0x4048, 0x4308, 0xE7FE]);
    let block = machine.translate(machine.here());
    assert_eq!(block.insts.iter().filter(|inst| inst.op == IrOp::SetNz).count(), 1);
}

#[test]
fn setend_makes_another_location() {
    // setend be; ldr r0, [r1]; ldrh r2, [r1]; strh r2, [r1, #4]; setend le
    let machine =
        Machine::thumb(&[0xB658, 0x6808, 0x880A, 0x808A, 0xB650, 0xB650, 0xE7FE]).with(&[(1, DATA)]).blocks(3);
    let ctx = &machine.state.ctx;
    assert_eq!([ctx.r[0], ctx.r[2], ctx.r[15], ctx.cpsr], [0x0001_0203, 1, CODE + 12, THUMB | USER]);
    assert_eq!(machine.space.read::<u32>(VAddr(DATA + 4)), 0x0706_0100);
}
