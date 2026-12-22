// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-ir-regalloc`: what is done to a block before code is made of it.
//!
//! In the order of `A32AddressSpace::GenerateIR`: registers and flags that are written and read within the block, then
//! what is known when the block is made, then host addresses. What nobody uses is taken out after each.

use super::{Args, Inst, IrBlock, IrOp, Operand, ShiftKind, ValueId, alloc};
use crate::jit_direct::Guest;
use crate::jit_runtime::TranslateContext;
use cal3ds_api::VAddr;

pub(super) fn run(block: &mut IrBlock, cx: Option<&TranslateContext<'_>>) -> Vec<VAddr> {
    let count = block.insts.len();
    let mut passes = Passes {
        insts: block.insts.clone(),
        order: (0..count).collect(),
        same_as: vec![None; count],
        gone: vec![false; count],
    };
    passes.registers();
    passes.drop_unused();
    passes.comparison_flags();
    passes.unneeded_flags();
    let constants = passes.fold(cx.map(|cx| cx.guest));
    passes.drop_unused();
    if let Some(cx) = cx
        && cx.fastmem
        && cx.config.guard_size >= PAST_THE_END
    {
        passes.share_host_addresses(|number| cx.goes_direct(block.location, number));
        passes.drop_unused();
    }
    let insts = passes.finish();
    // Values may live longer now. Only a block made for it comes to need more places than there are, and it stays slow.
    if alloc::places(&insts).is_none() {
        return Vec::new();
    }
    block.insts = insts;
    constants
}

/// What has to be unmapped behind the guest's address space for shared host addresses.
const PAST_THE_END: u64 = 4096;
/// The farthest an access may reach from its base: with its own length it stays within [`PAST_THE_END`].
const FARTHEST: u32 = 4088;

/// Instructions keep their number while the passes work on them.
struct Passes {
    insts: Vec<Inst>,
    order: Vec<usize>,
    /// What to take in place of a value.
    same_as: Vec<Option<Operand>>,
    gone: Vec<bool>,
}

fn known(arg: Option<Operand>) -> Option<u64> {
    match arg {
        Some(Operand::Imm(value)) => Some(value),
        _ => None,
    }
}
fn word(value: u32) -> Operand {
    Operand::Imm(value.into())
}

const N: u8 = 1;
const Z: u8 = 2;
const C: u8 = 4;
const V: u8 = 8;
const NZCV: u8 = N | Z | C | V;
const GE: u8 = 16;

/// Which of the guest's flags an operation looks at, and which it sets whatever they were.
fn flags_of(op: IrOp, args: &Args) -> (u8, u8) {
    use IrOp::*;
    let bit = |bit: bool, flags: u8| if bit { flags } else { 0 };
    match op {
        Add { carry, flags } | Sub { carry, flags } => (bit(carry && args[2].is_none(), C), bit(flags, NZCV)),
        Shift { kind: ShiftKind::Rrx, carry_out } => (C, bit(carry_out, C)),
        // An amount of 0 leaves C
        Shift { carry_out: true, .. } => (bit(known(args[1]).is_none_or(|amount| amount as u8 == 0), C), C),
        GetCpsr | Svc | Interpret | Raise(_) => (NZCV | GE, 0),
        CondBegin { .. } | Choose { .. } => (NZCV, 0),
        SetCpsr => (0, NZCV | GE),
        SetNzcv | SetNzcvq => (0, NZCV),
        SetNz => (0, N | Z),
        SetC => (0, C),
        GetC => (C, 0),
        GetGe => (GE, 0),
        SetGe | SetGeBytes | SetGeFromCpsr | PackedAddGe { .. } | PackedExchange { halving: false, .. } => (0, GE),
        _ => (0, 0),
    }
}

/// The operation does nothing but make its result.
///
/// An operation whose result nobody uses may still raise a flag of the floating point status: those that can stay.
fn only_makes_a_value(op: IrOp) -> bool {
    use IrOp::*;
    match op {
        Add { flags, .. } | Sub { flags, .. } => !flags,
        Shift { carry_out, .. } => !carry_out,
        Load { exclusive, .. } => !exclusive,
        PackedExchange { halving, .. } => halving,
        FpUnary { op, .. } => op != super::FpUnary::Sqrt,
        GetReg
        | GetFp { .. }
        | GetCpsr
        | GetC
        | GetGe
        | GetFpscr
        | GetFpscrNzcv
        | CoprocessorRead
        | Mul { .. }
        | And
        | Or
        | Xor
        | AndNot
        | ExtendByte { .. }
        | ExtendHalf { .. }
        | ByteReverse
        | HalfReverse
        | CountLeadingZeros
        | Saturate { .. }
        | PackedAdd { .. }
        | Choose { .. }
        | Overflow { .. }
        | MulLong { .. }
        | Divide { .. }
        | IsZero { .. }
        | Bit
        | Widen { .. }
        | Pack
        | LowWord
        | HighWord
        | AddLong
        | SubLong
        | ShiftLong { .. }
        | ByteReverseLong
        | Select
        | AbsoluteDifferences
        | HostAddress
        | LoadAt { .. } => true,
        _ => false,
    }
}

