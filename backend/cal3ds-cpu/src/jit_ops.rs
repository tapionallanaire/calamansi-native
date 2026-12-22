// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: JIT coverage for what the direct translator hands over: exclusives, coprocessor, media, saturation, slow memory paths.
//!
//! A64 for each IR operation. Ported from the fork of dynarmic (0BSD) that azahar-rf uses, for the one set of options
//! it runs with (see `jit_runtime`): the guest's registers, flags and floating point status stay in the host's.
//!
//! # What the operations mean
//!
//! Those of [`IrOp`] mean what the front end says of them, see `jit_thumb`. In short:
//!
//! A value is the result of the instruction at its index in the block. One of 32 bits or fewer is in the lower half of
//! its register, and what is above it says nothing: whoever needs an extended one asks for that. Loads of bytes and
//! halfwords are extended with zeros. A single bit is 0 or 1. The place of a result that nothing takes is not written.
//!
//! The guest's flags are no values. An operation changes them where it says so, the others leave them:
//!
//! | operation | arguments | flags and more |
//! |---|---|---|
//! | `GetReg`, `SetReg` | register; register, value | `SetReg` of the PC is `bx`, with the other modes of the block |
//! | `GetFp`, `SetFp` | register; register, value | |
//! | `SetNzcv` | value with them in bits 31 to 28 | N, Z, C, V |
//! | `SetQ` | bit | Q stays set if it is |
//! | `SetGe` | value with them in bits 3 to 0 | GE |
//! | `Add`, `Sub` | a, b, and a carry to take in place of the guest's C | `flags`: N, Z, C, V. The carry of `Sub` is ARM's: 1 is no borrow |
//! | `Mul` | a, b | `long`: the upper word of the product |
//! | `AndNot` | a, b | a without the bits of b |
//! | `Shift` | value, amount (its lowest 8 bits) | `carry_out`: C, as for a shifted operand. An amount of 0 leaves it. `Rrx` goes by one |
//! | `Saturate` | value, number of bits | |
//! | `PackedAdd` | a, b | |
//! | `Load`, `Store` | address; address, value | exclusive stores give 0 if they stored and 1 if not |
//! | `FpCompare` | a, b (the number 0 for the form with zero) | N, Z, C, V of FPSCR |
//! | `FpConvert` | value | to an integer without `toward_zero`: as FPSCR of the block's location rounds |
//! | `CoprocessorRead`, `CoprocessorWrite` | opcode 2 of `p15, 0, c13, c0`; the same, value | |
//! | `Svc` | number, location to go on at | |
//! | `Interpret` | location, and an [`Exception`] to raise that in place of it | the reference interpreter moves the PC. After an exception that is a hint it is behind the instruction (4 bytes, or 2 in Thumb) |
//!
//! `Svc`, `Interpret` and [`Op::Raise`] may change every register, so no value lives across them, and the block goes to
//! the dispatcher next. No value lives across [`Op::CondBegin`] and [`Op::CondEnd`] either: there are two ways there.
//!
//! [`Op`] has what `IrOp` is missing for the instructions of the ARM11.
//!
//! # What of the C++ is not here
//!
//! - Vector instructions (`emit_arm64_vector_floating_point.cpp`, values of 128 bits): the ARM11 has no NEON, and nothing
//!   translates it.
//! - The look into the page table in the middle of a block: the runtime has no pointer to it in [`StackFrame`]. Without a
//!   view, and where an access is refused often, the runtime makes the access ([`Callout::Read`]), which does the same.
//! - The look at a block's successor in place, and the return address stack: as in the C++ with this set of options, what
//!   the program jumps to by a register the dispatcher finds.

mod float;
mod integer;
mod memory;
mod packed;
mod state;
#[cfg(test)]
mod tests;

