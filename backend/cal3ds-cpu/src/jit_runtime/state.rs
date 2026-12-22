// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-jit-runtime`: what translated code works on: the state, its stack frame, and the host's registers at a call.

use super::Frame;
use crate::jit_asm::{Location, abi, host_reg};
use crate::jit_direct::Layout;
use cal3ds_api::{CpuState, VAddr};
use std::mem::offset_of;
use std::sync::atomic::AtomicPtr;

/// The bits of FPSCR that the host's FPSR holds: QC and the exceptions there have been.
const FPSR_BITS: u32 = 0x0800_009F;
const NZCV: u32 = 0xF000_0000;
const Q: u32 = 1 << 27;
/// J, A, I, F and the mode.
const OTHER_CPSR_BITS: u32 = 0x0100_01DF;

/// The registers as translated code has them, at [`host_reg::STATE`] while it runs. Those of [`abi::GUEST_GPR`] and
/// [`abi::guest_fpr`], N, Z, C and V and the FPSR are here only before and after a run. Code finds the fields by
/// `offset_of!`.
#[repr(C, align(16))]
pub struct State {
    /// N, Z, C and V where CPSR has them.
    pub nzcv: u32,
    /// Q where CPSR has it, and nothing else.
    pub q: u32,
    pub other_cpsr_bits: u32,
    /// A byte of ones for each of GE that is set.
    pub ge: u32,
    pub fpsr: u32,
    /// N, Z, C and V of FPSCR, in bits 31 to 28.
    pub fpsr_nzcv: u32,
    pub regs: [u32; 16],
    /// The upper half of the [`Location`]. It has to be right behind the PC: both are read and written at once.
    pub upper: u32,
    unused: u32,
    pub fp: [u32; 64],
    /// 1 from `ldrex` to the next `strex` or `clrex`. The monitor of `RunContext` learns of a 0 when the run ends.
    pub exclusive: u32,
    pub tls: u32,
    pub uprw: u32,
    /// Addresses of `uprw` and `tls`, by opcode 2 of the instruction: see `jit_direct::Config::thread_words`.
    pub thread_words: [*const u32; 8],
    pub(super) frame: *mut Frame,
    /// What [`host_reg::ENTRY_TABLE`] holds when code is entered.
    pub(super) entry_table: *const u32,
    /// `PageTable::ptrs`, or null: then code asks the runtime for what it does not do by the view.
    pub page_table: *const AtomicPtr<u8>,
}

impl State {
    /// In a box, because `thread_words` point into it.
    pub fn new() -> Box<Self> {
        let mut state = Box::new(Self {
            nzcv: 0,
            q: 0,
            other_cpsr_bits: 0,
            ge: 0,
            fpsr: 0,
            fpsr_nzcv: 0,
            regs: [0; 16],
            upper: 0,
            unused: 0,
            fp: [0; 64],
            exclusive: 0,
            tls: 0,
            uprw: 0,
            thread_words: [std::ptr::null(); 8],
            frame: std::ptr::null_mut(),
            entry_table: std::ptr::null(),
            page_table: std::ptr::null(),
        });
        let at: *const Self = &*state;
        // SAFETY: only addresses are taken.
        unsafe {
            state.thread_words[2] = &raw const (*at).uprw;
            state.thread_words[3] = &raw const (*at).tls;
        }
        state
    }
    /// The bits of `jit_direct::Config::thread_words`.
    pub const THREAD_WORDS: u8 = 1 << 2 | 1 << 3;

    pub fn layout() -> Layout {
        const { assert!(offset_of!(State, upper) == offset_of!(State, regs) + 64) };
        Layout {
            pc: PC,
            fp_registers: offset_of!(State, fp) as u32,
            fpscr_nzcv: offset_of!(State, fpsr_nzcv) as u32,
            thread_words: offset_of!(State, thread_words) as u32,
            dispatch_table: offset_of!(StackFrame, dispatch_table) as u32,
            page_access: offset_of!(StackFrame, page_access) as u32,
        }
    }

    pub fn location(&self) -> Location {
        Location(self.regs[15] as u64 | (self.upper as u64) << 32)
    }

