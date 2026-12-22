// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-remaining-ops`: JIT coverage for what the direct translator hands over: exclusives, coprocessor, media, saturation, slow memory paths.
//!
//! A64 for each IR operation. Ported from the fork of dynarmic (0BSD) that azahar-rf uses, for the one set of options
//! it runs with (see `jit_runtime`): the guest's registers, flags and floating point status stay in the host's.
//!
//! # What the operations mean
//!
//! They mean what the front end says of them, see `jit_thumb`. In short, for the main ones:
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
//! | `Interpret` | location, and an [`Exception`](crate::jit_runtime::Exception) to raise that in place of it | the reference interpreter moves the PC. After an exception that is a hint it is behind the instruction (4 bytes, or 2 in Thumb) |
//!
//! `Svc`, `Interpret` and [`IrOp::Raise`] may change every register, so no value lives across them, and the block goes to
//! the dispatcher next. No value lives across [`IrOp::CondBegin`] and [`IrOp::CondEnd`] either: there are two ways there.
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
use crate::jit_ir::{self, Args, Condition, Inst, IrBlock, IrOp, Operand, Place, ShiftKind, Terminal};
use crate::jit_runtime::state::{PC, StackFrame, State};
use crate::jit_runtime::{Block, Callout, Link, TranslateContext};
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
    emit_placed(cx, block, &jit_ir::allocate(block))
}

/// `places`: of each instruction's result, by its index.
pub fn emit_placed(cx: &TranslateContext<'_>, program: &IrBlock, places: &[Place]) -> Block {
    let mut used = vec![false; program.insts.len()];
    for Inst { args, .. } in &program.insts {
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
        keep: flags_to_keep(&program.insts),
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
fn flags_of(op: IrOp, args: &Args) -> (u8, u8) {
    use IrOp::*;
    let bit = |bit: bool, flags: u8| if bit { flags } else { 0 };
    match op {
        Add { carry, flags } | Sub { carry, flags } => (bit(carry && args[2].is_none(), C), bit(flags, NZCV)),
        Shift { kind: ShiftKind::Rrx, carry_out } => (C, bit(carry_out, C)),
        Shift { carry_out: true, .. } => {
            (bit(!matches!(args[1], Some(Operand::Imm(amount)) if amount as u8 != 0), C), C)
        }
        GetCpsr | Svc | Interpret | IrOp::Raise(_) | IrOp::CondBegin { .. } | IrOp::Choose { .. } => (NZCV, 0),
        SetNzcv | IrOp::SetCpsr | IrOp::SetNzcvq => (0, NZCV),
        IrOp::SetNz => (0, N | Z),
        IrOp::SetC => (0, C),
        IrOp::GetC => (C, 0),
        _ => (0, 0),
    }
}

/// For each step, which flags someone looks at later that the step itself does not set.
fn flags_to_keep(steps: &[Inst]) -> Vec<u8> {
    let mut live = NZCV;
    let mut behind_end = 0;
    let mut keep = vec![0; steps.len()];
    for (at, Inst { op, args }) in steps.iter().enumerate().rev() {
        match op {
            IrOp::CondEnd => behind_end = live,
            // Those behind the end are also looked at if all in between is left out
            IrOp::CondBegin { .. } => live |= behind_end,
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
    program: &'a IrBlock,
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
        for (at, Inst { op, args }) in program.insts.iter().enumerate() {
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
        self.exit(&program.terminal);
        // A test of a bit does not reach far
        self.code.make_islands();
        for cold in std::mem::take(&mut self.cold) {
            cold(self);
        }
    }

    fn step(&mut self, op: IrOp, args: &Args) {
        use IrOp::*;
        match op {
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
            _ => self.more_steps(op, args),
        }
    }

    fn more_steps(&mut self, op: IrOp, args: &Args) {
        match op {
            IrOp::SetCpsr
            | IrOp::SetNzcvq
            | IrOp::SetNz
            | IrOp::SetC
            | IrOp::GetC
            | IrOp::GetGe
            | IrOp::SetGeBytes
            | IrOp::SetPc
            | IrOp::SetGeFromCpsr
            | IrOp::Choose { .. }
            | IrOp::GetFpscrNzcv
            | IrOp::SetFpscrNzcv
            | IrOp::BxWritePc { .. }
            | IrOp::UpdateUpper { .. }
            | IrOp::CondBegin { .. }
            | IrOp::CondEnd
            | IrOp::Raise(_)
            | IrOp::SetCheckBit
            | IrOp::DataSynchronizationBarrier
            | IrOp::DataMemoryBarrier => self.more_state(op, args),
            IrOp::Overflow { .. }
            | IrOp::SaturatedAdd { .. }
            | IrOp::SaturateNoted { .. }
            | IrOp::MulLong { .. }
            | IrOp::Divide { .. }
            | IrOp::IsZero { .. }
            | IrOp::Bit
            | IrOp::Widen { .. }
            | IrOp::Pack
            | IrOp::LowWord
            | IrOp::HighWord
            | IrOp::AddLong
            | IrOp::SubLong
            | IrOp::ShiftLong { .. }
            | IrOp::ByteReverseLong => self.more_integer(op, args),
            IrOp::PackedAddGe { half, signed, subtract } => self.packed_add_ge(half, signed, subtract, args),
            IrOp::PackedExchange { signed, halving, subtract_low } => {
                self.packed_exchange(signed, halving, subtract_low, args)
            }
            IrOp::Select => self.select(args),
            IrOp::AbsoluteDifferences => self.absolute_differences(args),
            IrOp::FpMulAdd { .. }
            | IrOp::FpMinMax { .. }
            | IrOp::FpRound { .. }
            | IrOp::FpFromHalf { .. }
            | IrOp::FpToHalf { .. }
            | IrOp::FpToFixed { .. }
            | IrOp::FpFromFixed { .. } => self.more_float(op, args),
            IrOp::LoadOrdered { log2 } => self.load_ordered(log2, args),
            IrOp::StoreOrdered { log2 } => self.store_ordered(log2, args),
            IrOp::HostAddress => self.host_address(args),
            IrOp::LoadAt { log2 } => self.load_at(log2, args),
            IrOp::StoreAt { log2 } => self.store_at(log2, args),
            _ => unreachable!("{op:?} is for step"),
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

    fn exit(&mut self, exit: &Terminal) {
        match exit {
            Terminal::Next(to) => self.link(*to, false),
            Terminal::NextFast(to) => self.link(*to, true),
            // There is no prediction: the dispatcher's table finds both.
            Terminal::Dynamic | Terminal::Return => self.call(Callout::ReturnToDispatcher),
            Terminal::Halt => self.call(Callout::ReturnFromRun),
            Terminal::If { cond, then, other } => {
                let pass = self.code.new_label();
                self.code.branch_if(*cond, pass);
                self.exit(other);
                self.code.bind(pass);
                self.exit(then);
            }
            Terminal::CheckBit { then, other } => {
                let clear = self.code.new_label();
                self.code.ldr_w(TMP0, SP, offset_of!(StackFrame, check_bit) as u32);
                self.code.cbz(false, false, TMP0, clear);
                self.exit(then);
                self.code.bind(clear);
                self.exit(other);
            }
            Terminal::CheckHalt(other) => {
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