use crate::jit_asm::abi;
use crate::jit_asm::assembler::{AddSub, Assembler, HostExtend, HostShift, Label, SP, ZR, is_add_sub_imm};
use crate::jit_asm::{Location, host_reg};
use crate::jit_ir::{self, IrBlock, IrOp, Operand, Place, ShiftKind, Terminal};
use crate::jit_runtime::state::{PC, StackFrame, State};
use crate::jit_runtime::{Block, Callout, Exception, Link, TranslateContext};
use crate::ref_decode::{decode_arm, decode_thumb};
use cal3ds_api::VAddr;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::mem::offset_of;

const STATE: u8 = host_reg::STATE;
/// See [`host_reg::SCRATCH`]. An argument that is in no register is brought into the one of its position.
const TMP0: u8 = 16;
const TMP1: u8 = 17;
const TMP2: u8 = 30;
const UPPER: u32 = offset_of!(State, upper) as u32;

/// Where the guest's stack pointer is: between blocks it is a host address, for the direct translator.
const GUEST_SP: u8 = abi::GUEST_GPR[13];

pub type Args = [Option<Operand>; 4];

/// All operations there is code for: those of the IR, and those it has no name for yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Ir(IrOp),

    // Registers and flags
    /// The whole register, as MSR may write it: value.
    SetCpsr,
    /// N, Z, C, V and Q from bits 31 to 27: value.
    SetNzcvq,
    /// N and Z of a value, C and V stay.
    SetNz,
    /// C: bit.
    SetC,
    GetC,
    /// A byte of ones for each of GE that is set.
    GetGe,
    /// GE from such bytes: value.
    SetGeBytes,
    /// GE from bits 19 to 16: value.
    SetGeFromCpsr,
    /// `a` under a condition of the guest's flags, or else `b`.
    Choose {
        cond: u8,
        wide: bool,
    },
    GetFpscrNzcv,
    /// Value with them in bits 31 to 28.
    SetFpscrNzcv,

    // Where the program goes on
    /// Address, stored as it is.
    SetPc,
    /// To an address whose lowest bit says Thumb: address. `end` is the location behind the block, with the modes that
    /// hold there.
    BxWritePc {
        end: Location,
    },
    /// The modes that hold at the block's end into the state, unless a [`Self::BxWritePc`] does it.
    UpdateUpper {
        end: Location,
    },
    /// What follows up to the next [`Self::CondEnd`] is left out where the condition does not hold.
    CondBegin {
        cond: u8,
    },
    CondEnd,
    /// Address of the instruction. After a hint the program goes on where the PC in the state says: that is to be set
    /// before.
    Raise(Exception),
    /// Bit, for [`Exit::CheckBit`].
    SetCheckBit,
    DataSynchronizationBarrier,
    DataMemoryBarrier,

    // Whole numbers
    /// Whether `a + b` or `a - b` is out of the range of signed numbers: a bit.
    Overflow {
        subtract: bool,
    },
    /// With signed saturation, and Q if it did: a, b.
    SaturatedAdd {
        subtract: bool,
    },
    /// As `Saturate`, and Q if it was out of range: value, number of bits.
    SaturateNoted {
        signed: bool,
    },
    /// The whole product: a, b.
    MulLong {
        signed: bool,
    },
    Divide {
        signed: bool,
    },
    IsZero {
        wide: bool,
    },
    /// Of a value of up to 64 bits: value, number of the bit.
    Bit,
    /// 64 bits of 32.
    Widen {
        signed: bool,
    },
    /// Low word, high word.
    Pack,
    LowWord,
    HighWord,
    AddLong,
    SubLong,
    /// Of 64 bits: value, amount (its lowest 8 bits). No `Rrx`.
    ShiftLong {
        kind: ShiftKind,
    },
    ByteReverseLong,

    // Packed numbers
    /// As `PackedAdd`, and GE: the result is not negative, or a sum without signs did not fit.
    PackedAddGe {
        half: bool,
        signed: bool,
        subtract: bool,
    },
    /// `asx` (`subtract_low`: the upper half is a sum) and `sax`: a, b. GE unless it halves.
    PackedExchange {
        signed: bool,
        halving: bool,
        subtract_low: bool,
    },
    /// Bytes of `a` where the mask has ones and of `b` elsewhere: mask, a, b.
    Select,
    /// Sum of the four absolute differences of bytes: a, b.
    AbsoluteDifferences,

    // Floating point
    /// `a + n * m` in one step, `subtract`: `a - n * m`. Arguments: a, n, m.
    FpMulAdd {
        double: bool,
        subtract: bool,
    },
    /// Of a number and a NaN the number: a, b.
    FpMinMax {
        double: bool,
        max: bool,
    },
    /// To a whole number.
    FpRound {
        double: bool,
        rounding: Rounding,
    },
    /// Half precision in the lowest 16 bits.
    FpFromHalf {
        double: bool,
    },
    FpToHalf {
        double: bool,
    },
    FpToFixed {
        double: bool,
        fixed: Fixed,
        rounding: Rounding,
    },
    FpFromFixed {
        double: bool,
        fixed: Fixed,
        rounding: Rounding,
    },

    // Memory
    /// Loads that see all that stores before them did, and stores that all those after them see.
    LoadOrdered {
        log2: u8,
    },
    StoreOrdered {
        log2: u8,
    },
    /// Where the host has what is at an address: address. For the next two, which take it and an immediate distance
    /// (signed) in place of an address.
    HostAddress,
    LoadAt {
        log2: u8,
    },
    /// Host address, distance, value.
    StoreAt {
        log2: u8,
    },
}