    pub fn cpsr(&self) -> u32 {
        let ge = (0..4).fold(0, |ge, n| ge | (self.ge >> (8 * n + 7) & 1) << (16 + n));
        self.nzcv | self.q | ge | self.location().cpsr().value() | self.other_cpsr_bits
    }
    pub fn fpscr(&self) -> u32 {
        self.upper & 0xFFFF_0000 | self.fpsr & FPSR_BITS | self.fpsr_nzcv
    }

    /// All but `exclusive`.
    pub fn take(&mut self, cpu: &CpuState) {
        let (cpsr, fpscr) = (cpu.ctx.cpsr, cpu.ctx.fpscr);
        self.nzcv = cpsr & NZCV;
        self.q = cpsr & Q;
        self.ge = (0..4).fold(0, |ge, n| ge | if cpsr >> (16 + n) & 1 != 0 { 0xFF << (8 * n) } else { 0 });
        self.other_cpsr_bits = cpsr & OTHER_CPSR_BITS;
        self.fpsr = fpscr & FPSR_BITS;
        self.fpsr_nzcv = fpscr & NZCV;
        self.regs = cpu.ctx.r;
        self.upper = (Location::new(VAddr(0), cpsr, fpscr).0 >> 32) as u32;
        self.fp = cpu.ctx.fpr;
        self.tls = cpu.tls;
        self.uprw = cpu.uprw;
    }
    pub fn give(&self, cpu: &mut CpuState) {
        cpu.ctx.r = self.regs;
        cpu.ctx.cpsr = self.cpsr();
        cpu.ctx.fpr = self.fp;
        cpu.ctx.fpscr = self.fpscr();
        cpu.tls = self.tls;
        cpu.uprw = self.uprw;
    }
}

/// Of the PC in [`State`].
pub const PC: u32 = offset_of!(State, regs) as u32 + 60;

/// What the stack pointer points at in translated code.
#[repr(C, align(16))]
pub struct StackFrame {
    /// For the register allocator.
    pub spill: [[u64; 2]; 64],
    /// What was left when it was last asked. See `Callout`: a call out that may let time pass asks anew.
    pub(super) cycles_to_run: i64,
    pub(super) host_fpcr: u32,
    /// The condition of a block's end (`SetCheckBit` of the IR), a byte in C++.
    pub check_bit: u32,
    /// The table of blocks by address, for code that looks a block up itself: see `jit_direct::Layout`.
    pub dispatch_table: *const DispatchEntry,
    /// Of the word that asks for a halt.
    pub halt: *const u32,
    pub page_access: *const u8,
    unused: u64,
}

/// A block the dispatcher was asked for, in the slot of its address. The dispatcher looks here first and only calls
/// out for the block if the slot holds another one: guest returns and indirect branches come through the dispatcher
/// thousands of times for each frame of a game.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct DispatchEntry {
    pub location: u64,
    pub code: u64,
}

impl DispatchEntry {
    /// With a location that no block has.
    pub const EMPTY: Self = Self { location: u64::MAX, code: 0 };
    pub const COUNT: usize = 1 << 16;

    /// Bits 2 to 17 of the address, of which the upper two are mixed with bits 0 and 1: Thumb code is at odd halfwords.
    pub fn slot(location: Location) -> usize {
        ((location.0 ^ location.0 << 16) >> 2) as usize & (Self::COUNT - 1)
    }
}

/// The host's registers as a trampoline stores them for the function it calls, and takes them from again.
#[repr(C, align(16))]
pub struct HostRegisters {
    pub x: [u64; 31],
    unused: u64,
    pub nzcv: u64,
    pub fpsr: u64,
    pub q: [[u64; 2]; 32],
}

impl HostRegisters {
    #[cfg(test)]
    pub fn zeroed() -> Self {
        Self { x: [0; 31], unused: 0, nzcv: 0, fpsr: 0, q: [[0; 2]; 32] }
    }

    /// Of a register of the guest.
    pub fn guest(&self, r: usize) -> u32 {
        self.x[abi::GUEST_GPR[r] as usize] as u32
    }

