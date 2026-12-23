// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-decode`: what the processor has besides [`CpuState`]: modes with their banks of registers, system
//! registers, and the order of bytes (`armstate.cpp`).
//!
//! Programs of the console run in user mode, so only the interpreter knows of this. What the C++ keeps here and the
//! backend has elsewhere: the reservation of `ldrex` is in [`ExclusiveMonitor`](crate::ExclusiveMonitor), breakpoints of
//! the debugger are in [`CpuEnv`](crate::CpuEnv), the thread registers of CP15 and FPSCR and FPEXC are in [`CpuState`].

use bytemuck::Pod;
use cal3ds_api::{CpuState, VAddr};
use cal3ds_mem::AddressSpace;

/// The modes in the low five bits of the CPSR.
pub mod mode {
    pub const USER: u32 = 16;
    pub const FIQ: u32 = 17;
    pub const IRQ: u32 = 18;
    pub const SVC: u32 = 19;
    pub const ABORT: u32 = 23;
    pub const UNDEFINED: u32 = 27;
    pub const SYSTEM: u32 = 31;
}

/// Loads and stores of data are big endian.
pub(crate) const CPSR_E: u32 = 1 << 9;
/// Asynchronous aborts, IRQ and FIQ are masked.
const CPSR_AIF: u32 = 0x1C0;

/// VFP registers that nothing can change.
pub const FPSID: u32 = 0x4101_20B4;
pub const MVFR0: u32 = 0x1111_1111;
pub const MVFR1: u32 = 0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bank {
    sp_lr: [u32; 2],
    spsr: u32,
}

/// The part of a core that user mode does not see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemState {
    mode: u32,
    /// The saved status register of the mode the core is in.
    pub spsr: u32,
    /// r13, r14 and the SPSR of the other modes. The first is of user and system mode, which have no SPSR.
    banks: [Bank; 6],
    fiq_high: [u32; 5],
    cp15: [u32; CP15.len()],
    /// The instruction registers of VFP exceptions, FPINST and FPINST2.
    pub fpinst: [u32; 2],
}

fn bank(mode: u32) -> Option<usize> {
    Some(match mode {
        mode::USER | mode::SYSTEM => 0,
        mode::FIQ => 1,
        mode::IRQ => 2,
        mode::SVC => 3,
        mode::ABORT => 4,
        mode::UNDEFINED => 5,
        _ => return None,
    })
}

impl SystemState {
    /// A core after its reset, in user mode. The stack pointer of 0x10000000 goes to supervisor mode, in which a reset
    /// ends.
    pub fn reset(cpu: &mut CpuState) -> Self {
        cpu.ctx.r[13] = 0x1000_0000;
        cpu.ctx.r[15] = 0;
        cpu.ctx.cpsr = CPSR_AIF | mode::SVC;
        cpu.ctx.fpscr = 0;
        cpu.ctx.fpexc = 0;
        let mut system = Self {
            mode: mode::SVC,
            spsr: 0,
            banks: Default::default(),
            fiq_high: [0; 5],
            cp15: CP15.map(|register| register.reset),
            fpinst: [0xEE00_0A00, 0],
        };
        system.change_mode(cpu, mode::USER);
        system
    }

    pub fn mode(&self) -> u32 {
        self.mode
    }
    pub fn is_privileged(&self) -> bool {
        self.mode != mode::USER
    }
    pub fn has_spsr(&self) -> bool {
        self.is_privileged() && self.mode != mode::SYSTEM
    }
    /// r13 and r14 of user mode, for `ldm` and `stm` with `^` from any other mode.
    pub fn user_sp_lr(&mut self) -> &mut [u32; 2] {
        &mut self.banks[0].sp_lr
    }

