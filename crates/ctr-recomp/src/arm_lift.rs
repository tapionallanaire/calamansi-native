//! Static AOT ARMv6K (ARM32 + VFPv2) -> AArch64 Binary Recompiler.
//!
//! Translates an entire Nintendo 3DS `.text` binary ahead of time during **Build** into a flat
//! native AArch64 machine-code image (`recomp.a64`) plus an O(1) `jump_table.bin`.
//!
//! Key properties:
//! - Zero runtime JIT compilation or I-cache flushes during gameplay.
//! - Direct static `B`/`BL`/`Bcc` branch linking across the entire `.text` image.
//! - Shared inline O(1) `trampoline_dispatch` for `BX`, `BLX`, `LDM {..., pc}`, `LDR pc`, etc.,
//!   keeping function calls, returns, and C++ vtables inside native AArch64.
//! - Native AArch64 FP translation for VFPv2 (`VLDR/VSTR`, `VLDM/VSTM`, `VMOV`, `VADD/VSUB/VMUL`,
//!   `VMLA/VMLS/VNMLA/VNMLS`, `VDIV/VSQRT/VABS/VNEG`, `VCMP/VCMPE`, `VMRS/VMSR`, `VCVT`).
//! - Never touches `x18` (Android arm64 ShadowCallStack platform register).

#![allow(dead_code)]

use serde::{Deserialize, Serialize};

// ── Shared `CpuContext` byte offsets (must match `ctr_runtime::cpu_ctx::CpuContext`) ─────────

pub const OFF_R: u32 = 0;                // [u32; 16] (bytes 0..64; r[15] = pc at byte 60)
pub const OFF_PC: u32 = 60;              // r[15]
pub const OFF_CPSR: u32 = 64;            // u32
pub const OFF_FPSCR: u32 = 68;           // u32
pub const OFF_TPIDRURO: u32 = 72;        // u32
pub const OFF_AOT_TEXT_BASE: u32 = 76;   // u32
pub const OFF_AOT_TEXT_SIZE: u32 = 80;   // u32
pub const OFF_S: u32 = 88;               // [u32; 32] (bytes 88..216, 8-byte aligned for d0..d15)
pub const OFF_AOT_CODE_PTR: u32 = 216;   // *const u8 (8-byte aligned)
pub const OFF_JUMP_TABLE_PTR: u32 = 224; // *const u32 (8-byte aligned)

pub const CPSR_T: u32 = 1 << 5;

/// Binary magic header metadata stored alongside `recomp.a64` and `jump_table.bin`.
pub const AOT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AotStats {
    pub text_vaddr: u32,
    pub text_bytes: u32,
    pub total_arm_insns: u32,
    pub lifted_arm_insns: u32,
    pub lifted_vfp_insns: u32,
    pub fallback_insns: u32,
    pub direct_branches_linked: u32,
    pub indirect_dispatches: u32,
    pub a64_bytes: usize,
    pub jump_table_entries: usize,
    pub coverage_pct: f32,
}

#[derive(Debug, Clone)]
pub struct AotArtifact {
    pub code_a64: Vec<u8>,
    pub jump_table: Vec<u32>,
    pub stats: AotStats,
}

// ── AArch64 Register Mapping ─────────────────────────────────────────────────────────────────

/// Maps guest ARM11 registers `r0..r14` onto 15 dedicated AArch64 hardware registers.
/// Never touches `x18` (Android platform register), `x29/x30`, or `x0..x6` / `x16/x17` (scratch).
const GUEST_REG: [u32; 15] = [
    8, 9, 10, 11, 12, 13, 14, 15, // r0..r7  -> w8..w15
    23, 24, 25, 26, 27, 28,       // r8..r13 -> w23..w28
    7,                            // r14(LR) -> w7
];

const R_CPU: u32 = 19;   // x19 = *mut CpuContext
const R_PT: u32 = 20;    // x20 = *const *mut u8 (page_table)
const R_STEPS: u32 = 21; // w21 = guest instructions executed
const R_MAX: u32 = 22;   // w22 = max_steps budget
const WZR: u32 = 31;
const SP: u32 = 31;

struct A64Asm {
    code: Vec<u32>,
}

impl A64Asm {
    fn with_capacity(words: usize) -> Self {
        Self {
            code: Vec::with_capacity(words),
        }
    }

    #[inline]
    fn pos(&self) -> usize {
        self.code.len()
    }

    #[inline]
    fn emit(&mut self, insn: u32) {
        self.code.push(insn);
    }

    #[inline]
    fn patch_b(&mut self, at: usize, target: usize) {
        let rel = (target as isize) - (at as isize);
        assert!(
            (-0x0200_0000..0x0200_0000).contains(&rel),
            "AArch64 B rel26 out of range: {rel}"
        );
        self.code[at] = 0x1400_0000 | ((rel as u32) & 0x03FF_FFFF);
    }

    #[inline]
    fn patch_b_cond(&mut self, at: usize, cond: u32, target: usize) {
        let rel = (target as isize) - (at as isize);
        assert!(
            (-0x0004_0000..0x0004_0000).contains(&rel),
            "AArch64 B.cond rel19 out of range: {rel}"
        );
        self.code[at] = 0x5400_0000 | (((rel as u32) & 0x7FFFF) << 5) | (cond & 0xF);
    }

    #[inline]
    fn patch_cbz32(&mut self, at: usize, rt: u32, target: usize) {
        let rel = (target as isize) - (at as isize);
        assert!(
            (-0x0004_0000..0x0004_0000).contains(&rel),
            "AArch64 CBZ rel19 out of range: {rel}"
        );
        self.code[at] = 0x3400_0000 | (((rel as u32) & 0x7FFFF) << 5) | (rt & 31);
    }

    #[inline]
    fn patch_cbz64(&mut self, at: usize, rt: u32, target: usize) {
        let rel = (target as isize) - (at as isize);
        assert!(
            (-0x0004_0000..0x0004_0000).contains(&rel),
            "AArch64 CBZ64 rel19 out of range: {rel}"
        );
        self.code[at] = 0xB400_0000 | (((rel as u32) & 0x7FFFF) << 5) | (rt & 31);
    }

    #[inline]
    fn patch_cbnz32(&mut self, at: usize, rt: u32, target: usize) {
        let rel = (target as isize) - (at as isize);
        assert!(
            (-0x0004_0000..0x0004_0000).contains(&rel),
            "AArch64 CBNZ rel19 out of range: {rel}"
        );
        self.code[at] = 0x3500_0000 | (((rel as u32) & 0x7FFFF) << 5) | (rt & 31);
    }

    #[inline]
    fn patch_tbnz32(&mut self, at: usize, rt: u32, bit: u32, target: usize) {
        let rel = (target as isize) - (at as isize);
        assert!(
            (-0x2000..0x2000).contains(&rel),
            "AArch64 TBNZ rel14 out of range: {rel}"
        );
        self.code[at] = 0x3700_0000 | ((bit & 31) << 19) | (((rel as u32) & 0x3FFF) << 5) | (rt & 31);
    }

    // Load/Store pair (64-bit)
    fn stp_pre(&mut self, rt1: u32, rt2: u32, rn: u32, imm_bytes: i32) {
        let imm7 = ((imm_bytes / 8) & 0x7F) as u32;
        self.emit(0xA980_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt1);
    }
    fn stp_off(&mut self, rt1: u32, rt2: u32, rn: u32, imm_bytes: i32) {
        let imm7 = ((imm_bytes / 8) & 0x7F) as u32;
        self.emit(0xA900_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt1);
    }
    fn ldp_off(&mut self, rt1: u32, rt2: u32, rn: u32, imm_bytes: i32) {
        let imm7 = ((imm_bytes / 8) & 0x7F) as u32;
        self.emit(0xA940_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt1);
    }
    fn ldp_post(&mut self, rt1: u32, rt2: u32, rn: u32, imm_bytes: i32) {
        let imm7 = ((imm_bytes / 8) & 0x7F) as u32;
        self.emit(0xA8C0_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt1);
    }

