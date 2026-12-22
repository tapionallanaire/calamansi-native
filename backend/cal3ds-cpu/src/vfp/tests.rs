// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-vfp-softfloat`: tests.

use super::*;
use crate::ref_decode::decode_arm;
use cal3ds_api::{PAddr, regions::*};
use cal3ds_mem::{GuestMemory, PageTable};

/// FNV-1a, a word at a time.
fn digest(hash: u64, word: u32) -> u64 {
    (hash ^ u64::from(word)).wrapping_mul(0x100_0000_01B3)
}
const DIGEST: u64 = 0xCBF2_9CE4_8422_2325;

/// SplitMix64.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ z >> 31
    }
    /// A word that is interesting as a single, as the high word of a double, or as an integer: limits, and exponents for
    /// which sums cancel and products are near the largest or the smallest number.
    fn word(&mut self) -> u32 {
        #[rustfmt::skip]
        const SPECIAL: [u32; 32] = [
            0, 1, 0x007F_FFFF, 0x7FFF_FFFF, 0x0080_0000, 0x0080_0001, 0x3F80_0000, 0x3F00_0000,
            0x3F7F_FFFF, 0x7F7F_FFFF, 0x7F80_0000, 0x7F80_0001, 0x7FC0_0000, 0x7FC1_2345, 0x7FF0_0000, 0x7FF8_0000,
            0x7FF8_0001, 0x7FF0_0001, 0x7FEF_FFFF, 0x000F_FFFF, 0x0010_0000, 0x3FF0_0000, 0x3FE0_0000, 0x4F00_0000,
            0x41E0_0000, 0x41DF_FFFF, 0x4F80_0000, 0x41F0_0000, 0xFFFF_FFFF, 0x36A0_0000, 0x47EF_FFFF, 0x47F0_0000,
        ];
        let random = self.next();
        let (x, kind) = (random as u32, (random >> 32) as u32);
        match kind % 12 {
            0 | 1 => SPECIAL[(kind >> 8 & 31) as usize] ^ x & 0x8000_0000,
            2 => x & 0x807F_FFFF,
            3 => x & 0x803F_FFFF | 0x3F80_0000,
            4 => x & 0x807F_FFFF | 0x2000_0000,
            5 => x & 0x807F_FFFF | 0x5F80_0000,
            6 => x & 0x807F_FFFF | 0x3800_0000,
            7 => x & 0x803F_FFFF | 0x41C0_0000,
            8 => x & 0x80FF_FFFF | 0x4E80_0000,
            9 => x & 63,
            10 => 0,
            _ => x,
        }
    }
}