    /// Exchanges the banked registers. A mode that does not exist gets those of the mode before.
    ///
    /// As in the C++, r8 to r12 of the other modes are lost when FIQ mode is entered. Nothing on the console enters it.
    pub fn change_mode(&mut self, cpu: &mut CpuState, new: u32) {
        if new == self.mode || new == 0 {
            return;
        }
        let r = &mut cpu.ctx.r;
        if let Some(old) = bank(self.mode) {
            self.banks[old].sp_lr.copy_from_slice(&r[13..15]);
            if old != 0 {
                self.banks[old].spsr = self.spsr;
            }
            if self.mode == mode::FIQ {
                self.fiq_high.copy_from_slice(&r[8..13]);
            }
        }
        if let Some(next) = bank(new) {
            r[13..15].copy_from_slice(&self.banks[next].sp_lr);
            if next != 0 {
                self.spsr = self.banks[next].spsr;
            }
            if new == mode::FIQ {
                r[8..13].copy_from_slice(&self.fiq_high);
            }
        }
        cpu.ctx.cpsr = cpu.ctx.cpsr & !self.mode | new;
        self.mode = new;
    }

    /// `mrc p15`. A register that does not exist, or not for the mode, is logged and reads as zero.
    ///
    /// The other cores take that for an undefined instruction: see [`cp15_read`](crate::interface::cp15_read).
    pub fn cp15_read(&self, cpu: &CpuState, crn: u32, op1: u32, crm: u32, op2: u32) -> u32 {
        match (crn, op1, crm, op2) {
            (13, 0, 0, 2) => return cpu.uprw,
            (13, 0, 0, 3) => return cpu.tls,
            _ => {}
        }
        // The C++ does not look at `op1` for these.
        let any_op1 = crn == 13 && crm == 0;
        let found = CP15.iter().position(|r| (r.crn, r.crm, r.op2) == (crn, crm, op2) && (r.op1 == op1 || any_op1));
        match found {
            Some(index) if self.is_privileged() => self.cp15[index],
            _ => {
                log::error!("MRC CRn={crn}, CRm={crm}, OP1={op1} OP2={op2} is not implemented. Returning zero.");
                0
            }
        }
    }

    /// `mcr p15`. Cache and TLB maintenance and the barriers have nothing to do here, and nothing can read what was
    /// written to them, so they are ignored like registers that do not exist.
    pub fn cp15_write(&mut self, cpu: &mut CpuState, crn: u32, op1: u32, crm: u32, op2: u32, value: u32) {
        match (crn, op1, crm, op2) {
            (13, 0, 0, 2) => cpu.uprw = value,
            _ if !self.is_privileged() => {}
            (13, 0, 0, 3) => cpu.tls = value,
            (7, 0, 4, 0) => log::error!("Unimplemented virtual to physical address"),
            _ => {
                let found =
                    CP15.iter().position(|r| (r.crn, r.op1, r.crm, r.op2) == (crn, op1, crm, op2) && r.writable);
                if let Some(index) = found {
                    self.cp15[index] = value;
                }
            }
        }
    }
}

struct Cp15Register {
    crn: u32,
    op1: u32,
    crm: u32,
    op2: u32,
    reset: u32,
    writable: bool,
}

const fn read_only(crn: u32, op1: u32, crm: u32, op2: u32, reset: u32) -> Cp15Register {
    Cp15Register { crn, op1, crm, op2, reset, writable: false }
}
const fn read_write(crn: u32, op1: u32, crm: u32, op2: u32, reset: u32) -> Cp15Register {
    Cp15Register { crn, op1, crm, op2, reset, writable: true }
}