    // Load/Store unsigned offset (int + FP)
    fn ldr_w_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xB940_0000 | (((byte_off >> 2) & 0xFFF) << 10) | (rn << 5) | rt);
    }
    fn str_w_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xB900_0000 | (((byte_off >> 2) & 0xFFF) << 10) | (rn << 5) | rt);
    }
    fn ldr_x_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xF940_0000 | (((byte_off >> 3) & 0xFFF) << 10) | (rn << 5) | rt);
    }
    fn ldr_s_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xBD40_0000 | (((byte_off >> 2) & 0xFFF) << 10) | (rn << 5) | rt);
    }
    fn str_s_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xBD00_0000 | (((byte_off >> 2) & 0xFFF) << 10) | (rn << 5) | rt);
    }
    fn ldr_d_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xFD40_0000 | (((byte_off >> 3) & 0xFFF) << 10) | (rn << 5) | rt);
    }
    fn str_d_uoff(&mut self, rt: u32, rn: u32, byte_off: u32) {
        self.emit(0xFD00_0000 | (((byte_off >> 3) & 0xFFF) << 10) | (rn << 5) | rt);
    }

    // Load/Store register offset (UXTW)
    fn ldr_x_uxtw3(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xF860_5800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldr_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xB860_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn str_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xB820_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldrb_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0x3860_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn strb_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0x3820_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldrh_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0x7860_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn strh_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0x7820_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldrsb_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0x38E0_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldrsh_w_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0x78E0_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldr_s_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xBC60_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn str_s_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xBC20_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn ldr_d_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xFC60_4800 | (rm << 16) | (rn << 5) | rt);
    }
    fn str_d_uxtw(&mut self, rt: u32, rn: u32, rm: u32) {
        self.emit(0xFC20_4800 | (rm << 16) | (rn << 5) | rt);
    }

    // Immediate moves
    fn movz_w(&mut self, rd: u32, imm16: u32, hw: u32) {
        self.emit(0x5280_0000 | ((hw & 1) << 21) | ((imm16 & 0xFFFF) << 5) | rd);
    }
    fn movk_w(&mut self, rd: u32, imm16: u32, hw: u32) {
        self.emit(0x7280_0000 | ((hw & 1) << 21) | ((imm16 & 0xFFFF) << 5) | rd);
    }
    fn mov_imm32(&mut self, rd: u32, val: u32) {
        self.movz_w(rd, val & 0xFFFF, 0);
        if (val >> 16) != 0 {
            self.movk_w(rd, val >> 16, 1);
        }
    }

    // Register moves & ALU
    fn mov_w(&mut self, rd: u32, rm: u32) {
        self.emit(0x2A00_03E0 | (rm << 16) | rd);
    }
    fn mov_x(&mut self, rd: u32, rm: u32) {
        self.emit(0xAA00_03E0 | (rm << 16) | rd);
    }
    fn add_x_uxtw(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x8B20_4000 | (rm << 16) | (rn << 5) | rd);
    }
    fn add_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x0B00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn adds_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x2B00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn sub_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x4B00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn subs_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x6B00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn adc_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x1A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn adcs_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x3A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn sbc_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x5A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn sbcs_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x7A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn and_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x0A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn ands_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x6A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn bic_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x0A20_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn orr_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x2A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn orn_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x2A20_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn eor_w(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x4A00_0000 | (rm << 16) | (rn << 5) | rd);
    }
    fn add_w_imm(&mut self, rd: u32, rn: u32, imm12: u32) {
        self.emit(0x1100_0000 | ((imm12 & 0xFFF) << 10) | (rn << 5) | rd);
    }
    fn sub_w_imm(&mut self, rd: u32, rn: u32, imm12: u32) {
        self.emit(0x5100_0000 | ((imm12 & 0xFFF) << 10) | (rn << 5) | rd);
    }
    fn cmp_w_reg(&mut self, rn: u32, rm: u32) {
        self.subs_w(WZR, rn, rm);
    }

    // Shifts & bitfields
    fn lsl_w_imm(&mut self, rd: u32, rn: u32, amt: u32) {
        let a = amt & 31;
        if a == 0 {
            if rd != rn {
                self.mov_w(rd, rn);
            }
            return;
        }
        let immr = (32 - a) & 31;
        let imms = 31 - a;
        self.emit(0x5300_0000 | (immr << 16) | (imms << 10) | (rn << 5) | rd);
    }
    fn lsr_w_imm(&mut self, rd: u32, rn: u32, amt: u32) {
        let a = amt & 31;
        if a == 0 {
            if rd != rn {
                self.mov_w(rd, rn);
            }
            return;
        }
        self.emit(0x5300_7C00 | (a << 16) | (rn << 5) | rd);
    }
    fn asr_w_imm(&mut self, rd: u32, rn: u32, amt: u32) {
        let a = amt & 31;
        if a == 0 {
            if rd != rn {
                self.mov_w(rd, rn);
            }
            return;
        }
        self.emit(0x1300_7C00 | (a << 16) | (rn << 5) | rd);
    }
    fn ror_w_imm(&mut self, rd: u32, rn: u32, amt: u32) {
        let a = amt & 31;
        if a == 0 {
            if rd != rn {
                self.mov_w(rd, rn);
            }
            return;
        }
        self.emit(0x1380_0000 | (rn << 16) | (a << 10) | (rn << 5) | rd);
    }
    fn and_w_0fff(&mut self, rd: u32, rn: u32) {
        self.emit(0x5300_2C00 | (rn << 5) | rd);
    }
    fn uxtb_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x5300_1C00 | (rn << 5) | rd);
    }
    fn uxth_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x5300_3C00 | (rn << 5) | rd);
    }
    fn sxtb_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x1300_1C00 | (rn << 5) | rd);
    }
    fn sxth_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x1300_3C00 | (rn << 5) | rd);
    }
    fn clz_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x5AC0_1000 | (rn << 5) | rd);
    }
    fn rev_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x5AC0_0800 | (rn << 5) | rd);
    }
    fn rev16_w(&mut self, rd: u32, rn: u32) {
        self.emit(0x5AC0_0400 | (rn << 5) | rd);
    }

    // Multiply
    fn madd_w(&mut self, rd: u32, rn: u32, rm: u32, ra: u32) {
        self.emit(0x1B00_0000 | (rm << 16) | (ra << 10) | (rn << 5) | rd);
    }
    fn umull_x(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x9BA0_7C00 | (rm << 16) | (rn << 5) | rd);
    }
    fn smull_x(&mut self, rd: u32, rn: u32, rm: u32) {
        self.emit(0x9B20_7C00 | (rm << 16) | (rn << 5) | rd);
    }
    fn lsr_x_32(&mut self, rd: u32, rn: u32) {
        self.emit(0xD360_FC00 | (rn << 5) | rd);
    }

    // Native AArch64 VFP/NEON Scalar Floating-Point (`ty`: 0 = f32 `S`, 1 = f64 `D`)
    fn fmul(&mut self, ty: u32, rd: u32, rn: u32, rm: u32) {
        self.emit(0x1E20_0800 | ((ty & 1) << 22) | (rm << 16) | (rn << 5) | rd);
    }
    fn fdiv(&mut self, ty: u32, rd: u32, rn: u32, rm: u32) {
        self.emit(0x1E20_1800 | ((ty & 1) << 22) | (rm << 16) | (rn << 5) | rd);
    }
    fn fadd(&mut self, ty: u32, rd: u32, rn: u32, rm: u32) {
        self.emit(0x1E20_2800 | ((ty & 1) << 22) | (rm << 16) | (rn << 5) | rd);
    }
    fn fsub(&mut self, ty: u32, rd: u32, rn: u32, rm: u32) {
        self.emit(0x1E20_3800 | ((ty & 1) << 22) | (rm << 16) | (rn << 5) | rd);
    }
    fn fabs(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E20_C000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }
    fn fneg(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E21_4000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }
    fn fsqrt(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E21_C000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }
    fn fcvt_d_from_s(&mut self, rd: u32, rn: u32) {
        self.emit(0x1E22_C000 | (rn << 5) | rd);
    }
    fn fcvt_s_from_d(&mut self, rd: u32, rn: u32) {
        self.emit(0x1E62_4000 | (rn << 5) | rd);
    }
    fn fcmp_reg(&mut self, ty: u32, rn: u32, rm: u32) {
        self.emit(0x1E20_2000 | ((ty & 1) << 22) | (rm << 16) | (rn << 5));
    }
    fn fcmp_zero(&mut self, ty: u32, rn: u32) {
        self.emit(0x1E20_2008 | ((ty & 1) << 22) | (rn << 5));
    }
    fn scvtf_w(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E22_0000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }
    fn ucvtf_w(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E23_0000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }
    fn fcvtzs_w(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E38_0000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }
    fn fcvtzu_w(&mut self, ty: u32, rd: u32, rn: u32) {
        self.emit(0x1E39_0000 | ((ty & 1) << 22) | (rn << 5) | rd);
    }

    // System NZCV & branches
    fn mrs_nzcv(&mut self, rt: u32) {
        self.emit(0xD53B_4200 | rt);
    }
    fn msr_nzcv(&mut self, rt: u32) {
        self.emit(0xD51B_4200 | rt);
    }
    fn br_x(&mut self, rn: u32) {
        self.emit(0xD61F_0000 | (rn << 5));
    }
    fn ret(&mut self) {
        self.emit(0xD65F_03C0);
    }
}

#[inline]
fn emit_read_guest(a: &mut A64Asm, reg: usize, pc8: u32, dst_w: u32) -> u32 {
    if reg < 15 {
        GUEST_REG[reg]
    } else {
        a.mov_imm32(dst_w, pc8);
        dst_w
    }
}

fn emit_logical_flags(a: &mut A64Asm, res_w: u32, carry_w: Option<u32>) {
    a.mrs_nzcv(5);
    a.ands_w(WZR, res_w, res_w);
    a.mrs_nzcv(6);
    if let Some(cw) = carry_w {
        a.movz_w(3, 0x1000, 1);
        a.and_w(5, 5, 3);
        // UBFIZ w4, cw, #29, #1
        a.emit(0x5303_0000 | (cw << 5) | 4);
        a.orr_w(6, 6, 5);
        a.orr_w(6, 6, 4);
    } else {
        a.movz_w(3, 0x3000, 1);
        a.and_w(5, 5, 3);
        a.orr_w(6, 6, 5);
    }
    a.msr_nzcv(6);
}

#[derive(Clone, Copy)]
enum BailPatch {
    Cbz64(u32),
    Cbnz32(u32),
    Tbnz32(u32, u32),
}

struct ColdBail {
    sites: Vec<(usize, BailPatch)>,
    pc: u32,
}

struct DirectBranchPatch {
    site: usize,
    target_pc: u32,
    target_idx: Option<usize>,
    /// If `Some(cond)`, this is a `B.cond` site that jumps to a trampoline if out of ±1 MiB range.
    cond: Option<u32>,
}