/// Instruction, digest in single precision, digest in double precision (with bit 8).
///
/// They are what `vfp_single_cpdo`, `vfp_double_cpdo` and `vfp_raise_exceptions` of the C++ left in the registers and the
/// FPSCR, compiled and run on the PC. In the first four the C++ was changed to round the product, see
/// `softfloat::single::multiply_accumulate`.
#[rustfmt::skip]
const CPP: [(u32, u64, u64); 24] = [
    (0xEE00_0A00, 0xD1D8_8A96_87CE_DD7E, 0x8864_BDAB_0520_4279), // vmla
    (0xEE00_0A40, 0x646B_7EBD_9312_0F54, 0x81AC_D061_445D_0FD8), // vmls
    (0xEE10_0A00, 0xC5B2_723B_428F_9B42, 0xD5D0_D4DC_584E_A703), // vnmls
    (0xEE10_0A40, 0xE24A_9879_7FFE_521A, 0xD4AF_7FC1_0F5B_0791), // vnmla
    (0xEE20_0A00, 0xCDE2_5A7C_BC70_ECEB, 0x6721_20CB_8BDF_F6DF), // vmul
    (0xEE20_0A40, 0x6361_154B_7852_ED82, 0x16CB_2928_B564_15BC), // vnmul
    (0xEE30_0A00, 0x8E69_60F3_22E5_3E45, 0x5E64_FED9_76D4_597D), // vadd
    (0xEE30_0A40, 0x0EFE_7909_CF26_6B4B, 0xF681_338E_1612_27FF), // vsub
    (0xEE80_0A00, 0x583F_0DEF_9AA2_2D1B, 0xAD70_4399_2C86_8D7E), // vdiv
    (0xEEB0_0A40, 0x289B_F403_3ADF_2DD4, 0x1A4B_7F11_95A7_CB8B), // vmov
    (0xEEB0_0AC0, 0x86D8_1007_1A1E_2958, 0x3A30_2C2F_D0C6_E654), // vabs
    (0xEEB1_0A40, 0x5C4F_A590_DEE3_CB19, 0x7436_94FC_132C_4DFB), // vneg
    (0xEEB1_0AC0, 0xDA90_7072_4044_AD76, 0xA6C7_1778_23DE_ACAB), // vsqrt
    (0xEEB4_0A40, 0x1E6B_D2CA_DE5C_EB67, 0x42DD_67CC_8E0D_1DF0), // vcmp
    (0xEEB4_0AC0, 0x08A2_92E1_BF13_5448, 0xE788_FFDF_25B3_2423), // vcmpe
    (0xEEB5_0A40, 0x4A2E_5BCE_548B_BD57, 0x6C2F_5B03_F03B_DC27), // vcmpz
    (0xEEB5_0AC0, 0x0FAE_4918_A8A4_2E79, 0xCBAB_C47F_6D8B_45CB), // vcmpez
    (0xEEB7_0AC0, 0xE367_5B2F_9DDC_CEEC, 0x1242_BA4C_9BF6_F23E), // vcvt
    (0xEEB8_0A40, 0x2CB3_ADC6_41F0_CC84, 0x9C7B_2F7C_C287_92D4), // vuito
    (0xEEB8_0AC0, 0x69FD_0568_74A2_6E9F, 0xF4E7_513A_5F00_5996), // vsito
    (0xEEBC_0A40, 0x261D_2665_7E1B_07AB, 0x345C_73D1_2318_1EA9), // vtoui
    (0xEEBC_0AC0, 0xF4EC_0614_6253_B7FF, 0xB33E_FE47_9A60_F706), // vtouiz
    (0xEEBD_0A40, 0xAA58_FC64_8BB4_E349, 0xB489_33B3_FFC0_B17E), // vtosi
    (0xEEBD_0AC0, 0xEF25_29B2_D872_D0FB, 0xA8F3_8E58_06D0_C601), // vtosiz
];

/// Random registers, operands, vector lengths, strides and modes.
fn digest_of(instruction: u32, cases: u32) -> u64 {
    let operands = if instruction >> 20 & 0b1011 == 0b1011 { 0x0040_F02F } else { 0x004F_F0AF };
    let mut random = Random(instruction.into());
    (0..cases).fold(DIGEST, |hash, _| {
        let mut state = CpuState::default();
        state.ctx.fpr.fill_with(|| random.word());
        let choice = random.next();
        state.ctx.fpscr = choice as u32 & 0xF3F7_0000;
        assert!(data_processing(&mut state, instruction | (choice >> 32) as u32 & operands));
        digest(state.ctx.fpr.into_iter().fold(hash, digest), state.ctx.fpscr)
    })
}

#[test]
fn data_processing_matches_the_cpp() {
    for (instruction, single, double) in CPP {
        assert_eq!(digest_of(instruction, 5000), single, "{instruction:08X}");
        assert_eq!(digest_of(instruction | 0x100, 5000), double, "{:08X}", instruction | 0x100);
    }
}

/// The vectors of dynarmic, `vfp_vadd_f32.inc` and `vfp_vsub_f32.inc`. They are all pairs of these
/// operands in the four rounding modes with flush-to-zero and default NaN. The digests are of result and FPSCR.
#[test]
fn additions_match_the_vectors_of_dynarmic() {
    #[rustfmt::skip]
    const OPERANDS: [u32; 58] = [
        0x0000_0000, 0x0000_0001, 0x0000_0076, 0x0000_2B94, 0x0063_6D24, 0x007F_FFFF, 0x0080_0000, 0x0080_0002,
        0x0139_8437, 0x0BA9_8D27, 0x0BA9_8D7A, 0x751F_853A, 0x7F7F_FFF0, 0x7F7F_FFFF, 0x7F80_0000, 0x7F80_0001,
        0x7F98_4A37, 0x7FBF_FFFF, 0x7FC0_0000, 0x7FD9_BA98, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0x8000_0076,
        0x8000_2B94, 0x8063_6D24, 0x807F_FFFF, 0x8080_0000, 0x8080_0002, 0x8139_8437, 0x8BA9_8D27, 0x8BA9_8D7A,
        0xF51F_853A, 0xFF7F_FFF0, 0xFF7F_FFFF, 0xFF80_0000, 0xFF80_0001, 0xFF98_4A37, 0xFFBF_FFFF, 0xFFC0_0000,
        0xFFD9_BA98, 0xFFFF_FFFF, 0x4F34_95CB, 0xE73A_5134, 0x7C99_4E9E, 0x6164_BD6C, 0x0950_3366, 0xBF5A_97C9,
        0xE6FF_1A14, 0x77F3_1E2F, 0xAAB4_D7D8, 0x0966_320B, 0xB26B_DDEE, 0xB5C8_E5D3, 0x3172_85D3, 0x3C96_23B1,
        0x51FD_2C7C, 0x7B90_6A6C,
    ];
    for (fpscr, sums, differences) in [
        (0x03C0_0000, 0x5C2A_73F8_E6A4_4618, 0xDF4C_3672_D196_1FBD),
        (0x0380_0000, 0xD816_5A7D_B5CD_6468, 0x97E3_E249_AA72_4056),
        (0x0340_0000, 0xD240_45E6_29AA_4118, 0x648C_DCF4_78BC_637E),
        (0x0300_0000, 0xB885_E91F_6053_F218, 0x996F_CCAC_F204_0BBD),
    ] {
        for (operation, expected) in [(add32 as fn(u32, u32, u32) -> FpResult<u32>, sums), (sub32, differences)] {
            let pairs = OPERANDS.iter().flat_map(|&a| OPERANDS.iter().map(move |&b| (a, b)));
            let found = pairs.fold(DIGEST, |hash, (a, b)| {
                let (value, flags) = operation(a, b, fpscr);
                digest(digest(hash, value), fpscr | flags)
            });
            assert_eq!(found, expected, "{fpscr:08X}");
        }
    }
}