/// To where a floating point number is rounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    /// The first four as FPSCR has them.
    Nearest = 0,
    Up = 1,
    Down = 2,
    Zero = 3,
    AwayFromZero = 4,
    /// As the block's location says, and that it was not exact is noted ([`Op::FpRound`] only).
    Current = 5,
}

/// A number with `fraction` bits behind the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fixed {
    pub signed: bool,
    /// Of 16 bits, or else 32.
    pub half: bool,
    pub fraction: u8,
}

/// How control leaves a block. [`Terminal`] has not all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Looks at the time where it goes backwards.
    Link(Location),
    /// Does not look at the time. For the next piece of the same code.
    LinkFast(Location),
    /// To where the state says.
    Dynamic,
    Leave,
    If {
        cond: u8,
        then: Box<Exit>,
        other: Box<Exit>,
    },
    /// By [`Op::SetCheckBit`].
    CheckBit {
        then: Box<Exit>,
        other: Box<Exit>,
    },
    /// To the dispatcher if a halt was asked for.
    CheckHalt(Box<Exit>),
}

/// The block runs under a condition. If it does not hold it costs `ticks` and goes on at `failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Condition {
    pub cond: u8,
    pub failed: Location,
    pub ticks: u32,
}

/// What code is made of.
#[derive(Clone, Debug)]
pub struct Program {
    pub location: Location,
    pub condition: Option<Condition>,
    pub steps: Vec<(Op, Args)>,
    pub exit: Exit,
    pub ticks: u32,
    pub guest: Vec<(VAddr, u32)>,
}

impl Program {
    pub fn of(block: &IrBlock) -> Self {
        let link = |to| Box::new(Exit::Link(to));
        Self {
            location: block.location,
            condition: None,
            steps: block.insts.iter().map(|inst| (Op::Ir(inst.op), inst.args)).collect(),
            exit: match block.terminal {
                Terminal::Next(to) => Exit::Link(to),
                Terminal::Branch { condition, taken, other } => {
                    Exit::If { cond: condition, then: link(taken), other: link(other) }
                }
                // There is no prediction: the dispatcher's table finds both.
                Terminal::Dynamic | Terminal::Return => Exit::Dynamic,
                Terminal::Halt => Exit::Leave,
            },
            ticks: block.ticks,
            guest: block.guest.clone(),
        }
    }
}

/// For each instruction that translated code leaves to the reference interpreter, the blocks that were made with it:
/// what code is missing for. A block that is made again counts again.
static INTERPRETED: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

/// See [`IrOp::Interpret`]. By the name of its handler there, or "unmapped".
pub fn interpreted() -> BTreeMap<String, u64> {
    INTERPRETED.lock().clone()
}

