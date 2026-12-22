// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-exec`: Reference interpreter, execution half (DynCom behaviours on top of the existing Rust interpreter).
//!
//! What it does is what `arm_dyncom_interpreter.cpp` does, unpredictable instructions included, except here:
//!
//! - An instruction costs what the table that all cores share says. The C++ counts 1 for each.
//! - `bkpt` is a fault, as in the recompiler. The C++ steps over it.
//! - `ldrex` and `strex` use the monitor of all cores, which knows the exact address and the value. The C++ has a
//!   reservation of 8 bytes per core here, which no other core can break, and which survives a thread switch.
//! - `smlald` adds two products of 0x40000000 in 64 bits. The C++ overflows an `int`.
//! - The second register of `ldrd` and its like is left out if the first is r15. The C++ goes on behind its array.
//! - Unpredictable, and not worth the special cases: `umull` and `smull` with one register for both halves keep the high
//!   one, as `umlal` does (the C++ keeps the low one), and a write-back to r15 after an access with an immediate of 8 bits
//!   (`ldrh`, `strd`) starts at the instruction (in the C++ 8 bytes later).
//! - An SVC sees r15 behind it already, as in the recompiler. The C++ moves it when the kernel is done.
//!
//! Writing the PC with an instruction for data does not change between ARM and Thumb. That is what an ARMv6 does; the
//! recompiler does change (`alu_interworks`).

mod alu;

use crate::interface::{cp15_read, cp15_write};
use crate::ref_decode::state::{SystemState, read_data, write_data};
use crate::ref_decode::{BlockCache, DecodedOp, Handler, Index, Offset, Operand2};
use crate::{CpuCore, RunContext, vfp};
use cal3ds_api::{CpuState, Halt, SvcExit, VAddr};
use cal3ds_mem::AddressSpace;

const N: u32 = 1 << 31;
const Z: u32 = 1 << 30;
const C: u32 = 1 << 29;
const V: u32 = 1 << 28;
/// A saturation or an overflow happened. Only `msr` clears it.
const Q: u32 = 1 << 27;
/// The four GE bits begin here.
const GE: u32 = 16;
const BIG_ENDIAN: u32 = 1 << 9;
const THUMB: u32 = 1 << 5;
const MODE: u32 = 0x1F;

/// DynCom: slow, simple, and what the others are checked against.
pub struct RefInterpreter {
    blocks: BlockCache,
    /// Programs of the console stay in user mode, so nothing of theirs is in here.
    system: SystemState,
}

impl Default for RefInterpreter {
    fn default() -> Self {
        Self { blocks: BlockCache::default(), system: SystemState::reset(&mut CpuState::default()) }
    }
}

impl RefInterpreter {
    pub fn new() -> Self {
        Self::default()
    }
}

/// The address of the next instruction. A write to r15 may have left low bits that do not count; they are cleared.
fn aligned_pc(state: &mut CpuState) -> (VAddr, bool) {
    let thumb = state.ctx.cpsr & THUMB != 0;
    state.ctx.r[15] &= if thumb { !1 } else { !3 };
    (VAddr(state.ctx.r[15]), thumb)
}

impl CpuCore for RefInterpreter {
    fn run(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        let mut budget = cx.env.ticks_left();
        let mut used = 0;
        let halt = 'run: loop {
            let (pc, thumb) = aligned_pc(state);
            let Some(block) = self.blocks.get(cx.space, pc, thumb) else { break Halt::Fault { pc } };
            let debugging = cx.env.debugging();
            for (index, op) in block.ops.iter().enumerate() {
                if (index == 0 || debugging) && cx.env.breakpoint(VAddr(state.ctx.r[15])) {
                    break 'run Halt::Breakpoint;
                }
                if used >= budget {
                    break 'run Halt::SliceEnd;
                }
                used += u64::from(op.ticks);
                let next = state.ctx.r[15].wrapping_add(op.size.into());
                let is_svc = op.handler == Handler::Svc;
                if is_svc {
                    cx.env.add_ticks(std::mem::take(&mut used));
                }
                if let Some(halt) = execute_with(op, state, Some(&mut self.system), cx) {
                    break 'run halt;
                }
                if is_svc {
                    // The kernel may have made an event that is due earlier.
                    budget = cx.env.ticks_left();
                }
                if state.ctx.r[15] != next {
                    break;
                }
            }
        };
        cx.env.add_ticks(used);
        halt
    }

    /// Does not ask for breakpoints: a debugger steps off the one it stopped at. Half a `bl` is an instruction.
    fn step(&mut self, state: &mut CpuState, cx: &mut RunContext<'_>) -> Halt {
        let (pc, thumb) = aligned_pc(state);
        let Some(block) = self.blocks.get(cx.space, pc, thumb) else { return Halt::Fault { pc } };
        let op = &block.ops[0];
        cx.env.add_ticks(op.ticks.into());
        execute_with(op, state, Some(&mut self.system), cx).unwrap_or(Halt::SliceEnd)
    }

    fn invalidate_code(&mut self, addr: VAddr, len: u32) {
        self.blocks.invalidate(addr, len);
    }
    fn clear_code(&mut self) {
        self.blocks.clear();
    }
    fn switch_process(&mut self, _process_id: u32, _space: &AddressSpace) {
        self.blocks.clear();
    }
    /// While debugging, [`CpuEnv::breakpoint`](crate::CpuEnv::breakpoint) is asked before each instruction. It can
    /// answer `true` after an access that it waits for.
    fn exact_breaks(&self) -> bool {
        true
    }
}