/// The unit of the PC in the four rounding modes. It has other NaNs, and finds an underflow after rounding.
#[cfg(target_arch = "x86_64")]
#[test]
fn arithmetic_matches_the_host() {
    use std::arch::asm;

    macro_rules! host {
        ($instruction:literal, $a:expr, $b:expr, $fpscr:expr) => {{
            let (mut value, b, before, mut status) = ($a, $b, 0u32, 0u32);
            // The bits are in another order: 1 is down, 2 is up.
            let settings = 0x1F80 | [0u32, 2, 1, 3][($fpscr >> 22 & 3) as usize] << 13;
            // SAFETY: MXCSR has its old value again at the end.
            unsafe {
                asm!(
                    "stmxcsr [{before}]", "ldmxcsr [{settings}]", concat!($instruction, " {value}, {b}"),
                    "stmxcsr [{status}]", "ldmxcsr [{before}]",
                    before = in(reg) &before, settings = in(reg) &settings, status = in(reg) &mut status,
                    value = inout(xmm_reg) value, b = in(xmm_reg) b,
                );
            }
            // Invalid operation, division by zero, overflow, inexact.
            (value, [0, 2, 3, 5].map(|bit| status >> bit & 1))
        }};
    }
    macro_rules! compare {
        ($float:ty, $instruction:literal, $a:expr, $b:expr, $fpscr:expr, $ours:expr) => {
            let (a, b) = ($a, $b);
            let (value, status) = host!($instruction, <$float>::from_bits(a), <$float>::from_bits(b), $fpscr);
            let (ours, flags) = $ours;
            let same = ours == value.to_bits() || (<$float>::from_bits(ours).is_nan() && value.is_nan());
            let flags = [0, 1, 2, 4].map(|bit| flags >> bit & 1);
            assert!(
                same && flags == status,
                "{} {a:X} {b:X} {:X}: {ours:X} {flags:?}, {value} {status:?}",
                $instruction,
                $fpscr
            );
        };
    }
    let mut random = Random(1);
    for case in 0..50_000u32 {
        let fpscr = case << 22 & ROUNDING;
        let (a, b) = (random.word(), random.word());
        compare!(f32, "addss", a, b, fpscr, add32(a, b, fpscr));
        compare!(f32, "subss", a, b, fpscr, sub32(a, b, fpscr));
        compare!(f32, "mulss", a, b, fpscr, mul32(a, b, fpscr));
        compare!(f32, "divss", a, b, fpscr, div32(a, b, fpscr));
        compare!(f32, "sqrtss", a, b, fpscr, sqrt32(b, fpscr));
        let mut double = || u64::from(random.word()) << 32 | u64::from(random.word());
        let (a, b) = (double(), double());
        compare!(f64, "addsd", a, b, fpscr, add64(a, b, fpscr));
        compare!(f64, "subsd", a, b, fpscr, sub64(a, b, fpscr));
        compare!(f64, "mulsd", a, b, fpscr, mul64(a, b, fpscr));
        compare!(f64, "divsd", a, b, fpscr, div64(a, b, fpscr));
        compare!(f64, "sqrtsd", a, b, fpscr, sqrt64(b, fpscr));
    }
}

