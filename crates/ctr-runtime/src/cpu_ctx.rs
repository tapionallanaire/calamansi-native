//! Pure-Rust ARMv6K / ARM11 MPCore + VFPv2 CPU interpreter for Calamansi 3DS (`calamansi-3ds-rs`).
//!
//! Executes commercial 3DS ARM32, Thumb-16, ARMv6K synchronization/media/DSP, and VFPv2
//! floating-point code:
//! - All 16 ARM condition codes and CPSR NZCVT flags
//! - ARMv6K exclusive monitors (`LDREX`/`STREX`/`LDREXB`/`STREXB`/`LDREXH`/`STREXH`/`LDREXD`/`STREXD`/`SWP`/`SWPB`/`CLREX`)
//! - Data processing, barrel shifter, MUL/MLA/UMULL/UMLAL/SMULL/SMLAL, halfword/DSP multiplies (`SMULxy`/`SMLAxy`/`SMULWx`/`SMLAWx`/`SMMUL`/`SMMLA`)
//! - B/BL/BX/BLX, LDR/STR/LDRB/STRB/LDRH/STRH/LDRSB/LDRSH/LDRD/STRD, LDM/STM
//! - ARMv6 media/packing (`CLZ`, `REV`, `REV16`, `UXTB`, `UXTH`, `SXTB`, `SXTH`, `PKHBT`, `PKHTB`, `SSAT`, `USAT`)
//! - Full VFPv2 FPU (`s0..s31` / `d0..d15`, `VLDR`/`VSTR`, `VLDM`/`VSTM`/`VPUSH`/`VPOP`, `VMOV`, `VMRS`/`VMSR`, `VADD`/`VSUB`/`VMUL`/`VDIV`/`VMLA`/`VMLS`/`VSQRT`/`VABS`/`VNEG`/`VCMP`/`VCVT`)
//! - CP15 MRC/MCR (`TPIDRURO` -> Horizon OS TLS `0x1FF8_2000`)
//! - `SVC #imm` traps routed cleanly to `HorizonKernel`

use crate::mem::{CODE_BASE, Memory3ds, STACK_TOP, TLS_BASE};

pub const CPSR_N: u32 = 1 << 31;
pub const CPSR_Z: u32 = 1 << 30;
pub const CPSR_C: u32 = 1 << 29;
pub const CPSR_V: u32 = 1 << 28;
pub const CPSR_T: u32 = 1 << 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepEvent {
    Continue,
    Svc(u8),
    Halted,
}

#[repr(C)]
#[derive(Debug, Clone)]
pub struct CpuContext {
    pub r: [u32; 16],
    pub cpsr: u32,
    pub fpscr: u32,
    pub tpidruro: u32,
    pub aot_text_base: u32,
    pub aot_text_size: u32,
    pub _pad0: u32,
    /// VFPv2 32 single-precision registers (aliased as 16 double-precision `d0..d15`, 8-byte aligned!).
    pub vfp_s: [u32; 32],
    pub aot_code_ptr: *const u8,
    pub jump_table_ptr: *const u32,
    pub fpexc: u32,
    pub tpidrurw: u32,
    pub exclusive_addr: Option<u32>,
    pub cycles: u64,
    pub instructions: u64,
    pub halted: bool,
    pub last_unimpl_opcode: Option<u32>,
}

unsafe impl Send for CpuContext {}

impl CpuContext {
    pub fn new(entry_pc: u32) -> Self {
        Self::new_thread(entry_pc, 0, STACK_TOP - 0x100, TLS_BASE)
    }

    pub fn new_thread(entry_pc: u32, arg: u32, stack_top: u32, tls_addr: u32) -> Self {
        let mut r = [0u32; 16];
        r[0] = arg;
        r[13] = stack_top; // SP
        r[14] = 0; // LR
        r[15] = entry_pc & !1; // PC
        let mut cpsr = 0x10; // User mode
        if (entry_pc & 1) != 0 {
            cpsr |= CPSR_T;
        }
        Self {
            r,
            cpsr,
            fpscr: 0x03C0_0000, // Default NaN + Flush-to-Zero + Round-to-Zero (Horizon OS default)
            tpidruro: tls_addr,
            aot_text_base: 0,
            aot_text_size: 0,
            _pad0: 0,
            vfp_s: [0u32; 32],
            aot_code_ptr: std::ptr::null(),
            jump_table_ptr: std::ptr::null(),
            fpexc: 0x4000_0000, // VFP enabled
            tpidrurw: 0,
            exclusive_addr: None,
            cycles: 0,
            instructions: 0,
            halted: false,
            last_unimpl_opcode: None,
        }
    }

    #[inline]
    pub fn pc(&self) -> u32 {
        self.r[15]
    }

    #[inline]
    pub fn is_thumb(&self) -> bool {
        (self.cpsr & CPSR_T) != 0
    }

    #[inline]
    fn flag_n(&self) -> bool {
        (self.cpsr & CPSR_N) != 0
    }
    #[inline]
    fn flag_z(&self) -> bool {
        (self.cpsr & CPSR_Z) != 0
    }
    #[inline]
    fn flag_c(&self) -> bool {
        (self.cpsr & CPSR_C) != 0
    }
    #[inline]
    fn flag_v(&self) -> bool {
        (self.cpsr & CPSR_V) != 0
    }

    #[inline]
    fn set_nz(&mut self, val: u32) {
        self.cpsr &= !(CPSR_N | CPSR_Z);
        if (val & 0x8000_0000) != 0 {
            self.cpsr |= CPSR_N;
        }
        if val == 0 {
            self.cpsr |= CPSR_Z;
        }
    }

    #[inline]
    fn set_flag(&mut self, bit: u32, on: bool) {
        if on {
            self.cpsr |= bit;
        } else {
            self.cpsr &= !bit;
        }
    }

    #[inline]
    fn cond_passed(&self, cond: u32) -> bool {
        match cond & 0xF {
            0x0 => self.flag_z(),
            0x1 => !self.flag_z(),
            0x2 => self.flag_c(),
            0x3 => !self.flag_c(),
            0x4 => self.flag_n(),
            0x5 => !self.flag_n(),
            0x6 => self.flag_v(),
            0x7 => !self.flag_v(),
            0x8 => self.flag_c() && !self.flag_z(),
            0x9 => !self.flag_c() || self.flag_z(),
            0xA => self.flag_n() == self.flag_v(),
            0xB => self.flag_n() != self.flag_v(),
            0xC => !self.flag_z() && (self.flag_n() == self.flag_v()),
            0xD => self.flag_z() || (self.flag_n() != self.flag_v()),
            0xE => true,
            _ => true,
        }
    }

    #[inline]
    fn reg_read_arm(&self, idx: usize, pc_plus_8: u32) -> u32 {
        if idx == 15 { pc_plus_8 } else { self.r[idx] }
    }

    #[inline]
    fn read_s(&self, idx: usize) -> f32 {
        f32::from_bits(self.vfp_s[idx & 31])
    }

    #[inline]
    fn write_s(&mut self, idx: usize, v: f32) {
        self.vfp_s[idx & 31] = v.to_bits();
    }

    #[inline]
    fn read_d(&self, idx: usize) -> f64 {
        let i = (idx & 15) * 2;
        let bits = u64::from(self.vfp_s[i]) | (u64::from(self.vfp_s[i + 1]) << 32);
        f64::from_bits(bits)
    }

    #[inline]
    fn write_d(&mut self, idx: usize, v: f64) {
        let i = (idx & 15) * 2;
        let bits = v.to_bits();
        self.vfp_s[i] = bits as u32;
        self.vfp_s[i + 1] = (bits >> 32) as u32;
    }

    /// Execute one ARM32 or Thumb-16 instruction.
    pub fn step(&mut self, mem: &mut Memory3ds) -> StepEvent {
        if self.halted {
            return StepEvent::Halted;
        }
        self.cycles = self.cycles.wrapping_add(1);
        self.instructions = self.instructions.wrapping_add(1);

        if self.is_thumb() {
            self.step_thumb(mem)
        } else {
            self.step_arm(mem)
        }
    }