fn note_interpreted(cx: &TranslateContext<'_>, at: Location) {
    let pc = at.pc();
    let name = match cx.guest.read_code(VAddr(pc.0 & !3)) {
        None => "unmapped".into(),
        Some(word) if at.thumb() => format!("{:?}", decode_thumb((word >> ((pc.0 & 2) * 8)) as u16).handler),
        Some(word) => format!("{:?}", decode_arm(word).handler),
    };
    let mut all = INTERPRETED.lock();
    let count = all.entry(name.clone()).or_insert(0);
    *count += 1;
    if *count == 1 {
        log::info!("the JIT has no code for {name} (first at {:08X}): the interpreter runs it", pc.0);
    }
}

pub fn emit(cx: &TranslateContext<'_>, block: &IrBlock) -> Block {
    emit_program(cx, &Program::of(block), &jit_ir::allocate(block))
}

/// `places`: of each step's result, by the index of the step.
pub fn emit_program(cx: &TranslateContext<'_>, program: &Program, places: &[Place]) -> Block {
    let mut used = vec![false; program.steps.len()];
    for (_, args) in &program.steps {
        for arg in args {
            if let Some(Operand::Value(value)) = arg {
                used[value.0 as usize] = true;
            }
        }
    }
    let mut emitter = Emitter {
        cx,
        program,
        places,
        used,
        keep: flags_to_keep(&program.steps),
        at: 0,
        code: Assembler::default(),
        block: Block { guest: program.guest.clone(), storable: true, ..Block::default() },
        flags: Flags { host: true, aside: false },
        status_in_host: true,
        sp_written: false,
        accesses: 0,
        skipped: None,
        cold: Vec::new(),
    };
    emitter.whole_block();
    // Nothing of a block is a mebibyte from the rest
    emitter.code.finish().expect("a block is within the reach of its branches");
    emitter.block.code = emitter.code.code;
    emitter.block
}

/// Where the guest's flags are. In neither place they are only where nothing looks at them before they are set anew.
#[derive(Clone, Copy, Debug)]
struct Flags {
    host: bool,
    /// In [`host_reg::NZCV`]
    aside: bool,
}

const N: u8 = 8;
const Z: u8 = 4;
const C: u8 = 2;
const V: u8 = 1;
const NZCV: u8 = N | Z | C | V;

/// Which of the guest's flags an operation looks at, and which it sets whatever they were.
fn flags_of(op: Op, args: &Args) -> (u8, u8) {
    use IrOp::*;
    let bit = |bit: bool, flags: u8| if bit { flags } else { 0 };
    match op {
        Op::Ir(Add { carry, flags } | Sub { carry, flags }) => (bit(carry && args[2].is_none(), C), bit(flags, NZCV)),
        Op::Ir(Shift { kind: ShiftKind::Rrx, carry_out }) => (C, bit(carry_out, C)),
        Op::Ir(Shift { carry_out: true, .. }) => {
            (bit(!matches!(args[1], Some(Operand::Imm(amount)) if amount as u8 != 0), C), C)
        }
        Op::Ir(GetCpsr | Svc | Interpret) | Op::Raise(_) | Op::CondBegin { .. } | Op::Choose { .. } => (NZCV, 0),
        Op::Ir(SetNzcv) | Op::SetCpsr | Op::SetNzcvq => (0, NZCV),
        Op::SetNz => (0, N | Z),
        Op::SetC => (0, C),
        Op::GetC => (C, 0),
        _ => (0, 0),
    }
}

/// For each step, which flags someone looks at later that the step itself does not set.
fn flags_to_keep(steps: &[(Op, Args)]) -> Vec<u8> {
    let mut live = NZCV;
    let mut behind_end = 0;
    let mut keep = vec![0; steps.len()];
    for (at, (op, args)) in steps.iter().enumerate().rev() {
        match op {
            Op::CondEnd => behind_end = live,
            // Those behind the end are also looked at if all in between is left out
            Op::CondBegin { .. } => live |= behind_end,
            _ => {}
        }
        let (reads, writes) = flags_of(*op, args);
        live &= !writes;
        keep[at] = live;
        live |= reads;
    }
    keep
}