/// Registers that privileged modes can read, with the values of the ARM11 MPCore after a reset. There are none of the
/// hypervisor extensions.
const CP15: [Cp15Register; 43] = [
    read_only(0, 0, 0, 0, 0x410F_B024), // Main ID
    read_only(0, 0, 0, 1, 0),           // Cache type
    read_only(0, 0, 0, 3, 0x0000_0800), // TLB type
    read_only(0, 0, 0, 5, 0),           // CPU ID
    read_only(0, 0, 1, 0, 0x0000_0111), // Processor features
    read_only(0, 0, 1, 1, 0x0000_0001),
    read_only(0, 0, 1, 2, 0x0000_0002), // Debug features
    read_only(0, 0, 1, 4, 0x0110_0103), // Memory model features
    read_only(0, 0, 1, 5, 0x1002_0302),
    read_only(0, 0, 1, 6, 0x0122_2000),
    read_only(0, 0, 1, 7, 0),
    read_only(0, 0, 2, 0, 0x0010_0011), // Instruction set features
    read_only(0, 0, 2, 1, 0x1200_2111),
    read_only(0, 0, 2, 2, 0x1122_1011),
    read_only(0, 0, 2, 3, 0x0110_2131),
    read_only(0, 0, 2, 4, 0x0000_0141),
    read_write(1, 0, 0, 0, 0x0005_4078), // Control
    read_write(1, 0, 0, 1, 0x0000_000F), // Auxiliary control
    read_write(1, 0, 0, 2, 0),           // Coprocessor access control
    read_write(2, 0, 0, 0, 0),           // Translation table bases and control
    read_write(2, 0, 0, 1, 0),
    read_write(2, 0, 0, 2, 0),
    read_write(3, 0, 0, 0, 0), // Domain access control
    read_write(5, 0, 0, 0, 0), // Fault status of data and instructions
    read_write(5, 0, 0, 1, 0),
    read_write(6, 0, 0, 0, 0), // Fault address, watchpoint fault address
    read_write(6, 0, 0, 1, 0),
    read_only(7, 0, 4, 0, 0),             // Physical address
    read_write(9, 0, 0, 0, 0xFFFF_FFF0),  // Data cache lockdown
    read_write(10, 0, 0, 0, 0),           // TLB lockdown
    read_write(10, 0, 2, 0, 0x0009_8AA4), // Primary and normal region remap
    read_write(10, 0, 2, 1, 0x44E0_48E0),
    read_write(13, 0, 0, 0, 0),  // FCSE PID
    read_write(13, 0, 0, 1, 0),  // Context ID
    read_write(13, 0, 0, 4, 0),  // Thread ID, privileged only
    read_write(15, 0, 12, 0, 0), // Performance monitor control, cycle counter, counters
    read_write(15, 0, 12, 1, 0),
    read_write(15, 0, 12, 2, 0),
    read_write(15, 0, 12, 3, 0),
    read_write(15, 5, 5, 2, 0), // Main TLB lockdown
    read_write(15, 5, 6, 2, 0),
    read_write(15, 5, 7, 2, 0),
    read_write(15, 7, 1, 0, 0), // TLB debug control
];

fn in_guest_order<T: Pod>(cpu: &CpuState, mut value: T) -> T {
    if cpu.ctx.cpsr & CPSR_E != 0 {
        bytemuck::bytes_of_mut(&mut value).reverse();
    }
    value
}

/// Loads an integer of up to 8 bytes in the order of bytes that `setend` chose. Code is always little endian.
pub fn read_data<T: Pod>(cpu: &CpuState, space: &AddressSpace, addr: VAddr) -> T {
    in_guest_order(cpu, space.read(addr))
}
/// Stores an integer of up to 8 bytes in the order of bytes that `setend` chose.
pub fn write_data<T: Pod>(cpu: &CpuState, space: &AddressSpace, addr: VAddr, value: T) {
    space.write(addr, in_guest_order(cpu, value));
}

#[cfg(test)]
mod tests {
    //! The digests are what `ARMul_State` of the C++ gave for the same steps, compiled and run on the PC.
    use super::*;