/// Emit fastmem bounds + cross-page + page-table null check for guest address in `w0`.
/// On success: `x2` = host page base pointer, `w1` = `addr & 0xFFF`, NZCV untouched!
/// On failure: jumps to a cold bail stub that exits cleanly BEFORE executing `pc`.
fn emit_fastmem_check(
    a: &mut A64Asm,
    pc: u32,
    access_bytes: u32,
    cold_bails: &mut Vec<ColdBail>,
) {
    let mut sites = Vec::with_capacity(3);
    // Bounds: addr < 0x2000_0000
    a.lsr_w_imm(1, 0, 29);
    let b1 = a.pos();
    a.emit(0);
    sites.push((b1, BailPatch::Cbnz32(1)));
    // Page offset & flag-free cross-page check
    a.and_w_0fff(1, 0);
    if access_bytes > 1 {
        a.add_w_imm(3, 1, access_bytes - 1);
        let b2 = a.pos();
        a.emit(0);
        sites.push((b2, BailPatch::Tbnz32(3, 12)));
    }
    // Page table lookup
    a.lsr_w_imm(2, 0, 12);
    a.ldr_x_uxtw3(2, R_PT, 2);
    let b3 = a.pos();
    a.emit(0);
    sites.push((b3, BailPatch::Cbz64(2)));
    cold_bails.push(ColdBail { sites, pc });
}

