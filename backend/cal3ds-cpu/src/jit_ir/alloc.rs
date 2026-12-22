// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-ir-regalloc`: where values live (`reg_alloc.cpp` of dynarmic, 0BSD).
//!
//! dynarmic decides while it makes the code, and moves values around. Here a value has one place for as long as it lives,
//! found in one walk over the block. The rules for the guest's registers are the same:
//!
//! - A value that is read from a guest register is that host register, for as long as the guest register is not written.
//! - A value that ends in a guest register is made right there, and writing the guest register costs nothing. From where
//!   the value is made to where the guest register is written the host register holds the new value already: nothing in
//!   between may take it for the guest register as it was. Nothing in between shows the registers to anyone outside
//!   either, since no value lives across what does.
//! - The rest gets what is left of the host's registers, and of too many values the one that is needed last goes to the
//!   stack.
//!
//! All code of `jit_ops` has read its arguments before it writes its result, so that a result may go where an argument
//! lives that is not needed any more.

use super::{FpType, Inst, IrOp, Operand, Place, ValueId};
use crate::jit_asm::abi;
use crate::jit_runtime::state::StackFrame;
use std::ops::Range;

/// A guest register that stays in the host's: r0 to r14, then the S registers.
type Pinned = usize;
const PINNED: usize = FIRST_FP + abi::GUEST_FPR_COUNT_DIRECT as usize;
const FIRST_FP: usize = abi::GUEST_GPR.len();

fn host_of(register: Pinned) -> Place {
    match register.checked_sub(FIRST_FP) {
        None => Place::X(abi::GUEST_GPR[register]),
        Some(s) => Place::V(abi::guest_fpr(s as u8)),
    }
}

/// The guest registers that an instruction reads or writes.
fn registers_of(inst: &Inst) -> Range<Pinned> {
    match (inst.op, inst.args[0]) {
        (IrOp::GetReg | IrOp::SetReg, Some(Operand::Reg(r))) if (r as usize) < FIRST_FP => r as usize..r as usize + 1,
        (IrOp::GetFp { double } | IrOp::SetFp { double }, Some(Operand::Fp(n))) => {
            let (first, count) = if double { (2 * n as usize, 2) } else { (n as usize, 1) };
            (FIRST_FP + first).min(PINNED)..(FIRST_FP + first + count).min(PINNED)
        }
        _ => 0..0,
    }
}
fn writes(op: IrOp) -> bool {
    matches!(op, IrOp::SetReg | IrOp::SetFp { .. })
}

/// The result has 64 bits, which a guest register has no room for.
fn is_wide(op: IrOp) -> bool {
    use IrOp::*;
    match op {
        GetFp { double }
        | FpBinary { double, .. }
        | FpUnary { double, .. }
        | FpMulAdd { double, .. }
        | FpMinMax { double, .. }
        | FpRound { double, .. }
        | FpFromHalf { double }
        | FpFromFixed { double, .. } => double,
        FpConvert { to, .. } => to == FpType::F64,
        Load { log2, .. } | LoadAt { log2 } | LoadOrdered { log2 } => log2 == 3,
        Choose { wide, .. } => wide,
        MulLong { .. } | Widen { .. } | Pack | AddLong | SubLong | ShiftLong { .. } | ByteReverseLong | HostAddress => {
            true
        }
        _ => false,
    }
}

/// The result is made in a V register.
fn is_made_in_v(op: IrOp) -> bool {
    use IrOp::*;
    match op {
        FpConvert { to, .. } => matches!(to, FpType::F32 | FpType::F64),
        GetFp { .. }
        | FpBinary { .. }
        | FpUnary { .. }
        | FpMulAdd { .. }
        | FpMinMax { .. }
        | FpRound { .. }
        | FpFromHalf { .. }
        | FpToHalf { .. }
        | FpFromFixed { .. }
        | PackedAdd { .. }
        | PackedAddGe { .. }
        | AbsoluteDifferences => true,
        _ => false,
    }
}

/// Whether an argument is wanted in a V register. `None`: it is the same.
fn is_wanted_in_v(op: IrOp, argument: usize) -> Option<bool> {
    use IrOp::*;
    match op {
        Store { log2: 2.., exclusive: false } if argument == 1 => None,
        StoreAt { log2: 2.. } if argument == 2 => None,
        FpConvert { from, .. } => Some(matches!(from, FpType::F32 | FpType::F64)),
        SetFp { .. }
        | FpBinary { .. }
        | FpUnary { .. }
        | FpCompare { .. }
        | FpMulAdd { .. }
        | FpMinMax { .. }
        | FpRound { .. }
        | FpFromHalf { .. }
        | FpToHalf { .. }
        | FpToFixed { .. }
        | PackedAdd { .. }
        | PackedAddGe { .. }
        | AbsoluteDifferences => Some(true),
        _ => Some(false),
    }
}

/// How a value is used.
#[derive(Clone, Copy, Default)]
struct Uses {
    /// The last instruction that does. 0 if none does.
    last: usize,
    in_v: u32,
    in_x: u32,
}

/// Registers for values, and who has them.
struct File<const N: usize> {
    registers: [u8; N],
    /// The value that got it last, if it did.
    values: [Option<usize>; N],
}