type Cold<'a> = Box<dyn FnOnce(&mut Emitter<'a>) + 'a>;

struct Emitter<'a> {
    cx: &'a TranslateContext<'a>,
    program: &'a Program,
    places: &'a [Place],
    used: Vec<bool>,
    keep: Vec<u8>,
    /// The step that code is being made for
    at: usize,
    code: Assembler,
    block: Block,
    flags: Flags,
    /// The host's FPSR is the guest's. Otherwise the state has it, and the host's may be anything.
    status_in_host: bool,
    /// The guest's stack pointer may be no host address any more
    sp_written: bool,
    /// Accesses to memory so far
    accesses: u32,
    /// End of the code that is left out under a condition
    skipped: Option<Label>,
    /// Code that is seldom run, behind the rest
    cold: Vec<Cold<'a>>,
}

impl<'a> Emitter<'a> {
    fn whole_block(&mut self) {
        let program = self.program;
        if let Some(Condition { cond, failed, ticks }) = program.condition {
            let pass = self.code.new_label();
            self.code.branch_if(cond, pass);
            self.take_ticks(ticks);
            self.link(failed, false);
            self.code.bind(pass);
        }
        for (at, (op, args)) in program.steps.iter().enumerate() {
            self.at = at;
            self.step(*op, args);
        }
        debug_assert!(self.skipped.is_none(), "a condition without an end");

        // What comes next finds everything where the direct translator has it
        self.status_to_host();
        self.flags_to_host();
        if self.sp_written {
            self.code.add_sub_ext(AddSub::ADD.x(), GUEST_SP, host_reg::MEMORY, GUEST_SP, HostExtend::Uxtw, 0);
        }
        abi::emit_direct_bases(&mut self.code);
        self.take_ticks(program.ticks);
        self.exit(&program.exit);
        // A test of a bit does not reach far
        self.code.make_islands();
        for cold in std::mem::take(&mut self.cold) {
            cold(self);
        }
    }

    fn step(&mut self, op: Op, args: &Args) {
        use IrOp::*;
        match op {
            Op::Ir(op) => match op {
                GetReg
                | SetReg
                | GetFp { .. }
                | SetFp { .. }
                | GetCpsr
                | SetNzcv
                | SetQ
                | SetGe
                | GetFpscr
                | SetFpscr
                | CoprocessorRead
                | CoprocessorWrite
                | Svc
                | Interpret => self.state_step(op, args),
                Load { log2, exclusive } => self.load(log2, exclusive, args),
                Store { log2, exclusive } => self.store(log2, exclusive, args),
                ClearExclusive => self.code.str_w(ZR, STATE, offset_of!(State, exclusive) as u32),
                PackedAdd { half, signed, saturate, halving, subtract } => {
                    self.packed_add(half, signed, saturate, halving, subtract, args)
                }
                FpBinary { .. } | FpUnary { .. } | FpCompare { .. } | FpConvert { .. } => self.float_step(op, args),
                Add { .. }
                | Sub { .. }
                | Mul { .. }
                | And
                | Or
                | Xor
                | AndNot
                | Shift { .. }
                | ExtendByte { .. }
                | ExtendHalf { .. }
                | ByteReverse
                | HalfReverse
                | CountLeadingZeros
                | Saturate { .. } => self.integer_step(op, args),
            },
            _ => self.more_steps(op, args),
        }
    }