    #[inline(always)]
    fn fetch32(pc: u32, mem: &mut Memory3ds) -> u32 {
        let off = pc.wrapping_sub(CODE_BASE) as usize;
        if off + 4 <= mem.code.len() {
            u32::from_le_bytes([
                mem.code[off],
                mem.code[off + 1],
                mem.code[off + 2],
                mem.code[off + 3],
            ])
        } else {
            mem.read32(pc)
        }
    }

    fn step_arm(&mut self, mem: &mut Memory3ds) -> StepEvent {
        let pc = self.r[15];
        let instr = Self::fetch32(pc, mem);
        self.r[15] = pc.wrapping_add(4);
        let pc8 = pc.wrapping_add(8);

        let cond = instr >> 28;
        if cond == 0xF {
            // Unconditional ARMv5/v6 instructions (BLX imm, CLREX, PLD, CPS, SRS, RFE)
            if (instr & 0x0E00_0000) == 0x0A00_0000 {
                let h = ((instr >> 24) & 1) << 1;
                let imm24 = ((instr & 0x00FF_FFFF) as i32) << 8 >> 6;
                self.r[14] = pc.wrapping_add(4);
                self.r[15] = pc8.wrapping_add(imm24 as u32).wrapping_add(h);
                self.cpsr |= CPSR_T;
            } else if instr == 0xF57F_F01F {
                self.exclusive_addr = None; // CLREX
            }
            return StepEvent::Continue;
        }
        if !self.cond_passed(cond) {
            return StepEvent::Continue;
        }

        // 1. Software Interrupt (SVC #imm)
        if (instr & 0x0F00_0000) == 0x0F00_0000 {
            let svc_num = (instr & 0xFF) as u8;
            return StepEvent::Svc(svc_num);
        }

        // 2. Branch / Branch with Link (B / BL)
        if (instr & 0x0E00_0000) == 0x0A00_0000 {
            let link = (instr & (1 << 24)) != 0;
            if link {
                self.r[14] = pc.wrapping_add(4);
            }
            let offset = (((instr & 0x00FF_FFFF) as i32) << 8 >> 6) as u32;
            self.r[15] = pc8.wrapping_add(offset);
            return StepEvent::Continue;
        }

        // 3. BX / BLX Rm
        if (instr & 0x0FFF_FFD0) == 0x012F_FF10 {
            let rm = (instr & 0xF) as usize;
            let link = (instr & (1 << 5)) != 0;
            let target = self.reg_read_arm(rm, pc8);
            if link {
                self.r[14] = pc.wrapping_add(4);
            }
            self.set_flag(CPSR_T, (target & 1) != 0);
            self.r[15] = target & !1;
            return StepEvent::Continue;
        }

        // 4. CLZ
        if (instr & 0x0FFF_0FF0) == 0x016F_0F10 {
            let rd = ((instr >> 12) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            self.r[rd] = self.reg_read_arm(rm, pc8).leading_zeros();
            return StepEvent::Continue;
        }

        // 4b. ARMv6K Synchronization Primitives: SWP/SWPB/LDREX/STREX/LDREXB/STREXB/LDREXH/STREXH/LDREXD/STREXD
        if (instr & 0x0F00_00F0) == 0x0100_0090 {
            let op = (instr >> 20) & 0xF;
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            let addr = self.r[rn];
            match op {
                0x0 => {
                    // SWP Rd, Rm, [Rn]
                    let old = mem.read32(addr);
                    mem.write32(addr, self.r[rm]);
                    self.r[rd] = old;
                }
                0x4 => {
                    // SWPB Rd, Rm, [Rn]
                    let old = u32::from(mem.read8(addr));
                    mem.write8(addr, self.r[rm] as u8);
                    self.r[rd] = old;
                }
                0x8 => {
                    // STREX Rd, Rm, [Rn] -> Rd=0 on success
                    if self.exclusive_addr == Some(addr) {
                        mem.write32(addr, self.r[rm]);
                        self.r[rd] = 0;
                    } else {
                        self.r[rd] = 1;
                    }
                    self.exclusive_addr = None;
                }
                0x9 => {
                    // LDREX Rd, [Rn]
                    self.r[rd] = mem.read32(addr);
                    self.exclusive_addr = Some(addr);
                }
                0xA => {
                    // STREXD Rd, Rm, [Rn]
                    if self.exclusive_addr == Some(addr) {
                        mem.write32(addr, self.r[rm]);
                        if rm + 1 < 15 {
                            mem.write32(addr.wrapping_add(4), self.r[rm + 1]);
                        }
                        self.r[rd] = 0;
                    } else {
                        self.r[rd] = 1;
                    }
                    self.exclusive_addr = None;
                }
                0xB => {
                    // LDREXD Rd, [Rn]
                    self.r[rd] = mem.read32(addr);
                    if rd + 1 < 15 {
                        self.r[rd + 1] = mem.read32(addr.wrapping_add(4));
                    }
                    self.exclusive_addr = Some(addr);
                }
                0xC => {
                    // STREXB Rd, Rm, [Rn]
                    if self.exclusive_addr == Some(addr) {
                        mem.write8(addr, self.r[rm] as u8);
                        self.r[rd] = 0;
                    } else {
                        self.r[rd] = 1;
                    }
                    self.exclusive_addr = None;
                }
                0xD => {
                    // LDREXB Rd, [Rn]
                    self.r[rd] = u32::from(mem.read8(addr));
                    self.exclusive_addr = Some(addr);
                }
                0xE => {
                    // STREXH Rd, Rm, [Rn]
                    if self.exclusive_addr == Some(addr) {
                        mem.write16(addr, self.r[rm] as u16);
                        self.r[rd] = 0;
                    } else {
                        self.r[rd] = 1;
                    }
                    self.exclusive_addr = None;
                }
                0xF => {
                    // LDREXH Rd, [Rn]
                    self.r[rd] = u32::from(mem.read16(addr));
                    self.exclusive_addr = Some(addr);
                }
                _ => {
                    self.last_unimpl_opcode = Some(instr);
                }
            }
            return StepEvent::Continue;
        }

        // 5. Multiply / Long Multiply / Halfword DSP Multiplies
        if (instr & 0x0FC0_00F0) == 0x0000_0090 {
            let acc = (instr & (1 << 21)) != 0;
            let set_flags = (instr & (1 << 20)) != 0;
            let rd = ((instr >> 16) & 0xF) as usize;
            let rn = ((instr >> 12) & 0xF) as usize;
            let rs = ((instr >> 8) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            let mut res = self.r[rm].wrapping_mul(self.r[rs]);
            if acc {
                res = res.wrapping_add(self.r[rn]);
            }
            self.r[rd] = res;
            if set_flags {
                self.set_nz(res);
            }
            return StepEvent::Continue;
        }
        if (instr & 0x0F80_00F0) == 0x0080_0090 {
            let signed = (instr & (1 << 22)) != 0;
            let acc = (instr & (1 << 21)) != 0;
            let set_flags = (instr & (1 << 20)) != 0;
            let rd_hi = ((instr >> 16) & 0xF) as usize;
            let rd_lo = ((instr >> 12) & 0xF) as usize;
            let rs = ((instr >> 8) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            let mut res: u64 = if signed {
                (self.r[rm] as i32 as i64).wrapping_mul(self.r[rs] as i32 as i64) as u64
            } else {
                u64::from(self.r[rm]).wrapping_mul(u64::from(self.r[rs]))
            };
            if acc {
                let prev = (u64::from(self.r[rd_hi]) << 32) | u64::from(self.r[rd_lo]);
                res = res.wrapping_add(prev);
            }
            self.r[rd_lo] = res as u32;
            self.r[rd_hi] = (res >> 32) as u32;
            if set_flags {
                self.set_flag(CPSR_N, (res >> 63) != 0);
                self.set_flag(CPSR_Z, res == 0);
            }
            return StepEvent::Continue;
        }
        // Signed halfword multiplies: SMLAxy, SMLAWy, SMULWy, SMLALxy, SMULxy
        if (instr & 0x0F90_0090) == 0x0100_0080 {
            let op = (instr >> 21) & 3;
            let rd = ((instr >> 16) & 0xF) as usize;
            let rn = ((instr >> 12) & 0xF) as usize;
            let rs = ((instr >> 8) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            let x_top = (instr & (1 << 5)) != 0;
            let y_top = (instr & (1 << 6)) != 0;
            let op1_h = if x_top { (self.r[rm] >> 16) as i16 } else { self.r[rm] as i16 } as i32;
            let op2_h = if y_top { (self.r[rs] >> 16) as i16 } else { self.r[rs] as i16 } as i32;
            match op {
                0 => {
                    // SMLAxy
                    self.r[rd] = op1_h.wrapping_mul(op2_h).wrapping_add(self.r[rn] as i32) as u32;
                }
                1 => {
                    // SMLAWy / SMULWy
                    let prod = ((self.r[rm] as i32 as i64).wrapping_mul(op2_h as i64) >> 16) as i32;
                    self.r[rd] = if x_top { prod as u32 } else { prod.wrapping_add(self.r[rn] as i32) as u32 };
                }
                2 => {
                    // SMLALxy
                    let prod = (op1_h as i64).wrapping_mul(op2_h as i64);
                    let prev = ((u64::from(self.r[rd]) << 32) | u64::from(self.r[rn])) as i64;
                    let sum = prev.wrapping_add(prod) as u64;
                    self.r[rn] = sum as u32;
                    self.r[rd] = (sum >> 32) as u32;
                }
                _ => {
                    // SMULxy
                    self.r[rd] = op1_h.wrapping_mul(op2_h) as u32;
                }
            }
            return StepEvent::Continue;
        }
        // SMMUL / SMMLA / SMMLS (0x0750_0010)
        if (instr & 0x0FF0_0030) == 0x0750_0010 {
            let rd = ((instr >> 16) & 0xF) as usize;
            let rn = ((instr >> 12) & 0xF) as usize;
            let rs = ((instr >> 8) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            let round = (instr & (1 << 5)) != 0;
            let sub = (instr & (1 << 6)) != 0;
            let prod = (self.r[rm] as i32 as i64).wrapping_mul(self.r[rs] as i32 as i64);
            let mut acc = if rn == 15 {
                prod
            } else {
                let ra = (self.r[rn] as i32 as i64) << 32;
                if sub { ra.wrapping_sub(prod) } else { ra.wrapping_add(prod) }
            };
            if round {
                acc = acc.wrapping_add(0x8000_0000);
            }
            self.r[rd] = (acc >> 32) as u32;
            return StepEvent::Continue;
        }

        // 6. Halfword / Signed Byte / Doubleword Data Transfer
        if (instr & 0x0E00_0090) == 0x0000_0090 && ((instr >> 5) & 3) != 0 {
            let pre = (instr & (1 << 24)) != 0;
            let up = (instr & (1 << 23)) != 0;
            let imm_mode = (instr & (1 << 22)) != 0;
            let writeback = (instr & (1 << 21)) != 0;
            let load = (instr & (1 << 20)) != 0;
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;
            let sh = (instr >> 5) & 3;
            let offset = if imm_mode {
                ((instr >> 4) & 0xF0) | (instr & 0xF)
            } else {
                self.r[(instr & 0xF) as usize]
            };
            let base = self.reg_read_arm(rn, pc8);
            let ea = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
            let addr = if pre { ea } else { base };
            if load {
                let val = match sh {
                    1 => u32::from(mem.read16(addr)),
                    2 => (mem.read8(addr) as i8) as i32 as u32,
                    3 => (mem.read16(addr) as i16) as i32 as u32,
                    _ => 0,
                };
                self.r[rd] = val;
            } else if sh == 1 {
                mem.write16(addr, self.reg_read_arm(rd, pc8) as u16);
            } else if sh == 2 {
                // LDRD
                self.r[rd] = mem.read32(addr);
                if rd + 1 < 15 {
                    self.r[rd + 1] = mem.read32(addr.wrapping_add(4));
                }
            } else if sh == 3 {
                // STRD
                mem.write32(addr, self.r[rd]);
                if rd + 1 < 15 {
                    mem.write32(addr.wrapping_add(4), self.r[rd + 1]);
                }
            }
            if (!pre || writeback) && rn != rd {
                self.r[rn] = ea;
            }
            return StepEvent::Continue;
        }

        // 7. MRS / MSR / QADD / QSUB
        if (instr & 0x0FBF_0FFF) == 0x010F_0000 {
            let rd = ((instr >> 12) & 0xF) as usize;
            self.r[rd] = self.cpsr;
            return StepEvent::Continue;
        }
        if (instr & 0x0DB0_F000) == 0x0120_F000 {
            let val = if (instr & (1 << 25)) != 0 {
                let rot = ((instr >> 8) & 0xF) * 2;
                (instr & 0xFF).rotate_right(rot)
            } else {
                self.r[(instr & 0xF) as usize]
            };
            if (instr & (1 << 19)) != 0 {
                self.cpsr = (self.cpsr & 0x0FFF_FFFF) | (val & 0xF000_0000);
            }
            return StepEvent::Continue;
        }

        // 8. ARMv6 Media & Parallel Instructions (0x0600_0010..0x07FF_FFF0)
        if (instr & 0x0E00_0010) == 0x0600_0010 {
            let rd = ((instr >> 12) & 0xF) as usize;
            let rn = ((instr >> 16) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;

            // Parallel add/sub (bits 24..20 in 0x01..=0x07)
            let op24_20 = (instr >> 20) & 0x1F;
            if (0x01..=0x07).contains(&op24_20) {
                let op7_5 = (instr >> 5) & 7;
                let a = self.r[rn];
                let b = self.r[rm];
                if let Some((res, ge)) = exec_parallel_arith(op24_20, op7_5, a, b) {
                    self.r[rd] = res;
                    if let Some(ge_bits) = ge {
                        self.cpsr = (self.cpsr & !0x000F_0000) | ((ge_bits as u32) << 16);
                    }
                    return StepEvent::Continue;
                }
            }
            // SEL Rd, Rn, Rm (0x0680_0FB0)
            if (instr & 0x0FF0_0FF0) == 0x0680_0FB0 {
                let ge = (self.cpsr >> 16) & 0xF;
                let a = self.r[rn];
                let b = self.r[rm];
                let mut res = 0u32;
                for i in 0..4u32 {
                    let shift = i * 8;
                    let byte = if ((ge >> i) & 1) != 0 { (a >> shift) & 0xFF } else { (b >> shift) & 0xFF };
                    res |= byte << shift;
                }
                self.r[rd] = res;
                return StepEvent::Continue;
            }
            if (instr & 0x0FFF_0FF0) == 0x06BF_0F30 {
                self.r[rd] = self.r[rm].swap_bytes(); // REV
                return StepEvent::Continue;
            }
            if (instr & 0x0FFF_0FF0) == 0x06BF_0FB0 {
                let v = self.r[rm];
                self.r[rd] = ((v & 0x00FF_00FF) << 8) | ((v & 0xFF00_FF00) >> 8); // REV16
                return StepEvent::Continue;
            }
            if (instr & 0x0FF0_0030) == 0x0680_0010 {
                // PKHBT / PKHTB
                let shift = (instr >> 7) & 0x1F;
                let tb = (instr & (1 << 6)) != 0;
                if !tb {
                    let top = (self.r[rm] << shift) & 0xFFFF_0000;
                    self.r[rd] = (self.r[rn] & 0xFFFF) | top;
                } else {
                    let s = if shift == 0 { 32 } else { shift };
                    let bot = (((self.r[rm] as i32) >> s.min(31)) as u32) & 0xFFFF;
                    self.r[rd] = (self.r[rn] & 0xFFFF_0000) | bot;
                }
                return StepEvent::Continue;
            }
            if (instr & 0x0FA0_0030) == 0x06A0_0010 {
                // SSAT / USAT
                let unsigned = (instr & (1 << 22)) != 0;
                let sat_bits = (instr >> 16) & 0x1F;
                let shift = (instr >> 7) & 0x1F;
                let asr = (instr & (1 << 6)) != 0;
                let operand = if asr {
                    let s = if shift == 0 { 31 } else { shift };
                    (self.r[rm] as i32) >> s
                } else {
                    (self.r[rm] << shift) as i32
                };
                if unsigned {
                    let max = if sat_bits >= 31 { i32::MAX } else { (1i32 << sat_bits) - 1 };
                    self.r[rd] = operand.clamp(0, max) as u32;
                } else {
                    let max = (1i32 << sat_bits) - 1;
                    let min = -(1i32 << sat_bits);
                    self.r[rd] = operand.clamp(min, max) as u32;
                }
                return StepEvent::Continue;
            }
            let rot = ((instr >> 10) & 3) * 8;
            let rm_rot = self.r[rm].rotate_right(rot);
            match op24_20 {
                0x0C => {
                    // UXTB16 / UXTAB16 (ARMv6 parallel unsigned byte->halfword extract)
                    let lo = rm_rot & 0x00FF;
                    let hi = (rm_rot >> 16) & 0x00FF;
                    if rn == 15 {
                        self.r[rd] = lo | (hi << 16);
                    } else {
                        let a = self.r[rn];
                        let r_lo = (a & 0xFFFF).wrapping_add(lo) & 0xFFFF;
                        let r_hi = ((a >> 16) & 0xFFFF).wrapping_add(hi) & 0xFFFF;
                        self.r[rd] = r_lo | (r_hi << 16);
                    }
                    return StepEvent::Continue;
                }
                0x08 => {
                    // SXTB16 / SXTAB16 (ARMv6 parallel signed byte->halfword extract)
                    let lo = ((rm_rot as u8 as i8) as i16) as u16 as u32;
                    let hi = (((rm_rot >> 16) as u8 as i8) as i16) as u16 as u32;
                    if rn == 15 {
                        self.r[rd] = lo | (hi << 16);
                    } else {
                        let a = self.r[rn];
                        let r_lo = (a & 0xFFFF).wrapping_add(lo) & 0xFFFF;
                        let r_hi = ((a >> 16) & 0xFFFF).wrapping_add(hi) & 0xFFFF;
                        self.r[rd] = r_lo | (r_hi << 16);
                    }
                    return StepEvent::Continue;
                }
                0x0E => {
                    let ext = rm_rot & 0xFF;
                    self.r[rd] = if rn == 15 { ext } else { self.r[rn].wrapping_add(ext) };
                    return StepEvent::Continue;
                }
                0x0F => {
                    let ext = rm_rot & 0xFFFF;
                    self.r[rd] = if rn == 15 { ext } else { self.r[rn].wrapping_add(ext) };
                    return StepEvent::Continue;
                }
                0x0A => {
                    let ext = (rm_rot as u8 as i8) as i32 as u32;
                    self.r[rd] = if rn == 15 { ext } else { self.r[rn].wrapping_add(ext) };
                    return StepEvent::Continue;
                }
                0x0B => {
                    let ext = (rm_rot as u16 as i16) as i32 as u32;
                    self.r[rd] = if rn == 15 { ext } else { self.r[rn].wrapping_add(ext) };
                    return StepEvent::Continue;
                }
                _ => {
                    self.last_unimpl_opcode = Some(instr);
                    return StepEvent::Continue;
                }
            }
        }

        // 9. Data Processing (ARM)
        if (instr & 0x0C00_0000) == 0x0000_0000 {
            let imm = (instr & (1 << 25)) != 0;
            let op = (instr >> 21) & 0xF;
            let s = (instr & (1 << 20)) != 0;
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;

            let (op2, carry_out) = if imm {
                let rot = ((instr >> 8) & 0xF) * 2;
                let v = (instr & 0xFF).rotate_right(rot);
                let c = if rot == 0 { self.flag_c() } else { (v >> 31) != 0 };
                (v, c)
            } else {
                self.barrel_shift(instr, pc8)
            };

            let op1 = self.reg_read_arm(rn, pc8);
            self.exec_alu(op, op1, op2, rd, s, carry_out);
            return StepEvent::Continue;
        }

        // 10. Single Data Transfer (LDR / STR / LDRB / STRB)
        if (instr & 0x0C00_0000) == 0x0400_0000 {
            let reg_offset = (instr & (1 << 25)) != 0;
            let pre = (instr & (1 << 24)) != 0;
            let up = (instr & (1 << 23)) != 0;
            let byte = (instr & (1 << 22)) != 0;
            let writeback = (instr & (1 << 21)) != 0;
            let load = (instr & (1 << 20)) != 0;
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;

            let offset = if !reg_offset {
                instr & 0xFFF
            } else {
                self.barrel_shift(instr, pc8).0
            };
            let base = self.reg_read_arm(rn, pc8);
            let ea = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
            let addr = if pre { ea } else { base };

            if load {
                let val = if byte { u32::from(mem.read8(addr)) } else { mem.read32(addr) };
                if rd == 15 {
                    self.set_flag(CPSR_T, (val & 1) != 0);
                    self.r[15] = val & !1;
                } else {
                    self.r[rd] = val;
                }
            } else {
                let val = self.reg_read_arm(rd, pc8);
                if byte {
                    mem.write8(addr, val as u8);
                } else {
                    mem.write32(addr, val);
                }
            }
            if (!pre || writeback) && (!load || rn != rd) {
                self.r[rn] = ea;
            }
            return StepEvent::Continue;
        }

        // 11. Block Data Transfer (LDM / STM)
        if (instr & 0x0E00_0000) == 0x0800_0000 {
            let pre = (instr & (1 << 24)) != 0;
            let up = (instr & (1 << 23)) != 0;
            let writeback = (instr & (1 << 21)) != 0;
            let load = (instr & (1 << 20)) != 0;
            let rn = ((instr >> 16) & 0xF) as usize;
            let rlist = instr & 0xFFFF;
            let count = rlist.count_ones();
            let base = self.r[rn];
            let mut addr = match (up, pre) {
                (true, false) => base,
                (true, true) => base.wrapping_add(4),
                (false, false) => base.wrapping_sub(count * 4).wrapping_add(4),
                (false, true) => base.wrapping_sub(count * 4),
            };
            let new_base = if up {
                base.wrapping_add(count * 4)
            } else {
                base.wrapping_sub(count * 4)
            };
            if writeback && (!load || (rlist & (1 << rn)) == 0) {
                self.r[rn] = new_base;
            }
            for reg in 0..16usize {
                if (rlist & (1 << reg)) != 0 {
                    if load {
                        let v = mem.read32(addr);
                        if reg == 15 {
                            self.set_flag(CPSR_T, (v & 1) != 0);
                            self.r[15] = v & !1;
                        } else {
                            self.r[reg] = v;
                        }
                    } else {
                        let v = self.reg_read_arm(reg, pc8);
                        mem.write32(addr, v);
                    }
                    addr = addr.wrapping_add(4);
                }
            }
            return StepEvent::Continue;
        }

        // 12. VFPv2 Coprocessor 10 / 11 (Loads/Stores, Transfers, Floating-Point Arithmetic)
        let cp = (instr >> 8) & 0xF;
        if (cp == 10 || cp == 11) && (instr & 0x0C00_0000) == 0x0C00_0000 {
            self.exec_vfp(instr, cp == 11, pc8, mem);
            return StepEvent::Continue;
        }

        // 13. CP15 Register Transfer (MRC / MCR — TLS & barriers)
        if (instr & 0x0F00_0010) == 0x0E00_0010 {
            let load_from_cp = (instr & (1 << 20)) != 0;
            let rd = ((instr >> 12) & 0xF) as usize;
            let crn = (instr >> 16) & 0xF;
            let crm = instr & 0xF;
            let op2 = (instr >> 5) & 7;
            if cp == 15 && load_from_cp {
                let val = match (crn, crm, op2) {
                    (13, 0, 3) => self.tpidruro, // TLS pointer
                    (13, 0, 2) => self.tpidrurw,
                    _ => 0,
                };
                if rd != 15 {
                    self.r[rd] = val;
                }
            } else if cp == 15 && !load_from_cp && crn == 13 && crm == 0 && op2 == 2 {
                self.tpidrurw = self.r[rd];
            }
            return StepEvent::Continue;
        }

        self.last_unimpl_opcode = Some(instr);
        StepEvent::Continue
    }

    fn exec_vfp(&mut self, instr: u32, is_double: bool, pc8: u32, mem: &mut Memory3ds) {
        let top = (instr >> 24) & 0xF;

        // VFP Load / Store / VLDM / VSTM / 64-bit VMOV (bits 27..25 == 110)
        if (top & 0xE) == 0xC {
            // 64-bit VMOV between two ARM regs and D / two S regs (0x0C40_0A10 / 0x0C50_0A10)
            if (instr & 0x0FE0_00D0) == 0x0C40_0010 {
                let to_arm = (instr & (1 << 20)) != 0;
                let rn = ((instr >> 16) & 0xF) as usize;
                let rt = ((instr >> 12) & 0xF) as usize;
                let m_bit = ((instr >> 5) & 1) as usize;
                let vm = (instr & 0xF) as usize;
                if is_double {
                    let s_lo = (vm * 2) & 31;
                    if to_arm {
                        self.r[rt] = self.vfp_s[s_lo];
                        self.r[rn] = self.vfp_s[s_lo + 1];
                    } else {
                        self.vfp_s[s_lo] = self.r[rt];
                        self.vfp_s[s_lo + 1] = self.r[rn];
                    }
                } else {
                    let s_lo = ((vm << 1) | m_bit) & 31;
                    if to_arm {
                        self.r[rt] = self.vfp_s[s_lo];
                        self.r[rn] = self.vfp_s[(s_lo + 1) & 31];
                    } else {
                        self.vfp_s[s_lo] = self.r[rt];
                        self.vfp_s[(s_lo + 1) & 31] = self.r[rn];
                    }
                }
                return;
            }

            let p = (instr & (1 << 24)) != 0;
            let u = (instr & (1 << 23)) != 0;
            let d = ((instr >> 22) & 1) as usize;
            let w = (instr & (1 << 21)) != 0;
            let load = (instr & (1 << 20)) != 0;
            let rn = ((instr >> 16) & 0xF) as usize;
            let vd_hi = ((instr >> 12) & 0xF) as usize;
            let imm8 = instr & 0xFF;

            if p && !w {
                // VLDR / VSTR
                let off = imm8 << 2;
                let base = self.reg_read_arm(rn, pc8);
                let addr = if u { base.wrapping_add(off) } else { base.wrapping_sub(off) };
                if is_double {
                    let s_lo = (vd_hi * 2) & 31;
                    if load {
                        self.vfp_s[s_lo] = mem.read32(addr);
                        self.vfp_s[s_lo + 1] = mem.read32(addr.wrapping_add(4));
                    } else {
                        mem.write32(addr, self.vfp_s[s_lo]);
                        mem.write32(addr.wrapping_add(4), self.vfp_s[s_lo + 1]);
                    }
                } else {
                    let s = ((vd_hi << 1) | d) & 31;
                    if load {
                        self.vfp_s[s] = mem.read32(addr);
                    } else {
                        mem.write32(addr, self.vfp_s[s]);
                    }
                }
            } else {
                // VLDM / VSTM / VPUSH / VPOP
                let words = imm8 as usize;
                let bytes = (words * 4) as u32;
                let base = self.r[rn];
                let mut addr = if u { base } else { base.wrapping_sub(bytes) };
                if w {
                    self.r[rn] = if u { base.wrapping_add(bytes) } else { base.wrapping_sub(bytes) };
                }
                let start_s = if is_double { (vd_hi * 2) & 31 } else { ((vd_hi << 1) | d) & 31 };
                for i in 0..words {
                    let s = (start_s + i) & 31;
                    if load {
                        self.vfp_s[s] = mem.read32(addr);
                    } else {
                        mem.write32(addr, self.vfp_s[s]);
                    }
                    addr = addr.wrapping_add(4);
                }
            }
            return;
        }

        // VFP Register Transfer (VMOV ARM<->S, VMRS, VMSR) (bits 27..24 == 1110, bit 4 == 1)
        if top == 0xE && (instr & (1 << 4)) != 0 {
            let opc1 = (instr >> 21) & 7;
            let to_arm = (instr & (1 << 20)) != 0;
            let vn = ((instr >> 16) & 0xF) as usize;
            let rt = ((instr >> 12) & 0xF) as usize;
            let n = ((instr >> 7) & 1) as usize;

            if opc1 == 7 {
                // VMRS / VMSR
                if to_arm {
                    let val = match vn {
                        0 => 0x4101_20B4, // FPSID (ARM11 VFPv2)
                        1 => self.fpscr,
                        8 => self.fpexc,
                        _ => 0,
                    };
                    if rt == 15 {
                        // VMRS APSR_nzcv, FPSCR
                        self.cpsr = (self.cpsr & 0x0FFF_FFFF) | (val & 0xF000_0000);
                    } else {
                        self.r[rt] = val;
                    }
                } else {
                    match vn {
                        1 => self.fpscr = self.r[rt],
                        8 => self.fpexc = self.r[rt],
                        _ => {}
                    }
                }
                return;
            }
            if !is_double && opc1 == 0 {
                let s = ((vn << 1) | n) & 31;
                if to_arm {
                    self.r[rt] = self.vfp_s[s];
                } else {
                    self.vfp_s[s] = self.r[rt];
                }
                return;
            }
            if is_double && (opc1 == 0 || opc1 == 1) {
                // VMOV ARM <-> Dn[0/1] (32-bit half of double register)
                let s = ((vn * 2) + (opc1 as usize)) & 31;
                if to_arm {
                    self.r[rt] = self.vfp_s[s];
                } else {
                    self.vfp_s[s] = self.r[rt];
                }
                return;
            }
            return;
        }

        // VFP Data Processing (bits 27..24 == 1110, bit 4 == 0)
        if top == 0xE && (instr & (1 << 4)) == 0 {
            let d = ((instr >> 22) & 1) as usize;
            let opc1 = ((instr >> 20) & 3) | (((instr >> 23) & 1) << 2);
            let vn = ((instr >> 16) & 0xF) as usize;
            let vd = ((instr >> 12) & 0xF) as usize;
            let n = ((instr >> 7) & 1) as usize;
            let opc3 = (instr >> 6) & 1;
            let m = ((instr >> 5) & 1) as usize;
            let vm = (instr & 0xF) as usize;

            let sd = ((vd << 1) | d) & 31;
            let sn = ((vn << 1) | n) & 31;
            let sm = ((vm << 1) | m) & 31;

            if is_double {
                let a = self.read_d(vn);
                let b = self.read_d(vm);
                match (opc1, opc3) {
                    (0, 0) => self.write_d(vd, self.read_d(vd) + a * b),       // VMLA
                    (0, 1) => self.write_d(vd, self.read_d(vd) - a * b),       // VMLS
                    (1, 0) => self.write_d(vd, -(self.read_d(vd) - a * b)),    // VNMLS
                    (1, 1) => self.write_d(vd, -(self.read_d(vd) + a * b)),    // VNMLA
                    (2, 0) => self.write_d(vd, a * b),                         // VMUL
                    (2, 1) => self.write_d(vd, -(a * b)),                      // VNMUL
                    (3, 0) => self.write_d(vd, a + b),                         // VADD
                    (3, 1) => self.write_d(vd, a - b),                         // VSUB
                    (4, 0) => self.write_d(vd, a / b),                         // VDIV
                    (7, 1) => self.exec_vfp_unary(true, vn, vd, sd, vm, sm, n != 0),
                    _ => {}
                }
            } else {
                let a = self.read_s(sn);
                let b = self.read_s(sm);
                match (opc1, opc3) {
                    (0, 0) => self.write_s(sd, self.read_s(sd) + a * b),
                    (0, 1) => self.write_s(sd, self.read_s(sd) - a * b),
                    (1, 0) => self.write_s(sd, -(self.read_s(sd) - a * b)),
                    (1, 1) => self.write_s(sd, -(self.read_s(sd) + a * b)),
                    (2, 0) => self.write_s(sd, a * b),
                    (2, 1) => self.write_s(sd, -(a * b)),
                    (3, 0) => self.write_s(sd, a + b),
                    (3, 1) => self.write_s(sd, a - b),
                    (4, 0) => self.write_s(sd, a / b),
                    (7, 1) => self.exec_vfp_unary(false, vn, vd, sd, vm, sm, n != 0),
                    _ => {}
                }
            }
        }
    }

    fn exec_vfp_unary(
        &mut self,
        is_double: bool,
        opc2: usize,
        vd: usize,
        sd: usize,
        vm: usize,
        sm: usize,
        op_bit: bool,
    ) {
        match (opc2, op_bit) {
            (0, false) => {
                // VMOV
                if is_double { self.write_d(vd, self.read_d(vm)); } else { self.vfp_s[sd] = self.vfp_s[sm]; }
            }
            (0, true) => {
                // VABS
                if is_double { self.write_d(vd, self.read_d(vm).abs()); } else { self.write_s(sd, self.read_s(sm).abs()); }
            }
            (1, false) => {
                // VNEG
                if is_double { self.write_d(vd, -self.read_d(vm)); } else { self.write_s(sd, -self.read_s(sm)); }
            }
            (1, true) => {
                // VSQRT
                if is_double { self.write_d(vd, self.read_d(vm).sqrt()); } else { self.write_s(sd, self.read_s(sm).sqrt()); }
            }
            (4, _) | (5, _) => {
                // VCMP / VCMPE (against Vm or 0.0)
                let vs_zero = opc2 == 5;
                let nzcv = if is_double {
                    let x = self.read_d(vd);
                    let y = if vs_zero { 0.0 } else { self.read_d(vm) };
                    vfp_cmp_flags_f64(x, y)
                } else {
                    let x = self.read_s(sd);
                    let y = if vs_zero { 0.0 } else { self.read_s(sm) };
                    vfp_cmp_flags_f64(f64::from(x), f64::from(y))
                };
                self.fpscr = (self.fpscr & 0x0FFF_FFFF) | nzcv;
            }
            (7, true) => {
                // VCVT between f32 and f64
                if is_double {
                    // f64 -> f32
                    self.write_s(sd, self.read_d(vm) as f32);
                } else {
                    // f32 -> f64
                    self.write_d(vd, f64::from(self.read_s(sm)));
                }
            }
            (8, signed) => {
                // VCVT int/uint (always Sm) -> float
                let raw = self.vfp_s[sm];
                if is_double {
                    let val = if signed { f64::from(raw as i32) } else { f64::from(raw) };
                    self.write_d(vd, val);
                } else {
                    let val = if signed { (raw as i32) as f32 } else { raw as f32 };
                    self.write_s(sd, val);
                }
            }
            (12, _) | (13, _) => {
                // VCVT[R] float -> uint (12) / int (13) (always Sd)
                let signed = opc2 == 13;
                let val = if is_double { self.read_d(vm) } else { f64::from(self.read_s(sm)) };
                let bits = if signed {
                    (val.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32) as u32
                } else {
                    val.clamp(0.0, f64::from(u32::MAX)) as u32
                };
                self.vfp_s[sd] = bits;
            }
            _ => {}
        }
    }

    fn barrel_shift(&self, instr: u32, pc8: u32) -> (u32, bool) {
        let rm = (instr & 0xF) as usize;
        let val = self.reg_read_arm(rm, pc8);
        let shift_type = (instr >> 5) & 3;
        let reg_shift = (instr & (1 << 4)) != 0;
        let amount = if reg_shift {
            self.r[((instr >> 8) & 0xF) as usize] & 0xFF
        } else {
            (instr >> 7) & 0x1F
        };

        if !reg_shift && amount == 0 {
            match shift_type {
                0 => (val, self.flag_c()),
                1 => (0, (val >> 31) != 0),
                2 => {
                    let s = (val as i32) >> 31;
                    (s as u32, (val >> 31) != 0)
                }
                _ => {
                    let c = u32::from(self.flag_c()) << 31;
                    ((val >> 1) | c, (val & 1) != 0)
                }
            }
        } else if amount == 0 {
            (val, self.flag_c())
        } else {
            match shift_type {
                0 => {
                    if amount < 32 {
                        (val << amount, ((val >> (32 - amount)) & 1) != 0)
                    } else if amount == 32 {
                        (0, (val & 1) != 0)
                    } else {
                        (0, false)
                    }
                }
                1 => {
                    if amount < 32 {
                        (val >> amount, ((val >> (amount - 1)) & 1) != 0)
                    } else if amount == 32 {
                        (0, (val >> 31) != 0)
                    } else {
                        (0, false)
                    }
                }
                2 => {
                    if amount < 32 {
                        (((val as i32) >> amount) as u32, ((val >> (amount - 1)) & 1) != 0)
                    } else {
                        ((((val as i32) >> 31) as u32), (val >> 31) != 0)
                    }
                }
                _ => {
                    let r = amount & 31;
                    let out = val.rotate_right(r);
                    (out, (out >> 31) != 0)
                }
            }
        }
    }

    fn exec_alu(&mut self, op: u32, op1: u32, op2: u32, rd: usize, s: bool, shift_c: bool) {
        let mut write = true;
        let res = match op {
            0x0 => op1 & op2,
            0x1 => op1 ^ op2,
            0x2 => self.alu_sub(op1, op2, s),
            0x3 => self.alu_sub(op2, op1, s),
            0x4 => self.alu_add(op1, op2, s),
            0x5 => self.alu_adc(op1, op2, u32::from(self.flag_c()), s),
            0x6 => self.alu_sbc(op1, op2, u32::from(self.flag_c()), s),
            0x7 => self.alu_sbc(op2, op1, u32::from(self.flag_c()), s),
            0x8 => { write = false; op1 & op2 }
            0x9 => { write = false; op1 ^ op2 }
            0xA => { write = false; self.alu_sub(op1, op2, true) }
            0xB => { write = false; self.alu_add(op1, op2, true) }
            0xC => op1 | op2,
            0xD => op2,
            0xE => op1 & !op2,
            _ => !op2,
        };
        if s && matches!(op, 0x0 | 0x1 | 0x8 | 0x9 | 0xC | 0xD | 0xE | 0xF) {
            self.set_nz(res);
            self.set_flag(CPSR_C, shift_c);
        }
        if write {
            if rd == 15 {
                self.r[15] = res & !3;
            } else {
                self.r[rd] = res;
            }
        }
    }

    fn alu_add(&mut self, a: u32, b: u32, s: bool) -> u32 {
        let (res, carry) = a.overflowing_add(b);
        if s {
            let overflow = ((!(a ^ b)) & (a ^ res) & 0x8000_0000) != 0;
            self.set_nz(res);
            self.set_flag(CPSR_C, carry);
            self.set_flag(CPSR_V, overflow);
        }
        res
    }

    fn alu_adc(&mut self, a: u32, b: u32, c: u32, s: bool) -> u32 {
        let sum = u64::from(a) + u64::from(b) + u64::from(c);
        let res = sum as u32;
        if s {
            let overflow = ((!(a ^ b)) & (a ^ res) & 0x8000_0000) != 0;
            self.set_nz(res);
            self.set_flag(CPSR_C, sum > 0xFFFF_FFFF);
            self.set_flag(CPSR_V, overflow);
        }
        res
    }

    fn alu_sub(&mut self, a: u32, b: u32, s: bool) -> u32 {
        let (res, borrow) = a.overflowing_sub(b);
        if s {
            let overflow = ((a ^ b) & (a ^ res) & 0x8000_0000) != 0;
            self.set_nz(res);
            self.set_flag(CPSR_C, !borrow);
            self.set_flag(CPSR_V, overflow);
        }
        res
    }

    fn alu_sbc(&mut self, a: u32, b: u32, c: u32, s: bool) -> u32 {
        let diff = (a as i64) - (b as i64) - (1 - c as i64);
        let res = diff as u32;
        if s {
            let overflow = ((a ^ b) & (a ^ res) & 0x8000_0000) != 0;
            self.set_nz(res);
            self.set_flag(CPSR_C, diff >= 0);
            self.set_flag(CPSR_V, overflow);
        }
        res
    }

    fn step_thumb(&mut self, mem: &mut Memory3ds) -> StepEvent {
        let pc = self.r[15];
        let ins = mem.read16(pc);
        self.r[15] = pc.wrapping_add(2);
        let pc4 = pc.wrapping_add(4);

        // SWI
        if (ins & 0xFF00) == 0xDF00 {
            return StepEvent::Svc((ins & 0xFF) as u8);
        }
        // Conditional branch
        if (ins & 0xF000) == 0xD000 {
            let cond = ((ins >> 8) & 0xF) as u32;
            if cond < 14 && self.cond_passed(cond) {
                let off = ((ins as i8) as i32) << 1;
                self.r[15] = pc4.wrapping_add(off as u32);
            }
            return StepEvent::Continue;
        }
        // Unconditional branch B
        if (ins & 0xF800) == 0xE000 {
            let off = (((ins & 0x7FF) as i32) << 21) >> 20;
            self.r[15] = pc4.wrapping_add(off as u32);
            return StepEvent::Continue;
        }
        // BL/BLX prefix + suffix
        if (ins & 0xF800) == 0xF000 {
            let off = (((ins & 0x7FF) as i32) << 21) >> 9;
            self.r[14] = pc4.wrapping_add(off as u32);
            return StepEvent::Continue;
        }
        if (ins & 0xE800) == 0xE800 {
            let is_bl = (ins & 0x1000) != 0;
            let target = self.r[14].wrapping_add(u32::from(ins & 0x7FF) << 1);
            self.r[14] = pc.wrapping_add(2) | 1;
            if is_bl {
                self.r[15] = target & !1;
            } else {
                self.cpsr &= !CPSR_T;
                self.r[15] = target & !3;
            }
            return StepEvent::Continue;
        }
        // Move/Compare/Add/Sub imm8
        if (ins & 0xE000) == 0x2000 {
            let op = (ins >> 11) & 3;
            let rd = ((ins >> 8) & 7) as usize;
            let imm = u32::from(ins & 0xFF);
            match op {
                0 => { self.r[rd] = imm; self.set_nz(imm); }
                1 => { self.alu_sub(self.r[rd], imm, true); }
                2 => { self.r[rd] = self.alu_add(self.r[rd], imm, true); }
                _ => { self.r[rd] = self.alu_sub(self.r[rd], imm, true); }
            }
            return StepEvent::Continue;
        }
        // ALU register ops (0x4000..0x43FF)
        if (ins & 0xFC00) == 0x4000 {
            let op = (ins >> 6) & 0xF;
            let rs = ((ins >> 3) & 7) as usize;
            let rd = (ins & 7) as usize;
            let a = self.r[rd];
            let b = self.r[rs];
            match op {
                0x0 => { self.r[rd] = a & b; self.set_nz(self.r[rd]); }
                0x1 => { self.r[rd] = a ^ b; self.set_nz(self.r[rd]); }
                0x2 => { let sh = b & 0xFF; self.r[rd] = if sh >= 32 { 0 } else { a << sh }; self.set_nz(self.r[rd]); }
                0x3 => { let sh = b & 0xFF; self.r[rd] = if sh >= 32 { 0 } else { a >> sh }; self.set_nz(self.r[rd]); }
                0x4 => { let sh = (b & 0xFF).min(31); self.r[rd] = ((a as i32) >> sh) as u32; self.set_nz(self.r[rd]); }
                0x5 => { self.r[rd] = self.alu_adc(a, b, u32::from(self.flag_c()), true); }
                0x6 => { self.r[rd] = self.alu_sbc(a, b, u32::from(self.flag_c()), true); }
                0x7 => { self.r[rd] = a.rotate_right(b & 31); self.set_nz(self.r[rd]); }
                0x8 => { self.set_nz(a & b); }
                0x9 => { self.r[rd] = self.alu_sub(0, b, true); }
                0xA => { self.alu_sub(a, b, true); }
                0xB => { self.alu_add(a, b, true); }
                0xC => { self.r[rd] = a | b; self.set_nz(self.r[rd]); }
                0xD => { self.r[rd] = a.wrapping_mul(b); self.set_nz(self.r[rd]); }
                0xE => { self.r[rd] = a & !b; self.set_nz(self.r[rd]); }
                _ => { self.r[rd] = !b; self.set_nz(self.r[rd]); }
            }
            return StepEvent::Continue;
        }
        // Hi-reg / BX / BLX
        if (ins & 0xFC00) == 0x4400 {
            let op = (ins >> 8) & 3;
            let h1 = usize::from((ins >> 7) & 1);
            let h2 = usize::from((ins >> 6) & 1);
            let rs = (((ins >> 3) & 7) as usize) | (h2 << 3);
            let rd = ((ins & 7) as usize) | (h1 << 3);
            let src = if rs == 15 { pc4 } else { self.r[rs] };
            match op {
                0 => self.r[rd] = self.r[rd].wrapping_add(src),
                1 => { self.alu_sub(self.r[rd], src, true); }
                2 => self.r[rd] = src,
                _ => {
                    if h1 != 0 {
                        self.r[14] = pc.wrapping_add(2) | 1;
                    }
                    self.set_flag(CPSR_T, (src & 1) != 0);
                    self.r[15] = src & !1;
                }
            }
            return StepEvent::Continue;
        }
        // PC-relative LDR
        if (ins & 0xF800) == 0x4800 {
            let rd = ((ins >> 8) & 7) as usize;
            let addr = (pc4 & !3).wrapping_add(u32::from(ins & 0xFF) << 2);
            self.r[rd] = mem.read32(addr);
            return StepEvent::Continue;
        }
        // Register-offset LDR/STR/LDRB/STRB/LDRH/STRH/LDSB/LDSH
        if (ins & 0xF000) == 0x5000 {
            let op = (ins >> 9) & 7;
            let ro = ((ins >> 6) & 7) as usize;
            let rb = ((ins >> 3) & 7) as usize;
            let rd = (ins & 7) as usize;
            let addr = self.r[rb].wrapping_add(self.r[ro]);
            match op {
                0 => mem.write32(addr, self.r[rd]),
                1 => mem.write16(addr, self.r[rd] as u16),
                2 => mem.write8(addr, self.r[rd] as u8),
                3 => self.r[rd] = (mem.read8(addr) as i8) as i32 as u32,
                4 => self.r[rd] = mem.read32(addr),
                5 => self.r[rd] = u32::from(mem.read16(addr)),
                6 => self.r[rd] = u32::from(mem.read8(addr)),
                _ => self.r[rd] = (mem.read16(addr) as i16) as i32 as u32,
            }
            return StepEvent::Continue;
        }
        // LDRH/STRH imm5
        if (ins & 0xF000) == 0x8000 {
            let load = (ins & (1 << 11)) != 0;
            let imm = u32::from((ins >> 6) & 0x1F) << 1;
            let rb = ((ins >> 3) & 7) as usize;
            let rd = (ins & 7) as usize;
            let addr = self.r[rb].wrapping_add(imm);
            if load {
                self.r[rd] = u32::from(mem.read16(addr));
            } else {
                mem.write16(addr, self.r[rd] as u16);
            }
            return StepEvent::Continue;
        }
        // SP-relative LDR/STR
        if (ins & 0xF000) == 0x9000 {
            let load = (ins & (1 << 11)) != 0;
            let rd = ((ins >> 8) & 7) as usize;
            let addr = self.r[13].wrapping_add(u32::from(ins & 0xFF) << 2);
            if load {
                self.r[rd] = mem.read32(addr);
            } else {
                mem.write32(addr, self.r[rd]);
            }
            return StepEvent::Continue;
        }
        // Load address (ADD Rd, PC/SP, #imm8*4)
        if (ins & 0xF000) == 0xA000 {
            let sp = (ins & (1 << 11)) != 0;
            let rd = ((ins >> 8) & 7) as usize;
            let base = if sp { self.r[13] } else { pc4 & !3 };
            self.r[rd] = base.wrapping_add(u32::from(ins & 0xFF) << 2);
            return StepEvent::Continue;
        }
        // Adjust SP (ADD/SUB SP, #imm7*4)
        if (ins & 0xFF00) == 0xB000 {
            let sub = (ins & (1 << 7)) != 0;
            let imm = u32::from(ins & 0x7F) << 2;
            self.r[13] = if sub { self.r[13].wrapping_sub(imm) } else { self.r[13].wrapping_add(imm) };
            return StepEvent::Continue;
        }
        // SXTH/SXTB/UXTH/UXTB / REV / REV16
        if (ins & 0xFF00) == 0xB200 {
            let op = (ins >> 6) & 3;
            let rm = ((ins >> 3) & 7) as usize;
            let rd = (ins & 7) as usize;
            self.r[rd] = match op {
                0 => (self.r[rm] as u16 as i16) as i32 as u32,
                1 => (self.r[rm] as u8 as i8) as i32 as u32,
                2 => self.r[rm] & 0xFFFF,
                _ => self.r[rm] & 0xFF,
            };
            return StepEvent::Continue;
        }
        // PUSH / POP
        if (ins & 0xF600) == 0xB400 {
            let pop = (ins & 0x0800) != 0;
            let r_bit = (ins & 0x0100) != 0;
            let rlist = ins & 0xFF;
            if pop {
                let mut sp = self.r[13];
                for reg in 0..8usize {
                    if (rlist & (1 << reg)) != 0 {
                        self.r[reg] = mem.read32(sp);
                        sp = sp.wrapping_add(4);
                    }
                }
                if r_bit {
                    let v = mem.read32(sp);
                    sp = sp.wrapping_add(4);
                    self.set_flag(CPSR_T, (v & 1) != 0);
                    self.r[15] = v & !1;
                }
                self.r[13] = sp;
            } else {
                let count = rlist.count_ones() + u32::from(r_bit);
                let mut sp = self.r[13].wrapping_sub(count * 4);
                self.r[13] = sp;
                for reg in 0..8usize {
                    if (rlist & (1 << reg)) != 0 {
                        mem.write32(sp, self.r[reg]);
                        sp = sp.wrapping_add(4);
                    }
                }
                if r_bit {
                    mem.write32(sp, self.r[14]);
                }
            }
            return StepEvent::Continue;
        }
        // LDMIA / STMIA
        if (ins & 0xF000) == 0xC000 {
            let load = (ins & (1 << 11)) != 0;
            let rb = ((ins >> 8) & 7) as usize;
            let rlist = ins & 0xFF;
            let mut addr = self.r[rb];
            for reg in 0..8usize {
                if (rlist & (1 << reg)) != 0 {
                    if load {
                        self.r[reg] = mem.read32(addr);
                    } else {
                        mem.write32(addr, self.r[reg]);
                    }
                    addr = addr.wrapping_add(4);
                }
            }
            if !load || (rlist & (1 << rb)) == 0 {
                self.r[rb] = addr;
            }
            return StepEvent::Continue;
        }
        // Shifts / Add-Sub
        if (ins & 0xE000) == 0x0000 {
            let op = (ins >> 11) & 3;
            let rd = (ins & 7) as usize;
            let rs = ((ins >> 3) & 7) as usize;
            if op == 3 {
                let sub = (ins & (1 << 9)) != 0;
                let imm = (ins & (1 << 10)) != 0;
                let rn = ((ins >> 6) & 7) as usize;
                let b = if imm { rn as u32 } else { self.r[rn] };
                self.r[rd] = if sub {
                    self.alu_sub(self.r[rs], b, true)
                } else {
                    self.alu_add(self.r[rs], b, true)
                };
            } else {
                let sh = u32::from((ins >> 6) & 0x1F);
                let v = self.r[rs];
                self.r[rd] = match op {
                    0 => v << sh,
                    1 => if sh == 0 { 0 } else { v >> sh },
                    _ => if sh == 0 { ((v as i32) >> 31) as u32 } else { ((v as i32) >> sh) as u32 },
                };
                self.set_nz(self.r[rd]);
            }
            return StepEvent::Continue;
        }
        // LDR/STR imm5
        if (ins & 0xE000) == 0x6000 {
            let byte = (ins & (1 << 12)) != 0;
            let load = (ins & (1 << 11)) != 0;
            let imm = u32::from((ins >> 6) & 0x1F);
            let rb = ((ins >> 3) & 7) as usize;
            let rd = (ins & 7) as usize;
            let addr = self.r[rb].wrapping_add(if byte { imm } else { imm << 2 });
            if load {
                self.r[rd] = if byte { u32::from(mem.read8(addr)) } else { mem.read32(addr) };
            } else if byte {
                mem.write8(addr, self.r[rd] as u8);
            } else {
                mem.write32(addr, self.r[rd]);
            }
            return StepEvent::Continue;
        }
        self.last_unimpl_opcode = Some(u32::from(ins));
        StepEvent::Continue
    }
}

fn exec_parallel_arith(op24_20: u32, op7_5: u32, a: u32, b: u32) -> Option<(u32, Option<u8>)> {
    let ab = a.to_le_bytes();
    let bb = b.to_le_bytes();
    match (op24_20, op7_5) {
        (0x01, 4) => {
            // SADD8
            let mut out = [0u8; 4];
            let mut ge = 0u8;
            for i in 0..4 {
                let s = (ab[i] as i8 as i32) + (bb[i] as i8 as i32);
                out[i] = s as i8 as u8;
                if s >= 0 { ge |= 1 << i; }
            }
            Some((u32::from_le_bytes(out), Some(ge)))
        }
        (0x01, 7) => {
            // SSUB8
            let mut out = [0u8; 4];
            let mut ge = 0u8;
            for i in 0..4 {
                let s = (ab[i] as i8 as i32) - (bb[i] as i8 as i32);
                out[i] = s as i8 as u8;
                if s >= 0 { ge |= 1 << i; }
            }
            Some((u32::from_le_bytes(out), Some(ge)))
        }
        (0x02, 4) => {
            // QADD8
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = (ab[i] as i8).saturating_add(bb[i] as i8) as u8;
            }
            Some((u32::from_le_bytes(out), None))
        }
        (0x02, 7) => {
            // QSUB8
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = (ab[i] as i8).saturating_sub(bb[i] as i8) as u8;
            }
            Some((u32::from_le_bytes(out), None))
        }
        (0x05, 4) => {
            // UADD8
            let mut out = [0u8; 4];
            let mut ge = 0u8;
            for i in 0..4 {
                let s = u32::from(ab[i]) + u32::from(bb[i]);
                out[i] = s as u8;
                if s >= 0x100 { ge |= 1 << i; }
            }
            Some((u32::from_le_bytes(out), Some(ge)))
        }
        (0x05, 7) => {
            // USUB8
            let mut out = [0u8; 4];
            let mut ge = 0u8;
            for i in 0..4 {
                let s = i32::from(ab[i]) - i32::from(bb[i]);
                out[i] = s as u8;
                if s >= 0 { ge |= 1 << i; }
            }
            Some((u32::from_le_bytes(out), Some(ge)))
        }
        (0x06, 4) => {
            // UQADD8
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = ab[i].saturating_add(bb[i]);
            }
            Some((u32::from_le_bytes(out), None))
        }
        (0x06, 7) => {
            // UQSUB8 (used by CTR SDK ARMv6 strlen!)
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = ab[i].saturating_sub(bb[i]);
            }
            Some((u32::from_le_bytes(out), None))
        }
        (0x07, 4) => {
            // UHADD8
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = ((u32::from(ab[i]) + u32::from(bb[i])) >> 1) as u8;
            }
            Some((u32::from_le_bytes(out), None))
        }
        (0x07, 7) => {
            // UHSUB8
            let mut out = [0u8; 4];
            for i in 0..4 {
                out[i] = ((i32::from(ab[i]) - i32::from(bb[i])) >> 1) as u8;
            }
            Some((u32::from_le_bytes(out), None))
        }
        _ => None,
    }
}

fn vfp_cmp_flags_f64(x: f64, y: f64) -> u32 {
    if x.is_nan() || y.is_nan() {
        CPSR_C | CPSR_V
    } else if x == y {
        CPSR_Z | CPSR_C
    } else if x < y {
        CPSR_N
    } else {
        CPSR_C
    }
}

#[cfg(test)]
mod layout_tests {
    use super::CpuContext;
    use ctr_recomp::arm_lift::*;

    #[test]
    fn cpu_context_offsets_match_aot_recompiler() {
        assert_eq!(std::mem::offset_of!(CpuContext, r), OFF_R as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, cpsr), OFF_CPSR as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, fpscr), OFF_FPSCR as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, tpidruro), OFF_TPIDRURO as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, aot_text_base), OFF_AOT_TEXT_BASE as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, aot_text_size), OFF_AOT_TEXT_SIZE as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, vfp_s), OFF_S as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, aot_code_ptr), OFF_AOT_CODE_PTR as usize);
        assert_eq!(std::mem::offset_of!(CpuContext, jump_table_ptr), OFF_JUMP_TABLE_PTR as usize);
    }
}
