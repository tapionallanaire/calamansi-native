// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `arm-ref-interp-decode`: Thumb as ARM instructions (`arm_dyncom_thumb.cpp`).

use super::Handler;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thumb {
    /// The ARM instruction that does the same.
    Arm(u32),
    /// A branch, which has no such instruction.
    Branch(Handler),
    Undefined,
}

/// Translates one halfword. The two halves of `bl` and `blx` are instructions of their own, as on the ARM11: they may
/// lie on two pages, and a program may jump between them.
///
/// Differs from the C++ in three places, where that is wrong and its recompiler is right. `bkpt` becomes `bkpt`, not an
/// SVC with a made-up number. `svc 0x18` and `svc 0xFE` keep their numbers, which the C++ turns into the breakpoint of an
/// ARM simulator, so that svcSignalEvent called SVC 0. What is undefined says so, where the C++ runs the filler
/// 0xDEADC0DE as `ble`.
///
/// Halfwords in the 0xB... range that the ARMv6 does not define (`cbz`, `it` and the hints of Thumb-2) count as push or
/// pop, as in the C++.
pub fn translate(instruction: u16) -> Thumb {
    let t = u32::from(instruction);
    let bits = |low: u32, count: u32| t >> low & ((1 << count) - 1);
    let bit = |n: u32| t >> n & 1;
    // Low registers in their usual places, and the one of the instructions with an 8-bit immediate.
    let (r0, r3, r6, r8) = (bits(0, 3), bits(3, 3), bits(6, 3), bits(8, 3));
    let imm8 = bits(0, 8);

    Thumb::Arm(match t >> 11 {
        // lsls, lsrs, asrs rd, rm, #imm5
        0..=2 => 0xE1B0_0000 | r0 << 12 | bits(6, 5) << 7 | bits(11, 2) << 5 | r3,
        // adds, subs rd, rn, rm or #imm3
        3 => [0xE090_0000, 0xE050_0000, 0xE290_0000, 0xE250_0000][bits(9, 2) as usize] | r3 << 16 | r0 << 12 | r6,
        // movs, cmp, adds, subs rd, #imm8
        4..=7 => {
            [0xE3B0_0000, 0xE350_0000, 0xE290_0000, 0xE250_0000][bits(11, 2) as usize] | r8 << 16 | r8 << 12 | imm8
        }
        8 if bit(10) == 0 => {
            let normal = r0 << 16 | r0 << 12 | r3;
            let shift = r0 << 12 | r3 << 8 | r0;
            match bits(6, 4) {
                0x0 => 0xE010_0000 | normal,                  // ands
                0x1 => 0xE030_0000 | normal,                  // eors
                0x2 => 0xE1B0_0010 | shift,                   // lsls
                0x3 => 0xE1B0_0030 | shift,                   // lsrs
                0x4 => 0xE1B0_0050 | shift,                   // asrs
                0x5 => 0xE0B0_0000 | normal,                  // adcs
                0x6 => 0xE0D0_0000 | normal,                  // sbcs
                0x7 => 0xE1B0_0070 | shift,                   // rors
                0x8 => 0xE110_0000 | normal,                  // tst
                0x9 => 0xE270_0000 | r3 << 16 | r0 << 12,     // rsbs rd, rn, #0
                0xA => 0xE150_0000 | normal,                  // cmp
                0xB => 0xE170_0000 | normal,                  // cmn
                0xC => 0xE190_0000 | normal,                  // orrs
                0xD => 0xE010_0090 | r0 << 16 | r0 << 8 | r3, // muls
                0xE => 0xE1D0_0000 | normal,                  // bics
                _ => 0xE1F0_0000 | normal,                    // mvns
            }
        }
        // High registers
        8 => {
            let (rd, rm) = (bit(7) << 3 | r0, bits(3, 4));
            match bits(8, 2) {
                0 => 0xE080_0000 | rd << 16 | rd << 12 | rm, // add
                1 => 0xE150_0000 | rd << 16 | rm,            // cmp
                2 => 0xE1A0_0000 | rd << 12 | rm,            // mov
                _ if bit(7) == 0 => 0xE12F_FF10 | rm,        // bx
                _ => 0xE120_0030 | rm,                       // blx
            }
        }
        // ldr rd, [pc, #imm8]
        9 => 0xE59F_0000 | r8 << 12 | imm8 << 2,
        // With a register as offset: str, strh, strb, ldrsb, ldr, ldrh, ldrb, ldrsh
        10 | 11 => {
            [0xE780_0000, 0xE180_00B0, 0xE7C0_0000, 0xE190_00D0, 0xE790_0000, 0xE190_00B0, 0xE7D0_0000, 0xE190_00F0]
                [bits(9, 3) as usize]
                | r3 << 16
                | r0 << 12
                | r6
        }
        // str, ldr, strb, ldrb rd, [rn, #imm5]. Words count the offset in words.
        12 | 13 => [0xE580_0000, 0xE590_0000][bit(11) as usize] | r3 << 16 | r0 << 12 | bits(6, 5) << 2,
        14 | 15 => [0xE5C0_0000, 0xE5D0_0000][bit(11) as usize] | r3 << 16 | r0 << 12 | bits(6, 5),
        // strh, ldrh rd, [rn, #imm5]
        16 | 17 => {
            let offset = bits(6, 5) << 1;
            [0xE1C0_00B0, 0xE1D0_00B0][bit(11) as usize] | r3 << 16 | r0 << 12 | (offset & 0x30) << 4 | offset & 15
        }
        // str, ldr rd, [sp, #imm8]
        18 | 19 => [0xE58D_0000, 0xE59D_0000][bit(11) as usize] | r8 << 12 | imm8 << 2,
        // add rd, pc or sp, #imm8. The rotation of the immediate is the shift by 2. The PC has to be aligned to words.
        20 | 21 => [0xE28F_0F00, 0xE28D_0F00][bit(11) as usize] | r8 << 12 | imm8,
        22 | 23 => match bits(8, 4) {
            // add, sub sp, #imm7
            0x0 => [0xE28D_DF00, 0xE24D_DF00][bit(7) as usize] | bits(0, 7),
            // sxth, sxtb, uxth, uxtb
            0x2 => [0xE6BF_0070, 0xE6AF_0070, 0xE6FF_0070, 0xE6EF_0070][bits(6, 2) as usize] | r0 << 12 | r3,
            // setend
            0x6 if bit(5) == 0 => 0xF101_0000 | bit(3) << 9,
            // cpsie, cpsid. The flags a, i and f have the order of the ARM instruction, upside down.
            0x6 => 0xF108_0000 | bit(4) << 18 | bit(2) << 8 | bit(1) << 7 | bit(0) << 6,
            // rev, rev16, revsh
            0xA => {
                let base = match bits(6, 2) {
                    0 => 0xE6BF_0F30,
                    1 => 0xE6BF_0FB0,
                    2 => return Thumb::Undefined,
                    _ => 0xE6FF_0FB0,
                };
                base | r0 << 12 | r3
            }
            0xE => 0xE120_0070 | bits(4, 4) << 8 | bits(0, 4),
            // push {.., lr} and pop {.., pc}
            _ if bit(11) == 0 => 0xE92D_0000 | bit(8) << 14 | imm8,
            _ => 0xE8BD_0000 | bit(8) << 15 | imm8,
        },
        24 => 0xE8A0_0000 | r8 << 16 | imm8,
        // ldmia writes the base back only if it does not load it.
        25 => 0xE890_0000 | (bit(r8) ^ 1) << 21 | r8 << 16 | imm8,
        26 | 27 => match bits(8, 4) {
            0xE => return Thumb::Undefined,
            0xF => 0xEF00_0000 | imm8,
            _ => return Thumb::Branch(Handler::ThumbBCond),
        },
        28 => return Thumb::Branch(Handler::ThumbB),
        29 if bit(0) != 0 => return Thumb::Undefined,
        29 => return Thumb::Branch(Handler::ThumbBlxSuffix),
        30 => return Thumb::Branch(Handler::ThumbBlPrefix),
        _ => return Thumb::Branch(Handler::ThumbBlSuffix),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest is what `TranslateThumbInstruction` returned for all halfwords, compiled and run on the PC.
    #[test]
    fn all_halfwords_match_the_cpp() {
        // Translated on purpose in another way.
        let differs = |t: u16| t & 0xFF00 == 0xBE00 || t == 0xDF18 || t == 0xDFFE;
        let digest = (0..=u16::MAX).filter(|&t| !differs(t)).fold(0xCBF2_9CE4_8422_2325u64, |hash, t| {
            let value = match translate(t) {
                Thumb::Arm(arm) => arm,
                Thumb::Undefined => 1,
                Thumb::Branch(_) => 2,
            };
            value.to_le_bytes().iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3))
        });
        assert_eq!(digest, 0xA4C3_359A_274D_7613);
    }

    #[test]
    fn breakpoints_and_svcs_keep_their_numbers() {
        assert_eq!(translate(0xBEAB), Thumb::Arm(0xE120_0A7B));
        assert_eq!(translate(0xDF18), Thumb::Arm(0xEF00_0018));
        assert_eq!(translate(0xDFFE), Thumb::Arm(0xEF00_00FE));
        assert_eq!(translate(0xDE00), Thumb::Undefined);
        assert_eq!(translate(0xBA80), Thumb::Undefined);
        assert_eq!(translate(0xE801), Thumb::Undefined);
    }
}