    fn more_steps(&mut self, op: Op, args: &Args) {
        match op {
            Op::Ir(_) => unreachable!("a step of its own"),
            Op::SetCpsr
            | Op::SetNzcvq
            | Op::SetNz
            | Op::SetC
            | Op::GetC
            | Op::GetGe
            | Op::SetGeBytes
            | Op::SetPc
            | Op::SetGeFromCpsr
            | Op::Choose { .. }
            | Op::GetFpscrNzcv
            | Op::SetFpscrNzcv
            | Op::BxWritePc { .. }
            | Op::UpdateUpper { .. }
            | Op::CondBegin { .. }
            | Op::CondEnd
            | Op::Raise(_)
            | Op::SetCheckBit
            | Op::DataSynchronizationBarrier
            | Op::DataMemoryBarrier => self.more_state(op, args),
            Op::Overflow { .. }
            | Op::SaturatedAdd { .. }
            | Op::SaturateNoted { .. }
            | Op::MulLong { .. }
            | Op::Divide { .. }
            | Op::IsZero { .. }
            | Op::Bit
            | Op::Widen { .. }
            | Op::Pack
            | Op::LowWord
            | Op::HighWord
            | Op::AddLong
            | Op::SubLong
            | Op::ShiftLong { .. }
            | Op::ByteReverseLong => self.more_integer(op, args),
            Op::PackedAddGe { half, signed, subtract } => self.packed_add_ge(half, signed, subtract, args),
            Op::PackedExchange { signed, halving, subtract_low } => {
                self.packed_exchange(signed, halving, subtract_low, args)
            }
            Op::Select => self.select(args),
            Op::AbsoluteDifferences => self.absolute_differences(args),
            Op::FpMulAdd { .. }
            | Op::FpMinMax { .. }
            | Op::FpRound { .. }
            | Op::FpFromHalf { .. }
            | Op::FpToHalf { .. }
            | Op::FpToFixed { .. }
            | Op::FpFromFixed { .. } => self.more_float(op, args),
            Op::LoadOrdered { log2 } => self.load_ordered(log2, args),
            Op::StoreOrdered { log2 } => self.store_ordered(log2, args),
            Op::HostAddress => self.host_address(args),
            Op::LoadAt { log2 } => self.load_at(log2, args),
            Op::StoreAt { log2 } => self.store_at(log2, args),
        }
    }

    // Values

    /// The register of a value, or `scratch` with it. `wide`: all 64 bits. The number 0 is [`ZR`], which is the stack
    /// pointer to an addition of an immediate.
    fn x(&mut self, arg: Option<Operand>, wide: bool, scratch: u8) -> u8 {
        match arg.expect("the operation has this argument") {
            Operand::Imm(0) => return ZR,
            Operand::Imm(value) if wide => self.code.load_constant(scratch, value),
            Operand::Imm(value) if value as u32 == 0 => return ZR,
            Operand::Imm(value) => self.code.mov_imm(scratch, value as u32),
            Operand::Reg(15) => self.code.ldr_w(scratch, STATE, PC),
            Operand::Reg(r) if wide => self.code.mov(scratch, abi::GUEST_GPR[r as usize]),
            Operand::Reg(r) => return abi::GUEST_GPR[r as usize],
            Operand::Fp(n) => self.read_fp_to_x(n, wide, scratch),
            Operand::Value(value) => match self.places[value.0 as usize] {
                Place::X(x) => return x,
                Place::V(v) => self.fmov_to_x(wide, scratch, v),
                Place::Spill(slot) => self.code.ldr_x(scratch, SP, spill(slot)),
            },
        }
        scratch
    }
    /// The same in a V register.
    fn v(&mut self, arg: Option<Operand>, double: bool, scratch: u8) -> u8 {
        match arg {
            Some(Operand::Fp(n)) => return self.read_fp_to_v(n, double, scratch),
            Some(Operand::Value(value)) => match self.places[value.0 as usize] {
                Place::V(v) => return v,
                Place::Spill(slot) => {
                    self.code.ldr_d(scratch, SP, spill(slot));
                    return scratch;
                }
                Place::X(_) => {}
            },
            _ => {}
        }
        let x = self.x(arg, double, TMP2);
        self.fmov_from_x(double, scratch, x);
        scratch
    }

