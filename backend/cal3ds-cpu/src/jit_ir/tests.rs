// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-ir-regalloc`: tests. Random blocks are run here as they are, after the passes, and with their values in
//! the places they were given, in a model of the host's registers. What the code does is tested on arm64 only.

use super::*;
use crate::jit_asm::abi;
use crate::jit_direct::{Config, Guest};
use crate::jit_runtime::SlowAccesses;
use cal3ds_mem::{GuestMemory, PageTable};
use std::hash::{DefaultHasher, Hash, Hasher};

#[cfg(all(target_arch = "aarch64", unix))]
mod running;

/// SplitMix64.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ z >> 31) as u32
    }
    fn below(&mut self, end: usize) -> usize {
        self.next() as usize % end
    }
    fn bit(&mut self) -> bool {
        self.next() & 1 != 0
    }
    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

const HERE: Location = Location(0x10_0000);

#[derive(Default)]
struct Steps(Vec<Inst>);
impl Steps {
    fn op(&mut self, op: IrOp, args: &[Operand]) -> Operand {
        let mut all = [None; 4];
        for (to, from) in all.iter_mut().zip(args) {
            *to = Some(*from);
        }
        self.0.push(Inst { op, args: all });
        Operand::Value(ValueId(self.0.len() as u32 - 1))
    }
    fn r(&mut self, r: u8) -> Operand {
        self.op(IrOp::GetReg, &[Operand::Reg(r)])
    }
    fn set(&mut self, r: u8, value: Operand) {
        self.op(IrOp::SetReg, &[Operand::Reg(r), value]);
    }
    fn add(&mut self, a: Operand, b: u64) -> Operand {
        self.op(ADD, &[a, imm(b)])
    }
    fn block(self) -> IrBlock {
        IrBlock {
            location: HERE,
            condition: None,
            insts: self.0,
            terminal: Terminal::Dynamic,
            ticks: 1,
            guest: vec![(HERE.pc(), 4)],
        }
    }
    fn optimized(self) -> Vec<Inst> {
        let mut block = self.block();
        optimize(&mut block);
        block.insts
    }
}
fn imm(value: u64) -> Operand {
    Operand::Imm(value)
}
const ADD: IrOp = IrOp::Add { carry: false, flags: false };
const ADDS: IrOp = IrOp::Add { carry: false, flags: true };
const LOAD: IrOp = IrOp::Load { log2: 2, exclusive: false };
const STORE: IrOp = IrOp::Store { log2: 2, exclusive: false };

fn ops(insts: &[Inst]) -> Vec<IrOp> {
    insts.iter().map(|inst| inst.op).collect()
}

/// Nothing writes the 64 KiB from here on.
const CONSTANTS: u32 = 0x5000_0000;
struct Constants;
impl Guest for Constants {
    fn read_code(&self, _: VAddr) -> Option<u32> {
        None
    }
    fn read_only_word(&self, addr: VAddr) -> Option<u32> {
        assert!(addr.0.is_multiple_of(4));
        (addr.0 >> 16 == CONSTANTS >> 16).then(|| constant(addr.0))
    }
    fn is_known(&self, _: Location) -> bool {
        false
    }
    fn is_checked(&self, _: VAddr) -> bool {
        false
    }
}
fn constant(addr: u32) -> u32 {
    (addr & !3).wrapping_mul(0x9E37_79B1)
}