/// Of numbers that are all known.
fn compute(op: IrOp, args: &Args) -> Option<u64> {
    use IrOp::*;
    let wide = known(args[0])?;
    let a = wide as u32;
    let second = || known(args[1]);
    let b = || second().map(|b| b as u32);
    let narrow = match op {
        Add { carry: false, flags: false } => a.wrapping_add(b()?),
        Sub { carry: false, flags: false } => a.wrapping_sub(b()?),
        Mul { long: false, .. } => a.wrapping_mul(b()?),
        Mul { long: true, signed } => return Some(product(a, b()?, signed) >> 32),
        And => a & b()?,
        Or => a | b()?,
        Xor => a ^ b()?,
        AndNot => a & !b()?,
        Shift { kind, carry_out: false } => {
            let amount = b()? & 0xFF;
            match kind {
                ShiftKind::Lsl => a.checked_shl(amount).unwrap_or(0),
                ShiftKind::Lsr => a.checked_shr(amount).unwrap_or(0),
                ShiftKind::Asr => (a as i32 >> amount.min(31)) as u32,
                ShiftKind::Ror => a.rotate_right(amount & 31),
                ShiftKind::Rrx => return None,
            }
        }
        ExtendByte { signed: true } => a as i8 as u32,
        ExtendByte { signed: false } => a as u8 as u32,
        ExtendHalf { signed: true } => a as i16 as u32,
        ExtendHalf { signed: false } => a as u16 as u32,
        ByteReverse => a.swap_bytes(),
        HalfReverse => a.swap_bytes().rotate_right(16),
        CountLeadingZeros => a.leading_zeros(),
        IsZero { wide: true } => (wide == 0) as u32,
        IsZero { wide: false } => (a == 0) as u32,
        Bit => (wide >> (b()? & 63)) as u32 & 1,
        LowWord => a,
        HighWord => (wide >> 32) as u32,
        // By zero the processor makes a zero of it
        Divide { signed: false } => a.checked_div(b()?).unwrap_or(0),
        Divide { signed: true } => match b()? as i32 {
            0 => 0,
            b => (a as i32).wrapping_div(b) as u32,
        },
        Widen { signed } => return Some(if signed { a as i32 as u64 } else { a.into() }),
        MulLong { signed } => return Some(product(a, b()?, signed)),
        AddLong => return Some(wide.wrapping_add(second()?)),
        SubLong => return Some(wide.wrapping_sub(second()?)),
        ByteReverseLong => return Some(wide.swap_bytes()),
        ShiftLong { kind } => {
            let amount = b()? & 0xFF;
            return match kind {
                ShiftKind::Lsl => Some(wide.checked_shl(amount).unwrap_or(0)),
                ShiftKind::Lsr => Some(wide.checked_shr(amount).unwrap_or(0)),
                ShiftKind::Asr => Some((wide as i64 >> amount.min(63)) as u64),
                ShiftKind::Ror => Some(wide.rotate_right(amount & 63)),
                ShiftKind::Rrx => None,
            };
        }
        _ => return None,
    };
    Some(narrow.into())
}

fn product(a: u32, b: u32, signed: bool) -> u64 {
    if signed { (a as i32 as i64 * b as i32 as i64) as u64 } else { a as u64 * b as u64 }
}

/// What a register is known to hold.
#[derive(Clone, Copy, Default)]
struct Held {
    value: Option<Operand>,
    /// Of floating point registers: as a part of a double.
    double: bool,
    /// The write that is for nothing if another comes before a look at the register.
    written: Option<usize>,
}

impl Passes {
    fn resolve(&self, mut arg: Operand) -> Operand {
        while let Operand::Value(value) = arg
            && let Some(other) = self.same_as[value.0 as usize]
        {
            arg = other;
        }
        arg
    }
    /// The instruction, with what is known of its arguments.
    fn take(&mut self, at: usize) -> (IrOp, Args) {
        let args = self.insts[at].args.map(|arg| arg.map(|arg| self.resolve(arg)));
        self.insts[at].args = args;
        (self.insts[at].op, args)
    }
    fn replace(&mut self, at: usize, with: Operand) {
        self.same_as[at] = Some(with);
        self.gone[at] = true;
    }
    fn remaining(&self) -> Vec<usize> {
        self.order.iter().copied().filter(|at| !self.gone[*at]).collect()
    }