/// One decoded instruction, in user mode. The JIT calls it for instructions it does not translate, and the
/// PC advances here. After a fault it stays at the instruction.
///
/// It reports no ticks: before an SVC the caller has to.
pub fn execute(op: &DecodedOp, state: &mut CpuState, cx: &mut RunContext<'_>) -> Option<Halt> {
    execute_with(op, state, None, cx)
}

fn execute_with(
    op: &DecodedOp,
    state: &mut CpuState,
    system: Option<&mut SystemState>,
    cx: &mut RunContext<'_>,
) -> Option<Halt> {
    let mut core = Core { state, system, cx };
    let next = if core.condition_holds(op.condition) { core.execute(op) } else { Next::Advance };
    let pc = &mut state.ctx.r[15];
    match next {
        Next::Advance => *pc = pc.wrapping_add(op.size.into()),
        Next::Jumped => {}
        Next::Fault => return Some(Halt::Fault { pc: VAddr(*pc) }),
        Next::Reschedule => return Some(Halt::Reschedule),
    }
    aligned_pc(state);
    None
}

enum Next {
    /// To the instruction behind this one, also if it wrote r15 as if that were any register.
    Advance,
    /// The PC is where it should be.
    Jumped,
    Fault,
    Reschedule,
}

struct Core<'a, 'b> {
    state: &'a mut CpuState,
    /// `None` in user mode.
    system: Option<&'a mut SystemState>,
    cx: &'a mut RunContext<'b>,
}

impl Core<'_, '_> {
    /// For r15 the address of the instruction. That is what the C++ reads where the manual does not allow r15.
    fn reg(&self, index: usize) -> u32 {
        self.state.ctx.r[index]
    }
    /// r15 is two instructions ahead.
    fn operand(&self, index: usize) -> u32 {
        let ahead = if self.is(THUMB) { 4 } else { 8 };
        self.reg(index).wrapping_add(if index == 15 { ahead } else { 0 })
    }
    /// Like `operand`, but r15 is aligned to words, which matters in Thumb.
    fn base(&self, index: usize) -> u32 {
        if index == 15 { self.operand(15) & !3 } else { self.reg(index) }
    }
    fn set(&mut self, index: usize, value: u32) {
        self.state.ctx.r[index] = value;
    }
    fn set_pair(&mut self, first: usize, [low, high]: [u32; 2]) {
        self.set(first, low);
        if first < 15 {
            self.set(first + 1, high);
        }
    }
    fn set_long(&mut self, low: usize, high: usize, value: u64) {
        self.set(low, value as u32);
        self.set(high, (value >> 32) as u32);
    }

    fn is(&self, flag: u32) -> bool {
        self.state.ctx.cpsr & flag != 0
    }
    fn put(&mut self, flag: u32, on: bool) {
        self.state.ctx.cpsr = self.state.ctx.cpsr & !flag | if on { flag } else { 0 };
    }
    /// Q stays set.
    fn note_saturation(&mut self, saturated: bool) {
        self.state.ctx.cpsr |= if saturated { Q } else { 0 };
    }
    fn set_nz(&mut self, value: u32) {
        self.put(N, value & N != 0);
        self.put(Z, value == 0);
    }