fn with_context<T>(
    guard_size: u64,
    fastmem: bool,
    slow: &[(Location, u32)],
    f: impl FnOnce(&TranslateContext<'_>) -> T,
) -> T {
    let space = GuestMemory::new(false).unwrap().space(&PageTable::new());
    f(&TranslateContext {
        config: &Config { guard_size, ..Config::default() },
        guest: &Constants,
        space: &space,
        fastmem,
        slow_accesses: &SlowAccesses::from_iter(slow.iter().copied()),
    })
}

fn hash(of: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    of.hash(&mut hasher);
    hasher.finish()
}

const HOST: u64 = 1 << 40;

/// A host that has the guest's registers where the code has them. What an operation makes of numbers is a hash where the
/// passes have no business knowing it.
#[derive(Clone, PartialEq, Debug)]
struct Model {
    x: [u64; 32],
    v: [u64; 32],
    /// The S registers that have no place in the host.
    others: [u32; 64],
    nzcv: u32,
    ge: u32,
    memory: Vec<u8>,
    fpscr_nzcv: u32,
    /// All that was noted in the floating point status.
    status: u64,
    /// Everything else that anyone may see, in order.
    seen: u64,
}

impl Model {
    fn new(random: &mut Random) -> Self {
        let mut word = || u64::from(random.next());
        let mut model = Self {
            x: [0; 32],
            v: std::array::from_fn(|_| word()),
            others: std::array::from_fn(|_| word() as u32),
            nzcv: word() as u32 & 0xF000_0000,
            ge: word() as u32,
            memory: (0..4096).map(|_| word() as u8).collect(),
            fpscr_nzcv: 0,
            status: 0,
            seen: 0,
        };
        for r in abi::GUEST_GPR {
            model.x[r as usize] = word();
        }
        model
    }
    /// What is left of it when the block is done.
    fn result(mut self) -> Self {
        let x = self.x;
        self.x = [0; 32];
        for r in abi::GUEST_GPR {
            self.x[r as usize] = x[r as usize] as u32 as u64;
        }
        self.v = std::array::from_fn(|s| if s < 24 { self.single(s).into() } else { 0 });
        self
    }
    fn single(&self, s: usize) -> u32 {
        if s < 24 { self.v[abi::guest_fpr(s as u8) as usize] as u32 } else { self.others[s] }
    }
    fn set_single(&mut self, s: usize, value: u32) {
        if s < 24 {
            self.v[abi::guest_fpr(s as u8) as usize] = value.into();
        } else {
            self.others[s] = value;
        }
    }
    fn holds(&self, cond: u8) -> bool {
        let bit = |n: u32| self.nzcv >> n & 1 != 0;
        let (n, z, c, v) = (bit(31), bit(30), bit(29), bit(28));
        let holds = [z, c, n, v, c && !z, n == v, !z && n == v][cond as usize / 2];
        holds == cond.is_multiple_of(2)
    }
    fn load(&self, addr: u32, log2: u8) -> u64 {
        (0..1 << log2).fold(0, |all, n| {
            let addr = addr.wrapping_add(n);
            let byte = match addr >> 16 == CONSTANTS >> 16 {
                true => constant(addr).to_le_bytes()[addr as usize % 4],
                false => self.memory[addr as usize % 4096],
            };
            all | u64::from(byte) << (8 * n)
        })
    }
    fn store(&mut self, addr: u32, log2: u8, value: u64) {
        for n in 0..1 << log2 {
            self.memory[addr.wrapping_add(n) as usize % 4096] = (value >> (8 * n)) as u8;
        }
    }

    fn run(mut self, insts: &[Inst], places: Option<&[Place]>) -> Self {
        let mut spill = [0; 64];
        let mut values = vec![0; insts.len()];
        let mut skips = false;
        for (at, inst) in insts.iter().enumerate() {
            if inst.op == IrOp::CondEnd {
                skips = false;
            }
            if skips {
                continue;
            }
            let args = inst.args.map(|arg| match arg {
                None => 0,
                Some(Operand::Imm(value)) => value,
                Some(Operand::Reg(r) | Operand::Fp(r)) => r.into(),
                Some(Operand::Value(ValueId(id))) => match places.map(|places| places[id as usize]) {
                    None => values[id as usize],
                    Some(Place::X(x)) => self.x[x as usize],
                    Some(Place::V(v)) => self.v[v as usize],
                    Some(Place::Spill(slot)) => spill[slot as usize],
                },
            });
            if let IrOp::CondBegin { cond } = inst.op {
                skips = !self.holds(cond);
                continue;
            }
            let Some(value) = self.step(inst, args) else { continue };
            values[at] = value;
            let is_this = Some(Operand::Value(ValueId(at as u32)));
            match places {
                Some(places) if insts[at..].iter().any(|inst| inst.args.contains(&is_this)) => match places[at] {
                    Place::X(x) => {
                        assert!(x < 6 || abi::GUEST_GPR.contains(&x));
                        self.x[x as usize] = value;
                    }
                    Place::V(v) => {
                        assert!((3..8).contains(&v) || (0..24).any(|s| abi::guest_fpr(s) == v));
                        self.v[v as usize] = value;
                    }
                    Place::Spill(slot) => spill[slot as usize] = value,
                },
                _ => {}
            }
        }
        self.result()
    }

    /// The result, if there is one.
    fn step(&mut self, inst: &Inst, args: [u64; 4]) -> Option<u64> {
        use IrOp::*;
        let [a, b, c, _] = args;
        let (wa, wb) = (a as u32, b as u32);
        let carry = self.nzcv >> 29 & 1;
        let any = hash((format!("{:?}", inst.op), args));
        let narrow = any as u32 as u64;
        let sized = |double: bool| if double { any } else { narrow };
        let signed = |signed: bool, a: u32| if signed { a as i32 as i128 } else { a as i128 };
        Some(match inst.op {
            GetReg => self.x[abi::GUEST_GPR[a as usize] as usize] as u32 as u64,
            SetReg if a == 15 => {
                self.seen = hash((self.seen, wb));
                return None;
            }
            SetReg => {
                self.x[abi::GUEST_GPR[a as usize] as usize] = wb.into();
                return None;
            }
            GetFp { double: false } => self.single(a as usize).into(),
            GetFp { double: true } => {
                u64::from(self.single(2 * a as usize)) | u64::from(self.single(2 * a as usize + 1)) << 32
            }
            SetFp { double } => {
                if double {
                    self.set_single(2 * a as usize, wb);
                    self.set_single(2 * a as usize + 1, (b >> 32) as u32);
                } else {
                    self.set_single(a as usize, wb);
                }
                return None;
            }
            GetCpsr => u64::from(hash((self.nzcv, self.ge)) as u32),
            SetNzcv => {
                self.nzcv = wa & 0xF000_0000;
                return None;
            }
            SetNzcvq | SetCpsr => {
                self.nzcv = wa & 0xF000_0000;
                self.seen = hash((self.seen, wa));
                if inst.op == SetCpsr {
                    self.ge = narrow as u32;
                }
                return None;
            }
            SetNz => {
                self.nzcv = self.nzcv & 0x3000_0000 | wa & 1 << 31 | u32::from(wa == 0) << 30;
                return None;
            }
            SetC => {
                self.nzcv = self.nzcv & !(1 << 29) | (wa & 1) << 29;
                return None;
            }
            GetC => carry.into(),
            GetGe => self.ge.into(),
            SetGeBytes => {
                self.ge = wa;
                return None;
            }
            SetGe | SetGeFromCpsr => {
                self.ge = narrow as u32;
                return None;
            }
            Add { carry: with, flags } | Sub { carry: with, flags } => {
                let subtract = matches!(inst.op, Sub { .. });
                let b = if subtract { !wb } else { wb };
                let c = if with { carry } else { subtract.into() };
                let wide = u64::from(wa) + u64::from(b) + u64::from(c);
                let r = wide as u32;
                if flags {
                    let v = (wa ^ r) & (b ^ r);
                    self.nzcv = r & 1 << 31 | u32::from(r == 0) << 30 | ((wide >> 32) as u32) << 29 | v >> 31 << 28;
                }
                r.into()
            }
            Mul { long, signed: s } => {
                (signed(s, wa) * signed(s, wb)) as u64 >> if long { 32 } else { 0 } & 0xFFFF_FFFF
            }
            MulLong { signed: s } => (signed(s, wa) * signed(s, wb)) as u64,
            And => (wa & wb).into(),
            Or => (wa | wb).into(),
            Xor => (wa ^ wb).into(),
            AndNot => (wa & !wb).into(),
            Shift { kind, carry_out } => {
                let (mut value, mut c) = (wa, carry);
                for _ in 0..if kind == ShiftKind::Rrx { 1 } else { b & 0xFF } {
                    (value, c) = match kind {
                        ShiftKind::Lsl => (value << 1, value >> 31),
                        ShiftKind::Lsr => (value >> 1, value & 1),
                        ShiftKind::Asr => ((value as i32 >> 1) as u32, value & 1),
                        ShiftKind::Ror => (value.rotate_right(1), value & 1),
                        ShiftKind::Rrx => (value >> 1 | carry << 31, value & 1),
                    };
                }
                if carry_out {
                    self.nzcv = self.nzcv & !(1 << 29) | c << 29;
                }
                value.into()
            }
            ShiftLong { kind } => (0..b & 0xFF).fold(a, |value, _| match kind {
                ShiftKind::Lsl => value << 1,
                ShiftKind::Lsr => value >> 1,
                ShiftKind::Asr => value >> 1 | value & 1 << 63,
                _ => value.rotate_right(1),
            }),
            ExtendByte { signed } => u64::from(if signed { (wa << 24) as i32 >> 24 } else { wa as i32 & 0xFF } as u32),
            ExtendHalf { signed } => {
                u64::from(if signed { (wa << 16) as i32 >> 16 } else { wa as i32 & 0xFFFF } as u32)
            }
            ByteReverse => u64::from(wa << 24 | (wa & 0xFF00) << 8 | wa >> 8 & 0xFF00 | wa >> 24),
            HalfReverse => u64::from((wa & 0x00FF_00FF) << 8 | wa >> 8 & 0x00FF_00FF),
            ByteReverseLong => u64::from_be_bytes(a.to_le_bytes()),
            CountLeadingZeros => (0..32).take_while(|n| wa << n >> 31 == 0).count() as u64,
            IsZero { wide } => (if wide { a } else { wa.into() } == 0).into(),
            Bit => a >> (b & 63) & 1,
            LowWord => wa.into(),
            HighWord => a >> 32,
            Widen { signed: s } => signed(s, wa) as u64,
            Pack => u64::from(wa) | b << 32,
            AddLong => (u128::from(a) + u128::from(b)) as u64,
            SubLong => (u128::from(a) + u128::from(!b) + 1) as u64,
            Divide { signed: s } => match (signed(s, wa), signed(s, wb)) {
                (_, 0) => 0,
                (a, b) => (a / b) as u32 as u64,
            },
            Choose { cond, wide } => {
                let value = if self.holds(cond) { a } else { b };
                if wide { value } else { value as u32 as u64 }
            }
            // The same whether GE is wanted or not
            PackedAddGe { half, signed, subtract } => {
                self.ge = hash((any, 0)) as u32;
                let op = PackedAdd { half, signed, saturate: false, halving: false, subtract };
                hash((format!("{op:?}"), args)) as u32 as u64
            }
            PackedExchange { halving, .. } => {
                if !halving {
                    self.ge = hash((any, 0)) as u32;
                }
                narrow
            }
            Load { log2, exclusive: false } | LoadOrdered { log2 } => self.load(wa, log2),
            Store { log2, exclusive: false } | StoreOrdered { log2 } => {
                self.store(wa, log2, b);
                return None;
            }
            HostAddress => HOST + u64::from(wa),
            LoadAt { log2 } => self.load(self.guest_address(a, b, log2), log2),
            StoreAt { log2 } => {
                self.store(self.guest_address(a, b, log2), log2, c);
                return None;
            }
            FpUnary { op, double } if op != self::FpUnary::Sqrt => sized(double),
            FpCompare { .. } => {
                self.fpscr_nzcv = narrow as u32 & 0xF000_0000;
                self.status = hash((self.status, any));
                return None;
            }
            FpBinary { double, .. } | FpUnary { double, .. } | FpMulAdd { double, .. } | FpRound { double, .. } => {
                self.status = hash((self.status, any));
                sized(double)
            }
            FpConvert { to, .. } => {
                self.status = hash((self.status, any));
                sized(to == FpType::F64)
            }
            GetFpscrNzcv => self.fpscr_nzcv.into(),
            GetFpscr => u64::from(self.fpscr_nzcv | self.status as u32 & 0xFF),
            // They look at everything, and change it
            Svc | Interpret | Raise(_) => {
                let state = self.clone().result();
                self.seen = hash((
                    any,
                    state.x,
                    state.v,
                    state.others,
                    state.nzcv,
                    state.ge,
                    state.memory,
                    state.status,
                    self.seen,
                ));
                self.x[abi::GUEST_GPR[1] as usize] = narrow;
                self.set_single(2, narrow as u32);
                self.set_single(24, narrow as u32);
                (self.nzcv, self.ge) = (narrow as u32 & 0xF000_0000, narrow as u32);
                return None;
            }
            CondEnd => return None,
            Saturate { .. } | PackedAdd { .. } | Select | AbsoluteDifferences | Overflow { .. } | CoprocessorRead => {
                narrow
            }
            _ => {
                self.seen = hash((self.seen, any));
                narrow
            }
        })
    }
    fn guest_address(&self, host: u64, distance: u64, log2: u8) -> u32 {
        // It has to be in the guest's address space or in what is empty behind it, for the host to fault
        let address = host + distance - HOST;
        assert!(address + (1 << log2) <= (1 << 32) + 4096);
        assert!(distance.is_multiple_of(1 << log2) || distance < 256);
        address as u32
    }
}

/// Values that may be used from here on, of 32 bits and of 64.
#[derive(Default)]
struct Values([Vec<Operand>; 2]);
impl Values {
    fn any(&self, wide: bool, random: &mut Random) -> Operand {
        let all = &self.0[usize::from(wide)];
        match random.below(5) {
            0 => {
                let small = random.of(&[0, 1, 4, 8, 32, 255, 0xFFFF_FFFF, 0x8000_0000]);
                imm(if wide && random.bit() { small << 32 } else { small })
            }
            1 => imm((CONSTANTS + random.next() % 64).into()),
            2 | 3 if all.len() > 3 => all[all.len() - 1 - random.below(3)],
            _ if !all.is_empty() => random.of(all),
            _ => imm(random.next().into()),
        }
    }
}

fn random_block(random: &mut Random) -> Vec<Inst> {
    const R: [u8; 6] = [0, 1, 2, 3, 13, 14];
    let kind = |random: &mut Random| random.of(&[ShiftKind::Lsl, ShiftKind::Lsr, ShiftKind::Asr, ShiftKind::Ror]);
    let mut steps = Steps::default();
    let mut values = Values::default();
    let mut conditional = false;
    for _ in 0..8 + random.below(70) {
        use IrOp::*;
        let (p, q) = (random.bit(), random.bit());
        let log2 = random.below(4) as u8;
        // Whether it has a result, and of 64 bits; and which arguments of 64 bits it takes
        let (op, result, args): (IrOp, Option<bool>, &[bool]) = match random.below(64) {
            0..=6 => {
                let value = steps.r(random.of(&R));
                values.0[0].push(value);
                continue;
            }
            7..=13 => {
                let value = values.any(false, random);
                steps.set(random.of(&R), value);
                continue;
            }
            14..=17 => {
                let n = if p { random.of(&[0, 1, 11, 12]) } else { random.of(&[0, 1, 2, 3, 23, 24]) };
                let value = steps.op(GetFp { double: p }, &[Operand::Fp(n)]);
                values.0[usize::from(p)].push(value);
                continue;
            }
            18..=21 => {
                let n = if p { random.of(&[0, 1, 11, 12]) } else { random.of(&[0, 1, 2, 3, 23, 24]) };
                let value = values.any(p, random);
                steps.op(SetFp { double: p }, &[Operand::Fp(n), value]);
                continue;
            }
            // Fields of a structure
            22..=27 => {
                let base = values.any(false, random);
                let mut offset = u64::from(random.next() % 64) << random.below(8);
                if random.below(8) == 0 {
                    offset = offset.wrapping_neg() & 0xFFFF_FFFF;
                }
                let at = steps.add(base, offset);
                if p {
                    let value = steps.op(Load { log2, exclusive: false }, &[at]);
                    values.0[usize::from(log2 == 3)].push(value);
                } else {
                    let value = values.any(log2 == 3, random);
                    steps.op(Store { log2, exclusive: false }, &[at, value]);
                }
                continue;
            }
            28 | 29 => {
                values = Values::default();
                conditional = !conditional;
                steps.op(if conditional { CondBegin { cond: random.below(14) as u8 } } else { CondEnd }, &[]);
                continue;
            }
            30 if !conditional => {
                values = Values::default();
                (random.of(&[Svc, Interpret]), None, &[])
            }
            31 if p => {
                let value = values.any(true, random);
                let bit = steps.op(Bit, &[value, imm(31)]);
                steps.op(SetC, &[bit]);
                continue;
            }
            31 => (random.of(&[SetNzcv, SetNzcvq, SetCpsr, SetNz]), None, &[false]),
            32 => (random.of(&[SetGe, SetGeBytes, SetGeFromCpsr]), None, &[false]),
            33 => (random.of(&[GetC, GetGe, GetCpsr, GetFpscr, GetFpscrNzcv]), Some(false), &[]),
            34..=37 => (Add { carry: p && q, flags: q }, Some(false), &[false, false]),
            38 | 39 => (Sub { carry: p && q, flags: p }, Some(false), &[false, false]),
            40 => (Mul { long: p, signed: q }, Some(false), &[false, false]),
            41..=43 => (random.of(&[And, Or, Xor, AndNot]), Some(false), &[false, false]),
            44 | 45 => (Shift { kind: kind(random), carry_out: p }, Some(false), &[false, false]),
            46 => (Shift { kind: ShiftKind::Rrx, carry_out: p }, Some(false), &[false]),
            47 => (
                random.of(&[
                    ByteReverse,
                    HalfReverse,
                    CountLeadingZeros,
                    IsZero { wide: false },
                    ExtendByte { signed: p },
                    ExtendHalf { signed: p },
                ]),
                Some(false),
                &[false],
            ),
            48 => (random.of(&[Divide { signed: p }, Overflow { subtract: p }]), Some(false), &[false, false]),
            49 => (random.of(&[MulLong { signed: p }, Pack]), Some(true), &[false, false]),
            50 => (random.of(&[AddLong, SubLong]), Some(true), &[true, true]),
            51 => (random.of(&[LowWord, HighWord, IsZero { wide: true }]), Some(false), &[true]),
            52 => (ShiftLong { kind: kind(random) }, Some(true), &[true, false]),
            53 => (Bit, Some(false), &[true, false]),
            54 => (Widen { signed: p }, Some(true), &[false]),
            55 => (Choose { cond: random.below(14) as u8, wide: false }, Some(false), &[false, false]),
            56 => (PackedAddGe { half: p, signed: q, subtract: false }, Some(false), &[false, false]),
            57 => (PackedExchange { signed: true, halving: p, subtract_low: q }, Some(false), &[false, false]),
            58 => (self::IrOp::FpBinary { op: super::FpBinary::Add, double: false }, Some(false), &[false, false]),
            59 => (self::IrOp::FpBinary { op: super::FpBinary::Mul, double: true }, Some(true), &[true, true]),
            60 => {
                let op = random.of(&[super::FpUnary::Neg, super::FpUnary::Sqrt]);
                (self::IrOp::FpUnary { op, double: false }, Some(false), &[false])
            }
            61 => (FpCompare { double: false, signal: p }, None, &[false, false]),
            62 => (random.of(&[LoadOrdered { log2: 2 }, Load { log2: 2, exclusive: p }]), Some(false), &[false]),
            _ => (
                random.of(&[SaturatedAdd { subtract: p }, Store { log2: 2, exclusive: true }]),
                Some(false),
                &[false, false],
            ),
        };
        let args: Vec<_> = args.iter().map(|wide| values.any(*wide, random)).collect();
        let value = steps.op(op, &args);
        if let Some(wide) = result {
            values.0[usize::from(wide)].push(value);
        }
    }
    if conditional {
        steps.op(IrOp::CondEnd, &[]);
    }
    steps.0
}

/// No value may be used on the other side of what divides a block.
fn check_regions(insts: &[Inst]) {
    let mut region = 0;
    for (at, inst) in insts.iter().enumerate() {
        for arg in inst.args.into_iter().flatten() {
            if let Operand::Value(ValueId(id)) = arg {
                assert!((region..at).contains(&(id as usize)), "{at}: {insts:#?}");
            }
        }
        if let IrOp::CondBegin { .. } | IrOp::CondEnd | IrOp::Svc | IrOp::Interpret | IrOp::Raise(_) = inst.op {
            region = at + 1;
        }
    }
}

/// As one line for each instruction.
fn show(insts: &[Inst]) -> String {
    let line = |(at, inst): (usize, &Inst)| {
        let args: Vec<_> = inst.args.iter().flatten().map(|arg| format!("{arg:?}")).collect();
        format!("{at}: {:?} {}\n", inst.op, args.join(", "))
    };
    insts.iter().enumerate().map(line).collect()
}

/// Leaves out what is not needed for a block to be wrong.
fn shrink(mut insts: Vec<Inst>, is_wrong: impl Fn(&[Inst]) -> bool) -> Vec<Inst> {
    let mut at = insts.len();
    while at != 0 {
        at -= 1;
        if matches!(insts[at].op, IrOp::CondBegin { .. } | IrOp::CondEnd) {
            continue;
        }
        let mut fewer = insts.clone();
        fewer.remove(at);
        for arg in fewer.iter_mut().flat_map(|inst| &mut inst.args).flatten() {
            match arg {
                Operand::Value(ValueId(id)) if *id as usize == at => *arg = imm(1),
                Operand::Value(ValueId(id)) if *id as usize > at => *id -= 1,
                _ => {}
            }
        }
        if is_wrong(&fewer) {
            insts = fewer;
        }
    }
    insts
}

#[test]
fn random_blocks_stay_what_they_are() {
    with_context(4096, true, &[], random_blocks);
}
fn random_blocks(cx: &TranslateContext<'_>) {
    let mut random = Random(1);
    let (mut before, mut after, mut shared, mut folded, mut spilled) = (0, 0, 0, 0, 0);
    for case in 0..40_000 {
        let insts = random_block(&mut random);
        check_regions(&insts);
        // Some accesses have faulted before
        let slow_accesses = SlowAccesses::from_iter((0..random.below(4)).map(|_| (HERE, random.next() % 8)));
        let cx = TranslateContext { slow_accesses: &slow_accesses, ..*cx };
        let optimized = |insts: &[Inst]| {
            let mut block = Steps(insts.to_vec()).block();
            let constants = match case % 4 {
                0 => {
                    optimize(&mut block);
                    Vec::new()
                }
                _ => optimize_for(&cx, &mut block),
            };
            (block.insts, constants)
        };
        let (short, constants) = optimized(&insts);
        check_regions(&short);
        assert!(constants.iter().enumerate().all(|(n, addr)| !constants[..n].contains(addr)));
        folded += constants.len();
        before += insts.len();
        after += short.len();
        shared += short.iter().filter(|inst| inst.op == IrOp::HostAddress).count();

        for _ in 0..2 {
            let model = Model::new(&mut random);
            let plain = |insts: &[Inst]| model.clone().run(insts, None);
            if plain(&short) != plain(&insts) {
                let insts = shrink(insts, |insts| plain(&optimized(insts).0) != plain(insts));
                panic!("{case}:\n{}became\n{}", show(&insts), show(&optimized(&insts).0));
            }
            for insts in [&insts, &short] {
                let places = |insts: &[Inst]| allocate(&Steps(insts.to_vec()).block());
                spilled += places(insts).iter().filter(|place| matches!(place, Place::Spill(_))).count();
                let placed = |insts: &[Inst]| model.clone().run(insts, Some(&places(insts)));
                if placed(insts) != plain(insts) {
                    let insts = shrink(insts.clone(), |insts| placed(insts) != plain(insts));
                    panic!("{case}:\n{}in {:?}", show(&insts), places(&insts));
                }
            }
        }
    }
    println!("{before} became {after}, {shared} shared, {folded} folded, {spilled} spilled");
    assert!(after < before * 9 / 10 && shared > 500 && folded > 300 && spilled > 1000);
}

#[test]
fn registers_are_read_and_written_once() {
    let mut steps = Steps::default();
    let a = steps.r(0);
    let b = steps.add(a, 1);
    steps.set(0, b);
    let c = steps.r(0);
    let d = steps.add(c, 2);
    steps.set(0, d);
    assert_eq!(
        steps.optimized(),
        [
            Inst { op: IrOp::GetReg, args: [Some(Operand::Reg(0)), None, None, None] },
            Inst { op: ADD, args: [Some(Operand::Value(ValueId(0))), Some(imm(3)), None, None] },
            Inst { op: IrOp::SetReg, args: [Some(Operand::Reg(0)), Some(Operand::Value(ValueId(1))), None, None] },
        ]
    );

    // A half of a double is no part of what is known of the double
    let mut steps = Steps::default();
    let (single, double) = (IrOp::SetFp { double: false }, IrOp::SetFp { double: true });
    steps.op(double, &[Operand::Fp(0), imm(1)]);
    steps.op(single, &[Operand::Fp(1), imm(2)]);
    let value = steps.op(IrOp::GetFp { double: true }, &[Operand::Fp(0)]);
    steps.op(double, &[Operand::Fp(1), value]);
    steps.op(double, &[Operand::Fp(1), imm(3)]);
    assert_eq!(ops(&steps.optimized()), [double, single, double]);
}

#[test]
fn flags_nobody_looks_at_are_not_made() {
    let mut steps = Steps::default();
    let a = steps.r(0);
    let b = steps.op(ADDS, &[a, imm(1)]);
    let c = steps.op(ADDS, &[b, imm(1)]);
    steps.set(0, c);
    // The sum before is not looked into where flags are made of this one
    assert_eq!(ops(&steps.optimized()), [IrOp::GetReg, ADD, ADDS, IrOp::SetReg]);

    // Those before a condition are looked at behind its end, where they may still be there
    let mut steps = Steps::default();
    let flags = |steps: &mut Steps| {
        let a = steps.r(0);
        steps.op(ADDS, &[a, imm(1)]);
    };
    flags(&mut steps);
    steps.op(IrOp::CondBegin { cond: 0 }, &[]);
    flags(&mut steps);
    steps.op(IrOp::CondEnd, &[]);
    let before = steps.0.clone();
    assert_eq!(steps.optimized(), before);
}

/// `vcmp`, then `vmrs apsr_nzcv, fpscr`. The status that the comparison raises stays, whoever wants the flags.
#[test]
fn flags_of_a_comparison_go_without_the_status() {
    let compare = IrOp::FpCompare { double: false, signal: false };
    let mut steps = Steps::default();
    steps.op(compare, &[imm(0), imm(0)]);
    let all = steps.op(IrOp::GetFpscr, &[]);
    steps.op(IrOp::SetNzcv, &[all]);
    steps.op(IrOp::SetNzcv, &[imm(0)]);
    steps.op(compare, &[imm(0), imm(1)]);
    let all = steps.op(IrOp::GetFpscr, &[]);
    steps.op(IrOp::SetNzcv, &[all]);
    assert_eq!(ops(&steps.optimized()), [compare, compare, IrOp::GetFpscrNzcv, IrOp::SetNzcv]);

    let mut steps = Steps::default();
    let all = steps.op(IrOp::GetFpscr, &[]);
    steps.op(IrOp::SetNzcv, &[all]);
    steps.set(0, all);
    let before = steps.0.clone();
    assert_eq!(steps.optimized(), before);
}

/// An operation of floating point numbers raises flags also where nobody wants its result.
#[test]
fn what_raises_a_status_stays() {
    let mut steps = Steps::default();
    let divide = IrOp::FpBinary { op: FpBinary::Div, double: false };
    let convert = IrOp::FpConvert { from: FpType::F64, to: FpType::F32, toward_zero: false };
    let sqrt = IrOp::FpUnary { op: FpUnary::Sqrt, double: false };
    steps.op(divide, &[imm(0), imm(0)]);
    steps.op(convert, &[imm(1)]);
    steps.op(sqrt, &[imm(1)]);
    steps.op(IrOp::FpUnary { op: FpUnary::Neg, double: false }, &[imm(1)]);
    steps.op(LOAD, &[imm(0)]);
    steps.op(IrOp::Load { log2: 2, exclusive: true }, &[imm(0)]);
    assert_eq!(ops(&steps.optimized()), [divide, convert, sqrt, IrOp::Load { log2: 2, exclusive: true }]);
}

#[test]
fn words_that_nothing_writes_are_folded() {
    let at = u64::from(CONSTANTS);
    let build = || {
        let mut steps = Steps::default();
        // Twice the same, by way of a sum; not whole, a byte, and somewhere else
        for (op, address) in [
            (LOAD, at + 8),
            (LOAD, at + 8),
            (LOAD, at + 2),
            (IrOp::Load { log2: 0, exclusive: false }, at),
            (IrOp::Load { log2: 2, exclusive: true }, at),
            (LOAD, 0x1000),
        ] {
            let address = steps.add(imm(address - 1), 1);
            let value = steps.op(op, &[address]);
            steps.op(IrOp::SetPc, &[value]);
        }
        steps.block()
    };
    let mut block = build();
    let constants = with_context(0, false, &[], |cx| optimize_for(cx, &mut block));
    assert_eq!(constants, [VAddr(CONSTANTS + 8)]);
    let folded = Inst { op: IrOp::SetPc, args: [Some(imm(constant(CONSTANTS + 8).into())), None, None, None] };
    assert_eq!(block.insts[..2], [folded.clone(), folded]);
    assert_eq!(block.insts.len(), 2 + 4 * 2);
    // Nobody to ask
    let mut block = build();
    optimize(&mut block);
    assert_eq!(block.insts.len(), 6 * 2);
}

#[test]
fn accesses_share_a_host_address() {
    // The distances of loads from r0
    let shares = |guard, fastmem, slow: &[u32], offsets: &[u64]| {
        let mut steps = Steps::default();
        let base = steps.r(0);
        for offset in offsets {
            let at = steps.add(base, *offset);
            steps.op(STORE, &[at, imm(1)]);
        }
        let mut block = steps.block();
        let slow: Vec<_> = slow.iter().map(|number| (HERE, *number)).collect();
        let _ = with_context(guard, fastmem, &slow, |cx| optimize_for(cx, &mut block));
        let of = |op| ops(&block.insts).iter().filter(|other| **other == op).count();
        (of(IrOp::HostAddress), of(IrOp::StoreAt { log2: 2 }), of(STORE))
    };
    let shared = |offsets: &[u64]| shares(4096, true, &[], offsets);
    assert_eq!(shared(&[4, 8, 12]), (1, 3, 0));
    assert_eq!(shared(&[4]), (0, 0, 1));
    // The base itself is no sum
    assert_eq!(shared(&[0, 4]), (0, 0, 2));
    assert_eq!(shared(&[4, 4088]), (1, 2, 0));
    assert_eq!(shared(&[4, 4092]), (0, 0, 2));
    assert_eq!(shared(&[4, 0xFFFF_FFFC]), (0, 0, 2));
    assert_eq!(shared(&[4, 255]), (1, 2, 0));
    assert_eq!(shared(&[4, 257]), (0, 0, 2));
    assert_eq!(shares(4095, true, &[], &[4, 8]), (0, 0, 2));
    assert_eq!(shares(4096, false, &[], &[4, 8]), (0, 0, 2));
    // The second has been found to fault
    assert_eq!(shares(4096, true, &[1], &[4, 8, 12]), (1, 2, 1));
}

#[test]
fn a_block_that_would_need_too_many_places_stays() {
    let build = |count: u64| {
        let mut steps = Steps::default();
        let sums: Vec<_> = (0..count)
            .map(|n| {
                let x = steps.op(IrOp::LoadOrdered { log2: 2 }, &[imm(n)]);
                steps.add(x, 1)
            })
            .collect();
        for sum in sums {
            // From what was loaded: that lives as long as the sum then
            let other = steps.add(sum, 1);
            steps.op(IrOp::Store { log2: 2, exclusive: true }, &[sum, other]);
        }
        steps.block()
    };
    let is_changed = |count| {
        let mut block = build(count);
        optimize(&mut block);
        allocate(&block);
        block != build(count)
    };
    assert!(is_changed(20));
    assert!(!is_changed(50));
}

#[test]
#[should_panic(expected = "all spill locations are full")]
fn too_many_values_at_once() {
    let mut steps = Steps::default();
    let values: Vec<_> = (0..80).map(|n| steps.op(IrOp::LoadOrdered { log2: 2 }, &[imm(n)])).collect();
    for value in values {
        steps.op(IrOp::SetPc, &[value]);
    }
    allocate(&steps.block());
}

/// `add r0, r1, r2` and `vadd.f32 s0, s1, s2` are one instruction of the host each.
#[test]
fn values_live_in_the_registers_of_the_guest() {
    let mut steps = Steps::default();
    let (a, b) = (steps.r(1), steps.r(2));
    let sum = steps.op(ADD, &[a, b]);
    steps.set(0, sum);
    let single = IrOp::GetFp { double: false };
    let (a, b) = (steps.op(single, &[Operand::Fp(1)]), steps.op(single, &[Operand::Fp(2)]));
    let sum = steps.op(IrOp::FpBinary { op: FpBinary::Add, double: false }, &[a, b]);
    steps.op(IrOp::SetFp { double: false }, &[Operand::Fp(0), sum]);
    let places = allocate(&steps.block());
    let x = |r: usize| Place::X(abi::GUEST_GPR[r]);
    let v = |s| Place::V(abi::guest_fpr(s));
    assert_eq!((&places[..3], &places[4..7]), (&[x(1), x(2), x(0)][..], &[v(1), v(2), v(0)][..]));

    // Two registers change places: the first cannot be where it is written to
    let mut steps = Steps::default();
    let (a, b) = (steps.r(1), steps.r(2));
    let (c, d) = (steps.add(a, 1), steps.add(b, 1));
    steps.set(2, c);
    steps.set(1, d);
    let places = allocate(&steps.block());
    assert_eq!(places[1], x(2));
    assert_ne!(places[2], x(2));
    assert_eq!(places[3], x(1));
}

#[test]
fn a_place_on_the_stack_is_used_again() {
    let slots = |reads_first: bool| {
        let mut steps = Steps::default();
        let make = |steps: &mut Steps| steps.op(IrOp::LoadOrdered { log2: 2 }, &[imm(0)]);
        let read = |steps: &mut Steps, value| steps.op(IrOp::SetPc, &[value]);
        // Six have the registers. The one that is needed the longest does not get one, and does not when they are free
        let short = [(); 6].map(|()| make(&mut steps));
        let first = make(&mut steps);
        for value in short {
            read(&mut steps, value);
        }
        let long = [(); 6].map(|()| make(&mut steps));
        if reads_first {
            read(&mut steps, first);
        }
        let second = make(&mut steps);
        if !reads_first {
            read(&mut steps, first);
        }
        for value in long {
            read(&mut steps, value);
        }
        read(&mut steps, second);
        let places = allocate(&steps.block());
        [first, second].map(|value| match value {
            Operand::Value(ValueId(id)) => places[id as usize],
            _ => unreachable!(),
        })
    };
    assert_eq!(slots(true), [Place::Spill(0), Place::Spill(0)]);
    assert_eq!(slots(false), [Place::Spill(0), Place::Spill(1)]);
}