    /// Where the step's result is wanted, if someone takes it.
    fn result(&self) -> Option<Place> {
        self.used[self.at].then(|| self.places[self.at])
    }
    /// The register to make the result in, for [`Self::done_x`]. It may be the one of an argument.
    fn d(&self) -> u8 {
        match self.result() {
            Some(Place::X(x)) => x,
            _ => TMP0,
        }
    }
    /// The result is in a register.
    fn done_x(&mut self, wide: bool, from: u8) {
        match self.result() {
            Some(Place::X(x)) => {
                if x != from && wide {
                    self.code.mov_x(x, from);
                } else if x != from {
                    self.code.mov(x, from);
                }
                self.sp_written |= x == GUEST_SP;
            }
            Some(Place::V(v)) => self.fmov_from_x(wide, v, from),
            Some(Place::Spill(slot)) => self.code.str_x(from, SP, spill(slot)),
            None => {}
        }
    }
    fn dv(&self) -> u8 {
        match self.result() {
            Some(Place::V(v)) => v,
            _ => 0,
        }
    }
    fn done_v(&mut self, double: bool, from: u8) {
        match self.result() {
            Some(Place::X(x)) => {
                self.fmov_to_x(double, x, from);
                self.sp_written |= x == GUEST_SP;
            }
            Some(Place::V(v)) if v != from => self.code.fmov(double, v, from),
            // The upper half of a single is zero, or nothing that counts
            Some(Place::Spill(slot)) => self.code.str_d(from, SP, spill(slot)),
            _ => {}
        }
    }

    fn fmov_to_x(&mut self, wide: bool, d: u8, v: u8) {
        if wide {
            self.code.word(0x9E66_0000 | (v as u32) << 5 | d as u32);
        } else {
            self.code.fmov_to_w(d, v);
        }
    }
    fn fmov_from_x(&mut self, wide: bool, v: u8, x: u8) {
        if wide {
            self.code.word(0x9E67_0000 | (x as u32) << 5 | v as u32);
        } else {
            self.code.fmov_from_w(v, x);
        }
    }

    // The guest's flags

    /// The code that follows changes the host's flags. Those of the guest that are still needed are put aside.
    fn use_flags(&mut self) {
        if self.keep[self.at] != 0 && !self.flags.aside {
            debug_assert!(self.flags.host, "flags that are needed are lost");
            self.code.mrs_nzcv(host_reg::NZCV);
            self.flags.aside = true;
        }
        self.flags.host = false;
    }
    /// Looks at them in [`host_reg::NZCV`].
    fn flags_to_register(&mut self) {
        if !self.flags.aside && self.flags.host {
            self.code.mrs_nzcv(host_reg::NZCV);
            self.flags.aside = true;
        }
    }
    fn flags_to_host(&mut self) {
        if !self.flags.host && self.flags.aside {
            self.code.msr_nzcv(host_reg::NZCV);
            self.flags.host = true;
        }
    }
    fn host_flags_are_guest_flags(&mut self) {
        self.flags = Flags { host: true, aside: false };
    }
    fn register_holds_guest_flags(&mut self) {
        self.flags = Flags { host: false, aside: true };
    }

    // The guest's floating point status. Reading and writing the register is slow, so it is done where it has to be.

    /// Floating point code follows: what it notes is added to the guest's.
    fn status_to_host(&mut self) {
        if !self.status_in_host {
            self.code.ldr_w(TMP2, STATE, offset_of!(State, fpsr) as u32);
            self.code.msr_fpsr(TMP2);
            self.status_in_host = true;
        }
    }
    /// Code follows that notes what the guest does not (saturation by vector instructions). Uses [`TMP1`].
    fn status_to_state(&mut self) {
        if self.status_in_host {
            self.code.mrs_fpsr(TMP1);
            self.code.str_w(TMP1, STATE, offset_of!(State, fpsr) as u32);
            self.status_in_host = false;
        }
    }

    // The way out

    fn call(&mut self, callout: Callout) {
        self.block.calls.push((self.code.offset(), callout));
        self.code.word(0);
    }