#[test]
fn multiply_accumulate_rounds_the_product() {
    // (1 + 2^-12)^2 is 1 + 2^-11 + 2^-24, and the last term is lost.
    assert_eq!(mla32(0xBF80_1000, false, 0x3F80_0800, 0x3F80_0800, false, 0), (0, IXC));
    // 2^64 * 2^63: the C++ makes a NaN of it.
    assert_eq!(mla32(0, false, 0x5F80_0000, 0x5F00_0000, true, 0), (0xFF00_0000, 0));
}

#[test]
fn undefined_data_processing_changes_nothing() {
    let mut state = CpuState::default();
    state.ctx.fpr.fill(0x3F80_0000);
    let before = state;
    // vmov of an immediate, fused and fixed-point operations came with VFPv3 and VFPv4.
    for instruction in
        [0xEEB0_0A00, 0xEE80_0A40, 0xEE90_0A00, 0xEEA0_0A00, 0xEEB2_0A40, 0xEEB7_0A40, 0xEEBA_0A40, 0xEEBF_0AC0]
    {
        assert!(!data_processing(&mut state, instruction), "{instruction:08X}");
        assert!(!data_processing(&mut state, instruction | 0x100), "{instruction:08X}");
    }
    assert_eq!(state, before);
}

const DATA: u32 = HEAP_VADDR + PAGE_SIZE - 8;

/// Two pages of memory, and registers that have their numbers as values: r1 is 1, s1 is 0x101. r1 is the address `DATA`.
fn machine() -> (CpuState, AddressSpace) {
    let space = GuestMemory::new(true).unwrap().space(&PageTable::new());
    space.map(VAddr(HEAP_VADDR), 2 * PAGE_SIZE, PAddr(FCRAM_PADDR));
    let mut state = CpuState::default();
    state.ctx.r = std::array::from_fn(|i| i as u32);
    state.ctx.fpr = std::array::from_fn(|i| 0x100 + i as u32);
    state.ctx.r[1] = DATA;
    (state, space)
}
fn run(state: &mut CpuState, space: &AddressSpace, instruction: u32) {
    assert!(execute(&decode_arm(instruction), state, None, space), "{instruction:08X}");
}
fn words<const N: usize>(space: &AddressSpace, address: u32) -> [u32; N] {
    std::array::from_fn(|i| space.read(VAddr(address + 4 * i as u32)))
}

#[test]
fn loads_and_stores() {
    let (mut state, space) = machine();
    run(&mut state, &space, 0xECA1_1B04); // vstmia r1!, {d1, d2}
    assert_eq!(words(&space, DATA), [0x102, 0x103, 0x104, 0x105]);
    assert_eq!(state.ctx.r[1], DATA + 16);
    run(&mut state, &space, 0xED31_0A03); // vldmdb r1!, {s0-s2}
    assert_eq!(state.ctx.fpr[..4], [0x103, 0x104, 0x105, 0x103]);
    assert_eq!(state.ctx.r[1], DATA + 4);
    run(&mut state, &space, 0xECB1_4B03); // fldmiax r1!, {d4}: the base moves by a word more
    assert_eq!(state.ctx.fpr[8..11], [0x103, 0x104, 0x10A]);
    assert_eq!(state.ctx.r[1], DATA + 16);

    state.ctx.r[13] = DATA + 8;
    run(&mut state, &space, 0xED6D_FA01); // vpush {s31}
    assert_eq!((words(&space, DATA + 4), state.ctx.r[13]), ([0x11F], DATA + 4));
    run(&mut state, &space, 0xECBD_0A01); // vpop {s0}
    assert_eq!((state.ctx.fpr[0], state.ctx.r[13]), (0x11F, DATA + 8));

    run(&mut state, &space, 0xED01_2B04); // vstr d2, [r1, #-16]
    assert_eq!(words(&space, DATA), [0x104, 0x105]);
    // Relative to the PC, which is 8 ahead. Only vldr and vstr align it.
    state.ctx.r[15] = DATA - 4;
    run(&mut state, &space, 0xED9F_3A00); // vldr s6, [pc]
    assert_eq!(state.ctx.fpr[6], 0x105);
    state.ctx.r[15] = DATA - 2;
    run(&mut state, &space, 0xED1F_3A01); // vldr s6, [pc, #-4]
    assert_eq!(state.ctx.fpr[6], 0x104);
    state.ctx.r[15] = DATA - 8;
    run(&mut state, &space, 0xEC9F_3A02); // vldmia pc, {s6, s7}
    assert_eq!(state.ctx.fpr[6..8], [0x104, 0x105]);
}