/// `None` if there is no room for all.
pub(super) fn places(insts: &[Inst]) -> Option<Vec<Place>> {
    let mut uses = vec![Uses::default(); insts.len()];
    for (at, inst) in insts.iter().enumerate() {
        for (n, arg) in inst.args.iter().enumerate() {
            if let Some(Operand::Value(ValueId(value))) = arg {
                let uses = &mut uses[*value as usize];
                uses.last = at;
                match is_wanted_in_v(inst.op, n) {
                    Some(true) => uses.in_v += 1,
                    Some(false) => uses.in_x += 1,
                    None => {}
                }
            }
        }
    }

    let mut allocator = Allocator {
        places: vec![Place::X(0); insts.len()],
        uses,
        pinned_until: [0; PINNED],
        // Not the register for the guest's flags
        x: File { registers: abi::GPR_ORDER_PINNED_FLAGS, values: [None; 6] },
        v: File { registers: abi::FPR_ORDER_PINNED_DIRECT, values: [None; 5] },
        spilled_until: Vec::new(),
    };
    for (at, Inst { op, .. }) in insts.iter().enumerate() {
        let Uses { last, in_v, in_x } = allocator.uses[at];
        if last == 0 {
            continue;
        }
        let may_load_either = matches!(op, IrOp::Load { log2: 2.., exclusive: false } | IrOp::LoadAt { log2: 2.. });
        let in_v = is_made_in_v(*op) || may_load_either && in_v > in_x;
        match allocator.guest_register_for(insts, at, in_v) {
            Some(register) => {
                let until = &mut allocator.pinned_until[register];
                *until = last.max(*until);
                allocator.places[at] = host_of(register);
            }
            None => allocator.place(at, in_v)?,
        }
    }
    Some(allocator.places)
}

struct Allocator {
    places: Vec<Place>,
    uses: Vec<Uses>,
    /// Up to which instruction values are needed that live in the host register of a guest register.
    pinned_until: [usize; PINNED],
    x: File<6>,
    v: File<5>,
    /// The same of the places on the stack.
    spilled_until: Vec<usize>,
}

impl Allocator {
    fn guest_register_for(&self, insts: &[Inst], at: usize, in_v: bool) -> Option<Pinned> {
        let inst = &insts[at];
        if is_wide(inst.op) {
            return None;
        }
        let Uses { last, in_v: uses_in_v, .. } = self.uses[at];
        let is_this = Some(Operand::Value(ValueId(at as u32)));
        // Nothing else is written to the register from an instruction on, as long as the value is needed. The last to
        // need it may be what is made in the register next: it reads first.
        let stays = |register: Pinned, from: usize| {
            let changes =
                |inst: &Inst| writes(inst.op) && inst.args[1] != is_this && registers_of(inst).contains(&register);
            !insts[from + 1..last.max(from + 1)].iter().any(changes)
        };

        if matches!(inst.op, IrOp::GetReg | IrOp::GetFp { .. })
            && let Some(register) = registers_of(inst).next()
            && stays(register, at)
        {
            return Some(register);
        }
        insts[at + 1..=last].iter().enumerate().find_map(|(n, inst)| {
            if !writes(inst.op) || inst.args[1] != is_this {
                return None;
            }
            let register = registers_of(inst).next()?;
            let fits = match inst.op {
                IrOp::SetReg => !in_v || uses_in_v == 0,
                _ => in_v,
            };
            let looks = |inst: &Inst| registers_of(inst).contains(&register);
            // What stands for the register as it was may be needed longer. Then one of the two needs another place,
            // and it is this one.
            let is_free = self.pinned_until[register] <= at && !insts[at + 1..at + 1 + n].iter().any(looks);
            (fits && is_free && stays(register, at + 1 + n)).then_some(register)
        })
    }

    fn place(&mut self, at: usize, in_v: bool) -> Option<()> {
        let uses = &self.uses;
        let (spilled, taken) = if in_v { self.v.take(at, uses) } else { self.x.take(at, uses) };
        if let Some(register) = taken {
            self.places[at] = if in_v { Place::V(register) } else { Place::X(register) };
        }
        if let Some(value) = spilled {
            let last = self.uses[value].last;
            let free = self.spilled_until.iter().position(|until| *until <= value);
            let slot = free.unwrap_or_else(|| {
                self.spilled_until.push(0);
                self.spilled_until.len() - 1
            });
            if slot == SPILL_SLOTS {
                return None;
            }
            self.spilled_until[slot] = last;
            self.places[value] = Place::Spill(slot as u16);
        }
        Some(())
    }
}

const SPILL_SLOTS: usize = 64;
const _: () = assert!(std::mem::offset_of!(StackFrame, check_bit) >= SPILL_SLOTS * size_of::<[u64; 2]>());

impl<const N: usize> File<N> {
    /// A register for a value, or else the value that goes to the stack: this one, or another that leaves it its register.
    fn take(&mut self, value: usize, uses: &[Uses]) -> (Option<usize>, Option<u8>) {
        let needed_until = |other: Option<usize>| other.map_or(0, |other| uses[other].last);
        let free = self.values.iter().position(|other| needed_until(*other) <= value);
        let n =
            free.unwrap_or_else(|| (0..N).max_by_key(|n| needed_until(self.values[*n])).expect("there are registers"));
        if free.is_none() && needed_until(self.values[n]) <= uses[value].last {
            return (Some(value), None);
        }
        let before = self.values[n].replace(value);
        (before.filter(|_| free.is_none()), Some(self.registers[n]))
    }
}