    fn take_ticks(&mut self, ticks: u32) {
        if ticks == 0 {
        } else if is_add_sub_imm(ticks) {
            self.code.add_sub_imm(AddSub::SUB.x(), host_reg::TICKS, host_reg::TICKS, ticks);
        } else {
            self.code.mov_imm(TMP1, ticks);
            self.code.add_sub_reg(AddSub::SUB.x(), host_reg::TICKS, host_reg::TICKS, TMP1, HostShift::Lsl, 0);
        }
    }

    fn set_pc(&mut self, pc: u32) {
        let from = if pc == 0 { ZR } else { TMP0 };
        if pc != 0 {
            self.code.mov_imm(TMP0, pc);
        }
        self.code.str_w(from, STATE, PC);
    }

    /// The upper half of a location as the state holds it.
    fn upper_of(location: Location) -> u32 {
        (location.with_single_step(false).0 >> 32) as u32
    }
    /// The state holds what the block began with, if it does not say otherwise.
    fn set_upper(&mut self, new: Location) {
        let new = if self.cx.config.always_little_endian { new.with_big_endian(false) } else { new };
        let new = Self::upper_of(new);
        if new != Self::upper_of(self.program.location) {
            self.code.mov_imm(TMP0, new);
            self.code.str_w(TMP0, STATE, UPPER);
        }
    }
    /// All of the location, for the kernel and the interpreter.
    fn set_location(&mut self, new: Location) {
        self.set_upper(new);
        self.set_pc(new.pc().0);
    }

    /// Whether an address is at or behind the end of the block: a run of such jumps comes to an end by itself. For a
    /// block that runs over the top of the address space there is no such thing.
    fn is_ahead(&self, target: u32) -> bool {
        let start = self.program.location.pc().0;
        let end = self.program.guest.iter().map(|(at, len)| at.0 as u64 + *len as u64).max().unwrap_or(u64::MAX);
        end > start as u64 && target as u64 >= end
    }

    fn link(&mut self, to: Location, fast: bool) {
        self.set_upper(to);
        if !self.program.location.single_step() {
            // The time is looked at only on the way back: code cannot go on for ever without a jump to where it has
            // been, or one to an address that the dispatcher looks up, and that looks at the time too. What a run of
            // blocks takes on the way forward is counted all the same, and seen at the next look.
            let out = self.code.new_label();
            if !fast && !self.is_ahead(to.pc().0) {
                self.code.tbz(true, host_reg::TICKS, 63, out);
            }
            self.block.links.push(Link { offset: self.code.offset(), target: to.with_single_step(false) });
            self.code.word(0);
            self.code.bind(out);
        }
        self.set_pc(to.pc().0);
        self.call(Callout::ReturnToDispatcher);
    }

    fn exit(&mut self, exit: &Exit) {
        match exit {
            Exit::Link(to) => self.link(*to, false),
            Exit::LinkFast(to) => self.link(*to, true),
            Exit::Dynamic => self.call(Callout::ReturnToDispatcher),
            Exit::Leave => self.call(Callout::ReturnFromRun),
            Exit::If { cond, then, other } => {
                let pass = self.code.new_label();
                self.code.branch_if(*cond, pass);
                self.exit(other);
                self.code.bind(pass);
                self.exit(then);
            }
            Exit::CheckBit { then, other } => {
                let clear = self.code.new_label();
                self.code.ldr_w(TMP0, SP, offset_of!(StackFrame, check_bit) as u32);
                self.code.cbz(false, false, TMP0, clear);
                self.exit(then);
                self.code.bind(clear);
                self.exit(other);
            }
            Exit::CheckHalt(other) => {
                let halt = self.code.new_label();
                self.code.ldr_x(TMP1, SP, offset_of!(StackFrame, halt) as u32);
                self.code.ldar_w(TMP0, TMP1);
                self.code.cbz(false, true, TMP0, halt);
                self.exit(other);
                self.code.bind(halt);
                self.call(Callout::ReturnToDispatcher);
            }
        }
    }
}

fn spill(slot: u16) -> u32 {
    offset_of!(StackFrame, spill) as u32 + slot as u32 * 16
}