#[test]
fn big_endian_data() {
    let (mut state, space) = machine();
    state.ctx.cpsr |= 1 << 9;
    run(&mut state, &space, 0xED81_1B00); // vstr d1, [r1]
    assert_eq!(words(&space, DATA), [0x0301_0000, 0x0201_0000]);
    run(&mut state, &space, 0xED91_4B00); // vldr d4, [r1]
    assert_eq!(state.ctx.fpr[8..10], [0x102, 0x103]);
    run(&mut state, &space, 0xED91_0A00); // vldr s0, [r1]
    assert_eq!(state.ctx.fpr[0], 0x103);
}

#[test]
fn registers_past_the_last_one() {
    let (mut state, space) = machine();
    run(&mut state, &space, 0xECC1_FB04); // vstmia r1, {d31, d32}
    run(&mut state, &space, 0xECD1_FB04); // vldmia r1, {d31, d32}
    assert_eq!(state.ctx.fpr[62..], [0x13E, 0x13F]);
}

#[test]
fn moves() {
    let (mut state, space) = machine();
    run(&mut state, &space, 0xEE01_2A90); // vmov s3, r2
    run(&mut state, &space, 0xEE14_3A90); // vmov r3, s9
    run(&mut state, &space, 0xEE22_4B10); // vmov.32 d2[1], r4
    run(&mut state, &space, 0xEE13_5B10); // vmov.32 r5, d3[0]
    assert_eq!((state.ctx.fpr[3], state.ctx.r[3], state.ctx.fpr[5], state.ctx.r[5]), (2, 0x109, 4, 0x106));
    run(&mut state, &space, 0xEC47_6A35); // vmov s11, s12, r6, r7
    run(&mut state, &space, 0xEC59_8B17); // vmov r8, r9, d7
    assert_eq!((&state.ctx.fpr[11..13], &state.ctx.r[8..10]), (&[6, 7][..], &[0x10E, 0x10F][..]));
    run(&mut state, &space, 0xEC5A_AA18); // vmov r10, r10, s16, s17
    run(&mut state, &space, 0xEC5B_BB18); // vmov r11, r11, d8
    assert_eq!(state.ctx.r[10..12], [0x111, 0x110]);
}

#[test]
fn system_registers() {
    let (mut state, space) = machine();
    state.ctx.r[0] = 0xA370_0012;
    run(&mut state, &space, 0xEEE1_0A10); // vmsr fpscr, r0
    run(&mut state, &space, 0xEEF1_2A10); // vmrs r2, fpscr
    state.ctx.cpsr = 0x5000_0010;
    run(&mut state, &space, 0xEEF1_FA10); // vmrs APSR_nzcv, fpscr
    assert_eq!((state.ctx.r[2], state.ctx.cpsr, state.ctx.r[15]), (0xA370_0012, 0xA000_0010, 15));
    run(&mut state, &space, 0xEEF0_3A10); // vmrs r3, fpsid
    run(&mut state, &space, 0xEEF7_4A10); // vmrs r4, mvfr0
    run(&mut state, &space, 0xEEF6_5A10); // vmrs r5, mvfr1
    assert_eq!(state.ctx.r[3..6], [0x4101_20B4, 0x1111_1111, 0]);

    // FPEXC, FPINST and FPINST2 are not for user mode.
    let mut system = SystemState::reset(&mut CpuState::default());
    for (privileged, register) in [(false, 8), (false, 9), (false, 10), (true, 8), (true, 9), (true, 10)] {
        system.change_mode(&mut CpuState::default(), if privileged { 19 } else { 16 });
        let (write, read) = (0xEEE0_0A10 | register << 16, 0xEEF0_6A10 | register << 16);
        state.ctx.r[6] = 6;
        for instruction in [write, read] {
            assert!(execute(&decode_arm(instruction), &mut state, Some(&mut system), &space));
        }
        assert_eq!(state.ctx.r[6], if privileged { 0xA370_0012 } else { 6 });
    }
    assert_eq!((state.ctx.fpexc, system.fpinst), (0xA370_0012, [0xA370_0012; 2]));
}

#[test]
fn other_instructions_are_refused() {
    let (mut state, space) = machine();
    let before = state;
    assert!(!execute(&decode_arm(0xE1A0_0001), &mut state, None, &space)); // mov r0, r1
    assert_eq!(state, before);
}