    fn condition_holds(&self, condition: u8) -> bool {
        let (n, z, c, v) = (self.is(N), self.is(Z), self.is(C), self.is(V));
        let holds = match condition >> 1 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            6 => !z && n == v,
            _ => return true,
        };
        holds == (condition & 1 == 0)
    }

    fn read<T: bytemuck::Pod>(&self, address: u32) -> T {
        read_data(self.state, self.cx.space, VAddr(address))
    }
    fn write<T: bytemuck::Pod>(&self, address: u32, value: T) {
        write_data(self.state, self.cx.space, VAddr(address), value);
    }

    fn has_spsr(&self) -> bool {
        self.system.as_ref().is_some_and(|system| system.has_spsr())
    }
    fn is_privileged(&self) -> bool {
        self.system.as_ref().is_some_and(|system| system.is_privileged())
    }
    fn spsr(&self) -> u32 {
        self.system.as_ref().map_or(0, |system| system.spsr)
    }
    /// To the mode in the CPSR.
    fn enter_mode(&mut self) {
        let mode = self.state.ctx.cpsr & MODE;
        if let Some(system) = &mut self.system {
            system.change_mode(self.state, mode);
        }
    }
    /// Loading the PC with the S or `^` bit. User and system mode have nothing to return from.
    fn restore_status(&mut self) {
        if self.has_spsr() {
            self.state.ctx.cpsr = self.spsr();
            self.enter_mode();
        }
    }

    /// To the address, in Thumb if its lowest bit is set.
    fn branch_exchange(&mut self, target: u32) -> Next {
        self.put(THUMB, target & 1 != 0);
        self.set(15, target & !1);
        Next::Jumped
    }
    /// For `lr`.
    fn return_address(&self, op: &DecodedOp) -> u32 {
        self.reg(15).wrapping_add(op.size.into()) | u32::from(self.is(THUMB))
    }

    fn execute(&mut self, op: &DecodedOp) -> Next {
        use Handler::*;
        let (rd, rn, rm) = (op.rd(), op.rn(), op.rm());
        match op.handler {
            Undefined | Bkpt => return Next::Fault,

            Adc | Add | And | Bic | Cmn | Cmp | Eor | Mov | Mvn | Orr | Rsb | Rsc | Sbc | Sub | Teq | Tst => {
                return self.data_processing(op);
            }

            B => {
                if op.links() {
                    self.set(14, self.return_address(op));
                }
                self.set(15, self.operand(15).wrapping_add_signed(op.branch_offset()));
                return Next::Jumped;
            }
            BlxImmediate => {
                let target = self.operand(15).wrapping_add_signed(op.branch_offset());
                self.set(14, self.return_address(op));
                return self.branch_exchange(target | 1);
            }
            BlxRegister => {
                let target = self.reg(rm);
                self.set(14, self.return_address(op));
                return self.branch_exchange(target);
            }
            // The console has no Jazelle, and then `bxj` is `bx`.
            Bx | Bxj => return self.branch_exchange(self.operand(rm)),
            ThumbB | ThumbBCond => {
                self.set(15, self.operand(15).wrapping_add_signed(op.branch_offset()));
                return Next::Jumped;
            }
            ThumbBlPrefix => self.set(14, self.operand(15).wrapping_add_signed(op.branch_offset())),
            ThumbBlSuffix | ThumbBlxSuffix => {
                let target = self.reg(14).wrapping_add_signed(op.branch_offset());
                self.set(14, self.return_address(op));
                if op.handler == ThumbBlSuffix {
                    self.set(15, target);
                } else {
                    self.branch_exchange(target & !3);
                }
                return Next::Jumped;
            }
            Svc => return self.supervisor_call(op),

            Ldr | Ldrb | Ldrbt | Ldrd | Ldrh | Ldrsb | Ldrsh | Ldrt | Str | Strb | Strbt | Strd | Strh | Strt => {
                return self.load_store(op);
            }
            Ldm => return self.load_multiple(op),
            Stm => self.store_multiple(op),
            Ldrex | Ldrexb | Ldrexh | Ldrexd => self.load_exclusive(op),
            Strex | Strexb | Strexh | Strexd => {
                let stored = self.store_exclusive(op);
                self.set(rd, u32::from(!stored));
            }
            Clrex => self.cx.monitor.clear(self.cx.core),
            Swp => {
                let address = self.reg(rn);
                let old = self.read(address);
                self.write(address, self.reg(rm));
                self.set(rd, old);
            }
            Swpb => {
                let address = self.reg(rn);
                let old: u8 = self.read(address);
                self.write(address, self.reg(rm) as u8);
                self.set(rd, old.into());
            }

            Mla | Mul | Smla | Smlad | Smlal | Smlald | Smlalxy | Smlaw | Smlsd | Smlsld | Smmla | Smmls | Smmul
            | Smuad | Smul | Smull | Smulw | Smusd | Umaal | Umlal | Umull | Usad8 | Usada8 => self.multiply(op),

            Clz => self.set(rd, self.reg(rm).leading_zeros()),
            Rev => self.set(rd, self.reg(rm).swap_bytes()),
            Rev16 => self.set(rd, self.reg(rm).swap_bytes().rotate_right(16)),
            Revsh => self.set(rd, alu::half(self.reg(rm).swap_bytes(), true) as u32),
            Pkhbt => {
                self.set(rd, self.reg(rn) & 0xFFFF | self.reg(rm) << op.pack_shift() & 0xFFFF_0000);
            }
            Pkhtb => {
                // An amount of 0 means 32. By 31 the low half is the same.
                let amount = if op.pack_shift() == 0 { 31 } else { op.pack_shift() };
                self.set(rd, (self.reg(rm) as i32 >> amount) as u32 & 0xFFFF | self.reg(rn) & 0xFFFF_0000);
            }
            Sel => {
                let mask = (0..4).filter(|i| self.is(1 << (GE + i))).fold(0, |mask, i| mask | 0xFF << (i * 8));
                self.set(rd, self.reg(rn) & mask | self.reg(rm) & !mask);
            }
            Sxtb | Sxtab | Sxth | Sxtah | Uxtb | Uxtab | Uxth | Uxtah | Sxtb16 | Sxtab16 | Uxtb16 | Uxtab16 => {
                self.extend(op);
            }

            // The first operand is `rm`, and `rn` is the one that is doubled.
            Qadd => self.saturating(op, self.reg(rn), false),
            Qsub => self.saturating(op, self.reg(rn), true),
            Qdadd | Qdsub => {
                let value = self.reg(rn) as i32;
                self.note_saturation(value.checked_add(value).is_none());
                self.saturating(op, value.saturating_add(value) as u32, op.handler == Qdsub);
            }
            Ssat | Usat => {
                let (shift, amount) = op.saturation_shift();
                let (value, _) = alu::shift(shift, self.reg(rm), amount, false);
                let (value, saturated) = alu::saturate(value as i32, op.saturation(), op.handler == Ssat);
                self.set(rd, value);
                self.note_saturation(saturated);
            }
            Ssat16 | Usat16 => {
                let (value, saturated) = alu::saturate_halves(self.reg(rm), op.saturation(), op.handler == Ssat16);
                self.set(rd, value);
                self.note_saturation(saturated);
            }
            Sadd16 | Saddsubx | Ssubaddx | Ssub16 | Sadd8 | Ssub8 | Qadd16 | Qaddsubx | Qsubaddx | Qsub16 | Qadd8
            | Qsub8 | Shadd16 | Shaddsubx | Shsubaddx | Shsub16 | Shadd8 | Shsub8 | Uadd16 | Uaddsubx | Usubaddx
            | Usub16 | Uadd8 | Usub8 | Uqadd16 | Uqaddsubx | Uqsubaddx | Uqsub16 | Uqadd8 | Uqsub8 | Uhadd16
            | Uhaddsubx | Uhsubaddx | Uhsub16 | Uhadd8 | Uhsub8 => {
                let (value, greater) = alu::parallel(self.reg(rn), self.reg(rm), op.raw >> 20 & 7, op.raw >> 5 & 7);
                self.set(rd, value);
                if let Some(greater) = greater {
                    self.state.ctx.cpsr = self.state.ctx.cpsr & !(15 << GE) | greater << GE;
                }
            }

            Mrs => self.set(rd, if op.uses_spsr() { self.spsr() } else { self.state.ctx.cpsr }),
            Msr => self.write_status(op),
            Cps => {
                if self.is_privileged() {
                    let change = op.change_state();
                    if let Some(off) = change.interrupts {
                        self.put(change.mask, off);
                    }
                    if let Some(mode) = change.mode {
                        self.state.ctx.cpsr = self.state.ctx.cpsr & !MODE | mode;
                        self.enter_mode();
                    }
                }
            }
            Setend => {
                self.put(BIG_ENDIAN, op.big_endian());
                log::warn!("SETEND {} executed", if op.big_endian() { "BE" } else { "LE" });
            }
            Srs => {
                // As in the C++: with the stack pointer of this mode, and the bits of the mode count as registers.
                let address = self.block_address(op);
                self.write(address, self.reg(14));
                self.write(address.wrapping_add(4), self.spsr());
            }
            Rfe => {
                // As in the C++, which keeps flags, Thumb and mode elsewhere and does not load them from here.
                const KEPT: u32 = N | Z | C | V | THUMB;
                let address = self.block_address(op);
                self.state.ctx.cpsr = self.read::<u32>(address) & !KEPT | self.state.ctx.cpsr & KEPT;
                self.set(15, self.read(address.wrapping_add(4)));
                return Next::Jumped;
            }
            Mrc => self.read_coprocessor(op),
            Mcr => self.write_coprocessor(op),
            // The MPCore has no register that these reach.
            Mcrr | Mrrc => log::error!("{:?} executed: {:08X}", op.handler, op.raw),
            // Hints, and what the C++ passes over without a word.
            Nop | Pld | Sev | Wfe | Wfi | Yield | Ldc | Stc => {}

            VfpData | Vldm | Vldr | VmovDouble | VmovFromElement | VmovSingle | VmovToElement | VmovTwoSingles
            | Vmrs | Vmsr | Vstm | Vstr => {
                if !vfp::execute(op, self.state, self.system.as_deref_mut(), self.cx.space) {
                    return Next::Fault;
                }
            }
        }
        Next::Advance
    }

    fn data_processing(&mut self, op: &DecodedOp) -> Next {
        use Handler::*;
        let decoded = op.data_processing();
        let carry = self.is(C);
        let mut a = self.operand(decoded.rn);
        let (b, shifter_carry) = match decoded.operand {
            Operand2::Immediate { value, rotated } => {
                a = self.base(decoded.rn);
                (value, if rotated { value & N != 0 } else { carry })
            }
            Operand2::ShiftByImmediate { rm, shift, amount } => alu::shift(shift, self.operand(rm), amount, carry),
            Operand2::ShiftByRegister { rm, shift, rs } => {
                alu::shift(shift, self.operand(rm), self.operand(rs) & 0xFF, carry)
            }
        };
        let logical = |value| (value, shifter_carry, None);
        let sum = |a, b, carry| {
            let (value, carry, overflow) = alu::add_with_carry(a, b, carry);
            (value, carry, Some(overflow))
        };
        let (value, carry, overflow) = match op.handler {
            And | Tst => logical(a & b),
            Eor | Teq => logical(a ^ b),
            Orr => logical(a | b),
            Bic => logical(a & !b),
            Mov => logical(b),
            Mvn => logical(!b),
            Add | Cmn => sum(a, b, false),
            Adc => sum(a, b, carry),
            Sub | Cmp => sum(a, !b, true),
            Sbc => sum(a, !b, carry),
            Rsb => sum(!a, b, true),
            Rsc => sum(!a, b, carry),
            other => unreachable!("{other:?} is not data processing"),
        };

        let compares = matches!(op.handler, Tst | Teq | Cmp | Cmn);
        let to_pc = !compares && decoded.rd == 15;
        if !compares {
            self.set(decoded.rd, value);
        }
        if decoded.set_flags && to_pc {
            self.restore_status();
        } else if decoded.set_flags || compares {
            self.set_nz(value);
            self.put(C, carry);
            if let Some(overflow) = overflow {
                self.put(V, overflow);
            }
        }
        if to_pc { Next::Jumped } else { Next::Advance }
    }

    fn supervisor_call(&mut self, op: &DecodedOp) -> Next {
        // First, as in the recompiler: what the kernel looks at and what it changes is the thread after the call.
        self.set(15, self.reg(15).wrapping_add(op.size.into()));
        let exit = self.cx.env.svc(self.state, op.svc_number());
        // The kernel comes back with an exception return, which clears the reservation.
        self.cx.monitor.clear(self.cx.core);
        match exit {
            SvcExit::Continue => Next::Jumped,
            SvcExit::Stop => Next::Reschedule,
        }
    }

    /// Where the access goes. The base register is written back here, before a load writes the same one.
    fn address(&mut self, op: &DecodedOp) -> u32 {
        let access = op.load_store();
        let offset = match access.offset {
            Offset::Immediate(value) => value,
            Offset::Register { rm, shift, amount } => alu::shift(shift, self.base(rm), amount, self.is(C)).0,
        };
        let moved = |base: u32| if access.add { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let base = self.base(access.rn);
        match access.index {
            Index::Offset => moved(base),
            Index::Pre => {
                self.set(access.rn, moved(base));
                moved(base)
            }
            Index::Post => {
                self.set(access.rn, moved(self.reg(access.rn)));
                base
            }
        }
    }

    /// `ldrt` and its like differ only in the permissions they are checked against, and there are none here.
    fn load_store(&mut self, op: &DecodedOp) -> Next {
        use Handler::*;
        let address = self.address(op);
        let rt = op.rd();
        let value = match op.handler {
            Ldr if rt == 15 => {
                let target = self.read(address);
                return self.branch_exchange(target);
            }
            Ldr | Ldrt => self.read(address),
            Ldrb | Ldrbt => self.read::<u8>(address).into(),
            Ldrh => self.read::<u16>(address).into(),
            Ldrsb => self.read::<i8>(address) as u32,
            Ldrsh => self.read::<i16>(address) as u32,
            // Two accesses: the console has no LPAE, with which it would be one.
            Ldrd => {
                let low = self.read(address);
                self.set_pair(rt, [low, self.read(address.wrapping_add(4))]);
                return Next::Advance;
            }
            Str | Strt => {
                self.write(address, self.operand(rt));
                return Next::Advance;
            }
            Strb | Strbt => {
                self.write(address, self.reg(rt) as u8);
                return Next::Advance;
            }
            Strh => {
                self.write(address, self.reg(rt) as u16);
                return Next::Advance;
            }
            Strd => {
                self.write(address, self.reg(rt));
                if rt < 15 {
                    self.write(address.wrapping_add(4), self.reg(rt + 1));
                }
                return Next::Advance;
            }
            other => unreachable!("{other:?} is not a load or store"),
        };
        self.set(rt, value);
        Next::Advance
    }

    /// The lowest address of a block. The base register is written back here.
    fn block_address(&mut self, op: &DecodedOp) -> u32 {
        let block = op.block_transfer();
        let size = block.registers.count_ones() * 4;
        let base = self.base(block.rn);
        if block.write_back {
            let base = self.reg(block.rn);
            self.set(block.rn, if block.add { base.wrapping_add(size) } else { base.wrapping_sub(size) });
        }
        match (block.add, block.before) {
            (true, false) => base,
            (true, true) => base.wrapping_add(4),
            (false, false) => base.wrapping_sub(size).wrapping_add(4),
            (false, true) => base.wrapping_sub(size),
        }
    }

    /// r13 or r14 of user mode, for `^` in another one.
    fn user_register(&mut self, index: usize) -> Option<&mut u32> {
        let system = self.system.as_mut().filter(|system| matches!(index, 13 | 14) && system.is_privileged())?;
        Some(&mut system.user_sp_lr()[index - 13])
    }

    fn load_multiple(&mut self, op: &DecodedOp) -> Next {
        let block = op.block_transfer();
        let loads_pc = block.registers & 1 << 15 != 0;
        let mut address = self.block_address(op);
        for index in (0..15).filter(|index| block.registers & 1 << index != 0) {
            let value = self.read(address);
            address = address.wrapping_add(4);
            match self.user_register(index).filter(|_| block.user && !loads_pc) {
                Some(register) => *register = value,
                None => self.set(index, value),
            }
        }
        if !loads_pc {
            return Next::Advance;
        }
        if block.user {
            // A return from an exception. The mode it goes back to comes from the SPSR, and Thumb with it.
            self.restore_status();
            self.set(15, self.read(address));
            return Next::Jumped;
        }
        let target = self.read(address);
        self.branch_exchange(target)
    }

    fn store_multiple(&mut self, op: &DecodedOp) {
        let block = op.block_transfer();
        let old_base = self.reg(block.rn);
        let mut address = self.block_address(op);
        for index in (0..16).filter(|index| block.registers & 1 << index != 0) {
            let value = match self.user_register(index).filter(|_| block.user) {
                Some(register) => *register,
                None if index == block.rn && index != 15 && !block.user => old_base,
                None => self.operand(index),
            };
            self.write(address, value);
            address = address.wrapping_add(4);
        }
    }

    /// The monitor compares the bytes in memory, so their order is changed on this side of it.
    fn word_in_order(&self, value: u32) -> u32 {
        if self.is(BIG_ENDIAN) { value.swap_bytes() } else { value }
    }

    fn load_exclusive(&mut self, op: &DecodedOp) {
        let (monitor, core, space) = (self.cx.monitor, self.cx.core, self.cx.space);
        let address = VAddr(self.reg(op.rn()));
        let value = match op.handler {
            Handler::Ldrexb => monitor.load::<u8>(core, space, address).into(),
            Handler::Ldrexh => {
                let value = monitor.load::<u16>(core, space, address);
                if self.is(BIG_ENDIAN) { value.swap_bytes() } else { value }.into()
            }
            Handler::Ldrexd => {
                let value = monitor.load::<u64>(core, space, address);
                self.set_pair(op.rd(), [value as u32, (value >> 32) as u32].map(|word| self.word_in_order(word)));
                return;
            }
            _ => self.word_in_order(monitor.load(core, space, address)),
        };
        self.set(op.rd(), value);
    }

    fn store_exclusive(&mut self, op: &DecodedOp) -> bool {
        let (monitor, core, space) = (self.cx.monitor, self.cx.core, self.cx.space);
        let address = VAddr(self.reg(op.rn()));
        let value = self.reg(op.rm());
        match op.handler {
            Handler::Strexb => monitor.store(core, space, address, value as u8),
            Handler::Strexh => {
                let value = value as u16;
                monitor.store(core, space, address, if self.is(BIG_ENDIAN) { value.swap_bytes() } else { value })
            }
            Handler::Strexd => {
                let high = if op.rm() < 15 { self.reg(op.rm() + 1) } else { 0 };
                let [low, high] = [value, high].map(|word| u64::from(self.word_in_order(word)));
                monitor.store(core, space, address, high << 32 | low)
            }
            _ => monitor.store(core, space, address, self.word_in_order(value)),
        }
    }

    fn multiply(&mut self, op: &DecodedOp) {
        use Handler::*;
        let m = op.multiply();
        let [rm, rs] = [m.rm, m.rs].map(|index| self.reg(index));
        let accumulator = self.reg(m.ra);
        // What `smuad`, `smmul` and `usad8` have in place of a register.
        let optional = if m.ra == 15 { 0 } else { accumulator };
        // The two registers of a 64-bit result, before.
        let long = u64::from(self.reg(m.rd)) << 32 | u64::from(accumulator);
        let signed_product = i64::from(rm as i32) * i64::from(rs as i32);
        let unsigned_product = u64::from(rm) * u64::from(rs);
        let half_product = alu::half(rm, m.x) * alu::half(rs, m.y);
        let subtract = m.y;

        let result = match op.handler {
            Mul | Mla => {
                let value = rm.wrapping_mul(rs).wrapping_add(if op.handler == Mla { accumulator } else { 0 });
                self.set(m.rd, value);
                if m.set_flags {
                    self.set_nz(value);
                }
                return;
            }
            Umull | Umlal | Smull | Smlal => {
                let product =
                    if matches!(op.handler, Umull | Umlal) { unsigned_product } else { signed_product as u64 };
                let value = product.wrapping_add(if matches!(op.handler, Umlal | Smlal) { long } else { 0 });
                self.set_long(m.ra, m.rd, value);
                if m.set_flags {
                    self.put(N, value >> 63 != 0);
                    self.put(Z, value == 0);
                }
                return;
            }
            // This one cannot overflow.
            Umaal => {
                return self.set_long(
                    m.ra,
                    m.rd,
                    unsigned_product + u64::from(accumulator) + u64::from(self.reg(m.rd)),
                );
            }
            Smlalxy => return self.set_long(m.ra, m.rd, long.wrapping_add_signed(half_product.into())),
            Smul => half_product as u32,
            Smla => {
                let (value, overflow) = half_product.overflowing_add(accumulator as i32);
                self.note_saturation(overflow);
                value as u32
            }
            Smulw | Smlaw => {
                let product = (i64::from(rm as i32) * i64::from(alu::half(rs, m.y))) >> 16;
                let value = product + if op.handler == Smlaw { i64::from(accumulator as i32) } else { 0 };
                self.note_saturation(i32::try_from(value).is_err());
                value as u32
            }
            Smlad | Smuad | Smlsd | Smusd | Smlald | Smlsld => {
                let rs = if m.x { rs.rotate_right(16) } else { rs };
                let [low, high] = [false, true].map(|high| alu::half(rm, high) * alu::half(rs, high));
                let sum = i64::from(low) + if subtract { -i64::from(high) } else { high.into() };
                if matches!(op.handler, Smlald | Smlsld) {
                    return self.set_long(m.ra, m.rd, long.wrapping_add_signed(sum));
                }
                let (value, overflow) = (sum as i32).overflowing_add(optional as i32);
                self.note_saturation(overflow || i32::try_from(sum).is_err());
                value as u32
            }
            Smmla | Smmls | Smmul => {
                let addend = i64::from(optional) << 32;
                let sum = if subtract && m.ra != 15 {
                    addend.wrapping_sub(signed_product)
                } else {
                    addend.wrapping_add(signed_product)
                };
                (sum.wrapping_add(if m.x { 0x8000_0000 } else { 0 }) >> 32) as u32
            }
            Usad8 | Usada8 => alu::absolute_differences(rm, rs).wrapping_add(optional),
            other => unreachable!("{other:?} is not a multiplication"),
        };
        self.set(m.rd, result);
    }

    /// `rm` plus or minus `b`, saturated.
    fn saturating(&mut self, op: &DecodedOp, b: u32, subtract: bool) {
        let (a, b) = (self.reg(op.rm()) as i32, b as i32);
        let (exact, value) =
            if subtract { (a.checked_sub(b), a.saturating_sub(b)) } else { (a.checked_add(b), a.saturating_add(b)) };
        self.note_saturation(exact.is_none());
        self.set(op.rd(), value as u32);
    }

    /// `sxtb`, `uxtah` and their like. Without an addend `rn` is 15.
    fn extend(&mut self, op: &DecodedOp) {
        use Handler::*;
        let value = self.reg(op.rm()).rotate_right(op.rotation());
        let addend = if op.rn() == 15 { 0 } else { self.reg(op.rn()) };
        let result = match op.handler {
            Sxtb | Sxtab => addend.wrapping_add_signed((value as i8).into()),
            Uxtb | Uxtab => addend.wrapping_add(value & 0xFF),
            Sxth | Sxtah => addend.wrapping_add_signed((value as i16).into()),
            Uxth | Uxtah => addend.wrapping_add(value & 0xFFFF),
            _ => {
                let signed = matches!(op.handler, Sxtb16 | Sxtab16);
                let [low, high] = [0, 16].map(|at| {
                    let byte = (value >> at) as u8;
                    (addend >> at).wrapping_add(if signed { byte as i8 as u32 } else { byte.into() })
                });
                low & 0xFFFF | high << 16
            }
        };
        self.set(op.rd(), result);
    }

    fn write_status(&mut self, op: &DecodedOp) {
        // Bits that each mode may write, those that others than user mode may write, and Jazelle and Thumb.
        const USER: u32 = 0xF80F_0200;
        const PRIVILEGED: u32 = 0x0000_01DF;
        const STATE: u32 = 0x0100_0020;
        let value = op.status_immediate().unwrap_or_else(|| self.reg(op.rm()));
        let with = |old: u32, mask: u32| old & !mask | value & mask;
        if op.uses_spsr() {
            if let Some(system) = self.system.as_mut().filter(|system| system.has_spsr()) {
                system.spsr = with(system.spsr, op.status_mask() & (USER | PRIVILEGED | STATE));
            }
            return;
        }
        let writable = match self.is_privileged() {
            false => USER,
            // Unpredictable. Nothing is written.
            true if value & STATE != 0 => 0,
            true => USER | PRIVILEGED,
        };
        self.state.ctx.cpsr = with(self.state.ctx.cpsr, op.status_mask() & writable);
        self.enter_mode();
    }

    /// Coprocessors other than 15 are passed over, as in the C++.
    fn read_coprocessor(&mut self, op: &DecodedOp) {
        let c = op.coprocessor();
        if c.number != 15 {
            return;
        }
        let value = match &self.system {
            Some(system) => system.cp15_read(self.state, c.crn, c.op1, c.crm, c.op2),
            None => cp15_read(self.state, c.op1, c.crn, c.crm, c.op2).unwrap_or(0),
        };
        if c.rd == 15 {
            const NZCV: u32 = N | Z | C | V;
            self.state.ctx.cpsr = self.state.ctx.cpsr & !NZCV | value & NZCV;
        } else {
            self.set(c.rd, value);
        }
    }
    fn write_coprocessor(&mut self, op: &DecodedOp) {
        let c = op.coprocessor();
        if c.number != 15 || c.rd == 15 {
            return;
        }
        let value = self.reg(c.rd);
        match &mut self.system {
            Some(system) => system.cp15_write(self.state, c.crn, c.op1, c.crm, c.op2, value),
            None => {
                cp15_write(self.state, c.op1, c.crn, c.crm, c.op2, value);
            }
        }
    }
}

#[cfg(test)]
mod tests;