/// Statically AOT-recompile an entire ARM32 + VFPv2 `.text` binary into native AArch64 code.
pub fn compile_text_aot(text_bytes: &[u8], text_vaddr: u32) -> AotArtifact {
    let num_insns = text_bytes.len() / 4;
    let text_size = (num_insns * 4) as u32;
    let mut a = A64Asm::with_capacity(num_insns * 8 + 1024);
    let mut jump_table = vec![0u32; num_insns];

    // ── Shared Entry Trampoline at offset 0 ──────────────────────────────────────────────────
    // Signature: `extern "C" fn(cpu: *mut CpuContext, pt: *const *mut u8, max_steps: u32, entry_pc: u32) -> u32`
    a.stp_pre(29, 30, SP, -96);
    a.stp_off(19, 20, SP, 16);
    a.stp_off(21, 22, SP, 32);
    a.stp_off(23, 24, SP, 48);
    a.stp_off(25, 26, SP, 64);
    a.stp_off(27, 28, SP, 80);

    a.mov_x(R_CPU, 0);
    a.mov_x(R_PT, 1);
    a.movz_w(R_STEPS, 0, 0);
    a.mov_w(R_MAX, 2);
    a.mov_w(0, 3); // w0 = entry_pc

    for (i, &hr) in GUEST_REG.iter().enumerate() {
        a.ldr_w_uoff(hr, R_CPU, (i as u32) * 4);
    }
    a.ldr_w_uoff(1, R_CPU, OFF_CPSR);
    a.movz_w(2, 0xF000, 1);
    a.and_w(1, 1, 2);
    a.msr_nzcv(1);

    let enter_to_dispatch = a.pos();
    a.emit(0); // B trampoline_dispatch_arm

    // ── Shared Exit Trampoline (expects `w0 = next_pc`, `w21 = steps`, guest NZCV live) ──────
    let trampoline_exit = a.pos();
    a.str_w_uoff(0, R_CPU, OFF_PC);
    for (i, &hr) in GUEST_REG.iter().enumerate() {
        a.str_w_uoff(hr, R_CPU, (i as u32) * 4);
    }
    a.mrs_nzcv(1);
    a.ldr_w_uoff(2, R_CPU, OFF_CPSR);
    a.movz_w(3, 0xF000, 1);
    a.bic_w(2, 2, 3);
    a.orr_w(2, 2, 1);
    a.str_w_uoff(2, R_CPU, OFF_CPSR);

    a.mov_w(0, R_STEPS);
    a.ldp_off(27, 28, SP, 80);
    a.ldp_off(25, 26, SP, 64);
    a.ldp_off(23, 24, SP, 48);
    a.ldp_off(21, 22, SP, 32);
    a.ldp_off(19, 20, SP, 16);
    a.ldp_post(29, 30, SP, 96);
    a.ret();

    // ── Shared O(1) Indirect Branch Dispatcher (BX / BLX / LDM PC) ──────────────────────────
    // Expects `w0 = target_pc | thumb_bit`, guest NZCV live, `w21` already updated.
    let trampoline_dispatch_bx = a.pos();
    a.mrs_nzcv(16); // x16 = saved guest NZCV
    // Check Thumb bit (bit 0) -> update CPSR_T and exit to Thumb fallback
    let bx_is_thumb = a.pos();
    a.emit(0); // TBNZ w0, #0, thumb_exit
    // Clear CPSR_T just in case (actually we only enter AOT in ARM mode so CPSR_T is already 0!)
    let b_to_arm_dispatch = a.pos();
    a.emit(0); // B dispatch_body

    let thumb_exit = a.pos();
    a.patch_tbnz32(bx_is_thumb, 0, 0, thumb_exit);
    a.ldr_w_uoff(2, R_CPU, OFF_CPSR);
    a.movz_w(4, CPSR_T, 0);
    a.orr_w(2, 2, 4);
    a.str_w_uoff(2, R_CPU, OFF_CPSR);
    a.movz_w(4, 1, 0);
    a.bic_w(0, 0, 4);
    a.msr_nzcv(16);
    let j_thumb_exit = a.pos();
    a.emit(0);
    a.patch_b(j_thumb_exit, trampoline_exit);

    // ARM-mode indirect dispatch (expects `w0 = target_pc`, guest NZCV live)
    let trampoline_dispatch_arm = a.pos();
    a.patch_b(enter_to_dispatch, trampoline_dispatch_arm);
    a.mrs_nzcv(16);

    let dispatch_body = a.pos();
    a.patch_b(b_to_arm_dispatch, dispatch_body);
    // Unaligned check (bit 0 or 1 set -> exit)
    let bad_align0 = a.pos();
    a.emit(0); // TBNZ w0, #0, dispatch_exit
    let bad_align1 = a.pos();
    a.emit(0); // TBNZ w0, #1, dispatch_exit
    // Step budget check
    a.cmp_w_reg(R_STEPS, R_MAX);
    let over_budget = a.pos();
    a.emit(0); // B.HS dispatch_exit
    // Range check: offset = w0 - text_base; must be < text_size
    a.ldr_w_uoff(5, R_CPU, OFF_AOT_TEXT_BASE);
    a.subs_w(4, 0, 5);
    let below_base = a.pos();
    a.emit(0); // B.LO dispatch_exit
    a.ldr_w_uoff(5, R_CPU, OFF_AOT_TEXT_SIZE);
    a.cmp_w_reg(4, 5);
    let above_end = a.pos();
    a.emit(0); // B.HS dispatch_exit
    // O(1) jump table lookup: `w4` is 4-byte aligned == exact byte offset in `jump_table`!
    a.ldr_x_uoff(5, R_CPU, OFF_JUMP_TABLE_PTR);
    a.ldr_w_uxtw(4, 5, 4);
    let not_lifted = a.pos();
    a.emit(0); // CBZ w4, dispatch_exit
    // Compute native code address: `x4 = aot_code_ptr + w4`
    a.ldr_x_uoff(5, R_CPU, OFF_AOT_CODE_PTR);
    a.add_x_uxtw(4, 5, 4);
    a.msr_nzcv(16);
    a.br_x(4);

    let dispatch_exit = a.pos();
    a.patch_tbnz32(bad_align0, 0, 0, dispatch_exit);
    a.patch_tbnz32(bad_align1, 0, 1, dispatch_exit);
    a.patch_b_cond(over_budget, 0x2, dispatch_exit); // HS
    a.patch_b_cond(below_base, 0x3, dispatch_exit);  // LO
    a.patch_b_cond(above_end, 0x2, dispatch_exit);   // HS
    a.patch_cbz32(not_lifted, 4, dispatch_exit);
    a.msr_nzcv(16);
    let j_disp_exit = a.pos();
    a.emit(0);
    a.patch_b(j_disp_exit, trampoline_exit);

    // ── Pass 1: Translate Every ARM32 + VFPv2 Instruction in `.text` ─────────────────────────
    let mut direct_patches: Vec<DirectBranchPatch> = Vec::with_capacity(num_insns / 6);
    let mut cold_bails: Vec<ColdBail> = Vec::with_capacity(512);
    let mut lifted_arm_insns = 0u32;
    let mut lifted_vfp_insns = 0u32;
    let mut fallback_insns = 0u32;
    let mut indirect_dispatches = 0u32;
    let mut prev_fell_through = false;

    let flush_cold_bails = |a: &mut A64Asm, bails: &mut Vec<ColdBail>, need_skip_br: bool| {
        if bails.is_empty() {
            return;
        }
        let skip = if need_skip_br {
            let p = a.pos();
            a.emit(0);
            Some(p)
        } else {
            None
        };
        for bail in bails.drain(..) {
            let stub = a.pos();
            for (site, kind) in bail.sites {
                match kind {
                    BailPatch::Cbz64(r) => a.patch_cbz64(site, r, stub),
                    BailPatch::Cbnz32(r) => a.patch_cbnz32(site, r, stub),
                    BailPatch::Tbnz32(r, bit) => a.patch_tbnz32(site, r, bit, stub),
                }
            }
            a.mov_imm32(0, bail.pc);
            let j = a.pos();
            a.emit(0);
            a.patch_b(j, trampoline_exit);
        }
        if let Some(s) = skip {
            let after = a.pos();
            a.patch_b(s, after);
        }
    };

    for idx in 0..num_insns {
        // Periodically emit an inline cold-bail island so TBNZ (±8192 words) NEVER overflows!
        if let Some(first) = cold_bails.first() {
            let oldest_site = first.sites[0].0;
            if a.pos().saturating_sub(oldest_site) >= 2048 {
                flush_cold_bails(&mut a, &mut cold_bails, prev_fell_through);
            }
        }
        let pc = text_vaddr.wrapping_add((idx as u32) * 4);
        let pc8 = pc.wrapping_add(8);
        let next_pc = pc.wrapping_add(4);
        let off = idx * 4;
        let instr = u32::from_le_bytes([
            text_bytes[off],
            text_bytes[off + 1],
            text_bytes[off + 2],
            text_bytes[off + 3],
        ]);

        let entry_word = a.pos();
        let cond = instr >> 28;
        let mut handled = false;
        let mut is_vfp = false;
        let mut terminates_uncond = false;

        if cond != 0xF {
            // ── 1. B / BL (Direct static linking!) ───────────────────────────────────────────
            if (instr & 0x0E00_0000) == 0x0A00_0000 {
                let link = (instr & (1 << 24)) != 0;
                let offset = (((instr & 0x00FF_FFFF) as i32) << 8 >> 6) as u32;
                let target = pc8.wrapping_add(offset);
                let target_idx = if target >= text_vaddr && target < text_vaddr.wrapping_add(text_size) && (target & 3) == 0 {
                    Some(((target - text_vaddr) / 4) as usize)
                } else {
                    None
                };

                if cond == 0xE {
                    if link {
                        a.mov_imm32(GUEST_REG[14], next_pc);
                    }
                    a.add_w_imm(R_STEPS, R_STEPS, 1);
                    // Check step budget on backward branches and BL calls (preserving NZCV!)
                    if target <= pc || link {
                        a.mrs_nzcv(16);
                        a.cmp_w_reg(R_STEPS, R_MAX);
                        let b_ok = a.pos();
                        a.emit(0); // B.LO ok
                        a.msr_nzcv(16);
                        a.mov_imm32(0, target);
                        let j_ex = a.pos();
                        a.emit(0);
                        a.patch_b(j_ex, trampoline_exit);
                        let ok = a.pos();
                        a.patch_b_cond(b_ok, 0x3, ok);
                        a.msr_nzcv(16);
                    }
                    let br_site = a.pos();
                    a.emit(0);
                    direct_patches.push(DirectBranchPatch {
                        site: br_site,
                        target_pc: target,
                        target_idx,
                        cond: None,
                    });
                    handled = true;
                    terminates_uncond = true;
                } else {
                    // Conditional B.cond / BL.cond
                    let skip_br = a.pos();
                    a.emit(0); // B.!cond fallthrough
                    if link {
                        a.mov_imm32(GUEST_REG[14], next_pc);
                    }
                    a.add_w_imm(R_STEPS, R_STEPS, 1);
                    if target <= pc || link {
                        a.mrs_nzcv(16);
                        a.cmp_w_reg(R_STEPS, R_MAX);
                        let b_ok = a.pos();
                        a.emit(0);
                        a.msr_nzcv(16);
                        a.mov_imm32(0, target);
                        let j_ex = a.pos();
                        a.emit(0);
                        a.patch_b(j_ex, trampoline_exit);
                        let ok = a.pos();
                        a.patch_b_cond(b_ok, 0x3, ok);
                        a.msr_nzcv(16);
                    }
                    let br_site = a.pos();
                    a.emit(0);
                    direct_patches.push(DirectBranchPatch {
                        site: br_site,
                        target_pc: target,
                        target_idx,
                        cond: None,
                    });
                    let fall = a.pos();
                    a.patch_b_cond(skip_br, cond ^ 1, fall);
                    a.add_w_imm(R_STEPS, R_STEPS, 1);
                    handled = true;
                }
            }
            // ── 2. BX Rm / BLX Rm (Inline O(1) indirect dispatch!) ───────────────────────────
            else if (instr & 0x0FFF_FFD0) == 0x012F_FF10 {
                let link = ((instr >> 5) & 1) != 0;
                let rm = (instr & 0xF) as usize;
                if rm < 15 {
                    let skip_br = if cond != 0xE {
                        let p = a.pos();
                        a.emit(0);
                        Some(p)
                    } else {
                        None
                    };
                    a.mov_w(0, GUEST_REG[rm]);
                    if link {
                        a.mov_imm32(GUEST_REG[14], next_pc);
                    }
                    a.add_w_imm(R_STEPS, R_STEPS, 1);
                    let j = a.pos();
                    a.emit(0);
                    a.patch_b(j, trampoline_dispatch_bx);
                    indirect_dispatches += 1;
                    if let Some(sp) = skip_br {
                        let fall = a.pos();
                        a.patch_b_cond(sp, cond ^ 1, fall);
                        a.add_w_imm(R_STEPS, R_STEPS, 1);
                    } else {
                        terminates_uncond = true;
                    }
                    handled = true;
                }
            }
            // ── 3. Non-branch instructions (with optional cond wrapper) ──────────────────────
            else {
                let cond_skip_pos = if cond != 0xE {
                    let p = a.pos();
                    a.emit(0);
                    Some(p)
                } else {
                    None
                };
                let pre_emit = a.pos();
                let bails_before = cold_bails.len();

                // 3a. MRC p15, 0, Rd, c13, c0, 3 (Read TLS TPIDRURO — super hot!)
                if (instr & 0x0FFF_0FFF) == 0x0E1D_0F70 {
                    let rd = ((instr >> 12) & 0xF) as usize;
                    if rd < 15 {
                        a.ldr_w_uoff(GUEST_REG[rd], R_CPU, OFF_TPIDRURO);
                        handled = true;
                    }
                }
                // 3b. VMRS APSR_nzcv, FPSCR / VMRS Rt, FPSCR / VMSR FPSCR, Rt
                else if (instr & 0x0FFF_FFFF) == 0x0EF1_FA10 {
                    a.ldr_w_uoff(0, R_CPU, OFF_FPSCR);
                    a.movz_w(1, 0xF000, 1);
                    a.and_w(0, 0, 1);
                    a.msr_nzcv(0);
                    handled = true;
                    is_vfp = true;
                } else if (instr & 0x0FFF_0FFF) == 0x0EF1_0A10 {
                    let rt = ((instr >> 12) & 0xF) as usize;
                    if rt < 15 {
                        a.ldr_w_uoff(GUEST_REG[rt], R_CPU, OFF_FPSCR);
                        handled = true;
                        is_vfp = true;
                    }
                } else if (instr & 0x0FFF_0FFF) == 0x0EE1_0A10 {
                    let rt = ((instr >> 12) & 0xF) as usize;
                    if rt < 15 {
                        a.str_w_uoff(GUEST_REG[rt], R_CPU, OFF_FPSCR);
                        handled = true;
                        is_vfp = true;
                    }
                }
                // 3c. VFPv2 VMOV Sn <-> Rt
                else if (instr & 0x0FE0_0F7F) == 0x0E00_0A10 {
                    let to_arm = ((instr >> 20) & 1) != 0;
                    let vn = (instr >> 16) & 0xF;
                    let n_bit = (instr >> 7) & 1;
                    let s_idx = (vn << 1) | n_bit;
                    let rt = ((instr >> 12) & 0xF) as usize;
                    if rt < 15 {
                        if to_arm {
                            a.ldr_w_uoff(GUEST_REG[rt], R_CPU, OFF_S + s_idx * 4);
                        } else {
                            a.str_w_uoff(GUEST_REG[rt], R_CPU, OFF_S + s_idx * 4);
                        }
                        handled = true;
                        is_vfp = true;
                    }
                }
                // 3d. VFPv2 VMOV (two ARM regs <-> Dm or Sm, Sm+1)
                else if (instr & 0x0FE0_0ED0) == 0x0C40_0A10 {
                    let to_arm = ((instr >> 20) & 1) != 0;
                    let sz = ((instr >> 8) & 1) != 0;
                    let rt2 = ((instr >> 16) & 0xF) as usize;
                    let rt = ((instr >> 12) & 0xF) as usize;
                    let m_bit = (instr >> 5) & 1;
                    let vm = instr & 0xF;
                    let s0 = if sz {
                        ((m_bit << 4) | vm) * 2
                    } else {
                        (vm << 1) | m_bit
                    };
                    if rt < 15 && rt2 < 15 && s0 + 1 < 32 {
                        if to_arm {
                            a.ldr_w_uoff(GUEST_REG[rt], R_CPU, OFF_S + s0 * 4);
                            a.ldr_w_uoff(GUEST_REG[rt2], R_CPU, OFF_S + (s0 + 1) * 4);
                        } else {
                            a.str_w_uoff(GUEST_REG[rt], R_CPU, OFF_S + s0 * 4);
                            a.str_w_uoff(GUEST_REG[rt2], R_CPU, OFF_S + (s0 + 1) * 4);
                        }
                        handled = true;
                        is_vfp = true;
                    }
                }
                // 3e. VFPv2 VLDR / VSTR (single f32 & double f64)
                else if (instr & 0x0F30_0E00) == 0x0D10_0A00 {
                    let u = ((instr >> 23) & 1) != 0;
                    let d_bit = (instr >> 22) & 1;
                    let is_load = ((instr >> 20) & 1) != 0;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let vd = (instr >> 12) & 0xF;
                    let sz = ((instr >> 8) & 1) != 0;
                    let imm = (instr & 0xFF) << 2;
                    let valid = !sz || (((d_bit << 4) | vd) < 16);
                    if valid {
                        let base_w = emit_read_guest(&mut a, rn, pc8, 3);
                        if imm == 0 {
                            a.mov_w(0, base_w);
                        } else if u {
                            a.add_w_imm(0, base_w, imm);
                        } else {
                            a.sub_w_imm(0, base_w, imm);
                        }
                        emit_fastmem_check(&mut a, pc, if sz { 8 } else { 4 }, &mut cold_bails);
                        if sz {
                            let d_idx = (d_bit << 4) | vd;
                            if is_load {
                                a.ldr_d_uxtw(0, 2, 1);
                                a.str_d_uoff(0, R_CPU, OFF_S + d_idx * 8);
                            } else {
                                a.ldr_d_uoff(0, R_CPU, OFF_S + d_idx * 8);
                                a.str_d_uxtw(0, 2, 1);
                            }
                        } else {
                            let s_idx = (vd << 1) | d_bit;
                            if is_load {
                                a.ldr_s_uxtw(0, 2, 1);
                                a.str_s_uoff(0, R_CPU, OFF_S + s_idx * 4);
                            } else {
                                a.ldr_s_uoff(0, R_CPU, OFF_S + s_idx * 4);
                                a.str_s_uxtw(0, 2, 1);
                            }
                        }
                        handled = true;
                        is_vfp = true;
                    }
                }
                // 3f. VFPv2 VLDM / VSTM / VPUSH / VPOP
                else if (instr & 0x0E00_0E00) == 0x0C00_0A00 {
                    let p = ((instr >> 24) & 1) != 0;
                    let u = ((instr >> 23) & 1) != 0;
                    let d_bit = (instr >> 22) & 1;
                    let w = ((instr >> 21) & 1) != 0;
                    let is_load = ((instr >> 20) & 1) != 0;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let vd = (instr >> 12) & 0xF;
                    let sz = ((instr >> 8) & 1) != 0;
                    let imm8 = instr & 0xFF;
                    let is_ia = !p && u;
                    let is_db = p && !u && w;
                    let start_s = if sz {
                        ((d_bit << 4) | vd) * 2
                    } else {
                        (vd << 1) | d_bit
                    };
                    let word_count = if sz { imm8 & !1 } else { imm8 };
                    if (is_ia || is_db) && word_count > 0 && rn < 15 && start_s + word_count <= 32 {
                        let bytes = word_count * 4;
                        if is_ia {
                            a.mov_w(0, GUEST_REG[rn]);
                        } else {
                            a.sub_w_imm(0, GUEST_REG[rn], bytes);
                        }
                        emit_fastmem_check(&mut a, pc, bytes, &mut cold_bails);
                        for k in 0..word_count {
                            let soff = OFF_S + (start_s + k) * 4;
                            if is_load {
                                a.ldr_w_uxtw(4, 2, 1);
                                a.str_w_uoff(4, R_CPU, soff);
                            } else {
                                a.ldr_w_uoff(4, R_CPU, soff);
                                a.str_w_uxtw(4, 2, 1);
                            }
                            a.add_w_imm(1, 1, 4);
                        }
                        if w {
                            if u {
                                a.add_w_imm(GUEST_REG[rn], GUEST_REG[rn], bytes);
                            } else {
                                a.sub_w_imm(GUEST_REG[rn], GUEST_REG[rn], bytes);
                            }
                        }
                        handled = true;
                        is_vfp = true;
                    }
                }
                // 3g. VFPv2 Data Processing (VADD/VSUB/VMUL/VNMUL/VMLA/VMLS/VDIV/VSQRT/VABS/VNEG/VCMP/VCVT)
                else if (instr & 0x0F00_0E10) == 0x0E00_0A00 {
                    let sz = ((instr >> 8) & 1) != 0;
                    let ty = if sz { 1u32 } else { 0u32 };
                    let d_bit = (instr >> 22) & 1;
                    let vd = (instr >> 12) & 0xF;
                    let n_bit = (instr >> 7) & 1;
                    let vn = (instr >> 16) & 0xF;
                    let m_bit = (instr >> 5) & 1;
                    let vm = instr & 0xF;
                    let opc1 = (instr >> 20) & 0xB;
                    let opc3 = (instr >> 6) & 3;
                    let reg_ok = |b: u32, r: u32| !sz || (((b << 4) | r) < 16);
                    let off_of = |b: u32, r: u32| -> u32 {
                        if sz {
                            OFF_S + (((b << 4) | r) * 8)
                        } else {
                            OFF_S + (((r << 1) | b) * 4)
                        }
                    };
                    let load_fp = |a: &mut A64Asm, fpreg: u32, off: u32| {
                        if sz { a.ldr_d_uoff(fpreg, R_CPU, off); } else { a.ldr_s_uoff(fpreg, R_CPU, off); }
                    };
                    let store_fp = |a: &mut A64Asm, fpreg: u32, off: u32| {
                        if sz { a.str_d_uoff(fpreg, R_CPU, off); } else { a.str_s_uoff(fpreg, R_CPU, off); }
                    };

                    if matches!(opc1, 0x0 | 0x1 | 0x2 | 0x3 | 0x8) && reg_ok(d_bit, vd) && reg_ok(n_bit, vn) && reg_ok(m_bit, vm) {
                        let od = off_of(d_bit, vd);
                        let on = off_of(n_bit, vn);
                        let om = off_of(m_bit, vm);
                        match (opc1, opc3 & 1) {
                            (0x0, 0) => {
                                // VMLA: d = d + (n * m)
                                load_fp(&mut a, 0, od);
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fmul(ty, 1, 1, 2);
                                a.fadd(ty, 0, 0, 1);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x0, 1) => {
                                // VMLS: d = d - (n * m)
                                load_fp(&mut a, 0, od);
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fmul(ty, 1, 1, 2);
                                a.fsub(ty, 0, 0, 1);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x1, 0) => {
                                // VNMLS: d = -d + (n * m)
                                load_fp(&mut a, 0, od);
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fmul(ty, 1, 1, 2);
                                a.fsub(ty, 0, 1, 0);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x1, 1) => {
                                // VNMLA: d = -(d + n * m)
                                load_fp(&mut a, 0, od);
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fmul(ty, 1, 1, 2);
                                a.fadd(ty, 0, 0, 1);
                                a.fneg(ty, 0, 0);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x2, 0) => {
                                // VMUL
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fmul(ty, 0, 1, 2);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x2, 1) => {
                                // VNMUL
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fmul(ty, 0, 1, 2);
                                a.fneg(ty, 0, 0);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x3, 0) => {
                                // VADD
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fadd(ty, 0, 1, 2);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x3, 1) => {
                                // VSUB
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fsub(ty, 0, 1, 2);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            (0x8, 0) => {
                                // VDIV
                                load_fp(&mut a, 1, on);
                                load_fp(&mut a, 2, om);
                                a.fdiv(ty, 0, 1, 2);
                                store_fp(&mut a, 0, od);
                                handled = true;
                            }
                            _ => {}
                        }
                        if handled {
                            is_vfp = true;
                        }
                    } else if opc1 == 0xB && (opc3 & 1) == 1 {
                        // Unary / VCMP / VCVT (`opc2` = `vn`)
                        match (vn, opc3) {
                            (0, 1) if reg_ok(d_bit, vd) && reg_ok(m_bit, vm) => {
                                // VMOV reg
                                load_fp(&mut a, 0, off_of(m_bit, vm));
                                store_fp(&mut a, 0, off_of(d_bit, vd));
                                handled = true;
                            }
                            (0, 3) if reg_ok(d_bit, vd) && reg_ok(m_bit, vm) => {
                                // VABS
                                load_fp(&mut a, 0, off_of(m_bit, vm));
                                a.fabs(ty, 0, 0);
                                store_fp(&mut a, 0, off_of(d_bit, vd));
                                handled = true;
                            }
                            (1, 1) if reg_ok(d_bit, vd) && reg_ok(m_bit, vm) => {
                                // VNEG
                                load_fp(&mut a, 0, off_of(m_bit, vm));
                                a.fneg(ty, 0, 0);
                                store_fp(&mut a, 0, off_of(d_bit, vd));
                                handled = true;
                            }
                            (1, 3) if reg_ok(d_bit, vd) && reg_ok(m_bit, vm) => {
                                // VSQRT
                                load_fp(&mut a, 0, off_of(m_bit, vm));
                                a.fsqrt(ty, 0, 0);
                                store_fp(&mut a, 0, off_of(d_bit, vd));
                                handled = true;
                            }
                            (4, 1 | 3) if reg_ok(d_bit, vd) && reg_ok(m_bit, vm) => {
                                // VCMP / VCMPE reg (preserve integer NZCV!)
                                a.mrs_nzcv(5);
                                load_fp(&mut a, 0, off_of(d_bit, vd));
                                load_fp(&mut a, 1, off_of(m_bit, vm));
                                a.fcmp_reg(ty, 0, 1);
                                a.mrs_nzcv(1);
                                a.ldr_w_uoff(2, R_CPU, OFF_FPSCR);
                                a.movz_w(3, 0xF000, 1);
                                a.bic_w(2, 2, 3);
                                a.orr_w(2, 2, 1);
                                a.str_w_uoff(2, R_CPU, OFF_FPSCR);
                                a.msr_nzcv(5);
                                handled = true;
                            }
                            (5, 1 | 3) if reg_ok(d_bit, vd) => {
                                // VCMP / VCMPE #0.0 (preserve integer NZCV!)
                                a.mrs_nzcv(5);
                                load_fp(&mut a, 0, off_of(d_bit, vd));
                                a.fcmp_zero(ty, 0);
                                a.mrs_nzcv(1);
                                a.ldr_w_uoff(2, R_CPU, OFF_FPSCR);
                                a.movz_w(3, 0xF000, 1);
                                a.bic_w(2, 2, 3);
                                a.orr_w(2, 2, 1);
                                a.str_w_uoff(2, R_CPU, OFF_FPSCR);
                                a.msr_nzcv(5);
                                handled = true;
                            }
                            (7, 3) => {
                                // VCVT f64 <-> f32 (`sz=0`: f32->f64, `sz=1`: f64->f32)
                                if !sz {
                                    let dd = (d_bit << 4) | vd;
                                    let sm = (vm << 1) | m_bit;
                                    if dd < 16 {
                                        a.ldr_s_uoff(0, R_CPU, OFF_S + sm * 4);
                                        a.fcvt_d_from_s(0, 0);
                                        a.str_d_uoff(0, R_CPU, OFF_S + dd * 8);
                                        handled = true;
                                    }
                                } else {
                                    let sd = (vd << 1) | d_bit;
                                    let dm = (m_bit << 4) | vm;
                                    if dm < 16 {
                                        a.ldr_d_uoff(0, R_CPU, OFF_S + dm * 8);
                                        a.fcvt_s_from_d(0, 0);
                                        a.str_s_uoff(0, R_CPU, OFF_S + sd * 4);
                                        handled = true;
                                    }
                                }
                            }
                            (8, 1 | 3) if reg_ok(d_bit, vd) => {
                                // VCVT.{F32,F64}.{U32,S32} (source is ALWAYS single reg Sm!)
                                let sm = (vm << 1) | m_bit;
                                a.ldr_w_uoff(0, R_CPU, OFF_S + sm * 4);
                                if opc3 == 3 {
                                    a.scvtf_w(ty, 0, 0);
                                } else {
                                    a.ucvtf_w(ty, 0, 0);
                                }
                                store_fp(&mut a, 0, off_of(d_bit, vd));
                                handled = true;
                            }
                            (12, 3) if reg_ok(m_bit, vm) => {
                                // VCVT.U32.{F32,F64} round toward zero (dest is ALWAYS single reg Sd!)
                                let sd = (vd << 1) | d_bit;
                                load_fp(&mut a, 0, off_of(m_bit, vm));
                                a.fcvtzu_w(ty, 0, 0);
                                a.str_w_uoff(0, R_CPU, OFF_S + sd * 4);
                                handled = true;
                            }
                            (13, 3) if reg_ok(m_bit, vm) => {
                                // VCVT.S32.{F32,F64} round toward zero (dest is ALWAYS single reg Sd!)
                                let sd = (vd << 1) | d_bit;
                                load_fp(&mut a, 0, off_of(m_bit, vm));
                                a.fcvtzs_w(ty, 0, 0);
                                a.str_w_uoff(0, R_CPU, OFF_S + sd * 4);
                                handled = true;
                            }
                            _ => {}
                        }
                        if handled {
                            is_vfp = true;
                        }
                    }
                }
                // 3h. CLZ Rd, Rm
                else if (instr & 0x0FFF_0FF0) == 0x016F_0F10 {
                    let rd = ((instr >> 12) & 0xF) as usize;
                    let rm = (instr & 0xF) as usize;
                    if rd < 15 && rm < 15 {
                        a.clz_w(GUEST_REG[rd], GUEST_REG[rm]);
                        handled = true;
                    }
                }
                // 3i. MUL / MLA (S=0)
                else if (instr & 0x0FC0_00F0) == 0x0000_0090 {
                    let acc = ((instr >> 21) & 1) != 0;
                    let set_flags = ((instr >> 20) & 1) != 0;
                    let rd = ((instr >> 16) & 0xF) as usize;
                    let rn = ((instr >> 12) & 0xF) as usize;
                    let rs = ((instr >> 8) & 0xF) as usize;
                    let rm = (instr & 0xF) as usize;
                    if !set_flags && rd < 15 && rn < 15 && rs < 15 && rm < 15 {
                        let ra = if acc { GUEST_REG[rn] } else { WZR };
                        a.madd_w(GUEST_REG[rd], GUEST_REG[rm], GUEST_REG[rs], ra);
                        handled = true;
                    }
                }
                // 3j. UMULL / SMULL (S=0, non-accumulate)
                else if (instr & 0x0F80_00F0) == 0x0080_0090 {
                    let signed = ((instr >> 22) & 1) != 0;
                    let acc = ((instr >> 21) & 1) != 0;
                    let set_flags = ((instr >> 20) & 1) != 0;
                    let rd_hi = ((instr >> 16) & 0xF) as usize;
                    let rd_lo = ((instr >> 12) & 0xF) as usize;
                    let rs = ((instr >> 8) & 0xF) as usize;
                    let rm = (instr & 0xF) as usize;
                    if !acc && !set_flags && rd_hi < 15 && rd_lo < 15 && rs < 15 && rm < 15 && rd_hi != rd_lo {
                        if signed {
                            a.smull_x(0, GUEST_REG[rm], GUEST_REG[rs]);
                        } else {
                            a.umull_x(0, GUEST_REG[rm], GUEST_REG[rs]);
                        }
                        a.mov_w(GUEST_REG[rd_lo], 0);
                        a.lsr_x_32(0, 0);
                        a.mov_w(GUEST_REG[rd_hi], 0);
                        handled = true;
                    }
                }
                // 3k. ARMv6 Extend & Byte-Reverse (`UXTB`, `UXTH`, `SXTB`, `SXTH`, `REV`, `REV16`)
                else if (instr & 0x0F80_00F0) == 0x0680_0070
                    || (instr & 0x0FBF_0FF0) == 0x06BF_0F30
                    || (instr & 0x0FBF_0FF0) == 0x06BF_0FB0
                {
                    let rd = ((instr >> 12) & 0xF) as usize;
                    let rm = (instr & 0xF) as usize;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let rot = (instr >> 10) & 3;
                    if rd < 15 && rm < 15 {
                        if (instr & 0x0FFF_0FF0) == 0x06BF_0F30 {
                            a.rev_w(GUEST_REG[rd], GUEST_REG[rm]);
                            handled = true;
                        } else if (instr & 0x0FFF_0FF0) == 0x06BF_0FB0 {
                            a.rev16_w(GUEST_REG[rd], GUEST_REG[rm]);
                            handled = true;
                        } else if rn == 0xF && rot == 0 && (instr & 0x0F80_00F0) == 0x0680_0070 {
                            match (instr >> 20) & 7 {
                                0x6 => { a.uxtb_w(GUEST_REG[rd], GUEST_REG[rm]); handled = true; }
                                0x7 => { a.uxth_w(GUEST_REG[rd], GUEST_REG[rm]); handled = true; }
                                0x2 => { a.sxtb_w(GUEST_REG[rd], GUEST_REG[rm]); handled = true; }
                                0x3 => { a.sxth_w(GUEST_REG[rd], GUEST_REG[rm]); handled = true; }
                                _ => {}
                            }
                        }
                    }
                }
                // 3l. Halfword / Signed Byte Data Transfer (Immediate & Register offset)
                else if (instr & 0x0E00_0090) == 0x0000_0090 && ((instr >> 5) & 3) != 0 {
                    let p = ((instr >> 24) & 1) != 0;
                    let u = ((instr >> 23) & 1) != 0;
                    let is_imm = ((instr >> 22) & 1) != 0;
                    let w = ((instr >> 21) & 1) != 0;
                    let l = ((instr >> 20) & 1) != 0;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let rd = ((instr >> 12) & 0xF) as usize;
                    let sh = (instr >> 5) & 3;
                    let valid_op = (l && (sh == 1 || sh == 2 || sh == 3)) || (!l && sh == 1);
                    let rm = (instr & 0xF) as usize;
                    let ok_rm = is_imm || (rm < 15 && ((instr >> 8) & 0xF) == 0);
                    if valid_op && ok_rm && (p || !w) && (!(w || !p) || rn < 15) && rd < 15 {
                        let base_w = emit_read_guest(&mut a, rn, pc8, 3);
                        if p {
                            if is_imm {
                                let imm8 = ((instr >> 4) & 0xF0) | (instr & 0xF);
                                if imm8 == 0 {
                                    a.mov_w(0, base_w);
                                } else if u {
                                    a.add_w_imm(0, base_w, imm8);
                                } else {
                                    a.sub_w_imm(0, base_w, imm8);
                                }
                            } else if u {
                                a.add_w(0, base_w, GUEST_REG[rm]);
                            } else {
                                a.sub_w(0, base_w, GUEST_REG[rm]);
                            }
                        } else {
                            a.mov_w(0, base_w);
                        }
                        emit_fastmem_check(&mut a, pc, if sh == 2 { 1 } else { 2 }, &mut cold_bails);
                        match (l, sh) {
                            (true, 1) => a.ldrh_w_uxtw(GUEST_REG[rd], 2, 1),
                            (true, 2) => a.ldrsb_w_uxtw(GUEST_REG[rd], 2, 1),
                            (true, 3) => a.ldrsh_w_uxtw(GUEST_REG[rd], 2, 1),
                            (false, 1) => a.strh_w_uxtw(GUEST_REG[rd], 2, 1),
                            _ => unreachable!(),
                        }
                        if !p && rn < 15 && (!l || rn != rd) {
                            if is_imm {
                                let imm8 = ((instr >> 4) & 0xF0) | (instr & 0xF);
                                if imm8 != 0 {
                                    if u {
                                        a.add_w_imm(GUEST_REG[rn], GUEST_REG[rn], imm8);
                                    } else {
                                        a.sub_w_imm(GUEST_REG[rn], GUEST_REG[rn], imm8);
                                    }
                                }
                            } else if u {
                                a.add_w(GUEST_REG[rn], GUEST_REG[rn], GUEST_REG[rm]);
                            } else {
                                a.sub_w(GUEST_REG[rn], GUEST_REG[rn], GUEST_REG[rm]);
                            }
                        } else if p && w && rn < 15 && (!l || rn != rd) {
                            a.mov_w(GUEST_REG[rn], 0);
                        }
                        handled = true;
                    }
                }
                // 3m. Data Processing (Immediate OR Register shifted by immediate)
                else if (instr & 0x0C00_0000) == 0x0000_0000 {
                    let is_imm = ((instr >> 25) & 1) != 0;
                    let opcode = (instr >> 21) & 0xF;
                    let set_flags = ((instr >> 20) & 1) != 0;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let rd = ((instr >> 12) & 0xF) as usize;
                    let is_test = matches!(opcode, 0x8..=0xB);
                    let is_reg_shift_by_imm = !is_imm && ((instr >> 4) & 1) == 0;
                    // Special fast path for `MOV pc, Rm` (opcode=13, S=0, rd=15, !is_imm, shift=0)
                    if opcode == 13 && !set_flags && rd == 15 && !is_imm && ((instr >> 4) & 0xFF) == 0 {
                        let rm = (instr & 0xF) as usize;
                        if rm < 15 {
                            a.mov_w(0, GUEST_REG[rm]);
                            a.movz_w(4, 3, 0);
                            a.bic_w(0, 0, 4);
                            a.add_w_imm(R_STEPS, R_STEPS, 1);
                            let j = a.pos();
                            a.emit(0);
                            a.patch_b(j, trampoline_dispatch_arm);
                            indirect_dispatches += 1;
                            if cond == 0xE {
                                terminates_uncond = true;
                            }
                            handled = true;
                        }
                    } else if (is_test || rd < 15)
                        && (!is_test || set_flags)
                        && opcode != 7
                        && (is_imm || is_reg_shift_by_imm)
                    {
                        let mut op2_ok = true;
                        let mut carry_reg: Option<u32> = None;

                        if is_imm {
                            let imm8 = instr & 0xFF;
                            let rot = ((instr >> 8) & 0xF) * 2;
                            let val = imm8.rotate_right(rot);
                            a.mov_imm32(1, val);
                            if set_flags && rot != 0 && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                a.movz_w(4, val >> 31, 0);
                                carry_reg = Some(4);
                            }
                        } else {
                            let rm = (instr & 0xF) as usize;
                            let shift_type = (instr >> 5) & 3;
                            let shift_imm = (instr >> 7) & 0x1F;
                            let rm_w = emit_read_guest(&mut a, rm, pc8, 2);
                            match shift_type {
                                0 => {
                                    if shift_imm == 0 {
                                        a.mov_w(1, rm_w);
                                    } else {
                                        if set_flags && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                            a.lsr_w_imm(4, rm_w, 32 - shift_imm);
                                            carry_reg = Some(4);
                                        }
                                        a.lsl_w_imm(1, rm_w, shift_imm);
                                    }
                                }
                                1 => {
                                    if shift_imm == 0 {
                                        if set_flags && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                            a.lsr_w_imm(4, rm_w, 31);
                                            carry_reg = Some(4);
                                        }
                                        a.movz_w(1, 0, 0);
                                    } else {
                                        if set_flags && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                            a.lsr_w_imm(4, rm_w, shift_imm - 1);
                                            carry_reg = Some(4);
                                        }
                                        a.lsr_w_imm(1, rm_w, shift_imm);
                                    }
                                }
                                2 => {
                                    if shift_imm == 0 {
                                        if set_flags && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                            a.lsr_w_imm(4, rm_w, 31);
                                            carry_reg = Some(4);
                                        }
                                        a.asr_w_imm(1, rm_w, 31);
                                    } else {
                                        if set_flags && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                            a.lsr_w_imm(4, rm_w, shift_imm - 1);
                                            carry_reg = Some(4);
                                        }
                                        a.asr_w_imm(1, rm_w, shift_imm);
                                    }
                                }
                                _ => {
                                    if shift_imm == 0 {
                                        op2_ok = false; // RRX -> fallback
                                    } else {
                                        if set_flags && matches!(opcode, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15) {
                                            a.lsr_w_imm(4, rm_w, shift_imm - 1);
                                            carry_reg = Some(4);
                                        }
                                        a.ror_w_imm(1, rm_w, shift_imm);
                                    }
                                }
                            }
                        }

                        if op2_ok {
                            let rn_w = if matches!(opcode, 13 | 15) {
                                0
                            } else {
                                emit_read_guest(&mut a, rn, pc8, 0)
                            };
                            let dst_w = if is_test { 0 } else { GUEST_REG[rd] };
                            match opcode {
                                0 => { a.and_w(dst_w, rn_w, 1); if set_flags { emit_logical_flags(&mut a, dst_w, carry_reg); } }
                                1 => { a.eor_w(dst_w, rn_w, 1); if set_flags { emit_logical_flags(&mut a, dst_w, carry_reg); } }
                                2 => { if set_flags { a.subs_w(dst_w, rn_w, 1); } else { a.sub_w(dst_w, rn_w, 1); } }
                                3 => { if set_flags { a.subs_w(dst_w, 1, rn_w); } else { a.sub_w(dst_w, 1, rn_w); } }
                                4 => { if set_flags { a.adds_w(dst_w, rn_w, 1); } else { a.add_w(dst_w, rn_w, 1); } }
                                5 => { if set_flags { a.adcs_w(dst_w, rn_w, 1); } else { a.adc_w(dst_w, rn_w, 1); } }
                                6 => { if set_flags { a.sbcs_w(dst_w, rn_w, 1); } else { a.sbc_w(dst_w, rn_w, 1); } }
                                8 => { a.and_w(0, rn_w, 1); emit_logical_flags(&mut a, 0, carry_reg); }
                                9 => { a.eor_w(0, rn_w, 1); emit_logical_flags(&mut a, 0, carry_reg); }
                                10 => { a.subs_w(WZR, rn_w, 1); }
                                11 => { a.adds_w(WZR, rn_w, 1); }
                                12 => { a.orr_w(dst_w, rn_w, 1); if set_flags { emit_logical_flags(&mut a, dst_w, carry_reg); } }
                                13 => { a.mov_w(dst_w, 1); if set_flags { emit_logical_flags(&mut a, dst_w, carry_reg); } }
                                14 => { a.bic_w(dst_w, rn_w, 1); if set_flags { emit_logical_flags(&mut a, dst_w, carry_reg); } }
                                15 => { a.orn_w(dst_w, WZR, 1); if set_flags { emit_logical_flags(&mut a, dst_w, carry_reg); } }
                                _ => unreachable!(),
                            }
                            handled = true;
                        }
                    }
                }
                // 3n. Single Data Transfer: LDR/STR/LDRB/STRB (Immediate AND Register-shifted offset, including LDR pc!)
                else if (instr & 0x0C00_0000) == 0x0400_0000 {
                    let is_reg = ((instr >> 25) & 1) != 0;
                    let reg_ok = !is_reg || ((instr >> 4) & 1) == 0;
                    let p = ((instr >> 24) & 1) != 0;
                    let u = ((instr >> 23) & 1) != 0;
                    let b = ((instr >> 22) & 1) != 0;
                    let w = ((instr >> 21) & 1) != 0;
                    let l = ((instr >> 20) & 1) != 0;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let rd = ((instr >> 12) & 0xF) as usize;
                    let is_ldr_pc = l && !b && rd == 15;
                    let rm = (instr & 0xF) as usize;
                    let shift_type = (instr >> 5) & 3;
                    let shift_imm = (instr >> 7) & 0x1F;
                    let rrx = is_reg && shift_type == 3 && shift_imm == 0;
                    if reg_ok
                        && !rrx
                        && (!is_reg || rm < 15)
                        && (rd < 15 || is_ldr_pc)
                        && (p || !w)
                        && (!(w || !p) || rn < 15)
                    {
                        let base_w = emit_read_guest(&mut a, rn, pc8, 3);
                        let imm12 = instr & 0xFFF;
                        if is_reg {
                            let rm_w = GUEST_REG[rm];
                            match shift_type {
                                0 => a.lsl_w_imm(4, rm_w, shift_imm),
                                1 => {
                                    if shift_imm == 0 { a.movz_w(4, 0, 0); } else { a.lsr_w_imm(4, rm_w, shift_imm); }
                                }
                                2 => {
                                    if shift_imm == 0 { a.asr_w_imm(4, rm_w, 31); } else { a.asr_w_imm(4, rm_w, shift_imm); }
                                }
                                _ => a.ror_w_imm(4, rm_w, shift_imm),
                            }
                        }
                        if p {
                            if is_reg {
                                if u { a.add_w(0, base_w, 4); } else { a.sub_w(0, base_w, 4); }
                            } else if imm12 == 0 {
                                a.mov_w(0, base_w);
                            } else if u {
                                a.add_w_imm(0, base_w, imm12);
                            } else {
                                a.sub_w_imm(0, base_w, imm12);
                            }
                        } else {
                            a.mov_w(0, base_w);
                        }

                        emit_fastmem_check(&mut a, pc, if b { 1 } else { 4 }, &mut cold_bails);

                        if is_ldr_pc {
                            a.ldr_w_uxtw(5, 2, 1);
                            if !p && rn < 15 {
                                if is_reg {
                                    if u { a.add_w(GUEST_REG[rn], GUEST_REG[rn], 4); } else { a.sub_w(GUEST_REG[rn], GUEST_REG[rn], 4); }
                                } else if imm12 != 0 {
                                    if u { a.add_w_imm(GUEST_REG[rn], GUEST_REG[rn], imm12); } else { a.sub_w_imm(GUEST_REG[rn], GUEST_REG[rn], imm12); }
                                }
                            } else if p && w && rn < 15 {
                                a.mov_w(GUEST_REG[rn], 0);
                            }
                            a.mov_w(0, 5);
                            a.add_w_imm(R_STEPS, R_STEPS, 1);
                            let j = a.pos();
                            a.emit(0);
                            a.patch_b(j, trampoline_dispatch_bx);
                            indirect_dispatches += 1;
                            if cond == 0xE {
                                terminates_uncond = true;
                            }
                        } else {
                            match (l, b) {
                                (true, false) => a.ldr_w_uxtw(GUEST_REG[rd], 2, 1),
                                (true, true) => a.ldrb_w_uxtw(GUEST_REG[rd], 2, 1),
                                (false, false) => a.str_w_uxtw(GUEST_REG[rd], 2, 1),
                                (false, true) => a.strb_w_uxtw(GUEST_REG[rd], 2, 1),
                            }
                            if !p && rn < 15 && (!l || rn != rd) {
                                if is_reg {
                                    if u { a.add_w(GUEST_REG[rn], GUEST_REG[rn], 4); } else { a.sub_w(GUEST_REG[rn], GUEST_REG[rn], 4); }
                                } else if imm12 != 0 {
                                    if u { a.add_w_imm(GUEST_REG[rn], GUEST_REG[rn], imm12); } else { a.sub_w_imm(GUEST_REG[rn], GUEST_REG[rn], imm12); }
                                }
                            } else if p && w && rn < 15 && (!l || rn != rd) {
                                a.mov_w(GUEST_REG[rn], 0);
                            }
                        }
                        handled = true;
                    }
                }
                // 3o. Block Data Transfer (`LDMIA` / `STMDB` / `POP {..., pc}` — inline dispatch!)
                else if (instr & 0x0E40_0000) == 0x0800_0000 {
                    let p = ((instr >> 24) & 1) != 0;
                    let u = ((instr >> 23) & 1) != 0;
                    let w = ((instr >> 21) & 1) != 0;
                    let l = ((instr >> 20) & 1) != 0;
                    let rn = ((instr >> 16) & 0xF) as usize;
                    let list = instr & 0xFFFF;
                    let count = list.count_ones();
                    let has_pc = (list & (1 << 15)) != 0;
                    let rn_in_list = (list & (1 << rn)) != 0;
                    if count > 0 && rn < 15 && (!has_pc || l) && !(w && rn_in_list) {
                        let bytes = count * 4;
                        match (u, p) {
                            (true, false) => a.mov_w(0, GUEST_REG[rn]),
                            (true, true) => a.add_w_imm(0, GUEST_REG[rn], 4),
                            (false, true) => a.sub_w_imm(0, GUEST_REG[rn], bytes),
                            (false, false) => a.sub_w_imm(0, GUEST_REG[rn], bytes - 4),
                        }
                        emit_fastmem_check(&mut a, pc, bytes, &mut cold_bails);
                        for reg in 0..15usize {
                            if (list & (1 << reg)) != 0 {
                                if l {
                                    a.ldr_w_uxtw(GUEST_REG[reg], 2, 1);
                                } else {
                                    a.str_w_uxtw(GUEST_REG[reg], 2, 1);
                                }
                                a.add_w_imm(1, 1, 4);
                            }
                        }
                        if has_pc {
                            a.ldr_w_uxtw(3, 2, 1);
                        }
                        if w {
                            if u {
                                a.add_w_imm(GUEST_REG[rn], GUEST_REG[rn], bytes);
                            } else {
                                a.sub_w_imm(GUEST_REG[rn], GUEST_REG[rn], bytes);
                            }
                        }
                        if has_pc {
                            a.mov_w(0, 3);
                            a.add_w_imm(R_STEPS, R_STEPS, 1);
                            let j = a.pos();
                            a.emit(0);
                            a.patch_b(j, trampoline_dispatch_bx);
                            indirect_dispatches += 1;
                            if cond == 0xE {
                                terminates_uncond = true;
                            }
                        }
                        handled = true;
                    }
                }

                if handled {
                    if let Some(skip_pos) = cond_skip_pos {
                        let after = a.pos();
                        a.patch_b_cond(skip_pos, cond ^ 1, after);
                    }
                    if !terminates_uncond {
                        a.add_w_imm(R_STEPS, R_STEPS, 1);
                    }
                } else {
                    a.code.truncate(cond_skip_pos.unwrap_or(pre_emit));
                    cold_bails.truncate(bails_before);
                }
            }
        }

        if handled {
            jump_table[idx] = (entry_word * 4) as u32;
            lifted_arm_insns += 1;
            if is_vfp {
                lifted_vfp_insns += 1;
            }
            prev_fell_through = !terminates_uncond;
        } else {
            // If previous translated instruction falls straight into this unsupported instruction,
            // emit a clean exit stub at `entry_word` so execution returns to `step_rare`!
            if prev_fell_through {
                a.mov_imm32(0, pc);
                let j = a.pos();
                a.emit(0);
                a.patch_b(j, trampoline_exit);
            }
            fallback_insns += 1;
            prev_fell_through = false;
        }
    }

    // End-of-`.text` safety fallthrough + flush remaining cold bails
    if prev_fell_through {
        a.mov_imm32(0, text_vaddr.wrapping_add(text_size));
        let j = a.pos();
        a.emit(0);
        a.patch_b(j, trampoline_exit);
    }
    flush_cold_bails(&mut a, &mut cold_bails, false);

    // ── Pass 2: Static Linker (Direct B/BL/Bcc Resolution) ───────────────────────────────────
    let mut direct_branches_linked = 0u32;
    for patch in direct_patches {
        let linked_target = patch
            .target_idx
            .and_then(|ti| jump_table.get(ti).copied())
            .filter(|&off| off != 0)
            .map(|off| (off / 4) as usize);

        if let Some(target_word) = linked_target {
            let rel = (target_word as isize) - (patch.site as isize);
            if (-0x01FF_FFFF..0x01FF_FFFF).contains(&rel) && patch.cond.is_none() {
                a.patch_b(patch.site, target_word);
                direct_branches_linked += 1;
                continue;
            }
        }
        // Target is outside `.text`, unlifted (e.g. SVC stub), or out of range -> cold exit stub
        let stub = a.pos();
        a.patch_b(patch.site, stub);
        a.mov_imm32(0, patch.target_pc);
        let j = a.pos();
        a.emit(0);
        a.patch_b(j, trampoline_exit);
    }

    // Serialize AArch64 words as little-endian bytes
    let mut code_a64 = Vec::with_capacity(a.code.len() * 4);
    for w in &a.code {
        code_a64.extend_from_slice(&w.to_le_bytes());
    }

    let total_arm_insns = num_insns as u32;
    let coverage_pct = if total_arm_insns > 0 {
        (lifted_arm_insns as f32) * 100.0 / (total_arm_insns as f32)
    } else {
        0.0
    };

    let stats = AotStats {
        text_vaddr,
        text_bytes: text_size,
        total_arm_insns,
        lifted_arm_insns,
        lifted_vfp_insns,
        fallback_insns,
        direct_branches_linked,
        indirect_dispatches,
        a64_bytes: code_a64.len(),
        jump_table_entries: jump_table.len(),
        coverage_pct,
    };

    AotArtifact {
        code_a64,
        jump_table,
        stats,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aot_recompiles_arm_loop_and_vfp_math() {
        // Small ARM32 + VFPv2 function:
        //   0x100000: ADD r0, r0, r1         (0xE0800001)
        //   0x100004: SUBS r1, r1, #1        (0xE2511001)
        //   0x100008: BNE 0x100000           (0x1AFFFFFC)
        //   0x10000C: VMOV s0, r0            (0xEE000A10)
        //   0x100010: VCVT.F32.S32 s0, s0    (0xEEB80AC0)
        //   0x100014: VADD.F32 s2, s0, s0    (0xEE301A00)
        //   0x100018: VCMP.F32 s2, #0.0      (0xEEB51A40)
        //   0x10001C: VMRS APSR_nzcv, FPSCR  (0xEEF1FA10)
        //   0x100020: BX lr                  (0xE12FFF1E)
        let insns: [u32; 9] = [
            0xE080_0001,
            0xE251_1001,
            0x1AFF_FFFC,
            0xEE00_0A10,
            0xEEB8_0AC0,
            0xEE30_1A00,
            0xEEB5_1A40,
            0xEEF1_FA10,
            0xE12F_FF1E,
        ];
        let mut text = Vec::new();
        for w in insns {
            text.extend_from_slice(&w.to_le_bytes());
        }
        let art = compile_text_aot(&text, 0x0010_0000);
        assert_eq!(art.stats.total_arm_insns, 9);
        assert_eq!(art.stats.lifted_arm_insns, 9);
        assert_eq!(art.stats.lifted_vfp_insns, 5);
        assert_eq!(art.stats.fallback_insns, 0);
        assert_eq!(art.stats.direct_branches_linked, 1);
        assert_eq!(art.stats.indirect_dispatches, 1);
        assert!(art.jump_table.iter().all(|&off| off > 0));
    }
}