    /// `A32GetSetElimination`: a register that was read or written is not read again, and only its last write is made.
    fn registers(&mut self) {
        let mut core = [Held::default(); 15];
        let mut fp = [Held::default(); 64];
        let (mut carry, mut ge) = (None, None);
        for at in self.remaining() {
            let (op, args) = self.take(at);
            match op {
                IrOp::GetReg | IrOp::SetReg => {
                    let Some(Operand::Reg(r @ 0..15)) = args[0] else { continue };
                    self.access(at, args[1].filter(|_| op == IrOp::SetReg), false, &mut core[r as usize..][..1]);
                }
                IrOp::GetFp { double } | IrOp::SetFp { double } => {
                    let Some(Operand::Fp(n)) = args[0] else { continue };
                    let (first, count) = if double { (2 * n as usize, 2) } else { (n as usize, 1) };
                    let written = args[1].filter(|_| matches!(op, IrOp::SetFp { .. }));
                    self.access(at, written, double, &mut fp[first..first + count]);
                }
                IrOp::GetC if carry.is_some() => self.replace(at, carry.unwrap()),
                IrOp::GetGe if ge.is_some() => self.replace(at, ge.unwrap()),
                IrOp::GetC => carry = Some(Operand::Value(ValueId(at as u32))),
                IrOp::GetGe => ge = Some(Operand::Value(ValueId(at as u32))),
                IrOp::SetC => carry = args[0],
                IrOp::SetGeBytes => ge = args[0],
                // Someone else sees the registers, or there are two ways to what follows
                IrOp::CondBegin { .. }
                | IrOp::CondEnd
                | IrOp::Svc
                | IrOp::Interpret
                | IrOp::Raise(_)
                | IrOp::BxWritePc { .. } => {
                    core.fill(Held::default());
                    fp.fill(Held::default());
                    (carry, ge) = (None, None);
                }
                _ => {
                    let (_, sets) = flags_of(op, &args);
                    carry = carry.filter(|_| sets & C == 0);
                    ge = ge.filter(|_| sets & GE == 0);
                }
            }
        }
    }
    fn access(&mut self, at: usize, written: Option<Operand>, double: bool, held: &mut [Held]) {
        let same = held.iter().all(|one| one.value.is_some() && one.double == double);
        let new = match written {
            Some(value) => {
                if same && let Some(before) = held[0].written {
                    self.gone[before] = true;
                }
                Held { value: Some(value), double, written: Some(at) }
            }
            None if same => return self.replace(at, held[0].value.unwrap()),
            None => Held { value: Some(Operand::Value(ValueId(at as u32))), double, written: None },
        };
        held.fill(new);
    }

    /// `ForwardComparisonFlags`: "the flags of the last floating point comparison into the guest's flags" takes all of
    /// FPSCR, for which the host's status register has to be read. The flags alone are a word of the state.
    fn comparison_flags(&mut self) {
        let mut wanted_whole = vec![false; self.insts.len()];
        for at in self.remaining() {
            let (op, args) = self.take(at);
            for arg in args.into_iter().flatten() {
                if let Operand::Value(value) = arg {
                    wanted_whole[value.0 as usize] |= op != IrOp::SetNzcv;
                }
            }
        }
        for at in self.remaining() {
            if self.insts[at].op == IrOp::GetFpscr && !wanted_whole[at] {
                self.insts[at].op = IrOp::GetFpscrNzcv;
            }
        }
    }

    /// Flags that are set anew before anyone looks at them are not made.
    fn unneeded_flags(&mut self) {
        let (mut live, mut behind_end) = (NZCV | GE, 0);
        for at in self.remaining().into_iter().rev() {
            let Inst { op, args } = &mut self.insts[at];
            match op {
                IrOp::CondEnd => behind_end = live,
                // Those behind the end are also looked at if all in between is left out
                IrOp::CondBegin { .. } => live |= behind_end,
                _ => {}
            }
            let (_, sets) = flags_of(*op, args);
            if sets != 0 && sets & live == 0 {
                match op {
                    IrOp::SetNz | IrOp::SetC | IrOp::SetNzcv | IrOp::SetGe | IrOp::SetGeBytes | IrOp::SetGeFromCpsr => {
                        self.gone[at] = true;
                        continue;
                    }
                    IrOp::Add { flags, .. } | IrOp::Sub { flags, .. } => *flags = false,
                    IrOp::Shift { carry_out, .. } => *carry_out = false,
                    IrOp::PackedAddGe { half, signed, subtract } => {
                        let (half, signed, subtract) = (*half, *signed, *subtract);
                        *op = IrOp::PackedAdd { half, signed, saturate: false, halving: false, subtract };
                    }
                    _ => {}
                }
            }
            let (reads, sets) = flags_of(*op, args);
            live = live & !sets | reads;
        }
    }