    fn digest(hash: u64, value: u32) -> u64 {
        value.to_le_bytes().iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3))
    }
    const START: u64 = 0xCBF2_9CE4_8422_2325;

    #[test]
    fn every_cp15_register_matches_the_cpp() {
        let mut hash = START;
        for mode in [mode::USER, mode::SVC] {
            let mut cpu = CpuState::default();
            let mut system = SystemState::reset(&mut cpu);
            system.change_mode(&mut cpu, mode);
            for i in 0..16 * 8 * 16 * 8 {
                let (crn, op1, crm, op2) = (i >> 10, i >> 7 & 7, i >> 3 & 15, i & 7);
                hash = digest(hash, system.cp15_read(&cpu, crn, op1, crm, op2));
                let (mut cpu, mut written) = (cpu, system.clone());
                written.cp15_write(&mut cpu, crn, op1, crm, op2, 0xABCD_1234);
                hash = digest(hash, written.cp15_read(&cpu, crn, op1, crm, op2));
            }
        }
        assert_eq!(hash, 0x36AE_D4AC_90AF_90A9);
    }

    #[test]
    fn user_mode_reaches_the_thread_registers_only() {
        let mut cpu = CpuState { tls: 1, uprw: 2, ..CpuState::default() };
        let mut system = SystemState::reset(&mut cpu);
        assert_eq!(system.cp15_read(&cpu, 0, 0, 0, 0), 0);
        assert_eq!((system.cp15_read(&cpu, 13, 0, 0, 3), system.cp15_read(&cpu, 13, 0, 0, 2)), (1, 2));
        system.cp15_write(&mut cpu, 13, 0, 0, 3, 7);
        system.cp15_write(&mut cpu, 13, 0, 0, 2, 8);
        assert_eq!((cpu.tls, cpu.uprw), (1, 8));
        system.change_mode(&mut cpu, mode::SVC);
        system.cp15_write(&mut cpu, 13, 0, 0, 3, 7);
        assert_eq!(cpu.tls, 7);
    }

    #[test]
    fn a_walk_through_the_modes_matches_the_cpp() {
        let mut cpu = CpuState::default();
        let mut system = SystemState::reset(&mut cpu);
        system.banks = Default::default();
        cpu.ctx.r = std::array::from_fn(|i| 100 + i as u32);
        let modes = [16, 17, 18, 19, 23, 27, 31, 0, 20];
        let (mut hash, mut x) = (START, 1u32);
        for _ in 0..4096 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            cpu.ctx.r[x as usize % 15] = x;
            if x & 0x10000 != 0 {
                system.spsr = x.wrapping_mul(3);
            }
            system.change_mode(&mut cpu, modes[(x >> 20) as usize % 9]);
            hash = cpu.ctx.r.iter().chain([&cpu.ctx.cpsr, &system.spsr]).fold(hash, |h, &v| digest(h, v));
        }
        assert_eq!(hash, 0x8C45_F275_06DF_2DF2);
    }

    #[test]
    fn a_reset_core_is_in_user_mode() {
        let mut cpu = CpuState::default();
        let mut system = SystemState::reset(&mut cpu);
        assert_eq!((cpu.ctx.r[13], cpu.ctx.r[15], cpu.ctx.cpsr), (0, 0, 0x1D0));
        assert!(!system.is_privileged() && !system.has_spsr());
        cpu.ctx.r[14] = 5;
        system.change_mode(&mut cpu, mode::SVC);
        assert_eq!((cpu.ctx.r[13], cpu.ctx.r[14], cpu.ctx.cpsr), (0x1000_0000, 0, 0x1D3));
        assert_eq!(*system.user_sp_lr(), [0, 5]);
        assert!(system.is_privileged() && system.has_spsr());
        system.change_mode(&mut cpu, mode::SYSTEM);
        assert!(system.is_privileged() && !system.has_spsr());
        assert_eq!(cpu.ctx.r[14], 5);
    }

    #[test]
    fn big_endian_data() {
        use cal3ds_api::{PAddr, regions::*};
        let memory = cal3ds_mem::GuestMemory::new(true).unwrap();
        let space = memory.space(&cal3ds_mem::PageTable::new());
        let at = VAddr(HEAP_VADDR);
        space.map(at, PAGE_SIZE, PAddr(FCRAM_PADDR));

        let mut cpu = CpuState::default();
        write_data(&cpu, &space, at, 0x0102_0304_0506_0708u64);
        assert_eq!(space.read::<u8>(at), 8);
        cpu.ctx.cpsr |= CPSR_E;
        assert_eq!(read_data::<u64>(&cpu, &space, at), 0x0807_0605_0403_0201);
        assert_eq!(read_data::<u32>(&cpu, &space, at), 0x0807_0605);
        assert_eq!(read_data::<u16>(&cpu, &space, at), 0x0807);
        assert_eq!(read_data::<u8>(&cpu, &space, at), 8);
        write_data(&cpu, &space, at, 0x1122u16);
        assert_eq!(space.read::<u16>(at), 0x2211);
    }
}