    /// The guest's registers from the host's into the state,
    pub fn give(&self, state: &mut State) {
        for r in 0..abi::GUEST_GPR.len() {
            state.regs[r] = self.guest(r);
        }
        for s in 0..abi::GUEST_FPR_COUNT_DIRECT {
            state.fp[s as usize] = self.q[abi::guest_fpr(s) as usize][0] as u32;
        }
        state.nzcv = self.nzcv as u32 & NZCV;
        state.fpsr = self.fpsr as u32 & FPSR_BITS;
    }
    /// and back, as every piece of code expects them.
    pub fn take(&mut self, state: &State) {
        for (r, host) in abi::GUEST_GPR.into_iter().enumerate() {
            self.x[host as usize] = state.regs[r] as u64;
        }
        // The stack pointer is the host's address of what it points at.
        self.x[abi::GUEST_GPR[13] as usize] |= self.x[host_reg::MEMORY as usize];
        for s in 0..abi::GUEST_FPR_COUNT_DIRECT {
            self.q[abi::guest_fpr(s) as usize] = [state.fp[s as usize] as u64, 0];
        }
        self.nzcv = state.nzcv as u64;
        self.fpsr = state.fpsr as u64;
        self.x[host_reg::ENTRY_TABLE as usize] = state.entry_table as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_go_in_and_come_out() {
        let mut state = State::new();
        for bit in 0..32 {
            for (cpsr, fpscr) in [(1u32 << bit, 0u32), (!(1 << bit), 0), (0, 1 << bit), (0, !(1 << bit))] {
                let mut cpu = CpuState::default();
                cpu.ctx.r = std::array::from_fn(|r| r as u32 * 0x0101_0101);
                cpu.ctx.fpr = std::array::from_fn(|s| (s as u32).wrapping_mul(0x1000_1001));
                (cpu.ctx.cpsr, cpu.ctx.fpscr, cpu.ctx.fpexc, cpu.tls, cpu.uprw) = (cpsr, fpscr, 7, 8, 9);
                state.take(&cpu);
                assert_eq!(state.location(), Location::new(VAddr(cpu.ctx.r[15]), cpsr, fpscr));
                let mut back = CpuState::default();
                back.ctx.fpexc = 7; // Translated code has nothing to do with it.
                state.give(&mut back);
                // What neither register has on the ARM11, or what code never looks at, is lost as in the C++.
                cpu.ctx.cpsr &= !0x00F0_0000;
                cpu.ctx.fpscr &= 0xFFF7_009F;
                assert_eq!(back, cpu, "bit {bit}");
            }
        }
        state.ge = 0xFF00_00FF;
        (state.nzcv, state.q, state.other_cpsr_bits, state.upper) = (0, 0, 0, 0);
        assert_eq!(state.cpsr(), 0b1001 << 16);
        // SAFETY: both point into the state.
        unsafe { assert_eq!((*state.thread_words[2], *state.thread_words[3]), (9, 8)) };
    }

    #[test]
    fn the_places_are_within_reach() {
        let layout = State::layout();
        assert!(layout.pc.is_multiple_of(4) && layout.pc <= 252);
        assert!(offset_of!(State, regs) <= 204 && layout.fp_registers <= 164 && layout.fp_registers.is_multiple_of(8));
        assert_eq!(size_of::<HostRegisters>() % 16, 0);
        assert_eq!(size_of::<StackFrame>() % 16, 0);
        assert_eq!(DispatchEntry::slot(Location(0x0010_0004)), 0x0001);
        assert_ne!(DispatchEntry::slot(Location(0x1_0000_1000)), DispatchEntry::slot(Location(0x1_0000_1002)));
    }

    #[test]
    fn guest_registers_through_the_hosts() {
        let mut state = State::new();
        state.regs = std::array::from_fn(|r| 0x100 + r as u32);
        state.fp = std::array::from_fn(|s| 0x200 + s as u32);
        (state.nzcv, state.fpsr) = (0x6000_0000, 0x11);
        let mut registers = HostRegisters::zeroed();
        registers.x[host_reg::MEMORY as usize] = 0x55_0000_0000;
        registers.take(&state);
        assert_eq!(registers.x[abi::GUEST_GPR[13] as usize], 0x55_0000_010D);
        assert_eq!(registers.x[abi::GUEST_GPR[14] as usize], 0x10E);
        let mut back = State::new();
        registers.give(&mut back);
        assert_eq!(back.regs[..15], state.regs[..15]);
        assert_eq!(back.fp[..24], state.fp[..24]);
        assert_eq!((back.nzcv, back.fpsr), (state.nzcv, state.fpsr));
    }
}