    /// `DeadCodeElimination`. From the end on: what is taken out needs nothing any more.
    fn drop_unused(&mut self) {
        let mut used = vec![false; self.insts.len()];
        for at in self.remaining().into_iter().rev() {
            if !used[at] && only_makes_a_value(self.insts[at].op) {
                self.gone[at] = true;
                continue;
            }
            for arg in self.take(at).1.into_iter().flatten() {
                if let Operand::Value(value) = arg {
                    used[value.0 as usize] = true;
                }
            }
        }
    }

    /// `A32ConstantMemoryReads` and `ConstantPropagation`.
    ///
    /// A load of a word from an address that is known here, in memory that nothing writes (a constant a compiler put next
    /// to the code: one guest instruction in twenty-five of those that run in a game), becomes the word itself. The block
    /// then depends on that word as it depends on its code. Only whole words at multiples of four: that is what such
    /// constants are, and what the bookkeeping of a block is kept in.
    fn fold(&mut self, guest: Option<&dyn Guest>) -> Vec<VAddr> {
        let mut constants = Vec::new();
        for at in self.remaining() {
            let (op, args) = self.take(at);
            if op == (IrOp::Load { log2: 2, exclusive: false }) {
                if let Some(address) = known(args[0]).map(|address| VAddr(address as u32))
                    && address.0.is_multiple_of(4)
                    && let Some(value) = guest.and_then(|guest| guest.read_only_word(address))
                {
                    self.replace(at, word(value));
                    if !constants.contains(&address) {
                        constants.push(address);
                    }
                }
            } else if let Some(value) = compute(op, &args) {
                self.replace(at, Operand::Imm(value));
            } else {
                self.simplify(at, op, args);
            }
        }
        constants
    }

    /// With one number known.
    fn simplify(&mut self, at: usize, op: IrOp, args: Args) {
        let (Some(mut a), Some(mut b)) = (args[0], args[1]) else { return };
        let join: fn(u32, u32) -> u32 = match op {
            IrOp::Add { carry: false, .. } => u32::wrapping_add,
            IrOp::Mul { long: false, .. } => u32::wrapping_mul,
            IrOp::And => |a, b| a & b,
            IrOp::Or => |a, b| a | b,
            IrOp::Xor => |a, b| a ^ b,
            IrOp::Shift { kind, .. } if kind != ShiftKind::Rrx => {
                if known(args[1]).is_some_and(|amount| amount as u8 == 0) {
                    self.replace(at, a);
                }
                return;
            }
            IrOp::Divide { .. } => {
                match known(args[1]).map(|b| b as u32) {
                    Some(0) => self.replace(at, word(0)),
                    Some(1) => self.replace(at, a),
                    _ => {}
                }
                return;
            }
            _ => return,
        };
        // The number comes second
        if known(Some(a)).is_some() {
            std::mem::swap(&mut a, &mut b);
        }
        let sets_flags = matches!(op, IrOp::Add { flags: true, .. });
        if let (Some(number), Operand::Value(value), false) = (known(Some(b)), a, sets_flags) {
            let mut number = number as u32;
            // (x op 1) op 2
            let inner = &self.insts[value.0 as usize];
            let same = match (op, inner.op) {
                (IrOp::Add { .. }, IrOp::Add { carry, .. }) => !carry,
                (IrOp::Mul { .. }, IrOp::Mul { long, .. }) => !long,
                (op, inner) => op == inner,
            };
            if same && let (Some(x), Some(first)) = (inner.args[0], known(inner.args[1])) {
                (a, number) = (x, join(first as u32, number));
                b = word(number);
            }
            match (op, number) {
                (IrOp::Add { .. } | IrOp::Or | IrOp::Xor, 0) | (IrOp::And, u32::MAX) | (IrOp::Mul { .. }, 1) => {
                    return self.replace(at, a);
                }
                (IrOp::And | IrOp::Mul { .. }, 0) => return self.replace(at, word(0)),
                _ => {}
            }
        }
        (self.insts[at].args[0], self.insts[at].args[1]) = (Some(a), Some(b));
    }

    /// An access at a fixed distance from a register (a field of a structure, a slot of the stack) is two instructions of
    /// the host: the sum, then the access by way of where guest memory begins. Where several accesses of a block go by the
    /// same value of a register, the place the host has that value's memory at is worked out once and each access is one
    /// instruction at its distance from there: about seven of a hundred guest instructions that run are such accesses
    /// after the first.
    ///
    /// Only with the whole of the guest's address space laid out in the host's (the access is made there without a look at
    /// the address), and only forward by less than a page: an address that wraps around the end of the guest's address
    /// space then lands in what is kept empty behind it and faults, and the fault's way out works the guest address out as
    /// it has to be. `may_share` says of an access, by its number in the block, whether it may be made this way at all: not
    /// one that has been found to fault, which is made by way of the page table.
    ///
    /// The C++ leaves out accesses of floating point registers, which it makes in a way of their own. Here they are like
    /// the others.
    fn share_host_addresses(&mut self, may_share: impl Fn(u32) -> bool) {
        let order = self.remaining();
        // The address they go by, and each with its distance
        let mut groups: Vec<(Operand, Vec<(usize, u32)>)> = Vec::new();
        // As `jit_ops` counts
        let mut number = 0;
        for &at in &order {
            let (op, args) = self.take(at);
            let log2 = match op {
                IrOp::Load { log2, exclusive: false } | IrOp::Store { log2, exclusive: false } => log2,
                IrOp::LoadOrdered { .. } | IrOp::StoreOrdered { .. } | IrOp::LoadAt { .. } | IrOp::StoreAt { .. } => {
                    number += 1;
                    continue;
                }
                _ => continue,
            };
            number += 1;
            let Some(Operand::Value(sum)) = args[0] else { continue };
            let sum = &self.insts[sum.0 as usize];
            let (IrOp::Add { carry: false, .. }, Some(base @ Operand::Value(_)), Some(Operand::Imm(offset))) =
                (sum.op, sum.args[0], sum.args[1])
            else {
                continue;
            };
            // What the host can address in one instruction: a multiple of the access's length, or anything up to 255
            let offset = offset as u32;
            if offset == 0
                || offset > FARTHEST
                || !offset.is_multiple_of(1 << log2) && offset > 255
                || !may_share(number - 1)
            {
                continue;
            }
            match groups.iter_mut().find(|group| group.0 == base) {
                Some(group) => group.1.push((at, offset)),
                None => groups.push((base, vec![(at, offset)])),
            }
        }
        // One access alone gains nothing: its sum and its access are two instructions, as the host address and the access
        // would be
        groups.retain(|(_, accesses)| accesses.len() > 1);
        if groups.is_empty() {
            return;
        }
        let mut before = vec![Vec::new(); order.len()];
        for (base, accesses) in groups {
            let host = self.insts.len();
            self.insts.push(Inst { op: IrOp::HostAddress, args: [Some(base), None, None, None] });
            self.same_as.push(None);
            self.gone.push(false);
            before[order.binary_search(&accesses[0].0).expect("the order is still that of the numbers")].push(host);
            let host = Some(Operand::Value(ValueId(host as u32)));
            for (at, offset) in accesses {
                let Inst { op, args } = &mut self.insts[at];
                let value = args[1];
                (*op, *args) = match *op {
                    IrOp::Load { log2, .. } => (IrOp::LoadAt { log2 }, [host, Some(word(offset)), None, None]),
                    IrOp::Store { log2, .. } => (IrOp::StoreAt { log2 }, [host, Some(word(offset)), value, None]),
                    op => unreachable!("{op:?} is no access"),
                };
            }
        }
        self.order = before.into_iter().zip(order).flat_map(|(new, at)| new.into_iter().chain([at])).collect();
    }

    /// Values are numbered by their place again.
    fn finish(mut self) -> Vec<Inst> {
        let order = self.remaining();
        let mut new = vec![u32::MAX; self.insts.len()];
        for (to, &at) in order.iter().enumerate() {
            new[at] = to as u32;
        }
        let renumbered = |arg| match arg {
            Operand::Value(value) => Operand::Value(ValueId(new[value.0 as usize])),
            arg => arg,
        };
        order
            .into_iter()
            .map(|at| {
                let (op, args) = self.take(at);
                Inst { op, args: args.map(|arg| arg.map(renumbered)) }
            })
            .collect()
    }
}
